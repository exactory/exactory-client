"""Refused scientific grounds remain descriptive evidence beside accepted findings."""

import copy
import json
import unittest
from unittest.mock import patch

from openness_named_gap_fixtures import bind_fixture_basis, build_fixed_answer, build_ground, fixture_case
from research_harness import problem_openness, review_protocol


class RefusedAnswersTests(unittest.TestCase):
    def make_case(self):
        case = fixture_case('unsearched-term', 'v7')
        self.addCleanup(case.doCleanups)
        current, packet = case.finish_reading(case.export())
        return case, current, packet

    def test_accepted_replacement_projects_refused_grounds_and_detects_staleness(self):
        from research_harness.review_continuation import plan_next
        case, current, packet = self.make_case()
        ground = build_ground(bind_fixture_basis(case, packet))
        refused = dict(ground, basis=[dict(ground['basis'][0], purpose='Not a quotation key.')])
        response = case.invoke(current, build_fixed_answer(packet, ground=refused))
        self.assertIn('output_refusal', response)
        action = plan_next(case.store.snapshot()['records'], case.artifacts, current)
        payload = dict(action['payload'], id='accepted-replacement')
        case.mutate(review_protocol.record_assignment, payload)
        replacement = case.read_packet('accepted-replacement')
        self.assertNotIn('output_refusal', case.invoke('accepted-replacement', build_fixed_answer(replacement)))
        record = case.mutate(case.load_problem_module().record_openness, dict(assignment_id='accepted-replacement'))['result']
        rows = record.get('refused_answers')
        self.assertIsInstance(rows, list)
        self.assertEqual(len(rows), 1)
        row = rows[0]
        self.assertEqual(set(row), {'assignment_id', 'attempt_id', 'output', 'code', 'rule', 'path', 'outcome', 'grounds'})
        self.assertEqual((row['assignment_id'], row['attempt_id'], row['outcome']), (current, 'attempt-' + current, 'unresolved'))
        self.assertEqual(row['grounds'], [refused])
        self.assertEqual(record['grounds'], [])
        records = case.store.snapshot()['records']
        self.assertEqual(row['output'], records['review_attempt']['attempt-' + current]['output'])
        self.assertFalse(any(item['code'] == 'problem_openness_stale' for item in problem_openness.assess_openness(records, case.artifacts)))
        from research_harness.problem_evidence import describe_evidence
        projection = describe_evidence(records, case.artifacts)
        projected = projection['openness']['refused_answers'][0]
        self.assertNotIn('output', projected)
        self.assertEqual(projected['grounds'], [refused])
        from research_harness.cli import status_report
        report = status_report(case.store)
        self.assertTrue(any(row.get('code') == 'openness_refused_answers' for row in report['advisories']))
        changed = copy.deepcopy(records)
        changed['problem_openness'][record['id']]['refused_answers'][0]['grounds'] = []
        self.assertTrue(any(item['code'] == 'problem_openness_stale' for item in problem_openness.assess_openness(changed, case.artifacts)))
        legacy = copy.deepcopy(records)
        legacy['problem_openness'][record['id']].pop('refused_answers')
        self.assertFalse(any(item['code'] == 'problem_openness_stale' for item in problem_openness.assess_openness(legacy, case.artifacts)))

    def test_direct_accepted_answer_has_an_empty_trace(self):
        case, current, packet = self.make_case()
        case.invoke(current, build_fixed_answer(packet))
        record = case.mutate(case.load_problem_module().record_openness, dict(assignment_id=current))['result']
        self.assertEqual(record.get('refused_answers'), [])

    def test_own_earlier_attempt_is_retained_and_unrelated_reading_refusal_is_excluded(self):
        case = fixture_case('unsearched-term', 'v7')
        self.addCleanup(case.doCleanups)
        native = case.export()
        current = 'turn-1'
        case.assign(current, native)
        packet = case.read_packet(current)
        self.assertIn('reading_turn', packet)
        self.assertIn('output_refusal', case.invoke(current, {}, attempt='reading-refused'))
        self.assertNotIn('output_refusal', case.invoke(current, case.build_reading_response(packet), attempt='reading-accepted'))
        for number in range(20):
            following = 'reading-next-%d' % number
            case.assign(following, native, prior=current)
            current, packet = following, case.read_packet(following)
            if 'reading_turn' not in packet:
                break
            case.invoke(current, case.build_reading_response(packet))
        self.assertNotIn('reading_turn', packet)
        self.assertIn('output_refusal', case.invoke(current, dict(findings=[]), attempt='final-unparseable'))
        case.invoke(current, build_fixed_answer(packet), attempt='final-accepted')
        record = case.mutate(case.load_problem_module().record_openness, dict(assignment_id=current))['result']
        self.assertEqual([row['attempt_id'] for row in record['refused_answers']], ['final-unparseable'])
        self.assertIsNone(record['refused_answers'][0]['outcome'])
        self.assertEqual(record['refused_answers'][0]['grounds'], [])

    def test_closing_refusal_preserves_its_own_grounds(self):
        self.check_closing_refusal(False)

    def test_legacy_closing_guidance_preserves_its_certificate_path(self):
        self.check_closing_refusal(True)

    def check_closing_refusal(self, legacy):
        from research_harness import native_review, openness_reading_v7 as v7
        from research_harness.review_continuation import plan_next
        case = fixture_case('unsearched-term', 'page')
        self.addCleanup(case.doCleanups)
        native = case.export()
        from research_harness import review_prompt_paragraphs as paragraphs
        admit = v7.check_v7_admission
        contracts = () if legacy else (paragraphs.GAP_BASIS_VERSION,)
        with patch.object(paragraphs, 'NEW_PROMPT_CONTRACTS', contracts), \
                patch.object(v7, 'check_v7_admission',
                             side_effect=lambda *args, **kwargs: admit(*args, **dict(finding_version=2, **kwargs))):
            current, packet = case.finish_reading(native)
        for number in range(10):
            if 'closing' in packet['reading_final']:
                break
            answer = dict(targets=[dict(formulation=target, coverage='Reviewed.', sentence='Reviewed.', grounds=[])
                                   for target in packet['reading_final']['page']['targets']])
            self.assertNotIn('output_refusal', case.invoke(current, answer))
            following = 'page-following-%d' % number
            case.assign(following, native, prior=current)
            current, packet = following, case.read_packet(following)
        self.assertIn('closing', packet['reading_final'])
        from research_harness.openness_final_pages import build_validation_envelope
        assignment = case.store.snapshot()['records']['review_assignment'][current]
        envelope = build_validation_envelope(case.artifacts, assignment, packet)
        ground = build_ground(bind_fixture_basis(case, envelope))
        ground['basis'][0]['purpose'] = 'Not a quotation key.'
        closing = dict({key: 'Reviewed.' for key in native_review.RESULT_FINDINGS},
                       outcome='unresolved', reason='A named gap remains.', grounds=[ground])
        self.assertIn('output_refusal', case.invoke(current, closing))
        action = plan_next(case.store.snapshot()['records'], case.artifacts, current)
        case.mutate(review_protocol.record_assignment, dict(action['payload'], id='closing-accepted'))
        notice = case.read_packet('closing-accepted')['output_refusal']
        self.assertEqual(notice['guidance']['quotation_path'], '/grounds/0/basis/0')
        self.assertIn('example', notice['guidance'])
        if legacy:
            self.assertEqual(notice['guidance']['original_path'], '/findings/openness/grounds/0/basis')
        closing.update(outcome='supported_open', grounds=[])
        self.assertNotIn('output_refusal', case.invoke('closing-accepted', closing))
        record = case.mutate(case.load_problem_module().record_openness, dict(assignment_id='closing-accepted'))['result']
        self.assertEqual(record['refused_answers'][0]['grounds'], [ground])
        self.assertEqual(record['refused_answers'][0]['outcome'], 'unresolved')

    def test_v3_closing_refusal_preserves_its_own_grounds(self):
        from research_harness import native_review
        from research_harness.openness_final_pages import build_validation_envelope
        from research_harness.review_continuation import plan_next
        case = fixture_case('unsearched-term', 'page')
        self.addCleanup(case.doCleanups)
        native = case.export()
        current, packet = case.finish_reading(native)
        for number in range(10):
            if 'closing' in packet['reading_final']:
                break
            answer = dict(targets=[dict(formulation=target, coverage='Reviewed.', sentence='Reviewed.', grounds=[])
                                   for target in packet['reading_final']['page']['targets']])
            self.assertNotIn('output_refusal', case.invoke(current, answer))
            following = 'page-v3-following-%d' % number
            case.assign(following, native, prior=current)
            current, packet = following, case.read_packet(following)
        self.assertIn('closing', packet['reading_final'])
        assignment = case.store.snapshot()['records']['review_assignment'][current]
        envelope = build_validation_envelope(case.artifacts, assignment, packet)
        self.assertNotIn('entries', envelope['reading_final'])
        state = json.loads(case.artifacts.read(assignment['reading_chain']['state']))
        seeded = dict(envelope, reading_final=dict(envelope['reading_final'], entries=state['entries']))
        ground = build_ground(bind_fixture_basis(case, seeded))
        ground['basis'][0]['purpose'] = 'Not a quotation key.'
        closing = dict({key: 'Reviewed.' for key in native_review.RESULT_FINDINGS},
                       outcome='unresolved', reason='A named gap remains.', grounds=[ground])
        self.assertIn('output_refusal', case.invoke(current, closing))
        action = plan_next(case.store.snapshot()['records'], case.artifacts, current)
        case.mutate(review_protocol.record_assignment, dict(action['payload'], id='closing-v3-accepted'))
        notice = case.read_packet('closing-v3-accepted')['output_refusal']
        self.assertEqual(notice['guidance']['quotation_path'], '/grounds/0/basis/0')
        self.assertIn('example_unavailable', notice['guidance'])
        closing.update(outcome='supported_open', grounds=[])
        self.assertNotIn('output_refusal', case.invoke('closing-v3-accepted', closing))
        record = case.mutate(case.load_problem_module().record_openness, dict(assignment_id='closing-v3-accepted'))['result']
        self.assertEqual(record['refused_answers'][0]['grounds'], [ground])
        self.assertEqual(record['refused_answers'][0]['outcome'], 'unresolved')

    def test_uses_finding_contract_handles_prompt_paragraph_suffixes(self):
        from research_harness import native_review, review_prompt_paragraphs as paragraphs
        from research_harness.evidence import digest
        for stage in ('final', 'closing', 'page'):
            base_text = 'Base finding prompt text for ' + stage + '.'
            base = dict(template_id='exactory-openness-reading-v7/' + stage, template_hash=digest(base_text),
                        rendered_prompt_hash=digest(base_text), parameters=dict(reading_stage=stage), text=base_text)
            suffixed = paragraphs.append_prompt_paragraphs(base, 'native_math',
                                                           versions=['exactory-problem-first-question-v1'])
            self.assertTrue(suffixed['template_id'].endswith('/first-question-v1'))
            self.assertTrue(native_review.uses_finding_contract(dict(role='native_math', prompt=suffixed)))
            with_legacy_cap = copy.deepcopy(suffixed)
            with_legacy_cap['parameters']['capacity'] = 12345
            self.assertTrue(native_review.uses_finding_contract(dict(role='native_math', prompt=with_legacy_cap)))
            tampered_text = dict(suffixed, text=suffixed['text'] + ' extra')
            self.assertFalse(native_review.uses_finding_contract(dict(role='native_math', prompt=tampered_text)))
            unknown_suffix = dict(suffixed, template_id=base['template_id'] + '/unknown-suffix-v1')
            self.assertFalse(native_review.uses_finding_contract(dict(role='native_math', prompt=unknown_suffix)))

    def test_reserved_identifier_enforced_with_prompt_paragraph_suffix(self):
        from research_harness import openness_reading
        from research_harness.errors import ResearchError
        case, current, _ = self.make_case()
        records = case.store.snapshot()['records']
        template_id = records['review_assignment'][current]['prompt']['template_id']
        self.assertGreaterEqual(template_id.count('/'), 2)
        overlong = 'x' * (openness_reading.RESERVED_IDENTIFIER_CHARACTERS + 1)
        with self.assertRaises(ResearchError) as attempt_err:
            case.mutate(review_protocol.record_attempt, dict(
                id=overlong, assignment_id=current, status='failed', output=None, reason='test', usage=None))
        self.assertEqual(attempt_err.exception.code, 'invalid_input')
        with self.assertRaises(ResearchError) as invoke_err:
            review_protocol.prepare_assignment_call(
                records, case.artifacts, payload=dict(id=overlong, assignment_id=current))
        self.assertEqual(invoke_err.exception.code, 'invalid_input')
