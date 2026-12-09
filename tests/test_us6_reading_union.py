"""Half-open source coverage stays inside one eligible complete reading."""

from __future__ import annotations

import copy

from literature_fixtures import LiteratureCase
from research_harness import literature, reading, source_links
from research_harness.errors import ResearchError
from research_harness.review_reading import describe_reading_capture


class ReadingUnionTests(LiteratureCase):
    def fixture(self, content="AB", ranges=((0, 1), (1, 2)), *, record=True):
        version = self.metadata()
        capture = self.capture(version, pdf_text=content)
        links = [dict(version_id=version, source_id=capture['source_id'], artifact=capture['text'],
                      locator=source_links.span_locator(content, start, end)) for start, end in ranges]
        whole = dict(links[0], locator=source_links.span_locator(content, 0, len(content)))
        bundle = dict(id='split', version_id=version, source_id=capture['source_id'], scope='article',
                      completeness='complete', units=[dict(id='unit-' + str(i),
                          kind='bibliography' if i == len(links) - 1 else 'text', required=True, link=link)
                          for i, link in enumerate(links)],
                      inventory=dict(text='The saved article and bibliography occupy these units.', links=[whole]),
                      bibliography=dict(complete=True, unit_id='unit-' + str(len(links) - 1), entries=[]),
                      resolutions=[])
        self.mutate(literature.import_bundle, bundle)
        if record:
            self.assertEqual(self.mutate(reading.record_reading, self.full_note(bundle))['result']['status'], 'complete')
        return self.store.snapshot()['records'], capture, whole, bundle

    def test_ab_adjacent_required_inspections_cover_the_whole_citation(self):
        records, capture, citation, _ = self.fixture()
        self.assertEqual(reading.current_readings(records, self.artifacts, citation['version_id'])[0][0]
                         ['assessment']['status'], 'complete')
        try:
            result = reading.validate_read_evidence(records, self.artifacts, citation)
        except ResearchError as error:
            self.fail('Complete AB inspections [0,1) + [1,2) must cover [0,2): ' + error.code)
        self.assertEqual(result['reading_id'], 'full')
        handoff = describe_reading_capture(records, self.artifacts, capture, [citation])
        self.assertEqual(handoff['bundle_id'], 'split')
        self.assertEqual(handoff['prerequisites'], [])

    def test_overlap_duplicates_unsorted_and_legacy_locators(self):
        records, _, citation, _ = self.fixture('ABCD', ((0, 3), (2, 4)))
        original = copy.deepcopy(records['reading']['full']['inspections'])
        for kind in ('span', 'text'):
            for order in ((0, 1), (1, 0), (1, 0, 1, 0)):
                with self.subTest(kind=kind, order=order):
                    records['reading']['full']['inspections'] = [copy.deepcopy(original[i]) for i in order]
                    if kind == 'text':
                        for inspection in records['reading']['full']['inspections']:
                            loc = inspection['link']['locator']
                            inspection['link']['locator'] = dict(kind='text', start=loc['start'], end=loc['end'],
                                                                 quote='ABCD'[loc['start']:loc['end']])
                    self.assertEqual(reading.validate_read_evidence(records, self.artifacts, citation)['reading_id'], 'full')
        self.assertFalse(source_links.contains(original[0]['link'], citation, records))

    def test_whitespace_gap_has_exact_source_and_coordinates_in_handoff(self):
        from research_harness.review_reading import collect_missing_readings
        records, _, citation, _ = self.fixture('A B', ((0, 1), (2, 3)))
        with self.assertRaises(ResearchError) as caught:
            reading.validate_read_evidence(records, self.artifacts, citation)
        self.assertEqual(caught.exception.code, 'reading_missing')
        coverage, = caught.exception.details['coverage']
        self.assertEqual(coverage['reading_id'], 'full')
        self.assertEqual(coverage['source_id'], citation['source_id'])
        self.assertEqual(coverage['artifact'], citation['artifact'])
        self.assertEqual(coverage['original_sha256'], source_links.original_identity(records, citation))
        self.assertEqual(coverage['uncovered_intervals'], [dict(start=1, end=2)])
        self.assertEqual(coverage['coordinate_unit'], 'unicode_code_points')
        self.assertEqual(coverage['interval_semantics'], 'half_open')
        output = dict(value=dict(evidence=[dict(kind='source', link=citation)], assurances=[], work_items=[],
                                 objection_findings=[]), objections=[])
        before = copy.deepcopy(output)
        row, = collect_missing_readings(records, self.artifacts, output)
        self.assertEqual(output, before)
        self.assertEqual(row['citations'], [dict(path='/value/evidence/0', **citation)])
        self.assertEqual(row['coverage'][0]['path'], '/value/evidence/0')
        self.assertEqual(row['coverage'][0]['coverage'], [coverage])
        self.assertEqual(row['message'], 'No single eligible complete reading covers the cited text. Inspect the '
                         'uncovered intervals in the named source, record the reading, and run review-series again for the same head.')

    def test_unicode_combining_marks_and_crlf_count_saved_code_points(self):
        content = 'Aé\u0301\r\n界B'
        records, _, citation, _ = self.fixture(content, ((0, 2), (2, len(content))))
        self.assertEqual(source_links.uncovered_text_intervals(
            [i['link'] for i in records['reading']['full']['inspections']], citation, records), [])
        citation['locator'] = source_links.span_locator(content, 1, 4)
        self.assertEqual(reading.validate_read_evidence(records, self.artifacts, citation)['reading_id'], 'full')

    def test_gaps_are_clipped_ordered_and_independent_of_unrelated_intervals(self):
        records, _, citation, _ = self.fixture('ABCDEFG', ((1, 2), (3, 4), (5, 6)))
        links = [i['link'] for i in records['reading']['full']['inspections']]
        self.assertEqual(source_links.uncovered_text_intervals(list(reversed(links)), citation, records),
                         [dict(start=0, end=1), dict(start=2, end=3), dict(start=4, end=5), dict(start=6, end=7)])
        citation['locator'] = source_links.span_locator('ABCDEFG', 2, 5)
        self.assertEqual(source_links.uncovered_text_intervals(links, citation, records),
                         [dict(start=2, end=3), dict(start=4, end=5)])

    def test_delivered_part_keeps_original_citation_and_handoff_path(self):
        from research_harness.bar_sources import descriptor
        from research_harness.review_reading import collect_missing_readings
        from research_harness.review_refusal_notice import PROTOCOL
        records, _, whole, _ = self.fixture('XA B', ((0, 2), (3, 4)))
        artifact = self.artifacts.put(b'A B', 'text/plain')
        citation = dict(whole, artifact=artifact, locator=source_links.span_locator('A B', 0, 3))
        packet = dict(output_refusal=dict(protocol=PROTOCOL), source_deliveries=[dict(
            status='delivered', version_id=whole['version_id'], excerpt=artifact, part=dict(start=1, end=4),
            origin=dict(source_id=whole['source_id'], artifact_descriptor=descriptor(whole['artifact'])))])
        output = dict(value=dict(evidence=[dict(kind='source', link=citation)], assurances=[], work_items=[],
                                 objection_findings=[]), objections=[])
        row, = collect_missing_readings(records, self.artifacts, output, packets=[packet])
        self.assertEqual(row['citations'], [dict(path='/value/evidence/0', **citation)])
        diagnosis, = row['coverage']
        self.assertEqual(diagnosis['path'], '/value/evidence/0')
        self.assertEqual(diagnosis['artifact_path'], whole['artifact']['path'])
        self.assertEqual(diagnosis['coverage'][0]['uncovered_intervals'], [dict(start=2, end=3)])
        self.assertEqual(diagnosis['coverage'][0]['artifact'], whole['artifact'])

    def test_malformed_citations_and_bundle_units_keep_locator_refusals(self):
        records, capture, citation, _ = self.fixture()
        locators = [None, {}, dict(kind='unknown')]
        for start, end in ((0, 0), (-1, 1), (2, 1), (0, 3), (False, 1), (0, True), (0.0, 1), (0, '2')):
            locators.append(dict(citation['locator'], start=start, end=end))
        locators.extend((dict(citation['locator'], sha256='0' * 64), dict(citation['locator'], excerpt='wrong')))
        for locator in locators:
            with self.subTest(locator=locator):
                bad = dict(citation, locator=locator)
                self.assert_error('invalid_locator', lambda: reading.validate_read_evidence(records, self.artifacts, bad))
        for required in (False, True):
            changed = copy.deepcopy(records)
            unit = changed['source_bundle']['split']['units'][0]
            unit['required'] = required
            unit['link']['locator']['sha256'] = '0' * 64
            result = describe_reading_capture(changed, self.artifacts, capture, [citation])
            self.assertIsNone(result['bundle_id'])
            self.assertEqual(result['pending'][0]['code'], 'invalid_locator')

    def test_eligibility_depth_target_stale_bundle_and_missing_required_inspection(self):
        records, _, citation, _ = self.fixture()
        for options in (dict(eligible_reading_ids=[]), dict(target=dict(id=citation['version_id'], sha256='0' * 64))):
            with self.subTest(options=options), self.assertRaises(ResearchError) as caught:
                reading.validate_read_evidence(records, self.artifacts, citation, **options)
            self.assertEqual(caught.exception.code, 'reading_missing')
            self.assertEqual(caught.exception.details['coverage'], [])
            self.assertEqual(caught.exception.details['coverage_status'], 'no_eligible_complete_reading')
        for change in ('depth', 'stale', 'missing'):
            changed = copy.deepcopy(records)
            note = changed['reading']['full']
            if change == 'depth':
                note['depth'] = 'passage'
                note.pop('bundle_id')
            elif change == 'stale':
                bundle = copy.deepcopy(changed['source_bundle']['split'])
                bundle['id'] = 'new'
                bundle['units'].append(dict(id='new-unit', kind='text', required=True, link=citation))
                changed['source_bundle']['new'] = bundle
                for selection in changed['bundle_selection'].values():
                    selection['bundle_id'] = 'new'
            else:
                note['inspections'].pop()
            with self.subTest(change=change), self.assertRaises(ResearchError) as caught:
                reading.validate_read_evidence(changed, self.artifacts, citation)
            self.assertEqual(caught.exception.code, 'reading_missing')
            self.assertEqual(caught.exception.details['coverage'], [])

    def test_complementary_optional_inspections_in_complete_readings_never_splice(self):
        records, _, citation, _ = self.fixture('ABC', ((0, 1), (1, 2), (2, 3)))
        records['source_bundle']['split']['units'][1]['required'] = False
        records['source_bundle']['split']['units'][2]['required'] = False
        full = records['reading'].pop('full')
        for name, optional in (('left', 1), ('right', 2)):
            records['reading'][name] = dict(full, id=name,
                inspections=[full['inspections'][0], full['inspections'][optional]])
        accepted, _ = reading.current_readings(records, self.artifacts, citation['version_id'])
        self.assertEqual([r['id'] for r in accepted], ['left', 'right'])
        with self.assertRaises(ResearchError) as caught:
            reading.validate_read_evidence(records, self.artifacts, citation)
        self.assertEqual([(r['reading_id'], r['uncovered_intervals']) for r in caught.exception.details['coverage']],
                         [('left', [dict(start=2, end=3)]), ('right', [dict(start=1, end=2)])])

    def test_content_identity_reuses_receipts_but_not_versions_originals_extractions_or_bindings(self):
        records, capture, citation, _ = self.fixture()
        links = [i['link'] for i in records['reading']['full']['inspections']]
        duplicate = copy.deepcopy(capture)
        duplicate['source_id'] = 'identical-receipt'
        records['source']['identical-receipt'] = dict(records['source'][capture['source_id']], id='identical-receipt')
        records['work'][citation['version_id']]['fulltexts'].append(duplicate)
        alternate = dict(citation, source_id='identical-receipt')
        self.assertEqual(reading.validate_read_evidence(records, self.artifacts, alternate)['reading_id'], 'full')
        for control in ('version', 'original', 'extraction', 'component'):
            changed = copy.deepcopy(records)
            candidate = copy.deepcopy(alternate)
            other = changed['work'][citation['version_id']]['fulltexts'][-1]
            if control == 'version':
                version = self.metadata(version=2)
                changed['work'][version] = dict(changed['work'][citation['version_id']], id=version)
                candidate['version_id'] = version
            elif control == 'original':
                other['original'] = self.artifacts.put(b'%PDF-1.4\nDifferent original\n%%EOF', 'application/pdf')
                changed['source']['identical-receipt']['response'] = other['original']
            elif control == 'extraction':
                other['text'] = self.artifacts.put(b'ABC', 'text/plain')
                candidate['artifact'] = other['text']
            else:
                other['component'] = dict(status='bound', identity='different-assessed-binding')
            with self.subTest(control=control):
                # The helper consumes admitted identities; component admission is checked by validate_link.
                self.assertEqual(source_links.uncovered_text_intervals(links, candidate, changed), [dict(start=0, end=2)])
                if control != 'component':
                    self.assert_error('reading_missing', lambda: reading.validate_read_evidence(changed, self.artifacts, candidate))

    def test_nontext_locators_keep_single_link_containment(self):
        records, capture, _, _ = self.fixture()
        citation = dict(version_id=capture['requested_version_id'], source_id=capture['source_id'],
                        artifact=capture['original'], locator=dict(kind='pdf', page_index=0,
                            printed_page=None, region=[0, 0, 1, 1]))
        left = dict(citation, locator=dict(citation['locator'], region=[0, 0, 0.5, 1]))
        right = dict(citation, locator=dict(citation['locator'], region=[0.5, 0, 0.5, 1]))
        self.assertIsNone(source_links.uncovered_text_intervals([left, right], citation, records))
        note = records['reading']['full']
        for index, link in enumerate((left, right)):
            note['inspections'].append(dict(unit_id='visual-' + str(index), link=link, note='Inspected this page region.'))
            records['source_bundle']['split']['units'].append(
                dict(id='visual-' + str(index), link=link, kind='figure', required=False))
        self.assert_error('reading_missing', lambda: reading.validate_read_evidence(records, self.artifacts, citation))
        note['inspections'].append(dict(unit_id='whole', link=citation, note='Inspected the whole page.'))
        records['source_bundle']['split']['units'].append(dict(id='whole', link=citation, kind='figure', required=False))
        self.assertEqual(reading.validate_read_evidence(records, self.artifacts, citation)['reading_id'], 'full')
        for locator in (dict(kind='html', anchor=dict(kind='text', start=0, end=2, quote='AB')),
                        dict(kind='json', pointer='/value', value='AB')):
            self.assertIsNone(source_links.uncovered_text_intervals([], dict(citation, locator=locator), records))

    def test_v4_retained_final_adopts_split_reading_without_another_send(self):
        from unittest.mock import patch
        import test_review_session_v4_turns as turns
        from codex_route_fixtures import invoke_codex
        from research_harness import review_protocol as protocol, review_session_v4 as session
        from research_harness.review_composite import read_final_output
        from research_harness.review_continuation import plan_next
        from research_harness.review_series import run_series
        from research_harness.evidence import digest
        fixture = turns.SessionTurnsTests()
        self.addCleanup(fixture.doCleanups)
        fixture.setUp()
        case = fixture.case
        _, _, citation, bundle = ReadingUnionTests.fixture(case, record=False)
        initial = case.assign('bar', 'first', identifier='initial')
        self.assertEqual(fixture.read_packet(initial)['source_rules'], session.PROTOCOL)
        fixture.respond(initial, [dict(id='text', kind='source', version_id=citation['version_id'], depth='fulltext')])
        delivered = case.assign('bar', 'first', identifier='delivered', prior_assignment_id='initial')
        fixture.respond(delivered)
        final = case.assign('bar', 'first', identifier='final', prior_assignment_id='delivered')
        self.assertIn('session_final', fixture.read_packet(final))
        _, inventory, state = session.read_bound_session(case.artifacts, final)
        delivered_units = {row['unit'] for row in state['deliveries']}
        handle = next(row['handle'] for row in inventory['units']
                      if row['kind'] == 'fulltext' and row['handle'] in delivered_units)
        output = case.build_review_output('bar')
        output['value'].update(status='unresolved', evidence=[dict(ref=handle)])
        invoke_codex(case, final['id'], output)
        records = case.read_records()
        retained, _ = read_final_output(records, case.artifacts, final)
        before = copy.deepcopy(records['review_attempt'])
        retained_digest = digest(retained)
        with patch.object(protocol.transport, 'send_request', side_effect=AssertionError('Unexpected reviewer send')):
            plan = plan_next(records, case.artifacts, initial['id'])
            self.assertEqual((plan['state'], plan['code']), ('handoff', 'reading_missing'))
            self.assertEqual(plan['details']['readings'][0]['captures'][0]['bundle_id'], bundle['id'])
            case.mutate(reading.record_reading, case.full_note(bundle))
            rows = []
            self.assertEqual(run_series(case.store, initial['id'], emit=rows.append), 0)
        self.assertEqual(case.read_records()['review_attempt'], before)
        adopted = case.read_records()['value_review']['review:final']
        self.assertEqual(adopted['output_digest'], retained_digest)
        self.assertEqual(rows[-1]['state'], 'done')
