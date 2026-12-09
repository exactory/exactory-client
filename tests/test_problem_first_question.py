"""First-question contracts use authenticated evidence and preserve historical bytes."""

import copy
import json
import unittest
from unittest.mock import patch

from literature_fixtures import LiteratureCase
from research_harness import problem_first_question as first
from research_harness.errors import ResearchError
from research_harness.evidence import digest
from research_harness import problem_candidates, research_decisions, review_protocol


def relation(kind='other'):
    return dict(kind=kind, property='Exact rank, rather than a lower bound.',
                count='Infinitely many objects, rather than a density.',
                hypotheses='The hypotheses of both assertions are retained.',
                source_domain='The source domain.', candidate_domain='The candidate domain.',
                parameter_scope='No parameter is varied.', explanation='The assertions differ as specified.')


def entry(grounds=(), comparisons=None, case=12):
    return dict(nearest=comparisons or [dict(id='near', statement='A nearby assertion.', excerpt=None,
                    bar=None, relation=relation())], held=bool(grounds), grounds=list(grounds),
                carried_findings=[], decided_case=case, reason='One value does not establish a series.')


class FirstQuestionHelpers(LiteratureCase):
    def test_null_request_values_are_scoped_to_the_current_contract(self):
        from research_harness import bar_sources
        historical = dict(source_rules=bar_sources.PROTOCOL_V3)
        current = dict(historical, first_question_contract=first.contract())
        request = dict(id='inventory', kind='inventory_page', page=0)
        for stage in ('bar', 'slate', 'result'):
            with self.subTest(stage=stage):
                output = dict(stage=stage, support=None, value=None, source_requests=[request])
                self.assertEqual(bar_sources.pending(current, output), [request])
                with self.assertRaises(ResearchError):
                    bar_sources.pending(historical, output)
                pending = dict(id='full', kind='source', version_id='arxiv:2402.14112v1', depth='fulltext')
                self.assertEqual(bar_sources.pending(dict(current, pending_source_requests=[pending]),
                    dict(output, source_requests=[], settled_requests=['full'])), [])
        for malformed in (None, {}, dict(protocol=first.FIRST_QUESTION_PROTOCOL, cases_version=2)):
            with self.subTest(malformed=malformed), self.assertRaises(ResearchError):
                bar_sources.pending(dict(historical, first_question_contract=malformed),
                                    dict(stage='result', support=None, value=None, source_requests=[request]))

    def test_complete_source_lineage_accepts_null_request_value_only_under_current_contract(self):
        from research_harness import bar_sources, review_source_complete as complete
        full_a = dict(id='full-a', kind='source', version_id='arxiv:2402.14112v1', depth='fulltext')
        full_b = dict(id='full-b', kind='source', version_id='arxiv:2409.17337v1', depth='fulltext')
        base_fields = dict(role='result', reviewer_id='r1', author_id='a1', dossier_id='d1', route_id='route-1')
        hist_ref = self.artifacts.put(json.dumps(dict(source_rules=bar_sources.PROTOCOL_V3)).encode(), 'application/json')
        hist_prior = dict(id='assign-hist', packet=hist_ref, **base_fields)
        with self.assertRaises(ResearchError) as caught:
            complete.requests_for_lineage({'review_assignment': {'assign-hist': hist_prior}}, self.artifacts, hist_prior,
                                          dict(stage='result', support=None, value=None, source_requests=[full_a]))
        self.assertEqual(caught.exception.code, 'invalid_review_source_request')
        self.assertEqual(caught.exception.details.get('path'), '/value')
        root_pkt = dict(source_rules=bar_sources.PROTOCOL_V3, first_question_contract=first.contract())
        root_ref = self.artifacts.put(json.dumps(root_pkt).encode(), 'application/json')
        root_prior = dict(id='assign-root', packet=root_ref, **base_fields)
        self.assertEqual(
            complete.requests_for_lineage({'review_assignment': {'assign-root': root_prior}}, self.artifacts, root_prior,
                                          dict(stage='result', support=None, value=None, source_requests=[full_a])),
            [full_a],
        )
        cont_pkt = dict(root_pkt, pending_source_requests=[full_a],
                        complete_source_delivery=dict(protocol=complete.PROTOCOL))
        cont_ref = self.artifacts.put(json.dumps(cont_pkt).encode(), 'application/json')
        cont_prior = dict(id='assign-cont', packet=cont_ref, history_assignment_id='assign-root', **base_fields)
        records = {'review_assignment': {'assign-root': root_prior, 'assign-cont': cont_prior}}
        self.assertEqual(
            complete.requests_for_lineage(records, self.artifacts, cont_prior,
                                          dict(stage='result', support=None, value=None, source_requests=[full_b])),
            [full_a, full_b],
        )
        bad_pkt = dict(source_rules=bar_sources.PROTOCOL_V3, first_question_contract=dict(protocol='other', cases_version=1))
        bad_ref = self.artifacts.put(json.dumps(bad_pkt).encode(), 'application/json')
        bad_prior = dict(id='assign-bad', packet=bad_ref, **base_fields)
        with self.assertRaises(ResearchError) as bad_caught:
            complete.requests_for_lineage({'review_assignment': {'assign-bad': bad_prior}}, self.artifacts, bad_prior,
                                          dict(stage='result', support=None, value=None, source_requests=[full_a]))
        self.assertEqual(bad_caught.exception.code, 'invalid_review_source_request')

    def test_unknown_composition_contract_does_not_fall_back_to_historical_rules(self):
        from research_harness import review_composition as composition
        for value in (None, {}, dict(protocol=first.FIRST_QUESTION_PROTOCOL, cases_version=True),
                      dict(protocol=first.FIRST_QUESTION_PROTOCOL, cases_version=2)):
            with self.subTest(contract=value), self.assertRaises(ResearchError) as caught:
                composition.find_rule('slate', dict(role='slate', subject=dict(kind='problem'), first_question_contract=value))
            self.assertEqual(caught.exception.code, 'invalid_review_context')

    def test_openness_v3_composition_uses_the_versioned_ground_selector(self):
        from research_harness import native_review, review_composition as composition
        packet = dict(native=dict(kind='result', scientific_context=dict(audit_forecast={}, openness_minimum={})),
                      finding_version=3)
        with patch.object(native_review, 'find_ground_rules', return_value={'field_has_question': {}}, create=True) as selector:
            rule = composition.find_rule('native_math', packet)
        self.assertEqual(rule['id'], composition.OPENNESS_FINDING_V3_RULE_ID)
        selector.assert_called_once_with(3)
        ground = rule['page_schema']['properties']['targets']['items']['properties']['grounds']['items']
        self.assertEqual(ground['properties']['kind']['values'], ['field_has_question'])
        self.assertTrue({'compared_statement', 'way', 'relation', 'basis'} <= set(ground['properties']))
        declared = next(row for row in rule['validator_contracts'] if row['subject'] == 'ground')
        self.assertTrue({'compared_statement', 'way', 'relation', 'basis'} <= set(declared['fields']))

    def test_historical_composition_rules_retain_their_complete_baseline_digest(self):
        from research_harness import review_composition as composition
        expected = dict(slate='69c908a2481ac410151f143d5b783a956261d8a641fec33fddac3ce76b3efbf8',
            result='361fe7f2bc68c1aabd53441c0294600dd2477534426331bb9f50d73fed90e51d',
            adjudicator='a3bfc468abfe341daf746cea66582d603974e5324b4ca477d7ee96a19b72c178')
        for role, pinned in expected.items():
            with self.subTest(role=role):
                self.assertEqual(digest(composition.find_rule(role, dict(role=role, subject=dict(kind='problem')))), pinned)

    def test_historical_source_rules_do_not_acquire_null_scientific_parameters(self):
        from research_harness import bar_sources
        for common_version in (4, 5):
            prompt = review_protocol.canonical_prompt('bar', source_rules=bar_sources.PROTOCOL_V3,
                                                     common_version=common_version)
            self.assertNotIn('problem_contract', prompt['parameters'])
            self.assertNotIn('first_question_contract', prompt['parameters'])
            if common_version == 4:
                self.assertTrue(review_protocol._prompt_matches(dict(role='bar', prompt=prompt, context={}, reassessment_required=False)))
    def test_shared_cases_preserve_changed_properties_counts_and_scope(self):
        from research_harness.review_prompt_paragraphs import FIRST_QUESTION_PROMPT_V1
        for text in ('Exact rank differs from a lower bound on rank.',
                     'Algebraic rank differs from analytic rank.', 'Infinitude differs from asymptotic density.',
                     'finite colouring', 'positive-density set',
                     'Cases 12 and 18 remove an automatic series refusal', '0 < |d| < X', '|K| >= C_n q^n'):
            self.assertIn(text, FIRST_QUESTION_PROMPT_V1)
        self.assertTrue(FIRST_QUESTION_PROMPT_V1.startswith('\n\n### First-question contract'))
        self.assertFalse(FIRST_QUESTION_PROMPT_V1.endswith('\n'))

    def test_empty_selection_does_not_weaken_nonempty_import_carry(self):
        records = dict(problem_objection_carry=dict(synthetic=dict(destination_origin='here', members=[dict(key='member')])) )
        with self.assertRaises(ResearchError) as caught:
            problem_candidates._verify_reviews(records, self.artifacts, [], [], [])
        self.assertEqual(caught.exception.code, 'problem_slate_review_unverified')
    def test_new_role_contract_is_explicit_and_historical_default_is_unchanged(self):
        from research_harness import review_protocol as protocol
        historical = protocol.canonical_prompt('slate', orchestration='problem_creation', version=6)
        current = protocol.canonical_prompt('slate', orchestration='problem_creation',
                    problem_contract=first.PROBLEM_PROTOCOL_V6, first_question_contract=first.contract())
        self.assertEqual(current['parameters']['problem_contract'], first.PROBLEM_PROTOCOL_V6)
        self.assertNotEqual(current['template_id'], historical['template_id'])
        self.assertIn('value.first_question', current['text'])
        self.assertNotIn('value.first_question', historical['text'])
        result = protocol.canonical_prompt('result', orchestration='problem_creation',
                    problem_contract=first.PROBLEM_PROTOCOL_V6, first_question_contract=first.contract())
        self.assertTrue(protocol.has_problem_result_rubric(dict(role='result', subject=dict(kind='problem'), prompt=result)))
        adjudicator = protocol.canonical_prompt('adjudicator', orchestration='problem_creation',
            problem_contract=first.PROBLEM_ADJUDICATOR_PROTOCOL_V3, first_question_contract=first.contract())
        self.assertTrue(protocol._matches_current_problem_adjudicator_prompt(adjudicator))

    def test_scientific_prompt_reconstructs_recorded_repair_and_excerpt_selectors(self):
        from research_harness import review_context_repair as repair
        for options in (dict(repair=True), dict(repair=True, repair_prompt=repair.EXHAUSTION_PROMPT_V1),
                        dict(excerpts=True)):
            with self.subTest(options=options):
                prompt = review_protocol.canonical_prompt('result', orchestration='problem_creation',
                    problem_contract=first.PROBLEM_PROTOCOL_V6, first_question_contract=first.contract(), **options)
                assignment = dict(role='result', prompt=prompt, context={}, reassessment_required=bool(options.get('repair')))
                self.assertTrue(review_protocol._prompt_matches(assignment))

    def test_new_paragraph_selection_does_not_upgrade_a_historical_chain(self):
        from research_harness import review_prompt_paragraphs as paragraphs
        packet = dict(subject=dict(kind='problem'), role='slate',
                      place_review=dict(protocol=paragraphs.SLATE_PLACES_PROTOCOL))
        old = paragraphs.select_prompt_parameters('slate', packet)
        self.assertEqual(old[paragraphs.PARAMETER], [paragraphs.SLATE_PLACES_PROTOCOL])
        packet.update(first_question_contract=first.contract(), problem_contract=first.PROBLEM_PROTOCOL_V6)
        new = paragraphs.select_prompt_parameters('slate', packet)
        self.assertIn(first.FIRST_QUESTION_PROTOCOL, new[paragraphs.PARAMETER])
        self.assertIn(paragraphs.SLATE_PLACES_PROTOCOL_V3, new[paragraphs.PARAMETER])
        self.assertNotIn(paragraphs.SLATE_PLACES_PROTOCOL, new[paragraphs.PARAMETER])

    def test_relation_is_closed_and_requires_every_comparison(self):
        self.assertEqual(first.COMPARISON_RELATION_KINDS,
                         ('same_question', 'instance', 'series_value', 'series_universal', 'form', 'other'))
        first.validate_comparison_relation(relation(), path='/relation')
        for key in first.COMPARISON_RELATION_FIELDS:
            with self.subTest(key=key), self.assertRaises(ResearchError) as caught:
                value = relation()
                value.pop(key)
                first.validate_comparison_relation(value, path='/relation')
            self.assertEqual(caught.exception.code, 'invalid_value_review')
            self.assertIn('path', caught.exception.details)


    def test_candidate_requires_nearest_and_explicit_open_item(self):
        for value in ({}, {'nearest': []}, {'nearest': [], 'open_item': None}):
            with self.subTest(value=value), self.assertRaises(ResearchError) as caught:
                first.validate_candidate_first_question_fields({}, self.artifacts, value)
            self.assertEqual(caught.exception.code, 'invalid_input')
            self.assertIn('path', caught.exception.details)

    def test_adjudication_covers_every_ground_once_and_aggregates(self):
        scope = dict(objection_id='first_question:r:c', ground_ids=['stated', 'pursued'])
        evidence = [dict(kind='record', record_kind='value_review', id='r', digest='0' * 64)]
        output = dict(objection_id=scope['objection_id'], disposition='not_upheld', reason='Both relations fail.',
                      evidence=evidence, correction_admissible=None, ground_decisions=[
                          dict(ground_id=key, disposition='not_upheld', reason='The scope differs.', evidence=evidence)
                          for key in scope['ground_ids']])
        first.validate_first_question_adjudication(scope, output)
        for mutate in (lambda row: row['ground_decisions'].pop(),
                       lambda row: row['ground_decisions'].append(copy.deepcopy(row['ground_decisions'][0])),
                       lambda row: row.update(disposition='not_binding'),
                       lambda row: row['ground_decisions'][1].update(disposition='unresolved')):
            with self.subTest(mutate=mutate), self.assertRaises(ResearchError):
                changed = copy.deepcopy(output)
                mutate(changed)
                first.validate_first_question_adjudication(scope, changed)


class FirstQuestionSelection(LiteratureCase):
    """Synthetic observations traverse the production request and binding path."""

    def setUp(self):
        super().setUp()
        from research_harness import bar_sources
        ordinary = patch.object(review_protocol, 'NEW_SESSION_RULES', (bar_sources.PROTOCOL_V3,))
        ordinary.start()
        self.addCleanup(ordinary.stop)
        from research_harness.problem_claims import initialize_problem
        from research_harness.reading import record_reading
        from research_harness.literature import import_bundle
        self.mutate(initialize_problem, dict(slug='first-question', area='math.CO', field='Finite sequences', authors=['author']))
        self.version = self.metadata()
        capture = self.capture(self.version, body='Question 1 asks for infinitely many objects of exact rank five. References: none.')
        bundle = self.bundle(self.version, capture=capture)
        self.mutate(import_bundle, bundle)
        self.mutate(record_reading, self.full_note(bundle))
        self.linked = dict(kind='source', link=self.link(self.version, capture['source_id'], capture['text']))
        self.supporting = capture['text']
        self.reading = dict(kind='record', record_kind='reading', id='full', digest=digest(self.records()['reading']['full']))
        self.mutate(review_protocol.record_route, dict(id='route', adapter='openai_responses_v1', model='fixture-model',
            endpoint='https://api.openai.com/v1/responses', configuration=dict(max_output_tokens=12000, timeout_seconds=5)))
        from visual_capacity_fixtures import install_bounded_binary_backend
        install_bounded_binary_backend(self, [self.records()['review_route']['route']])
        def probe(route, request, credential):
            packet = json.loads(request['input'][0]['content'].removeprefix('The packet below is JSON.\n'))
            return self.response(dict(allowed_control=packet['allowed_control'], evidence_control=packet['evidence_control'], excluded_controls=[]))
        with patch('research_harness.review_transport.send_request', side_effect=probe):
            self.mutate(review_protocol.probe_route, dict(id='probe', route_id='route'), credential='test-only')
        for name in ('a', 'b'):
            self.observe('bar', name)
        candidate = dict(id='c', previous=None, statement='Does a new invariant determine all finite sequences?',
            source=dict(kind='literature', reference='The fully read source.', evidence=[self.reading]),
            observation='A distinct invariant suggests another question.', neighbours=[],
            potential=dict(significance=dict(B1=2, B2=1), priority=2, readiness='pass'), notes='',
            disposition=dict(status='open', reason='Compare its scope.', evidence_needed=None),
            nearest=[dict(statement='The exact-rank question.', difference='This asks about a different invariant.', evidence=[self.reading])],
            open_item=dict(item='A missing explanation in the source.', evidence=[self.reading],
                           tie=dict(relation='The invariant is expected to explain the missing step.', standing='expected', evidence=[self.reading])))
        self.mutate(problem_candidates.record_candidate, candidate)

    def records(self):
        return self.store.snapshot()['records']

    @staticmethod
    def response(output):
        return dict(id='local-response', model='fixture-model', status='completed', output=[dict(type='message', role='assistant',
            content=[dict(type='output_text', text=json.dumps(output))])], usage=dict(input_tokens=1000000 if "allowed_control" in output else 37, output_tokens=12))

    def output(self, role, question=None):
        output = dict(stage=role, support=None, value=dict(status='sufficient', consequence='The field standard is explicit.',
            bar_ids=[] if role == 'bar' else ['r-bar-a', 'r-bar-b'], objective_adequacy='not_assessed', method_adequacy='not_assessed',
            reason=getattr(self, 'bar_reason', 'Field question: determine the exact rank for infinitely many objects.\n\nGap: explain a different invariant.'),
            evidence=[self.supporting], work_items=[], assurances=[] if role == 'bar' else [dict(kind=key, status='not_assessed',
                reason='Candidate potential only.', evidence=[self.supporting]) for key in research_decisions.PROBLEM_CHECKS],
            objection_findings=[], **(dict(rubric_potential=dict(c=dict(significance=dict(B1=2, B2=1), priority=2)),
                                         first_question=dict(c=question or entry())) if role == 'slate' else {})),
            objections=[], limitations=['Only the delivered evidence was assessed.'])
        if role == 'slate':
            candidates = problem_candidates.find_current_candidates(self.records())
            output['value']['rubric_potential'] = {key: dict(significance=dict(B1=2, B2=1), priority=2) for key in candidates}
            output['value']['first_question'] = {key: copy.deepcopy(
                question.get(key, entry()) if question is not None and 'nearest' not in question else question or entry())
                for key in candidates}
            findings = {}
            for value in output['value']['first_question'].values():
                for row in value['carried_findings']:
                    statuses = [ground['status'] for ground in row['ground_findings']]
                    status = 'resolved' if all(item == 'resolved' for item in statuses) else (
                             'continuing' if 'continuing' in statuses else 'contested')
                    findings[row['objection_id']] = dict(id=row['objection_id'], status=status,
                        reason='Every carried ground was assessed.', evidence=[self.linked])
            output['value']['objection_findings'] = list(findings.values())
        return output

    def assign(self, role, name, identifier=None, **context):
        if role == 'bar':
            context['source_links'] = [self.linked['link']]
        return self.mutate(review_protocol.record_assignment, dict(id=identifier or role + '-' + name, route_id='route', dossier_id=None,
            role=role, reviewer_id=name, author_id='author', context=context))['result']

    def observe(self, role, name, question=None, identifier=None, **context):
        assignment = self.assign(role, name, identifier=identifier, **context)
        output = self.output(role, question)
        with patch('research_harness.review_transport.send_request', return_value=self.response(output)):
            self.mutate(review_protocol.invoke_assignment, dict(id='run-' + assignment['id'], assignment_id=assignment['id']), credential='test-only')
        return self.mutate(research_decisions.record_value_review, dict(id='r-' + assignment['id'], dossier_id=None,
            assignment_id=assignment['id'], **output))['result']

    def pair(self, left=None, right=None):
        first_review = self.observe('slate', 'a', left)
        second_review = self.observe('slate', 'b', right, first_question_round='slate-a')
        return [first_review['id'], second_review['id']]

    def slate(self, reviews, selected=None):
        return self.mutate(problem_candidates.record_slate, dict(id='selected', selected=['c'] if selected is None else selected,
            deferred=[] if selected is None else [dict(candidate_id='c', evidence_needed='A stronger tie.')], rejected=[],
            bar_review_ids=['r-bar-a', 'r-bar-b'], review_ids=reviews, comparison='The invariant differs.',
            reason='' if selected is None else 'No candidate is ready.'))['result']

    def documentary(self, ways=('stated',)):
        comparisons = [dict(id='near', statement='The source asks for exact rank five.',
                            excerpt=dict(source=self.linked, unit=None, text='infinitely many objects of exact rank five'),
                            bar=None, relation=relation('instance'))]
        return entry([dict(id=way, way=way, nearest_ids=['near'], routine_basis=None, step=None,
                           reason='The delivered passage covers the exact candidate.') for way in ways], comparisons)

    def routine(self):
        return entry([dict(id='routine', way='routine', nearest_ids=['near'], routine_basis='named_statement',
            step=dict(starting_statement='The known determination.', operation='Apply the named finite computation.',
                      no_new_idea='The known method computes this answer directly.'), reason='The existing method decides this instance.')])

    def test_missing_pair_is_unreviewed_before_potential(self):
        with self.assertRaises(ResearchError) as caught:
            self.slate([])
        self.assertEqual(caught.exception.code, 'problem_slate_first_question_unreviewed')

    def test_passing_pair_is_admitted_and_selection_binds_scope(self):
        reviews = self.pair()
        assessment = first.evaluate_first_question(self.records(), self.artifacts, 'c', reviews)
        self.assertEqual(assessment['state'], 'admitted', assessment)
        saved = self.slate(reviews)
        self.assertEqual(saved['first_question_binding'], [assessment['scope']])
        self.assertEqual(problem_candidates.assess_slate(self.records(), self.artifacts), [])

    def test_posted_subject_exemption_does_not_apply_to_a_new_statement(self):
        from research_harness.problem_claims import compute_statement_digest
        records = self.records()
        slate = dict(id='historical', candidate_ids=['c'], selected=['c'], deferred=[], rejected=[],
            review_ids=[], bar_review_ids=['r-bar-a', 'r-bar-b'], recorded_revision=100)
        records['problem_slate'] = dict(historical=slate)
        old = dict(id='old', candidate_id='c', statement='The already posted question.', resolution_criteria='Decide it.')
        records['problem_statement'] = dict(old=old)
        records['problem_selection'] = dict(current=dict(statement_id='old'))
        records['problem_post'] = dict(post=dict(statement_digest=compute_statement_digest(old)))
        before = digest(slate)
        self.assertEqual(problem_candidates.assess_slate(records, self.artifacts), [])
        records['problem_statement']['new'] = dict(old, id='new', statement='A different question.')
        records['problem_selection']['current']['statement_id'] = 'new'
        self.assertEqual([row['code'] for row in problem_candidates.assess_slate(records, self.artifacts)],
                         ['problem_slate_first_question_unreviewed'])
        self.assertEqual(digest(slate), before)

    def test_wrong_subject_output_reviewer_or_effective_slot_is_unreviewed(self):
        reviews = self.pair()
        mutations = (
            lambda rows: rows['value_review'][reviews[0]].update(subject=dict(kind='problem', statement_id='wrong')),
            lambda rows: rows['value_review'][reviews[0]].update(output_digest='0' * 64),
            lambda rows: rows['value_review'][reviews[0]].update(reviewer_id='another-reviewer'),
            lambda rows: rows['review_assignment']['slate-a'].update(slot_id=rows['review_assignment']['slate-b']['slot_id']),
            lambda rows: rows['value_review'][reviews[0]].update(composite=dict(id='invented', digest='0' * 64)))
        for mutate in mutations:
            with self.subTest(mutate=mutate):
                records = copy.deepcopy(self.records())
                mutate(records)
                self.assertEqual(first.evaluate_first_question(records, self.artifacts, 'c', reviews)['state'], 'unreviewed')

    def test_a_missing_tie_defers_an_admitted_question_with_the_existing_code(self):
        candidate = {key: value for key, value in self.records()['problem_candidate']['c'].items() if key != 'recorded_revision'}
        candidate.update(id='without-tie', previous='c', open_item=None)
        self.mutate(problem_candidates.record_candidate, candidate)
        reviews = self.pair()
        self.assertEqual(first.evaluate_first_question(self.records(), self.artifacts, 'without-tie', reviews)['state'], 'admitted')
        with self.assertRaises(ResearchError) as caught:
            self.mutate(problem_candidates.record_slate, dict(id='no-tie', selected=['without-tie'], deferred=[], rejected=[],
                bar_review_ids=['r-bar-a', 'r-bar-b'], review_ids=reviews, comparison='Only the first judgment passed.', reason=''))
        self.assertEqual(caught.exception.code, 'problem_slate_candidate_below_threshold')

    def test_delivery_keeps_work_ownership_and_withholds_author_nearest(self):
        candidate = {key: value for key, value in self.records()['problem_candidate']['c'].items() if key != 'recorded_revision'}
        candidate.update(id='successor', previous='c')
        candidate['nearest'][0].update(statement='AUTHOR_ONLY_NEAREST_STATEMENT', difference='AUTHOR_ONLY_NEAREST_DIFFERENCE')
        self.mutate(problem_candidates.record_candidate, candidate)
        assignment = self.assign('slate', 'a')
        packet = review_protocol.read_slate_scientific_packet(self.records(), self.artifacts, assignment)
        text = json.dumps(packet)
        self.assertNotIn('AUTHOR_ONLY_NEAREST_STATEMENT', text)
        self.assertNotIn('AUTHOR_ONLY_NEAREST_DIFFERENCE', text)
        works = packet['slate_delivery']['cited_works']
        self.assertEqual([(row['version_id'], row['depth'], row['candidate_ids']) for row in works],
                         [(self.version, 'fulltext', ['successor'])])

    def test_documentary_refusal_is_held_and_response_is_preserved(self):
        question = self.documentary(('stated', 'pursued'))
        reviews = self.pair(question)
        assessment = first.evaluate_first_question(self.records(), self.artifacts, 'c', reviews)
        self.assertEqual(assessment['state'], 'held', assessment)
        self.assertEqual(assessment['objections'][0]['id'], 'first_question:r-slate-a:c')
        self.assertEqual(len(assessment['objections'][0]['first_question']['grounds']), 2)
        self.assertEqual(self.records()['value_review'][reviews[0]]['payload']['value']['first_question']['c'], question)
        with self.assertRaises(ResearchError) as caught:
            self.slate(reviews)
        self.assertEqual(caught.exception.code, 'problem_candidate_question_held')

    def test_one_routine_refusal_is_contested_but_two_are_held(self):
        reviews = self.pair(self.routine())
        self.assertEqual(first.evaluate_first_question(self.records(), self.artifacts, 'c', reviews)['state'], 'contested')

    def assert_scientific_refusal(self, output, path):
        from research_harness.review_refusal import classify_observed_output
        assignment = self.assign('slate', 'a')
        with patch('research_harness.review_transport.send_request', return_value=self.response(output)):
            self.mutate(review_protocol.invoke_assignment, dict(id='invalid-slate', assignment_id=assignment['id']),
                        credential='test-only')
        refusal = classify_observed_output(self.records(), self.artifacts, 'invalid-slate')
        self.assertIsNotNone(refusal)
        self.assertEqual(refusal['code'], 'invalid_value_review')
        self.assertEqual(refusal['check'], 'review.value')
        self.assertEqual(refusal['details']['path'], path)
        with self.assertRaises(ResearchError):
            self.mutate(research_decisions.record_value_review, dict(id='invalid-review', dossier_id=None,
                assignment_id=assignment['id'], **output))
        self.assertIn('invalid-slate', self.records()['review_output_refusal'])
        replacement = self.assign('slate', 'a', identifier='replacement',
            **dict(assignment['context'], output_refusal=dict(assignment_id=assignment['id'])))
        self.assertIn('output_refusal', review_protocol._read_json(self.artifacts, replacement['packet']))

    def test_case_20_is_an_observed_refusal_with_replacement(self):
        self.assert_scientific_refusal(self.output('slate', entry(case=20)), '/value/first_question/c/decided_case')

    def test_missing_candidate_is_an_observed_refusal_with_replacement(self):
        output = self.output('slate')
        output['value']['first_question'] = {}
        self.assert_scientific_refusal(output, '/value/first_question')

    def test_held_without_grounds_is_an_observed_refusal_with_replacement(self):
        question = entry()
        question['held'] = True
        self.assert_scientific_refusal(self.output('slate', question), '/value/first_question/c/grounds')

    def test_first_question_parent_shapes_are_refused_before_child_access(self):
        assignment = self.assign('slate', 'a')
        for key, member in (('value', None), ('value', {}), ('objections', [None])):
            with self.subTest(key=key, member=member), self.assertRaises(ResearchError) as caught:
                output = self.output('slate')
                output[key] = member
                research_decisions.validate_review_contract(self.records(), self.artifacts, assignment, output)
            self.assertTrue(hasattr(caught.exception, 'contract_check'))

    def test_ordinary_source_request_allows_a_null_final_value(self):
        assignment = self.assign('slate', 'a')
        output = self.output('slate')
        output.update(value=None, source_requests=[dict(id='inventory', kind='inventory_page', page=0)])
        research_decisions.validate_review_contract(self.records(), self.artifacts, assignment, output)
        with patch('research_harness.review_transport.send_request', return_value=self.response(output)):
            receipt = self.mutate(review_protocol.invoke_assignment,
                dict(id='request-slate', assignment_id=assignment['id']), credential='test-only')
        self.assertNotIn('output_refusal', receipt['result'])
        self.assertTrue(review_protocol.assignment_state(self.records(), self.artifacts, assignment['id'])['ready'])
        continuation = self.assign('slate', 'a', identifier='after-request', prior_assignment_id=assignment['id'])
        final = self.output('slate')
        with patch('research_harness.review_transport.send_request', return_value=self.response(final)):
            self.mutate(review_protocol.invoke_assignment, dict(id='after-request-run', assignment_id=continuation['id']),
                        credential='test-only')
        self.assertTrue(review_protocol.assignment_state(self.records(), self.artifacts, continuation['id'])['ready'])

    def test_candidate_page_requires_its_first_question_entry(self):
        from research_harness import review_composition as composition
        assignment = self.assign('slate', 'a')
        packet = review_protocol.read_slate_scientific_packet(self.records(), self.artifacts, assignment)
        rule = composition.find_rule('slate', packet)
        pages, _ = composition.split_output(rule, packet, self.output('slate'), [['c']])
        output = pages[0]['output']
        composition.validate_page_output(rule, packet, ['c'], output)
        del output['targets'][0]['fields']['/value/first_question/c']
        with self.assertRaises(ResearchError) as caught:
            composition.validate_page_output(rule, packet, ['c'], output)
        self.assertEqual(caught.exception.code, 'review_composition_conflict')

    def test_valid_adjudicator_ground_page_and_missing_ground_boundary(self):
        from research_harness import review_composition as composition
        reviews = self.pair(self.documentary())
        assignment = self.adjudicator(reviews, 'first_question:r-slate-a:c', record=False)
        packet = review_protocol._read_json(self.artifacts, assignment['packet'])
        rule = composition.find_rule('adjudicator', packet)
        answer = dict(objection_id=packet['objection']['id'], disposition='not_upheld', reason='The scope differs.',
            evidence=[self.linked], correction_admissible=None, ground_decisions=[dict(ground_id='stated',
                disposition='not_upheld', reason='This concerns a different invariant.', evidence=[self.linked])])
        pages, _ = composition.split_output(rule, packet, answer, [['ground:stated']])
        output = pages[0]['output']
        composition.validate_page_output(rule, packet, ['ground:stated'], output)
        for pointer in output['targets'][0]['fields']:
            with self.subTest(pointer=pointer), self.assertRaises(ResearchError) as caught:
                changed = copy.deepcopy(output)
                del changed['targets'][0]['fields'][pointer]
                composition.validate_page_output(rule, packet, ['ground:stated'], changed)
            self.assertEqual(caught.exception.code, 'review_composition_conflict')
            self.assertEqual(caught.exception.contract_check, 'review.shape')

    def test_invalid_v3_adjudication_is_an_observed_contract_refusal(self):
        from research_harness.review_refusal import classify_observed_output
        reviews = self.pair(self.documentary())
        assignment = self.adjudicator(reviews, 'first_question:r-slate-a:c', record=False)
        answer = dict(objection_id='first_question:r-slate-a:c', disposition='not_upheld', reason='The scope differs.',
                      evidence=[self.linked], correction_admissible=None, ground_decisions=[])
        with patch('research_harness.review_transport.send_request', return_value=self.response(answer)):
            self.mutate(review_protocol.invoke_assignment, dict(id='invalid-judge', assignment_id=assignment['id']),
                        credential='test-only')
        refusal = classify_observed_output(self.records(), self.artifacts, 'invalid-judge')
        self.assertIsNotNone(refusal)
        self.assertEqual((refusal['check'], refusal['code']), ('adjudication.shape', 'invalid_value_review'))

    def test_repeated_routine_refusal_from_one_slot_is_still_contested(self):
        previous = self.pair(self.routine())
        rows = first.prior_first_question_objections(self.records(), self.artifacts, 'c')
        questions = []
        for status, question in (('continuing', self.routine()), ('resolved', entry())):
            question['carried_findings'] = [dict(objection_id=row['id'], material_version=row['material_version'],
                ground_findings=[dict(ground_id=ground['id'], status=status,
                    reason='The exact comparison was assessed.', evidence=[self.linked])
                    for ground in row['first_question']['grounds']]) for row in rows]
            questions.append(question)
        candidate = {key: value for key, value in self.records()['problem_candidate']['c'].items() if key != 'recorded_revision'}
        candidate.update(id='other', statement='Does another invariant decide a different question?')
        self.mutate(problem_candidates.record_candidate, candidate)
        left = self.observe('slate', 'a', {'c': questions[0]}, identifier='repeat-a',
            session_refresh=dict(assignment_id='slate-a'))
        right = self.observe('slate', 'b', {'c': questions[1]}, identifier='repeat-b', first_question_round='repeat-a',
            session_refresh=dict(assignment_id='slate-b'))
        self.assertNotEqual(previous[0], left['id'])
        self.assertEqual(first.evaluate_first_question(self.records(), self.artifacts, 'c',
                                                     [left['id'], right['id']])['state'], 'contested')

    def test_numbered_multi_item_and_ambiguous_bar_quotes_do_not_agree(self):
        text = ('1. Determine the exact rank for infinitely many objects.\n'
                '2. Explain a different invariant for all finite sequences.')
        case = FirstQuestionSelection()
        case.bar_reason = text
        case.setUp()
        self.addCleanup(case.doCleanups)
        left, right = case.both_bars(), case.both_bars()
        for near in left['nearest']:
            near['bar']['text'] = text
        for near in right['nearest']:
            near['bar']['text'] = 'Explain a different invariant'
        reviews = case.pair(left, right)
        self.assertEqual(first.evaluate_first_question(case.records(), case.artifacts, 'c', reviews)['state'], 'contested')
        self.assertIsNone(first._bar_item(dict(reason='1. Repeated question.\n2. Repeated question.'),
                                         dict(text='Repeated question.')))

    def test_imported_bar_reconciliation_uses_origin_and_checks_digest(self):
        from research_harness.problem_claims import initialize_problem
        from research_harness.problem_objection_carry import carry_objections, seed_versions
        self.pair(self.both_bars(), self.both_bars(slices=True))
        destination = LiteratureCase()
        destination.setUp()
        self.addCleanup(destination.doCleanups)
        destination.mutate(initialize_problem, dict(slug='bar-destination', area='math.CO', field='Finite invariants', authors=['author']))
        destination.mutate(carry_objections, dict(id='carry', source_workspace=str(self.root), source_revision=self.store.revision))
        records = destination.store.snapshot()['records']
        left, right = seed_versions(records)
        self.assertNotIn('r-bar-a', records.get('value_review', {}))
        self.assertTrue(first._routine_agreement(records, destination.artifacts, left, right))
        records['value_review'] = {'r-bar-a': dict(payload=dict(value=dict(reason='A colliding local answer.')))}
        self.assertTrue(first._routine_agreement(records, destination.artifacts, left, right))
        unauthenticated = copy.deepcopy(records)
        unauthenticated['problem_objection_carry'] = {}
        with self.assertRaises(ResearchError):
            first._routine_agreement(unauthenticated, destination.artifacts, left, right)
        wrong = copy.deepcopy(right)
        wrong['first_question']['entry']['nearest'][0]['bar']['review_digest'] = '0' * 64
        with self.assertRaises(ResearchError):
            first._routine_agreement(records, destination.artifacts, left, wrong)
        records['problem_carried_evidence'] = {}
        with self.assertRaises(ResearchError):
            first._routine_agreement(records, destination.artifacts, left, right)

    def test_paired_carry_cannot_establish_agreement_on_a_multi_item_bar_quote(self):
        case = FirstQuestionSelection()
        case.bar_reason = ('1. Determine the exact rank for infinitely many objects.\n'
                           '2. Explain a different invariant for all finite sequences.')
        case.setUp()
        self.addCleanup(case.doCleanups)
        question = case.both_bars()
        for near in question['nearest']:
            near['bar']['text'] = case.bar_reason
        previous = case.pair(question)
        current = case.refreshed_pair(previous, status='continuing')
        self.assertEqual(first.evaluate_first_question(case.records(), case.artifacts, 'c', current)['state'], 'contested')

    def test_paired_carry_keeps_agreement_on_single_authenticated_bar_items(self):
        previous = self.pair(self.both_bars())
        current = self.refreshed_pair(previous, status='continuing')
        self.assertEqual(first.evaluate_first_question(self.records(), self.artifacts, 'c', current)['state'], 'held')

    def test_slate_delivers_non_reading_records_from_all_candidate_evidence_lists(self):
        from research_harness import problem_forming
        from test_research_problem_forming import build_forming, build_outcome
        self.mutate(problem_forming.record_forming, build_forming())
        outcome = self.mutate(problem_forming.record_form_outcome, build_outcome())['result']
        reference = dict(kind='record', record_kind='form_outcome', id=outcome['id'], digest=digest(outcome))
        for location in ('source', 'nearest', 'open_item', 'tie'):
            with self.subTest(location=location):
                records = self.records()
                candidate = records['problem_candidate']['c']
                target = (candidate['nearest'][0] if location == 'nearest' else
                          candidate['open_item']['tie'] if location == 'tie' else candidate[location])
                target['evidence'].append(reference)
                packet = review_protocol.build_packet(records, self.artifacts, None, 'slate', 'a')
                delivered = list(review_protocol._list_packet_records(packet))
                self.assertTrue(any(kind == 'form_outcome' and identifier == outcome['id'] and pinned == digest(outcome)
                                    for kind, identifier, pinned, _, _ in delivered))
                self.assertNotIn(candidate['nearest'][0]['difference'], json.dumps(packet))
        records = self.records()
        records['unsupported_body'] = dict(missing=dict(id='missing', text='A required unsupported record.'))
        unsupported = dict(kind='record', record_kind='unsupported_body', id='missing',
                           digest=digest(records['unsupported_body']['missing']))
        records['problem_candidate']['c']['open_item']['tie']['evidence'] = [unsupported]
        with self.assertRaises(ResearchError) as caught:
            review_protocol.build_packet(records, self.artifacts, None, 'slate', 'a')
        self.assertEqual(caught.exception.code, 'review_evidence_undelivered')

    def test_expected_tie_form_outcome_is_delivered_by_assignment(self):
        from research_harness import problem_forming
        from test_research_problem_forming import build_forming, build_outcome
        self.mutate(problem_forming.record_forming, build_forming())
        outcome = self.mutate(problem_forming.record_form_outcome, build_outcome())['result']
        reference = dict(kind='record', record_kind='form_outcome', id=outcome['id'], digest=digest(outcome))
        candidate = {key: value for key, value in self.records()['problem_candidate']['c'].items() if key != 'recorded_revision'}
        candidate.update(id='outcome-tie', previous='c')
        candidate['open_item']['tie']['evidence'] = [reference]
        self.mutate(problem_candidates.record_candidate, candidate)
        assignment = self.assign('slate', 'a')
        packet = review_protocol.read_slate_scientific_packet(self.records(), self.artifacts, assignment)
        projected = next(row for row in packet['forming_records'] if row['cite'] == reference)
        self.assertEqual(projected['record'], review_protocol._reference_templates(outcome))

    def test_imported_non_reading_candidate_evidence_uses_authenticated_delivery(self):
        from research_harness import bar_sources, problem_forming, problem_forming_import
        from research_harness.problem_claims import initialize_problem
        from test_research_problem_forming import build_forming, build_outcome
        self.mutate(problem_forming.record_forming, build_forming())
        outcome = self.mutate(problem_forming.record_form_outcome, build_outcome())['result']
        destination = LiteratureCase()
        destination.setUp()
        self.addCleanup(destination.doCleanups)
        destination.mutate(initialize_problem, dict(slug='forming-destination', area='math.CO', field='Finite invariants', authors=['author']))
        imported = destination.mutate(problem_forming_import.import_forming, dict(id='import', source_workspace=str(self.root),
            source_revision=self.store.revision, source_candidate_ids=['c']))['result']
        reference = dict(kind='record', origin=imported['source_origin'], record_kind='form_outcome',
                         id=outcome['id'], digest=digest(outcome))
        records = destination.store.snapshot()['records']
        candidate = copy.deepcopy(self.records()['problem_candidate']['c'])
        for target in (candidate['source'], candidate['nearest'][0], candidate['open_item'], candidate['open_item']['tie']):
            target['evidence'] = [reference]
        records['problem_candidate'] = dict(c=candidate)
        packet = dict(role='slate', subject=dict(kind='problem'), first_question_contract=first.contract(),
                      source_rules=bar_sources.PROTOCOL_V3, candidates=[dict(id='c', digest=digest(candidate))])
        review_protocol.add_slate_delivery(records, destination.artifacts, packet)
        self.assertTrue(any(kind == 'form_outcome' and identifier == outcome['id'] and pinned == digest(outcome)
            and projection.get('origin') == imported['source_origin']
            for kind, identifier, pinned, projection, _ in review_protocol._list_packet_records(packet)))

    def test_two_named_routine_refusals_are_held(self):
        reviews = self.pair(self.routine(), self.routine())
        self.assertEqual(first.evaluate_first_question(self.records(), self.artifacts, 'c', reviews)['state'], 'held')

    def both_bars(self, *, status='field_question', second_item=False, slices=False):
        comparisons = []
        for key in ('r-bar-a', 'r-bar-b'):
            text = ('explain a different invariant' if second_item else
                    'determine the exact rank' if slices else
                    'Field question: determine the exact rank for infinitely many objects.')
            comparisons.append(dict(id=key, statement='A question attributed to the field.', excerpt=None,
                bar=dict(review_id=key, review_digest=digest(self.records()['value_review'][key]), text=text,
                         item_status=status), relation=relation('instance')))
        return entry([dict(id='bars', way='routine', nearest_ids=['r-bar-a', 'r-bar-b'], routine_basis='both_blind_bars',
                           step=None, reason='Both items have the same candidate scope in every comparison member.')], comparisons)

    def test_eligible_both_bars_require_both_judgments_and_reconcile_slices(self):
        reviews = self.pair(self.both_bars(), self.both_bars(slices=True))
        assessment = first.evaluate_first_question(self.records(), self.artifacts, 'c', reviews)
        self.assertEqual(assessment['state'], 'held', assessment)

    def test_unrelated_bar_items_are_contested(self):
        reviews = self.pair(self.both_bars(), self.both_bars(second_item=True))
        self.assertEqual(first.evaluate_first_question(self.records(), self.artifacts, 'c', reviews)['state'], 'contested')

    def test_gap_or_unclear_bar_cannot_support_both_bars_refusal(self):
        assignment = self.assign('slate', 'a')
        packet = review_protocol.read_slate_scientific_packet(self.records(), self.artifacts, assignment)
        for status in ('gap_or_suggestion', 'unclear'):
            with self.subTest(status=status), self.assertRaises(ResearchError) as caught:
                first.validate_first_question_answer(self.records(), self.artifacts, packet,
                    self.output('slate', self.both_bars(status=status)), assignment)
            self.assertEqual(caught.exception.details['rule'], 'both_blind_bars_evidence')

    def adjudicator(self, reviews, objection_id, *, dispositions=('not_upheld',), record=True):
        assessment = first.evaluate_first_question(self.records(), self.artifacts, 'c', reviews)
        objection = next(row for row in assessment['objections'] if row['id'] == objection_id)
        context = dict(scope_kind='first_question', objection_id=objection_id, review_ids=reviews, candidate_id='c',
                       contest=dict(ground_ids=[objection['first_question']['grounds'][0]['id']], reason='The asserted scope differs.'))
        assignment = self.assign('adjudicator', 'judge', **context)
        if not record:
            return assignment
        output = dict(objection_id=objection_id, disposition=(
            'not_upheld' if all(item == 'not_upheld' for item in dispositions) else
            'unresolved' if 'unresolved' in dispositions else 'upheld'), reason='Every supporting ground was assessed.',
            evidence=[self.linked], correction_admissible=None, ground_decisions=[
                dict(ground_id=ground['id'], disposition=status, reason='The source scope was compared.', evidence=[self.linked])
                for ground, status in zip(objection['first_question']['grounds'], dispositions)])
        with patch('research_harness.review_transport.send_request', return_value=self.response(output)):
            self.mutate(review_protocol.invoke_assignment, dict(id='run-judge', assignment_id=assignment['id']), credential='test-only')
        return self.mutate(review_protocol.record_adjudication, dict(id='decision', assignment_id=assignment['id'], **output))['result']

    def test_documentary_contest_waits_for_complete_scoped_adjudication(self):
        reviews = self.pair(self.documentary(('stated', 'pursued')))
        self.adjudicator(reviews, 'first_question:r-slate-a:c', record=False)
        assessment = first.evaluate_first_question(self.records(), self.artifacts, 'c', reviews)
        self.assertEqual(assessment['state'], 'contested', assessment)

    def test_contested_documentary_plus_independent_documentary_stays_held(self):
        reviews = self.pair(self.documentary(), self.documentary())
        self.adjudicator(reviews, 'first_question:r-slate-a:c', record=False)
        self.assertEqual(first.evaluate_first_question(self.records(), self.artifacts, 'c', reviews)['state'], 'held')

    def test_adjudication_rejecting_every_ground_clears_only_named_objection(self):
        reviews = self.pair(self.documentary(('stated', 'pursued')))
        saved = self.adjudicator(reviews, 'first_question:r-slate-a:c', dispositions=('not_upheld', 'not_upheld'))
        self.assertIsNone(saved['subject']['statement_id'])
        self.assertEqual(saved['scope_kind'], 'first_question')
        assessment = first.evaluate_first_question(self.records(), self.artifacts, 'c', reviews)
        self.assertEqual(assessment['state'], 'admitted', assessment)

    def test_parts_v3_adjudication_revalidates_complete_ground_evidence(self):
        from codex_route_fixtures import record_codex_route, limit_codex_input, invoke_codex
        from research_harness import review_parts as legacy, review_parts_v3 as parts, review_composition as composition
        from research_harness.literature import import_bundle
        from research_harness.reading import record_reading
        from research_harness.review_composite import read_final_output
        version = self.metadata(2)
        capture = self.capture(version, body='A fully read comparison with finite hypotheses. ' * 3000 + 'References: none.')
        bundle = self.bundle(version, capture=capture, bundle_id='second-bundle')
        self.mutate(import_bundle, bundle)
        self.mutate(record_reading, self.full_note(bundle, note_id='second-full'))
        candidate = {key: value for key, value in self.records()['problem_candidate']['c'].items() if key != 'recorded_revision'}
        candidate.update(id='successor', previous='c')
        candidate['nearest'][0]['evidence'].append(dict(kind='record', record_kind='reading', id='second-full',
            digest=digest(self.records()['reading']['second-full'])))
        self.mutate(problem_candidates.record_candidate, candidate)
        reviews = self.pair(self.documentary(('stated', 'pursued')))
        objection_id = 'first_question:r-slate-a:successor'
        record_codex_route(self, 'judge-route', output_tokens=128000)
        limit_codex_input(self, 400000)
        selected = patch.object(legacy, 'NEW_SERIES_PROTOCOLS', (parts.PROTOCOL, legacy.PROTOCOL))
        selected.start()
        self.addCleanup(selected.stop)
        current = self.mutate(review_protocol.record_assignment, dict(id='judge-parts', route_id='judge-route', dossier_id=None,
            role='adjudicator', reviewer_id='judge', author_id='author', context=dict(scope_kind='first_question',
                objection_id=objection_id, review_ids=reviews, candidate_id='successor',
                contest=dict(ground_ids=['stated'], reason='The exact assertion differs.'))))['result']
        self.assertIn(legacy.KEY, current)
        answer = dict(objection_id=objection_id, disposition='not_upheld', reason='Every ground concerns another invariant.',
            evidence=[self.linked], correction_admissible=None, ground_decisions=[dict(ground_id=key,
                disposition='not_upheld', reason='The source concerns exact rank.', evidence=[self.linked])
                for key in ('stated', 'pursued')])
        for number in range(100):
            packet = review_protocol._read_json(self.artifacts, current['packet'])
            header = packet[legacy.KEY]
            kind = header['kind']
            if kind == 'read':
                output = dict(kind='read', turn=header['turn'], cards=[dict(group=copy.deepcopy(group),
                    summary='The original comparison was read.', bearing=[], statements=[], depends_on='', questions='')
                    for group in packet[parts.GROUPS_KEY]], unborne=[dict(target=row['id'], reason='No further bearing.')
                    for row in header['targets']])
            elif kind == 'combine' and header.get('mode') == 'condense':
                card = packet[legacy.STATE_KEY]['cards'][0]
                reference = card['group']['handle'] if 'group' in card else card.get('id', card.get('block'))
                output = dict(block=header['block']['handle'], summary='The grounds remain distinct.', refs=[reference])
            elif kind == 'combine':
                output = dict(kind='combine', turn=header['turn'], combinations=[], rest='No additional interaction.')
            elif kind == 'check':
                output = dict(kind='check', turn=header['turn'], findings=[])
            else:
                output = answer
                if header.get('page_plan_digest'):
                    logical = dict(legacy.read_logical_packet(self.artifacts, header), review_parts=header)
                    rule = composition.find_rule('adjudicator', logical)
                    pages, closing = composition.split_output(rule, logical, answer, [header.get('page', {}).get('targets', [])])
                    output = closing if header.get('final_form') == 'closing' else pages[0]['output']
            receipt = invoke_codex(self, current['id'], output)
            self.assertNotIn('output_refusal', receipt, receipt)
            if kind == 'final' and header.get('final_form') in (None, 'closing'):
                final, _ = read_final_output(self.records(), self.artifacts, current)
                saved = self.mutate(review_protocol.record_adjudication,
                    dict(id='parts-decision', assignment_id=current['id'], **final))['result']
                self.assertTrue(review_protocol.adjudication_state(self.records(), self.artifacts, saved['id'])['ready'])
                result = first.evaluate_first_question(self.records(), self.artifacts, 'successor', reviews)
                self.assertEqual(result['state'], 'admitted', result)
                self.assertEqual(result['applied_adjudications'], [saved['id']])
                return
            current = self.mutate(review_protocol.record_assignment, dict(id='judge-turn-' + str(number), route_id='judge-route',
                dossier_id=None, role='adjudicator', reviewer_id='judge', author_id='author',
                context=dict(prior_assignment_id=current['id'])))['result']
        self.fail('The focused parts series did not finish.')

    def test_one_rejected_ground_and_one_unresolved_remains_contested(self):
        reviews = self.pair(self.documentary(('stated', 'pursued')))
        self.adjudicator(reviews, 'first_question:r-slate-a:c', dispositions=('not_upheld', 'unresolved'))
        self.assertEqual(first.evaluate_first_question(self.records(), self.artifacts, 'c', reviews)['state'], 'contested')

    def test_upheld_adjudication_holds_the_candidate(self):
        reviews = self.pair(self.routine())
        self.adjudicator(reviews, 'first_question:r-slate-a:c', dispositions=('upheld',))
        self.assertEqual(first.evaluate_first_question(self.records(), self.artifacts, 'c', reviews)['state'], 'held')

    def test_second_documentary_objection_survives_a_complete_rejection(self):
        reviews = self.pair(self.documentary(), self.documentary())
        self.adjudicator(reviews, 'first_question:r-slate-a:c')
        self.assertEqual(first.evaluate_first_question(self.records(), self.artifacts, 'c', reviews)['state'], 'held')

    def refreshed_pair(self, previous, *, status='resolved'):
        rows = first.prior_first_question_objections(self.records(), self.artifacts, 'c')
        question = entry()
        question['carried_findings'] = [dict(objection_id=row['id'], material_version=row['material_version'],
            ground_findings=[dict(ground_id=ground['id'], status=status, reason='The delivered scope was checked.', evidence=[self.linked])
                             for ground in row['first_question']['grounds']]) for row in rows]
        candidate = {key: value for key, value in self.records()['problem_candidate']['c'].items() if key != 'recorded_revision'}
        candidate.update(id='other', statement='Does a second invariant decide another finite question?')
        self.mutate(problem_candidates.record_candidate, candidate)
        left = self.observe('slate', 'a', {'c': question}, identifier='refreshed-a',
            session_refresh=dict(assignment_id=self.records()['value_review'][previous[0]]['assignment_id']))
        right = self.observe('slate', 'b', {'c': question}, identifier='refreshed-b', first_question_round='refreshed-a',
            session_refresh=dict(assignment_id=self.records()['value_review'][previous[1]]['assignment_id']))
        return [left['id'], right['id']]

    def test_stale_adjudication_is_history_after_complete_paired_resolution(self):
        reviews = self.pair(self.documentary())
        self.adjudicator(reviews, 'first_question:r-slate-a:c')
        fresh = self.refreshed_pair(reviews)
        assessment = first.evaluate_first_question(self.records(), self.artifacts, 'c', fresh)
        self.assertEqual(assessment['state'], 'admitted', assessment)
        self.assertEqual(assessment['applied_adjudications'], [])
        self.assertEqual(assessment['stale_adjudications'], [dict(id='decision', message=first.STALE_ADJUDICATION_MESSAGE)])

    def test_surviving_carried_refusal_is_not_cleared_by_stale_adjudication(self):
        reviews = self.pair(self.documentary())
        self.adjudicator(reviews, 'first_question:r-slate-a:c')
        fresh = self.refreshed_pair(reviews, status='continuing')
        self.assertEqual(first.evaluate_first_question(self.records(), self.artifacts, 'c', fresh)['state'], 'held')

    def test_current_upheld_adjudication_is_not_erased_by_paired_carry_findings(self):
        reviews = self.pair(self.documentary())
        fresh = self.refreshed_pair(reviews)
        self.adjudicator(fresh, 'first_question:r-slate-a:c', dispositions=('upheld',))
        self.assertEqual(first.evaluate_first_question(self.records(), self.artifacts, 'c', fresh)['state'], 'held')

    def test_current_unresolved_adjudication_remains_a_contest_after_paired_findings(self):
        reviews = self.pair(self.documentary())
        fresh = self.refreshed_pair(reviews)
        self.adjudicator(fresh, 'first_question:r-slate-a:c', dispositions=('unresolved',))
        self.assertEqual(first.evaluate_first_question(self.records(), self.artifacts, 'c', fresh)['state'], 'contested')

    def test_complete_paired_continuation_supports_an_inherited_routine_refusal(self):
        reviews = self.pair(self.routine())
        fresh = self.refreshed_pair(reviews, status='continuing')
        self.assertEqual(first.evaluate_first_question(self.records(), self.artifacts, 'c', fresh)['state'], 'held')

    def test_missing_current_review_is_not_replaced_by_a_favorable_adjudication(self):
        reviews = self.pair(self.documentary())
        self.adjudicator(reviews, 'first_question:r-slate-a:c')
        self.assertEqual(first.evaluate_first_question(self.records(), self.artifacts, 'c', reviews[:1])['state'], 'unreviewed')

    def test_typed_binding_failure_for_competing_adjudication_authority(self):
        reviews = self.pair(self.routine())
        saved = self.adjudicator(reviews, 'first_question:r-slate-a:c')
        records = self.records()
        records['review_adjudication']['competing'] = dict(saved, id='competing')
        with self.assertRaises(ResearchError) as caught:
            first.evaluate_first_question(records, self.artifacts, 'c', reviews)
        self.assertEqual(caught.exception.code, 'research_review_binding_stale')

    def test_imported_refusal_retains_authenticated_origin_and_complete_grounds(self):
        from research_harness.problem_claims import initialize_problem
        from research_harness.problem_objection_carry import carry_objections, seed_versions
        self.pair(self.documentary(('stated', 'pursued')))
        destination = LiteratureCase()
        destination.setUp()
        self.addCleanup(destination.doCleanups)
        destination.mutate(initialize_problem, dict(slug='destination', area='math.CO', field='Finite invariants', authors=['author']))
        saved = destination.mutate(carry_objections, dict(id='carry', source_workspace=str(self.root),
            source_revision=self.store.revision))['result']
        rows = seed_versions(destination.store.snapshot()['records'])
        self.assertEqual(len(rows), 1)
        row = rows[0]
        self.assertEqual(row['origin'], saved['source_origin'])
        self.assertEqual(row['origin_id'], 'first_question:r-slate-a:c')
        self.assertEqual([ground['id'] for ground in row['first_question']['grounds']], ['stated', 'pursued'])
        self.assertEqual(row['first_question']['source_review']['id'], 'r-slate-a')
        self.assertEqual(row['material_version'], saved['members'][0]['key'])

    def test_authored_objection_cannot_use_the_derived_namespace(self):
        assignment = self.assign('slate', 'a')
        output = self.output('slate')
        output['objections'] = [dict(id='first_question:authored', claim='An authored refusal.', reason='An authored reason.',
            evidence=[self.linked], resolution_condition='Resolve the claim.', candidate_ids=['c'])]
        with self.assertRaises(ResearchError) as caught:
            research_decisions.validate_review_contract(self.records(), self.artifacts, assignment, output)
        self.assertEqual(caught.exception.code, 'invalid_value_review')
        self.assertEqual(caught.exception.details['rule'], 'reserved_first_question_namespace')

    def test_blindness_is_unestablished_without_complete_context_and_ineligible_after_exposure(self):
        bars = [self.records()['value_review'][key] for key in ('r-bar-a', 'r-bar-b')]
        self.assertEqual({row['status'] for row in first.derive_bar_blindness(self.records(), self.artifacts, bars).values()}, {'eligible'})
        records = self.records()
        records['review_assignment']['bar-a']['history_assignment_id'] = 'missing-context'
        self.assertEqual(first.derive_bar_blindness(records, self.artifacts, bars)['r-bar-a']['status'], 'unestablished')
        self.mutate(review_protocol.record_context_event, dict(id='candidate-exposure', assignment_id='bar-a', kind='contamination',
            source='author_history', reason='The reviewer received the candidate.', evidence=[self.supporting]))
        blindness = first.derive_bar_blindness(self.records(), self.artifacts, bars)['r-bar-a']
        self.assertEqual(blindness['status'], 'ineligible')
        self.assertTrue(any(row.get('record_kind') == 'review_context_event' for row in blindness['evidence']))

    def test_blindness_checks_completed_attempts_on_refused_prior_turns(self):
        records = self.records()
        bars = [records['value_review']['r-bar-a']]
        prior = copy.deepcopy(records['review_assignment']['bar-a'])
        prior['id'] = 'bar-a-refused-prior'
        records['review_assignment']['bar-a-refused-prior'] = prior
        records['review_assignment']['bar-a']['history_assignment_id'] = 'bar-a-refused-prior'
        accepted_att = next(row for row in records['review_attempt'].values() if row['assignment_id'] == 'bar-a')
        refused_att = copy.deepcopy(accepted_att)
        refused_att.update(id='bar-a-refused-prior-run-1', assignment_id='bar-a-refused-prior', status='completed')
        records['review_attempt'][refused_att['id']] = refused_att
        from unittest import mock
        orig_read = review_protocol.read_assignment_output
        def hide_refused_output(recs, arena, aid):
            if aid == 'bar-a-refused-prior':
                return None, None
            return orig_read(recs, arena, aid)
        # Candidate-free, provenance-verified refused prior turn remains eligible.
        with mock.patch.object(review_protocol, 'read_assignment_output', side_effect=hide_refused_output), \
             mock.patch.object(review_protocol, 'authenticate_provenance', return_value=True):
            self.assertEqual(first.derive_bar_blindness(records, self.artifacts, bars)['r-bar-a']['status'], 'eligible')
        # Unverified provenance on that refused prior turn becomes unestablished.
        with mock.patch.object(review_protocol, 'read_assignment_output', side_effect=hide_refused_output), \
             mock.patch.object(review_protocol, 'authenticate_provenance',
                               side_effect=lambda recs, arena, turn, att: turn['id'] != 'bar-a-refused-prior'):
            self.assertEqual(first.derive_bar_blindness(records, self.artifacts, bars)['r-bar-a']['status'], 'unestablished')
        # Candidate exposure in that refused prior turn request becomes ineligible.
        exposed_ref = review_protocol._put_json(self.artifacts, dict(role='slate', candidates=['c']))
        records['review_attempt'][refused_att['id']]['request'] = exposed_ref
        with mock.patch.object(review_protocol, 'read_assignment_output', side_effect=hide_refused_output), \
             mock.patch.object(review_protocol, 'authenticate_provenance', return_value=True):
            self.assertEqual(first.derive_bar_blindness(records, self.artifacts, bars)['r-bar-a']['status'], 'ineligible')

    def test_cases_12_and_18_do_not_override_a_supported_refusal(self):
        left, right = self.documentary(), self.documentary()
        left['decided_case'], right['decided_case'] = 12, 18
        reviews = self.pair(left, right)
        self.assertEqual(first.evaluate_first_question(self.records(), self.artifacts, 'c', reviews)['state'], 'held')

    def test_one_reviewer_using_both_bars_cannot_hold_the_candidate(self):
        reviews = self.pair(self.both_bars())
        self.assertEqual(first.evaluate_first_question(self.records(), self.artifacts, 'c', reviews)['state'], 'contested')

    def test_source_excerpt_normalization_preserves_raw_text_and_reports_mismatch(self):
        assignment = self.assign('slate', 'a')
        packet = review_protocol.read_slate_scientific_packet(self.records(), self.artifacts, assignment)
        excerpt = self.documentary()['nearest'][0]['excerpt']
        excerpt['text'] = 'infinitely\n many   objects of exact rank five'
        before = copy.deepcopy(excerpt)
        first.validate_source_excerpt(self.records(), self.artifacts, packet, excerpt, path='/candidate/c/excerpt')
        self.assertEqual(excerpt, before)
        excerpt['text'] = 'infinitely many objects of exact rank six'
        with self.assertRaises(ResearchError) as caught:
            first.validate_source_excerpt(self.records(), self.artifacts, packet, excerpt, path='/candidate/c/excerpt')
        self.assertEqual(caught.exception.details['rule'], 'source_excerpt_mismatch')
        self.assertIn('source_window', caught.exception.details)

    def test_candidate_projection_and_digest_distinguish_absence_null_and_tie(self):
        records = self.records()
        historical = copy.deepcopy(records)
        historical['problem_candidate']['c'].pop('nearest')
        historical['problem_candidate']['c'].pop('open_item')
        without = problem_candidates.compute_candidate_set_digest(historical)
        modern = problem_candidates.describe_candidates(records, problem_contract=first.PROBLEM_PROTOCOL_V6,
                                                       first_question_contract=first.contract())[0]
        self.assertIn('open_item', modern)
        self.assertNotIn('nearest', modern)
        self.assertNotIn('notes', modern)
        self.assertNotIn('open_item', problem_candidates.describe_candidates(historical,
            problem_contract=first.PROBLEM_PROTOCOL_V6, first_question_contract=first.contract())[0])
        historical['problem_candidate']['c']['open_item'] = None
        self.assertNotEqual(without, problem_candidates.compute_candidate_set_digest(historical))
        self.assertNotEqual(problem_candidates.compute_candidate_set_digest(records),
                            problem_candidates.compute_candidate_set_digest(historical))

    def start_bounded(self, *, parts=False):
        from codex_route_fixtures import record_codex_route
        from research_harness import bar_sources, review_session_v4, review_parts_v3, review_parts
        record_codex_route(self, 'bounded', output_tokens=128000)
        preferred = patch.object(review_protocol, 'NEW_SESSION_RULES',
            (bar_sources.PROTOCOL_V3,) if parts else (review_session_v4.PROTOCOL, bar_sources.PROTOCOL_V3))
        preferred.start()
        self.addCleanup(preferred.stop)
        if parts:
            selected = patch.object(review_parts, 'NEW_SERIES_PROTOCOLS', (review_parts_v3.PROTOCOL, review_parts.PROTOCOL))
            selected.start()
            self.addCleanup(selected.stop)
        return self.mutate(review_protocol.record_assignment, dict(id='bounded-start', route_id='bounded', dossier_id=None,
            role='slate', reviewer_id='a', author_id='author', context={}))['result']

    def finish_session(self, assignment, question=None):
        from codex_route_fixtures import invoke_codex
        from research_harness import review_session_v4 as session
        current = assignment
        for number in range(100):
            packet = review_protocol._read_json(self.artifacts, current['packet'])
            if 'session_turn' not in packet:
                output = self.output('slate', question)
                units = first.delivered_source_units(self.records(), self.artifacts, current, packet)
                for value in output['value']['first_question'].values():
                    for near in value['nearest']:
                        if near['excerpt'] is not None:
                            near['excerpt']['unit'] = next(row['handle'] for row in units
                                if row['artifact'] == near['excerpt']['source']['link']['artifact'])
                binding = session.read_session_binding(packet)
                paged = bool(binding.get('page_plan_digest'))
                if paged:
                    from research_harness import review_composition as composition
                    envelope = session.build_composition_packet(self.artifacts, current, packet)
                    rule = composition.find_rule('slate', envelope)
                    if 'session_combine' in packet:
                        output = dict(block=binding['block']['handle'], summary='Retained findings.',
                                      refs=[binding['block']['entries'][0].get('handle', binding['block']['entries'][0].get('block'))])
                    else:
                        targets = binding.get('page', {}).get('targets', [])
                        pages, closing = composition.split_output(rule, envelope, output, [targets])
                        output = closing if 'closing' in binding else pages[0]['output']
                invoke_codex(self, current['id'], output)
                state = review_protocol.assignment_state(self.records(), self.artifacts, current['id'])
                self.assertTrue(state['ready'], state['obligations'])
                if not paged or 'closing' in binding:
                    from research_harness.review_composite import read_final_output
                    final, _ = read_final_output(self.records(), self.artifacts, current)
                    return self.mutate(research_decisions.record_value_review, dict(id='r-bounded', dossier_id=None,
                        assignment_id=current['id'], **final))['result']
            else:
                output = dict(schema_version=1, stage='request', notes='The delivered finite source was read.',
                              requests=[], excerpts=[], settled_requests=[])
                invoke_codex(self, current['id'], output)
            current = self.mutate(review_protocol.record_assignment, dict(id='bounded-turn-' + str(number), route_id='bounded',
                dossier_id=None, role='slate', reviewer_id='a', author_id='author',
                context=dict(prior_assignment_id=current['id'])))['result']
        self.fail('The bounded session did not reach its final turn.')

    def test_session_v4_whole_final_keeps_the_first_question_scientific_contract(self):
        assignment = self.start_bounded()
        self.assertIn('session_chain', assignment)
        review = self.finish_session(assignment)
        packet = review_protocol.read_slate_scientific_packet(self.records(), self.artifacts,
                    self.records()['review_assignment'][review['assignment_id']])
        self.assertEqual(packet['first_question_contract'], first.contract())
        self.assertEqual(review['payload']['value']['first_question']['c'], entry())

    def test_session_v4_pair_refuses_changed_root_logical_or_inventory_bindings(self):
        assignment = self.start_bounded()
        review = self.finish_session(assignment)
        from research_harness import bar_sources
        with patch.object(review_protocol, 'NEW_SESSION_RULES', (bar_sources.PROTOCOL_V3,)):
            other = self.observe('slate', 'b', first_question_round=assignment['id'])
        reviews = [review['id'], other['id']]
        assessment = first.evaluate_first_question(self.records(), self.artifacts, 'c', reviews)
        self.assertEqual(assessment['state'], 'admitted', assessment)
        final = self.records()['review_assignment'][review['assignment_id']]
        for member in ('first_assignment_id', 'logical', 'inventory'):
            with self.subTest(member=member):
                changed = self.records()
                chain = changed['review_assignment'][final['id']]['session_chain']
                self.assertIn(member, chain)
                if isinstance(chain[member], dict):
                    chain[member]['sha256'] = '0' * 64
                else:
                    chain[member] = 'wrong-root'
                self.assertEqual(first.evaluate_first_question(changed, self.artifacts, 'c', reviews)['state'], 'unreviewed')

    def finish_candidate_pages(self, question=None):
        from codex_route_fixtures import limit_codex_input
        for number in range(4):
            candidate = {key: value for key, value in self.records()['problem_candidate']['c'].items() if key != 'recorded_revision'}
            candidate.update(id='candidate-' + str(number), statement='Does invariant %d determine finite sequences?' % number,
                             observation='The finite source motivates an additional invariant. ' * 600)
            self.mutate(problem_candidates.record_candidate, candidate)
        assignment = self.start_bounded()
        review = self.finish_session(assignment, question)
        self.assertIn('composite', review)
        self.assertEqual(set(review['payload']['value']['first_question']), set(problem_candidates.find_current_candidates(self.records())))
        return review

    def test_session_v4_composed_final_owns_each_complete_candidate_entry(self):
        self.finish_candidate_pages()

    def test_session_v4_composed_final_preserves_a_supported_refusal(self):
        review = self.finish_candidate_pages(self.documentary())
        self.assertEqual(len(review['first_question_objections']), 5)

    def finish_parts(self, question=None):
        from codex_route_fixtures import limit_codex_input, invoke_codex
        from research_harness import review_parts as legacy, review_parts_v3 as parts, review_composition as composition
        from research_harness.review_composite import read_final_output
        candidate = {key: value for key, value in self.records()['problem_candidate']['c'].items() if key != 'recorded_revision'}
        candidate.update(id='parts-candidate', previous='c', observation='A finite observation with its retained context. ' * 12000)
        self.mutate(problem_candidates.record_candidate, candidate)
        limit_codex_input(self, 300000)
        current = self.start_bounded(parts=True)
        self.assertIn(legacy.KEY, current)
        for number in range(100):
            packet = review_protocol._read_json(self.artifacts, current['packet'])
            header = packet[legacy.KEY]
            kind = header['kind']
            if kind == 'read':
                output = dict(kind='read', turn=header['turn'], cards=[dict(group=copy.deepcopy(group),
                    summary='The finite observation was read.', bearing=[], statements=[], depends_on='', questions='')
                    for group in packet[parts.GROUPS_KEY]], unborne=[dict(target=row['id'], reason='No new bearing.')
                    for row in header['targets']])
            elif kind == 'combine' and header.get('mode') == 'condense':
                card = packet[legacy.STATE_KEY]['cards'][0]
                reference = card['group']['handle'] if 'group' in card else card.get('id', card.get('block'))
                output = dict(block=header['block']['handle'], summary='The evidence remains scoped.', refs=[reference])
            elif kind == 'combine':
                output = dict(kind='combine', turn=header['turn'], combinations=[], rest='No additional interaction.')
            elif kind == 'check':
                output = dict(kind='check', turn=header['turn'], findings=[])
            else:
                output = self.output('slate', question)
                units = first.delivered_source_units(self.records(), self.artifacts, current, packet)
                for value in output['value']['first_question'].values():
                    for near in value['nearest']:
                        if near['excerpt'] is not None:
                            near['excerpt']['unit'] = next(row['handle'] for row in units
                                if row['artifact'] == near['excerpt']['source']['link']['artifact'])
                if header.get('page_plan_digest'):
                    logical = dict(legacy.read_logical_packet(self.artifacts, header), review_parts=header)
                    rule = composition.find_rule('slate', logical)
                    targets = header.get('page', {}).get('targets', [])
                    pages, closing = composition.split_output(rule, logical, output, [targets])
                    output = closing if header.get('final_form') == 'closing' else pages[0]['output']
            receipt = invoke_codex(self, current['id'], output)
            self.assertNotIn('output_refusal', receipt, receipt)
            if kind == 'final' and header.get('final_form') in (None, 'closing'):
                final, _ = read_final_output(self.records(), self.artifacts, current)
                review = self.mutate(research_decisions.record_value_review, dict(id='r-parts', dossier_id=None,
                    assignment_id=current['id'], **final))['result']
                resolved = review_protocol.read_slate_scientific_packet(self.records(), self.artifacts, current)
                self.assertEqual(resolved['first_question_contract'], first.contract())
                self.assertEqual(review['payload']['value']['first_question']['parts-candidate']['held'], bool(question))
                return review
            current = self.mutate(review_protocol.record_assignment, dict(id='parts-turn-' + str(number), route_id='bounded',
                dossier_id=None, role='slate', reviewer_id='a', author_id='author',
                context=dict(prior_assignment_id=current['id'])))['result']
        self.fail('The finite parts series did not finish.')

    def test_parts_v3_keeps_first_question_in_the_authenticated_final(self):
        review = self.finish_parts()
        from research_harness import review_parts
        root = self.records()['review_assignment']['bounded-start']
        self.assertEqual(root[review_parts.KEY]['kind'], 'read')
        other = self.observe('slate', 'b', first_question_round=root['id'])
        assessment = first.evaluate_first_question(self.records(), self.artifacts, 'parts-candidate', [review['id'], other['id']])
        self.assertEqual(assessment['state'], 'admitted', assessment)
        self.assertEqual(assessment['scope']['round_id'], root['id'])

    def test_parts_v3_reading_root_binds_before_a_final_observation(self):
        from codex_route_fixtures import limit_codex_input
        from research_harness import review_parts
        candidate = {key: value for key, value in self.records()['problem_candidate']['c'].items() if key != 'recorded_revision'}
        candidate.update(id='parts-root', previous='c', observation='A finite observation with its retained context. ' * 12000)
        self.mutate(problem_candidates.record_candidate, candidate)
        limit_codex_input(self, 300000)
        root = self.start_bounded(parts=True)
        self.assertEqual(root[review_parts.KEY]['kind'], 'read')
        sibling = self.assign('slate', 'b', first_question_round=root['id'])
        packet = review_protocol.read_slate_scientific_packet(self.records(), self.artifacts, sibling)
        self.assertEqual(packet['first_question_scope']['round_id'], root['id'])
        for member in ('inventory_digest', 'series_assignment_id'):
            with self.subTest(member=member):
                changed = self.records()
                changed['review_assignment'][root['id']][review_parts.KEY][member] = 'changed'
                with self.assertRaises(ResearchError):
                    review_protocol.read_slate_scientific_packet(changed, self.artifacts,
                        changed['review_assignment'][root['id']], round_root=True)

    def test_parts_v3_preserves_a_supported_refusal(self):
        review = self.finish_parts(self.documentary())
        self.assertEqual(len(review['first_question_objections']), 1)

    def test_session_v4_whole_final_preserves_a_supported_refusal(self):
        review = self.finish_session(self.start_bounded(), self.documentary())
        self.assertEqual(len(review['first_question_objections']), 1)



if __name__ == '__main__':
    unittest.main()
