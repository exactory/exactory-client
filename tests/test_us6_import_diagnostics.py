"""Imports report extraction and search obligations without changing evidence."""

from __future__ import annotations

import copy
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from research_harness import acquisition, cli
from research_harness.artifacts import ArtifactStore
from research_harness.check_mode import check_mutation
from research_harness.errors import ResearchError
from research_harness.search_pages import native_page
from research_harness.source_import_diagnostics import describe_row_dispositions
from research_harness.storage import Store
from research_fixtures import atom, crossref, openalex


ORIGIN = {'saved_by': 'A reader', 'obtained_from': 'https://publisher.example/source',
          'obtained_at': '2026-11-12T12:00:00Z', 'statement': 'Saved the complete source.'}
CAPTURED_AT = '2026-11-12T12:00:00Z'
PDF = b'%PDF-1.4\nSynthetic source.\n%%EOF\n'


class ImportDiagnosticsTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.store = Store(self.root, create=True)
        acquisition.import_response(self.store, 'crossref', json.dumps(crossref()).encode(),
            source_url='https://api.crossref.org/works/10.1234/example', captured_at=CAPTURED_AT,
            request_id='metadata', expected_revision=0)
        (self.root / 'source.txt').write_text('Complete synthetic source. References: none.', encoding='utf-8')
        self.payload = {'identifier': 'doi:10.1234/example', 'file': 'source.txt', 'origin': copy.deepcopy(ORIGIN)}

    def read_files(self):
        return {str(path.relative_to(self.root)): path.read_bytes() if path.is_file() else None
                for path in self.root.rglob('*')}

    def run_check(self, payload=None, *, request_id='check', revision=None):
        path = self.root / 'payload.json'
        path.write_text(json.dumps(self.payload if payload is None else payload))
        args = cli.build_parser().parse_args(['import-fulltext', '--workspace', str(self.root),
            '--file', str(path), '--request-id', request_id, '--expected-revision',
            str(self.store.revision if revision is None else revision), '--check'])
        before = self.read_files()
        with patch.object(acquisition, '_begin', side_effect=AssertionError('Check admitted an operation')), \
                patch.object(acquisition, '_finish', side_effect=AssertionError('Check finished an operation')), \
                patch('research_harness.http.HttpClient.get', side_effect=AssertionError('Check used the network')):
            try:
                return cli.run(args)
            finally:
                self.assertEqual(self.read_files(), before)

    def test_xml_span_import_keeps_reported_media_type_and_original_characters(self):
        content = '<work><id>doi:10.1234/xml</id><title>Café &amp; examples</title></work>'
        def span(value):
            start = content.index(value)
            return {'start': start, 'end': start + len(value)}
        mappings = [{'id': span('doi:10.1234/xml'), 'title': span('Café &amp; examples')}]
        for index, (provider, media_type) in enumerate((('web', 'application/xml'), ('mcp', 'text/xml'),
                ('web', 'application/xml; charset=utf-8'), ('mcp', 'text/xml; charset=UTF-8'))):
            with self.subTest(provider=provider, media_type=media_type):
                try:
                    result = acquisition.import_response(self.store, provider, content.encode(),
                        source_url='https://metadata.example/query', captured_at=CAPTURED_AT,
                        media_type=media_type, mappings=mappings, request_id='xml-' + str(index),
                        expected_revision=self.store.revision)
                except ResearchError as error:
                    self.fail('An XML character-span import was refused: ' + error.code)
                source = self.store.snapshot()['records']['source'][result['source_ids'][0]]
                self.assertEqual(source['response']['media_type'], media_type)
                self.assertEqual(ArtifactStore(self.root).read(source['response']), content.encode())
                self.assertEqual(self.store.snapshot()['records']['work']['doi:10.1234/xml']['title'],
                                 'Café &amp; examples')

    def test_xml_rejects_json_pointers_and_unapproved_xml_subtypes(self):
        for media_type, mappings in (('application/xml', [{'id': '/id', 'title': '/title'}]),
                                     ('application/custom+xml', []), ('application/xml;', [])):
            with self.subTest(media_type=media_type):
                before = self.store.snapshot()
                with self.assertRaises(ResearchError) as caught:
                    acquisition.preview_import_response(self.store, 'web', b'<work/>',
                        source_url='https://metadata.example/query', captured_at=CAPTURED_AT,
                        media_type=media_type, mappings=mappings)
                self.assertEqual(caught.exception.code, 'invalid_import')
                self.assertEqual(self.store.snapshot(), before)

    def test_text_check_reports_extraction_without_recording_or_reserving_the_write(self):
        try:
            result = self.run_check()
        except ResearchError as error:
            self.fail('A local text check was refused: ' + error.code)
        self.assertEqual((result['check'], result['recorded'], result['operation']),
                         ('accepted', False, 'fulltext.import'))
        self.assertEqual((result['availability'], result['extraction_status'], result['pending']),
                         ('available', 'extracted', []))
        self.assertFalse(result['visual_inspection_required'])
        self.assertEqual(result['extraction']['text_bytes'], 44)
        self.assertIn('snapshot_digest', result)
        written = acquisition.import_fulltext(self.store, **self.payload, request_id='check',
                                              expected_revision=self.store.revision)
        self.assertEqual(written['capture']['extraction'], result['extraction'])

    def test_pdf_check_reports_success_empty_and_failed_extraction_without_writes(self):
        (self.root / 'source.pdf').write_bytes(PDF)
        payload = dict(self.payload, file='source.pdf', extraction_options={'layout': False})
        for status, text in (('extracted', 'PDF source.\f'), ('empty_text', None), ('malformed_pdf', None)):
            with self.subTest(status=status), patch('research_harness.fulltext.PdfExtractor.__call__',
                    return_value={'status': status, 'text': text, 'version': 'synthetic'}):
                result = self.run_check(payload)
                self.assertEqual((result['check'], result['extraction_status']), ('accepted', status))
                self.assertEqual(result['availability'], 'available' if text else 'pending')
                self.assertEqual(result['pending'], [] if text else [{'code': status}])
                self.assertTrue(result['visual_inspection_required'])
                self.assertEqual(result['extraction']['options'], {'layout': False})

    def test_check_refuses_invalid_work_options_origin_path_and_size(self):
        (self.root / 'link.txt').symlink_to(self.root / 'source.txt')
        cases = [(dict(self.payload, identifier='doi:10.1234/missing'), 'unknown_work'),
                 (dict(self.payload, extraction_options={'layout': 'yes'}), 'invalid_input'),
                 (dict(self.payload, origin=dict(ORIGIN, obtained_at='2026-11-12')), 'invalid_input'),
                 (dict(self.payload, file='link.txt'), 'unsafe_path')]
        for payload, code in cases:
            with self.subTest(code=code):
                with self.assertRaises(ResearchError) as caught:
                    self.run_check(payload)
                self.assertEqual(caught.exception.code, code)
        with patch.object(acquisition, 'DEFAULT_MAX_RESPONSE_BYTES', 8):
            with self.assertRaises(ResearchError) as caught:
                self.run_check()
            self.assertEqual(caught.exception.code, 'import_input_too_large')

    def test_empty_text_check_is_accepted_with_pending_extraction(self):
        (self.root / 'source.txt').write_bytes(b'')
        result = self.run_check()
        self.assertEqual((result['check'], result['availability'], result['extraction_status']),
                         ('accepted', 'pending', 'empty_text'))
        self.assertEqual(result['pending'], [{'code': 'empty_text'}])

    def test_check_replays_the_finished_receipt_and_refuses_conflicts_without_extraction(self):
        (self.root / 'source.pdf').write_bytes(PDF)
        self.payload = dict(self.payload, file='source.pdf')
        revision = self.store.revision
        written = acquisition.import_fulltext(self.store, **self.payload, request_id='written',
            expected_revision=revision, extractor=lambda data: {'status': 'extracted', 'text': 'PDF source.\f'})
        with patch.object(acquisition, 'extract', side_effect=AssertionError('Replay extracted')):
            self.assertEqual(self.run_check(request_id='written', revision=revision), written)
            for payload in (dict(self.payload, origin=dict(ORIGIN, saved_by='Another reader')),
                            dict(self.payload, extraction_options={'layout': False})):
                with self.assertRaises(ResearchError) as caught:
                    self.run_check(payload, request_id='written', revision=revision)
                self.assertEqual(caught.exception.code, 'request_id_conflict')
            (self.root / 'source.pdf').write_bytes(PDF + b'Changed original.')
            with self.assertRaises(ResearchError) as caught:
                self.run_check(request_id='written', revision=revision)
            self.assertEqual(caught.exception.code, 'request_id_conflict')

    def test_oversized_openalex_import_warns_but_native_search_binding_stays_strict(self):
        data = json.dumps({'meta': {'count': 1}, 'results': [openalex()]}).encode()
        for size in (100, 200):
            values = {'source_url': 'https://api.openalex.org/works?search=examples&per-page=' + str(size),
                      'captured_at': CAPTURED_AT}
            preview = acquisition.preview_import_response(self.store, 'openalex', data, **values)
            written = acquisition.import_response(self.store, 'openalex', data, **values,
                request_id='page-' + str(size), expected_revision=self.store.revision)
            self.assertIn('warnings', written)
            self.assertEqual(written['warnings'], preview['warnings'])
            warnings = [item for item in written['warnings'] if item['code'] == 'search_page_size_unsupported']
            self.assertEqual(len(warnings), 0 if size == 100 else 1)
            source = self.store.snapshot()['records']['source'][written['source_ids'][0]]
            self.assertEqual(len(written['work_ids']), 1)
            if size == 100:
                self.assertEqual(native_page(source, data, 'examples', {})['size'], 100)
            else:
                self.assertEqual({key: warnings[0][key] for key in
                    ('provider', 'parameter', 'value', 'minimum', 'maximum')},
                    {'provider': 'openalex', 'parameter': 'per_page', 'value': 200, 'minimum': 1, 'maximum': 100})
                with self.assertRaises(ResearchError) as caught:
                    native_page(source, data, 'examples', {})
                self.assertEqual(caught.exception.code, 'invalid_search')
                self.assertEqual(caught.exception.details['maximum'], 100)

    def test_native_page_size_boundaries_match_import_warnings_for_every_provider(self):
        cases = [('crossref', 'rows', 0, 1000, json.dumps({'message': {'total-results': 0, 'items': []}}).encode(),
                  'https://api.crossref.org/works?query=examples&rows='),
                 ('arxiv', 'max_results', 1, 2000, atom(),
                  'https://export.arxiv.org/api/query?search_query=examples&max_results='),
                 ('openalex', 'per_page', 1, 100, json.dumps({'meta': {'count': 0}, 'results': []}).encode(),
                  'https://api.openalex.org/works?search=examples&per_page=')]
        for provider, parameter, minimum, maximum, data, url in cases:
            for value in (minimum, maximum, minimum - 1, maximum + 1, 'invalid'):
                with self.subTest(provider=provider, value=value):
                    source_url = url + str(value)
                    preview = acquisition.preview_import_response(self.store, provider, data,
                        source_url=source_url, captured_at=CAPTURED_AT)
                    source = {'provider': provider, 'id': 'synthetic-source', 'url': source_url,
                              'response': ArtifactStore(self.root).put(data, 'application/json')}
                    warnings = preview['warnings']
                    if value in (minimum, maximum):
                        self.assertEqual(warnings, [])
                        self.assertEqual(native_page(source, data, 'examples', {})['size'], value)
                    else:
                        # A signed value is outside the unsigned pagination grammar and remains captured text.
                        reported_value = '-1' if value == -1 else value
                        expected = {'provider': provider, 'parameter': parameter, 'value': reported_value,
                                    'minimum': minimum, 'maximum': maximum}
                        self.assertEqual([{key: warning[key] for key in expected} for warning in warnings], [expected])
                        with self.assertRaises(ResearchError) as caught:
                            native_page(source, data, 'examples', {})
                        self.assertEqual(caught.exception.details, expected)

    def test_malformed_crossref_row_guidance_uses_only_the_committed_source_id(self):
        data = json.dumps({'message': {'total-results': 2, 'items': [crossref()['message'], {'title': ['No DOI']}]}}).encode()
        values = {'source_url': 'https://api.crossref.org/works?query=examples&rows=2', 'captured_at': CAPTURED_AT}
        preview = acquisition.preview_import_response(self.store, 'crossref', data, **values)
        self.assertIn('row_disposition_guidance', preview)
        guidance = preview['row_disposition_guidance']
        self.assertEqual(guidance['indexes'], [1])
        self.assertNotIn('source_id', guidance)
        self.assertIn('committed import receipt', guidance['message'])
        written = acquisition.import_response(self.store, 'crossref', data, **values,
            request_id='rows', expected_revision=self.store.revision)
        self.assertEqual(written['row_disposition_guidance']['indexes'], [1])
        self.assertEqual(written['row_disposition_guidance']['source_id'], written['source_ids'][0])
        self.assertEqual(len(written['work_ids']), 1)
        clean = acquisition.preview_import_response(self.store, 'crossref', json.dumps(crossref()).encode(), **values)
        self.assertNotIn('row_disposition_guidance', clean)

    def test_row_guidance_excludes_unindexed_and_other_pending_failures(self):
        unrelated = [{'code': 'invalid_work'}, {'code': 'invalid_work', 'index': '2'},
                     {'code': 'invalid_work', 'index': True}, {'code': 'invalid_work', 'index': -1},
                     {'code': 'missing_abstract', 'index': 3}]
        self.assertIsNone(describe_row_dispositions(unrelated))
        pending = unrelated + [{'code': 'invalid_work', 'index': 2}, {'code': 'invalid_work', 'index': 0},
                               {'code': 'invalid_work', 'index': 2}]
        before = copy.deepcopy(pending)
        guidance = describe_row_dispositions(pending, source_id='recorded-source')
        self.assertEqual((guidance['indexes'], guidance['source_id']), ([0, 2], 'recorded-source'))
        self.assertEqual(pending, before)

    def test_bundle_check_exposes_the_prepared_warnings(self):
        warnings = [{'code': 'problem_citation_locator_missing', 'message': 'Synthetic citation warning.'}]
        def prepare(store, payload, **identity):
            return store.mutate('literature.bundle', payload, lambda tx: {'warnings': warnings}, **identity)
        result = check_mutation(self.store, prepare, {}, expected_revision=self.store.revision,
                                request_id='bundle-check', bounded_payload={})
        self.assertIn('warnings', result)
        self.assertEqual(result['warnings'], warnings)


if __name__ == '__main__':
    unittest.main()
