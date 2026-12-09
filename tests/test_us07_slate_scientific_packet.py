"""Logical slate bindings authorize selection and preserve observed objections."""

import copy
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from codex_route_fixtures import invoke_codex, record_codex_route
import test_research_problem_slate as slate_fixtures
from test_research_problem_forming import build_forming
from research_harness import bar_sources, problem_candidates as candidates, problem_forming
from research_harness import research_decisions as decisions, review_protocol as protocol
from research_harness import review_session_v4 as session
from research_harness.errors import ResearchError
from research_harness.evaluation import Evaluation
from research_harness.evidence import digest
from research_harness.artifacts import ArtifactStore
from test_research_problem_candidates import build_candidate, build_slate


LEADING = 'candidate-class-ratio-typed'
CORRECTION = 'candidate-first-correction-typed'
BARS = ['review-bar-first', 'review-bar-second']


class SlateScientificPacketTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        previous_problem = patch.object(protocol, 'NEW_PROBLEM_CONTRACTS', ())
        previous_problem.start()
        cls.addClassCleanup(previous_problem.stop)
        case = cls.case = slate_fixtures.ProblemSlateTests()
        case.setUp()
        cls.addClassCleanup(case.doCleanups)
        case.supporting = case.artifacts.put(b'A synthetic finite field standard.', 'text/plain')
        record_codex_route(case, model='gpt-6-astra', output_tokens=128000)
        case.mutate(problem_forming.record_forming, build_forming())
        forming = case.read_records()['forming_call']['forming-1']
        source = dict(kind='own_record', reference='A recorded finite form.', evidence=[
            dict(kind='record', record_kind='forming_call', id='forming-1', digest=digest(forming))])
        case.record_candidate(LEADING, source=source)
        case.record_candidate(CORRECTION, source=source, statement='Is the first correction identifiable?')
        with patch.object(protocol, 'NEW_SESSION_RULES', (bar_sources.PROTOCOL_V3,)), \
                patch.object(protocol, 'NEW_PROBLEM_CONTRACTS', ()):
            for reviewer in ('first', 'second'):
                assignment = case.assign('bar', reviewer, **case.deliver_supporting(reviewer))
                output = case.build_review_output('bar')
                invoke_codex(case, assignment['id'], output)
                case.mutate(decisions.record_value_review, dict(output, id='review-' + assignment['id'],
                    assignment_id=assignment['id'], dossier_id=None))
        case.record_full_reading()
        with patch.object(protocol, 'NEW_SESSION_RULES', (session.PROTOCOL, bar_sources.PROTOCOL_V3)):
            current = case.assign('slate', 'first', identifier='slate-root')
            for number in range(12):
                packet = protocol._read_json(case.artifacts, current['packet'])
                if 'session_turn' not in packet:
                    break
                _, inventory, _ = session.read_bound_session(case.artifacts, current)
                requests = [dict(id='full-' + row['handle'], kind='source',
                    version_id=row['identity']['version_id'], depth='fulltext')
                    for row in inventory['units'] if row['kind'] == 'fulltext'] if number == 0 else []
                invoke_codex(case, current['id'], dict(schema_version=1, stage='request', notes='Read the finite source.',
                    excerpts=[], requests=requests, settled_requests=[]))
                current = case.assign('slate', 'first', identifier='slate-turn-%d' % number,
                                      prior_assignment_id=current['id'])
            else:
                raise AssertionError('The small source frame did not finish')
            invoke_codex(case, current['id'], dict(wrong=True))
            from research_harness.review_failure_class import plan_after_failure
            recovery = plan_after_failure(case.read_records(), case.artifacts, current['id'])
            if recovery['state'] != 'replace':
                raise AssertionError(recovery)
            current = case.mutate(protocol.record_assignment, recovery['payload'])['result']
            _, inventory, state = session.read_bound_session(case.artifacts, current)
            handle = next(row['handle'] for row in inventory['units'] if row['kind'] == 'fulltext')
            output = case.build_slate_output([LEADING, CORRECTION])
            output['value']['evidence'] = [dict(ref=handle)]
            output['objections'] = [dict(id=identifier, claim=claim, reason='The finite source leaves this gap.',
                evidence=[dict(ref=handle)], resolution_condition='Supply a checked argument.', candidate_ids=scope)
                for identifier, claim, scope in (
                    ('finite-bridge-not-limit', 'A finite bridge does not establish a limit.', [LEADING]),
                    ('correction-fit-and-identification', 'Fitting a correction does not identify it.', [CORRECTION]),
                    ('synthetic-whole-slate', 'The entire slate needs an independent argument.', []))]
            invoke_codex(case, current['id'], output)
            checked = protocol.assignment_state(case.read_records(), case.artifacts, current['id'])
            if not checked['ready']:
                raise AssertionError((checked['obligations'], case.read_records().get('review_output_refusal')))
            from research_harness.review_composite import read_final_output
            output, _ = read_final_output(case.read_records(), case.artifacts, current)
            cls.review = case.mutate(decisions.record_value_review, dict(output, id='review-v4-slate',
                assignment_id=current['id'], dossier_id=None))['result']
        cls.assignment = current
        cls.records = case.read_records()

    def setUp(self):
        self.records = copy.deepcopy(type(self).records)
        self.artifacts = self.case.artifacts

    def test_v4_command_selection_records_exact_review_without_wrapper_digest(self):
        packet = protocol._read_json(self.artifacts, self.assignment['packet'])
        self.assertNotIn('candidate_set_digest', packet)
        try:
            saved = self.case.record_slate(selected=[LEADING], deferred=[dict(candidate_id=CORRECTION,
                evidence_needed='A checked identification argument.')], review_ids=[self.review['id']])
        except ResearchError as error:
            self.fail('The authenticated logical slate must authorize selection: ' + error.code)
        self.assertEqual(saved['review_ids'], ['review-v4-slate'])

    def test_v4_collector_includes_observed_logical_slate(self):
        self.assertEqual([row['id'] for row in candidates.collect_bound_slate_reviews(self.records, self.artifacts)],
                         ['review-v4-slate'])

    def verify_selection(self, records=None, reviews=None):
        records = self.records if records is None else records
        return candidates._verify_reviews(records, self.artifacts,
            [self.review['id']] if reviews is None else reviews, BARS,
            sorted(candidates.find_current_candidates(records)))

    def select_in_memory(self, candidate_id):
        statement = dict(self.case.build_statement(), candidate_id=candidate_id, recorded_revision=1000)
        self.records['problem_statement'] = {statement['id']: statement}
        self.records['problem_selection'] = dict(current=dict(statement_id=statement['id']))
        self.records['problem_slate'] = {'selected': dict(build_slate(selected=[LEADING, CORRECTION]),
            candidate_ids=sorted(candidates.find_current_candidates(self.records)), recorded_revision=999)}

    def assert_projection(self, candidate_id, expected):
        self.select_in_memory(candidate_id)
        evaluation = Evaluation(self.records, self.artifacts)
        packet = protocol.build_packet(self.records, evaluation, None, 'result', 'first')
        self.assertEqual(sorted(row['id'] for row in packet['material_objections']), expected)
        subject = protocol.build_problem_subject(self.records)
        obligations = decisions.assess_problem_objections(self.records, evaluation, subject, [], [], None)
        self.assertEqual(sorted(row['objection_id'] for row in obligations
            if row['code'] == 'research_objection_unresolved'), expected)
        observed = decisions.collect_problem_post_objections(self.records, evaluation, [])
        self.assertEqual(sorted(row['id'] for row in observed), expected)
        self.assertTrue(all(not row.get('history') for row in observed))

    def test_scope_projection_in_result_delivery_and_post_obligations_once(self):
        for candidate_id, expected in (
                (LEADING, ['finite-bridge-not-limit', 'synthetic-whole-slate']),
                (CORRECTION, ['correction-fit-and-identification', 'synthetic-whole-slate'])):
            for successor in (False, True):
                with self.subTest(candidate=candidate_id, successor=successor):
                    selected = candidate_id
                    if successor:
                        selected += '-next'
                        self.records['problem_candidate'][selected] = dict(
                            self.records['problem_candidate'][candidate_id], id=selected, previous=candidate_id,
                            statement='The next exact formulation.', recorded_revision=998)
                    self.assert_projection(selected, expected)

    def test_candidate_changes_expire_selection_but_keep_historical_objections(self):
        for change in ('content', 'addition', 'succession'):
            with self.subTest(change=change):
                records = copy.deepcopy(type(self).records)
                if change == 'content':
                    records['problem_candidate'][LEADING]['notes'] += ' A changed record.'
                else:
                    records['problem_candidate']['next'] = dict(build_candidate('next'),
                        previous=LEADING if change == 'succession' else None, recorded_revision=998)
                with self.assertRaises(ResearchError) as caught:
                    self.verify_selection(records)
                self.assertEqual(caught.exception.code, 'problem_slate_review_unverified')
                self.assertEqual([row['id'] for row in candidates.collect_bound_slate_reviews(records, self.artifacts)],
                                 ['review-v4-slate'])

    def test_bar_record_change_expires_selection_without_erasing_history(self):
        self.records['value_review'][BARS[0]]['payload']['value']['reason'] += ' Changed calibration.'
        with self.assertRaises(ResearchError):
            self.verify_selection()
        self.assertEqual([row['id'] for row in candidates.collect_bound_slate_reviews(self.records, self.artifacts)],
                         ['review-v4-slate'])

    def test_new_bar_ids_expire_selection_without_erasing_history(self):
        with self.assertRaises(ResearchError):
            candidates._verify_reviews(self.records, self.artifacts, [self.review['id']],
                ['bar-refreshed-first', 'bar-refreshed-second'], [LEADING, CORRECTION])
        self.assert_projection(LEADING, ['finite-bridge-not-limit', 'synthetic-whole-slate'])

    def test_changed_import_set_expires_selection_without_erasing_history(self):
        self.records['problem_objection_carry'] = {'carry': dict(members=[dict(key='new-member')])}
        with self.assertRaises(ResearchError) as caught:
            self.verify_selection()
        self.assertEqual(caught.exception.code, 'problem_slate_review_unverified')
        self.assertEqual([row['id'] for row in candidates.collect_bound_slate_reviews(self.records, self.artifacts)],
                         ['review-v4-slate'])

    def test_empty_review_ids_keep_formed_and_imported_refusals(self):
        revision = self.case.store.revision
        self.case.assert_error('problem_slate_review_required', lambda: self.case.record_slate(
            'empty-formed', selected=[LEADING, CORRECTION]))
        self.assertEqual(self.case.store.revision, revision)
        from research_harness.problem_objection_carry import import_set_digest
        self.records['problem_objection_carry'] = {'carry': dict(members=[dict(key='imported')])}
        with self.assertRaises(ResearchError) as caught:
            self.verify_selection(reviews=[])
        self.assertEqual(caught.exception.code, 'problem_slate_review_unverified')
        self.assertEqual(caught.exception.details, dict(import_set_digest=import_set_digest(self.records)))

    def test_corrupt_session_bindings_raise_typed_errors_including_collector(self):
        for change in ('missing-chain', 'root', 'logical', 'inventory', 'state', 'plan', 'wrapper',
                       'logical-array', 'wrapper-array', 'artifact-bytes'):
            with self.subTest(change=change):
                records = copy.deepcopy(type(self).records)
                assignment = records['review_assignment'][self.assignment['id']]
                reference = None
                original = None
                if change == 'missing-chain':
                    del assignment['session_chain']
                elif change == 'root':
                    assignment['session_chain']['first_assignment_id'] = 'missing-root'
                elif change in ('logical', 'inventory', 'state'):
                    assignment['session_chain'][change] = protocol._put_json(self.artifacts, dict(wrong=True))
                elif change == 'logical-array':
                    assignment['session_chain']['logical'] = protocol._put_json(self.artifacts, [])
                elif change == 'wrapper-array':
                    assignment['packet'] = protocol._put_json(self.artifacts, [])
                elif change == 'plan':
                    assignment['capacity_plan']['digest'] = '0' * 64
                elif change == 'wrapper':
                    packet = protocol._read_json(self.artifacts, assignment['packet'])
                    packet['session_final']['frame']['candidate_set_digest'] = '0' * 64
                    assignment['packet'] = protocol._put_json(self.artifacts, packet)
                else:
                    reference = self.artifacts.root / assignment['session_chain']['logical']['path']
                    original = reference.read_bytes()
                    reference.chmod(0o600)
                    reference.write_bytes(original + b' ')
                try:
                    with self.assertRaises(ResearchError):
                        self.verify_selection(records)
                    with self.assertRaises(ResearchError):
                        candidates.collect_bound_slate_reviews(records, self.artifacts)
                finally:
                    if reference is not None:
                        reference.write_bytes(original)
                        reference.chmod(0o444)

    def test_wrong_assignment_review_or_logical_subject_refuses(self):
        for target in ('assignment', 'review', 'logical'):
            with self.subTest(target=target):
                records = copy.deepcopy(type(self).records)
                assignment = records['review_assignment'][self.assignment['id']]
                subject = dict(kind='problem', statement_id='different')
                if target == 'assignment':
                    assignment['subject'] = subject
                elif target == 'review':
                    records['value_review'][self.review['id']]['subject'] = subject
                else:
                    logical = protocol._read_json(self.artifacts, assignment['session_chain']['logical'])
                    logical['subject'] = subject
                    assignment['session_chain']['logical'] = protocol._put_json(self.artifacts, logical)
                with self.assertRaises(ResearchError):
                    self.verify_selection(records)

    def test_contamination_expires_selection_but_preserves_observed_history(self):
        self.records['review_context_event'] = {'late': dict(id='late', kind='contamination',
            assignment_id=self.assignment['id'], source='author_history', reason='Later author advocacy.',
            evidence=[self.case.supporting], recorded_revision=self.review['recorded_revision'] + 1)}
        with self.assertRaises(ResearchError):
            self.verify_selection()
        self.assertEqual([row['id'] for row in candidates.collect_bound_slate_reviews(self.records, self.artifacts)],
                         ['review-v4-slate'])

    def test_substituted_output_cannot_select_or_silently_remove_obligations(self):
        self.records['value_review'][self.review['id']]['payload']['value']['reason'] = 'An author substitution.'
        with self.assertRaises(ResearchError):
            self.verify_selection()
        with self.assertRaises(ResearchError):
            candidates.collect_bound_slate_reviews(self.records, self.artifacts)

    def test_duplicate_reviewers_and_effective_slots_refuse(self):
        for change in ('reviewer', 'slot'):
            with self.subTest(change=change):
                records = copy.deepcopy(type(self).records)
                duplicate = copy.deepcopy(self.review)
                duplicate['id'] = 'duplicate-review'
                if change == 'reviewer':
                    duplicate['reviewer_id'] = ' FIRST '
                else:
                    duplicate['reviewer_id'] = 'another-reviewer'
                records['value_review'][duplicate['id']] = duplicate
                with self.assertRaises(ResearchError) as caught:
                    self.verify_selection(records, [self.review['id'], duplicate['id']])
                self.assertEqual(caught.exception.code, 'problem_slate_review_unverified')

    def test_modern_objection_scope_corruption_cannot_silently_remove_history(self):
        del self.records['value_review'][self.review['id']]['payload']['objections'][0]['candidate_ids']
        with self.assertRaises(ResearchError):
            candidates.collect_bound_slate_reviews(self.records, self.artifacts)

    def test_resolver_preserves_packet_prompt_and_complete_candidate_digest(self):
        assignment = copy.deepcopy(self.assignment)
        before = self.artifacts.read(assignment['packet'])
        expected_digest = digest([dict(id=identifier, digest=digest(row)) for identifier, row
            in sorted(self.records['problem_candidate'].items())])
        evaluation = Evaluation(self.records, self.artifacts)
        logical = protocol.read_slate_scientific_packet(self.records, evaluation, assignment)
        self.assertEqual(logical['candidate_set_digest'], expected_digest)
        self.assertEqual(candidates.compute_candidate_set_digest(self.records), expected_digest)
        self.assertEqual(sorted(row['id'] for row in logical['candidates']), sorted([LEADING, CORRECTION]))
        self.assertEqual(assignment, self.assignment)
        self.assertEqual(self.artifacts.read(assignment['packet']), before)
        computed = evaluation.counters['computed']
        self.assertEqual(protocol.read_slate_scientific_packet(self.records, evaluation, assignment), logical)
        self.assertEqual(evaluation.counters['computed'], computed)
        self.records['problem_candidate'][LEADING]['notes'] += ' A mutation within the evaluation.'
        self.assertFalse(candidates._is_current_review(self.records, evaluation, self.review, BARS, [LEADING, CORRECTION]))


class ResolverDispatchTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.artifacts = ArtifactStore(Path(directory.name))
        self.logical = dict(role='slate', subject=dict(kind='problem', statement_id=None),
            candidate_set_digest='bound-candidates', candidates=[])

    def test_ordinary_packet_is_returned_without_rewriting_legacy_fields(self):
        assignment = dict(id='ordinary', packet=protocol._put_json(self.artifacts, self.logical))
        self.assertEqual(protocol.read_slate_scientific_packet({}, self.artifacts, assignment), self.logical)

    def test_resolver_cache_does_not_share_caller_mutations(self):
        records = {}
        assignment = dict(id='ordinary', packet=protocol._put_json(self.artifacts, self.logical))
        evaluation = Evaluation(records, self.artifacts)
        resolved = protocol.read_slate_scientific_packet(records, evaluation, assignment)
        resolved['candidate_set_digest'] = 'caller-mutation'
        self.assertEqual(protocol.read_slate_scientific_packet(records, evaluation, assignment), self.logical)

    def test_protocol_markers_without_binding_never_fall_back_to_ordinary(self):
        for parameters, marker in (
                (dict(source_rules=session.PROTOCOL), {}),
                ({}, dict(source_rules=session.PROTOCOL)),
                (dict(review_parts=dict(kind='final', adapter='problem_result')), {}),
                (dict(review_parts=dict(protocol='exactory-review-parts-v3', kind='final', adapter='problem_slate')), {})):
            with self.subTest(parameters=parameters, marker=marker):
                assignment = dict(id='broken', prompt=dict(parameters=parameters),
                    packet=protocol._put_json(self.artifacts, dict(self.logical, **marker)))
                with self.assertRaises(ResearchError):
                    protocol.read_slate_scientific_packet({}, self.artifacts, assignment)

    def test_parts_v2_and_v3_dispatch_use_bound_logical_packet_and_series_verdict(self):
        from research_harness import review_parts
        for version in (review_parts.PROTOCOL, 'exactory-review-parts-v3'):
            header = dict(protocol=version, kind='final', adapter='problem_result', series_assignment_id='root',
                turn=2, inventory_digest='inventory', logical_packet=protocol._put_json(self.artifacts, self.logical),
                logical_packet_digest=digest(self.logical))
            packet = dict(review_parts=header)
            assignment = dict(id='parts', packet=protocol._put_json(self.artifacts, packet),
                review_parts={key: header[key] for key in
                    ('protocol', 'adapter', 'kind', 'series_assignment_id', 'turn', 'inventory_digest')})
            # This unit fixture isolates dispatch. The command fixture above keeps
            # all native authentication and observation checks real.
            with self.subTest(version=version), patch.object(review_parts, 'verify_series',
                    return_value=dict(complete=True, issues=[])):
                self.assertEqual(protocol.read_slate_scientific_packet({}, self.artifacts, assignment), self.logical)
            with self.subTest(version=version, invalid='series'), patch.object(review_parts, 'verify_series',
                    return_value=dict(complete=False, issues=['unobserved_turn'])):
                with self.assertRaises(ResearchError) as caught:
                    protocol.read_slate_scientific_packet({}, self.artifacts, assignment)
                self.assertEqual(caught.exception.code, 'review_parts_delivery_invalid')
            for change in ('logical', 'binding'):
                broken = copy.deepcopy(assignment)
                if change == 'logical':
                    packet['review_parts']['logical_packet_digest'] = '0' * 64
                    broken['packet'] = protocol._put_json(self.artifacts, packet)
                else:
                    del broken['review_parts']
                with self.subTest(version=version, invalid=change), self.assertRaises(ResearchError):
                    protocol.read_slate_scientific_packet({}, self.artifacts, broken)

    def test_authenticated_ordinary_slate_retains_selection_and_collection(self):
        case = slate_fixtures.ProblemSlateTests()
        self.addCleanup(case.doCleanups)
        with patch.object(protocol, 'NEW_SESSION_RULES', (bar_sources.PROTOCOL_V3,)), \
                patch.object(protocol, 'NEW_PROBLEM_CONTRACTS', ()):
            case.setUp()
            case.record_candidate()
            case.observe_bars()
            review = case.observe('slate', 'first', case.build_slate_output(['candidate-1']))
            self.assertEqual(case.record_slate(review_ids=[review['id']])['review_ids'], [review['id']])
            self.assertEqual([row['id'] for row in candidates.collect_bound_slate_reviews(
                case.read_records(), case.artifacts)], [review['id']])

    def test_composed_v4_slate_matches_composite_identity_and_output(self):
        import test_review_session_v4_pages as page_fixtures
        from research_harness import review_composite
        fixture = page_fixtures.SessionPagesTests()
        self.addCleanup(fixture.doCleanups)
        with patch.object(protocol, 'NEW_PROBLEM_CONTRACTS', ()):
            fixture.setUp()
            current = fixture.start('slate')
            final, _, composite = fixture.finish_pages(current)
        records, artifacts = fixture.case.read_records(), fixture.case.artifacts
        review = records['value_review']['review-pages']
        self.assertEqual(review['composite'], dict(id=composite['id'], digest=digest(composite)))
        _, closing = protocol.read_assignment_output(records, artifacts, final['id'])
        output, _ = review_composite.read_final_output(records, artifacts, final)
        self.assertNotEqual(closing, output)
        self.assertTrue(candidates._is_current_review(records, artifacts, review, BARS, []))
        self.assertEqual([row['id'] for row in candidates.collect_bound_slate_reviews(records, artifacts)], ['review-pages'])
        review['composite']['digest'] = '0' * 64
        self.assertFalse(candidates._is_current_review(records, artifacts, review, BARS, []))
        with self.assertRaises(ResearchError):
            candidates.collect_bound_slate_reviews(records, artifacts)


if __name__ == '__main__':
    unittest.main()
