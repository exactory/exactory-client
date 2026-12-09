"""Finding-v3 documentary evidence and historical contract boundaries."""

import copy
import hashlib
import json
import unittest
from types import MappingProxyType

from research_harness import native_review as review, openness_final_pages as pages
from research_harness import review_composition as composition
from research_harness.artifacts import describe_artifact
from research_harness.errors import ResearchError
from research_harness.evidence import digest
from research_harness.source_links import span_locator


class Artifacts:
    def __init__(self):
        self.bodies = {}

    def put(self, content, media_type='application/json'):
        reference = describe_artifact(content, media_type)
        self.bodies[reference['sha256']] = content
        return reference

    def put_json(self, value):
        return self.put(json.dumps(value, sort_keys=True, ensure_ascii=False, separators=(",", ":")).encode())

    def read(self, reference):
        return self.bodies[reference['sha256']]


def fixture(form='base', outcome='supported_open', quote=None):
    artifacts = Artifacts()
    original = 'Question 1. Are there infinitely many graphs with exact rank five?'
    body = artifacts.put(original.encode(), 'text/plain; charset=utf-8')
    link = dict(version_id='arxiv:2601.00001v1', source_id='source-1', artifact=body,
                locator=span_locator(original, 0, len(original)))
    reading = dict(id='reading-1', version_id=link['version_id'], depth='fulltext',
                   inspections=[dict(link=link)])
    record = artifacts.put_json(reading)
    minimum = dict(schema_version=2, statement='There are infinitely many graphs with exact rank five.',
                   neighbours=['There are infinitely many graphs with rank at least five.'],
                   reading_digests=[digest(reading)], supporting_reading_digests=[],
                   searches=[], settling_work_id=link['version_id'] if outcome == 'already_solved' else None)
    native = dict(kind='result', subject_digest='a' * 64, claim_digest='b' * 64, reviewer=dict(actor_id='reader'),
        evidence=[dict(kind='blob', digest=record['sha256'], artifact=record),
                  dict(kind='artifact', digest=body['sha256'], artifact=body)],
        scientific_context=dict(openness_minimum=minimum, decisive_work_ids=[link['version_id']],
            audit_forecast=dict(outcomes={key: 'possible' if key == outcome else 'blocked'
                for key in ('supported_open', 'already_solved')})))
    entry = dict(version_id=link['version_id'], text_sha256=body['sha256'], text=original, status='verified')
    packet = dict(native=native, finding_index=dict(searches=[], fields={}, read_works=[]))
    if form == 'base':
        packet['reading_record'] = dict(turns=[dict(assignment_id='reading-turn')], excerpts=[entry])
    else:
        packet['reading_final'] = dict(protocol='exactory-openness-reading-v7', page=dict(targets=['t1', 't2']),
                                       entries=[dict(entry, unit='u2')])
        if form == 'closing':
            packet['reading_final']['closing'] = dict(rows=[])
    inventory = dict(units=[dict(handle='u2', kind='fulltext', identity=dict(kind='fulltext',
        version_id=link['version_id']), artifact=body)])
    assignment = dict(role='native_math', prompt=dict(parameters=dict(finding_version=3)),
                      reading_chain=dict(inventory=artifacts.put_json(inventory)))
    ground = dict(kind='field_has_question', text='The delivered work states this exact question.',
        work_id=link['version_id'], compared_statement=minimum['statement'], way='stated',
        relation=dict(kind='same_question', property='Both assert exact rank five.', count='Both assert infinitude.',
            hypotheses='Both concern finite graphs.', source_domain='Finite graphs.', candidate_domain='Finite graphs.',
            parameter_scope='No varying parameter.', explanation='The candidate is the stated question.'),
        basis=[dict(source=copy.deepcopy(link), unit=None if form == 'base' else 'u2', text=quote or original)])
    return artifacts, assignment, packet, ground


def answer(packet, grounds=(), outcome='unresolved'):
    return dict(schema_version=3, **{key: copy.deepcopy(packet['native'][key])
        for key in ('subject_digest', 'claim_digest', 'reviewer')}, findings=dict(
        **{key: 'The exact candidate is assessed.' for key in review.RESULT_FINDINGS},
        openness=dict(outcome=outcome, coverage='The exact candidate and neighbour were searched.',
                      reason='The documentary relation requires a response.', grounds=list(grounds))))


def bind_reading(artifacts, packet, links):
    reading = dict(id='reading-1', version_id=links[0]['version_id'], depth='fulltext',
                   inspections=[dict(link=link) for link in links])
    record = artifacts.put_json(reading)
    packet['native']['evidence'].append(dict(kind='blob', digest=record['sha256'], artifact=record))
    packet['native']['scientific_context']['openness_minimum']['reading_digests'] = [digest(reading)]


def validate_form(form, artifacts, assignment, packet, ground):
    if form == 'page':
        pages.validate_finding_page(packet, ['t1'], dict(targets=[dict(formulation='t1', coverage='Checked.',
            grounds=[ground], sentence='The question is stated.')]), artifacts=artifacts, assignment=assignment)
    elif form == 'closing':
        closing = dict(**{key: 'Assessed.' for key in review.RESULT_FINDINGS}, outcome='unresolved',
                       reason='The question is stated.', grounds=[ground])
        pages.validate_finding_closing(packet, closing, artifacts=artifacts, assignment=assignment)
    else:
        review.validate_finding(packet, answer(packet, [ground]), finding_version=3,
                                artifacts=artifacts, assignment=assignment)


def physical_fixture(form, *, current=False):
    artifacts, assignment, packet, ground = fixture('closing' if form == 'closing' else 'page')
    inventory = json.loads(artifacts.read(assignment['reading_chain']['inventory']))
    logical = inventory['units'][0]
    logical['bodies'] = ['u1']
    inventory['material'] = [dict(handle='u1', kind='fulltext', artifact=logical['artifact'], units=['u2'])]
    assignment['reading_chain']['inventory'] = artifacts.put_json(inventory)
    ground['basis'][0]['unit'] = 'u1'
    entry = packet['reading_final']['entries'][0]
    entry['unit'] = 'u1'
    if current:
        packet['evidence'] = [dict(handle='u1', artifact=logical['artifact'], encoding='utf-8', content=entry['text'])]
        packet['reading_final']['entries'] = []
    return artifacts, assignment, packet, ground


class FindingV3Tests(unittest.TestCase):
    def validate(self, form='base', change=None, outcome='unresolved'):
        artifacts, assignment, packet, ground = fixture(form)
        if change:
            change(ground)
        review.validate_finding(packet, answer(packet, [ground], outcome), finding_version=3,
                                artifacts=artifacts, assignment=assignment)

    def test_documentary_ground_is_valid_in_all_three_forms(self):
        for form in ('base', 'page', 'closing'):
            with self.subTest(form=form):
                self.validate(form)

    def test_ground_blocks_both_resolved_outcomes_even_with_possible_forecast(self):
        for outcome in ('supported_open', 'already_solved'):
            artifacts, assignment, packet, ground = fixture(outcome=outcome)
            with self.subTest(outcome=outcome), self.assertRaises(ResearchError) as caught:
                review.validate_finding(packet, answer(packet, [ground], outcome), finding_version=3,
                                        artifacts=artifacts, assignment=assignment)
            self.assertEqual(caught.exception.details['path'], '/findings/openness/outcome')

    def test_closed_shapes_and_nonempty_relation_members(self):
        changes = [lambda g: g.update(extra='unsupported'), lambda g: g.update(way='routine'),
                   lambda g: g.update(compared_statement=' '), lambda g: g['relation'].update(count=' '),
                   lambda g: g['relation'].update(kind='analogy'), lambda g: g['relation'].update(extra=True),
                   lambda g: g.update(basis=[]), lambda g: g['basis'][0].update(extra=True),
                   lambda g: g['basis'][0].update(text=' ')]
        for form in ('base', 'page', 'closing'):
            for index, change in enumerate(changes):
                with self.subTest(form=form, change=index), self.assertRaises(ResearchError):
                    self.validate(form, change)

    def test_work_source_locator_unit_and_passage_are_authenticated(self):
        changes = [lambda g: g.update(work_id='arxiv:2601.99999v1'),
                   lambda g: g['basis'][0]['source'].update(source_id='invented'),
                   lambda g: g['basis'][0]['source'].update(version_id='arxiv:2601.99999v1'),
                   lambda g: g['basis'][0]['source']['locator'].update(end=999999),
                   lambda g: g['basis'][0].update(text='This quotation was never delivered.'),
                   lambda g: g['basis'][0].update(unit='u999')]
        for form in ('base', 'page', 'closing'):
            for index, change in enumerate(changes):
                with self.subTest(form=form, change=index), self.assertRaises(ResearchError):
                    self.validate(form, change)

    def test_provenance_fields_follow_the_delivery_form(self):
        self.validate('base', lambda g: g.update(turns=['reading-turn']))
        for form, field, value in (('base', 'refs', []), ('base', 'turns', ['invented']),
                                   ('page', 'turns', []), ('closing', 'turns', [])):
            with self.subTest(form=form, field=field), self.assertRaises(ResearchError):
                self.validate(form, lambda g: g.update(**{field: value}))

    def test_normalized_quotes_use_only_the_recorded_t404_contract(self):
        artifacts, assignment, packet, ground = fixture('page')
        original = 'Question 1. The con\ufb01guration of cafe\u0301 has a connected component.'
        body = artifacts.put(original.encode(), 'text/plain; charset=utf-8')
        link = ground['basis'][0]['source']
        link.update(artifact=body, locator=span_locator(original, 0, len(original)))
        reading = dict(id='reading-1', version_id=ground['work_id'], depth='fulltext', inspections=[dict(link=link)])
        record = artifacts.put_json(reading)
        packet['native']['evidence'] = [dict(kind='blob', digest=record['sha256'], artifact=record),
                                      dict(kind='artifact', digest=body['sha256'], artifact=body)]
        packet['native']['scientific_context']['openness_minimum']['reading_digests'] = [digest(reading)]
        packet['reading_final']['entries'] = [dict(unit='u2', text=original, status='verified')]
        assignment['reading_chain']['inventory'] = artifacts.put_json(dict(units=[dict(handle='u2', kind='fulltext',
            identity=dict(kind='fulltext', version_id=ground['work_id']), artifact=body)]))
        ground['basis'][0]['text'] = 'The configuration of caf\u00e9 has a connected component.'
        with self.assertRaises(ResearchError):
            review.validate_finding(packet, answer(packet, [ground]), finding_version=3, artifacts=artifacts,
                                    assignment=assignment)
        from research_harness.review_prompt_paragraphs import append_prompt_paragraphs
        rendered = review.render_finding_prompt(3)
        base = dict(template_id='exactory-review-v7/native_math', template_hash=digest(rendered),
                    rendered_prompt_hash=digest(rendered), text=rendered, parameters=dict(finding_version=3))
        assignment['prompt'] = append_prompt_paragraphs(base, 'native_math',
            versions=['exactory-review-normalized-quotes-v1'])
        review.validate_finding(packet, answer(packet, [ground]), finding_version=3, artifacts=artifacts,
                                assignment=assignment)

    def test_closing_can_quote_source_text_delivered_in_its_current_turn(self):
        artifacts, assignment, packet, ground = fixture('closing')
        text = packet['reading_final']['entries'][0]['text']
        packet['reading_final']['entries'] = []
        source = ground['basis'][0]['source']
        inventory = json.loads(artifacts.read(assignment['reading_chain']['inventory']))
        inventory['units'][0]['bodies'] = ['b1']
        assignment['reading_chain']['inventory'] = artifacts.put_json(inventory)
        packet['evidence'] = [dict(handle='b1', artifact=source['artifact'], encoding='utf-8', content=text)]
        review.validate_finding(packet, answer(packet, [ground]), finding_version=3,
                                artifacts=artifacts, assignment=assignment)
        packet['evidence'][0]['handle'] = 'b999'
        with self.assertRaises(ResearchError):
            review.validate_finding(packet, answer(packet, [ground]), finding_version=3,
                                    artifacts=artifacts, assignment=assignment)

    def test_settled_neighbour_does_not_manufacture_a_ground(self):
        artifacts, assignment, packet, _ = fixture()
        packet['neighbour_status'] = dict(statement=packet['native']['scientific_context']['openness_minimum']['neighbours'][0],
                                          status='settled', property='Lower bound', count='Infinitude')
        before = copy.deepcopy(packet)
        review.validate_finding(packet, answer(packet, [], 'supported_open'), finding_version=3,
                                artifacts=artifacts, assignment=assignment)
        self.assertEqual(packet, before)

    def test_already_solved_requires_a_declared_settling_work(self):
        artifacts, assignment, packet, _ = fixture(outcome='already_solved')
        review.validate_finding(packet, answer(packet, [], 'already_solved'), finding_version=3,
                                artifacts=artifacts, assignment=assignment)
        packet['native']['scientific_context']['openness_minimum']['settling_work_id'] = None
        with self.assertRaises(ResearchError):
            review.validate_finding(packet, answer(packet, [], 'already_solved'), finding_version=3,
                                    artifacts=artifacts, assignment=assignment)

    def test_visual_quotes_require_a_text_to_capture_and_locator_mapping(self):
        for form in ('base', 'page', 'closing'):
            for substitution in ('capture', 'page'):
                with self.subTest(form=form, substitution=substitution):
                    artifacts, assignment, packet, ground = fixture(form)
                    original = artifacts.put(b'%PDF-authenticated-reading-fixture', 'application/pdf')
                    link = dict(ground['basis'][0]['source'], artifact=original,
                        locator=dict(kind='pdf', page_index=0, printed_page=None, region=[0, 0, 1, 1]))
                    other = dict(link, source_id='source-2', artifact=artifacts.put(
                        b'%PDF-another-capture-of-the-same-version', 'application/pdf')) if substitution == 'capture' else dict(
                        link, locator=dict(link['locator'], page_index=1))
                    text_link = dict(ground['basis'][0]['source'], source_id='source-2')
                    bind_reading(artifacts, packet, [link, other, text_link])
                    ground['basis'][0]['source'] = link
                    # The same version's retained text has no authenticated mapping
                    # to either capture or to page zero of the cited PDF.
                    with self.assertRaises(ResearchError) as caught:
                        validate_form(form, artifacts, assignment, packet, ground)
                    self.assertEqual(caught.exception.details['rule'], 'documentary_locator')

    def test_physical_handles_resolve_to_distinct_logical_units_in_all_final_forms(self):
        for form in ('whole-final', 'page', 'closing'):
            for current in (False, True):
                with self.subTest(form=form, current=current):
                    artifacts, assignment, packet, ground = physical_fixture(form, current=current)
                    validate_form(form, artifacts, assignment, packet, ground)

    def test_physical_handles_refuse_unmapped_or_different_source_or_artifact(self):
        for form in ('whole-final', 'page', 'closing'):
            for defect in ('unmapped', 'artifact', 'version', 'source'):
                with self.subTest(form=form, defect=defect):
                    artifacts, assignment, packet, ground = physical_fixture(form)
                    inventory = json.loads(artifacts.read(assignment['reading_chain']['inventory']))
                    if defect == 'unmapped':
                        inventory['material'][0]['units'] = []
                    elif defect == 'artifact':
                        inventory['material'][0]['artifact'] = artifacts.put(b'Other captured text.', 'text/plain')
                    else:
                        key = 'version_id' if defect == 'version' else 'source_id'
                        inventory['units'][0]['identity'][key] = 'another-source'
                    assignment['reading_chain']['inventory'] = artifacts.put_json(inventory)
                    with self.assertRaises(ResearchError) as caught:
                        validate_form(form, artifacts, assignment, packet, ground)
                    self.assertEqual(caught.exception.details['rule'], 'documentary_unit')

    def test_version_only_checked_excerpt_resolves_only_one_bound_body(self):
        from research_harness import review_excerpts
        from research_harness.openness_reading import _collect_unit_sources
        for bodies in (1, 2):
            with self.subTest(bodies=bodies):
                artifacts, assignment, packet, ground = fixture()
                link = ground['basis'][0]['source']
                rows = [dict(kind='fulltext', version_id=ground['work_id'], artifact=link['artifact'])]
                entries, _ = review_excerpts.check_excerpts({}, artifacts, [dict(version_id=ground['work_id'],
                    text=ground['basis'][0]['text'], purpose='Retain the stated question.')],
                    review_excerpts.create_allowances(), unit_sources=_collect_unit_sources(rows))
                self.assertEqual(entries[0]['status'], 'verified')
                self.assertNotIn('text_sha256', entries[0])
                packet['reading_record']['excerpts'] = entries
                if bodies == 2:
                    other_text = 'A second bound body of the very same work version.'
                    other_body = artifacts.put(other_text.encode(), 'text/plain; charset=utf-8')
                    other = dict(link, artifact=other_body, source_id='source-2',
                                 locator=span_locator(other_text, 0, len(other_text)))
                    bind_reading(artifacts, packet, [link, other])
                    with self.assertRaises(ResearchError) as caught:
                        validate_form('base', artifacts, assignment, packet, ground)
                    self.assertEqual(caught.exception.details['rule'], 'documentary_excerpt')
                else:
                    validate_form('base', artifacts, assignment, packet, ground)

    def test_version_only_excerpt_uses_all_authenticated_reading_sources(self):
        from research_harness import review_excerpts, openness_reading as reading
        from research_harness.bar_sources import descriptor
        artifacts, assignment, packet, ground = fixture()
        source = ground['basis'][0]['source']
        entries, _ = review_excerpts.check_excerpts({}, artifacts, [dict(version_id=ground['work_id'],
            text=ground['basis'][0]['text'], purpose='Retain the question.')], review_excerpts.create_allowances(),
            unit_sources=reading._collect_unit_sources([dict(kind='fulltext', version_id=ground['work_id'],
                                                           artifact=source['artifact'])]))
        sources = []
        packet['reading_record']['excerpts'] = [reading._compact_entry(entries[0], sources)]
        packet['reading_record']['sources'] = sources
        validate_form('base', artifacts, assignment, packet, ground)
        second = artifacts.put(b'A second bound text not quoted by this inspection.', 'text/plain; charset=utf-8')
        reading._add_source(sources, descriptor(second), dict(kind='fulltext', version_id=ground['work_id']))
        with self.assertRaises(ResearchError) as caught:
            validate_form('base', artifacts, assignment, packet, ground)
        self.assertEqual(caught.exception.details['rule'], 'documentary_excerpt')

    def test_documentary_mismatches_report_source_quote_and_stage_path(self):
        from research_harness.review_prompt_paragraphs import append_prompt_paragraphs
        from research_harness.review_text_matching import NORMALIZED_QUOTES_CONTRACT
        for form in ('base', 'whole-final', 'page', 'closing'):
            for normalized in (False, True):
                for boundary in ('locator', 'retained'):
                    with self.subTest(form=form, normalized=normalized, boundary=boundary):
                        artifacts, assignment, packet, ground = fixture('page' if form == 'whole-final' else form)
                        if normalized:
                            from research_harness import review_protocol
                            prompt = review.bind_finding_v3_prompt(review_protocol.canonical_prompt(
                                'native_math', version=7), 'base')
                            assignment['prompt'] = append_prompt_paragraphs(prompt, 'native_math',
                                versions=[NORMALIZED_QUOTES_CONTRACT])
                        submitted = ground['basis'][0]['text']
                        if boundary == 'locator':
                            submitted = submitted.replace('five', 'six')
                            ground['basis'][0]['text'] = submitted
                        else:
                            key = packet.get('reading_record', packet.get('reading_final'))
                            key['excerpts' if form == 'base' else 'entries'][0]['text'] = submitted.replace('five', 'six')
                        with self.assertRaises(ResearchError) as caught:
                            validate_form(form, artifacts, assignment, packet, ground)
                        details = caught.exception.details
                        prefix = ('/targets/0/grounds/0' if form == 'page' else '/grounds/0'
                                  if form == 'closing' else '/findings/openness/grounds/0')
                        self.assertEqual(details['path'], prefix + '/basis/0/' + (
                            'source/locator' if boundary == 'locator' else 'text'))
                        self.assertEqual(details['source'], ground['basis'][0]['source'])
                        self.assertEqual(details['compared_statement'], ground['compared_statement'])
                        self.assertEqual(details['submitted_quotation']['sha256'], hashlib.sha256(submitted.encode()).hexdigest())
                        self.assertEqual(details['submitted_quotation']['characters'], len(submitted))
                        self.assertEqual(details['submitted_quotation']['head'], submitted)
                        self.assertGreater(details['matching_prefix_characters'], 20)
                        self.assertGreater(details['normalized_matching_prefix_characters'], 20)
                        self.assertIsInstance(details['source_window_start'], int)
                        self.assertLessEqual(len(details['source_window']), 120)
                        self.assertTrue(details['source_window'].startswith('five' if boundary == 'locator' else 'six'))

    def test_mismatch_metadata_and_source_window_are_bounded(self):
        artifacts, assignment, packet, ground = fixture()
        original = ground['basis'][0]['text'] + ' Additional source context.' * 30
        body = artifacts.put(original.encode(), 'text/plain; charset=utf-8')
        source = ground['basis'][0]['source']
        source.update(artifact=body, locator=span_locator(original, 0, len(original)))
        bind_reading(artifacts, packet, [source])
        submitted = original.replace('five', 'six')
        ground['basis'][0]['text'] = submitted
        with self.assertRaises(ResearchError) as caught:
            validate_form('base', artifacts, assignment, packet, ground)
        details = caught.exception.details
        self.assertEqual(details['submitted_quotation'], dict(head=submitted[:200], characters=len(submitted),
            sha256=hashlib.sha256(submitted.encode()).hexdigest()))
        self.assertEqual(details['source_window'], original[original.index('five'):original.index('five') + 120])
        self.assertEqual(details['source_window_start'], original.index('five'))

    def test_unknown_versions_and_stages_are_typed_refusals(self):
        for version in (0, 4, True, '3', None):
            for selector in (review.find_ground_rules, review.find_ground_next_steps):
                with self.subTest(version=version, selector=selector), self.assertRaises(ResearchError):
                    selector(version)
            artifacts, assignment, packet, _ = fixture()
            with self.assertRaises(ResearchError):
                review.validate_finding(packet, answer(packet), finding_version=version, artifacts=artifacts)
        for stage in ('final', 'reading', '', None):
            with self.subTest(stage=stage), self.assertRaises(ResearchError):
                review.find_finding_text(3, stage)


class FindingV3ObligationTests(unittest.TestCase):
    def test_documentary_refusal_reports_the_exact_next_step_without_withdrawing(self):
        from research_harness.problem_claims import compute_statement_digest
        from research_harness.problem_openness import assess_openness
        _, assignment, packet, ground = fixture()
        statement = dict(id='statement-1', statement=packet['native']['scientific_context']['openness_minimum']['statement'],
                         neighbours=[], resolution_criteria='Prove or refute the exact statement.')
        finding = dict(id='review-1', assignment_id='review-1', statement_digest=compute_statement_digest(statement),
                       outcome='unresolved', grounds=[ground], minimum=dict(schema_version=2,
                       statement=statement['statement'], neighbours=[], searches=[], reading_digests=[], family_readings=[],
                       supporting_reading_digests=[], settling_work_id=None, duplicate_resolutions=[]))
        records = dict(problem_selection=dict(current=dict(statement_id='statement-1')),
                       problem_statement={'statement-1': statement}, problem_openness={'review-1': finding},
                       review_assignment={'review-1': assignment})
        before = copy.deepcopy(records)
        obligation = assess_openness(records, None)[0]
        self.assertEqual(obligation['code'], 'problem_openness_unresolved')
        self.assertEqual(obligation['grounds'][0]['next'],
            'Withdraw the candidate or correct the disputed documentary relation with evidence, '
            'then obtain a new appropriately bound review. The harness reports this obligation '
            'and does not record a withdrawal automatically.')
        self.assertEqual(records, before)


class FindingV3PagesTests(unittest.TestCase):
    def page_fixture(self):
        artifacts, assignment, packet, ground = fixture('page')
        assignment['context'] = dict(native_packet=artifacts.put_json(packet['native']))
        output = dict(targets=[dict(formulation='t1', coverage='The exact candidate was searched.',
            grounds=[ground], sentence='A delivered work states the candidate question.')])
        return artifacts, assignment, packet, ground, output

    def test_page_validates_documentary_evidence_at_its_boundary(self):
        artifacts, assignment, packet, ground, output = self.page_fixture()
        pages.validate_finding_page(packet, ['t1'], output, artifacts=artifacts, assignment=assignment)
        ground['way'] = 'routine'
        with self.assertRaises(ResearchError) as caught:
            pages.validate_finding_page(packet, ['t1'], output, artifacts=artifacts, assignment=assignment)
        self.assertEqual(caught.exception.details['path'], '/targets/0/grounds/0/way')

    def test_invalid_documentary_locators_enrich_diagnostics_and_never_crash_pages_or_closing(self):
        for case_name, mutate in (
            ('text_quote_mismatch', lambda loc: (
                loc.pop('sha256', None),
                loc.pop('excerpt', None),
                loc.update(kind='text', quote='Question 1. Are there finitely many graphs with exact rank five?'),
            )),
            ('span_hash_mismatch', lambda loc: (
                loc.pop('quote', None),
                loc.update(kind='span', sha256='0' * 64),
            )),
        ):
            with self.subTest(case=case_name):
                artifacts, assignment, packet, ground, output = self.page_fixture()
                source = ground['basis'][0]['source']
                link = source['link'] if 'link' in source else source
                mutate(link['locator'])
                whole_answer = pages._finding_answer(packet, [ground], ['Checked.', 'Checked.'])
                with self.assertRaises(ResearchError) as base_err:
                    review.validate_finding(packet, whole_answer, finding_version=3,
                                            artifacts=artifacts, assignment=assignment)
                self.assertEqual(base_err.exception.code, 'invalid_locator')
                self.assertEqual(base_err.exception.details['path'],
                                 '/findings/openness/grounds/0/basis/0/source/locator')
                self.assertEqual(base_err.exception.details['work_id'], ground['work_id'])
                self.assertIn('submitted_quotation', base_err.exception.details)
                self.assertIn('normalization_contract', base_err.exception.details)
                self.assertIn('matching_prefix_characters', base_err.exception.details)
                self.assertIn('source_window', base_err.exception.details)
                if case_name == 'text_quote_mismatch':
                    self.assertIn('locator_quotation', base_err.exception.details)
                    self.assertGreater(base_err.exception.details['matching_prefix_characters'], 10)
                with self.assertRaises(ResearchError) as page_err:
                    pages.validate_finding_page(packet, ['t1'], output, artifacts=artifacts, assignment=assignment)
                self.assertEqual(page_err.exception.code, 'invalid_locator')
                self.assertEqual(page_err.exception.details['path'],
                                 '/targets/0/grounds/0/basis/0/source/locator')
                packet['reading_final']['closing'] = dict(rows=[])
                closing = dict(**{key: 'The exact candidate is assessed.' for key in review.RESULT_FINDINGS},
                               outcome='unresolved', reason='Refused.', grounds=[ground])
                with self.assertRaises(ResearchError) as close_err:
                    pages.validate_finding_closing(packet, closing, artifacts=artifacts, assignment=assignment)
                self.assertEqual(close_err.exception.code, 'invalid_locator')
                self.assertEqual(close_err.exception.details['path'],
                                 '/grounds/0/basis/0/source/locator')

    def test_validate_link_fields_failure_enriches_full_documentary_diagnostics(self):
        for field_name, bad_value in (('source_id', ''), ('version_id', 'not a version'), ('locator', None)):
            with self.subTest(field=field_name):
                artifacts, assignment, packet, ground, output = self.page_fixture()
                source = ground['basis'][0]['source']
                link = source['link'] if 'link' in source else source
                link[field_name] = bad_value
                whole_answer = pages._finding_answer(packet, [ground], ['Checked.', 'Checked.'])
                with self.assertRaises(ResearchError) as base_err:
                    review.validate_finding(packet, whole_answer, finding_version=3,
                                            artifacts=artifacts, assignment=assignment)
                details = base_err.exception.details
                self.assertEqual(details['path'], '/findings/openness/grounds/0/basis/0/source')
                for key in ('source', 'work_id', 'compared_statement', 'submitted_quotation',
                            'normalization_contract', 'matching_prefix_characters', 'source_window'):
                    self.assertIn(key, details)
                with self.assertRaises(ResearchError) as page_err:
                    pages.validate_finding_page(packet, ['t1'], output, artifacts=artifacts, assignment=assignment)
                self.assertEqual(page_err.exception.details['path'], '/targets/0/grounds/0/basis/0/source')
                packet['reading_final']['closing'] = dict(rows=[])
                closing = dict(**{key: 'The exact candidate is assessed.' for key in review.RESULT_FINDINGS},
                               outcome='unresolved', reason='Refused.', grounds=[ground])
                with self.assertRaises(ResearchError) as close_err:
                    pages.validate_finding_closing(packet, closing, artifacts=artifacts, assignment=assignment)
                self.assertEqual(close_err.exception.details['path'], '/grounds/0/basis/0/source')

    def test_page_and_closing_translation_handles_details_none(self):
        from unittest import mock
        artifacts, assignment, packet, ground, output = self.page_fixture()
        packet['reading_final']['closing'] = dict(rows=[])
        closing = dict(**{key: 'The exact candidate is assessed.' for key in review.RESULT_FINDINGS},
                       outcome='unresolved', reason='Refused.', grounds=[ground])
        with mock.patch('research_harness.native_review.validate_finding',
                        side_effect=ResearchError('invalid_locator', 'bare error', None)):
            with self.assertRaises(ResearchError) as page_err:
                pages.validate_finding_page(packet, ['t1'], output, artifacts=artifacts, assignment=assignment)
            self.assertEqual(page_err.exception.code, 'invalid_locator')
            with self.assertRaises(ResearchError) as close_err:
                pages.validate_finding_closing(packet, closing, artifacts=artifacts, assignment=assignment)
            self.assertEqual(close_err.exception.code, 'invalid_locator')

    def test_page_named_gap_cannot_target_another_formulation(self):
        artifacts, assignment, packet, _, output = self.page_fixture()
        output['targets'][0]['grounds'] = [dict(kind='reviewer_gap', text='A missing source.',
            formulation=packet['native']['scientific_context']['openness_minimum']['neighbours'][0])]
        with self.assertRaises(ResearchError) as caught:
            pages.validate_finding_page(packet, ['t1'], output, artifacts=artifacts, assignment=assignment)
        self.assertEqual(caught.exception.details['rule'], 'gap_formulation')

    def test_composition_retains_ground_and_evidence_without_mutating_page(self):
        artifacts, assignment, packet, ground, output = self.page_fixture()
        page_outputs = [dict(targets=['t1'], output=output), dict(targets=['t2'], output=dict(targets=[
            dict(formulation='t2', coverage='The neighbour is settled with a different property.',
                 grounds=[], sentence='The lower bound is settled.')]))]
        before = copy.deepcopy(page_outputs)
        rule = composition.find_rule('native_math', packet)
        closing = dict(**{key: 'The exact candidate is assessed.' for key in review.RESULT_FINDINGS},
                       outcome='unresolved', reason='The documentary refusal is retained.', grounds=[])
        composed = composition.compose_output(rule, packet, page_outputs, closing)
        pages.require_retained_page_grounds(packet, composed, page_outputs)
        review.validate_finding(packet, composed, finding_version=3, artifacts=artifacts, assignment=assignment)
        self.assertEqual(composed['findings']['openness']['grounds'], [ground])
        self.assertEqual(page_outputs, before)
        composed['findings']['openness']['grounds'] = []
        with self.assertRaises(ResearchError):
            pages.require_retained_page_grounds(packet, composed, page_outputs)

    def test_closing_cannot_erase_a_page_refusal_with_either_resolved_outcome(self):
        artifacts, assignment, packet, _, _ = self.page_fixture()
        packet['reading_final']['closing'] = dict(rows=[['t1', ['field_has_question'], 'Documentary refusal.', []]])
        for outcome in ('supported_open', 'already_solved'):
            closing = dict(**{key: 'The exact candidate is assessed.' for key in review.RESULT_FINDINGS},
                           outcome=outcome, reason='A resolved assertion.', grounds=[])
            with self.subTest(outcome=outcome), self.assertRaises(ResearchError) as caught:
                pages.validate_finding_closing(packet, closing, artifacts=artifacts, assignment=assignment)
            self.assertEqual(caught.exception.details['path'], '/outcome')

    def test_closing_own_ground_requires_source_evidence_in_this_turn(self):
        artifacts, assignment, packet, ground, _ = self.page_fixture()
        packet['reading_final']['closing'] = dict(rows=[])
        packet['reading_final']['entries'] = []
        closing = dict(**{key: 'The exact candidate is assessed.' for key in review.RESULT_FINDINGS},
                       outcome='unresolved', reason='A documentary refusal.', grounds=[ground])
        with self.assertRaises(ResearchError):
            pages.validate_finding_closing(packet, closing, artifacts=artifacts, assignment=assignment)


class FindingV3VersionTests(unittest.TestCase):
    def test_v3_stage_binding_uses_distinct_recorded_version_and_hashes(self):
        from research_harness import review_protocol
        for stage in ('base', 'page', 'closing'):
            options = dict(version=7) if stage == 'base' else dict(reading_stage=stage,
                reading_protocol='exactory-openness-reading-v7')
            historical = review_protocol.canonical_prompt('native_math', **options)
            frozen = copy.deepcopy(historical)
            prompt = review.bind_finding_v3_prompt(historical, stage)
            self.assertEqual(prompt['parameters']['finding_version'], 3)
            self.assertIn(review.find_finding_text(3, stage), prompt['text'])
            self.assertIn('Rule 1. When no field_has_question ground applies,', prompt['text'])
            self.assertEqual(prompt['template_hash'], digest(prompt['text']))
            self.assertEqual(historical, frozen)

    def test_chain_selection_prefers_explicit_versions_to_historical_plan_metadata(self):
        from research_harness.openness_reading_v7 import find_chain_finding_version
        for version in (1, 2, 3):
            assignment = dict(prompt=dict(parameters=dict(finding_version=version)))
            self.assertEqual(find_chain_finding_version(assignment, dict(finding_index={})), version)
            self.assertEqual(find_chain_finding_version(dict(prompt=dict(parameters={})),
                dict(finding_version=version)), version)
        self.assertEqual(find_chain_finding_version({}, dict(finding_index={})), 2)
        with self.assertRaises(ResearchError):
            find_chain_finding_version(dict(prompt=dict(parameters=dict(finding_version=2))), dict(finding_version=3))
        with self.assertRaises(ResearchError):
            find_chain_finding_version({}, dict(finding_version=4))

    def test_notice_capacity_continuation_keeps_old_versions_and_supports_v3(self):
        from research_harness import openness_reading_v7 as v7, review_protocol
        packet = dict(reading_final=dict(protocol=v7.PROTOCOL, capacity={}), finding_index={})
        for version in (1, 2, 3):
            base = review_protocol.canonical_prompt('native_math', reading_stage='final', reading_protocol=v7.PROTOCOL)
            prompt = review.bind_finding_v3_prompt(base, 'base') if version == 3 else review_protocol.canonical_prompt(
                'native_math', reading_stage='final', reading_protocol=v7.PROTOCOL, finding_version=version)
            prior = dict(role='native_math', prompt=prompt)
            continued = v7._build_notice_capacity_prompt(prior, packet)
            self.assertEqual(review.find_finding_version(dict(prompt=continued)), version)
            self.assertEqual(continued['text'], prompt['text'])

    def test_historical_unversioned_reading_preserves_v2_index_and_final_stages(self):
        from unittest.mock import patch
        from research_harness import openness_reading_v7 as v7, review_protocol, review_route_capacity as capacity
        from research_harness import review_final_pages, review_prompt_paragraphs
        from v7_capacity_fixtures import build_route
        artifacts, _, source_packet, _ = fixture()
        native = source_packet['native']
        native['subject'] = dict(statement=native['scientific_context']['openness_minimum']['statement'])
        native['scientific_context']['minimum_gaps'] = []
        route = build_route('codex_cli_v1', 'gpt-6-astra')
        gaps = artifacts.put_json([])
        built = v7.plan_inventory([dict(kind='record', record_kind='minimum_gaps', record_id='minimum_gaps',
            artifact=gaps)], {gaps['sha256']: artifacts.read(gaps)})
        with patch.object(v7, 'build_inventory', return_value=built):
            admission = v7.check_v7_admission({}, artifacts, route, native, finding_version=2)
        self.assertEqual(admission['state'], 'record')
        # Released v2 plans freeze an index but do not record finding_version.
        plan = admission['capacity_plan']
        plan.pop('finding_version')
        plan.pop('prompt_contracts', None)
        prompt = review_protocol.canonical_prompt('native_math', reading_stage='reading',
                                                  reading_protocol=v7.PROTOCOL, finding_version=2)
        self.assertNotIn('finding_version', prompt['parameters'])
        prior = dict(role='native_math', prompt=prompt)
        self.assertEqual(v7.find_chain_finding_version(prior, plan), 2)
        logical = dict(protocol=review_protocol.PROTOCOL, role='native_math', dossier_id=None,
                       reviewer_id=native['reviewer'], native=native)
        reading_packet, chain = v7.prepare_first_assignment({}, artifacts, dict(id='chain'), route, logical, [],
                                                            admission=admission)
        prior.update(capacity_plan=chain['capacity_plan'])
        bound_plan = capacity.read_chain_capacity_plan(artifacts, prior)
        self.assertEqual(v7.find_chain_finding_version(prior, artifacts=artifacts), 2)
        self.assertTrue(bound_plan['finding_index']['read_works'])
        inventory = json.loads(artifacts.read(chain['inventory']))
        state = json.loads(artifacts.read(chain['state']))
        self.assertIn('reading_turn', reading_packet)
        prior['prompt'] = review_protocol.canonical_prompt('native_math', reading_stage='reading',
            reading_protocol=v7.PROTOCOL, finding_version=2, capacity=reading_packet['reading_turn']['capacity'],
            **review_prompt_paragraphs.select_prompt_parameters('native_math',
                dict(reading_packet, subject=dict(kind='problem')), capacity_plan=bound_plan))
        self.assertNotIn('finding_version', prior['prompt']['parameters'])
        self.assertTrue(v7.matches_turn_prompt(prior, reading_packet, capacity_plan=bound_plan))
        limits = capacity.derive_plan_task_limits(bound_plan, 'final')
        final = v7.build_turn_packet(artifacts, route, logical, 'chain', 2, inventory, state, bound_plan, limits, 'final')
        self.assertEqual(final['finding_index'], plan['finding_index'])
        for stage in ('final', 'page', 'closing'):
            packet = copy.deepcopy(final)
            if stage in ('page', 'closing'):
                packet['reading_final']['page_plan_digest'] = 'c' * 64
            if stage == 'closing':
                packet['reading_final']['closing'] = dict(rows=[])
            continued = v7._build_notice_capacity_prompt(prior, packet, capacity_plan=bound_plan)
            self.assertEqual(continued['parameters']['finding_version'], 2)
            self.assertIn(review.find_finding_v2_text('base' if stage == 'final' else stage), continued['text'])
        # Exercise the paged packet builder as well as the whole-final builder.
        logical['finding_version'] = v7.find_chain_finding_version(prior, bound_plan)
        inputs, catalog, full = pages.build_final_inputs(artifacts, route, logical, 'chain', 2,
            inventory, state, bound_plan, limits, limits['material_allowance'])
        inputs['target_allowance'] = 1
        turns = review_final_pages.plan_final_turns(**inputs)
        page_plan = review_final_pages.build_page_plan('chain', digest(bound_plan), digest(state),
                                                      pages.read_final_currency(native, inventory), turns)
        for turn in turns:
            if turn['kind'] not in ('page', 'closing'):
                continue
            packet = pages.build_final_packet({}, artifacts, route, logical, 'chain', 2, inventory, state,
                bound_plan, limits, page_plan, turn, catalog=copy.deepcopy(catalog), full=copy.deepcopy(full))
            continued = v7._build_notice_capacity_prompt(prior, packet, capacity_plan=bound_plan)
            self.assertEqual(continued['parameters']['finding_version'], 2)
            if turn['kind'] == 'page':
                self.assertIn('finding_index', packet)
                self.assertEqual(packet['finding_index']['read_works'], plan['finding_index']['read_works'])

    def test_unversioned_reading_without_bound_plan_cannot_default_to_v1(self):
        from research_harness import openness_reading_v7 as v7, review_protocol
        prompt = review_protocol.canonical_prompt('native_math', reading_stage='reading',
                                                  reading_protocol=v7.PROTOCOL, finding_version=2)
        with self.assertRaises(ResearchError):
            v7.find_chain_finding_version(dict(prompt=prompt))

    def test_historical_plan_cannot_authenticate_a_downgraded_scientific_prompt(self):
        from research_harness import openness_reading_v7 as v7, review_protocol, review_route_capacity as capacity
        for stage in ('final', 'page', 'closing'):
            with self.subTest(stage=stage):
                artifacts = Artifacts()
                plan = dict(finding_index=dict(searches=[], fields={}, read_works=[]))
                assignment = dict(prompt=review_protocol.canonical_prompt('native_math', reading_stage=stage,
                    reading_protocol=v7.PROTOCOL, finding_version=1), capacity_plan=dict(
                    protocol=capacity.CAPACITY_PLAN_PROTOCOL, digest=digest(plan), artifact=artifacts.put_json(plan)))
                with self.assertRaises(ResearchError):
                    v7.find_chain_finding_version(assignment, plan)
                with self.assertRaises(ResearchError):
                    v7.find_chain_finding_version(assignment, artifacts=artifacts)

    def test_v3_admission_records_separate_finding_identity_and_retains_prompt_contracts(self):
        from unittest.mock import patch
        from research_harness import openness_reading_v7 as v7, review_prompt_paragraphs as paragraphs
        from v7_capacity_fixtures import build_route
        artifacts, _, packet, _ = fixture()
        native = packet['native']
        native.update(contract=dict(orchestration='problem_creation'), subject=dict(statement='The exact candidate.'))
        native['scientific_context']['minimum_gaps'] = []
        with patch.object(v7, 'build_inventory', return_value=v7.plan_inventory([], {})):
            admitted = v7.check_v7_admission({}, artifacts, build_route('codex_cli_v1', 'gpt-6-astra'),
                                             native, finding_version=3)
        self.assertEqual(admitted['state'], 'record')
        plan = admitted['capacity_plan']
        self.assertEqual(plan['finding_version'], 3)
        self.assertIn(paragraphs.GAP_BASIS_VERSION, plan['prompt_contracts']['paragraph_versions'])
        self.assertIn(paragraphs.NORMALIZED_QUOTES_CONTRACT, plan['prompt_contracts']['paragraph_versions'])
        self.assertIn('finding_index', plan)

    def test_unknown_chain_version_cannot_build_a_packet(self):
        from research_harness import openness_reading_v7 as v7
        with self.assertRaises(ResearchError):
            v7.build_turn_packet(None, None, dict(native={}), 'chain', 1, {}, {},
                                 dict(finding_version=4), {}, 'final')


class FindingV3TextTests(unittest.TestCase):
    def test_historical_constants_keep_their_exact_bytes(self):
        expected = {
            'GROUND_RULES': 'f0890a52f2b6821433f1123ce9bb987c3737d471c1ff51a9745bcb930861c436',
            'GROUND_NEXT_STEPS': '308cb3c7e50ff77175431c1a7e63e0bef901e85636c2c566998fc84454ddf82b',
            'FINDING_RULES': '1c8e14894d804db3277dc19b47e3c2e7b108b7e84171fe33a28a2dc1bd42c06b',
            'FINDING_V2_TEXT': '0f5778812d31e6fcd4d2f3961bbc9f5602fb8591f2e7426938c34c148a3bf51e',
            'FINDING_V2_PAGE_TEXT': '59de5397db4534ed3dfb8b99760f9bbf09dac62e0f91c788e01ea4f7c9aaa80d',
            'FINDING_V2_CLOSING_TEXT': 'e73374983510934eb5dc1c2f167fb73a6364cce82e00d3769a928f0ead2b018a',
            'PROBLEM_OPENNESS_PROMPT': '312a3d25fd8c2624a403ef188090b070e498a20236b81cd4456acd040e710e3d'}
        for key, value in expected.items():
            self.assertEqual(hashlib.sha256(repr(getattr(review, key)).encode()).hexdigest(), value, key)

    def test_new_globals_are_deeply_immutable_and_old_grounds_stay_separate(self):
        self.assertIsInstance(review.GROUND_RULES_V3, MappingProxyType)
        self.assertIsInstance(review.GROUND_NEXT_STEPS_V3, MappingProxyType)
        for rule in review.GROUND_RULES_V3.values():
            with self.assertRaises(TypeError):
                rule['next'] = 'Changed'
        with self.assertRaises(TypeError):
            review.FINDING_RULES_V3[0]['outcome'] = 'supported_open'
        self.assertNotIn('field_has_question', review.find_ground_rules(2))
        self.assertIn('field_has_question', review.find_ground_rules(3))
        self.assertEqual(review.find_finding_text(1, 'base'), '')
        self.assertEqual(review.find_finding_text(2, 'page'), review.find_finding_v2_text('page'))

    def test_v3_prompt_renders_the_exact_ordered_rules(self):
        rendered = review.render_finding_prompt(3)
        self.assertIn('Rule 1. When no field_has_question ground applies,', rendered)
        self.assertIn('return already_solved with empty grounds.', rendered)
        self.assertIn('A supported field_has_question ground requires unresolved', rendered)
        self.assertNotIn('Finding rules version 2.', rendered)
        self.assertIn('field_has_question:', rendered)

    def test_closing_rejects_resolved_outcome_when_condensed_block_hides_documentary_ground(self):
        artifacts, assignment, packet, ground = fixture('closing')
        state = dict(final_progress=dict(p1=dict(kind='page', terminal=True, targets=['t1'],
            output=dict(targets=[dict(formulation='t1', coverage='Checked.', sentence='Refused.', grounds=[ground])]))))
        assignment = copy.deepcopy(assignment)
        assignment['reading_chain']['state'] = artifacts.put_json(state)
        packet['reading_final']['closing'] = dict(rows=[dict(block='b1', summary='Condensed page decision.')])
        for outcome in ('supported_open', 'already_solved'):
            closing = dict(**{key: 'Assessed.' for key in review.RESULT_FINDINGS},
                           outcome=outcome, reason='Resolved claim.', grounds=[])
            with self.subTest(outcome=outcome), self.assertRaises(ResearchError) as caught:
                pages.validate_finding_closing(packet, closing, artifacts=artifacts, assignment=assignment)
            self.assertEqual(caught.exception.details['path'], '/outcome')
        unresolved = dict(**{key: 'Assessed.' for key in review.RESULT_FINDINGS},
                          outcome='unresolved', reason='Retains condensed documentary refusal.', grounds=[])
        pages.validate_finding_closing(packet, unresolved, artifacts=artifacts, assignment=assignment)

    def test_v3_closing_and_page_size_checks_report_review_shape(self):
        artifacts, assignment, packet, _ = fixture('closing')
        closing = dict(**{key: 'Assessed.' for key in review.RESULT_FINDINGS},
                       outcome='unresolved', reason='r' * 17000, grounds=[])
        with self.assertRaises(ResearchError) as caught:
            pages.validate_finding_closing(packet, closing, artifacts=artifacts, assignment=assignment)
        self.assertEqual(caught.exception.code, 'review_composition_conflict')
        self.assertEqual(getattr(caught.exception, 'contract_check', None), 'review.shape')
        p_artifacts, p_assignment, p_packet, _ = fixture('page')
        page_out = dict(targets=[dict(formulation='t1', coverage='Checked.', sentence='s' * 1000, grounds=[])])
        with self.assertRaises(ResearchError) as caught:
            pages.validate_finding_page(p_packet, ['t1'], page_out, artifacts=p_artifacts, assignment=p_assignment)
        self.assertEqual(caught.exception.code, 'review_composition_conflict')
        self.assertEqual(getattr(caught.exception, 'contract_check', None), 'review.shape')

    def test_v2_and_v3_validator_fields_have_composition_owners(self):
        import inspect
        for version in (2, 3):
            _, _, packet, _ = fixture('page')
            packet['reading_final']['finding_version'] = version
            rule = composition.find_rule('native_math', packet)
            sources = {row['validator']: inspect.getsource(getattr(review, row['validator'].split('.')[1]))
                       for row in rule['validator_contracts']}
            with self.subTest(finding_version=version):
                composition.validate_validator_ownership(rule, sources)


if __name__ == '__main__':
    unittest.main()
