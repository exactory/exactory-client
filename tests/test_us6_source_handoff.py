"""Source advice uses the actual acquisition and availability contracts."""

from __future__ import annotations

import copy
import json

from availability_fixtures import registry_absence
from literature_fixtures import LiteratureCase
from research_fixtures import client
from research_harness import acquisition, cli, reading
from research_harness.errors import ResearchError
from research_harness.operations import fields


class SourceHandoffTests(LiteratureCase):
    def registry_fixture(self):
        availability = registry_absence(self)
        # A DOI's own record needs the explicit OpenAlex identity assertion too.
        acquisition.import_response(self.store, 'mcp', json.dumps(dict(id='doi:10.1234/example',
            title='The DOI article', aliases=['openalex:W123'])).encode(),
            source_url='https://example.org/identity', captured_at='2026-09-07T12:00:00Z',
            media_type='application/json', mappings=[dict(id='/id', title='/title', aliases='/aliases')],
            expected_revision=self.store.revision, request_id='doi-identity')
        return availability

    def describe(self, records, requests):
        from research_harness.review_source_handoff import describe_source_handoff
        before = copy.deepcopy((records, requests))
        result = describe_source_handoff(records, self.artifacts, requests)
        self.assertEqual((records, requests), before)
        return result

    def request(self, version, depth='abstract', identifier='request'):
        return dict(id=identifier, kind='source', version_id=version, depth=depth)

    def test_doi_registry_steps_with_neither_one_and_both_captures(self):
        availability = self.registry_fixture()
        records = self.store.snapshot()['records']
        version = 'doi:10.1234/example'
        for providers in ((), ('crossref',), ('crossref', 'openalex')):
            changed = copy.deepcopy(records)
            changed['source'] = {key: row for key, row in changed['source'].items() if row['provider'] in providers}
            group, = self.describe(changed, [self.request(version)])
            steps = group['steps']
            acquisitions = [step for step in steps if step['command'] == 'acquire']
            self.assertEqual([step['payload']['provider'] for step in acquisitions],
                             [p for p in ('crossref', 'openalex') if p not in providers])
            for step in acquisitions:
                self.assertEqual(step['payload']['identifier'], version)
                fields(step['payload'], ('identifier',), ('provider', 'max_requests'))
            absence = steps[-1]
            self.assertEqual(absence['command'], 'availability')
            self.assertEqual(absence['payload']['policy'], dict(allowed_statuses=[200]))
            self.assertEqual(absence['chooses'][:6],
                ['id', 'profile', 'reason', 'policy.id', 'policy.rationale', 'policy.minimum_attempts'])
            known = sorted(s for s in availability['source_ids'] if records['source'][s]['provider'] in providers)
            self.assertEqual(absence['payload'].get('source_ids', []), known)
            self.assertEqual('source_ids' in absence['chooses'], len(providers) != 2)
            if len(providers) == 2:
                payload = dict(absence['payload'], id='confirmed', profile='research', reason='Captured registry absence.')
                payload['policy'] = dict(payload['policy'], id='absence', rationale='All registries captured.', minimum_attempts=2)
                reading.qualify_availability(changed, self.artifacts, payload)
            else:
                self.assertTrue(absence['prerequisites'])

    def test_complete_abstract_removes_availability_work(self):
        self.registry_fixture()
        from research_fixtures import crossref, json_response
        http, _, _ = client([json_response(crossref())])
        self.sequence += 1
        acquisition.acquire_work(self.store, 'doi:10.1234/example', provider='crossref', http=http,
                                 expected_revision=self.store.revision, request_id='complete-' + str(self.sequence))
        group, = self.describe(self.store.snapshot()['records'], [self.request('doi:10.1234/example')])
        self.assertEqual(group['steps'], [])
        self.assertEqual(group['status'], 'available')

    def test_partial_failed_unrelated_and_corrupt_captures_do_not_establish_absence(self):
        self.registry_fixture()
        records = self.store.snapshot()['records']
        version = 'doi:10.1234/example'
        for field, value in (('response_complete', False), ('status', 'failed'),
                             ('http_status', 429), ('requested_identifier', 'doi:10.9999/other')):
            changed = copy.deepcopy(records)
            for source in changed['source'].values():
                if source['provider'] == 'crossref':
                    source[field] = value
            group, = self.describe(changed, [self.request(version)])
            self.assertEqual(group['steps'][0]['payload'], dict(identifier=version, provider='crossref'))
        changed = copy.deepcopy(records)
        source = next(s for s in changed['source'].values() if s['provider'] == 'crossref')
        source['response']['size'] += 1
        with self.assertRaises(ResearchError) as caught:
            self.describe(changed, [self.request(version)])
        self.assertIn(caught.exception.code, ('artifact_missing', 'artifact_corrupt'))

    def test_fulltext_fills_identifier_and_public_url_and_executes_preparation(self):
        version = self.metadata()
        group, = self.describe(self.store.snapshot()['records'], [self.request(version, 'fulltext')])
        step, = group['steps']
        self.assertEqual(step['command'], 'fulltext')
        self.assertEqual(step['payload']['identifier'], version)
        self.assertEqual(step['payload']['url'], 'https://arxiv.org/pdf/' + version[6:])
        self.assertEqual(step['alternatives'], ['import-fulltext'])
        fields(step['payload'], ('identifier', 'url'), ('max_requests', 'extraction_options', 'component'))
        http, wire, _ = client([(404, {'Content-Type': 'text/plain'}, b'No full text.')], max_retries=0)
        result = cli.acquisition_command(self.store, 'fulltext', step['payload'],
            dict(expected_revision=self.store.revision, request_id='planned-fulltext', http=http))
        self.assertEqual(result['status'], 'pending')
        self.assertEqual(len(wire.requests), 1)

    def test_url_abstract_names_mapped_capture_and_no_absence_policy(self):
        version = 'url:https://example.org/paper'
        self.sequence += 1
        acquisition.import_response(self.store, 'web', json.dumps(dict(id=version, title='An article')).encode(),
            source_url='https://example.org/paper', captured_at='2026-09-07T12:00:00Z', media_type='application/json',
            mappings=[dict(id='/id', title='/title')], expected_revision=self.store.revision, request_id='url-work')
        group, = self.describe(self.store.snapshot()['records'], [self.request(version)])
        self.assertIn('No registry-absence policy', group['message'])
        self.assertEqual(group['steps'][0]['command'], 'import-response')
        self.assertIn('mappings', group['steps'][0]['chooses'])
        self.assertNotIn('availability', [s['command'] for s in group['steps']])

    def test_ordered_groups_keep_original_requests_and_separate_depth(self):
        availability = registry_absence(self)
        version = availability['version_id']
        requests = [self.request(version, identifier='first'), self.request(version, 'fulltext', 'full'),
                    self.request(version, identifier='second')]
        groups = self.describe(self.store.snapshot()['records'], requests)
        self.assertEqual([(g['version_id'], g['depth']) for g in groups], [(version, 'abstract'), (version, 'fulltext')])
        self.assertEqual(groups[0]['requests'], [requests[0], requests[2]])
        self.assertEqual(groups[1]['requests'], [requests[1]])
        self.assertEqual(self.describe({}, []), [])

    def test_new_ocr_read_result_warns_from_extraction_metadata_only(self):
        version = self.metadata()
        for ocr in (False, True):
            capture = self.capture(version, pdf_text='AB')
            records = self.store.snapshot()['records']
            actual = records['work'][version]['fulltexts'][-1]
            actual['extraction']['options'] = dict(ocr=ocr)
            actual['visual_inspection_required'] = not ocr
            # Persist extraction metadata as a fixture, keeping the actual read operation real.
            self.sequence += 1
            self.store.mutate('fixture.extraction', dict(ocr=ocr),
                lambda tx: tx.put('work', version, records['work'][version]),
                expected_revision=self.store.revision, request_id='ocr-' + str(self.sequence))
            link = self.link(version, capture['source_id'], capture['text'])
            payload = dict(id='ocr-read-' + str(ocr), version_id=version, depth='passage',
                inspections=[dict(unit_id=None, link=link, note='Read the extracted passage.')],
                notes={field: dict(text='This passage reports ' + field + '.', status='present', inspections=[0])
                       for field in reading.NOTE_FIELDS})
            result = self.mutate(reading.record_reading, payload)['result']
            saved = self.store.snapshot()['records']['reading'][payload['id']]
            self.assertNotIn('warnings', saved['assessment'])
            self.assertEqual(saved['assessment']['status'], 'complete')
            self.assertEqual(bool(result.get('warnings')), ocr)
            if ocr:
                self.assertIn('exponent and sign', result['warnings'][0]['message'])
                self.assertEqual(result['warnings'][0]['source_id'], capture['source_id'])
