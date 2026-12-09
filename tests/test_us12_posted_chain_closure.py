"""Protocol-bound publication closure and isolated, bounded inspection."""

from contextlib import contextmanager
import copy
import json
import unittest
from unittest.mock import patch

import test_openness_reading_v7_refusal as v7_fixtures
from research_harness import cli, problem_delivery, report_views
from research_harness import problem_claims, review_protocol as protocol
from research_harness.errors import ResearchError
from research_harness.evidence import digest


class PostedNativeClosureTests(unittest.TestCase):
    def setUp(self):
        self.case = v7_fixtures.V7RefusalTests()
        self.addCleanup(self.case.doCleanups)
        self.case.setUp()

    def build_chain(self, *, historical_slots=False):
        case = self.case
        reference = case.export(assignment_id='root')
        root = case.assign('root', reference)
        case.invoke('root', case.build_v7_answer(case.read_packet('root')))
        prior = 'root'
        replacements = []
        for number in (2, 3):
            identifier = 'position-%d' % number
            case.assign(identifier, reference, prior=prior)
            case.invoke(identifier, dict(stage='reading', notes=42))
            if historical_slots:
                from research_harness import operations, review_refusal_notice as notices
                freeze, build = operations.immutable_record, notices.build_refusal_notice
                def retain_position_slot(records, kind, key, record):
                    if (kind == 'review_assignment'
                            and record.get('context', {}).get('output_refusal', {}).get('assignment_id') == identifier):
                        record['slot_id'] = identifier
                    return freeze(records, kind, key, record)
                def legacy_notice(*args, **kwargs):
                    kwargs['protocol'] = notices.PROTOCOL
                    kwargs.pop('notice_version', None)
                    return build(*args, **kwargs)
                with patch.object(operations, 'immutable_record', side_effect=retain_position_slot), \
                        patch.object(notices, 'build_refusal_notice', side_effect=legacy_notice):
                    replacement = case.replace_head(identifier)
            else:
                replacement = case.replace_head(identifier)
            replacements.append(replacement)
            case.invoke(replacement['id'], case.build_v7_answer(case.read_packet(replacement['id'])))
            prior = replacement['id']
        head = case.assign('head', reference, prior=prior)
        statement = problem_claims.find_current_statement(case.store.snapshot()['records'])
        case.mutate(problem_claims.record_post_external, dict(id='post',
            problem_id='656c336e-e892-4c47-80d2-a71d022f4116',
            statement_digest=problem_claims.compute_statement_digest(statement),
            reason='The exact synthetic claim was published.', evidence='Synthetic publication receipt.'))
        return root, replacements, head

    def test_two_successive_native_refusal_positions_close_against_matching_post(self):
        root, replacements, head = self.build_chain()
        records = self.case.store.snapshot()['records']
        self.assertEqual([row['slot_id'] for row in replacements], [root['id'], root['id']])
        for assignment in replacements + [head]:
            self.assertEqual(problem_delivery.find_review_post(records, assignment, self.case.artifacts)['id'], 'post')
        for assignment in replacements + [head]:
            self.assertEqual(problem_delivery.find_review_closure_root(records, assignment, self.case.artifacts)['id'], root['id'])

    def test_historical_native_refusal_positions_keep_distinct_stored_slots(self):
        root, replacements, head = self.build_chain(historical_slots=True)
        records = self.case.store.snapshot()['records']
        self.assertEqual([row['slot_id'] for row in replacements], ['position-2', 'position-3'])
        for assignment in replacements + [head]:
            self.assertEqual(problem_delivery.find_review_post(records, assignment, self.case.artifacts)['id'], 'post')
            self.assertEqual(problem_delivery.find_review_closure_root(records, assignment, self.case.artifacts)['id'], root['id'])

    def test_each_corrupted_relationship_is_invalid_without_erasing_post(self):
        root, replacements, head = self.build_chain()
        original = self.case.store.snapshot()['records']
        changes = {
            'raw-slot': lambda row: row.update(slot_id='forged-slot'),
            'refusal-origin': lambda row: row['context']['output_refusal'].update(assignment_id='root'),
            'claim': lambda row: self.change_native(row, claim_digest='0' * 64),
            'subject-digest': lambda row: self.change_native(row, subject_digest='0' * 64),
            'chain-root': lambda row: row['reading_chain'].update(first_assignment_id='missing'),
            'reviewer': lambda row: row.update(reviewer_id='forged-reviewer'),
            'author': lambda row: row.update(author_id='forged-author'),
            'route': lambda row: row.update(route_id='forged-route'),
            'predecessor': lambda row: row['context'].update(prior_assignment_id='missing'),
            'chronology': lambda row: row.update(recorded_revision=1),
            'cycle': lambda row: row['context'].update(prior_assignment_id=head['id']),
        }
        for name, change in changes.items():
            with self.subTest(corruption=name):
                records = copy.deepcopy(original)
                change(records['review_assignment'][replacements[0]['id']])
                failures = []
                rows = problem_delivery.describe_review_chains(records, self.case.artifacts, context_failures=failures)
                classified = {row['assignment_id']: row for row in rows}
                self.assertEqual(classified['head']['classification'], 'invalid')
                self.assertIsNone(classified['head']['closure_root_id'])
                self.assertTrue(any(row['assignment_id'] == 'head' for row in failures))
                report = problem_delivery.assess_post(records, self.case.artifacts, context_failures=[])
                self.assertEqual(report['post']['id'], 'post')
                self.assertEqual(report['next']['code'], 'problem_already_posted')
                self.assertFalse(report['ready'])

    def test_missing_frozen_native_binding_is_a_classification_error(self):
        root, replacements, head = self.build_chain()
        records = self.case.store.snapshot()['records']
        assignment = records['review_assignment']['root']
        packet = json.loads(self.case.artifacts.read(assignment['packet']))
        del packet['reading_turn']['state_digest']
        assignment['packet'] = self.case.artifacts.put(json.dumps(packet).encode(), 'application/json')
        with self.assertRaises(ResearchError):
            problem_delivery._read_review_closure(records, assignment, self.case.artifacts)
        report = problem_delivery.assess_post(records, self.case.artifacts, context_failures=[])
        self.assertEqual(report['next']['code'], 'problem_already_posted')
        self.assertEqual(next(row for row in report['review_chains'] if row['assignment_id'] == 'head')[
            'classification'], 'invalid')

    def test_incomplete_native_assignment_fields_do_not_escape_isolation(self):
        root, replacements, head = self.build_chain()
        original = self.case.store.snapshot()['records']
        for field in ('packet', 'capacity_plan', 'reading_chain', 'turn-type', 'root-type',
                      'reviewer_id', 'author_id', 'route_id', 'dossier_id'):
            with self.subTest(field=field):
                records = copy.deepcopy(original)
                assignment = records['review_assignment']['root']
                if field == 'turn-type':
                    assignment['reading_chain']['turn'] = True
                elif field == 'root-type':
                    assignment['reading_chain']['first_assignment_id'] = []
                else:
                    assignment.pop(field)
                with self.assertRaises(ResearchError) as caught:
                    problem_delivery._read_review_closure(records, records['review_assignment']['head'], self.case.artifacts)
                if field in ('reviewer_id', 'author_id', 'route_id', 'dossier_id'):
                    self.assertEqual(caught.exception.code, 'invalid_review_context')
                    self.assertEqual(caught.exception.details['rule'], 'binding_shape')
                    failures = []
                    chains = problem_delivery.describe_review_chains(records, self.case.artifacts, context_failures=failures)
                    self.assertEqual(next(row for row in chains if row['assignment_id'] == 'head')[
                        'classification'], 'invalid')

    def change_native(self, row, **changes):
        native = json.loads(self.case.artifacts.read(row['context']['native_packet']))
        native.update(changes)
        row['context']['native_packet'] = self.case.artifacts.put(json.dumps(native).encode(), 'application/json')

    def test_forged_native_slot_cannot_suppress_healthy_independent_owner(self):
        root, replacements, head = self.build_chain()
        records = copy.deepcopy(self.case.store.snapshot()['records'])
        records.setdefault('problem_statement', {})['different'] = dict(id='different',
            statement='An independent exact synthetic claim.', resolution_criteria='Prove this other claim.')
        owner = dict(id='healthy', role='bar', dossier_id=None, reviewer_id='legacy-reviewer',
            author_id='author', route_id='route', context={}, subject=dict(kind='problem', statement_id='different'),
            slot_id='healthy-slot', recorded_revision=1)
        records['review_assignment'][owner['id']] = owner
        records._creation_revisions['review_assignment', owner['id']] = 1
        forged = copy.deepcopy(records['review_assignment']['root'])
        forged.update(slot_id='healthy-slot')
        records['review_assignment']['root'] = forged
        failures = []
        rows = problem_delivery.describe_review_chains(records, self.case.artifacts, context_failures=failures)
        self.assertIn('healthy', {row['assignment_id'] for row in rows})
        self.assertEqual(next(row for row in rows if row['assignment_id'] == 'root')['classification'], 'invalid')
        self.assertEqual(next(row for row in rows if row['assignment_id'] == 'healthy')['classification'], 'independent')


class PostedProjectionTests(unittest.TestCase):
    def setUp(self):
        import test_posted_chain_closure as fixtures
        self.case = fixtures.ClosureCase()
        self.addCleanup(self.case.doCleanups)
        self.case.setUp()

    def test_ordinary_and_override_terminal_survive_early_component_failures(self):
        for override in (False, True):
            for target, function in ((problem_delivery, 'assess_attempt'),
                    (problem_delivery, 'collect_review_outcomes'),
                    (__import__('research_harness.research_decisions', fromlist=['assess_problem_reviews']), 'assess_problem_reviews'),
                    (cli, '_review_status')):
                with self.subTest(override=override, function=function):
                    if not self.case.store.snapshot()['records'].get('problem_post'):
                        self.case.post(legacy=True)
                    snapshot = self.case.store.snapshot()
                    if override:
                        snapshot['records']['problem_post']['post']['authority'] = dict(
                            source='override', covered=True, authorized=True, override_ids=[], conditions=[])
                    before = digest(snapshot)
                    with patch.object(self.case.store, 'snapshot', return_value=snapshot), patch.object(target, function,
                            side_effect=ResearchError('synthetic_failure', 'The retained component is damaged.')):
                        report = cli.status_report(self.case.store)
                        self.assertEqual(report['next']['code'], 'problem_already_posted')
                        self.assertEqual(report['post']['problem_id'], '656c336e-e892-4c47-80d2-a71d022f4116')
                        self.assertFalse(report['ready'])
                        self.assertTrue(report['review_context_failures'])
                        for summary in (report_views.next_summary(report), report_views.status_summary(report)):
                            self.assertEqual(summary['post']['problem_id'], report['post']['problem_id'])
                            self.assertEqual(summary['review_context_details']['command'], 'exactory-research status')
                            self.assertFalse(summary['review_context_details']['summary'])
                    self.assertEqual(digest(snapshot), before)

    def test_direct_assessment_keeps_retained_findings_and_failed_dependencies(self):
        self.case.post()
        records = self.case.store.snapshot()['records']
        records['problem_report'] = {'retained': dict(id='retained', disposition='unassessed')}
        with patch.object(problem_delivery, 'compute_problem_evidence_digest', side_effect=ResearchError(
                'bad_evidence', 'The retained evidence cannot be read.')):
            report = problem_delivery.assess_post(records, self.case.artifacts)
        findings = [row for row in report['after_post'] if row['code'] == 'problem_retained_review_findings']
        self.assertEqual(findings[0]['record'], records['problem_report']['retained'])
        components = {row['component']: row['state'] for row in report['assessment_components']}
        self.assertEqual(components['evidence.digest'], 'failed')
        self.assertEqual(components['decision'], 'failed')
        self.assertEqual(report['next']['code'], 'problem_already_posted')


class BoundedClosureSummaryTests(unittest.TestCase):
    def test_escaped_multibyte_previews_are_bounded_with_exact_counts_and_pointer(self):
        import test_research_report_views as fixtures
        report = fixtures.report_fixture()
        long = '\\"\nあ' * 3000
        report.update(orchestration='problem_creation', milestone='post', candidates={}, slate_id=None,
            post=dict(id=long, problem_id=long, export_digest=long),
            next=dict(code='problem_already_posted', explanation=long), after_post=[],
            review_chains=[dict(assignment_id=str(number) + long,
                classification=('closed', 'independent', 'invalid')[number % 3], post_id=long,
                problem_id=long) for number in range(90)],
            review_context_failures=[dict(assignment_id=long, code=long, message=long,
                details=dict(component=long, offending_assignment_id=long, binding=long)) for _ in range(90)])
        before = copy.deepcopy(report)
        for summarize, limit in ((report_views.next_summary, 4096), (report_views.status_summary, 16384)):
            summary = summarize(report)
            self.assertLessEqual(len(json.dumps(summary, ensure_ascii=False, indent=2).encode('utf-8')), limit)
            for name in ('review_chains', 'review_context_failures'):
                self.assertEqual(summary[name]['count'], 90)
                self.assertEqual(summary[name]['omitted'], 90 - len(summary[name]['examples']))
            self.assertEqual(summary['review_chains']['by_classification'], dict(closed=30, independent=30, invalid=30))
            self.assertEqual(summary['review_context_details']['revision'], 27)
            self.assertEqual(summary['post']['truncated_fields'], ['export_digest', 'id', 'problem_id'])
        self.assertEqual(report, before)

    def test_text_limit_counts_quotes_escapes_and_preserves_unicode(self):
        for value in ('aあ\\"\n😀', '\x01' * 100, 'plain'):
            for limit in range(2, 40):
                shown = report_views._summary_text(value, limit)
                self.assertLessEqual(len(json.dumps(shown, ensure_ascii=False).encode()), limit)
                self.assertTrue(value.startswith(shown))
                if len(shown) < len(value):
                    self.assertGreater(len(json.dumps(value[:len(shown) + 1], ensure_ascii=False).encode()), limit)


class ClosureCacheAndLifecycleTests(unittest.TestCase):
    setUp = PostedProjectionTests.setUp
    def test_command_cache_binds_full_assignment_and_artifact_store_and_cleans_up(self):
        from research_harness.evaluation import Evaluation
        from research_harness.review_state_evaluation import runtime_scope
        self.case.post()
        snapshot = self.case.store.snapshot()
        records = snapshot['records']
        assignment = records['review_assignment'][self.case.assignment['id']]
        evaluation = Evaluation(records, self.case.artifacts)
        actual = problem_delivery._read_review_closure
        with runtime_scope(records, evaluation):
            scope = evaluation.find_root()._runtime_scope[0]
            scope['review_closure_roots'] = {}
            with patch.object(problem_delivery, '_read_review_closure', wraps=actual) as walks:
                for _ in range(2):
                    problem_delivery.find_review_post(records, assignment, evaluation)
                self.assertEqual(walks.call_count, 1)
                changed = dict(assignment, history=[dict(role='user', content='Different retained bytes.')])
                problem_delivery.find_review_post(records, changed, evaluation)
                self.assertEqual(walks.call_count, 2)
                key = (id(records), id(evaluation.store), digest(changed))
                self.assertEqual(set(scope['review_closure_roots'][key]),
                                 {'records', 'artifact_store', 'assignment_digest', 'closure'})
                broken = dict(assignment, context=dict(prior_assignment_id='missing'))
                for _ in range(2):
                    with self.assertRaises(ResearchError):
                        problem_delivery.find_review_post(records, broken, evaluation)
                self.assertEqual(walks.call_count, 4)
            del scope['review_closure_roots']
        with patch.object(problem_delivery, '_read_review_closure', wraps=actual) as walks:
            cli.status_report(self.case.store)
            first = walks.call_count
            cli.status_report(self.case.store)
            self.assertGreater(walks.call_count, first)
        self.assertIsNone(evaluation.find_root()._runtime_scope[0])

    def test_post_projection_runs_inside_the_command_scope(self):
        from research_harness.evaluation import Evaluation
        self.case.post()
        snapshot = self.case.store.snapshot()
        evaluation = Evaluation(snapshot['records'], self.case.artifacts)
        project = problem_delivery._project_authoritative_post
        def scoped_projection(records, statement):
            self.assertIsNotNone(evaluation.find_root()._runtime_scope[0])
            return project(records, statement)
        with patch.object(self.case.store, 'snapshot', return_value=snapshot), \
                patch.object(cli, 'Evaluation', return_value=evaluation), \
                patch.object(problem_delivery, '_project_authoritative_post', side_effect=scoped_projection):
            report = cli.status_report(self.case.store)
        self.assertEqual(report['next']['code'], 'problem_already_posted')
        self.assertIsNone(evaluation.find_root()._runtime_scope[0])

    def test_arbitrary_mutable_mapping_bypasses_command_cache(self):
        from research_harness.evaluation import Evaluation
        from research_harness.review_state_evaluation import runtime_scope
        self.case.post()
        records = dict(self.case.store.snapshot()['records'])
        assignment = records['review_assignment'][self.case.assignment['id']]
        evaluation = Evaluation(records, self.case.artifacts)
        with runtime_scope(records, evaluation):
            scope = evaluation.find_root()._runtime_scope[0]
            scope['review_closure_roots'] = {}
            with patch.object(problem_delivery, '_read_review_closure', wraps=problem_delivery._read_review_closure) as walks:
                for _ in range(2):
                    problem_delivery.find_review_post(records, assignment, evaluation)
                self.assertEqual(walks.call_count, 2)
            self.assertEqual(scope['review_closure_roots'], {})

    def test_posted_reads_do_not_mutate_write_or_launch(self):
        from research_harness import review_worker
        from research_harness.storage import Store
        from research_harness.artifacts import ArtifactStore
        self.case.post()
        before = self.case.store.snapshot()
        with patch.object(Store, 'mutate', side_effect=AssertionError('Inspection cannot mutate.')), \
                patch.object(Store, 'mutate_scoped', side_effect=AssertionError('Inspection cannot mutate.')), \
                patch.object(ArtifactStore, 'put', side_effect=AssertionError('Inspection cannot write artifacts.')), \
                patch.object(protocol.transport, 'send_request', side_effect=AssertionError('Inspection cannot send.')), \
                patch.object(review_worker, 'launch_worker', side_effect=AssertionError('Inspection cannot launch.')):
            for command in ('next', 'status'):
                report = cli.run(cli.build_parser().parse_args([command, '--workspace', str(self.case.root)]))
                self.assertEqual(report['next']['code'], 'problem_already_posted')
                self.assertEqual(report['review_chains'][0]['classification'], 'closed')
                self.assertNotIn('command', report['next'])
                for summarize in (report_views.next_summary, report_views.status_summary):
                    self.assertEqual(summarize(report)['next_hint']['code'], 'problem_already_posted')
        self.assertEqual(self.case.store.snapshot(), before)

    def test_unsettled_invocation_and_stopped_call_keep_distinct_lifecycle(self):
        from research_harness import review_task_execution
        with patch.object(review_task_execution, 'start_call', return_value=None), \
                patch.object(protocol, '_observed', side_effect=KeyboardInterrupt()):
            with self.assertRaises(KeyboardInterrupt):
                self.case.mutate(protocol.invoke_assignment,
                    dict(id='unsettled', assignment_id=self.case.assignment['id']), credential='fixture')
        self.case.post()
        records = self.case.store.snapshot()['records']
        chains = problem_delivery.describe_review_chains(records, self.case.artifacts)
        calls = problem_delivery.describe_posted_calls(records, self.case.artifacts, review_chains=chains)
        self.assertEqual(chains[0]['classification'], 'closed')
        self.assertFalse(calls[0]['closed'])
        self.assertEqual(calls[0]['invocation_id'], 'unsettled')
        self.assertEqual(calls[0]['step']['command'], 'review-attempt')
        self.assertNotIn('reservation_id', calls[0])
        self.assertEqual(calls[0]['message'] if 'message' in calls[0] else calls[0]['reason'],
            'The post closed this review chain, but invocation unsettled is not settled. '
            'Follow the reported settlement step. It makes no new reviewer call.')

    def test_no_post_different_claim_and_cross_phase_history_controls(self):
        records = self.case.store.snapshot()['records']
        assignment = records['review_assignment'][self.case.assignment['id']]
        self.assertIsNone(problem_delivery.find_review_post(records, dict(assignment, context=[]), self.case.artifacts))
        self.case.post()
        records = self.case.store.snapshot()['records']
        packet = json.loads(self.case.artifacts.read(assignment['context']['native_packet']))
        packet['subject']['statement'] = 'Every independent synthetic construction has an odd witness.'
        packet['subject_digest'] = digest(packet['subject'])
        packet['claim_digest'] = problem_claims.compute_statement_digest(packet['subject'])
        independent = copy.deepcopy(assignment)
        independent['context']['native_packet'] = self.case.artifacts.put(json.dumps(packet).encode(), 'application/json')
        records['review_assignment'][independent['id']] = independent
        self.assertEqual(problem_delivery.describe_review_chains(records, self.case.artifacts)[0]['classification'], 'independent')
        report = problem_delivery.assess_post(records, self.case.artifacts)
        self.assertEqual(report['next']['code'], 'problem_already_posted')
        self.assertIn(independent['id'], {row.get('assignment_id') for row in report['obligations']
                                        if row['code'] == 'review_output_pending'})
        legacy = dict(id='legacy', role='result', dossier_id=None, context={}, subject=None, recorded_revision=2,
                      history_assignment_id='evidence')
        evidence = dict(id='evidence', role='bar', dossier_id=None, context={}, subject=None, recorded_revision=1)
        records['review_assignment'].update(legacy=legacy, evidence=evidence)
        records._creation_revisions.update({('review_assignment', 'legacy'): 2,
                                            ('review_assignment', 'evidence'): 1})
        closure = problem_delivery._read_review_closure(records, legacy, self.case.artifacts)
        self.assertEqual(closure['root_id'], 'legacy')
        self.assertEqual(closure['member_ids'], ['legacy'])
        self.assertFalse(closure['edges'][0]['closure'])

    def test_recovery_marker_without_section_five_validator_is_explicit_failure(self):
        self.case.post()
        records = self.case.store.snapshot()['records']
        assignment = records['review_assignment'][self.case.assignment['id']]
        assignment['context']['output_refusal'] = dict(assignment_id='missing',
            recovery_protocol='exactory-review-output-refusal-recovery-v1')
        from research_harness import review_refusal_replacement as replacement
        with patch.object(replacement, 'validate_administrative_recovery_edge', None):
            with self.assertRaises(ResearchError) as caught:
                problem_delivery.find_review_post(records, assignment, self.case.artifacts)
            self.assertEqual(caught.exception.code, 'review_recovery_validator_unavailable')
        with self.assertRaises(ResearchError) as caught:
            problem_delivery.find_review_post(records, assignment, self.case.artifacts)
        self.assertEqual(caught.exception.code, 'review_refusal_recovery_invalid')

    def test_settled_stop_keeps_its_lifecycle_state_after_post(self):
        from research_harness import review_stop
        with patch.object(protocol.transport, 'send_request', side_effect=OSError('A synthetic failed call.')):
            self.case.mutate(protocol.invoke_assignment,
                dict(id='stopped', assignment_id=self.case.assignment['id']), credential='fixture')
        self.case.mutate(review_stop.stop_review, dict(id='stop', action='stop', mode='now',
            assignment_id=self.case.assignment['id'], reason='The owner stopped this synthetic call.'))
        self.case.post()
        records = self.case.store.snapshot()['records']
        before = digest(records)
        calls = problem_delivery.describe_posted_calls(records, self.case.artifacts)
        self.assertEqual(len(calls), 1)
        self.assertTrue(calls[0]['closed'])
        self.assertEqual(calls[0]['state'], 'settled')
        self.assertEqual(calls[0]['code'], 'review_call_closed')
        self.assertNotIn('step', calls[0])
        self.assertEqual(digest(records), before)


class HistoricalRepairAndSummaryTests(unittest.TestCase):
    def test_historical_context_repair_allows_its_authenticated_new_reviewer(self):
        import test_research_context_repair_integration as fixtures
        case = fixtures.ContextRepairIntegrationTests()
        self.addCleanup(case.doCleanups)
        case.setUp()
        repair = case.prepare_repair()
        records = case.store.snapshot()['records']
        closure = problem_delivery._read_review_closure(records, repair, case.artifacts)
        self.assertEqual(closure['root_id'], 'assignment-bar-a')
        self.assertEqual(closure['position_ids'][repair['id']], 'assignment-bar-a')

    def test_oversized_summary_does_not_mutate_detailed_optional_projections(self):
        import test_research_report_views as fixtures
        for summarize in (report_views.next_summary, report_views.status_summary):
            report = fixtures.report_fixture()
            report.update(runtime=dict(version='あ' * 30000), resources=dict(description='x' * 30000),
                          evaluation=dict(note='x' * 30000), round=dict(note='x' * 30000))
            before = copy.deepcopy(report)
            summarize(report)
            self.assertEqual(report, before)

    def test_unrelated_malformed_context_does_not_invalidate_healthy_legacy_peer(self):
        healthy = dict(id='healthy', role='bar', dossier_id=None, subject=None, context={},
                       slot_id='own-slot', recorded_revision=1)
        broken = dict(id='broken', role='result', dossier_id=None, subject=None, context=[],
                      slot_id='other-slot', recorded_revision=2)
        for role, slot in (('result', 'other-slot'), ('bar', 'own-slot')):
            with self.subTest(role=role, slot=slot):
                broken.update(role=role, slot_id=slot)
                records = dict(review_assignment=dict(healthy=healthy, broken=broken))
                closure = problem_delivery._read_review_closure(records, healthy, None)
                self.assertEqual(closure['member_ids'], ['healthy'])

    def test_staged_upgrade_requires_its_recorded_epoch(self):
        parent = dict(id='parent', role='result', dossier_id=None, subject=None, context={},
            reviewer_id='reviewer', author_id='author', route_id='route', recorded_revision=1)
        upgrade = dict(parent, id='upgrade', recorded_revision=3,
            context=dict(staged_upgrade=dict(assignment_id='parent')),
            staged_review=dict(kind='controller', epoch_id='missing'))
        records = dict(review_assignment=dict(parent=parent, upgrade=upgrade))
        with self.assertRaises(ResearchError):
            problem_delivery._read_review_closure(records, upgrade, None)

    def test_session_refresh_requires_retained_origin_packet(self):
        parent = dict(id='parent', role='bar', dossier_id=None, subject=None, context={}, slot_id='parent',
            reviewer_id='reviewer', author_id='author', route_id='route', recorded_revision=1)
        refresh = dict(parent, id='refresh', recorded_revision=3,
            context=dict(session_refresh=dict(assignment_id='parent')))
        records = dict(review_assignment=dict(parent=parent, refresh=refresh))
        with self.assertRaises(ResearchError):
            problem_delivery._read_review_closure(records, refresh, None)

    def test_authenticated_session_refresh_retains_its_original_slot(self):
        import test_review_session_v4_refresh as fixtures
        fixture = fixtures.SessionRefreshTests()
        self.addCleanup(fixture.doCleanups)
        fixture.setUp()
        final = fixture.record_bar()
        fixture.add_area()
        refresh = fixture.assign_refresh(final)
        records = fixture.case.read_records()
        closure = problem_delivery._read_review_closure(records, refresh, fixture.case.artifacts)
        self.assertIn(final['id'], closure['member_ids'])
        self.assertEqual(closure['position_ids'][refresh['id']], closure['position_ids'][final['id']])

    def test_summary_trims_chain_then_failure_in_each_round(self):
        report = dict(revision=1, review_chains=[dict(assignment_id='chain-' + str(number), classification='closed',
            post_id='post', problem_id='public') for number in range(2)], review_context_failures=[
            dict(assignment_id='chain-' + str(number), code='bad_context', message='A retained binding failed.',
                 details=dict(component='closure', offending_assignment_id='ancestor', binding='context')) for number in range(2)])
        initial = report_views._summarize_review_context(report, limit=2)
        expected = copy.deepcopy(initial)
        for name in ('review_chains', 'review_context_failures'):
            expected[name]['examples'].pop()
            expected[name]['omitted'] = 1
        result = report_views._bound_navigation_summary(initial, limit=report_views._summary_size(expected))
        self.assertEqual(result, expected)


class ReviewFindingRegressions(unittest.TestCase):
    def records(self, count=2):
        from research_harness.storage import _PostCreationSnapshot
        assignments = {}
        revisions = {('problem_post', 'post'): 3}
        for index in range(count):
            identifier = 'a%03d' % index
            assignments[identifier] = dict(id=identifier, role='bar', dossier_id=None,
                subject=None, context={}, recorded_revision=2 * index + 1,
                reviewer_id='reviewer', author_id='author', route_id='route')
            if index:
                assignments[identifier]['history_assignment_id'] = 'a%03d' % (index - 1)
            revisions['review_assignment', identifier] = 2 * index + 1
        return _PostCreationSnapshot(dict(
            workspace=dict(problem=dict(orchestration='problem_creation')),
            review_assignment=assignments,
            problem_post=dict(post=dict(id='post', problem_id='public', statement_digest='claim',
                                       recorded_revision=3))),
            creation_revisions=revisions, revision=max(5, 2 * count))

    def test_same_phase_history_cannot_close_or_suppress_across_explicit_slots(self):
        records = self.records()
        root, head = records['review_assignment'].values()
        root['slot_id'], head['slot_id'] = 'slot-old', 'slot-new'
        head['recorded_revision'] = 5
        records._creation_revisions['review_assignment', head['id']] = 5
        with self.assertRaises(ResearchError) as caught:
            problem_delivery.find_review_post(records, head)
        self.assertEqual(caught.exception.code, 'invalid_review_context')
        self.assertEqual(caught.exception.details['rule'], 'position_slot')
        failures = []
        heads = problem_delivery.describe_review_chains(records, None, context_failures=failures)
        self.assertEqual({row['assignment_id']: row['classification'] for row in heads},
                         {'a000': 'closed', 'a001': 'invalid'})

    def test_omitted_middle_slot_does_not_hide_a_conflicting_retained_history_slot(self):
        records = self.records(3)
        root, middle, head = records['review_assignment'].values()
        root['slot_id'] = 'slot-old'
        head['slot_id'] = middle['id']
        with self.assertRaises(ResearchError) as caught:
            problem_delivery.find_review_post(records, head)
        self.assertEqual(caught.exception.details['rule'], 'position_slot')
        head['slot_id'] = 'slot-old'
        self.assertEqual(problem_delivery.find_review_post(records, head)['id'], 'post')

    def test_history_requires_authenticated_ancestor_creation_revision(self):
        records = self.records()
        del records._creation_revisions['review_assignment', 'a000']
        with self.assertRaises(ResearchError) as caught:
            problem_delivery._read_review_closure(records, records['review_assignment']['a001'], None)
        self.assertEqual(caught.exception.code, 'invalid_review_context')
        self.assertEqual(caught.exception.details['rule'], 'creation_revision')
        self.assertEqual(caught.exception.details['offending_assignment_id'], 'a000')

    def test_recovery_fields_without_protocol_never_use_ordinary_refusal_validation(self):
        from research_harness import review_refusal_replacement as replacement
        records = self.records()
        head = records['review_assignment']['a001']
        for field in ('malformed_assignment_id', 'scientific_predecessor_id', 'stop_id',
                      'replacement_ordinal', 'unexpected_recovery_proof'):
            for hook in (None, lambda *args: None):
                with self.subTest(field=field, hook=hook is not None):
                    head['context'] = dict(output_refusal=dict(assignment_id='a000', **{field: 'a000'}))
                    with patch.object(replacement, 'validate_administrative_recovery_edge', hook, create=True), \
                            self.assertRaises(ResearchError) as caught:
                        problem_delivery._read_closure_recovery(records, None, head)
                    self.assertIn(caught.exception.code,
                                  ('invalid_review_context', 'review_recovery_validator_unavailable'))
                    self.assertEqual(caught.exception.details['rule'], 'recovery_origin')

    def test_prefix_selection_edge_inspections_scale_quadratically(self):
        from research_harness.evaluation import Evaluation
        from research_harness.review_state_evaluation import runtime_scope
        counts = []
        original = problem_delivery._closure_edge
        for size in (20, 40, 80):
            inspected = [0]
            class CountedEdge(dict):
                def __getitem__(self, key):
                    if key == 'child_id':
                        inspected[0] += 1
                    return super().__getitem__(key)
            def edge(*args, **kwargs):
                return CountedEdge(original(*args, **kwargs))
            records = self.records(size)
            evaluation = Evaluation(records, object())
            with runtime_scope(records, evaluation):
                scope = evaluation.find_root()._runtime_scope[0]
                scope['review_closure_roots'] = {}
                with patch.object(problem_delivery, '_closure_edge', side_effect=edge):
                    heads = problem_delivery._select_review_chain_heads(records, evaluation)
                    before = inspected[0]
                    self.assertEqual(problem_delivery._select_review_chain_heads(records, evaluation), heads)
                    # The second selection may read cached edges, but must not rebuild membership.
                    self.assertEqual(inspected[0], before)
                del scope['review_closure_roots']
            self.assertEqual(heads, ['a%03d' % (size - 1)])
            counts.append(inspected[0])
        print('closure edge inspections (20/40/80): %s' % counts)
        for size, count in zip((20, 40, 80), counts):
            self.assertLessEqual(count, 4 * size * size)
        for previous, current in zip(counts, counts[1:]):
            self.assertLess(current, 5 * previous)

    def test_staged_task_reuses_an_already_cached_controller_walk(self):
        from research_harness.evaluation import Evaluation
        from research_harness.review_state_evaluation import runtime_scope
        records = self.records()
        controller = records['review_assignment']['a000']
        controller['staged_review'] = dict(kind='controller')
        task = records['review_assignment']['a001']
        task.pop('history_assignment_id')
        task['staged_review'] = dict(kind='task', controller_assignment_id='a000')
        evaluation = Evaluation(records, object())
        actual = problem_delivery._read_review_closure
        with runtime_scope(records, evaluation):
            scope = evaluation.find_root()._runtime_scope[0]
            scope['review_closure_roots'] = {}
            with patch.object(problem_delivery, '_read_review_closure', wraps=actual) as walks:
                problem_delivery._read_scoped_review_closure(records, controller, evaluation)
                closure = problem_delivery._read_scoped_review_closure(records, task, evaluation)
            self.assertEqual(closure['root_id'], 'a000')
            self.assertEqual(closure['member_ids'], ['a000', 'a001'])
            self.assertEqual([call.args[1]['id'] for call in walks.call_args_list], ['a000', 'a001'])
            del scope['review_closure_roots']


class PostedRecoveryRegressions(unittest.TestCase):
    setUp = PostedProjectionTests.setUp

    def test_error_escaping_status_build_retains_post_and_original_snapshot(self):
        self.case.post()
        snapshot = self.case.store.snapshot()
        before = digest(snapshot)
        actual = problem_delivery.assess_post
        seen = []
        def assess(records, *args, **kwargs):
            seen.append(records)
            return actual(records, *args, **kwargs)
        with patch.object(self.case.store, 'snapshot', return_value=snapshot), \
                patch.object(cli, '_build_status_report', side_effect=ResearchError(
                    'escaped_status_failure', 'The status builder failed.')), \
                patch.object(problem_delivery, 'assess_post', side_effect=assess):
            report = cli.status_report(self.case.store)
        self.assertEqual(report['post']['id'], 'post')
        self.assertEqual(report['milestone'], 'post')
        self.assertEqual(report['next']['code'], 'problem_already_posted')
        self.assertFalse(report['ready'])
        self.assertTrue(seen)
        self.assertTrue(all(records is snapshot['records'] for records in seen))
        self.assertEqual(digest(snapshot), before)

    def test_runtime_exit_failure_preserves_completed_projections(self):
        from research_harness import review_state_evaluation
        self.case.post()
        actual = review_state_evaluation.runtime_scope
        @contextmanager
        def failing_exit(*args, **kwargs):
            with actual(*args, **kwargs) as evaluation:
                yield evaluation
            raise ResearchError('scope_exit_failure', 'The runtime scope failed on exit.')
        with patch.object(review_state_evaluation, 'runtime_scope', failing_exit), \
                patch.object(cli, 'describe_search', return_value=dict(retained='completed projection')):
            report = cli.status_report(self.case.store)
        self.assertEqual(report['post']['id'], 'post')
        self.assertEqual(report['next']['code'], 'problem_already_posted')
        self.assertEqual(report['search'], dict(retained='completed projection'))
        self.assertTrue(any(row['code'] == 'scope_exit_failure' for row in report['review_context_failures']))

    def test_shared_failure_collector_keeps_both_assessments_failed(self):
        self.case.post()
        records = self.case.store.snapshot()['records']
        failures = []
        with patch.object(protocol, 'assignment_state', side_effect=ResearchError(
                'bad_assignment', 'The assignment state cannot be read.')):
            reports = [problem_delivery.assess_post(records, self.case.artifacts, context_failures=failures)
                       for _ in range(2)]
        for report in reports:
            components = {row['component']: row['state'] for row in report['assessment_components']}
            self.assertEqual(components['reviews.outcomes'], 'failed')
            self.assertEqual(components['sources.requests'], 'failed')
        self.assertEqual(sum(row['details']['component'] == 'reviews.outcomes' for row in failures), 1)

    def test_partial_outcome_collection_cannot_establish_slot_coverage(self):
        self.case.post()
        records = self.case.store.snapshot()['records']
        records['review_epoch'] = {'unread': {}}
        actual = problem_delivery.collect_review_outcomes
        def partial(*args, **kwargs):
            rows = actual(*args, **kwargs)
            problem_delivery._record_review_context_failure(kwargs['context_failures'],
                ResearchError('bad_peer', 'Another slot could not be read.'), 'missing', component='reviews.outcomes')
            return rows
        with patch.object(problem_delivery, 'collect_review_outcomes', side_effect=partial):
            report = cli._review_status(records, self.case.artifacts, context_failures=[])
        self.assertNotIn('slot_outcomes', report)


class NativeCapacityMarkerRegressions(unittest.TestCase):
    setUp = PostedNativeClosureTests.setUp
    build_chain = PostedNativeClosureTests.build_chain

    def test_native_capacity_marker_pair_is_complete_and_resolves_predecessors(self):
        self.build_chain()
        original = self.case.store.snapshot()['records']
        for capacity, reading in ((None, 'missing'), ('missing', None), ('root', 'missing'),
                                  ('missing', 'root'), ('missing', 'missing')):
            with self.subTest(capacity=capacity, reading=reading):
                records = copy.deepcopy(original)
                head = records['review_assignment']['head']
                if capacity is not None:
                    head['capacity_replacement_of'] = capacity
                if reading is not None:
                    head['context']['reading_replacement'] = reading
                with self.assertRaises(ResearchError) as caught:
                    problem_delivery.find_review_post(records, head, self.case.artifacts)
                self.assertEqual(caught.exception.code, 'invalid_review_context')
                self.assertIn(caught.exception.details['rule'], ('binding_shape', 'missing_predecessor'))


class LegacyCreationLookupRegressions(unittest.TestCase):
    def build_legacy_snapshot(self):
        import test_research_problem_claims as fixtures
        case = fixtures.ProblemCase()
        self.addCleanup(case.doCleanups)
        case.setUp()
        case.initialize_problem()
        root_revision = case.store.revision + 1
        parent = dict(id='parent', role='bar', dossier_id=None, context={}, subject=None,
                      recorded_revision=root_revision)
        case.put('review_assignment', 'parent', parent)
        head = dict(parent, id='head', history_assignment_id='parent',
                    recorded_revision=case.store.revision + 1)
        case.put('review_assignment', 'head', head)
        records = case.store.snapshot()['records']
        return case, records, head

    def test_legacy_snapshot_uses_verified_event_creation_instead_of_current_revision(self):
        case, records, head = self.build_legacy_snapshot()
        self.assertIsNone(records.read_creation_revision('review_assignment', 'parent'))
        closure = problem_delivery._read_review_closure(records, head, case.artifacts)
        self.assertEqual(closure['root_id'], 'parent')
        forged = copy.deepcopy(records)
        forged['review_assignment']['parent']['recorded_revision'] += 1
        with self.assertRaises(ResearchError) as caught:
            problem_delivery._read_review_closure(forged, head, case.artifacts)
        self.assertEqual(caught.exception.details['rule'], 'creation_revision')
        missing = copy.deepcopy(records)
        missing['review_assignment']['absent'] = dict(records['review_assignment']['parent'], id='absent')
        missing['review_assignment']['head']['history_assignment_id'] = 'absent'
        with self.assertRaises(ResearchError) as caught:
            problem_delivery._read_review_closure(missing, missing['review_assignment']['head'], case.artifacts)
        self.assertEqual(caught.exception.details['rule'], 'creation_revision')


    def test_legacy_chronology_does_not_insert_nonclosures_in_the_closure_cache(self):
        from research_harness.evaluation import Evaluation
        from research_harness.review_state_evaluation import runtime_scope
        case, records, head = self.build_legacy_snapshot()
        evaluation = Evaluation(records, case.artifacts)
        with runtime_scope(records, evaluation):
            scope = evaluation.find_root()._runtime_scope[0]
            scope['review_closure_roots'] = {}
            revisions = problem_delivery._read_legacy_closure_creation_revisions(records, evaluation)
            self.assertEqual(revisions['head'], head['recorded_revision'])
            self.assertEqual(scope['review_closure_roots'], {})
            del scope['review_closure_roots']
