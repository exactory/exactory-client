"""Pure prospective result evidence projection and authenticated search coverage.

Integration contract for T203:
* Authenticate the original logical packet before planning. Publish returned bodies
  only after admission succeeds, then freeze the manifest in the v5 inventory.
* Deliver manifest.physical_bodies once each, retaining their logical aliases.
* Pass verify_result_evidence a trusted callable taking artifacts and returning
  authenticated turn observations. The callable must authenticate the recorded
  assignment, selected attempt, request, output, packet, inventory and plan under
  their recorded contracts. Each observation binds manifest_digest to the digest
  of this manifest and has assignment_id, attempt_id, request_sha256, output_sha256,
  packet_sha256, inventory_sha256, plan_sha256 and deliveries. Delivery rows have
  body, sha256, representation, start, end and text in character coordinates.
  This hook is mandatory. Raw receipts and stored bodies confer no reading credit.
  Supply UTF-8 component observations here. T203 retains binary/display coverage
  under US08, and selects the exact P01 text from design addendum A12.
* T204 uses unit.key, identity and artifact for stable comparisons. Collection
  positions and repeated occurrences belong to the manifest, not the row body.
  collections retains ordered unit keys. collection_occurrences retains each
  position and its metadata, including roles, scopes and passage inspections.

No historical reader, logical scientific digest or released prompt is changed.
"""

from __future__ import annotations

import copy
import hashlib
import json

from .artifacts import describe_artifact, validate_reference
from .errors import ResearchError
from .evidence import digest
from .problem_openness import serialize_record
from .review_search_delivery import locate_value_span, plan_search_delivery, verify_search_deliveries
from .review_transport import is_binary_evidence
from .storage import _canonical

PROTOCOL = 'result-review-evidence-v1'
_JSON = 'application/json'
_CORE = frozenset(('claim', 'openness', 'value', 'attempt', 'assessment', 'citations',
                   'bars', 'bar_standards', 'material_objections', 'bar_delivery'))
_TURN_BINDINGS = ('assignment_id', 'attempt_id', 'request_sha256', 'output_sha256',
                  'packet_sha256', 'inventory_sha256', 'plan_sha256')


def _require(condition, message):
    if not condition:
        raise ResearchError('result_evidence_invalid', message)


def _object_rows(value, message):
    _require(isinstance(value, list) and all(isinstance(row, dict) for row in value), message)
    return value


def _planner_inputs(records, packet):
    """Validate external containers and lookup keys before projecting any rows."""
    _require(isinstance(records, dict) and isinstance(packet, dict),
             'Records and the logical packet must be objects')
    _canonical(records, 'result_evidence_invalid')
    _canonical(packet, 'result_evidence_invalid')
    for kind in ('reading', 'work', 'source', 'source_bundle', 'citation_locator'):
        table = records.get(kind, {})
        _require(isinstance(table, dict) and all(isinstance(row, dict) for row in table.values()),
                 'A bound record table must contain objects')
    evidence = packet.get('problem_evidence', {})
    _require(isinstance(evidence, dict), 'Problem evidence must be an object')
    _object_rows(packet.get('evidence', []), 'Attachments must be an array of objects')
    for field in ('openness_searches', 'assessment_evidence', 'readings', 'passages', 'citations'):
        _object_rows(evidence.get(field, []), 'Evidence collections must be arrays of objects')
    for binding in evidence.get('openness_searches', []):
        search = binding.get('search')
        _require(isinstance(search, dict) and isinstance(search.get('id'), str)
                 and _sha256(binding.get('search_digest')) and isinstance(binding.get('formulation'), str),
                 'An openness search binding is malformed')
        responses = _object_rows(search.get('responses', []), 'Search responses must be an array of objects')
        _require(all(isinstance(row.get('source_id'), str) for row in responses),
                 'Search response source IDs must be strings')
        if 'sources' in binding:
            sources = _object_rows(binding['sources'], 'Search sources must be an array of objects')
            _require(all(isinstance(row.get('id'), str) for row in sources), 'Search source IDs must be strings')
    for row in evidence.get('assessment_evidence', []):
        _require(all(isinstance(row[key], str) for key in ('id', 'digest') if key in row),
                 'Assessment reference IDs and digests must be strings')


def _stable_provenance(value):
    """Remove capture IDs from origin and asset provenance, retaining evidence."""
    if isinstance(value, dict):
        return {key: _stable_provenance(child) for key, child in value.items() if key != 'source_id'}
    if isinstance(value, list):
        return [_stable_provenance(child) for child in value]
    return value


def _matches(content, reference):
    return (isinstance(content, bytes) and len(content) == reference['size']
            and hashlib.sha256(content).hexdigest() == reference['sha256'])


def _references(value, path=()):
    """Enumerate every artifact use, including repeated and nested references."""
    if isinstance(value, dict):
        if {'sha256', 'size', 'media_type'} <= set(value) and ('path' in value or 'location' in value):
            reference = {key: value[key] for key in ('sha256', 'size', 'media_type')}
            reference['path'] = value.get('path', value.get('location'))
            _descriptor(reference)
            yield reference, path
        else:
            for key, child in value.items():
                yield from _references(child, path + (key,))
    elif isinstance(value, list):
        for index, child in enumerate(value):
            yield from _references(child, path + (index,))


def _identity(path, row, occurrence):
    field = path[-1]
    if isinstance(row, dict):
        if field == 'readings' and 'id' in row and 'version_id' in row:
            return ['reading', row['id'], row['version_id']]
        if field == 'assessment_evidence' and 'id' in row:
            return ['assessment_evidence', row.get('kind'), row.get('record_kind'), row['id']]
        if field in ('bars', 'bar_standards') and 'id' in row:
            return ['bar', row['id']]
        if field == 'material_objections' and 'id' in row and 'material_version' in row:
            return ['objection', row['id'], row['material_version']]
        if 'id' in row:
            return ['row', list(path), row['id']]
    return ['row', list(path), digest(row), occurrence]


def _bound_reading(records, evidence, identifier):
    """Resolve a packet reading to the exact authenticated stored record."""
    _require(isinstance(identifier, str), 'A reading ID must be a string')
    reading = records.get('reading', {}).get(identifier)
    _require(isinstance(reading, dict) and reading.get('id') == identifier
             and isinstance(reading.get('version_id'), str)
             and (reading.get('bundle_id') is None or isinstance(reading['bundle_id'], str)) and any(
        row.get('id') == identifier and row.get('version_id') == reading.get('version_id')
        and row.get('digest') == digest(reading) for row in evidence.get('readings', [])),
        'A passage or citation lacks its exact reading binding')
    return reading


def _passage_identity(records, evidence, row):
    from .source_links import original_identity

    _require(isinstance(row, dict), 'A passage must be an object')
    reading = _bound_reading(records, evidence, row.get('reading_id'))
    index = row.get('inspection_index')
    inspections = reading.get('inspections', [])
    _object_rows(inspections, 'Reading inspections must be an array of objects')
    _require(type(index) is int and 0 <= index < len(inspections), 'A passage inspection is missing')
    link = inspections[index].get('link')
    _require(isinstance(link, dict) and isinstance(link.get('version_id'), str)
             and isinstance(link.get('source_id'), str) and isinstance(link.get('locator'), dict),
             'A passage inspection link is malformed')
    _descriptor(link.get('artifact'))
    _require(row.get('version_id') == link['version_id'], 'A passage differs from its bound source version')
    if 'origin' in row:
        origin = row['origin']
        _require(isinstance(origin, dict), 'A passage origin must be an object')
        reference = origin.get('artifact_descriptor')
        _require(isinstance(reference, dict) and reference == dict(
            location=link['artifact']['path'], **{key: link['artifact'][key]
                                                for key in ('sha256', 'size', 'media_type')})
            and origin.get('source_id') == link['source_id'], 'A passage origin differs from its reading')
        locator = origin.get('locator')
        _require(isinstance(locator, dict) and isinstance(locator.get('kind'), str),
                 'A passage locator is missing')
        location = dict(locator=_stable_provenance(locator), character_range=origin.get('character_range'))
    else:
        start, end = row.get('start'), row.get('end')
        bound = link['locator']
        _require(bound.get('kind') in ('text', 'span')
                 and type(bound.get('start')) is int and type(bound.get('end')) is int
                 and type(start) is int and type(end) is int
                 and bound['start'] <= start < end <= bound['end'] and isinstance(row.get('text'), str)
                 and len(row['text']) == end - start, 'An inline passage differs from its inspected range')
        location = dict(kind='span', start=start, end=end)
    # The historical source resolver assumes stored record schemas. Check that
    # boundary here without changing the historical reader or its contract.
    work = records.get('work', {}).get(link['version_id'])
    _require(isinstance(work, dict), 'A passage lacks its bound work')
    captures = _object_rows(work.get('fulltexts', []), 'Work captures must be an array of objects')
    capture = next((item for item in captures if item.get('source_id') == link['source_id']), None)
    source = records.get('source', {}).get(link['source_id'])
    original = capture.get('original') if capture else source.get('response') if source else None
    _descriptor(original)
    _require(all(isinstance(item.get('source_id'), str) for item in captures),
             'Work capture source IDs must be strings')
    return ['passage', link['version_id'], original_identity(records, link), link['artifact']['sha256'], location]


def _citation_versions(records, artifacts, readings):
    from .problem_evidence import find_citation_locator, find_reading_locator, select_citation_readings

    versions = {}
    for reading in readings:
        work = records.get('work', {}).get(reading['version_id'])
        _require(isinstance(work, dict) and isinstance(work.get('id'), str)
                 and _strings(work.get('aliases', [])) and isinstance(work.get('authors', []), list)
                 and all(isinstance(author, str) or (isinstance(author, dict)
                         and isinstance(author.get('name', ''), str)) for author in work.get('authors', [])),
                 'The cited work identifiers or authors are malformed')
    # These legacy helpers consume full stored schemas, including registry and
    # bundle records. Translate malformed-schema failures at that boundary.
    try:
        for reading in select_citation_readings(records, readings):
            version = reading['version_id']
            work = records['work'][version]
            bundle = records.get('source_bundle', {}).get(reading.get('bundle_id')) or {}
            locator = find_citation_locator(work, bundle.get('units', []), citation_policy='legacy')
            if locator is None:
                location = find_reading_locator(records, artifacts, reading)
                locator = location['url'] if location is not None else None
            _require(locator is None or isinstance(locator, str), 'A citation locator must be a string')
            versions.setdefault(locator, []).append(version)
    except (KeyError, TypeError, AttributeError, ValueError) as error:
        raise ResearchError('result_evidence_invalid', 'The cited reading records are malformed') from error
    return versions


def _prepare_rows(records, artifacts, evidence):
    """Bind semantic identities before separating row bodies from their uses."""
    prepared = {}
    for index, row in enumerate(evidence.get('passages', [])):
        identity = _passage_identity(records, evidence, row)
        # Inspection receipts include reading digests that belong to this occurrence.
        metadata = {key: row[key] for key in ('reading_id', 'inspection_index', 'inspection',
                                             'chunk_index', 'chunk_count', 'source_id')
                    if key in row}
        payload = {key: value for key, value in row.items() if key not in metadata}
        for key in ('origin', 'assets'):
            if key in payload:
                stable = _stable_provenance(payload[key])
                if stable != payload[key]:
                    # A complete nested overlay permits exact shallow row
                    # reconstruction while only stable evidence is shared.
                    metadata[key] = payload[key]
                    payload[key] = stable
        prepared[(('problem_evidence', 'passages'), index)] = (
            identity, payload, metadata)
    if evidence.get('citations'):
        _require(all(isinstance(row.get('id'), str) for row in evidence.get('readings', [])),
                 'Citation reading bindings must have string IDs')
        readings = [_bound_reading(records, evidence, row['id']) for row in evidence.get('readings', [])]
        versions = _citation_versions(records, artifacts, readings)
        for index, row in enumerate(evidence['citations']):
            _require(isinstance(row, dict) and isinstance(row.get('locator'), str)
                     and len(versions.get(row['locator'], [])) == 1,
                     'A citation lacks an unambiguous cited-version binding')
            version = versions[row['locator']][0]
            _require('version_id' not in row or row['version_id'] == version,
                     'A citation differs from its bound version')
            identity = ['citation', row.get('id', row.get('identity', row['locator'])), version]
            prepared[(('problem_evidence', 'citations'), index)] = (identity, row, {})
    return prepared


class _Projection:
    def __init__(self, prepared):
        self.units = []
        self.bodies = {}
        self.physical = {}
        self.by_key = {}
        self.collections = {}
        self.collection_occurrences = {}
        self.prepared = prepared

    def add(self, kind, identity, content, occurrence, *, reference=None, required=True,
            phase='bulk', representation='utf-8', uses=()):
        reference = reference or describe_artifact(content, _JSON)
        _descriptor(reference)
        _require(_matches(content, reference), 'A body differs from its artifact descriptor')
        key = digest([kind, identity])
        body_key = digest([reference['sha256'], representation, reference['media_type']])
        if key in self.by_key:
            unit = self.by_key[key]
            _require(unit['artifact'] == reference and unit['representation'] == representation,
                     'One logical identity has conflicting bodies or representations')
        else:
            unit = dict(key=key, kind=kind, identity=copy.deepcopy(identity), artifact=copy.deepcopy(reference),
                sha256=reference['sha256'], characters=len(content.decode('utf-8')) if representation == 'utf-8'
                else None, representation=representation, media_type=reference['media_type'],
                phase=phase, required=False, occurrences=[], uses=[], body=body_key)
            self.units.append(unit)
            self.by_key[key] = unit
        if occurrence is not None:
            unit['occurrences'].append(copy.deepcopy(occurrence))
        unit['uses'].extend(copy.deepcopy(uses))
        unit['required'] = unit['required'] or required
        if phase == 'core':
            unit['phase'] = phase
        physical = self.physical.setdefault(body_key, dict(key=body_key, sha256=reference['sha256'],
            artifact=copy.deepcopy(reference), representation=representation, media_type=reference['media_type'],
            characters=unit['characters'], aliases=[], required=False, phase=phase))
        if key not in physical['aliases']:
            physical['aliases'].append(key)
        physical['required'] = physical['required'] or required
        if phase == 'core':
            physical['phase'] = phase
        self.bodies[reference['sha256']] = content
        return key

    def member(self, path, value, phase):
        """Split collection membership from immutable row bodies."""
        if isinstance(value, list):
            rows, occurrences, metadata_rows = [], {}, []
            for index, row in enumerate(value):
                sha256 = digest(row)
                count = occurrences.get(sha256, 0)
                occurrences[sha256] = count + 1
                identity, payload, metadata = self.prepared.get(
                    (path, index), (_identity(path, row, count), row, {}))
                if path == ('problem_evidence', 'assessment_evidence') and isinstance(row, dict) and 'id' in row:
                    payload = {key: value for key, value in row.items()
                               if key in ('kind', 'record_kind', 'id', 'digest', 'record')}
                    metadata = {key: value for key, value in row.items() if key not in payload}
                rows.append(self.add('record', identity, serialize_record(payload),
                                     list(path) + [index], phase=phase))
                metadata_rows.append(dict(position=index, metadata=copy.deepcopy(metadata)))
            self.collections['.'.join(path)] = rows
            if any(row['metadata'] for row in metadata_rows):
                self.collection_occurrences['.'.join(path)] = metadata_rows
        elif isinstance(value, dict) and any(isinstance(child, list) for child in value.values()):
            header = {key: child for key, child in value.items() if not isinstance(child, list)}
            self.add('record', ['member', list(path)], serialize_record(header), list(path), phase=phase)
            for key, child in value.items():
                if isinstance(child, list):
                    self.member(path + (key,), child, phase)
        else:
            self.add('record', ['member', list(path)], serialize_record(value), list(path), phase=phase)

    def search_original(self, entry, content, components, occurrences):
        identity = ['search', entry['search_digest']]
        key = digest(['search_original', identity])
        self.units.append(dict(key=key, kind='search_original', identity=identity,
            artifact=copy.deepcopy(entry['artifact']), sha256=entry['search_digest'],
            characters=len(content.decode('utf-8')), representation='search_components', media_type=_JSON,
            phase='bulk', required=True, occurrences=occurrences, uses=[], components=components))
        for component in components:
            if key not in self.physical[component]['aliases']:
                self.physical[component]['aliases'].append(key)


def plan_result_evidence(records, artifacts, logical_packet):
    """Return a deterministic projection without publishing or mutating anything.

    records supplies exact source bindings. logical_packet is the authenticated
    original, before delivery factoring. Search originals stay in bodies solely
    for reconstruction, and never enter the physical delivery table twice.
    """
    _planner_inputs(records, logical_packet)
    original = logical_packet.get('problem_evidence', {})
    bindings = original.get('openness_searches', [])
    for binding in bindings:
        _require(digest(binding['search']) == binding['search_digest'],
                 'An openness search differs from its bound scientific digest')
    referenced_payloads = {}
    for reference in original.get('assessment_evidence', []):
        if reference.get('kind') == 'record' and 'record' in reference:
            identity = digest(_identity(('assessment_evidence',), reference, 0))
            payload = digest(reference['record'])
            _require(identity not in referenced_payloads or referenced_payloads[identity] == payload,
                     'One referenced record identity has conflicting payloads')
            referenced_payloads[identity] = payload
            for binding in bindings:
                if (reference.get('record_kind') == 'literature_search'
                        and reference.get('id') == binding['search']['id']
                        and reference.get('digest') == binding['search_digest']):
                    _require(payload == binding['search_digest'],
                             'An assessment payload differs from its bound search')
    search_plan = plan_search_delivery(bindings, share_all_fields=True)
    projection = copy.deepcopy(logical_packet)
    evidence = projection.setdefault('problem_evidence', {})
    builder = _Projection(_prepare_rows(records, artifacts, original))
    source_table, source_bindings, search_bindings = {}, {}, []
    originals, bound_sources = {}, []
    for position, binding in enumerate(bindings):
        search = binding['search']
        sha256 = binding['search_digest']
        originals[sha256] = serialize_record(search)
        source_keys = []
        sources = binding.get('sources')
        if sources is None:
            sources = [records.get('source', {}).get(row['source_id']) for row in search.get('responses', [])]
            _require(all(isinstance(row, dict) and isinstance(row.get('id'), str) for row in sources),
                     'A search lacks its bound source record')
        bound_sources.append(sources)
        _require([row['id'] for row in sources] == [row['source_id'] for row in search.get('responses', [])],
                 'Search source order differs from the bound responses')
        for index, source in enumerate(sources):
            source_digest = digest(source)
            source_key = digest([source['id'], source_digest])
            source_table[source_key] = dict(id=source['id'], digest=source_digest)
            source_bindings.setdefault(source_key, []).append(dict(search_digest=sha256, position=index))
            builder.add('source', ['source', source['id'], source_digest], serialize_record(source),
                        ['problem_evidence', 'openness_searches', position, 'sources', index])
            source_keys.append(source_key)
        row = {key: copy.deepcopy(value) for key, value in binding.items() if key not in ('search', 'sources')}
        row.update(record_id=search['id'], sources=source_keys)
        search_bindings.append(row)
    evidence['openness_searches'] = copy.deepcopy(search_bindings)
    bound = {(row['search']['id'], row['search_digest']) for row in bindings}
    for reference in evidence.get('assessment_evidence', []):
        if (reference.get('kind') == 'record' and reference.get('record_kind') == 'literature_search'
                and (reference.get('id'), reference.get('digest')) in bound):
            reference.pop('record', None)
            reference['delivered_under'] = 'openness_searches'
    # Attachments describe inventory membership. Their bytes use physical bodies.
    for attachment in projection.get('evidence', []):
        if isinstance(attachment, dict) and 'artifact' in attachment:
            attachment.pop('content', None)
            attachment.pop('encoding', None)
    for row in search_plan['manifest']['shared_fields']:
        reference = row['artifact']
        builder.add('search_component', ['shared', reference['sha256']],
                    search_plan['bodies'][reference['sha256']], ['search_shared_field', row['field']],
                    reference=reference)
    for entry in search_plan['manifest']['searches']:
        reference = entry['residual'] or entry['artifact']
        builder.add('search_component', ['residual' if entry['residual'] else 'original', reference['sha256']],
                    search_plan['bodies'].get(reference['sha256'], originals[entry['search_digest']]),
                    ['search', entry['search_digest']], reference=reference)
        component_digests = set(entry['shared_fields'].values()) | {reference['sha256']}
        components = [body['key'] for body in builder.physical.values() if body['sha256'] in component_digests]
        builder.search_original(entry, originals[entry['search_digest']], components,
            [['problem_evidence', 'openness_searches', index] for index, binding in enumerate(bindings)
             if binding['search_digest'] == entry['search_digest']])
    for field, value in evidence.items():
        if field != 'openness_searches':
            builder.member(('problem_evidence', field), value, 'core' if field in _CORE else 'bulk')
    for field, value in projection.items():
        if field != 'problem_evidence':
            builder.member((field,), value, 'core')

    # Enumerate every original use before downgrading a search-response capture.
    captures = {}
    for position, binding in enumerate(bindings):
        for index, source in enumerate(bound_sources[position]):
            for reference, path in _references(source):
                captures.setdefault(reference['sha256'], []).append(dict(search_digest=binding['search_digest'],
                    source_id=source['id'], path=['problem_evidence', 'openness_searches', position,
                                                  'sources', index] + list(path)))
    occurrences = list(_references(logical_packet))
    for position, binding in enumerate(bindings):
        if 'sources' not in binding:
            for index, source in enumerate(bound_sources[position]):
                occurrences.extend(_references(source,
                    ('problem_evidence', 'openness_searches', position, 'sources', index)))
    uses = {}
    for reference, path in occurrences:
        provenance = (len(path) >= 3 and path[:2] == ('problem_evidence', 'openness_searches')
                      and ('sources' in path or 'responses' in path))
        if (len(path) == 3 and path[0] == 'evidence' and path[2] == 'artifact'
                and reference['sha256'] in captures):
            attachment = logical_packet['evidence'][path[1]]
            provenance = not (attachment.get('required_content') or attachment.get('required_display'))
        uses.setdefault(reference['sha256'], []).append(dict(path=list(path),
            use='provenance' if provenance else 'required_content'))
    contents = {}
    for reference, path in occurrences:
        sha256 = reference['sha256']
        if sha256 not in contents:
            try:
                contents[sha256] = artifacts.read(reference)
            except (KeyError, FileNotFoundError) as error:
                raise ResearchError('result_evidence_invalid', 'A referenced body is missing') from error
        content = contents[sha256]
        _require(_matches(content, reference), 'An artifact differs from its descriptor')
        try:
            content.decode('utf-8')
            representation = 'binary' if is_binary_evidence(content, reference['media_type']) else 'utf-8'
        except UnicodeDecodeError:
            representation = 'binary'
        required = sha256 not in captures or any(row['use'] != 'provenance' for row in uses[sha256])
        identity = ['artifact', sha256, representation, reference['media_type']]
        first = digest(['artifact', identity]) not in builder.by_key
        key = builder.add('artifact', identity, content, list(path), reference=reference, required=required,
            representation=representation, uses=uses[sha256] if first else ())
        if first:
            builder.by_key[key]['owners'] = copy.deepcopy(captures.get(sha256, []))
    manifest = dict(protocol=PROTOCOL, logical_digest=digest(logical_packet),
        projection_digest=digest(projection), search_bindings=search_bindings, sources=source_table,
        source_bindings=source_bindings, collections=builder.collections,
        collection_occurrences=builder.collection_occurrences,
        units=copy.deepcopy(builder.units), physical_bodies=list(builder.physical.values()),
        search_delivery=search_plan['manifest'])
    # These required metadata bytes bind source order, multiplicity and reconstruction.
    # The metadata body excludes its own descriptor to avoid a digest cycle.
    builder.add('manifest', ['manifest', PROTOCOL], serialize_record(manifest), ['manifest'], phase='core')
    builder.units.sort(key=lambda unit: (not unit['required'], unit['phase'] != 'core'))
    manifest['units'] = copy.deepcopy(builder.units)
    manifest['physical_bodies'] = sorted(builder.physical.values(),
        key=lambda body: (not body['required'], body['phase'] != 'core'))
    builder.bodies.update(originals)
    return dict(protocol=PROTOCOL, logical_projection=projection, manifest=manifest,
                units=builder.units, bodies=builder.bodies, search_delivery=search_plan['manifest'])


def _merge(spans):
    merged = []
    for start, end in sorted(spans):
        if merged and start <= merged[-1][1]:
            merged[-1][1] = max(merged[-1][1], end)
        else:
            merged.append([start, end])
    return merged


def _sha256(value):
    return isinstance(value, str) and len(value) == 64 and all(char in '0123456789abcdef' for char in value)


def _descriptor(reference):
    try:
        validate_reference(reference)
    except ResearchError as error:
        raise ResearchError('result_evidence_invalid', 'An artifact descriptor is malformed') from error


def _strings(value):
    return isinstance(value, list) and all(isinstance(item, str) and item for item in value)


def _validate_collections(manifest):
    _require(_sha256(manifest.get('logical_digest')) and _sha256(manifest.get('projection_digest'))
             and all(isinstance(manifest.get(key), dict) for key in (
                 'sources', 'source_bindings', 'collections', 'collection_occurrences'))
             and all(isinstance(manifest.get(key), list) for key in ('units', 'search_bindings')),
             'The collection manifest is malformed')
    for unit in manifest['units']:
        _require(isinstance(unit, dict) and _sha256(unit.get('key'))
                 and isinstance(unit.get('kind'), str) and isinstance(unit.get('identity'), list)
                 and isinstance(unit.get('occurrences'), list) and isinstance(unit.get('uses'), list),
                 'A logical unit is malformed')
        _descriptor(unit.get('artifact'))
    for path, keys in manifest['collections'].items():
        _require(isinstance(path, str) and _strings(keys) and all(_sha256(key) for key in keys),
                 'A collection must contain an ordered array of unit keys')
    for path, occurrences in manifest['collection_occurrences'].items():
        _require(isinstance(path, str) and path in manifest['collections'] and isinstance(occurrences, list)
                 and len(occurrences) == len(manifest['collections'][path])
                 and all(isinstance(row, dict) and type(row.get('position')) is int
                         and row['position'] == index and isinstance(row.get('metadata'), dict)
                         for index, row in enumerate(occurrences)),
                 'Collection occurrences must retain their exact positions')
    for key, source in manifest['sources'].items():
        _require(_sha256(key) and isinstance(source, dict) and isinstance(source.get('id'), str)
                 and _sha256(source.get('digest')), 'A source binding is malformed')
    for key, rows in manifest['source_bindings'].items():
        _require(isinstance(key, str) and key in manifest['sources'] and isinstance(rows, list)
                 and all(isinstance(row, dict) and _sha256(row.get('search_digest'))
                         and type(row.get('position')) is int and row['position'] >= 0 for row in rows),
                 'Ordered source associations are malformed')
    for row in manifest['search_bindings']:
        _require(isinstance(row, dict) and isinstance(row.get('record_id'), str)
                 and _sha256(row.get('search_digest')) and isinstance(row.get('formulation'), str)
                 and _strings(row.get('sources')) and all(key in manifest['sources'] for key in row['sources']),
                 'A search binding is malformed')


def _validate_manifest(plan):
    """Validate the inventory and search schemas before resolving any body."""
    _require(isinstance(plan, dict) and plan.get('protocol') == PROTOCOL,
             'The result plan is malformed')
    manifest = plan.get('manifest')
    _require(isinstance(manifest, dict) and manifest.get('protocol') == PROTOCOL
             and isinstance(manifest.get('physical_bodies'), list)
             and isinstance(plan.get('bodies'), dict)
             and all(_sha256(key) and isinstance(value, bytes) for key, value in plan['bodies'].items()),
             'The result manifest or body cache is malformed')
    _canonical(manifest, 'result_evidence_invalid')
    _validate_collections(manifest)
    search = plan.get('search_delivery')
    _require(isinstance(search, dict) and search == manifest.get('search_delivery')
             and type(search.get('schema_version')) is int and search['schema_version'] == 1
             and isinstance(search.get('searches'), list) and isinstance(search.get('shared_fields'), list),
             'The search manifest is malformed or changed')
    physical = {}
    for body in manifest['physical_bodies']:
        _require(isinstance(body, dict) and _sha256(body.get('key')) and _sha256(body.get('sha256'))
                 and body.get('representation') in ('utf-8', 'binary')
                 and isinstance(body.get('media_type'), str) and _strings(body.get('aliases'))
                 and type(body.get('required')) is bool and body.get('phase') in ('core', 'bulk')
                 and ((body['representation'] == 'utf-8' and type(body.get('characters')) is int
                       and body['characters'] >= 0)
                      or (body['representation'] == 'binary' and body.get('characters') is None)),
                 'A physical body is malformed')
        _descriptor(body.get('artifact'))
        _require(body['sha256'] == body['artifact']['sha256']
                 and body['media_type'] == body['artifact']['media_type']
                 and body['key'] == digest([body['sha256'], body['representation'], body['media_type']])
                 and body['key'] not in physical, 'A physical body has an inconsistent or duplicate identity')
        physical[body['key']] = body
    shared = {}
    for row in search['shared_fields']:
        _require(isinstance(row, dict) and isinstance(row.get('field'), str)
                 and isinstance(row.get('owners'), list), 'A shared-field entry is malformed')
        _descriptor(row.get('artifact'))
        shared[(row['field'], row['artifact']['sha256'])] = row['artifact']
        for owner in row['owners']:
            _require(isinstance(owner, dict) and isinstance(owner.get('record_id'), str)
                     and _sha256(owner.get('search_digest')) and _strings(owner.get('formulations')),
                     'A shared-field owner is malformed')
    seen = set()
    for entry in search['searches']:
        _require(isinstance(entry, dict) and isinstance(entry.get('record_id'), str)
                 and _sha256(entry.get('search_digest')) and _strings(entry.get('formulations'))
                 and isinstance(entry.get('shared_fields'), dict) and 'residual' in entry,
                 'A search entry is malformed')
        _descriptor(entry.get('artifact'))
        _require(entry['artifact']['sha256'] == entry['search_digest'] and entry['search_digest'] not in seen,
                 'A search has an inconsistent or duplicate identity')
        seen.add(entry['search_digest'])
        if entry['residual'] is not None:
            _descriptor(entry['residual'])
        _require((entry['residual'] is not None) == bool(entry['shared_fields'])
                 and all(isinstance(field, str) and _sha256(sha256) and (field, sha256) in shared
                         for field, sha256 in entry['shared_fields'].items()),
                 'A search has malformed shared-field or residual bindings')
        references = ([entry['residual']] + [shared[(field, sha256)]
                      for field, sha256 in entry['shared_fields'].items()]
                      if entry['residual'] is not None else [entry['artifact']])
        for reference in references:
            key = digest([reference['sha256'], 'utf-8', reference['media_type']])
            _require(key in physical and physical[key]['artifact'] == reference,
                     'A search component is missing from the physical inventory')
    try:
        manifest_digest = digest(manifest)
    except (TypeError, ValueError) as error:
        raise ResearchError('result_evidence_invalid', 'The manifest contains invalid JSON values') from error
    return physical, manifest_digest


def _json_body(content):
    try:
        value = json.loads(content.decode('utf-8'))
        _require(serialize_record(value) == content, 'A search body is not canonical JSON')
    except (UnicodeError, ValueError, TypeError) as error:
        raise ResearchError('result_evidence_invalid', 'A search body is not canonical JSON') from error
    return value


def _resolve_searches(plan, resolve):
    """Check residual schemas and exact reconstruction even without delivery credit."""
    shared = {row['artifact']['sha256']: row['artifact'] for row in plan['search_delivery']['shared_fields']}
    originals = {}
    for entry in plan['search_delivery']['searches']:
        content = resolve(entry['artifact'])
        original = _json_body(content)
        _require(isinstance(original, dict) and original.get('id') == entry['record_id'],
                 'An original search differs from its bound record')
        originals[entry['search_digest']] = content
        if entry['residual'] is not None:
            envelope = _json_body(resolve(entry['residual']))
            _require(isinstance(envelope, dict) and isinstance(envelope.get('fields'), dict)
                     and envelope.get('record_id') == entry['record_id']
                     and envelope.get('search_digest') == entry['search_digest']
                     and envelope.get('shared_fields') == entry['shared_fields']
                     and not set(envelope['fields']).intersection(entry['shared_fields']),
                     'A search residual is malformed or differs from its binding')
            fields = {field: _json_body(resolve(shared[sha256]))
                      for field, sha256 in entry['shared_fields'].items()}
            _require(serialize_record(dict(envelope['fields'], **fields)) == content,
                     'The search components do not reconstruct the bound original')
    return originals


def _search_spans(plan, physical, coverage, originals, resolved):
    """Map delivered value intervals through exact canonical structural offsets."""
    by_digest = {body['sha256']: body for body in physical.values() if body['representation'] == 'utf-8'}
    mappings = []
    for entry in plan['search_delivery']['searches']:
        original = json.loads(originals[entry['search_digest']])
        for field in sorted(original):
            if field in entry['shared_fields']:
                sha256 = entry['shared_fields'][field]
                offset = 0
            elif entry['residual']:
                sha256 = entry['residual']['sha256']
                envelope = json.loads(resolved[sha256])
                offset, _ = locate_value_span(envelope, ('fields', field))
            else:
                sha256 = entry['search_digest']
                offset, _ = locate_value_span(original, (field,))
            body = by_digest[sha256]
            original_start, original_end = locate_value_span(original, (field,))
            for start, end in coverage.get(body['key'], []):
                first = max(start, offset)
                last = min(end, offset + original_end - original_start)
                if first < last:
                    mappings.append(dict(search_digest=entry['search_digest'], record_id=entry['record_id'],
                        field=field, body=body['key'], component_start=first, component_end=last,
                        original_start=original_start + first - offset, original_end=original_start + last - offset))
    return mappings


def verify_result_evidence(plan, authenticated_deliveries, artifacts):
    """Reconstruct only fully covered searches from trusted observed request text.

    authenticated_deliveries is the mandatory T203 authentication hook described
    above, not a boolean, receipt dictionary or a list supplied by a reviewer.
    An invalid observed row raises. Authentic incomplete coverage earns no whole
    search credit. Returned spans retain precise component coordinates for the
    integration owner's excerpt mapping; they never grant unbound alias credit.
    """
    _require(callable(authenticated_deliveries),
             'Result delivery requires an authenticated observation reader')
    physical, manifest_digest = _validate_manifest(plan)
    resolved = {}

    def resolve(reference):
        sha256 = reference['sha256']
        if sha256 not in resolved:
            content = plan['bodies'].get(sha256)
            if content is None:
                try:
                    content = artifacts.read(reference)
                except (KeyError, FileNotFoundError) as error:
                    raise ResearchError('result_evidence_invalid', 'A referenced body is missing') from error
            _require(_matches(content, reference), 'The component bytes changed')
            resolved[sha256] = content
        _require(_matches(resolved[sha256], reference), 'The body descriptor changed')
        return resolved[sha256]

    originals = _resolve_searches(plan, resolve)
    coverage, receipts = {}, {}
    turns = authenticated_deliveries(artifacts)
    _require(isinstance(turns, (list, tuple)), 'Authenticated observations must be a sequence')
    for turn in turns:
        _canonical(turn, 'result_evidence_invalid')
        _require(isinstance(turn, dict) and turn.get('manifest_digest') == manifest_digest
                 and all(isinstance(turn.get(key), str) and turn[key] for key in _TURN_BINDINGS),
                 'An authenticated turn is not bound to this result projection')
        _require(isinstance(turn.get('deliveries'), list), 'Observed deliveries must be an array')
        for row in turn['deliveries']:
            _require(isinstance(row, dict) and isinstance(row.get('body'), str)
                     and _sha256(row.get('sha256')) and row.get('representation') == 'utf-8'
                     and type(row.get('start')) is int and type(row.get('end')) is int
                     and isinstance(row.get('text'), str), 'An observed delivery is malformed')
            body = physical.get(row.get('body'))
            _require(body is not None and row.get('sha256') == body['sha256']
                     and row.get('representation') == body['representation'] == 'utf-8',
                     'An observed body or representation differs from its inventory')
            content = resolve(body['artifact'])
            try:
                text = content.decode('utf-8')
            except UnicodeError as error:
                raise ResearchError('result_evidence_invalid', 'An observed text body is not UTF-8') from error
            _require(len(text) == body['characters'], 'A component has an incorrect character count')
            start, end = row['start'], row['end']
            _require(type(start) is int and type(end) is int and 0 <= start < end <= len(text)
                     and row['text'] == text[start:end], 'An observed interval differs from the component bytes')
            coverage.setdefault(body['key'], []).append((start, end))
            receipts.setdefault(body['key'], []).append(dict(
                {key: turn[key] for key in _TURN_BINDINGS}, start=start, end=end, sha256=body['sha256']))
    delivered = {}
    for key, spans in coverage.items():
        body = physical[key]
        merged = _merge(spans)
        coverage[key] = merged
        if merged == [[0, body['characters']]]:
            delivered[body['sha256']] = dict(content=resolved[body['sha256']], deliveries=receipts[key])
    return dict(searches=verify_search_deliveries(plan['search_delivery'], delivered, originals), coverage=coverage,
                search_spans=_search_spans(plan, physical, coverage, originals, resolved))
