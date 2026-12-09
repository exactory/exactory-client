"""T904 regressions for slate declarations and further-area final prompts."""
from __future__ import annotations

import copy
from dataclasses import replace
import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from ci import capacity_packet_inventory as packet_guard
from research_harness import bar_sources, review_parts as legacy, review_parts_v3 as parts
from research_harness import review_prompt_paragraphs as paragraphs
from research_harness import review_protocol as protocol, review_route_capacity as capacity
from research_harness.artifacts import ArtifactStore
from test_review_parts_v3 import make_packet
from test_review_route_capacity import build_route
import test_slate_delivery as slate_fixtures


AREAS_VERSION = 'exactory-problem-areas-v3'
BASE = dict(orchestration='problem_creation')
AREAS_TEXT = (
    "The further areas of this record were delivered as units in the reading turns of this series. "
    "Find them through their inventory handles and retained cards. Their reasons are the author's "
    "descriptions and are not evidence of value.\n\n"
    "For a bar, state the standard of the record's subject class and each further area separately. "
    "Address the six bar questions for each area: active work, nearby problems, substantial advances, "
    "levels of significance and comparative priority, uninteresting questions, and questions opened by "
    "refutations. Use delivered sources of that area. Identify any area whose standard the evidence "
    "does not establish. In a refreshed bar, retain the earlier standards that still apply and give "
    "the resulting standards in full.\n\n"
    "For a result review, judge each relation, earlier statement and alternative by the standard of "
    "its own area. Identify that area and explain its contribution in value.rubric_evidence. Give each "
    "grade in value.rubric by the standard of the record's subject class. A contribution in a further "
    "area counts only to the extent established by evidence and that area's standard. A missing area "
    "standard remains a limitation. No item, level or threshold changes.\n\n"
    "A page answers only its assigned targets. A closing turn answers only its closing fields and "
    "does not rewrite page judgments.")


def slate_declaration_entries(registry):
    """Return the exact D5 entries for the integration owner's shared registry.

    These declarations are applied only to a private copy in these tests. The
    shared schema and its source certificates belong to the integration lane.
    Apply ordinary and session members only to ordinary_protocols.
    Apply independent_members only to the independent source protocol.
    """
    def resolve(declaration):
        while '$ref' in declaration:
            declaration = registry['definitions'][declaration['$ref']]
        return copy.deepcopy(declaration)

    def object_fields(*names):
        return {'class': 'fixed', 'members': {name: {'class': 'fixed'} for name in names}}

    fixture = 'slate/exactory-problem-review-v2'

    def collection(items, quantity='units'):
        return dict(bound=dict(field_class=dict(characters=256, unit_rule='each_entry')),
                    **{'class': 'collection'}, entry='Q2', fixture=fixture, grows=True,
                    items=items, quantity=quantity, sample='x')

    def bounded_copy(declaration, row):
        """Expand shared shapes and bind growing members to their destination."""
        result = resolve(declaration)
        if result.get('grows') or 'field_class' in result.get('bound', {}):
            result.update(bound=dict(field_class={key: value for key, value in row.items() if key != 'class'}),
                          fixture=fixture, **{'class': row['class']})
        for name, child in result.get('members', {}).items():
            result['members'][name] = bounded_copy(child, row)
        for name in ('items', 'values'):
            if name in result:
                result[name] = bounded_copy(result[name], row)
        return result

    collection_row = dict(characters=256, unit_rule='each_entry', **{'class': 'collection'})
    session_row = dict(characters=256, unit_rule='stored_plan', **{'class': 'carried'})
    independent = registry['roles']['slate']['protocols']['exactory-independent-review-sources-v2']['members']
    ordinary = {name: copy.deepcopy(independent[name]) for name in (
        'bar_ids', 'bars', 'historical_reviews', 'own_bars', 'pending_source_requests', 'route_capacity',
        'source_artifacts', 'source_inventory')}
    source = resolve(registry['roles']['adjudicator']['protocols']['exactory-problem-review-v2']
                     ['members']['current_source_delivery'])
    source = resolve(source['members']['sources'])['items']
    source['members']['request'] = resolve(source['members']['request'])
    source['members']['request']['members']['id'] = {'class': 'fixed'}
    abstract_descriptor = object_fields('sha256', 'size', 'media_type')
    abstract_descriptor['members']['location'] = collection({'class': 'fixed'})
    provenance = object_fields('source_id', 'provider', 'captured_at', 'capture_method', 'origin_verified')
    provenance['members'].update(original_descriptor=abstract_descriptor,
                                 validation_error=object_fields('code', 'message'))
    locator = object_fields('type', 'index', 'identifier', 'pointer', 'page_index', 'record_index')
    locator['members']['fields'] = dict(**{'class': 'fixed'}, members={
        name: object_fields('start', 'end') for name in (
            'id', 'title', 'authors', 'abstract', 'publication_date', 'category', 'aliases', 'references',
            'type', 'version')})
    identity_provenance = copy.deepcopy(provenance)
    identity_provenance['members'].update(identifier={'class': 'fixed'}, work_id={'class': 'fixed'},
                                         relation={'class': 'fixed'}, locator=locator)
    abstract = object_fields('source_id', 'assertion_id', 'version', 'representation', 'completeness', 'reusable')
    abstract['members'].update(artifact_descriptor=abstract_descriptor, provenance=provenance,
                               validation_error=object_fields('code', 'message'))
    related = object_fields('version_id', 'work_id', 'version', 'identity_status', 'reusable')
    related['members'].update(identity_provenance=collection(identity_provenance), abstracts=collection(abstract))
    ambiguity = object_fields('identifier')
    ambiguity['members'].update(families=collection({'class': 'fixed'}),
                                doi_identities=collection({'class': 'fixed'}))
    source['members'].update(abstract_candidates=collection(related), identity_ambiguities=collection(ambiguity),
        candidate_source_deltas=collection(object_fields(
            'version_id', 'inventory_capture_digest', 'current_capture_digest', 'changed')))
    source = bounded_copy(source, collection_row)
    bar = resolve(resolve(ordinary['bars'])['items'])
    bar['members']['record_reference'] = {'$ref': 'value_evidence_reference'}
    value = resolve(bar['members']['value'])
    evidence = resolve(value['members']['evidence'])
    evidence['items'] = resolve(evidence['items'])
    descriptor = resolve({'$ref': 'field_6ae09b21b9cd'})
    descriptor['members']['location'] = resolve(descriptor['members']['location'])
    descriptor['members']['location'].update(
        **{'class': 'collection'}, bound=dict(field_class=dict(characters=256, unit_rule='each_entry')),
        fixture=fixture)
    evidence['items']['members']['artifact_descriptor'] = descriptor
    value['members']['evidence'] = evidence
    bar['members']['value'] = value
    for name in ('bars', 'own_bars'):
        ordinary[name] = bounded_copy(dict(resolve(ordinary[name]), items=bar), collection_row)
    entry = object_fields('version_id', 'depth')
    entry['members'].update(candidate_ids={'class': 'collection', 'items': {'class': 'fixed'}},
                            delivery={'$ref': 't904_text_source_delivery'})
    delivery = dict(**{'class': 'fixed'}, bound=dict(field_class=dict(characters=1000, overflow_unit=True)),
                    members=dict(protocol={'class': 'fixed'}, cited_works=collection(entry, 'sources')))
    descriptor = dict(handle={'class': 'reference'}, sha256={'class': 'reference'},
                      characters={'class': 'fixed'})
    # The wire holds a bounded collection summary. Its entries travel as units.
    wire = object_fields('protocol')
    wire['bound'] = copy.deepcopy(delivery['bound'])
    wire['members'].update(copy.deepcopy(descriptor))
    wire['members']['cited_works'] = dict(**{'class': 'fixed'}, members=dict(
        copy.deepcopy(descriptor), entries={'class': 'fixed'}))
    session_delivery = copy.deepcopy(delivery)
    session_delivery['members'].update(copy.deepcopy(descriptor))
    session_delivery['members']['cited_works']['members'] = copy.deepcopy(wire['members']['cited_works']['members'])
    continuation = copy.deepcopy(source)
    continuation['members']['request']['members'].update(page={'class': 'fixed'}, query={'class': 'fixed'})
    inventory = resolve(ordinary['source_inventory'])
    continuation['members'].update(page=resolve(inventory['members']['first_page']),
                                    turn=object_fields('assignment_id', 'attempt_id'))
    candidate = object_fields('id', 'digest', 'statement', 'observation')
    candidate['members'].update(source=object_fields('kind', 'reference'),
        neighbours={'class': 'collection', 'items': {'class': 'fixed'}},
        potential=object_fields('priority', 'readiness'))
    candidate['members']['source']['members']['evidence'] = {
        'class': 'collection', 'items': {'$ref': 'value_evidence_reference'}}
    candidate['members']['potential']['members']['significance'] = object_fields('B1', 'B2')
    ordinary.update(area={'class': 'fixed'}, field={'class': 'fixed'}, candidate_set_digest={'class': 'reference'},
        candidates=collection(candidate), material_objections=collection(object_fields('id', 'claim')),
        place_review=object_fields('protocol'), source_deliveries=collection(continuation),
        slate_delivery={'$ref': 't904_slate_delivery_logical'})
    ordinary['source_deliveries'] = bounded_copy(ordinary['source_deliveries'], collection_row)
    independent_members = {name: copy.deepcopy(member) for name, member in ordinary.items() if name in independent}
    wire_members = copy.deepcopy(registry['roles']['slate']['wire_variants']['parts-v3']['schema']['members'])
    session_delivery['members']['cited_works']['items']['members']['delivery'] = source
    wire_members['slate_delivery'] = bounded_copy(session_delivery, session_row)
    binding = copy.deepcopy(registry['definitions']['session_v4_binding'])
    binding['members']['frame'] = dict(**{'class': 'fixed'}, members=wire_members)
    return dict(definitions=dict(t904_text_source_delivery=source,
                                 t904_slate_delivery_logical=delivery,
                                 t904_slate_delivery_wire=wire, t904_slate_session_binding=binding),
                ordinary_members=ordinary, ordinary_protocols=('exactory-problem-review-v2',),
                independent_members=independent_members,
                wire_members=dict(slate_delivery={'$ref': 't904_slate_delivery_wire'}),
                session_members={name: {'$ref': 't904_slate_session_binding'}
                                 for name in ('session_turn', 'session_final', 'session_combine')})


def integrated_packet_registry():
    """Apply the proposed D5 and D6 entries without changing the shared fixture."""
    registry = copy.deepcopy(packet_guard.read_packet_registry())
    additions = slate_declaration_entries(registry)
    registry['definitions'].update(additions['definitions'])
    protocols = registry['roles']['slate']['protocols']
    for name in additions['ordinary_protocols']:
        protocols[name]['members'].update(copy.deepcopy(additions['ordinary_members']))
        protocols[name]['members'].update(copy.deepcopy(additions['session_members']))
    protocols[bar_sources.PROTOCOL]['members'].update(copy.deepcopy(additions['independent_members']))
    registry['roles']['slate']['wire_variants']['parts-v3']['schema']['members'].update(
        copy.deepcopy(additions['wire_members']))
    registry['roles']['result']['wire_variants']['parts-v3']['schema']['members'][paragraphs.CONDITIONS] = {
        'class': 'fixed', 'bound': {'field_class': {'characters': 1000, 'overflow_unit': True}},
        'items': {'class': 'fixed'}}
    return registry


class SlateDeclarationTests(unittest.TestCase):
    def test_integrated_slate_bounds_pass_the_real_inventory_validator(self):
        from ci.capacity_guard import read_matrix

        registry = integrated_packet_registry()
        self.assertEqual(packet_guard.inspect_member_bounds(registry, read_matrix()), [])

    def test_independent_source_protocol_keeps_its_runtime_member_rows(self):
        from research_harness.review_field_classes import FIELD_CLASSES

        registry = integrated_packet_registry()
        for name, schema in registry['roles']['slate']['protocols'].items():
            with self.subTest(protocol=name):
                self.assertEqual(set(schema['members']) - set(FIELD_CLASSES['slate'][name]), set())
        independent = registry['roles']['slate']['protocols'][bar_sources.PROTOCOL]
        self.assertNotIn('slate_delivery', independent['members'])

    def test_abstract_delivery_declares_related_versions_at_every_depth(self):
        from test_doi_alias_discovery import AliasDiscoveryTests

        case = AliasDiscoveryTests()
        case.setUp()
        self.addCleanup(case.doCleanups)
        donor, requested = case.pair(oa_abstract=True, doi_abstract=True)
        case.pair(('openalex:W999999', requested), oa_abstract=True)
        case.mapped(donor, aliases=['doi:10.1234/other'])
        registry = integrated_packet_registry()
        for form in ('captured', 'corrupt_abstract', 'missing_provenance'):
            records = copy.deepcopy(case.store.snapshot()['records'])
            abstract = records['work'][donor]['abstracts'][0]
            if form == 'corrupt_abstract':
                abstract['artifact']['size'] += 1
            elif form == 'missing_provenance':
                del records['source'][abstract['source_id']]
            delivery = bar_sources._source(records, case.artifacts, dict(
                id='cited-abstract', kind='source', version_id=requested, depth='abstract'), {})
            self.assertTrue(delivery['abstract_candidates'])
            self.assertTrue(delivery['identity_ambiguities'])
            self.assertTrue(delivery['candidate_source_deltas'])
            packet = dict(protocol='exactory-problem-review-v2', slate_delivery=dict(
                protocol=slate_fixtures.DELIVERY_PROTOCOL, cited_works=[dict(
                    version_id=requested, depth='abstract', candidate_ids=['candidate-1'], delivery=delivery)]))
            with self.subTest(form=form):
                self.assertEqual(packet_guard.validate_packet('slate', packet, registry), [])
                self.assert_closed_objects(packet, registry)

    def assert_closed_objects(self, packet, registry):
        """Reject an extra member in each object of a production delivery."""
        def visit(value, path):
            if isinstance(value, dict):
                yield path
                for name, child in value.items():
                    yield from visit(child, path + (name,))
            elif isinstance(value, list):
                for index, child in enumerate(value):
                    yield from visit(child, path + (index,))

        for path in visit(packet, ()):
            with self.subTest(path=path):
                invalid = json.loads(json.dumps(packet))
                value = invalid
                for component in path:
                    value = value[component]
                value['unexpected'] = True
                failures = packet_guard.validate_packet('slate', invalid, registry)
                self.assertEqual(len(failures), 1, failures)
                self.assertIn('unexpected has no declaration', failures[0])

    def test_continuation_declares_source_page_and_already_delivered_replies(self):
        case = slate_fixtures.SlateDeliveryCase()
        case.setUp()
        self.addCleanup(case.doCleanups)
        version = case.prepare_cited_slate()
        records = case.read_records()
        logical = protocol.build_packet(records, case.artifacts, None, 'slate', 'first')
        registry = integrated_packet_registry()
        source_request = dict(id='body', kind='source', version_id=version, depth='fulltext')
        body = records['work'][version]['fulltexts'][0]['text']
        delivered = {body['sha256']: dict(assignment_id='earlier', attempt_id='earlier-attempt',
                                        order=0, is_complete_delivery=True)}
        variants = (
            ('source', source_request, {}, 'delivered'),
            ('inventory_page', dict(id='page', kind='inventory_page', page=0), {}, 'delivered'),
            ('inventory_query', dict(id='query', kind='inventory_query', query=version, page=0), {}, 'delivered'),
            ('already_delivered', source_request, delivered, 'already_delivered'))
        for name, request, bodies, status in variants:
            continued = bar_sources.continuation(records, case.artifacts, logical,
                dict(stage='slate', source_requests=[request], value=dict(status='unresolved'), support=None),
                delivered_bodies=bodies)
            self.assertEqual(continued['source_deliveries'][0]['status'], status)
            for protocol_name in (logical['protocol'], bar_sources.PROTOCOL):
                packet = dict(protocol=protocol_name, source_deliveries=continued['source_deliveries'])
                with self.subTest(variant=name, protocol=protocol_name):
                    self.assertEqual(packet_guard.validate_packet('slate', packet, registry), [])
                    self.assert_closed_objects(packet, registry)

    def test_real_slate_packets_validate_and_reject_undeclared_nested_members(self):
        from codex_route_fixtures import record_codex_route
        from research_harness import review_session_v4 as session
        from test_review_session_v4_turns import ProbeClock

        case = slate_fixtures.SlateDeliveryCase()
        case.setUp()
        self.addCleanup(case.doCleanups)
        case.prepare_cited_slate()
        logical = protocol.build_packet(case.read_records(), case.artifacts, None, 'slate', 'first')
        self.assertEqual(len(logical['candidates']), 1)
        self.assertEqual(len(logical['slate_delivery']['cited_works']), 1)
        ordinary = protocol.canonical_prompt('slate', **BASE)
        v3 = parts.prepare_packet(case.read_records(), case.artifacts,
            dict(id='slate-parts', role='slate', context={}), build_route(), logical, ordinary, [],
            ordinary_needs_parts=True, base_prompt_parameters=BASE)
        self.assertIsNotNone(v3)
        with patch.object(protocol, 'datetime', ProbeClock):
            record_codex_route(case, 'v4-route', model='gpt-6-astra', output_tokens=128000)
        with patch.object(protocol, 'NEW_SESSION_RULES', (session.PROTOCOL,)):
            head = case.mutate(protocol.record_assignment, dict(id='slate-v4', route_id='v4-route',
                dossier_id=None, role='slate', reviewer_id='first', author_id='problem-author', context={}))['result']
        _, v4 = case.read_assignment(head['id'])
        registry = integrated_packet_registry()
        delivery = logical['slate_delivery']['cited_works'][0]['delivery']
        self.assertLessEqual(set(delivery), set(registry['definitions']['t904_text_source_delivery']['members']))
        self.assertTrue(all(row['media_type'].startswith('text/') for row in delivery['evidence']))
        for name, packet in (('ordinary', logical), ('session-v4', v4), ('parts-v3', v3)):
            with self.subTest(form=name):
                request_limit = capacity.describe_route_capacity(build_route())['input_text_characters']['value']
                failures = packet_guard.validate_packet('slate', packet, registry,
                                                        request_limit_characters=request_limit)
                self.assertEqual(failures, [], '\n'.join(failures))
                invalid = copy.deepcopy(packet)
                frame = invalid['session_turn']['frame'] if name == 'session-v4' else invalid
                frame['slate_delivery']['unexpected'] = True
                failures = packet_guard.validate_packet('slate', invalid, registry,
                                                        request_limit_characters=request_limit)
                self.assertEqual(len(failures), 1, failures)
                self.assertIn('slate_delivery.unexpected has no declaration', failures[0])


class FurtherAreaTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.artifacts = ArtifactStore(Path(directory.name))
        self.route = build_route()

    def prepare(self, *, areas=True):
        logical = make_packet(1, 100)
        if areas:
            logical['problem_areas'] = [dict(area='math.CO', reason='The statement counts finite objects.')]
        ordinary = protocol.canonical_prompt('result', **BASE)
        packet = parts.prepare_packet({}, self.artifacts, dict(id='area-series', role='result', context={}),
            self.route, logical, ordinary, [], ordinary_needs_parts=True, base_prompt_parameters=BASE)
        self.assertIsNotNone(packet)
        plan = capacity.read_chain_capacity_plan(self.artifacts,
            dict(capacity_plan=packet[capacity.CAPACITY_REQUEST_KEY]['plan']))
        inventory = parts._read_value(self.artifacts, packet[legacy.KEY]['inventory'])
        return packet, plan, inventory

    def test_new_series_delivers_areas_paragraph_in_final_page_and_closing(self):
        packet, plan, inventory = self.prepare()
        for role in ('bar', 'result'):
            for form in (None, 'page', 'closing'):
                with self.subTest(role=role, form=form):
                    final = self.frame(packet, plan, inventory, 'final', form)
                    final['role'] = role
                    prompt = legacy.build_packet_prompt(role, BASE, final)
                    self.assertIn(AREAS_VERSION, prompt['parameters'].get(paragraphs.PARAMETER, []))
                    self.assertEqual(prompt['text'].count(AREAS_TEXT), 1)
                    self.assertIn('areas', final[paragraphs.CONDITIONS])

    def frame(self, packet, plan, inventory, kind, form=None):
        frame = parts._build_frame(self.route, inventory, plan, kind)
        frame[legacy.KEY] = dict(packet[legacy.KEY], kind=kind)
        if form:
            frame[legacy.KEY]['final_form'] = form
        return frame

    def test_new_plan_pins_areas_version_and_reserves_only_final_forms(self):
        packet, plan, inventory = self.prepare()
        _, no_areas, no_inventory = self.prepare(areas=False)
        self.assertEqual(plan.get('prompt_contracts'), dict(protocol='exactory-review-prompt-contracts-v1',
                                                         paragraph_versions=[AREAS_VERSION]))
        self.assertNotIn('prompt_contracts', no_areas)
        for kind in ('read', 'combine', 'check', 'final'):
            with self.subTest(kind=kind):
                from research_harness import review_field_classes as fields
                def reservation(value, source):
                    frame = value['frame'][kind]
                    bare = fields.describe_role_frame(self.route, 'result', source['frame_source'], [kind],
                                                      unit_fields=frame['unit_fields'])[kind]
                    return (frame['fields'][fields.FRAME_DESCRIPTOR_FIELD]
                            - bare[fields.FRAME_DESCRIPTOR_FIELD])
                expected = (len('\n\n' + AREAS_TEXT)
                            + capacity.measure_capacity_value(self.route, {paragraphs.CONDITIONS: ['areas']})
                            if kind == 'final' else 0)
                self.assertEqual(reservation(plan, inventory) - reservation(no_areas, no_inventory), expected)
                frame = self.frame(packet, plan, inventory, kind)
                prompt = legacy.build_packet_prompt('result', BASE, frame)
                self.assertLessEqual(len(prompt['text']), reservation(plan, inventory))
                if kind != 'final':
                    self.assertNotIn('areas', frame.get(paragraphs.CONDITIONS, []))
                    self.assertNotIn(AREAS_VERSION, prompt['parameters'].get(paragraphs.PARAMETER, []))

    def test_old_and_unselected_plans_keep_legacy_final_prompts(self):
        packet, plan, inventory = self.prepare()
        for contract in (None, dict(protocol='exactory-review-prompt-contracts-v1', paragraph_versions=[]),
                         dict(protocol='unrecognized', paragraph_versions=[AREAS_VERSION])):
            retained = copy.deepcopy(plan)
            retained.pop('prompt_contracts', None)
            if contract is not None:
                retained['prompt_contracts'] = contract
            frozen = copy.deepcopy(retained)
            for form in (None, 'page', 'closing'):
                with self.subTest(contract=contract, form=form):
                    frame = self.frame(packet, retained, inventory, 'final', form)
                    prompt = legacy.build_packet_prompt('result', BASE, frame)
                    self.assertNotIn('areas', frame.get(paragraphs.CONDITIONS, []))
                    self.assertNotIn(AREAS_VERSION, prompt['parameters'].get(paragraphs.PARAMETER, []))
            self.assertEqual(retained, frozen)

    def test_saved_contract_does_not_follow_a_later_registry_default(self):
        packet, plan, inventory = self.prepare()
        newer = tuple(replace(paragraph, versions=paragraph.versions + (
            ('exactory-problem-areas-future', '\n\nA later areas rule.'),))
            if paragraph.name == 'areas' else paragraph for paragraph in paragraphs.PARAGRAPHS)
        with patch.object(paragraphs, 'PARAGRAPHS', newer), patch.dict(paragraphs.VERSION_FORMS,
                {'exactory-problem-areas-future': (paragraphs.PARTS_V3_FINAL_FORM,)}):
            final = self.frame(packet, plan, inventory, 'final')
            prompt = legacy.build_packet_prompt('result', BASE, final)
            self.assertIn(AREAS_VERSION, prompt['parameters'].get(paragraphs.PARAMETER, []))
            self.assertNotIn('exactory-problem-areas-future', prompt['parameters'].get(paragraphs.PARAMETER, []))

    def test_full_unmarked_final_retains_the_legacy_areas_version(self):
        logical = make_packet(0)
        logical['problem_areas'] = [dict(area='math.CO', reason='Counting.')]
        logical[legacy.KEY] = dict(protocol=parts.PROTOCOL, adapter='problem_result', kind='final', capacity={})
        selected = paragraphs.select_prompt_parameters('result', logical)
        self.assertEqual(selected[paragraphs.PARAMETER], ['exactory-problem-areas-v1'])

    def test_no_areas_keeps_the_existing_reservation_and_final_prompts(self):
        packet, plan, inventory = self.prepare(areas=False)
        self.assertEqual(parts.measure_turn_prompts('result', BASE, 'problem_result', packet=make_packet(0)),
                         parts.measure_turn_prompts('result', BASE, 'problem_result'))
        for form in (None, 'page', 'closing'):
            with self.subTest(form=form):
                final = self.frame(packet, plan, inventory, 'final', form)
                prompt = legacy.build_packet_prompt('result', BASE, final)
                self.assertNotIn(AREAS_VERSION, prompt['parameters'].get(paragraphs.PARAMETER, []))
