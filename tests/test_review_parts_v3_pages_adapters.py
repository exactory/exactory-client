"""Focused selections of the original test_review_parts_v3_pages tests."""
from __future__ import annotations

import test_review_parts_v3_pages as fixtures
from test_review_parts_v3_pages import (
    ResearchError,
    build_native_acceptance_case,
    composition,
    continuation,
    copy,
    decisions,
    legacy,
    make_turn_output,
    patch,
    protocol,
    set_up_parts_v2_fixture,
)


class AdapterPageTests(fixtures.AdapterPageTests):
    def test_adjudicator_page_citing_a_record_without_its_digest_is_refused_at_the_page(self):
        """S-F1 of the review of the merged tree of 0.93.0, for the problem adjudicator adapter. The composed check
        reads /evidence in the grammar that requires the digest of a record reference; the page check admitted a
        reference without it, and the closing was refused. Such a page is refused at its own place, and the
        replacement of the page is accepted."""
        from test_review_parts_adjudication_journey import AdjudicationPartsCase
        from research_harness import review_transport as transport
        case = AdjudicationPartsCase()
        case.output_tokens = 128000
        self.addCleanup(case.doCleanups)
        case.setUp()
        case.oversized(count=2, paragraphs=800)
        self.pin_read_profile()
        with patch.object(transport, 'CODEX_INPUT_LIMIT_CHARS', 1300000):
            page, output = self.reach_adapter_page(case.assign(), case.packet, lambda assignment: case.final_output(),
                                                   case.invoke, case.assign, case.case.artifacts)
            field = next(path for path in output['targets'][0]['fields'] if path.endswith('/evidence'))
            output['targets'][0]['fields'][field][0].pop('digest')
            refusal = case.invoke(page, output)['output_refusal']
            self.assertEqual((refusal['code'], refusal['check']), ('invalid_strategy', 'evidence.shape'), refusal)
            self.assertEqual(refusal['details']['path'], '/targets/0/fields/' + composition._escape_field(field))
            replacement = self.replace_refused_page(case.case.read_records, case.case.artifacts, page,
                                                    case.case.mutate)
            receipt = case.invoke(replacement, self.answer_page(replacement, case.packet,
                                                                lambda assignment: case.final_output(),
                                                                case.case.artifacts))
        self.assertNotIn('output_refusal', receipt, receipt.get('output_refusal'))

    def test_adjudicator_page_citing_an_undelivered_record_is_refused_at_the_page(self):
        """S-F1 of the review of the merged tree of 0.93.0, for the problem adjudicator adapter. A page whose evidence
        cites a record that no packet of the adjudicator carried is refused at its own place, and the
        replacement of the page is accepted."""
        from test_review_parts_adjudication_journey import AdjudicationPartsCase
        from research_harness import review_transport as transport
        case = AdjudicationPartsCase()
        case.output_tokens = 128000
        self.addCleanup(case.doCleanups)
        case.setUp()
        case.oversized(count=2, paragraphs=800)
        self.pin_read_profile()
        with patch.object(transport, 'CODEX_INPUT_LIMIT_CHARS', 1300000):
            page, output = self.reach_adapter_page(case.assign(), case.packet, lambda assignment: case.final_output(),
                                                   case.invoke, case.assign, case.case.artifacts)
            field = next(path for path in output['targets'][0]['fields'] if path.endswith('/evidence'))
            output['targets'][0]['fields'][field].append(
                dict(output['targets'][0]['fields'][field][0], id='unsent-statement'))
            refusal = case.invoke(page, output)['output_refusal']
            self.assertEqual((refusal['code'], refusal['check']),
                             ('review_evidence_undelivered', 'adjudication.evidence_delivery'), refusal)
            self.assertEqual(refusal['details']['path'], '/targets/0/fields/' + composition._escape_field(field))
            replacement = self.replace_refused_page(case.case.read_records, case.case.artifacts, page,
                                                    case.case.mutate)
            receipt = case.invoke(replacement, self.answer_page(replacement, case.packet,
                                                                lambda assignment: case.final_output(),
                                                                case.case.artifacts))
        self.assertNotIn('output_refusal', receipt, receipt.get('output_refusal'))

    def test_adjudicator_pages_record_the_disposition(self):
        from test_review_parts_adjudication_journey import AdjudicationPartsCase
        from research_harness import review_transport as transport
        case = AdjudicationPartsCase()
        case.output_tokens = 128000
        self.addCleanup(case.doCleanups)
        case.setUp()
        case.oversized(count=2, paragraphs=800)
        self.pin_read_profile()
        with patch.object(transport, 'CODEX_INPUT_LIMIT_CHARS', 1300000):
            final, output, record = self.drive(case, case.assign(), case.packet,
                lambda assignment: case.final_output(), case.assign, case.invoke,
                case.case.read_records, case.case.artifacts)
        action = continuation.plan_next(case.case.read_records(), case.case.artifacts, final['id'])
        self.assertEqual((action['state'], action['command']), ('record', 'review-adjudication'), action)
        saved = case.case.mutate(protocol.record_adjudication, action['payload'])['result']
        self.assertEqual(saved['composite']['id'], record['id'])
        self.assertEqual(continuation.plan_next(case.case.read_records(), case.case.artifacts, final['id'])['state'],
                         'done')

    def test_context_repair_pages_record_the_reassessment(self):
        from test_review_parts_repair_journey import ResultRepairJourneyTests
        from research_harness import review_transport as transport
        case = ResultRepairJourneyTests()
        case.output_tokens = 128000
        self.addCleanup(case.doCleanups)
        case.setUp()
        case.oversized(count=1, characters=4000, limit=1300000)
        self.pin_read_profile()
        predecessor = case.assign()
        case.invoke(predecessor, make_turn_output(case.packet(predecessor)))
        binding = case.contaminate(predecessor)
        repaired = case.repair_assignment(predecessor, binding)
        def output(assignment):
            result = case.final_output()
            result['reassessment'] = dict(assignment_id=predecessor['id'], findings=[])
            return result
        with patch.object(transport, 'CODEX_INPUT_LIMIT_CHARS', 1300000):
            final, answer, record = self.drive(case, repaired, case.packet, output,
                lambda identifier, prior: case.continue_repair(case.case.read_records()['review_assignment'][prior], identifier),
                case.invoke, case.case.read_records, case.case.artifacts)
        saved = case.case.mutate(decisions.record_value_review, dict(answer,
            id='paged-repair', dossier_id=None, assignment_id=final['id']))['result']
        self.assertEqual(saved['composite']['id'], record['id'])

    def test_native_command_pages_record_an_acceptance_with_composite_binding(self):
        case = build_native_acceptance_case(self, 'parts_pages_native_command')
        self.pin_read_profile()
        def answer(assignment):
            result = copy.deepcopy(case.review)
            result['schema_version'] = 2
            logical = legacy.read_logical_packet(case.artifacts, case.read_turn(assignment['id'])[legacy.KEY])
            result['findings']['openness'] = dict(outcome='unresolved', statement_digest=result['claim_digest'],
                searched_at='2026-11-16', coverage='The exported originals.', reason='The recorded finding stays unresolved.',
                evidence=[logical['native']['evidence'][0]['digest']])
            return result
        from research_harness import review_transport as transport
        with patch.object(transport, 'CODEX_INPUT_LIMIT_CHARS', 1300000):
            final, output, record = self.drive(case, case.assign_turn('turn-1'),
                lambda assignment: case.read_turn(assignment['id']), answer, case.assign_turn,
                lambda assignment, output: case.invoke(assignment['id'], output),
                lambda: case.store.snapshot()['records'], case.artifacts)
        case.review = output
        case.check_review()
        case.accept_result()
        acceptance = case.controller.status(full_audit=True)['acceptances']['acceptance-000001']
        self.assertEqual(acceptance['composite']['id'], record['id'])
        case.controller.command('deliver-attempt', {}, case.controller.status()['revision'], 'deliver-paged-review')
        from research_harness.record_check import check_acceptance_reviews
        records = case.store.snapshot()['records']
        links = check_acceptance_reviews(records, case.artifacts)
        self.assertEqual(next(iter(links.values()))['composite']['id'], record['id'])
        identifier, link = next(iter(records['native_acceptance_review'].items()))
        link['review']['composite']['digest'] = '0' * 64
        with self.assertRaises(ResearchError) as caught:
            check_acceptance_reviews(records, case.artifacts)
        self.assertEqual(caught.exception.code, 'record_acceptance_review_changed')
        self.assertEqual(caught.exception.details, dict(link_id=identifier, acceptance_id=link['acceptance_id']))

    def test_native_pages_authenticate_the_final_assignment(self):
        from test_review_parts_native import NativePartsTests
        from codex_route_fixtures import invoke_codex
        from research_harness.review_parts_native import find_final_assignment
        case = set_up_parts_v2_fixture(self, NativePartsTests())
        self.pin_read_profile()
        def output(assignment):
            return case.final_output([row['digest'] for row in case.native['evidence']])
        final, answer, record = self.drive(case, case.assign(), case.read_packet, output,
            case.assign, lambda assignment, answer: invoke_codex(case, assignment['id'], answer),
            lambda: case.store.snapshot()['records'], case.artifacts)
        self.assertEqual(find_final_assignment(case.store.snapshot()['records'], case.artifacts, 'first')['id'], final['id'])

    def test_readiness_pages_record_the_support_review(self):
        from test_review_parts_study import ReadinessPartsTests
        from research_harness import development, review_transport as transport
        case = set_up_parts_v2_fixture(self, ReadinessPartsTests())
        self.pin_read_profile()
        def answer(assignment):
            output = case.final_output(assignment)
            self.assertLessEqual(len(case.references), len(output['support']['checks']))
            for index, check in enumerate(output['support']['checks']):
                check['evidence'] = [case.references[index % len(case.references)]]
            return output
        with patch.object(transport, 'CODEX_INPUT_LIMIT_CHARS', 1300000):
            final, output, record = self.drive(case, case.assign(), case.packet,
                answer,
                case.assign, case.invoke, case.records, case.case.artifacts)
        case.case.mutate(development.record_readiness_review, output['support'])
        self.assertEqual(case.records()['readiness_review'][output['support']['id']]['payload'], output['support'])

    def test_verification_page_citing_an_undelivered_source_is_refused_at_the_page(self):
        """S-F1 of the review of the merged tree of 0.93.0, for the verification adapter. The rule that a verification
        cites only source content that its series delivered reads the records, so it ran only on the composed answer.
        A page whose evidence cites stored bytes that no turn delivered is refused at its own place, and the
        replacement of the page is accepted."""
        from test_review_parts_study import VerificationPartsTests
        from research_harness import review_transport as transport
        case = set_up_parts_v2_fixture(self, VerificationPartsTests())
        self.pin_read_profile()
        quote = 'An unrequested note.'
        unsent = case.case.artifacts.put(quote.encode('utf-8'), 'text/plain; charset=utf-8')
        def answer(assignment):
            output = case.final_output(assignment)
            for check in output['checks']:
                check['evidence'] = [case.case.linked]
            return output
        with patch.object(transport, 'CODEX_INPUT_LIMIT_CHARS', 1300000):
            page, output = self.reach_adapter_page(case.assign(), case.packet, answer, case.invoke, case.assign,
                                                   case.case.artifacts)
            field = next(path for path in output['targets'][0]['fields'] if path.endswith('/evidence'))
            output['targets'][0]['fields'][field].append(dict(case.case.linked, artifact=unsent,
                locator=dict(kind='text', start=0, end=len(quote), quote=quote)))
            refusal = case.invoke(page, output)['output_refusal']
            self.assertEqual((refusal['code'], refusal['check']), ('review_evidence_undelivered', 'verification.parts'),
                             refusal)
            self.assertEqual(refusal['details']['path'], '/targets/0/fields/' + composition._escape_field(field))
            replacement = self.replace_refused_page(case.records, case.case.artifacts, page, case.case.mutate)
            receipt = case.invoke(replacement, self.answer_page(replacement, case.packet, answer, case.case.artifacts))
        self.assertNotIn('output_refusal', receipt, receipt.get('output_refusal'))

    def test_verification_pages_bind_the_verdict(self):
        from test_review_parts_study import VerificationPartsTests
        from research_harness import verification, review_transport as transport
        case = set_up_parts_v2_fixture(self, VerificationPartsTests())
        self.pin_read_profile()
        def answer(assignment):
            output = case.final_output(assignment)
            for check in output['checks']:
                check['evidence'] = [case.case.linked]
            return output
        with patch.object(transport, 'CODEX_INPUT_LIMIT_CHARS', 1300000):
            final, output, record = self.drive(case, case.assign(), case.packet, answer,
                case.assign, case.invoke, case.records, case.case.artifacts)
        payload = case.case.build_bind_payload(case.task['digest'], output['verdict'], observed=False)
        payload['assessment'].update(assignment_id=final['id'], checks=output['checks'])
        saved = case.case.mutate(verification.bind_verdict, payload)['result']
        self.assertEqual(saved['assessment']['assignment_id'], final['id'])
