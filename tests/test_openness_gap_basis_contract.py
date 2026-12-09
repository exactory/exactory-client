"""Prospective quotation rules and bound refusal guidance preserve saved contracts."""

import copy
import hashlib
import json
import unittest
from unittest.mock import patch

from openness_named_gap_fixtures import (bind_fixture_basis, build_fixed_answer, build_ground,
                                        build_packet, fixture_case)
from research_harness import native_review, review_protocol, review_prompt_paragraphs as paragraphs
from research_harness.errors import ResearchError
from research_harness.evidence import digest

GAP_CONTRACT = 'exactory-openness-gap-basis-v1'
NOTICE_V2 = 'exactory-review-output-refusal-notice-v2'


def saved_assignment(enabled=True):
    base = review_protocol.canonical_prompt('native_math', reading_stage='final',
        reading_protocol='exactory-openness-reading-v7', finding_version=2)
    if enabled:
        base = paragraphs.append_prompt_paragraphs(base, 'native_math', versions=[GAP_CONTRACT])
    return dict(role='native_math', prompt=base)


class GapBasisContractTests(unittest.TestCase):
    def setUp(self):
        self.packet = build_packet('unsearched-term', 'v7-final')
        self.entry = self.packet['reading_final']['entries'][0]
        self.entry.update(handle='e1', start=0, end=len(self.entry['text']),
                          sha256=hashlib.sha256(self.entry['text'].encode()).hexdigest(), kind='excerpt')
        self.ground = build_ground(self.packet)

    def validate(self, quote, assignment=None):
        ground = dict(self.ground, basis=[quote])
        return native_review.validate_finding(self.packet, build_fixed_answer(self.packet, ground=ground),
            finding_version=2, assignment=assignment)

    def test_matching_optional_members_require_the_saved_contract(self):
        canonical = self.ground['basis'][0]
        for member in ('handle', 'start', 'end', 'sha256', 'kind'):
            quote = dict(canonical, **{member: self.entry[member]})
            with self.subTest(member=member):
                self.validate(quote, saved_assignment())
                for legacy in (None, saved_assignment(False)):
                    with self.assertRaises(ResearchError) as caught:
                        self.validate(quote, legacy)
                    self.assertEqual(caught.exception.details, dict(rule='gap_basis',
                        path='/findings/openness/grounds/0/basis',
                        forecast=self.packet['native']['scientific_context']['audit_forecast']))
        self.validate(canonical, saved_assignment())
        self.validate(canonical)

    def test_new_contract_diagnoses_the_first_failing_quotation(self):
        quote = self.ground['basis'][0]
        controls = [(dict(quote, label='metadata'), 'keys', None),
                    (dict(quote, unit='u99'), 'entry', 'unit'),
                    (dict(quote, start=True), 'entry', 'start'),
                    (dict(quote, handle='e99'), 'entry', 'handle'),
                    (dict(quote, text='Too short'), 'text_too_short', None),
                    (dict(quote, text='This invented passage never appeared in the evidence.'), 'text_not_in_entry', None),
                    (dict(handle='e1', text=quote['text']), 'keys', None)]
        for bad, reason, member in controls:
            with self.subTest(reason=reason, member=member), self.assertRaises(ResearchError) as caught:
                self.validate(bad, saved_assignment())
            details = caught.exception.details
            self.assertEqual((details['rule'], details['path'], details['reason']),
                ('gap_basis', '/findings/openness/grounds/0/basis/0', reason))
            self.assertEqual(details['accepted_keys'], ['unit', 'text', 'handle', 'start', 'end', 'sha256', 'kind'])
            if member:
                self.assertEqual(details['member'], member)

    def test_page_diagnosis_uses_the_originating_saved_contract_and_answer_path(self):
        from research_harness import review_composition
        packet = self.packet
        rule = review_composition.find_rule('native_math', packet)
        quote = dict(self.ground['basis'][0], handle='e1')
        row = dict(formulation='t1', coverage='Reviewed.', sentence='A named gap remains.',
                   grounds=[dict(self.ground, basis=[quote])])
        review_composition.validate_page_output(rule, packet, ['t1'], dict(targets=[row]),
                                               finding_version=2, assignment=saved_assignment())
        row['grounds'][0]['basis'][0]['start'] = 900
        with self.assertRaises(ResearchError) as caught:
            review_composition.validate_page_output(rule, packet, ['t1'], dict(targets=[row]),
                                                   finding_version=2, assignment=saved_assignment())
        path = '/targets/0/grounds/0/basis/0'
        self.assertEqual(caught.exception.details['path'], path)
        self.assertIn(path, caught.exception.message)

    def test_members_cannot_be_combined_across_entries_or_match_missing_values(self):
        other = dict(self.entry, handle='e2', start=50)
        self.packet['reading_final']['entries'].append(other)
        for bad in (dict(self.ground['basis'][0], handle='e1', start=50),
                    dict(self.ground['basis'][0], end=None)):
            with self.assertRaises(ResearchError):
                self.validate(bad, saved_assignment())

    def test_historical_malformed_shapes_keep_their_original_diagnosis(self):
        quote = self.ground['basis'][0]
        for additions in (dict(handle='e1', kind='excerpt', start=0, end=self.entry['end'], sha256=self.entry['sha256']),
                          dict(handle='e1'), dict(handle='e1', purpose='Metadata only.')):
            with self.subTest(additions=additions), self.assertRaises(ResearchError) as caught:
                native_review.validate_finding(self.packet, build_fixed_answer(self.packet,
                    ground=dict(self.ground, basis=[dict(quote, **additions)])), finding_version=2)
            self.assertEqual(set(caught.exception.details), {'rule', 'path', 'forecast'})
            self.assertEqual(caught.exception.details['path'], '/findings/openness/grounds/0/basis')

    def build_gap_guidance(self, basis, enabled=True):
        from research_harness import review_refusal_notice as notices
        from test_openness_reading_v7_turns import MemoryArtifacts
        artifacts = MemoryArtifacts()
        assignment = saved_assignment(enabled)
        output = build_fixed_answer(self.packet, ground=dict(self.ground, basis=basis))
        with self.assertRaises(ResearchError) as caught:
            native_review.validate_finding(self.packet, output, finding_version=2, assignment=assignment)
        details = caught.exception.details
        assignment.update(id='final', reviewer_id='fixture-reviewer', author_id='fixture-author',
                          recorded_revision=1, packet=artifacts.put_json(self.packet))
        certificate = dict(assignment_id='final', attempt_id='refused', details=details)
        records = dict(review_assignment=dict(final=assignment),
                       review_attempt=dict(refused=dict(output=artifacts.put_json(output))))
        return details, notices.build_gap_guidance(records, artifacts, certificate)

    def test_nested_array_quotation_keeps_its_indexed_diagnostic_path(self):
        quotation = [dict(self.ground['basis'][0], purpose='Metadata only.')]
        details, guidance = self.build_gap_guidance([quotation])
        self.assertEqual(details['path'], '/findings/openness/grounds/0/basis/0')
        self.assertEqual(guidance.get('quotation_path'), '/findings/openness/grounds/0/basis/0')
        self.assertEqual(guidance['basis_path'], '/findings/openness/grounds/0/basis')
        self.assertEqual(guidance['original_path'], details['path'])
        self.assertEqual(guidance['reason'], 'keys')
        self.assertIn('example_unavailable', guidance)
        self.assertNotIn('example', guidance)

    def test_empty_array_quotation_keeps_its_indexed_diagnostic_path(self):
        details, guidance = self.build_gap_guidance([[]])
        self.assertEqual(details['path'], '/findings/openness/grounds/0/basis/0')
        self.assertEqual(guidance.get('quotation_path'), '/findings/openness/grounds/0/basis/0')
        self.assertEqual(guidance['basis_path'], '/findings/openness/grounds/0/basis')
        self.assertEqual(guidance['original_path'], details['path'])
        self.assertEqual(guidance['reason'], 'keys')
        self.assertIn('example_unavailable', guidance)
        self.assertNotIn('example', guidance)

    def test_legacy_basis_container_diagnostic_finds_the_first_failing_quotation(self):
        quote = self.ground['basis'][0]
        for quotation in (dict(quote, purpose='Metadata only.'), [quote], []):
            with self.subTest(quotation=quotation):
                details, guidance = self.build_gap_guidance([quote, quotation], enabled=False)
                self.assertEqual(set(details), {'rule', 'path', 'forecast'})
                self.assertEqual(details['path'], '/findings/openness/grounds/0/basis')
                self.assertEqual(guidance['quotation_path'], '/findings/openness/grounds/0/basis/1')
                self.assertEqual(guidance['basis_path'], '/findings/openness/grounds/0/basis')
                self.assertEqual(guidance['original_path'], details['path'])
                self.assertEqual(guidance['reason'], 'keys')


class GapNoticeChainTests(unittest.TestCase):
    def make_case(self, legacy=False):
        with patch.object(paragraphs, 'NEW_PROMPT_CONTRACTS', () if legacy else (GAP_CONTRACT,), create=True):
            case = fixture_case('unsearched-term', 'v7')
            self.addCleanup(case.doCleanups)
            reference = case.export()
            current, packet = case.finish_reading(reference)
        return case, reference, current, packet

    def replace(self, case, current, identifier):
        from research_harness.review_continuation import plan_next
        action = plan_next(case.store.snapshot()['records'], case.artifacts, current)
        self.assertEqual(action['state'], 'replace', action)
        payload = dict(action['payload'], id=identifier)
        case.mutate(review_protocol.record_assignment, payload)
        return case.read_packet(identifier)

    def test_v2_delivered_notice_binds_example_and_authenticates_tampering(self):
        from research_harness.review_refusal_replacement import validate_replacement_origin
        from research_harness import review_refusal_notice as notices, review_route_capacity as capacity
        case, reference, current, packet = self.make_case()
        records = case.store.snapshot()['records']
        assignment = records['review_assignment'][current]
        plan = capacity.read_chain_capacity_plan(case.artifacts, assignment)
        self.assertIn(GAP_CONTRACT, plan['prompt_contracts']['paragraph_versions'])
        self.assertIn(GAP_CONTRACT, assignment['prompt']['parameters']['problem_paragraphs'])
        ground = build_ground(bind_fixture_basis(case, packet))
        original = dict(ground['basis'][0], purpose='The retained passage.',
                        text=' ' * 400 + ground['basis'][0]['text'])
        response = case.invoke(current, build_fixed_answer(packet, ground=dict(ground, basis=[original])))
        self.assertIn('output_refusal', response)
        replacement = self.replace(case, current, 'gap-replacement')
        notice = replacement['output_refusal']
        self.assertEqual(notice['protocol'], NOTICE_V2)
        guidance = notice['guidance']
        self.assertEqual(guidance['remaining'], 1)
        self.assertEqual(guidance['quotation_path'], '/findings/openness/grounds/0/basis/0')
        self.assertEqual(guidance['example'], ground['basis'][0])
        self.assertEqual(guidance['binding']['quotation_digest'], digest(original))
        self.assertIn('entry_digest', guidance['binding'])
        records = case.store.snapshot()['records']
        successor = records['review_assignment']['gap-replacement']
        validate_replacement_origin(records, case.artifacts, successor)
        for field in ('example', 'binding', 'remaining'):
            tampered = copy.deepcopy(replacement)
            tampered['output_refusal']['guidance'][field] = 'altered'
            with self.subTest(field=field), self.assertRaises(ResearchError):
                validate_replacement_origin(records, case.artifacts, successor, tampered)
        for field, value in (('reviewer_id', 'another-reviewer'), ('slot_id', 'another-slot')):
            changed = copy.deepcopy(successor)
            changed[field] = value
            with self.subTest(identity=field), self.assertRaises(ResearchError):
                validate_replacement_origin(records, case.artifacts, changed)
        changed = copy.deepcopy(successor)
        changed['context']['native_packet'] = dict(changed['context']['native_packet'], sha256='0' * 64)
        with self.assertRaises(ResearchError):
            validate_replacement_origin(records, case.artifacts, changed)
        for kind, field in (('review_attempt', 'request_digest'), ('review_output_refusal', 'output_digest')):
            changed_records = copy.deepcopy(records)
            changed_records[kind]['attempt-' + current][field] = '0' * 64
            with self.subTest(kind=kind), self.assertRaises(ResearchError):
                validate_replacement_origin(changed_records, case.artifacts, successor)
        changed_packet = copy.deepcopy(replacement)
        changed_packet['output_refusal']['refused'][-1]['code'] = 'altered'
        with self.assertRaises(ResearchError):
            validate_replacement_origin(records, case.artifacts, successor, changed_packet)
        for form in ('whole', 'bounded'):
            built = notices.build_refusal_notice(records, case.artifacts, ['attempt-' + current], form=form,
                notice_version=NOTICE_V2)
            self.assertEqual(built['guidance'], guidance)
        request = review_protocol.transport.request_body(records['review_route'][successor['route_id']],
            successor['prompt']['text'], replacement)
        from research_harness.review_excerpts import read_sent_packet
        self.assertEqual(read_sent_packet(request)['output_refusal'], notice)
        self.assertNotIn('output_refusal', case.invoke('gap-replacement', build_fixed_answer(replacement, ground=ground)))
        finding = case.mutate(case.load_problem_module().record_openness, dict(assignment_id='gap-replacement'))['result']
        self.assertEqual(finding['outcome'], 'unresolved')

    def test_legacy_position_keeps_rules_and_two_replacement_limit(self):
        case, _, current, packet = self.make_case(legacy=True)
        ground = build_ground(bind_fixture_basis(case, packet))
        for number in range(3):
            quote = dict(ground['basis'][0], handle='not-an-entry')
            result = case.invoke(current, build_fixed_answer(packet, ground=dict(ground, basis=[quote])))
            self.assertEqual(result['output_refusal']['details']['path'], '/findings/openness/grounds/0/basis')
            if number < 2:
                previous, current = current, 'legacy-replacement-%d' % number
                packet = self.replace(case, previous, current)
                notice = packet['output_refusal']
                self.assertEqual(notice['protocol'], NOTICE_V2)
                self.assertNotIn('example', notice['guidance'])
                self.assertNotIn(GAP_CONTRACT, case.store.snapshot()['records']['review_assignment'][current]['prompt']['parameters'].get('problem_paragraphs', []))
        from research_harness.review_continuation import plan_next
        action = plan_next(case.store.snapshot()['records'], case.artifacts, current)
        self.assertNotEqual(action['state'], 'replace')
        self.assertEqual(case.store.snapshot()['records'].get('problem_openness', {}), {})

    def test_v1_notice_is_stripped_before_a_v2_successor(self):
        case, _, current, packet = self.make_case()
        malformed = dict(build_fixed_answer(packet), schema_version=4)
        self.assertIn('output_refusal', case.invoke(current, malformed))
        from research_harness import review_refusal_notice as notices
        build = notices.build_refusal_notice
        def legacy_notice(*args, **kwargs):
            kwargs['protocol'] = notices.PROTOCOL
            kwargs.pop('notice_version', None)
            return build(*args, **kwargs)
        with patch.object(notices, 'build_refusal_notice', side_effect=legacy_notice):
            first = self.replace(case, current, 'notice-v1')
        self.assertEqual(first['output_refusal']['protocol'], 'exactory-review-output-refusal-notice-v1')
        ground = build_ground(bind_fixture_basis(case, first))
        ground['basis'][0]['purpose'] = 'Not a quotation key.'
        self.assertIn('output_refusal', case.invoke('notice-v1', build_fixed_answer(first, ground=ground)))
        second = self.replace(case, 'notice-v1', 'notice-v2')
        self.assertEqual(second['output_refusal']['protocol'], NOTICE_V2)
        prompt = case.store.snapshot()['records']['review_assignment']['notice-v2']['prompt']
        selected = set(prompt['parameters']['problem_paragraphs'])
        self.assertFalse(selected.intersection(paragraphs.REFUSAL_PARAGRAPH_VERSIONS.values()))
        self.assertEqual(len(selected.intersection(paragraphs.REFUSAL_PARAGRAPH_VERSIONS_V2.values())), 1)
