"""Command and admission boundaries shared by first-question and v5 sessions."""

import copy
import json
import unittest
from unittest.mock import patch

from research_harness import native_review as native
from research_harness import openness_reading_v7 as reading
from research_harness import openness_final_pages as pages
from research_harness import problem_first_question as first
from research_harness import review_composition as composition
from research_harness import review_prompt_paragraphs as paragraphs
from research_harness import review_protocol as protocol
from research_harness import review_route_capacity as capacity
from research_harness import review_session_v5 as session
from research_harness.errors import ResearchError
from test_openness_finding_v3 import fixture, answer
from v7_capacity_fixtures import build_route


class OpennessIntegrationTests(unittest.TestCase):
    def admit(self, version=None):
        artifacts, assignment, packet, ground = fixture()
        subject = packet['native']
        subject.update(contract=dict(orchestration='problem_creation'),
                       subject=dict(statement=subject['scientific_context']['openness_minimum']['statement']))
        subject['scientific_context']['minimum_gaps'] = []
        subject['scientific_context']['openness_minimum']['results'] = []
        statement = artifacts.put_json(dict(id='statement', **subject['subject']))
        subject['subject_digest'] = statement['sha256']
        subject['evidence'].append(dict(kind='blob', digest=statement['sha256'], artifact=statement))
        route = build_route('codex_cli_v1', 'gpt-6-astra')
        options = {} if version is None else dict(finding_version=version)
        admission = reading.check_v7_admission({}, artifacts, route, subject, **options)
        self.assertEqual(admission['state'], 'record', admission)
        logical = dict(protocol=protocol.PROTOCOL, role='native_math', dossier_id=None,
                       reviewer_id=subject['reviewer'], native=subject)
        return artifacts, assignment, packet, ground, route, admission, logical

    def test_new_admission_binds_v3_text_contract_schema_and_reserved_frame(self):
        artifacts, _, _, _, route, admission, logical = self.admit()
        plan = admission['capacity_plan']
        self.assertEqual(plan['finding_version'], 3)
        self.assertIn(paragraphs.FIRST_QUESTION_PROTOCOL, plan['prompt_contracts']['paragraph_versions'])
        packet, chain = reading.prepare_first_assignment({}, artifacts, dict(id='new-chain'), route,
                                                         logical, [], admission=admission)
        bound = capacity.read_chain_capacity_plan(artifacts, chain)
        options = protocol.assignment_prompt_parameters(dict(role='native_math'), packet,
                                                        problem=False, capacity_plan=bound)
        prompt = protocol.canonical_prompt('native_math', **options)
        self.assertIn(paragraphs.FIRST_QUESTION_PROMPT_V1, prompt['text'])
        self.assertTrue(reading.matches_turn_prompt(dict(role='native_math', prompt=prompt), packet,
                                                    capacity_plan=bound))
        inventory = json.loads(artifacts.read(chain['inventory']))
        state = json.loads(artifacts.read(chain['state']))
        final = reading.build_turn_packet(artifacts, route, logical, 'new-chain', 2, inventory, state, bound,
                                         capacity.derive_plan_task_limits(bound, 'final'), 'final')
        options = protocol.assignment_prompt_parameters(dict(role='native_math'), final,
                                                        problem=False, capacity_plan=bound)
        prompt = protocol.canonical_prompt('native_math', **options)
        self.assertEqual(prompt['parameters']['finding_version'], 3)
        self.assertIn(native.FINDING_V3_TEXT, prompt['text'])
        self.assertIn(paragraphs.FIRST_QUESTION_PROMPT_V1, prompt['text'])
        self.assertNotIn('Other kinds of ground and the three outcome rules keep their fields and meaning.', prompt['text'])
        rule = composition.find_rule('native_math', final)
        self.assertEqual(rule['id'], composition.OPENNESS_FINDING_V3_RULE_ID)
        self.assertEqual(rule['instruction'], native.OPENNESS_COMPOSITION_V3_INSTRUCTION)
        bounds = dict(statement=100000, formulations=reading.TARGET_LABELS_CHARACTERS, native_frame=100000,
                      decisive_work_ids=reading.DECISIVE_WORK_IDS_CHARACTERS, finding_index=reading.FINDING_INDEX_CHARACTERS)
        frames = reading.measure_turn_frames(route, logical['native'], fixed_bounds=bounds, inventory=inventory,
                                             finding_index=plan['finding_index'],
                                             prompt_contracts=plan['prompt_contracts'], finding_version=3)
        without = copy.deepcopy(plan['prompt_contracts'])
        without['paragraph_versions'].remove(paragraphs.FIRST_QUESTION_PROTOCOL)
        earlier = reading.measure_turn_frames(route, logical['native'], fixed_bounds=bounds, inventory=inventory,
                                              finding_index=plan['finding_index'],
                                              prompt_contracts=without, finding_version=3)
        reserve = capacity.measure_capacity_value(route, paragraphs.FIRST_QUESTION_PROMPT_V1) - capacity.measure_capacity_value(route, '')
        for kind in ('reading', 'final'):
            self.assertEqual(frames[kind]['instructions'] - earlier[kind]['instructions'], reserve)

    def test_v3_ground_uses_shared_relation_validator_and_blocks_supported_open(self):
        artifacts, assignment, packet, ground = fixture('page')
        assignment['prompt'] = protocol.canonical_prompt('native_math', reading_stage='page',
            reading_protocol=reading.PROTOCOL, finding_version=3)
        page = dict(targets=[dict(formulation='t1', coverage='The question is delivered.',
                                 grounds=[ground], sentence='The work states the question.')])
        with patch.object(first, 'validate_comparison_relation', wraps=first.validate_comparison_relation) as shared:
            pages.validate_finding_page(packet, ['t1'], page, artifacts=artifacts, assignment=assignment)
            self.assertTrue(shared.called)
            invalid = copy.deepcopy(page)
            invalid['targets'][0]['grounds'][0]['relation']['kind'] = 'analogy'
            with self.assertRaises(ResearchError) as caught:
                pages.validate_finding_page(packet, ['t1'], invalid, artifacts=artifacts, assignment=assignment)
            self.assertEqual(caught.exception.details['path'], '/targets/0/grounds/0/relation/kind')
        packet['reading_final']['closing'] = dict(rows=[['t1', ['field_has_question'], 'The question is stated.', []]])
        closing = dict(**{key: 'Assessed.' for key in native.RESULT_FINDINGS}, outcome='supported_open',
                       reason='No scientific proof is asserted.', grounds=[])
        assignment['prompt'] = protocol.canonical_prompt('native_math', reading_stage='closing',
            reading_protocol=reading.PROTOCOL, finding_version=3)
        with self.assertRaises(ResearchError):
            pages.validate_finding_closing(packet, closing, artifacts=artifacts, assignment=assignment)

    def test_historical_v2_chain_keeps_index_and_never_selects_first_question(self):
        artifacts, _, _, _, route, admission, logical = self.admit(2)
        admission['capacity_plan'].pop('finding_version')
        admission['capacity_plan'].pop('prompt_contracts', None)
        packet, chain = reading.prepare_first_assignment({}, artifacts, dict(id='old-chain'), route,
                                                         logical, [], admission=admission)
        plan = capacity.read_chain_capacity_plan(artifacts, chain)
        prior = dict(role='native_math', capacity_plan=chain['capacity_plan'], prompt=protocol.canonical_prompt(
            'native_math', reading_stage='reading', reading_protocol=reading.PROTOCOL, finding_version=2))
        self.assertEqual(reading.find_chain_finding_version(prior, artifacts=artifacts), 2)
        inventory = json.loads(artifacts.read(chain['inventory']))
        state = json.loads(artifacts.read(chain['state']))
        logical['finding_version'] = reading.find_chain_finding_version(prior, plan)
        final = reading.build_turn_packet(artifacts, route, logical, 'old-chain', 2, inventory, state, plan,
                                         capacity.derive_plan_task_limits(plan, 'final'), 'final')
        prompt = reading._build_notice_capacity_prompt(prior, final, capacity_plan=plan)
        self.assertEqual(prompt['parameters']['finding_version'], 2)
        self.assertEqual(final['finding_index'], plan['finding_index'])
        self.assertIn(native.FINDING_V2_TEXT, prompt['text'])
        self.assertNotIn(native.FINDING_V3_TEXT, prompt['text'])
        self.assertNotIn(paragraphs.FIRST_QUESTION_PROTOCOL, prompt['parameters'].get('problem_paragraphs', []))
        self.assertTrue(reading.matches_turn_prompt(dict(prior, prompt=prompt), final, capacity_plan=plan))

    def test_unknown_or_conflicting_versions_are_refused_at_shared_boundaries(self):
        for version in (True, 3.0, 4, '3'):
            with self.subTest(version=version):
                with self.assertRaises(ResearchError):
                    protocol.canonical_prompt('native_math', version=7, finding_version=version)
                packet = fixture()[2]
                packet['reading_final'] = dict(protocol=reading.PROTOCOL, finding_version=version,
                                              capacity=dict(output_tokens=12000, answer_bound=24000))
                with self.assertRaises(ResearchError):
                    protocol.assignment_prompt_parameters(dict(role='native_math'), packet, problem=False)
                with self.assertRaises(ResearchError):
                    composition.find_rule('native_math', packet)
        packet = fixture()[2]
        packet.update(finding_version=2, reading_final=dict(protocol=reading.PROTOCOL, finding_version=3,
            capacity=dict(output_tokens=12000, answer_bound=24000)))
        with self.assertRaises(ResearchError):
            composition.find_rule('native_math', packet)
        with self.assertRaises(ResearchError):
            protocol.assignment_prompt_parameters(dict(role='native_math'), packet, problem=False)

    def test_v6_response_obligations_cover_source_completion_and_interim_union(self):
        for common in (4, 5):
            bar = protocol.canonical_prompt('bar', orchestration='problem_creation', common_version=common,
                problem_contract=first.PROBLEM_PROTOCOL_V6, first_question_contract=first.contract())
            result = protocol.canonical_prompt('result', orchestration='problem_creation', common_version=common,
                problem_contract=first.PROBLEM_PROTOCOL_V6, first_question_contract=first.contract())
            self.assertIn('every required earlier material objection', bar['text'])
            self.assertNotIn('When the packet carries problem_refresh,', bar['text'])
            self.assertIn('every qualified interim objection', result['text'])


class SessionIntegrationTests(unittest.TestCase):
    def test_source_completion_preserves_v6_scientific_selectors(self):
        import test_us2_integration_wiring as wiring
        setup = wiring.IntegrationWiringTests()
        self.addCleanup(setup.doCleanups)
        setup.setUp()
        setup.test_bar_completion_carries_coverage_and_authenticates_historically()
        records = setup.case.read_records()
        completed = records['review_assignment']['completion-new']
        logical = protocol._read_json(setup.case.artifacts, completed['session_chain']['logical'])
        self.assertEqual(logical.get('problem_contract'), first.PROBLEM_PROTOCOL_V6)
        self.assertEqual(logical.get('first_question_contract'), first.contract())
        self.assertEqual(completed['prompt']['parameters'].get('first_question_contract'), first.contract())
        self.assertIn(paragraphs.FIRST_QUESTION_PROMPT_V1, completed['prompt']['text'])
        self.assertIn('exactory-bar-source-completion-v1', completed['prompt']['parameters']['session_paragraphs'])

    def test_v6_bar_slate_result_use_v5_sessions_and_preserve_scientific_contract(self):
        import test_review_session_v4_turns as fixtures
        import test_us2_integration_wiring as wiring
        from codex_route_fixtures import invoke_codex
        from test_us2_objection_turn import request_answer
        setup = fixtures.SessionTurnsTests()
        self.addCleanup(setup.doCleanups)
        setup.setUp()
        self.case = setup.case
        from research_harness import review_session_v4 as slate_session
        version = setup.add_sources([1000])[0]
        from research_harness.literature import import_bundle
        from research_harness.reading import record_reading
        capture = self.case.read_records()['work'][version]['fulltexts'][0]
        bundle = self.case.bundle(version, capture=capture)
        self.case.mutate(import_bundle, bundle)
        self.case.mutate(record_reading, self.case.full_note(bundle))
        bars_recorded = False
        with patch.object(protocol, 'NEW_SESSION_RULES', (session.PROTOCOL, slate_session.PROTOCOL)):
            for role in ('bar', 'slate', 'result'):
                with self.subTest(role=role):
                    if role != 'bar' and not bars_recorded:
                        with patch.object(protocol, 'NEW_SESSION_RULES', (session.PROTOCOL,)):
                            other = self.case.assign('bar', 'second', identifier='integrated-second')
                            invoke_codex(self.case, other['id'], request_answer(requests=[dict(id='full', kind='source', version_id=version, depth='fulltext')]))
                            other = self.case.assign('bar', 'second', identifier='integrated-second-final', prior_assignment_id=other['id'])
                            bar_output = self.case.build_review_output('bar')
                            _, inventory, _ = session.read_bound_session(self.case.artifacts, other)
                            bar_output['value']['evidence'] = [dict(ref=next(row['handle'] for row in inventory['units'] if row['kind'] == 'fulltext'))]
                            wiring.IntegrationWiringTests.finish_review(self, other, bar_output, 'second')
                        bars_recorded = True
                    current = self.case.assign(role, 'first', identifier='integrated-' + role)
                    packet = protocol._read_json(self.case.artifacts, current['packet'])
                    parameters = current['prompt']['parameters']
                    self.assertEqual(parameters.get('problem_contract'), first.PROBLEM_PROTOCOL_V6)
                    self.assertEqual(parameters.get('first_question_contract'), first.contract())
                    self.assertEqual(parameters['source_rules'], slate_session.PROTOCOL if role == 'slate' else session.PROTOCOL)
                    self.assertIn(paragraphs.FIRST_QUESTION_PROMPT_V1, current['prompt']['text'])
                    invoke_codex(self.case, current['id'], request_answer(requests=[dict(id='full', kind='source', version_id=version, depth='fulltext')]))
                    current = self.case.assign(role, current['reviewer_id'], identifier='integrated-final-' + role,
                                               prior_assignment_id=current['id'])
                    output = self.case.build_review_output(role)
                    if role != 'bar':
                        output['value']['bar_ids'] = sorted(self.case.read_records()['value_review'])[:2]
                    _, inventory, _ = (slate_session if role == 'slate' else session).read_bound_session(self.case.artifacts, current)
                    unit = next(row['handle'] for row in inventory['units'] if row['kind'] == 'fulltext')
                    output['value'].update(status='unresolved', evidence=[dict(ref=unit)])
                    if role == 'slate':
                        output['value'].update(rubric_potential={}, first_question={})
                        for check in output['value']['assurances']:
                            check['status'] = 'not_assessed'
                            check['evidence'] = [dict(ref=unit)]
                    if role == 'result':
                        for check in output['value']['assurances']:
                            check['evidence'] = [dict(ref=unit)]
                    if role == 'slate':
                        setup.respond(current)
                        current = self.case.assign(role, current['reviewer_id'], identifier='integrated-slate-finished', prior_assignment_id=current['id'])
                        invoke_codex(self.case, current['id'], output)
                        state = protocol.assignment_state(self.case.read_records(), self.case.artifacts, current['id'])
                        self.assertTrue(state['ready'], self.case.read_records().get('review_output_refusal'))
                    else:
                        final, saved = wiring.IntegrationWiringTests.finish_review(self, current, output, 'integrated-' + role)
                        self.assertEqual(saved['assignment_id'], final['id'])
