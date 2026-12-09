"""Saved contracts select normalized quotations and authenticated size corrections."""

import copy
import hashlib
import json
import unicodedata
import unittest
from unittest.mock import patch

from research_harness import (openness_reading_v7 as v7, review_output_correction as correction,
                              review_prompt_paragraphs as paragraphs, review_protocol as protocol,
                              review_route_capacity as capacity, review_session_v4 as session,
                              review_size_correction as size)
from research_harness import cli, review_refusal
from research_harness.errors import ResearchError
from research_harness.evidence import digest
from test_openness_reading_v7_refusal_details import ReadingRefusalCase

CONTRACT = 'exactory-review-normalized-quotes-v1'
SOURCE = 'Cafe\u0301\t  and \ufb03 ligature. A sufficiently long quotation.'
QUOTE = unicodedata.normalize('NFKC', SOURCE).replace('\t  ', ' ')


class ReadingWiringTests(ReadingRefusalCase):
    def setUp(self):
        super().setUp()
        self.packet['evidence'][0]['content'] = SOURCE
        self.row.update(start=7, end=7 + len(SOURCE), characters=len(SOURCE))
        selected = paragraphs.select_prompt_parameters('native_math', self.packet)
        self.assignment['role'] = 'native_math'
        self.assignment['prompt'] = protocol.canonical_prompt('native_math', reading_stage='reading',
            reading_protocol=v7.PROTOCOL, **selected)

    def excerpt_answer(self):
        return self.answer(excerpts=[dict(unit=self.row['handle'], text=QUOTE, purpose='Retain the statement.',
                                         targets=['t1'])])

    def test_reading_admission_selects_contract_without_finding_index(self):
        self.assertIn(CONTRACT, self.assignment['prompt']['parameters'].get(paragraphs.PARAMETER, []))
        self.assertNotIn(paragraphs.GAP_BASIS_VERSION,
                         self.assignment['prompt']['parameters'].get(paragraphs.PARAMETER, []))

    def test_v7_normalization_retains_original_characters_offsets_and_digest(self):
        output = self.excerpt_answer()
        v7.validate_turn_output(self.packet, output, artifacts=self.artifacts, assignment=self.assignment)
        projected = v7.project_own_turn(self.artifacts, self.route, self.packet, output, 'reading', 'raw',
                                        assignment=self.assignment)
        entry = projected['entries'][0]
        self.assertEqual((entry['text'], entry['start'], entry['end']), (SOURCE, 7, 7 + len(SOURCE)))
        self.assertEqual(entry['sha256'], hashlib.sha256(SOURCE.encode()).hexdigest())
        legacy = copy.deepcopy(self.assignment)
        legacy.pop('prompt')
        plan = capacity.read_chain_capacity_plan(self.artifacts, legacy)
        plan.pop('prompt_contracts', None)
        legacy['capacity_plan'] = dict(protocol=capacity.CAPACITY_PLAN_PROTOCOL, digest=digest(plan),
                                       artifact=self.artifacts.put_json(plan))
        with self.assertRaises(ResearchError):
            v7.validate_turn_output(self.packet, output, artifacts=self.artifacts, assignment=legacy)

    def test_normalized_mismatch_reports_the_first_difference_in_the_actual_error(self):
        output = self.excerpt_answer()
        output['excerpts'][0]['text'] = QUOTE[:-1] + '!'
        with self.assertRaises(ResearchError) as caught, review_refusal.contract_check('native.output'):
            v7.validate_turn_output(self.packet, output, artifacts=self.artifacts, assignment=self.assignment)
        error = caught.exception
        self.assertTrue(error.message.startswith('The excerpt at /excerpts/0/text does not match'))
        self.assertEqual(error.details['matching_prefix_characters'], len(QUOTE) - 1)
        self.assertEqual(error.details['source_window_start'], 7 + len(SOURCE) - 1)
        self.assertEqual(error.details['source_window'], '.')
        from test_openness_reading_v7_refusal_details import NoticeValueTests
        notice = NoticeValueTests().build_entry(error)
        self.assertEqual(notice['details']['source_window'], '.')
        self.assertEqual(notice['details']['matching_prefix_characters'], len(QUOTE) - 1)

    def test_real_collector_continues_past_notes_to_reject_invalid_excerpt(self):
        output = self.answer(notes='n' * (self.bound + 1))
        failures = correction.collect_failures({}, self.artifacts, self.assignment, self.packet, output)
        self.assertEqual([row['path'] for row in failures], ['/notes'])
        output.update(self.excerpt_answer(), notes=output['notes'])
        output['excerpts'][0]['text'] = 'A fabricated quotation.'
        with self.assertRaises(ResearchError):
            correction.collect_failures({}, self.artifacts, self.assignment, self.packet, output)

    def bind_state(self, state, *, final=False, inventory=None):
        packet = copy.deepcopy(self.packet)
        assignment = copy.deepcopy(self.assignment)
        binding = packet['reading_turn']
        assignment['reading_chain']['state'] = self.artifacts.put_json(state)
        binding['state_digest'] = digest(state)
        if inventory is not None:
            assignment['reading_chain']['inventory'] = self.artifacts.put_json(inventory)
            binding['inventory_digest'] = digest(inventory)
        if final:
            packet['reading_final'] = packet.pop('reading_turn')
        return packet, assignment

    def assert_correction_refused(self, packet, assignment, output, code):
        with self.assertRaises(ResearchError) as caught:
            correction.collect_failures({}, self.artifacts, assignment, packet, output)
        self.assertEqual(caught.exception.code, code)
        with self.assertRaises(ResearchError) as caught:
            correction.validate_answer({}, self.artifacts, assignment, packet, dict(output, notes='Short notes.'))
        self.assertEqual(caught.exception.code, code)
        assignment = dict(assignment, id='reading', packet=self.artifacts.put_json(packet))
        failures = []
        size.collect_size_failure(failures, self.route, output['notes'], path='/notes',
                                  maximum_characters=len(output['notes']) - 1)
        diagnostic = size.build_packet(output, failures, assignment_id='reading', attempt_id='raw',
            request_digest='a' * 64, reviewer_id='reader', source_packet_digest=digest(packet))
        with self.assertRaises(ResearchError) as caught:
            correction.validate_output({}, self.artifacts, assignment, diagnostic, dict(path='/notes', text='Short notes.'))
        self.assertEqual(caught.exception.code, code)
        selected = dict(id='size', attempt_id='raw', output=dict(output, notes='Short notes.'))
        with patch.object(correction, 'selected_correction', return_value=selected):
            with self.assertRaises(ResearchError) as caught:
                v7._classify_selected_turn({}, self.artifacts, assignment, packet,
                                           dict(selected, output_correction_id='size'))
        self.assertEqual(caught.exception.code, code)

    def test_size_correction_preserves_pending_material_check_in_final_reading(self):
        state = json.loads(self.artifacts.read(self.chain['state']))
        packet, assignment = self.bind_state(state, final=True)
        # This transient handle view is the one the original classifier checks.
        packet.update(handle_table={}, material_state=dict(arguments={}, pending=dict(ref='m1', part=2)))
        output = self.answer(notes='n' * (self.bound + 1), passage_requests=[
            dict(id='passage', unit=self.row['handle'], anchor=None, characters=100)])
        self.assert_correction_refused(packet, assignment, output, 'invalid_review_material')

    def test_size_correction_preserves_invalid_handle_check(self):
        packet = dict(self.packet, handle_table={})
        output = self.answer(notes='n' * (self.bound + 1), passage_requests=[dict(ref='unknown')])
        self.assert_correction_refused(packet, self.assignment, output, 'invalid_reference_handle')

    def test_size_correction_preserves_final_passage_progress_check(self):
        state = json.loads(self.artifacts.read(self.chain['state']))
        state['allowances']['passages']['used'] = state['allowances']['passages']['characters']
        inventory = json.loads(self.artifacts.read(self.chain['inventory']))
        inventory['material'][0].update(artifact=self.artifacts.put(b'', 'text/plain'), characters=0)
        packet, assignment = self.bind_state(state, final=True, inventory=inventory)
        packet['handle_table'] = {}
        output = self.answer(notes='n' * (self.bound + 1), passage_requests=[
            dict(id='empty', unit=inventory['material'][0]['handle'], anchor=None, characters=100)])
        self.assertFalse(v7.has_deliverable_requests(self.artifacts, packet, output, assignment))
        self.assert_correction_refused(packet, assignment, output, 'invalid_reading_response')

    def test_normalized_v7_miss_history_rejects_equivalent_anchors_and_progress(self):
        for anchor, equivalent in (('missing anchor', 'missing  anchor'),
                ('missing anchor', '\uff4d\uff49\uff53\uff53\uff49\uff4e\uff47\u3000\uff41\uff4e\uff43\uff48\uff4f\uff52'),
                ('missing caf\u00e9', 'missing cafe\u0301')):
            for current in (False, True):
                with self.subTest(anchor=anchor, equivalent=equivalent, current=current):
                    state = json.loads(self.artifacts.read(self.chain['state']))
                    request = dict(id='missing', unit=self.row['handle'], anchor=anchor, characters=100)
                    if current:
                        state['pending_requests'] = [request]
                    else:
                        state['passage_misses'] = [dict(unit=request['unit'], anchor=anchor)]
                    packet, assignment = self.bind_state(state, final=True)
                    packet['handle_table'] = {}
                    if current:
                        packet['reading_final']['passage_responses'] = [dict(id='missing', status='not_found',
                                                                            reason='anchor_not_found')]
                    answer = self.answer(passage_requests=[dict(request, id='fresh', anchor=equivalent)])
                    with self.assertRaises(ResearchError) as caught:
                        v7.validate_turn_output(packet, answer, artifacts=self.artifacts, assignment=assignment)
                    self.assertEqual(caught.exception.details.get('reason'), 'repeated_anchor_not_found')
                    self.assertIn('already returned not_found', str(caught.exception))
                    self.assertTrue(caught.exception.details.get('recovery'))
                    self.assertFalse(v7.has_deliverable_requests(self.artifacts, packet, answer, assignment))

    def test_v7_distinct_unsuccessful_anchors_have_bounded_rounds(self):
        plan, inventory, state = v7.read_bound_state(self.artifacts, self.assignment, self.packet)
        for number in range(3):
            packet, assignment = self.bind_state(state)
            packet['reading_turn']['plan']['now'] = []
            request = dict(id='missing-%d' % number, unit=self.row['handle'],
                           anchor='Distinct absent anchor %d.' % number, characters=100)
            answer = self.answer(passage_requests=[request])
            if number == 2:
                with self.assertRaises(ResearchError) as caught:
                    v7.validate_turn_output(packet, answer, artifacts=self.artifacts, assignment=assignment)
                self.assertEqual(caught.exception.details.get('reason'), 'consecutive_anchor_not_found')
                self.assertEqual(caught.exception.details.get('consecutive_passage_misses'), 2)
                self.assertEqual(caught.exception.details.get('limit'), 2)
                self.assertIn('limit 2', str(caught.exception))
                self.assertIn('reset the count', str(caught.exception))
                self.assertTrue(caught.exception.details.get('recovery'))
                packet['reading_final'] = packet.pop('reading_turn')
                self.assertFalse(v7.has_deliverable_requests(self.artifacts, packet, answer, assignment))
                found = dict(request, id='found', anchor=None)
                useful = self.answer(passage_requests=[found])
                v7.validate_turn_output(packet, useful, artifacts=self.artifacts, assignment=assignment)
                self.assertTrue(v7.has_deliverable_requests(self.artifacts, packet, useful, assignment))
                state['pending_requests'] = [found]
                delivered = v7.build_turn_packet(self.artifacts, self.route, self.logical, 'chain', 4,
                    inventory, state, plan, capacity.derive_plan_task_limits(plan, 'reading'), 'reading', requests=[found])
                projected = v7.project_own_turn(self.artifacts, self.route, delivered, self.answer(), 'found',
                    'found-raw', state=state, inventory=inventory, assignment=assignment)
                rebuilt = v7.build_chain_state(inventory, [projected], route=self.route, plan=plan,
                                                initial_state=state)['state']
                self.assertEqual(rebuilt['consecutive_passage_misses'], 0)
                self.assertEqual(len(rebuilt['passage_misses']), 2)
                break
            v7.validate_turn_output(packet, answer, artifacts=self.artifacts, assignment=assignment)
            state['pending_requests'] = [request]
            response_packet, response_assignment = self.bind_state(state)
            response_packet['reading_turn']['plan']['now'] = []
            response_packet['reading_turn']['passage_responses'] = [dict(id=request['id'], status='not_found',
                                                                        reason='anchor_not_found')]
            projected = v7.project_own_turn(self.artifacts, self.route, response_packet, self.answer(), 'response',
                'raw', state=state, inventory=inventory, assignment=response_assignment)
            state = v7.build_chain_state(inventory, [projected], route=self.route, plan=plan,
                                          initial_state=state)['state']
            self.assertEqual(state['passage_misses'][-1], dict(unit=request['unit'], anchor=request['anchor']))
            self.assertEqual(state['pending_requests'], [])
            self.assertEqual(state['allowances']['passages']['used'], 0)

    def test_miss_identity_keeps_literal_equality_for_legacy_contracts(self):
        from research_harness.review_text_matching import passage_miss_seen
        miss = dict(unit='u1', anchor='missing caf\u00e9')
        self.assertTrue(passage_miss_seen([miss], miss))
        for equivalent in ('missing  caf\u00e9', 'missing cafe\u0301'):
            request = dict(miss, anchor=equivalent)
            self.assertFalse(passage_miss_seen([miss], request))
            self.assertTrue(passage_miss_seen([miss], request, contract=CONTRACT))
        self.assertFalse(passage_miss_seen([miss], dict(miss, unit='u2'), contract=CONTRACT))

    def test_absent_v7_anchor_returns_terminal_response_without_reading_credit(self):
        request = dict(id='missing', unit=self.row['handle'], anchor='This anchor is absent.', characters=100)
        output = self.answer(passage_requests=[request])
        v7.validate_turn_output(self.packet, output, artifacts=self.artifacts, assignment=self.assignment)
        plan = capacity.read_chain_capacity_plan(self.artifacts, self.assignment)
        inventory = json.loads(self.artifacts.read(self.chain['inventory']))
        state = json.loads(self.artifacts.read(self.chain['state']))
        state['pending_requests'] = [request]
        packet = v7.build_turn_packet(self.artifacts, self.route, self.logical, 'chain', 2, inventory, state, plan,
            capacity.derive_plan_task_limits(plan, 'reading'), 'reading', requests=[request])
        self.assertEqual(packet['reading_turn']['passage_responses'],
                         [dict(id='missing', status='not_found', reason='anchor_not_found')])
        projected = v7.project_own_turn(self.artifacts, self.route, packet, self.answer(), 'next', 'raw-next',
                                        state=state, inventory=inventory, assignment=self.assignment)
        self.assertIn(dict(id='missing', characters=0, complete=True), projected['request_deliveries'])
        self.assertEqual(projected['allowance_use']['passages'], 0)

    def test_new_payload_rebuild_preserves_selector_and_legacy_omits_it(self):
        from research_harness.review_task_execution import rebuild_call_payload
        invocation = dict(id='size', assignment_id='reading', route_id='route', protocol=size.PROTOCOL)
        self.assertEqual(rebuild_call_payload('review.output_correction', invocation), invocation)
        invocation['protocol'] = correction.PROTOCOL
        self.assertEqual(rebuild_call_payload('review.output_correction', invocation),
                         dict(id='size', assignment_id='reading', route_id='route'))


class NamedGapWiringTests(unittest.TestCase):
    def test_named_gap_uses_whole_string_normalization_only_under_saved_quote_contract(self):
        from test_openness_gap_basis_contract import GapBasisContractTests, saved_assignment
        case = GapBasisContractTests()
        self.addCleanup(case.doCleanups)
        case.setUp()
        case.entry['text'] = SOURCE + '\n' + case.entry['text']
        case.ground['search']['missing_term'] = 'ligature'
        base = protocol.canonical_prompt('native_math', reading_stage='final', reading_protocol=v7.PROTOCOL,
                                         finding_version=2)
        assignment = dict(role='native_math', prompt=paragraphs.append_prompt_paragraphs(base, 'native_math',
            versions=[CONTRACT, paragraphs.GAP_BASIS_VERSION]))
        quote = dict(unit=case.entry['unit'], text=QUOTE)
        case.validate(quote, assignment)
        with self.assertRaises(ResearchError):
            case.validate(quote, saved_assignment())


class CommandWiringTests(unittest.TestCase):
    def make_v7(self):
        from test_openness_reading_v7_turns import V7CommandTests
        case = V7CommandTests()
        self.addCleanup(case.doCleanups)
        case.text_sizes = (1000,)
        original = case.build_text
        case.build_text = lambda number: SOURCE + '\n' + original(number)
        case.setUp()
        native = case.export(assignment_id='reading')
        assignment = case.assign('reading', native)
        return case, native, assignment

    def make_session(self):
        from test_review_session_v4_turns import SessionTurnsTests
        outer = SessionTurnsTests()
        self.addCleanup(outer.doCleanups)
        outer.setUp()
        case = outer.case
        version = case.metadata(1)
        case.capture(version, pdf_text=SOURCE + '\nReferences: none.')
        first = case.assign('bar', 'first', identifier='discovery')
        outer.respond(first, [dict(id='source', kind='source', version_id=version, depth='fulltext')])
        assignment = case.assign('bar', 'first', identifier='reading', prior_assignment_id='discovery')
        return case, assignment

    def correct(self, case, assignment, output):
        from codex_route_fixtures import build_codex_response
        from research_harness import cli
        with patch.object(protocol.transport, 'send_request', side_effect=lambda route, request, credential:
                          build_codex_response(route, request, output)):
            return case.mutate(cli.OPERATIONS['review-output-correction'], dict(id='size',
                assignment_id=assignment['id'], route_id='route', protocol=size.PROTOCOL))['result']

    def assert_original_selected(self, case, assignment, answer, attempt_id):
        from research_harness import record_check
        records = case.store.snapshot()['records']
        selected = protocol.assignment_state(records, case.artifacts, assignment['id'])
        self.assertTrue(selected['ready'], selected['obligations'])
        self.assertEqual(selected['attempt_id'], attempt_id)
        self.assertEqual(selected['output'], dict(answer, notes='Shortened notes with the original qualifications.'))
        self.assertEqual(selected['output_correction_id'], 'size')
        self.assertIn(attempt_id, records['review_output_refusal'])
        self.assertEqual(size.read_position_allowance(records, case.artifacts, assignment)['remaining_replacements'], 1)
        rebuilt = record_check.check_reconstruction(case.store)
        self.assertIn('review_output_correction_invocation:size', rebuilt['invocations'])
        invocation = records['review_output_correction_invocation']['size']
        request = protocol._read_json(case.artifacts, invocation['request'])
        from research_harness.review_excerpts import read_sent_packet
        self.assertEqual(read_sent_packet(request)['delivered_source_units'], 0)
        self.assertTrue(record_check.describe_correction_observation(records, case.artifacts, invocation,
            records['review_output_correction']['size'])['authenticated'])

    def test_v7_refusal_dispatches_size_correction_and_preserves_original_attempt(self):
        from research_harness.review_failure_class import plan_refusal_recovery, count_position
        from research_harness.review_continuation import plan_next
        case, native, assignment = self.make_v7()
        packet = case.read_packet('reading')
        answer = case.build_v7_answer(packet)
        answer['notes'] = 'n' * (packet['reading_turn']['allowances']['notes'] + 1)
        case.invoke('reading', answer, 'raw')
        records = case.store.snapshot()['records']
        plan = plan_refusal_recovery(records, case.artifacts, assignment)
        self.assertEqual(plan['command'], 'review-output-correction')
        self.assertEqual(plan['details']['protocol'], size.PROTOCOL)
        step = plan_next(records, case.artifacts, 'reading')
        self.assertEqual(step['details']['step']['payload'].get('protocol'), size.PROTOCOL, step)
        observed = self.correct(case, assignment, dict(path='/notes', text='Shortened notes with the original qualifications.'))
        self.assertEqual(observed['correction_status'], 'accepted', observed.get('correction_error'))
        self.assertEqual(observed['composition'], size.COMPOSITION)
        self.assert_original_selected(case, assignment, answer, 'raw')
        records = case.store.snapshot()['records']
        position = count_position(records, case.artifacts, assignment)
        self.assertEqual(position['size_corrections_used'], 1)
        self.assertEqual(position['replacements']['output_refused'], 1)
        v7.verify_problem_coverage(records, case.artifacts, assignment)
        child = case.assign('next', native, prior='reading')
        state = json.loads(case.artifacts.read(child['reading_chain']['state']))
        self.assertEqual(len(state['turns']), 1)
        self.assertEqual(state['turns'][0]['attempt_id'], 'raw')

    def test_session_normalization_and_missing_anchor_settle_without_evidence(self):
        from codex_route_fixtures import invoke_codex
        case, assignment = self.make_session()
        packet = protocol._read_json(case.artifacts, assignment['packet'])
        binding = packet['session_turn']
        row, body = next((row, body) for row, body in zip(binding['plan']['now'], packet['evidence'])
                         if SOURCE in body['content'])
        answer = dict(schema_version=1, stage='request', notes='Retain the source qualifications.',
            excerpts=[dict(unit=row['unit'], text=QUOTE, purpose='The source.', targets=['t1'])],
            requests=[dict(id='missing', kind='passage', unit=row['unit'], anchor='An absent anchor.', characters=100)],
            settled_requests=[])
        session.validate_request_output(case.artifacts, assignment, packet, answer)
        bad = copy.deepcopy(answer)
        bad['excerpts'][0]['text'] = QUOTE[:-1] + '!'
        with self.assertRaises(ResearchError) as caught:
            session.validate_request_output(case.artifacts, assignment, packet, bad)
        self.assertTrue(caught.exception.message.startswith('The excerpt at /excerpts/0/text does not match'))
        self.assertEqual(caught.exception.details['source_window_start'], len(SOURCE) - 1)
        observation = session._project_completed_turn(case.artifacts, assignment, packet, dict(id='raw'), answer)
        plan, inventory, state = session.read_bound_session(case.artifacts, assignment)
        entry = session.project_session_turn(inventory, observation)['excerpts'][0]
        self.assertEqual((entry['text'], entry['start'], entry['end']), (SOURCE, 0, len(SOURCE)))
        self.assertEqual(entry['sha256'], hashlib.sha256(SOURCE.encode()).hexdigest())
        legacy = copy.deepcopy(assignment)
        legacy['prompt']['parameters'][paragraphs.PARAMETER].remove(CONTRACT)
        with self.assertRaises(ResearchError):
            session.validate_request_output(case.artifacts, legacy, packet, answer)
        invoke_codex(case, assignment['id'], answer, 'raw')
        next_assignment = case.assign('bar', 'first', identifier='missing-response', prior_assignment_id=assignment['id'])
        next_packet = protocol._read_json(case.artifacts, next_assignment['packet'])
        next_binding = session.read_session_binding(next_packet)
        status = next(row for row in next_binding['plan']['now'] if row.get('request_id') == 'missing')
        self.assertEqual((status['status'], status['reason']), ('not_found', 'anchor_not_found'))
        self.assertNotIn('unit', status)
        empty = dict(answer, excerpts=[], requests=[])
        observation = session._project_completed_turn(case.artifacts, next_assignment, next_packet, dict(id='next-raw'), empty)
        _, _, prior = session.read_bound_session(case.artifacts, next_assignment)
        rebuilt = session.build_session_state(inventory, [observation], case.store.snapshot()['records']['review_route']['route'],
                                              plan, initial_state=prior)['state']
        self.assertEqual(rebuilt['pending_requests'], [])
        self.assertEqual(rebuilt['allowances']['passages']['used'], 0)
        self.assertEqual(next(row for row in rebuilt['requests'] if row['id'] == 'missing')['status'], 'not_found')

    def test_v7_final_page_settles_missing_anchor_and_refuses_immediate_repeat(self):
        from test_openness_final_pages import FinalPagesSupport
        case = FinalPagesSupport()
        self.addCleanup(case.doCleanups)
        case.setUp()
        native = case.export_targets(9)
        head, packet = case.start_final(native)
        self.assertIn('page_plan_digest', packet['reading_final'])
        assignment = case.store.snapshot()['records']['review_assignment'][head]
        inventory = json.loads(case.artifacts.read(assignment['reading_chain']['inventory']))
        request = dict(id='missing', unit=inventory['material'][0]['handle'], anchor='A nonexistent anchor.', characters=100)
        output = case.build_v7_answer(packet)
        output['passage_requests'] = [request]
        case.invoke(head, output, 'missing-raw')
        child = case.assign('missing-response', native, prior=head)
        following = case.read_packet(child['id'])
        self.assertEqual(following['reading_final']['passage_responses'],
                         [dict(id='missing', status='not_found', reason='anchor_not_found')])
        self.assertEqual(following['reading_final']['plan']['now'], [])
        repeated = case.build_v7_answer(following)
        repeated['passage_requests'] = [dict(request, id='repeat')]
        with self.assertRaises(ResearchError):
            v7.validate_turn_output(following, repeated, artifacts=case.artifacts, assignment=child)

    def test_real_v7_normalized_quote_and_anchor_preserve_source_spans(self):
        case, native, assignment = self.make_v7()
        packet = case.read_packet('reading')
        row, body = next((row, body) for row, body in zip(packet['reading_turn']['plan']['now'], packet['evidence'])
                         if SOURCE in body['content'])
        output = case.build_v7_answer(packet)
        output['excerpts'] = [dict(unit=row['handle'], text=QUOTE, purpose='Retain the theorem context.', targets=['t1'])]
        output['passage_requests'] = [dict(id='anchor', unit=row['handle'], anchor=QUOTE, characters=len(SOURCE))]
        case.invoke('reading', output, 'raw')
        observed = protocol.assignment_state(case.store.snapshot()['records'], case.artifacts, 'reading')
        self.assertTrue(observed['ready'], observed['obligations'])
        child = case.assign('next', native, prior='reading')
        state = json.loads(case.artifacts.read(child['reading_chain']['state']))
        entry = state['entries'][0]
        self.assertEqual((entry['text'], entry['start'], entry['end']), (SOURCE, 0, len(SOURCE)))
        self.assertEqual(entry['sha256'], hashlib.sha256(SOURCE.encode()).hexdigest())
        following = case.read_packet('next')
        binding = following.get('reading_turn', following.get('reading_final'))
        delivered = next(body['content'] for row, body in zip(binding['plan']['now'], following['evidence'])
                         if row.get('request') == 'anchor')
        self.assertEqual(delivered, SOURCE)

    def test_session_normalized_anchor_delivers_original_characters(self):
        from codex_route_fixtures import invoke_codex
        case, assignment = self.make_session()
        packet = protocol._read_json(case.artifacts, assignment['packet'])
        row = next(row for row, body in zip(packet['session_turn']['plan']['now'], packet['evidence'])
                   if SOURCE in body['content'])
        output = dict(schema_version=1, stage='request', notes='Retain the original passage.', excerpts=[],
            requests=[dict(id='anchor', kind='passage', unit=row['unit'], anchor=QUOTE, characters=len(SOURCE))],
            settled_requests=[])
        invoke_codex(case, assignment['id'], output, 'raw')
        child = case.assign('bar', 'first', identifier='anchor-response', prior_assignment_id=assignment['id'])
        following = protocol._read_json(case.artifacts, child['packet'])
        binding = session.read_session_binding(following)
        row, body = next((row, body) for row, body in zip(binding['plan']['now'], following['evidence'])
                         if row.get('request_id') == 'anchor')
        self.assertEqual((body['content'], row['start'], row['end']), (SOURCE, 0, len(SOURCE)))
        self.assertEqual(body['artifact']['sha256'], hashlib.sha256(SOURCE.encode()).hexdigest())
        accepted = dict(output, requests=[])
        invoke_codex(case, child['id'], accepted, 'anchor-raw')
        plan, inventory, _ = session.read_bound_session(case.artifacts, child)
        state = session.rebuild_session_state(case.read_records(), case.artifacts, child, inventory, plan,
                                              case.read_records()['review_route']['route'])
        self.assertEqual(state['allowances']['passages']['used'], len(SOURCE))

    def test_session_refusal_corrects_notes_through_shared_dispatch(self):
        from codex_route_fixtures import invoke_codex
        case, assignment = self.make_session()
        packet = protocol._read_json(case.artifacts, assignment['packet'])
        answer = dict(schema_version=1, stage='request', notes='n' * (packet['session_turn']['allowances']['notes'] + 1),
                      excerpts=[], requests=[], settled_requests=[])
        invoke_codex(case, assignment['id'], answer, 'raw')
        observed = self.correct(case, assignment, dict(path='/notes', text='Shortened notes with the original qualifications.'))
        self.assertEqual(observed['correction_status'], 'accepted', observed.get('correction_error'))
        self.assert_original_selected(case, assignment, answer, 'raw')
        child = case.assign('bar', 'first', identifier='next', prior_assignment_id=assignment['id'])
        _, _, state = session.read_bound_session(case.artifacts, child)
        self.assertEqual(len(state['turns']), 2)
        self.assertEqual(state['turns'][-1]['attempt_id'], 'raw')

    def test_session_size_correction_preserves_handle_and_material_checks(self):
        case, assignment = self.make_session()
        packet = protocol._read_json(case.artifacts, assignment['packet'])
        answer = dict(schema_version=1, stage='request', notes='n' * (packet['session_turn']['allowances']['notes'] + 1),
                      excerpts=[], requests=[], settled_requests=[])
        for final in (False, True):
            for defect in ('material', 'handle'):
                with self.subTest(final=final, defect=defect):
                    source = copy.deepcopy(packet)
                    if final:
                        binding = source.pop('session_turn')
                        source['session_final'] = dict(binding, request_allowances=binding['allowances'],
                                                        page_plan_digest='fixture-page', page=dict(targets=['t1']))
                    source['handle_table'] = {}
                    output = copy.deepcopy(answer)
                    if defect == 'material':
                        source['material_state'] = dict(arguments={}, pending=dict(ref='m1', part=2))
                        code = 'invalid_review_material'
                    else:
                        output['requests'] = [dict(ref='unknown')]
                        code = 'invalid_reference_handle'
                    with self.assertRaises(ResearchError) as caught:
                        correction.collect_failures(case.read_records(), case.artifacts, assignment, source, output)
                    self.assertEqual(caught.exception.code, code)
                    with self.assertRaises(ResearchError) as caught:
                        correction.validate_answer(case.read_records(), case.artifacts, assignment, source,
                                                   dict(output, notes='Short notes.'))
                    self.assertEqual(caught.exception.code, code)
                    original = dict(assignment, packet=protocol._put_json(case.artifacts, source))
                    failures = []
                    size.collect_size_failure(failures, case.read_records()['review_route']['route'], output['notes'],
                                              path='/notes', maximum_characters=len(output['notes']) - 1)
                    diagnostic = size.build_packet(output, failures, assignment_id=assignment['id'], attempt_id='raw',
                        request_digest='a' * 64, reviewer_id=assignment['reviewer_id'], source_packet_digest=digest(source))
                    with self.assertRaises(ResearchError) as caught:
                        correction.validate_output(case.read_records(), case.artifacts, original, diagnostic,
                                                   dict(path='/notes', text='Short notes.'))
                    self.assertEqual(caught.exception.code, code)

    def test_session_settled_not_found_preserves_history_and_blocks_normalized_repeat(self):
        from codex_route_fixtures import invoke_codex
        case, assignment = self.make_session()
        packet = protocol._read_json(case.artifacts, assignment['packet'])
        unit = next(row['unit'] for row, body in zip(packet['session_turn']['plan']['now'], packet['evidence'])
                    if SOURCE in body['content'])
        request = dict(id='missing', kind='passage', unit=unit, anchor='missing caf\u00e9', characters=100)
        answer = dict(schema_version=1, stage='request', notes='Retain the qualifications.', excerpts=[],
                      requests=[request], settled_requests=[])
        invoke_codex(case, assignment['id'], answer, 'raw')
        response = case.assign('bar', 'first', identifier='response', prior_assignment_id=assignment['id'])
        source = protocol._read_json(case.artifacts, response['packet'])
        plan, inventory, prior = session.read_bound_session(case.artifacts, response)
        for equivalent in ('missing  caf\u00e9', 'missing cafe\u0301', 'missing caf\uff45\u0301'):
            repeated = dict(answer, requests=[dict(request, id='fresh', anchor=equivalent)], settled_requests=['missing'])
            with self.assertRaises(ResearchError) as caught:
                correction.validate_answer(case.read_records(), case.artifacts, response, source, repeated)
            self.assertEqual(caught.exception.details.get('reason'), 'repeated_anchor_not_found')
            self.assertIn('already returned not_found', str(caught.exception))
            self.assertTrue(caught.exception.details.get('recovery'))
        settled = dict(answer, requests=[], settled_requests=['missing'])
        invoke_codex(case, response['id'], settled, 'settled-raw')
        state = session.rebuild_session_state(case.read_records(), case.artifacts, response, inventory, plan,
                                              case.read_records()['review_route']['route'])
        self.assertEqual(state.get('passage_misses', []), [dict(unit=unit, anchor='missing caf\u00e9')])
        self.assertEqual(state['pending_requests'], [])
        self.assertEqual(state['allowances']['passages']['used'], 0)
        child = case.assign('bar', 'first', identifier='after-settlement', prior_assignment_id=response['id'])
        following = protocol._read_json(case.artifacts, child['packet'])
        for equivalent in ('missing caf\u00e9', 'missing  caf\u00e9', 'missing cafe\u0301'):
            repeated = dict(answer, requests=[dict(request, id='fresh', anchor=equivalent)])
            with self.assertRaises(ResearchError):
                correction.validate_answer(case.read_records(), case.artifacts, child, following,
                                           repeated)
            request_packet = copy.deepcopy(source)
            request_packet['session_turn']['plan']['now'] = []
            with self.assertRaises(ResearchError) as caught:
                session.validate_request_output(case.artifacts, child, request_packet, repeated)
            self.assertEqual(caught.exception.details.get('reason'), 'repeated_anchor_not_found')

    def test_session_distinct_unsuccessful_anchors_have_bounded_rounds(self):
        from codex_route_fixtures import invoke_codex
        case, current = self.make_session()
        packet = protocol._read_json(case.artifacts, current['packet'])
        unit = next(row['unit'] for row, body in zip(packet['session_turn']['plan']['now'], packet['evidence'])
                    if SOURCE in body['content'])
        for number in range(3):
            packet = protocol._read_json(case.artifacts, current['packet'])
            request = dict(id='missing-%d' % number, kind='passage', unit=unit,
                           anchor='Distinct absent anchor %d.' % number, characters=100)
            answer = dict(schema_version=1, stage='request', notes='No supporting passage arrived.', excerpts=[],
                          requests=[request, dict(id='inventory-%d' % number, kind='inventory_page', page=0)],
                          settled_requests=[])
            if number == 2:
                with self.assertRaises(ResearchError) as caught:
                    correction.validate_answer(case.read_records(), case.artifacts, current, packet, answer)
                self.assertEqual(caught.exception.details.get('reason'), 'consecutive_anchor_not_found')
                self.assertEqual(caught.exception.details.get('consecutive_passage_misses'), 2)
                self.assertEqual(caught.exception.details.get('limit'), 2)
                self.assertIn('limit 2', str(caught.exception))
                self.assertIn('reset the count', str(caught.exception))
                self.assertTrue(caught.exception.details.get('recovery'))
                useful = dict(answer, requests=[dict(request, id='found', anchor=None)])
                correction.validate_answer(case.read_records(), case.artifacts, current, packet, useful)
                invoke_codex(case, current['id'], useful, 'found-request')
                delivered = case.assign('bar', 'first', identifier='found-response', prior_assignment_id=current['id'])
                source = protocol._read_json(case.artifacts, delivered['packet'])
                next_answer = dict(answer, requests=[dict(request, id='new-miss', anchor='Another absent anchor.')])
                correction.validate_answer(case.read_records(), case.artifacts, delivered, source, next_answer)
                invoke_codex(case, delivered['id'], next_answer, 'found-raw')
                plan, inventory, _ = session.read_bound_session(case.artifacts, delivered)
                rebuilt = session.rebuild_session_state(case.read_records(), case.artifacts, delivered, inventory, plan,
                                                        case.read_records()['review_route']['route'])
                self.assertEqual(rebuilt['consecutive_passage_misses'], 0)
                self.assertEqual(len(rebuilt['passage_misses']), 2)
                break
            correction.validate_answer(case.read_records(), case.artifacts, current, packet, answer)
            invoke_codex(case, current['id'], answer, 'raw-%d' % number)
            current = case.assign('bar', 'first', identifier='response-%d' % number,
                                   prior_assignment_id=current['id'])

    def test_final_session_request_uses_original_closing_validator(self):
        from codex_route_fixtures import invoke_codex
        from test_review_session_v4_pages import SessionPagesTests
        outer = SessionPagesTests()
        self.addCleanup(outer.doCleanups)
        outer.setUp()
        case = outer.case
        current = outer.start()
        packet = protocol._read_json(case.artifacts, current['packet'])
        empty = dict(schema_version=1, stage='request', notes='The source has been read.',
                     excerpts=[], requests=[], settled_requests=[])
        self.assertIn('session_final', packet)
        answer = dict(empty, notes='n' * (packet['session_final']['request_allowances']['notes'] + 1))
        failures = correction.collect_failures(case.read_records(), case.artifacts, current, packet, answer)
        self.assertEqual([row['path'] for row in failures], ['/notes'])
        invalid = dict(answer, excerpts=[dict(unit='unavailable', text='A nonexistent passage.', purpose='', targets=['t1'])])
        with self.assertRaises(ResearchError) as caught:
            correction.collect_failures(case.read_records(), case.artifacts, current, packet, invalid)
        self.assertEqual(caught.exception.details['path'], '/excerpts')
        invoke_codex(case, current['id'], answer, 'raw')
        result = self.correct(case, current, dict(path='/notes', text='Shortened notes with the original qualifications.'))
        self.assertEqual(result['correction_status'], 'accepted', result.get('correction_error'))
        self.assert_original_selected(case, current, answer, 'raw')

    def test_failed_and_invalid_corrections_leave_only_one_fallback_replacement(self):
        from codex_route_fixtures import invoke_codex
        from research_harness.review_failure_class import plan_refusal_recovery
        for outcome in ('invalid', 'failed'):
            with self.subTest(outcome=outcome):
                case, assignment = self.make_session()
                packet = protocol._read_json(case.artifacts, assignment['packet'])
                answer = dict(schema_version=1, stage='request', notes='n' * (packet['session_turn']['allowances']['notes'] + 1),
                              excerpts=[], requests=[], settled_requests=[])
                invoke_codex(case, assignment['id'], answer, 'raw')
                if outcome == 'invalid':
                    result = self.correct(case, assignment, dict(path='/gaps/0/text', text='A changed target.'))
                else:
                    with patch.object(protocol.transport, 'send_request', side_effect=ResearchError(
                            'review_provider_unavailable', 'Synthetic local transport failure.')):
                        result = case.mutate(correction.invoke_correction, dict(id='size', assignment_id=assignment['id'],
                            route_id='route', protocol=size.PROTOCOL))['result']
                self.assertEqual(result['correction_status'], outcome)
                records = case.read_records()
                self.assertEqual(size.read_position_allowance(records, case.artifacts, assignment)['remaining_replacements'], 1)
                self.assertIsNone(correction.selected_correction(records, case.artifacts, assignment['id']))
                fallback = plan_refusal_recovery(records, case.artifacts, assignment)
                self.assertEqual(fallback['state'], 'replace', fallback)
                replacement = case.mutate(protocol.record_assignment, fallback['payload'])['result']
                allowance = size.read_position_allowance(case.read_records(), case.artifacts, replacement)
                self.assertEqual(allowance['remaining_replacements'], 0)
                next_packet = protocol._read_json(case.artifacts, replacement['packet'])
                too_long = dict(answer, notes='n' * (next_packet['session_turn']['allowances']['notes'] + 1))
                invoke_codex(case, replacement['id'], too_long, 'replacement-raw')
                exhausted = plan_refusal_recovery(case.read_records(), case.artifacts, replacement)
                self.assertEqual(exhausted['state'], 'stop')
                case.doCleanups()

    def test_decline_invalid_failed_and_unobserved_starts_never_refund_opportunity(self):
        from codex_route_fixtures import invoke_codex
        from research_harness.review_failure_class import count_position
        case, assignment = self.make_session()
        packet = protocol._read_json(case.artifacts, assignment['packet'])
        answer = dict(schema_version=1, stage='request', notes='n' * (packet['session_turn']['allowances']['notes'] + 1),
                      excerpts=[], requests=[], settled_requests=[])
        invoke_codex(case, assignment['id'], answer, 'raw')
        observed = self.correct(case, assignment, dict(correction='declined', reason='Cannot shorten without losing meaning.'))
        self.assertEqual(observed['correction_status'], 'declined')
        self.assertIsNone(observed['corrected_output'])
        records = case.store.snapshot()['records']
        for state in ('declined', 'invalid', 'failed', 'unobserved', 'stopped'):
            with self.subTest(state=state):
                retained = copy.deepcopy(records)
                if state in ('unobserved', 'stopped'):
                    retained.pop('review_output_correction', None)
                else:
                    retained['review_output_correction']['size']['correction_status'] = state
                allowance = size.read_position_allowance(retained, case.artifacts, assignment)
                self.assertEqual((allowance['size_corrections_used'], allowance['remaining_replacements']), (1, 1))
                self.assertEqual(count_position(retained, case.artifacts, assignment)['remaining_replacements'], 1)
                with self.assertRaises(ResearchError):
                    size.require_position_available(retained, case.artifacts, assignment)
        with self.assertRaises(ResearchError):
            self.correct(case, assignment, dict(path='/notes', text='A second correction.'))


if __name__ == '__main__':
    unittest.main()
