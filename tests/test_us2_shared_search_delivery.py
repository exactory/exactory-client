"""Small result projection regressions with exact search reconstruction."""

from __future__ import annotations

import copy
import importlib
import importlib.util
import json
import unittest

from research_harness.artifacts import describe_artifact
from research_harness.errors import ResearchError
from research_harness.evidence import digest
from research_harness.problem_openness import serialize_record
from research_harness.review_search_delivery import rebuild_search_record


class MemoryArtifacts:
    def __init__(self):
        self.bodies = {}
        self.reads = []

    def add(self, content, media_type='application/json'):
        reference = describe_artifact(content, media_type)
        self.bodies[reference['sha256']] = content
        return reference

    def read(self, reference):
        self.reads.append(reference['sha256'])
        return self.bodies[reference['sha256']]


class SharedSearchDeliveryTests(unittest.TestCase):
    def setUp(self):
        self.artifacts = MemoryArtifacts()
        provenance = self.artifacts.add(b'{"response":1}')
        dual = self.artifacts.add(b'<feed>two</feed>', 'application/atom+xml')
        self.sources = [dict(id='source-a', artifact=provenance), dict(id='source-b', artifact=dual)]
        self.searches = [dict(id=name, purpose='purpose-' + name, question='question-' + name,
            impact=index, responses=[dict(source_id='source-b'), dict(source_id='source-a'),
                                    dict(source_id='source-b')],
            dispositions=[dict(work='work-a', reason='A short exact reason.')], queries=['query'])
            for index, name in enumerate(('search-a', 'search-b'))]
        self.bindings = [dict(formulation='form-' + str(index), search_digest=digest(search),
            search=search, sources=[self.sources[1], self.sources[0], self.sources[1]])
            for index, search in enumerate(self.searches)]
        # Repeated bindings and assessment entries have independent collection positions.
        self.bindings.append(copy.deepcopy(self.bindings[0]))
        references = [dict(kind='record', record_kind='literature_search', id=search['id'],
            digest=digest(search), record=search, reason='Retain this reference field.')
            for search in self.searches]
        self.packet = dict(kind='result', problem_evidence=dict(
            claim=dict(id='claim-a', statement='A claim.'), openness_searches=self.bindings,
            assessment_evidence=[references[0], copy.deepcopy(references[0]), references[1]],
            readings=[dict(id='reading-a', version_id='work-a-v1', artifact=dual)]))
        self.records = {'source': {source['id']: source for source in self.sources}}

    def module(self):
        name = 'research_harness.review_result_evidence_v1'
        self.assertIsNotNone(importlib.util.find_spec(name),
                             'The prospective result evidence projection is missing')
        return importlib.import_module(name)

    def plan(self):
        return self.module().plan_result_evidence(self.records, self.artifacts, self.packet)

    def observed(self, plan):
        """Model the trusted command edge with immutable authenticated observations.

        The integration owner supplies the v5 assignment/selected-attempt/request/
        output/packet/inventory/plan authenticator. These pure tests freeze its
        observed rows, then exercise projection validation without a stored chain.
        """
        deliveries = []
        for body in plan['manifest']['physical_bodies']:
            if body['representation'] != 'utf-8':
                continue
            text = plan['bodies'][body['sha256']].decode('utf-8')
            deliveries.append(dict(body=body['key'], sha256=body['sha256'],
                representation='utf-8', start=0, end=len(text), text=text))
        turn = dict(manifest_digest=digest(plan['manifest']), assignment_id='assignment-a',
            attempt_id='attempt-a', request_sha256=digest('request'), output_sha256=digest('output'),
            packet_sha256=digest('packet'), inventory_sha256=digest('inventory'), plan_sha256=digest('plan'),
            deliveries=deliveries)
        frozen = copy.deepcopy(turn)

        def authenticate(artifacts):
            self.assertIs(artifacts, self.artifacts)
            if {key: value for key, value in turn.items() if key != 'deliveries'} != {
                    key: value for key, value in frozen.items() if key != 'deliveries'}:
                raise ResearchError('review_invocation_unverified', 'The receipt is forged')
            return [copy.deepcopy(turn)]

        return turn, authenticate

    def test_shared_bodies_reconstruct_originals_preserve_order_and_match_openness(self):
        before = copy.deepcopy((self.records, self.packet, self.artifacts.bodies))
        plan = self.plan()
        self.assertEqual(before, (self.records, self.packet, self.artifacts.bodies))
        self.assertEqual(plan, self.plan())
        self.assertEqual(plan['protocol'], 'result-review-evidence-v1')
        self.assertEqual(digest(plan['manifest']),
                         '6ee4b344828c2297e75cb5268cecb80987efd1c3e748023739c7d56d68c51d87')
        from research_harness.openness_reading_v7 import plan_inventory
        openness = plan_inventory([], {}, search_bindings=self.bindings)
        self.assertEqual(plan['search_delivery'], openness['inventory']['search_delivery'])
        manifest = plan['search_delivery']
        physical = plan['manifest']['physical_bodies']
        for field in manifest['shared_fields']:
            self.assertEqual(sum(body['sha256'] == field['artifact']['sha256']
                                 and body['representation'] == 'utf-8' for body in physical), 1)
        for entry, original in zip(manifest['searches'], self.searches):
            residual = plan['bodies'][entry['residual']['sha256']]
            fields = json.loads(residual)['fields']
            for key in ('id', 'purpose', 'question', 'impact'):
                self.assertEqual(fields[key], original[key])
            rebuilt = rebuild_search_record(entry, residual,
                {field: plan['bodies'][sha256] for field, sha256 in entry['shared_fields'].items()},
                serialize_record(original))
            self.assertEqual(rebuilt, serialize_record(original))
        projected = plan['logical_projection']['problem_evidence']
        self.assertEqual(len(projected['assessment_evidence']), 3)
        for reference in projected['assessment_evidence']:
            self.assertNotIn('record', reference)
            self.assertEqual(reference['delivered_under'], 'openness_searches')
            self.assertEqual(reference['reason'], 'Retain this reference field.')
        bindings = plan['manifest']['search_bindings']
        self.assertEqual([row['formulation'] for row in bindings], ['form-0', 'form-1', 'form-0'])
        self.assertEqual(bindings[0]['sources'], bindings[1]['sources'])
        self.assertEqual(bindings[0]['sources'][0], bindings[0]['sources'][2])
        self.assertNotEqual(bindings[0]['sources'][0], bindings[0]['sources'][1])
        self.assertEqual(len(plan['manifest']['sources']), 2)
        self.assertEqual([plan['manifest']['sources'][key]['id'] for key in bindings[0]['sources']],
                         ['source-b', 'source-a', 'source-b'])
        for source in self.sources:
            self.assertEqual(sum(body['sha256'] == digest(source) for body in physical), 1)
        assessment = next(unit for unit in plan['units']
                          if unit['identity'] == ['assessment_evidence', 'record', 'literature_search', 'search-a'])
        self.assertEqual(len(assessment['occurrences']), 2)
        _, authenticate = self.observed(plan)
        verified = self.module().verify_result_evidence(plan, authenticate, self.artifacts)
        self.assertEqual([row['search_digest'] for row in verified['searches']],
                         [digest(search) for search in self.searches])

    def test_provenance_only_capture_is_requestable_and_dual_use_remains_required(self):
        plan = self.plan()
        for source, expected in zip(self.sources, (False, True)):
            sha256 = source['artifact']['sha256']
            units = [unit for unit in plan['units'] if unit['kind'] == 'artifact'
                     and unit['sha256'] == sha256]
            self.assertEqual(len(units), 1)
            self.assertEqual(units[0]['required'], expected)
            self.assertEqual(units[0]['artifact'], source['artifact'])
            self.assertTrue(units[0]['uses'])
            self.assertEqual({owner['search_digest'] for owner in units[0].get('owners', [])},
                             {digest(search) for search in self.searches})
            physical = next(body for body in plan['manifest']['physical_bodies']
                            if body['key'] == units[0]['body'])
            self.assertEqual(physical['required'], expected)

    def test_altered_incomplete_and_forged_delivery_cannot_complete_searches(self):
        for damage in ('altered', 'altered_component', 'incomplete', 'forged', 'stored_only', 'plain_receipts'):
            with self.subTest(damage=damage):
                plan = self.plan()
                turn, authenticate = self.observed(plan)
                component = plan['search_delivery']['shared_fields'][0]['artifact']['sha256']
                row = next(row for row in turn['deliveries'] if row['sha256'] == component)
                if damage == 'altered':
                    row['text'] = '!' + row['text'][1:]
                elif damage == 'altered_component':
                    plan['bodies'][component] = b'!' + plan['bodies'][component][1:]
                elif damage == 'incomplete':
                    row.update(end=row['end'] - 1, text=row['text'][:-1])
                elif damage == 'forged':
                    turn['attempt_id'] = 'forged-attempt'
                elif damage == 'stored_only':
                    turn['deliveries'] = []
                else:
                    authenticate = {component: dict(content=plan['bodies'][component], deliveries=[row])}
                if damage in ('altered', 'altered_component', 'forged', 'plain_receipts'):
                    with self.assertRaises(ResearchError):
                        self.module().verify_result_evidence(plan, authenticate, self.artifacts)
                else:
                    verified = self.module().verify_result_evidence(plan, authenticate, self.artifacts)
                    self.assertEqual(verified['searches'], [])

    def test_exact_intervals_complete_a_component_without_repeating_its_delivery(self):
        plan = self.plan()
        turn, authenticate = self.observed(plan)
        component = plan['search_delivery']['shared_fields'][0]['artifact']['sha256']
        row = next(row for row in turn['deliveries'] if row['sha256'] == component)
        turn['deliveries'].remove(row)
        middle = max(1, row['end'] // 2)
        turn['deliveries'].extend([dict(row, end=middle, text=row['text'][:middle]),
                                  dict(row, start=middle, text=row['text'][middle:])])
        verified = self.module().verify_result_evidence(plan, authenticate, self.artifacts)
        self.assertEqual(len(verified['searches']), 2)

    def test_unbound_search_and_wrong_record_kind_keep_their_original_bodies(self):
        reference = self.packet['problem_evidence']['assessment_evidence'][0]
        for changes in (dict(id='unbound'), dict(digest='0' * 64), dict(record_kind='other')):
            with self.subTest(changes=changes):
                packet = copy.deepcopy(self.packet)
                packet['problem_evidence']['assessment_evidence'] = [dict(reference, **changes)]
                plan = self.module().plan_result_evidence(self.records, self.artifacts, packet)
                projected = plan['logical_projection']['problem_evidence']['assessment_evidence'][0]
                self.assertEqual(projected['record'], reference['record'])
                self.assertNotIn('delivered_under', projected)

    def test_collection_order_and_multiplicity_do_not_change_stable_row_bodies(self):
        packet = copy.deepcopy(self.packet)
        packet['problem_evidence']['readings'].append(copy.deepcopy(packet['problem_evidence']['readings'][0]))
        first = self.module().plan_result_evidence(self.records, self.artifacts, packet)
        packet['problem_evidence']['readings'].insert(0, dict(id='reading-b', version_id='work-b-v1'))
        second = self.module().plan_result_evidence(self.records, self.artifacts, packet)
        one = next(unit for unit in first['units'] if unit['identity'] == ['reading', 'reading-a', 'work-a-v1'])
        two = next(unit for unit in second['units'] if unit['key'] == one['key'])
        self.assertEqual(one['sha256'], two['sha256'])
        self.assertEqual(len(one['occurrences']), 2)
        path = 'problem_evidence.readings'
        self.assertEqual(first['manifest']['collections'][path], [one['key'], one['key']])
        self.assertEqual(second['manifest']['collections'][path][1:], [one['key'], one['key']])

    def test_reconstruction_metadata_has_one_required_physical_delivery(self):
        plan = self.plan()
        metadata = [unit for unit in plan['units'] if unit['kind'] == 'manifest']
        self.assertEqual(len(metadata), 1)
        self.assertTrue(metadata[0]['required'])
        physical = [body for body in plan['manifest']['physical_bodies']
                    if body['key'] == metadata[0]['body']]
        self.assertEqual(len(physical), 1)
        self.assertIn(metadata[0]['key'], physical[0]['aliases'])

    def test_search_originals_keep_logical_identities_without_physical_originals(self):
        plan = self.plan()
        originals = [unit for unit in plan['units'] if unit['kind'] == 'search_original']
        self.assertEqual([unit['identity'] for unit in originals],
                         [['search', digest(search)] for search in self.searches])
        self.assertEqual(len(originals[0]['occurrences']), 2)
        for unit in originals:
            self.assertNotIn(unit['sha256'],
                             [body['sha256'] for body in plan['manifest']['physical_bodies']])
            self.assertTrue(unit['components'])

    def test_partial_shared_quotation_maps_only_to_bound_original_field_ranges(self):
        plan = self.plan()
        turn, authenticate = self.observed(plan)
        shared = next(row for row in plan['search_delivery']['shared_fields']
                      if row['field'] == 'dispositions')
        row = next(row for row in turn['deliveries'] if row['sha256'] == shared['artifact']['sha256'])
        start = row['text'].index('short')
        end = start + len('short')
        row.update(start=start, end=end, text='short')
        turn['deliveries'] = [row]
        verified = self.module().verify_result_evidence(plan, authenticate, self.artifacts)
        self.assertEqual(verified['searches'], [])
        self.assertEqual(len(verified['search_spans']), 2)
        for span, search in zip(verified['search_spans'], self.searches):
            self.assertEqual(span['search_digest'], digest(search))
            self.assertEqual(span['field'], 'dispositions')
            self.assertEqual(serialize_record(search).decode()[span['original_start']:span['original_end']],
                             'short')

    def test_explicit_sources_do_not_require_unrelated_store_records(self):
        plan = self.module().plan_result_evidence({}, self.artifacts, self.packet)
        self.assertEqual(plan['search_delivery'], self.plan()['search_delivery'])

    def test_capture_bytes_are_read_once_and_implicit_source_bindings_are_enumerated(self):
        packet = copy.deepcopy(self.packet)
        for binding in packet['problem_evidence']['openness_searches']:
            del binding['sources']
        plan = self.module().plan_result_evidence(self.records, self.artifacts, packet)
        for source in self.sources:
            sha256 = source['artifact']['sha256']
            self.assertEqual(self.artifacts.reads.count(sha256), 1)
            self.assertTrue(any(unit['kind'] == 'artifact' and unit['sha256'] == sha256
                                for unit in plan['units']))

    def test_attachment_inventory_does_not_create_a_substantive_capture_use(self):
        reference = self.sources[0]['artifact']
        self.packet['evidence'] = [dict(artifact=reference, encoding='utf-8',
                                      content=self.artifacts.bodies[reference['sha256']].decode())]
        plan = self.plan()
        unit = next(unit for unit in plan['units'] if unit['kind'] == 'artifact'
                    and unit['sha256'] == reference['sha256'])
        self.assertFalse(unit['required'])
        self.assertNotIn('content', plan['logical_projection']['evidence'][0])
        self.packet['required_display'] = dict(artifact=reference)
        plan = self.plan()
        unit = next(unit for unit in plan['units'] if unit['kind'] == 'artifact'
                    and unit['sha256'] == reference['sha256'])
        self.assertTrue(unit['required'])

    def test_ascii_pdf_keeps_its_binary_representation_and_required_display(self):
        reference = self.artifacts.add(b'%PDF-1.4\n%%EOF\n', 'application/pdf')
        self.packet['required_display'] = dict(artifact=reference)
        plan = self.plan()
        unit = next(unit for unit in plan['units'] if unit['kind'] == 'artifact'
                    and unit['sha256'] == reference['sha256'])
        self.assertEqual(unit['representation'], 'binary')
        self.assertTrue(unit['required'])

    def test_assessment_uses_share_the_record_and_keep_each_role_scope_and_position(self):
        reference = self.packet['problem_evidence']['assessment_evidence'][0]
        uses = [dict(reference, role='support', scope='claim', position='assessment-item-a'),
                dict(reference, role='objection', scope='claim'),
                dict(reference, role='support', scope='value'),
                dict(reference, role='support', scope='claim', position='assessment-item-a')]
        self.packet['problem_evidence']['assessment_evidence'] = uses
        plan = self.plan()
        path = 'problem_evidence.assessment_evidence'
        keys = plan['manifest']['collections'][path]
        self.assertEqual(keys, [keys[0]] * 4)
        unit = next(unit for unit in plan['units'] if unit['key'] == keys[0])
        self.assertEqual(unit['occurrences'], [
            ['problem_evidence', 'assessment_evidence', index] for index in range(4)])
        occurrences = plan['manifest']['collection_occurrences'][path]
        self.assertEqual([(row['position'], row['metadata']['role'], row['metadata']['scope'])
                          for row in occurrences],
                         [(0, 'support', 'claim'), (1, 'objection', 'claim'),
                          (2, 'support', 'value'), (3, 'support', 'claim')])
        self.assertEqual(occurrences[0]['metadata']['position'], 'assessment-item-a')
        body = json.loads(plan['bodies'][unit['sha256']])
        self.assertNotIn('role', body)
        self.assertNotIn('scope', body)
        self.assertEqual(body['digest'], digest(self.searches[0]))
        self.assertEqual(sum(row['key'] == unit['body']
                             for row in plan['manifest']['physical_bodies']), 1)

    def test_assessment_delivery_locations_are_occurrences_of_the_same_payload(self):
        reference = dict(self.packet['problem_evidence']['assessment_evidence'][0], record_kind='other')
        self.packet['problem_evidence']['assessment_evidence'] = [
            dict(reference, delivered_under='first'), dict(reference, delivered_under='second')]
        plan = self.plan()
        path = 'problem_evidence.assessment_evidence'
        keys = plan['manifest']['collections'][path]
        self.assertEqual(keys[0], keys[1])
        self.assertEqual([row['metadata']['delivered_under']
                          for row in plan['manifest']['collection_occurrences'][path]], ['first', 'second'])

    def test_conflicting_referenced_payload_is_rejected_even_when_it_is_factored_out(self):
        reference = self.packet['problem_evidence']['assessment_evidence'][1]
        reference['record']['question'] = 'A conflicting payload under the same record identity.'
        with self.assertRaises(ResearchError) as caught:
            self.plan()
        self.assertEqual(caught.exception.code, 'result_evidence_invalid')

    def bind_reading(self, version='arxiv:2402.14112v1', *, artifact_passage=False):
        """Use the reading bindings and passage shapes emitted by describe_evidence."""
        data = b'{"result":"quoted text"}' if artifact_passage else b'prefix quoted text suffix'
        artifact = self.artifacts.add(data, 'text/plain')
        excerpt = self.artifacts.add(b'quoted text', 'text/plain')
        locator = (dict(kind='json', pointer='/result') if artifact_passage else
                   dict(kind='span', start=7, end=18, sha256=excerpt['sha256']))
        link = dict(version_id=version, source_id='passage-source', artifact=artifact, locator=locator)
        reading = dict(id='production-reading', version_id=version, depth='fulltext',
                       inspections=[dict(link=link, note='An inspected source.')])
        self.records['reading'] = {reading['id']: reading}
        self.records['source']['passage-source'] = dict(id='passage-source', response=artifact)
        self.records['work'] = {version: dict(id=version, title='A source', authors=['A. Author'],
                                             aliases=['doi:10.1234/source'], fulltexts=[])}
        self.packet['problem_evidence']['readings'] = [dict(
            id=reading['id'], version_id=version, digest=digest(reading), depth='fulltext', reading=reading)]
        if artifact_passage:
            passage = dict(version_id=version, reading_id=reading['id'], inspection_index=0,
                inspection=dict(reading_id=reading['id'], digest=digest(reading), depth='passage',
                                mechanical_only=True), origin=dict(source_id='passage-source',
                    artifact_descriptor=dict(location=artifact['path'], **{
                        key: artifact[key] for key in ('sha256', 'size', 'media_type')}),
                    locator=dict(locator, sha256=excerpt['sha256']), character_range=dict(start=0, end=11)),
                excerpt=excerpt, chunk_index=0, chunk_count=1, truncated=False,
                scientific_truth_certified=False)
        else:
            passage = dict(reading_id=reading['id'], inspection_index=0, version_id=version,
                           start=7, end=18, text='quoted text')
        self.packet['problem_evidence']['passages'] = [passage]
        return reading, passage, artifact

    def test_production_passages_keep_identity_and_body_when_inspection_position_changes(self):
        for artifact_passage in (False, True):
            with self.subTest(artifact_passage=artifact_passage):
                reading, passage, artifact = self.bind_reading(artifact_passage=artifact_passage)
                first = self.plan()
                reading['inspections'].insert(0, copy.deepcopy(reading['inspections'][0]))
                self.packet['problem_evidence']['readings'][0]['digest'] = digest(reading)
                passage['inspection_index'] = 1
                if artifact_passage:
                    passage['inspection']['digest'] = digest(reading)
                second = self.plan()
                path = 'problem_evidence.passages'
                one = next(unit for unit in first['units']
                           if unit['key'] == first['manifest']['collections'][path][0])
                two = next(unit for unit in second['units']
                           if unit['key'] == second['manifest']['collections'][path][0])
                self.assertEqual(one['key'], two['key'])
                self.assertEqual(one['artifact'], two['artifact'])
                self.assertIn(artifact['sha256'], one['identity'])
                occurrences = second['manifest']['collection_occurrences']['problem_evidence.passages']
                self.assertEqual(occurrences[0]['metadata']['inspection_index'], 1)

    def test_separate_captures_share_passages_and_reconstruct_exact_original_rows(self):
        for with_assets in (False, True):
            with self.subTest(with_assets=with_assets):
                reading, passage, _ = self.bind_reading(artifact_passage=True)
                if with_assets:
                    original = self.artifacts.add(b'<p>quoted text</p>', 'text/html')
                    asset = self.artifacts.add(b'image', 'image/png')
                    passage['assets'] = [dict(url='https://example.org/image', source_id='asset-a',
                                              artifact=asset)]
                    anchor = dict(kind='span', start=3, end=14, sha256=passage['excerpt']['sha256'])
                    passage['origin']['artifact_descriptor'] = dict(location=original['path'], **{
                        key: original[key] for key in ('sha256', 'size', 'media_type')})
                    passage['origin']['locator'] = dict(kind='html', anchor=anchor, assets=[dict(
                        url='https://example.org/image', source_id='asset-a',
                        artifact_descriptor=dict(location=asset['path'], **{
                            key: asset[key] for key in ('sha256', 'size', 'media_type')}))])
                    reading['inspections'][0]['link'].update(artifact=original, locator=dict(
                        kind='html', anchor=anchor, assets=copy.deepcopy(passage['assets'])))
                    self.records['source']['passage-source']['response'] = original
                    self.packet['problem_evidence']['readings'][0]['digest'] = digest(reading)
                    passage['inspection']['digest'] = digest(reading)
                second = copy.deepcopy(passage)
                second_reading = copy.deepcopy(reading)
                second_reading['id'] = 'second-reading'
                second_reading['inspections'][0]['link']['source_id'] = 'second-source'
                self.records['reading'][second_reading['id']] = second_reading
                self.records['source']['second-source'] = dict(
                    self.records['source']['passage-source'], id='second-source')
                self.packet['problem_evidence']['readings'].append(dict(
                    id=second_reading['id'], version_id=second_reading['version_id'],
                    digest=digest(second_reading), reading=second_reading))
                second['reading_id'] = second_reading['id']
                second['inspection'].update(reading_id=second_reading['id'], digest=digest(second_reading))
                second['origin']['source_id'] = 'second-source'
                if with_assets:
                    second['assets'][0]['source_id'] = 'asset-b'
                    second['origin']['locator']['assets'][0]['source_id'] = 'asset-b'
                passages = [passage, second, copy.deepcopy(passage)]
                self.packet['problem_evidence']['passages'] = passages
                before = copy.deepcopy((self.records, self.packet))
                plan = self.plan()
                self.assertEqual(before, (self.records, self.packet))
                path = 'problem_evidence.passages'
                keys = plan['manifest']['collections'][path]
                self.assertEqual(keys, [keys[0]] * 3)
                unit = next(unit for unit in plan['units'] if unit['key'] == keys[0])
                self.assertEqual(len(unit['occurrences']), 3)
                self.assertEqual(sum(body['key'] == unit['body']
                                     for body in plan['manifest']['physical_bodies']), 1)
                payload = json.loads(plan['bodies'][unit['sha256']])
                self.assertNotIn('source_id', payload['origin'])
                if with_assets:
                    self.assertNotIn('source_id', payload['assets'][0])
                    self.assertNotIn('source_id', payload['origin']['locator']['assets'][0])
                occurrences = plan['manifest']['collection_occurrences'][path]
                self.assertEqual([dict(payload, **row['metadata']) for row in occurrences], passages)
                self.assertEqual(plan['logical_projection']['problem_evidence']['passages'], passages)
                self.assertEqual(plan, self.plan())

    def test_same_passage_identity_rejects_conflicting_text_bytes_and_representation(self):
        for damage in ('text', 'bytes', 'representation'):
            with self.subTest(damage=damage):
                _, passage, _ = self.bind_reading(artifact_passage=True)
                passage['text'] = 'quoted text'
                second = copy.deepcopy(passage)
                if damage == 'text':
                    second['text'] = 'changed text'
                elif damage == 'bytes':
                    second['excerpt'] = self.artifacts.add(b'changed text', 'text/plain')
                else:
                    second['excerpt'] = self.artifacts.add(b'quoted text', 'application/pdf')
                self.packet['problem_evidence']['passages'].append(second)
                with self.assertRaises(ResearchError) as caught:
                    self.plan()
                self.assertEqual(caught.exception.code, 'result_evidence_invalid')

    def test_malformed_reading_bindings_raise_structured_errors(self):
        cases = [
            (('passage', 'reading_id'), []), (('bindings', 0), None),
            (('reading', 'inspections'), None), (('reading', 'inspections', 0), {}),
            (('reading', 'inspections', 0), None),
            (('reading', 'inspections', 0, 'link'), None),
            (('reading', 'inspections', 0, 'link', 'source_id'), []),
            (('reading', 'inspections', 0, 'link', 'version_id'), []),
            (('reading', 'inspections', 0, 'link', 'artifact'), {}),
            (('reading', 'inspections', 0, 'link', 'locator'), None),
            (('passage', 'origin'), None), (('passage', 'origin', 'locator'), None),
        ]
        for path, value in cases:
            with self.subTest(path=path, value=value):
                reading, passage, _ = self.bind_reading(artifact_passage=True)
                bindings = self.packet['problem_evidence']['readings']
                target = dict(reading=reading, passage=passage, bindings=bindings)
                for key in path[:-1]:
                    target = target[key]
                target[path[-1]] = value
                if isinstance(bindings[0], dict):
                    bindings[0]['digest'] = digest(reading)
                with self.assertRaises(ResearchError) as caught:
                    self.plan()
                self.assertEqual(caught.exception.code, 'result_evidence_invalid')

    def test_malformed_planner_collections_and_lookup_keys_raise_structured_errors(self):
        cases = [
            ((), None), (('problem_evidence',), None), (('evidence',), None),
            (('problem_evidence', 'openness_searches'), None),
            (('problem_evidence', 'openness_searches', 0), None),
            (('problem_evidence', 'openness_searches', 0, 'search'), {}),
            (('problem_evidence', 'openness_searches', 0, 'search_digest'), []),
            (('problem_evidence', 'openness_searches', 0, 'formulation'), []),
            (('problem_evidence', 'openness_searches', 0, 'sources'), [None]),
            (('problem_evidence', 'openness_searches', 0, 'sources', 0, 'id'), []),
            (('problem_evidence', 'assessment_evidence'), None),
            (('problem_evidence', 'assessment_evidence', 0), None),
            (('problem_evidence', 'assessment_evidence', 0, 'id'), []),
            (('problem_evidence', 'assessment_evidence', 0, 'digest'), []),
            (('problem_evidence', 'readings'), None),
            (('problem_evidence', 'passages'), None),
            (('problem_evidence', 'citations'), [None]),
        ]
        for path, value in cases:
            with self.subTest(path=path, value=value):
                packet = copy.deepcopy(self.packet)
                if path:
                    target = packet
                    for key in path[:-1]:
                        target = target[key]
                    target[path[-1]] = value
                else:
                    packet = value
                with self.assertRaises(ResearchError) as caught:
                    self.module().plan_result_evidence(self.records, self.artifacts, packet)
                self.assertEqual(caught.exception.code, 'result_evidence_invalid')

    def test_non_string_object_keys_are_rejected_by_planner_and_verifier(self):
        for key in (1, None, ('tuple',)):
            with self.subTest(key=key):
                packet = copy.deepcopy(self.packet)
                packet['problem_evidence'][key] = 'invalid key'
                with self.assertRaises(ResearchError) as caught:
                    self.module().plan_result_evidence(self.records, self.artifacts, packet)
                self.assertEqual(caught.exception.code, 'result_evidence_invalid')
                plan = self.plan()
                plan['manifest']['units'][0]['identity'].append({key: 'invalid key'})
                with self.assertRaises(ResearchError) as caught:
                    self.module().verify_result_evidence(plan, lambda artifacts: [], self.artifacts)
                self.assertEqual(caught.exception.code, 'result_evidence_invalid')

    def test_malformed_bound_records_and_implicit_sources_raise_structured_errors(self):
        cases = [
            ((), None), (('reading',), None), (('reading', 'production-reading'), None),
            (('reading', 'production-reading', 'bundle_id'), []),
            (('work', 'arxiv:2402.14112v1', 'fulltexts'), None),
            (('work', 'arxiv:2402.14112v1', 'fulltexts'), [None]),
            (('work', 'arxiv:2402.14112v1', 'fulltexts'), [{}]),
            (('source', 'passage-source', 'response'), {}),
            (('source',), None), (('source', 'source-a'), None),
            (('source', 'source-a', 'id'), []),
            (('source', 'source-a', 'artifact', 'sha256'), []),
        ]
        for path, value in cases:
            with self.subTest(path=path, value=value):
                self.setUp()
                self.bind_reading(artifact_passage=True)
                for binding in self.packet['problem_evidence']['openness_searches']:
                    del binding['sources']
                records = self.records
                if path:
                    target = records
                    for key in path[:-1]:
                        target = target[key]
                    target[path[-1]] = value
                else:
                    records = value
                reading = self.records.get('reading', {})
                if isinstance(reading, dict) and isinstance(reading.get('production-reading'), dict):
                    self.packet['problem_evidence']['readings'][0]['digest'] = digest(reading['production-reading'])
                with self.assertRaises(ResearchError) as caught:
                    self.module().plan_result_evidence(records, self.artifacts, self.packet)
                self.assertEqual(caught.exception.code, 'result_evidence_invalid')

    def test_malformed_citation_helper_inputs_raise_structured_errors(self):
        for field, value in (('aliases', None), ('aliases', [None]), ('authors', [None]),
                             ('authors', [dict(name=[])])):
            with self.subTest(field=field, value=value):
                self.bind_reading()
                self.packet['problem_evidence'].pop('passages')
                self.packet['problem_evidence']['citations'] = [dict(locator='10.1234/source')]
                self.records['work']['arxiv:2402.14112v1'][field] = value
                with self.assertRaises(ResearchError) as caught:
                    self.plan()
                self.assertEqual(caught.exception.code, 'result_evidence_invalid')

    def test_passage_identity_binds_original_artifact_and_range(self):
        reading, passage, _ = self.bind_reading()
        first = self.plan()
        path = 'problem_evidence.passages'
        original = next(unit for unit in first['units']
                        if unit['key'] == first['manifest']['collections'][path][0])
        passage.update(start=8, text='uoted text')
        second = self.plan()
        changed = next(unit for unit in second['units']
                       if unit['key'] == second['manifest']['collections'][path][0])
        self.assertNotEqual(original['key'], changed['key'])
        passage.update(start=7, text='quoted text')
        artifact = self.artifacts.add(b'changed original', 'text/plain')
        self.records['source']['passage-source']['response'] = artifact
        third = self.plan()
        changed = next(unit for unit in third['units']
                       if unit['key'] == third['manifest']['collections'][path][0])
        self.assertNotEqual(original['key'], changed['key'])

    def test_production_citation_identity_binds_the_cited_version_without_prose_matching(self):
        from research_harness.problem_evidence import compose_citations
        keys = []
        for version in ('arxiv:2402.14112v1', 'arxiv:2402.14112v2'):
            reading, _, _ = self.bind_reading(version)
            citation = compose_citations(self.records, self.artifacts, [reading], use_registry=False)['citations'][0]
            self.assertEqual(set(citation), {'citation', 'locator'})
            self.packet['problem_evidence']['citations'] = [citation]
            plan = self.plan()
            unit = next(unit for unit in plan['units'] if unit['identity'][0] == 'citation')
            self.assertIn(version, unit['identity'])
            keys.append(unit['key'])
            citation['citation'] = 'Updated bibliographic wording for the same cited version.'
            updated = self.plan()
            current = next(row for row in updated['units'] if row['identity'][0] == 'citation')
            self.assertEqual(current['key'], unit['key'])
            self.assertNotEqual(current['artifact'], unit['artifact'])
        self.assertNotEqual(*keys)

    def test_passage_and_citation_require_exact_authenticated_reading_bindings(self):
        for damage in ('reading_digest', 'passage_version', 'origin_artifact', 'citation_version'):
            with self.subTest(damage=damage):
                reading, passage, _ = self.bind_reading(artifact_passage=True)
                if damage == 'reading_digest':
                    self.packet['problem_evidence']['readings'][0]['digest'] = '0' * 64
                elif damage == 'passage_version':
                    passage['version_id'] = 'arxiv:2402.14112v2'
                elif damage == 'origin_artifact':
                    passage['origin']['artifact_descriptor']['sha256'] = '0' * 64
                else:
                    self.packet['problem_evidence']['citations'] = [dict(
                        citation='A source', locator='10.1234/source', version_id='arxiv:2402.14112v2')]
                with self.assertRaises(ResearchError) as caught:
                    self.plan()
                self.assertEqual(caught.exception.code, 'result_evidence_invalid')
                self.packet['problem_evidence'].pop('citations', None)

    def test_malformed_manifests_and_observations_raise_structured_errors(self):
        cases = [
            ('plan', None), ('manifest', None), ('physical_missing', None), ('physical_bodies', None),
            ('physical_bodies', {}), ('physical_entry', None), ('physical_entry', []),
            ('descriptor', None), ('descriptor', []), ('descriptor_missing', None),
            ('descriptor_size', True), ('descriptor_sha256', []), ('characters', '1'),
            ('search_delivery', None), ('searches', None), ('search_entry', []),
            ('residual', []), ('shared_fields', []), ('search_descriptor', None),
            ('bodies', None), ('observations', None), ('observations', {}), ('turn', None),
            ('deliveries', None), ('deliveries', {}), ('delivery', None), ('delivery', []),
            ('start_missing', None), ('start', True), ('end', '1'), ('text', []), ('body', []),
            ('manifest_units', None), ('manifest_unit_entry', []), ('manifest_collections', []),
            ('manifest_collection_entry', None), ('manifest_occurrences', []),
            ('manifest_occurrence_entry', None), ('manifest_sources', []),
            ('manifest_source_bindings', []), ('manifest_search_bindings', None),
            ('manifest_non_json', set()),
        ]
        for field, value in cases:
            with self.subTest(field=field, value=value):
                plan = self.plan()
                turn, _ = self.observed(plan)
                turns = [turn]
                manifest = plan['manifest']
                body = manifest['physical_bodies'][0]
                search = plan['search_delivery']['searches'][0]
                if field == 'plan':
                    plan = value
                elif field == 'manifest':
                    plan['manifest'] = value
                elif field == 'physical_missing':
                    del manifest['physical_bodies']
                elif field == 'manifest_unit_entry':
                    manifest['units'][0] = value
                elif field == 'manifest_collection_entry':
                    manifest['collections']['problem_evidence.readings'] = value
                elif field == 'manifest_occurrence_entry':
                    manifest['collection_occurrences']['problem_evidence.assessment_evidence'][0] = value
                elif field == 'manifest_occurrences':
                    manifest['collection_occurrences'] = value
                elif field.startswith('manifest_'):
                    manifest[field[len('manifest_'):]] = value
                elif field == 'physical_bodies':
                    manifest[field] = value
                elif field == 'physical_entry':
                    manifest['physical_bodies'][0] = value
                elif field == 'descriptor':
                    body['artifact'] = value
                elif field == 'descriptor_missing':
                    del body['artifact']['size']
                elif field.startswith('descriptor_'):
                    body['artifact'][field[len('descriptor_'):]] = value
                elif field == 'characters':
                    body[field] = value
                elif field == 'search_delivery':
                    plan[field] = manifest[field] = value
                elif field in ('searches', 'shared_fields'):
                    plan['search_delivery'][field] = value
                elif field == 'search_entry':
                    plan['search_delivery']['searches'][0] = value
                elif field == 'residual':
                    search[field] = value
                elif field == 'search_descriptor':
                    search['artifact'] = value
                elif field == 'bodies':
                    plan[field] = value
                elif field == 'observations':
                    turns = value
                elif field == 'turn':
                    turns[0] = value
                elif field == 'deliveries':
                    turn[field] = value
                elif field == 'delivery':
                    turn['deliveries'][0] = value
                elif field == 'start_missing':
                    del turn['deliveries'][0]['start']
                else:
                    turn['deliveries'][0][field] = value
                if (isinstance(plan, dict) and isinstance(plan.get('manifest'), dict)
                        and field != 'manifest_non_json'):
                    turn['manifest_digest'] = digest(plan['manifest'])
                with self.assertRaises(ResearchError) as caught:
                    self.module().verify_result_evidence(plan, lambda artifacts: turns, self.artifacts)
                self.assertEqual(caught.exception.code, 'result_evidence_invalid')

    def test_artifact_backed_bodies_reconstruct_and_map_complete_and_incomplete_coverage(self):
        for coverage in ('complete', 'partial_shared', 'partial_residual', 'none'):
            with self.subTest(coverage=coverage):
                plan = self.plan()
                turn, authenticate = self.observed(plan)
                if coverage.startswith('partial'):
                    sha256 = (plan['search_delivery']['shared_fields'][0]['artifact']['sha256']
                              if coverage == 'partial_shared' else
                              plan['search_delivery']['searches'][0]['residual']['sha256'])
                    row = next(row for row in turn['deliveries'] if row['sha256'] == sha256)
                    row.update(end=row['end'] - 1, text=row['text'][:-1])
                elif coverage == 'none':
                    turn['deliveries'] = []
                expected = self.module().verify_result_evidence(plan, authenticate, self.artifacts)
                for sha256, content in plan['bodies'].items():
                    self.artifacts.bodies[sha256] = content
                plan['bodies'] = {}
                self.artifacts.reads.clear()
                actual = self.module().verify_result_evidence(plan, authenticate, self.artifacts)
                self.assertEqual(actual, expected)
                self.assertTrue(self.artifacts.reads)
                self.assertEqual(len(self.artifacts.reads), len(set(self.artifacts.reads)))
                if coverage == 'complete':
                    self.assertEqual(len(actual['searches']), 2)
                elif coverage in ('partial_shared', 'none'):
                    self.assertEqual(actual['searches'], [])

    def test_malformed_residual_bodies_are_rejected_without_delivery_credit(self):
        for damage in ('invalid_json', 'not_object', 'missing_fields', 'fields_null',
                       'fields_list', 'shared_fields_list', 'record_id', 'search_digest'):
            with self.subTest(damage=damage):
                plan = self.plan()
                entry = plan['search_delivery']['searches'][0]
                prior = entry['residual']['sha256']
                envelope = json.loads(plan['bodies'][prior])
                if damage == 'invalid_json':
                    content = b'{'
                elif damage == 'not_object':
                    content = b'[]'
                else:
                    if damage == 'missing_fields':
                        del envelope['fields']
                    elif damage == 'fields_null':
                        envelope['fields'] = None
                    elif damage == 'fields_list':
                        envelope['fields'] = []
                    elif damage == 'shared_fields_list':
                        envelope['shared_fields'] = []
                    else:
                        envelope[damage] = 'wrong'
                    content = serialize_record(envelope)
                reference = self.artifacts.add(content)
                entry['residual'] = reference
                body = next(body for body in plan['manifest']['physical_bodies'] if body['sha256'] == prior)
                body.update(artifact=reference, sha256=reference['sha256'], characters=len(content.decode()),
                            key=digest([reference['sha256'], 'utf-8', 'application/json']))
                plan['bodies'][reference['sha256']] = content
                with self.assertRaises(ResearchError) as caught:
                    self.module().verify_result_evidence(plan, lambda artifacts: [], self.artifacts)
                self.assertEqual(caught.exception.code, 'result_evidence_invalid')

    def test_projection_module_has_no_mutable_global_collections(self):
        self.assertEqual([name for name, value in vars(self.module()).items()
                          if not name.startswith('__') and isinstance(value, (dict, list, set))], [])


if __name__ == '__main__':
    unittest.main()
