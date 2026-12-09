"""Offline command-edge regressions for the prospective US2 session wiring."""

import copy
import unittest
from unittest.mock import patch

from codex_route_fixtures import invoke_codex
from research_harness import review_protocol as protocol, review_session_v5 as session
from research_harness.evidence import digest
from research_harness.errors import ResearchError
from test_us2_objection_turn import request_answer
import test_review_session_v4_turns as fixtures


class IntegrationWiringTests(unittest.TestCase):
    def setUp(self):
        self.fixture = fixtures.SessionTurnsTests()
        self.addCleanup(self.fixture.doCleanups)
        self.fixture.setUp()
        self.case = self.fixture.case
        preferred = patch.object(protocol, 'NEW_SESSION_RULES', (session.PROTOCOL,))
        preferred.start()
        self.addCleanup(preferred.stop)

    def finish_review(self, current, output, prefix):
        from research_harness import review_composition as composition, research_decisions as decisions
        from research_harness.review_composite import read_final_output
        for number in range(20):
            packet = protocol._read_json(self.case.artifacts, current['packet'])
            binding = session.read_session_binding(packet)
            if 'session_turn' in packet:
                answer = (dict(schema_version=1, stage='objections', notes='No additional interim concerns.',
                    objections=[], requests=[], settled_requests=[]) if binding.get('phase') == 'objection' else request_answer())
            elif 'page' in binding:
                envelope = session.build_composition_packet(self.case.artifacts, current, packet)
                rule = composition.find_rule(current['role'], envelope)
                pages, _ = composition.split_output(rule, envelope, output, [binding['page']['targets']])
                answer = pages[0]['output']
            elif 'closing' in binding:
                envelope = session.build_composition_packet(self.case.artifacts, current, packet)
                rule = composition.find_rule(current['role'], envelope)
                _, answer = composition.split_output(rule, envelope, output, [[]])
            else:
                answer = output
            invoke_codex(self.case, current['id'], answer)
            accepted = protocol.assignment_state(self.case.read_records(), self.case.artifacts, current['id'])
            self.assertTrue(accepted['ready'], self.case.read_records().get('review_output_refusal'))
            if 'session_turn' not in packet and ('closing' in binding or 'page' not in binding):
                break
            current = self.case.assign(current['role'], current['reviewer_id'], identifier=prefix + '-' + str(number),
                prior_assignment_id=current['id'])
        else:
            self.fail('The test session did not complete.')
        final, _ = read_final_output(self.case.read_records(), self.case.artifacts, current)
        saved = self.case.mutate(decisions.record_value_review, dict(final, id='review-' + prefix,
            dossier_id=None, assignment_id=current['id']))['result']
        return current, saved

    def test_result_projection_is_frozen_and_observations_are_authenticated(self):
        from research_harness import review_session_v5_runtime as runtime
        self.fixture.record_legacy_bars()
        current = self.case.assign('result', 'first', identifier='wiring-core')
        _, inventory, _ = session.read_bound_session(self.case.artifacts, current)
        projection = inventory['result_evidence']
        physical = projection['manifest']['physical_bodies']
        self.assertEqual(len(physical), len({row['body'] for row in inventory['units'] if 'body' in row}))
        self.assertEqual(projection['manifest']['logical_digest'], digest(protocol._read_json(
            self.case.artifacts, current['session_chain']['logical'])))
        invoke_codex(self.case, current['id'], request_answer())
        records = self.case.read_records()
        observed = runtime.result_observations(records, self.case.artifacts, current)
        self.assertTrue(observed)
        self.assertEqual(observed[0]['manifest_digest'], digest(projection['manifest']))
        forged = copy.deepcopy(records)
        forged['review_attempt']['attempt-' + current['id']]['request']['sha256'] = '0' * 64
        with self.assertRaises(ResearchError):
            runtime.result_observations(forged, self.case.artifacts, current)

    def test_p2_2_native_capture_checks_current_and_frozen_revisions(self):
        from research_harness import review_session_v5_runtime as runtime
        mutations = ('requested_version_id', 'original', 'extraction', 'observed_identifier', 'capture_method')
        for field in mutations:
            with self.subTest(field=field):
                fixture = fixtures.SessionTurnsTests()
                fixture.setUp()
                try:
                    case = fixture.case
                    version = case.metadata(22)
                    case.capture(version, pdf_text='An exact native full text. References: none.')
                    records = case.read_records()
                    work = copy.deepcopy(records['work'][version])
                    capture = work['fulltexts'][0]
                    if field in ('observed_identifier', 'capture_method'):
                        source = copy.deepcopy(records['source'][capture['source_id']])
                        source[field] = 'arxiv:9999.99999v1' if field == 'observed_identifier' else 'unadmitted'
                        case.put('source', source['id'], source)
                    else:
                        capture[field] = ('arxiv:9999.99999v1' if field == 'requested_version_id'
                                          else capture['text'] if field == 'original' else {})
                        case.put('work', version, work)
                    with self.assertRaises(ResearchError):
                        runtime.read_capture(case.read_records(), case.artifacts, version, 'fulltext')
                    with patch.object(protocol, 'NEW_SESSION_RULES', (session.PROTOCOL,)):
                        current = case.assign('bar', 'first', identifier='bad-capture')
                    _, inventory, _ = session.read_bound_session(case.artifacts, current)
                    with self.assertRaises(ResearchError):
                        runtime.authenticate_frozen_sources(case.read_records(), case.artifacts, current, inventory)
                finally:
                    fixture.doCleanups()

    def test_p2_7_first_accepted_request_origin_survives_repetition_and_overflow(self):
        from research_harness import review_session_v5_runtime as runtime
        self.case.metadata(24)
        current = self.case.assign('bar', 'third', identifier='accepted-origin')
        _, inventory, _ = session.read_bound_session(self.case.artifacts, current)
        units = [row for row in inventory['units'] if row['kind'] == 'source']
        request = dict(id='metadata', kind='unit', unit=units[0]['handle'])
        overflow = [dict(id='extra-' + str(n), kind='inventory_page', page=0)
                    for n in range(session.RESPONSE_REQUESTS)]
        invoke_codex(self.case, current['id'], request_answer(requests=[request] + overflow))
        later = self.case.assign('bar', 'third', identifier='accepted-repeat', prior_assignment_id=current['id'])
        invoke_codex(self.case, later['id'], request_answer(requests=[request]))
        records = self.case.read_records()
        ledger = runtime.bar_ledger(records, self.case.artifacts, later)
        self.assertEqual(len(ledger['requests']), session.RESPONSE_REQUESTS)
        self.assertEqual(ledger['requests'][0]['assignment_id'], current['id'])
        snapshot = runtime.AuthenticatedState(records).authenticate_carry_state(
            self.case.artifacts, later['id'], self.case.store.revision)
        self.assertEqual(len(snapshot['state']['requests']), session.RESPONSE_REQUESTS)

    def test_p2_8_metadata_requests_keep_generic_delivery(self):
        from research_harness import review_session_v5_runtime as runtime
        self.case.metadata(24)
        current = self.case.assign('bar', 'third', identifier='generic-origin')
        _, inventory, _ = session.read_bound_session(self.case.artifacts, current)
        unit = next(row for row in inventory['units'] if row['kind'] == 'source')
        invoke_codex(self.case, current['id'], request_answer(requests=[
            dict(id='metadata', kind='unit', unit=unit['handle'])]))
        self.assertNotIn('metadata', runtime.request_plans(self.case.read_records(), self.case.artifacts, current))
        later = self.case.assign('bar', 'third', identifier='generic-delivery', prior_assignment_id=current['id'])
        packet = protocol._read_json(self.case.artifacts, later['packet'])
        row = next(row for row in packet['session_turn']['plan']['now'] if row.get('request_id') == 'metadata')
        self.assertEqual(row['unit'], unit['handle'])

    def test_p2_4_native_source_passage_keeps_original_text_and_miss_state(self):
        from research_harness import review_session_v5_runtime as runtime
        from test_us4_integration_wiring import SOURCE, QUOTE
        version = self.case.metadata(25)
        self.case.capture(version, pdf_text=SOURCE + '\nReferences: none.')
        root = self.case.assign('bar', 'third', identifier='normalized-root')
        invoke_codex(self.case, root['id'], request_answer(requests=[dict(id='source', kind='source',
            version_id=version, depth='fulltext')]))
        current = self.case.assign('bar', 'third', identifier='normalized-source', prior_assignment_id=root['id'])
        packet = protocol._read_json(self.case.artifacts, current['packet'])
        unit = next(row['unit'] for row, body in zip(packet['session_turn']['plan']['now'], packet['evidence'])
                    if SOURCE in body['content'])
        target = packet['session_turn']['targets'][0]['handle']
        invoke_codex(self.case, current['id'], request_answer(excerpts=[dict(unit=unit, text=QUOTE,
            purpose='Retain the original statement.', targets=[target])], requests=[
            dict(id='found', kind='passage', unit=unit, anchor=QUOTE, characters=len(SOURCE)),
            dict(id='missing', kind='passage', unit=unit, anchor='An absent anchor.', characters=100)]))
        child = self.case.assign('bar', 'third', identifier='normalized-passage', prior_assignment_id=current['id'])
        packet = protocol._read_json(self.case.artifacts, child['packet'])
        row, body = next((row, body) for row, body in zip(packet['session_turn']['plan']['now'], packet['evidence'])
                         if row.get('request_id') == 'found')
        self.assertEqual((body['content'], row['start'], row['end']), (SOURCE, 0, len(SOURCE)))
        invoke_codex(self.case, child['id'], request_answer())
        view = runtime.read_session(self.case.read_records(), self.case.artifacts, child)
        self.assertEqual(view['state']['consecutive_passage_misses'], 0)
        self.assertEqual(view['state']['passage_misses'], [dict(unit=unit, anchor='An absent anchor.')])
        self.assertEqual(view['state']['excerpts'][0]['text'], SOURCE)
        ledger = runtime.bar_ledger(self.case.read_records(), self.case.artifacts, child)
        self.assertEqual(next(row for row in ledger['requests'] if row['request']['id'] == 'missing')['status'], 'not_found')

    def test_p2_5_and_6_size_correction_authenticates_both_outputs(self):
        from codex_route_fixtures import build_codex_response
        from research_harness import cli, review_output_correction as correction, review_size_correction as size
        from research_harness import review_session_v5_runtime as runtime
        current = self.case.assign('bar', 'third', identifier='corrected-request')
        packet = protocol._read_json(self.case.artifacts, current['packet'])
        answer = request_answer(notes='n' * (packet['session_turn']['allowances']['notes'] + 1))
        invoke_codex(self.case, current['id'], answer)
        with patch.object(protocol.transport, 'send_request', side_effect=lambda route, request, credential:
                          build_codex_response(route, request, dict(path='/notes', text='Retain the qualifications.'))):
            observed = self.case.mutate(cli.OPERATIONS['review-output-correction'], dict(id='size',
                assignment_id=current['id'], route_id='route', protocol=size.PROTOCOL))['result']
        self.assertEqual(observed['correction_status'], 'accepted', observed.get('correction_error'))
        records = self.case.read_records()
        selected = correction.selected_correction(records, self.case.artifacts, current['id'])
        observation = runtime.selected_observations(records, self.case.artifacts, current)[0]
        self.assertEqual(observation['raw_attempt_output'], answer)
        self.assertEqual(observation['raw_output'], selected['output'])
        self.assertEqual(observation['correction']['id'], 'size')
        self.assertEqual(observation['output_digest'], records['review_attempt'][selected['attempt_id']]['output']['sha256'])
        attempt = records['review_attempt'][selected['attempt_id']]
        with patch.object(protocol, 'read_assignment_output', return_value=(attempt, selected['output'])), \
                patch.object(correction, 'selected_correction', return_value=None), self.assertRaises(ResearchError):
            runtime.selected_observations(records, self.case.artifacts, current)
        with patch.object(protocol, 'read_assignment_output', return_value=(
                attempt, dict(selected['output'], notes='Forged.'))), self.assertRaises(ResearchError):
            runtime.selected_observations(records, self.case.artifacts, current)

    def test_p2_5_corrected_v4_predecessor_refreshes_with_both_bindings(self):
        from codex_route_fixtures import build_codex_response
        from research_harness import cli, review_size_correction as size, review_session_v4 as old
        from research_harness import review_session_v5_runtime as runtime
        self.fixture.record_legacy_bars()
        with patch.object(protocol, 'NEW_SESSION_RULES', (old.PROTOCOL,)):
            current = self.case.assign('result', 'first', identifier='corrected-v4')
        packet = protocol._read_json(self.case.artifacts, current['packet'])
        answer = request_answer(notes='n' * (packet['session_turn']['allowances']['notes'] + 1))
        invoke_codex(self.case, current['id'], answer)
        with patch.object(protocol.transport, 'send_request', side_effect=lambda route, request, credential:
                          build_codex_response(route, request, dict(path='/notes', text='Retained corrected notes.'))):
            corrected = self.case.mutate(cli.OPERATIONS['review-output-correction'], dict(id='v4-size',
                assignment_id=current['id'], route_id='route', protocol=size.PROTOCOL))['result']
        self.assertEqual(corrected['correction_status'], 'accepted', corrected.get('correction_error'))
        snapshot = runtime.AuthenticatedState(self.case.read_records()).authenticate_carry_state(
            self.case.artifacts, current['id'], self.case.store.revision)
        turn = snapshot['state']['turns'][0]
        self.assertNotEqual(turn['output']['sha256'], turn['raw_attempt_output']['sha256'])
        self.assertEqual(protocol._read_json(self.case.artifacts, turn['output'])['notes'], 'Retained corrected notes.')
        self.case.expected['value']['purpose'] = 'A refreshed comparison after correction.'
        refreshed = self.case.assign('result', 'first', identifier='corrected-v4-refresh', session_refresh=dict(
            protocol='result-review-refresh-v1', assignment_id=current['id']))
        _, _, state = session.read_bound_session(self.case.artifacts, refreshed)
        self.assertEqual(state['carried_notes'][0]['text'], 'Retained corrected notes.')

    def test_p2_1_refresh_page_request_preserves_position_and_final_guard(self):
        from research_harness import review_session_v5_runtime as runtime
        self.fixture.record_legacy_bars()
        origin = self.case.assign('result', 'first', identifier='page-refresh-origin')
        invoke_codex(self.case, origin['id'], request_answer())
        self.case.expected['value']['purpose'] = 'A refreshed value comparison.'
        current = self.case.assign('result', 'first', identifier='page-refresh', session_refresh=dict(
            protocol='result-review-refresh-v1', assignment_id=origin['id']))
        for number in range(15):
            packet = protocol._read_json(self.case.artifacts, current['packet'])
            if 'session_final' in packet:
                break
            answer = (dict(schema_version=1, stage='objections', notes='No further concerns.',
                objections=[], requests=[], settled_requests=[]) if packet['session_turn']['phase'] == 'objection'
                else request_answer())
            invoke_codex(self.case, current['id'], answer)
            current = self.case.assign('result', 'first', identifier='page-reading-' + str(number), prior_assignment_id=current['id'])
        self.assertIn('final_page_plan', current['session_chain'])
        frozen = current['session_chain']['final_page_plan']
        position = session.read_session_binding(packet)['final_turn']
        invoke_codex(self.case, current['id'], request_answer(requests=[dict(id='list', kind='inventory_page', page=0)]))
        later = self.case.assign('result', 'first', identifier='page-request', prior_assignment_id=current['id'])
        self.assertEqual(later['session_chain']['final_page_plan'], frozen)
        packet = protocol._read_json(self.case.artifacts, later['packet'])
        self.assertEqual(session.find_session_kind(packet), 'request')
        with self.assertRaises(ResearchError):
            runtime.require_final_evidence(self.case.read_records(), self.case.artifacts, later)
        invoke_codex(self.case, later['id'], request_answer())
        resumed = self.case.assign('result', 'first', identifier='page-resumed', prior_assignment_id=later['id'])
        self.assertEqual(session.read_session_binding(protocol._read_json(self.case.artifacts, resumed['packet']))['final_turn'], position)
        references = resumed['session_chain']['final_page_plan'].get('predecessors', []) + [
            resumed['session_chain']['final_page_plan']]
        self.assertIn(frozen['digest'], [row['digest'] for row in references])

    def test_p2_3_completion_keeps_terminal_limits_and_processes_inherited_requests(self):
        from research_harness import review_session_v5_runtime as runtime
        version = self.case.metadata(23)
        current = self.case.assign('bar', 'third', identifier='inherit-root')
        invoke_codex(self.case, current['id'], request_answer(requests=[dict(id='missing', kind='source_need',
            citation='An exact source.', version_id=version, depth='fulltext', reason='Compare the standard.')]))
        prior = self.case.assign('bar', 'third', identifier='inherit-unavailable', prior_assignment_id=current['id'])
        _, inventory, _ = session.read_bound_session(self.case.artifacts, prior)
        unit = next(row for row in inventory['units'] if row['kind'] == 'source')
        invoke_codex(self.case, prior['id'], request_answer(requests=[
            dict(id='pending', kind='unit', unit=unit['handle']),
            dict(id='settle', kind='unit', unit=unit['handle'])]))
        ledger = runtime.bar_ledger(self.case.read_records(), self.case.artifacts, prior)
        missing = ledger['requests'][0]
        self.case.capture(version, pdf_text='A newly acquired full text. References: none.')
        completion = self.case.assign('bar', 'third', identifier='inherit-completion', session_refresh=dict(
            protocol='bar-source-completion-v1', assignment_id=prior['id'], needs=[dict(origin='request',
                version_id=version, depth='fulltext', binding=dict(assignment_id=missing['assignment_id'],
                attempt_id=missing['attempt_id'], request_uid=missing['request_uid'], ledger_digest=digest(ledger)))]))
        invoke_codex(self.case, completion['id'], request_answer(settled_requests=['settle']))
        carried = runtime.bar_ledger(self.case.read_records(), self.case.artifacts, completion)
        self.assertEqual(carried['predecessor_delivery'], ledger)
        self.assertEqual(carried['requests'][0]['request_uid'], missing['request_uid'])
        self.assertTrue(carried['requests'][0]['request_complete'])
        self.assertFalse(carried['requests'][0]['request_satisfied'])
        pending = next(row for row in carried['requests'] if row['request']['id'] == 'pending')
        self.assertEqual(pending['request_uid'], ledger['requests'][1]['request_uid'])
        self.assertEqual(pending['status'], 'delivered')
        settled = next(row for row in carried['requests'] if row['request']['id'] == 'settle')
        self.assertEqual(settled['request_uid'], ledger['requests'][2]['request_uid'])
        self.assertEqual(settled['status'], 'settled')

    def test_refresh_admits_settled_unfinished_head_and_delivers_delta_first(self):
        self.fixture.record_legacy_bars()
        search = dict(id='refresh-search', queries=['an unchanged query'], responses=[], reason='Unread search evidence.')
        self.case.put('literature_search', search['id'], search)
        self.case.expected['openness_searches'] = [dict(formulation='refresh-form', search_digest=digest(search), search=search, sources=[])]
        current = self.case.assign('result', 'first', identifier='refresh-core')
        _, old_inventory, _ = session.read_bound_session(self.case.artifacts, current)
        pending = next(row['handle'] for row in old_inventory['units'] if row['phase'] == 'bulk' and row['required'])
        packet = protocol._read_json(self.case.artifacts, current['packet'])
        unit = packet['session_turn']['plan']['now'][0]['unit']
        quotation = packet['evidence'][0]['content'][:40]
        invoke_codex(self.case, current['id'], request_answer(requests=[dict(id='still-needed', kind='unit', unit=pending)],
            excerpts=[dict(unit=unit, text=quotation, purpose='Retain a core quotation.', targets=[packet['session_turn']['targets'][0]['handle']])]))
        # The fixture's evidence builder is explicit test input, never a live record.
        self.case.expected['value']['purpose'] = 'A changed value comparison.'
        self.case.expected['assessment'] = dict(id='assessment-new', reason='A changed assessment.')
        from research_harness import review_result_refresh_v1 as refresh
        with patch.object(refresh, 'recheck_result_refresh', wraps=refresh.recheck_result_refresh) as rechecked:
            refreshed = self.case.assign('result', 'first', identifier='refresh-new', session_refresh=dict(
                protocol='result-review-refresh-v1', assignment_id=current['id']))
        self.assertEqual(rechecked.call_count, 1)
        self.assertNotIn(refreshed['id'], rechecked.call_args.args[0].records['review_assignment'])
        plan, inventory, state = session.read_bound_session(self.case.artifacts, refreshed)
        self.assertEqual(refreshed['slot_id'], current['slot_id'])
        self.assertTrue(state['carried_turns'])
        self.assertTrue(state['excerpts'])
        old_null = next(row for row in old_inventory['units'] if self.case.artifacts.read(row['artifact']) == b'null')
        new_null = next(row for row in inventory['units'] if self.case.artifacts.read(row['artifact']) == b'null')
        self.assertNotEqual(old_null['key'], new_null['key'])
        self.assertTrue(any(row['new_unit'] == new_null['handle'] for turn in state['carried_turns'] for row in turn['ranges']))
        self.assertEqual(state['inherited_requests'][0]['original_request_id'], 'still-needed')
        self.assertFalse(state['refresh_delta_delivered'])
        packet = protocol._read_json(self.case.artifacts, refreshed['packet'])
        self.assertEqual(packet['session_turn']['phase'], 'refresh_delta')
        carried = packet['session_turn']['carried_delivery']
        self.assertEqual(carried['protocol'], 'review-session-carry-v1')
        self.assertEqual(digest(protocol._read_json(self.case.artifacts, carried['artifact'])), carried['digest'])
        self.assertEqual(packet['session_turn']['carried_notes'], state['carried_notes'])
        self.assertTrue(all(row['kind'] == 'refresh_delta' for row in packet['session_turn']['plan']['now']))
        self.assertIn('exactory-result-refresh-carry-v1', refreshed['prompt']['parameters']['session_paragraphs'])
        with self.assertRaises(ResearchError):
            self.case.assign('result', 'first', identifier='refresh-fork', session_refresh=dict(
                protocol='result-review-refresh-v1', assignment_id=current['id']))
        self.assertTrue(session.authenticate_session_binding(self.case.read_records(), self.case.artifacts,
            refreshed, packet))
        from research_harness import review_session_v5_runtime as runtime
        from research_harness import review_session_dispatch as dispatch
        for binding in ({}, dict(protocol='unknown-transition'), dict(protocol='bar-source-completion-v1')):
            with self.assertRaises(ResearchError):
                dispatch.validate_transition(self.case.read_records(), self.case.artifacts, refreshed, binding)
        forged = copy.deepcopy(refreshed)
        carry_plan = protocol._read_json(self.case.artifacts, refreshed['session_chain']['carry_plan']['artifact'])
        carry_plan['allocation']['notes'] += 1
        forged['session_chain']['carry_plan'] = dict(digest=digest(carry_plan),
            artifact=protocol._put_json(self.case.artifacts, carry_plan))
        with self.assertRaises(ResearchError):
            runtime.transition_initial_state(self.case.read_records(), self.case.artifacts, forged, inventory, plan,
                protocol._read_json(self.case.artifacts, refreshed['session_chain']['logical']))
        with self.assertRaises(ResearchError):
            runtime.require_final_evidence(self.case.read_records(), self.case.artifacts, refreshed)
        final, saved = self.finish_review(refreshed, self.case.build_review_output('result'), 'refreshed-final')
        self.assertEqual(saved['assignment_id'], final['id'])
        self.assertTrue(session.authenticate_session_binding(self.case.read_records(), self.case.artifacts, refreshed, packet))

    def test_v4_refresh_carries_only_authenticated_structural_child_spans(self):
        from research_harness import review_session_v4 as old
        self.fixture.record_legacy_bars()
        self.case.expected['claim']['statement'] = 'A bounded structural claim. ' * 1500
        with patch.object(protocol, 'NEW_SESSION_RULES', (old.PROTOCOL,)):
            prior = self.case.assign('result', 'first', identifier='v4-origin')
        packet = protocol._read_json(self.case.artifacts, prior['packet'])
        self.assertTrue(packet['session_turn']['plan']['now'])
        invoke_codex(self.case, prior['id'], request_answer())
        self.case.expected['value']['purpose'] = 'A changed value case.'
        refreshed = self.case.assign('result', 'first', identifier='v4-refreshed', session_refresh=dict(
            protocol='result-review-refresh-v1', assignment_id=prior['id']))
        _, inventory, state = session.read_bound_session(self.case.artifacts, refreshed)
        self.assertTrue(inventory['carry_mappings'])
        ranges = [row for turn in state['carried_turns'] for row in turn['ranges']]
        self.assertTrue(ranges)
        self.assertTrue(any(row['old_path'] for row in ranges))
        self.assertTrue(session.authenticate_session_binding(self.case.read_records(), self.case.artifacts,
            refreshed, protocol._read_json(self.case.artifacts, refreshed['packet'])))

    def test_refresh_commit_recheck_refuses_before_writing_successor(self):
        from research_harness import review_result_refresh_v1 as refresh
        self.fixture.record_legacy_bars()
        current = self.case.assign('result', 'first', identifier='atomic-origin')
        invoke_codex(self.case, current['id'], request_answer())
        self.case.expected['value']['purpose'] = 'A new comparison.'
        before = self.case.store.snapshot()
        original = refresh.recheck_result_refresh
        calls = []
        def reject_competing(records, artifacts, assignment, prepared):
            original(records, artifacts, assignment, prepared)
            calls.append(records.records.read_revision())
            self.assertNotIn(assignment['id'], records.records['review_assignment'])
            raise ResearchError('review_carry_unverified', 'A competing successor prevents commit.')
        with patch.object(refresh, 'recheck_result_refresh', side_effect=reject_competing), self.assertRaises(ResearchError):
            self.case.assign('result', 'first', identifier='atomic-refused', session_refresh=dict(
                protocol='result-review-refresh-v1', assignment_id=current['id']))
        self.assertEqual(calls, [before['revision']])
        self.assertEqual(self.case.store.snapshot(), before)

    def test_bar_source_need_is_recorded_without_mutating_frozen_inventory(self):
        from research_harness import review_session_v5_runtime as runtime
        current = self.case.assign('bar', 'third', identifier='bar-wiring')
        _, before, _ = session.read_bound_session(self.case.artifacts, current)
        invoke_codex(self.case, current['id'], request_answer(requests=[dict(id='missing', kind='source_need',
            citation='An exact unlisted source.', version_id=None, depth='fulltext', reason='Establish the standard.')]))
        successor = self.case.assign('bar', 'third', identifier='bar-request', prior_assignment_id=current['id'])
        packet = protocol._read_json(self.case.artifacts, successor['packet'])
        status = next(row for row in packet['session_turn']['plan']['now'] if row.get('request_id') == 'missing')
        self.assertEqual(status['status'], 'source_identity_unresolved')
        invoke_codex(self.case, successor['id'], request_answer())
        ledger = runtime.bar_ledger(self.case.read_records(), self.case.artifacts, successor)
        self.assertFalse(ledger['requests'][0]['request_satisfied'])
        self.assertEqual(before, session.read_bound_session(self.case.artifacts, successor)[1])

    def test_bar_completion_carries_coverage_and_authenticates_historically(self):
        from research_harness import review_session_v5_runtime as runtime
        version = self.case.metadata(9)
        current = self.case.assign('bar', 'first', identifier='completion-origin')
        invoke_codex(self.case, current['id'], request_answer(requests=[dict(id='needed', kind='source_need',
            citation='The exact registered source.', version_id=version, depth='fulltext', reason='A decisive comparison.'),
            dict(id='abstract', kind='source', version_id=version, depth='abstract')]))
        prior = self.case.assign('bar', 'first', identifier='completion-unavailable', prior_assignment_id=current['id'])
        invoke_codex(self.case, prior['id'], request_answer())
        ledger = runtime.bar_ledger(self.case.read_records(), self.case.artifacts, prior)
        request = next(row for row in ledger['requests'] if row['request']['id'] == 'needed')
        self.assertTrue(request['request_complete'])
        self.assertFalse(request['request_satisfied'])
        self.case.capture(version, pdf_text='Newly supplied source text. References: none.')
        need = dict(origin='request', version_id=version, depth='fulltext', binding=dict(
            assignment_id=request['assignment_id'], attempt_id=request['attempt_id'],
            ledger_digest=digest(ledger), request_uid=request['request_uid']))
        completion = self.case.assign('bar', 'first', identifier='completion-new', session_refresh=dict(
            protocol='bar-source-completion-v1', assignment_id=prior['id'], needs=[need]))
        packet = protocol._read_json(self.case.artifacts, completion['packet'])
        self.assertIn('exactory-bar-source-completion-v1', completion['prompt']['parameters']['session_paragraphs'])
        self.assertEqual(packet['session_turn']['carried_delivery']['protocol'], 'review-session-carry-v1')
        _, inventory, state = session.read_bound_session(self.case.artifacts, completion)
        self.assertTrue(state['carried_turns'])
        logical = protocol._read_json(self.case.artifacts, completion['session_chain']['logical'])
        self.assertIn('source_completion', logical)
        self.assertNotIn('problem_evidence', logical)
        self.assertNotIn('problem_review_currency', logical)
        self.assertTrue(any(row['kind'] == 'fulltext' and row['required'] for row in inventory['units']))
        invoke_codex(self.case, completion['id'], request_answer())
        later = self.case.assign('bar', 'first', identifier='completion-later', prior_assignment_id=completion['id'])
        self.assertTrue(session.authenticate_session_binding(self.case.read_records(), self.case.artifacts,
            completion, packet))
        with self.assertRaises(ResearchError):
            self.case.assign('bar', 'first', identifier='completion-competing', session_refresh=dict(
                protocol='bar-source-completion-v1', assignment_id=prior['id'], needs=[need]))

    def test_result_final_records_interim_findings_and_delivers_shared_bodies_once(self):
        from research_harness import research_decisions as decisions
        self.fixture.record_legacy_bars()
        records = self.case.read_records()
        source = next(iter(records['source'].values()))
        search = dict(id='shared-native-search', queries=['exact query'], responses=[dict(source_id=source['id'])],
            dispositions=[dict(work='comparison', reason='A shared disposition.')])
        self.case.put('literature_search', search['id'], search)
        self.case.expected['openness_searches'] = [dict(formulation='form', search_digest=digest(search),
            search=search, sources=[source])]
        self.case.expected['assessment_evidence'] = [dict(kind='record', record_kind='literature_search',
            id=search['id'], digest=digest(search), record=search)]
        current = self.case.assign('result', 'first', identifier='integrated-result')
        delivered, phases = [], []
        reference = dict(kind='record', record_kind='problem_statement', id='statement-1', digest=digest(self.case.statement))
        concern = dict(id='comparison', claim='The comparison remains incomplete.', reason='A comparison is missing.',
            evidence=[reference], resolution_condition='Supply the comparison.')
        for number in range(20):
            packet = protocol._read_json(self.case.artifacts, current['packet'])
            if 'session_final' in packet:
                break
            binding = packet['session_turn']
            phases.append(binding['phase'])
            delivered.extend(row['unit'] for row in binding['plan']['now'] if 'unit' in row)
            answer = dict(schema_version=1, stage='objections', notes='Retain the concern.', objections=[concern],
                requests=[], settled_requests=[]) if binding['phase'] == 'objection' else request_answer()
            invoke_codex(self.case, current['id'], answer)
            self.assertTrue(protocol.assignment_state(self.case.read_records(), self.case.artifacts, current['id'])['ready'])
            current = self.case.assign('result', 'first', identifier='integrated-result-' + str(number), prior_assignment_id=current['id'])
        else:
            self.fail('The result chain never reached its final.')
        self.assertEqual(len(delivered), len(set(delivered)))
        self.assertLess(phases.index('objection'), phases.index('bulk'))
        output = self.case.build_review_output('result')
        from research_harness.review_refusal import evidence_arrays
        for references in evidence_arrays(output):
            references[:] = [copy.deepcopy(reference)]
        _, _, state = session.read_bound_session(self.case.artifacts, current)
        interim = state['interim_objections'][0]
        output['value']['objection_findings'] = [dict(id=interim['id'], status='continuing',
            reason='The supplied evidence does not resolve it.', evidence=[reference])]
        output['objections'] = [{key: interim[key] for key in ('id', 'claim', 'reason', 'evidence', 'resolution_condition')}]
        from research_harness import review_composition as composition
        for number in range(10):
            packet = protocol._read_json(self.case.artifacts, current['packet'])
            binding = session.read_session_binding(packet)
            if 'page' in binding:
                envelope = session.build_composition_packet(self.case.artifacts, current, packet)
                rule = composition.find_rule('result', envelope)
                pages, _ = composition.split_output(rule, envelope, output, [binding['page']['targets']])
                answer = pages[0]['output']
            elif 'closing' in binding:
                envelope = session.build_composition_packet(self.case.artifacts, current, packet)
                rule = composition.find_rule('result', envelope)
                _, answer = composition.split_output(rule, envelope, output, [[]])
            else:
                answer = output
            invoke_codex(self.case, current['id'], answer)
            self.assertTrue(protocol.assignment_state(self.case.read_records(), self.case.artifacts, current['id'])['ready'],
                self.case.read_records().get('review_output_refusal'))
            if 'closing' in binding or 'page' not in binding:
                break
            current = self.case.assign('result', 'first', identifier='integrated-final-' + str(number), prior_assignment_id=current['id'])
        from research_harness.review_composite import read_final_output
        output, _ = read_final_output(self.case.read_records(), self.case.artifacts, current)
        accepted = protocol.assignment_state(self.case.read_records(), self.case.artifacts, current['id'])
        self.assertTrue(accepted['ready'], accepted)
        saved = self.case.mutate(decisions.record_value_review, dict(output, id='integrated-review',
            dossier_id=None, assignment_id=current['id']))['result']
        self.assertEqual(saved['payload']['value']['objection_findings'][0]['id'], interim['id'])
        from research_harness.review_session_v5_runtime import AuthenticatedState
        records = self.case.read_records()
        accepted = AuthenticatedState(records).authenticate_carry_state(self.case.artifacts, current['id'], self.case.store.revision)
        self.assertTrue(accepted['completed'])
        altered = copy.deepcopy(saved)
        altered['payload']['value']['reason'] = 'An unobserved replacement assessment.'
        self.case.put('value_review', saved['id'], altered)
        with self.assertRaises(ResearchError):
            AuthenticatedState(self.case.read_records()).authenticate_carry_state(
                self.case.artifacts, current['id'], self.case.store.revision)

    def test_bar_final_freezes_ledger_projects_limits_and_reassesses_material_objections(self):
        from research_harness import review_session_v5_runtime as runtime
        version = self.case.metadata(13)
        context = self.case.deliver_supporting('first')
        root = self.case.assign('bar', 'first', identifier='ledger-root', **context)
        invoke_codex(self.case, root['id'], request_answer(requests=[dict(id='unread', kind='source_need',
            citation='An exact registered comparison.', version_id=version, depth='fulltext', reason='Check the comparison.')]))
        current = self.case.assign('bar', 'first', identifier='ledger-request', prior_assignment_id=root['id'])
        output = self.case.build_review_output('bar')
        output['objections'] = [dict(id='bar-gap', claim='The field comparison remains uncertain.',
            reason='The delivered evidence leaves a scientific gap.', evidence=[self.case.supporting],
            resolution_condition='Establish the scientific comparison.')]
        final, saved = self.finish_review(current, output, 'bar-first')
        self.assertIn('bar_delivery', saved)
        ledger = protocol._read_json(self.case.artifacts, saved['bar_delivery']['artifact'])
        self.assertEqual(saved['bar_delivery']['digest'], digest(ledger))
        self.assertTrue(ledger['requests'][0]['request_complete'])
        self.assertFalse(ledger['requests'][0]['request_satisfied'])
        from research_harness import bar_sources, research_decisions as decisions
        with patch.object(protocol, 'NEW_SESSION_RULES', (bar_sources.PROTOCOL_V3,)):
            second = self.case.assign('bar', 'second', identifier='bar-second', **self.case.deliver_supporting('second'))
            second_output = self.case.build_review_output('bar')
            invoke_codex(self.case, second['id'], second_output)
            self.case.mutate(decisions.record_value_review, dict(second_output, id='review-bar-second',
                dossier_id=None, assignment_id=second['id']))
        result = self.case.assign('result', 'first', identifier='limits-result')
        _, inventory, _ = session.read_bound_session(self.case.artifacts, result)
        limits = inventory['scientific_fields']['bar_delivery_limits']
        self.assertEqual(limits[0]['bar_delivery_limits'], ledger)
        self.case.capture(version, pdf_text='A newly supplied decisive comparison. References: none.')
        request = ledger['requests'][0]
        need = dict(origin='request', version_id=version, depth='fulltext', binding=dict(
            assignment_id=request['assignment_id'], attempt_id=request['attempt_id'], ledger_digest=digest(ledger),
            request_uid=request['request_uid']))
        completion = self.case.assign('bar', 'first', identifier='ledger-completion', session_refresh=dict(
            protocol='bar-source-completion-v1', assignment_id=final['id'], needs=[need]))
        logical = protocol._read_json(self.case.artifacts, completion['session_chain']['logical'])
        earlier = logical['source_completion']['material_objections'][0]
        continued = self.case.build_review_output('bar')
        continued['value']['objection_findings'] = [dict(id=earlier['id'], status='continuing',
            reason='Acquisition does not resolve the scientific gap.', evidence=[self.case.supporting])]
        continued['objections'] = [{key: earlier[key] for key in ('id', 'claim', 'reason', 'evidence', 'resolution_condition')}]
        completed, recorded = self.finish_review(completion, continued, 'bar-completed')
        self.assertEqual(recorded['payload']['value']['objection_findings'][0]['status'], 'continuing')
        self.assertEqual(protocol._read_json(self.case.artifacts, saved['bar_delivery']['artifact']), ledger)


class NormalizedContractTests(unittest.TestCase):
    def setUp(self):
        from test_us2_objection_turn import ObjectionTurnTests
        from research_harness import review_prompt_paragraphs as paragraphs
        self.fixture = ObjectionTurnTests()
        self.fixture.setUp()
        self.addCleanup(self.fixture.doCleanups)
        self.artifacts, self.route = self.fixture.artifacts, self.fixture.route
        self.inventory, self.state, self.plan = self.fixture.inventory, self.fixture.state, self.fixture.plan
        self.plan['response_contract'] = session.RESPONSE_CONTRACT
        self.source = 'Cafe\u0301\t  and \ufb03 ligature. A sufficiently long quotation.'
        import unicodedata
        self.quote = unicodedata.normalize('NFKC', self.source).replace('\t  ', ' ')
        unit = self.inventory['units'][0]
        artifact = self.artifacts.put(self.source.encode(), 'text/plain')
        unit.update(artifact=artifact, sha256=artifact['sha256'], characters=len(self.source))
        self.plan['prompt_contracts'] = dict(protocol=paragraphs.PROMPT_CONTRACTS_PROTOCOL,
            paragraph_versions=[paragraphs.NORMALIZED_QUOTES_CONTRACT])
        self.assignment = dict(id='normalized', role='bar', route_id='route', subject=dict(kind='problem'),
            prompt=dict(parameters={paragraphs.PARAMETER: [paragraphs.NORMALIZED_QUOTES_CONTRACT]}),
            capacity_plan=dict(self.fixture.members['capacity_plan'], digest=digest(self.plan),
                artifact=protocol._put_json(self.artifacts, self.plan)))

    def bind(self):
        from research_harness import review_prompt_paragraphs as paragraphs
        self.assignment['session_chain'] = dict(inventory=protocol._put_json(self.artifacts, self.inventory),
            state=protocol._put_json(self.artifacts, self.state))
        packet = self.fixture.packet()
        self.assignment['prompt'] = session.build_turn_prompt('bar', 'request', packet['session_turn']['capacity'],
            orchestration='problem_creation', paragraphs={paragraphs.PARAMETER: [paragraphs.NORMALIZED_QUOTES_CONTRACT]})
        return packet

    def test_p2_4_normalized_excerpt_preserves_original_bytes_and_mismatch_diagnostic(self):
        import hashlib
        packet = self.bind()
        output = request_answer(excerpts=[dict(unit='u1', text=self.quote, purpose='Keep the statement.', targets=['t1'])])
        session.validate_request_output(self.artifacts, self.assignment, packet, output)
        row = packet['session_turn']['plan']['now'][0]
        observation = dict(number=1, assignment_id='normalized', attempt_id='raw', assignment=self.assignment,
            deliveries=[dict(row, text=self.source)], output=output)
        entry = session.project_session_turn(self.inventory, observation)['excerpts'][0]
        self.assertEqual((entry['text'], entry['start'], entry['end']), (self.source, 0, len(self.source)))
        self.assertEqual(entry['sha256'], hashlib.sha256(self.source.encode()).hexdigest())
        output['excerpts'][0]['text'] = self.quote[:-1] + '!'
        with self.assertRaises(ResearchError) as caught:
            session.validate_request_output(self.artifacts, self.assignment, packet, output)
        self.assertTrue(caught.exception.message.startswith('The excerpt at /excerpts/0/text does not match'))
        self.assertEqual(caught.exception.details['matching_prefix_characters'], len(self.quote) - 1)

    def test_p2_4_passage_misses_precede_settlement_and_enforce_exact_recovery(self):
        from research_harness import review_text_matching as matching
        for number in range(3):
            packet = self.bind()
            request = dict(id='missing-' + str(number), kind='passage', unit='u4',
                anchor='Distinct absent anchor %d.' % number, characters=100)
            output = request_answer(requests=[request])
            if number == 2:
                with self.assertRaises(ResearchError) as caught:
                    session.validate_request_output(self.artifacts, self.assignment, packet, output)
                details = caught.exception.details
                self.assertEqual(details['consecutive_passage_misses'], 2)
                self.assertEqual(details['limit'], 2)
                self.assertTrue(details['recovery'])
                self.assertEqual(caught.exception.message, matching.CONSECUTIVE_ANCHOR_MISS_ERR_MSG.format(**details))
                break
            session.validate_request_output(self.artifacts, self.assignment, packet, output)
            self.state['pending_requests'] = [dict(request, status='pending')]
            self.state['requests'].append(self.state['pending_requests'][0])
            response = self.bind()
            rows, evidence, _ = session._pack_session_deliveries(self.artifacts, self.route, self.inventory,
                self.state, self.plan, 10000)
            status = next(row for row in rows if row.get('request_id') == request['id'])
            self.assertEqual(status['status'], 'not_found')
            response['session_turn']['plan']['now'] = [status]
            response['evidence'] = [dict(content='{}')]
            repeated = request_answer(requests=[dict(request, id='again', anchor=request['anchor'].replace(' ', '\t '))])
            with self.assertRaises(ResearchError) as caught:
                session.validate_request_output(self.artifacts, self.assignment, response, repeated)
            self.assertEqual(caught.exception.message, matching.REPEATED_ANCHOR_MISS_ERR_MSG.format(**caught.exception.details))
            observation = dict(number=number + 1, assignment_id='normalized', attempt_id='raw',
                deliveries=[], request_statuses=[status], output=request_answer(settled_requests=[request['id']]),
                completed_list_requests=[request['id']])
            rebuilt = session.build_session_state(self.inventory, [observation], self.route, self.plan,
                initial_state=self.state)['state']
            self.state.clear()
            self.state.update(rebuilt)
            self.assertEqual(self.state['consecutive_passage_misses'], number + 1)
            self.assertEqual(self.state['pending_requests'], [])
        found = dict(id='found', kind='passage', unit='u1', anchor=self.quote, characters=len(self.source))
        self.assertEqual(session.request_intervals(self.artifacts, self.inventory['units'][0], found), [[0, len(self.source)]])
        self.state['requests'].append(dict(found, status='pending'))
        self.state['pending_requests'] = [self.state['requests'][-1]]
        rows, evidence, _ = session._pack_session_deliveries(self.artifacts, self.route, self.inventory,
            self.state, self.plan, 10000)
        row, body = next((row, body) for row, body in zip(rows, evidence) if row.get('request_id') == 'found')
        self.assertEqual(body['content'], self.source)
        observation = dict(number=4, assignment_id='normalized', attempt_id='found',
            deliveries=[dict(row, text=body['content'])], output=request_answer())
        rebuilt = session.build_session_state(self.inventory, [observation], self.route, self.plan,
            initial_state=self.state)['state']
        self.assertEqual(rebuilt['consecutive_passage_misses'], 0)
        self.assertEqual(len(rebuilt['passage_misses']), 2)

    def test_p2_6_collector_validates_all_non_size_rules_and_closes_objection_stage(self):
        from research_harness import review_output_correction as correction
        packet = self.bind()
        answer = request_answer(notes='n' * (packet['session_turn']['allowances']['notes'] + 1))
        failures = correction.collect_failures({}, self.artifacts, self.assignment, packet, answer)
        self.assertEqual([row['path'] for row in failures], ['/notes'])
        invalid = dict(answer, requests=[dict(id='bad', kind='unit', unit='unknown')])
        with self.assertRaises(ResearchError):
            correction.collect_failures({}, self.artifacts, self.assignment, packet, invalid)
        excerpt = dict(unit='u1', text=self.quote, purpose='p' * (session.PURPOSE_CHARACTERS + 1), targets=['t1'])
        failures = correction.collect_failures({}, self.artifacts, self.assignment, packet,
            request_answer(excerpts=[excerpt]))
        self.assertEqual([row['path'] for row in failures], ['/excerpts/0/purpose'])
        final = copy.deepcopy(packet)
        final['session_final'] = final.pop('session_turn')
        final['session_final']['page'] = dict(targets=['t1'])
        final['session_final']['request_allowances'] = final['session_final']['allowances']
        records = dict(review_route={'route': self.route})
        failures = correction.collect_failures(records, self.artifacts, self.assignment, final, answer)
        self.assertEqual([row['path'] for row in failures], ['/notes'])
        with self.assertRaises(ResearchError):
            correction.collect_failures(records, self.artifacts, self.assignment, final,
                request_answer(excerpts=[dict(excerpt, purpose='Short purpose.')]))
        with self.assertRaises(ResearchError):
            correction.collect_failures({}, self.artifacts, self.assignment, packet, dict(schema_version=1,
                stage='objections', notes=answer['notes'], objections=[], requests=[], settled_requests=[]))

    def test_p2_7_repeated_request_while_pending_keeps_first_acceptance_only(self):
        from research_harness import review_session_v5_runtime as runtime
        req = dict(id='r-dup', kind='unit', unit='u1')
        plan = copy.deepcopy(self.plan)
        plan['allocation']['session_source_rows'] = True
        obs1 = dict(number=1, assignment_id='a1', attempt_id='t1', deliveries=[],
                    output=request_answer(requests=[req]), raw_output=request_answer(requests=[req]))
        s1 = session.build_session_state(self.inventory, [obs1], self.route, plan, initial_state=self.state)['state']
        obs2 = dict(number=2, assignment_id='a2', attempt_id='t2', deliveries=[],
                    output=request_answer(requests=[req]), raw_output=request_answer(requests=[req]))
        s2 = session.build_session_state(self.inventory, [obs2], self.route, plan, initial_state=s1)['state']
        self.assertEqual([r['status'] for r in s2['requests'] if r['id'] == 'r-dup'], ['pending', 'repeated'])
        obs3 = dict(number=3, assignment_id='a3', attempt_id='t3',
                    deliveries=[dict(unit='u1', part=1, start=0, end=len(self.source), characters=len(self.source),
                                     text=self.source, request_id='r-dup', request_kind='unit',
                                     request_complete=True, status='delivered')],
                    output=request_answer(), raw_output=request_answer())
        s3 = session.build_session_state(self.inventory, [obs3], self.route, plan, initial_state=s2)['state']
        self.assertEqual([r['status'] for r in s3['requests'] if r['id'] == 'r-dup'], ['delivered', 'repeated'])
        self.assertEqual(runtime.accepted_requests(obs1, s3), [req])
        self.assertEqual(runtime.accepted_requests(obs2, s3), [])

    def test_p2_3_inherited_pending_source_without_prior_capture_resolves_successor_target(self):
        import hashlib
        from research_harness import review_bar_delivery_v1 as bar_delivery
        from research_harness.evidence import digest
        text = 'Acquired full text for inherited request.'
        ref = self.artifacts.put(text.encode('utf-8'), 'text/plain; charset=utf-8')
        sha = hashlib.sha256(text.encode('utf-8')).hexdigest()
        req = dict(id='need-1', kind='source', version_id='arxiv:2601.99999v1', depth='fulltext')
        uid = digest(['prior-a', 'prior-t', 'need-1'])
        unit = dict(handle='u-new', kind='fulltext', representation='fulltext', artifact=ref,
                    sha256=sha, characters=len(text), required_display=[],
                    identity=dict(version_id='arxiv:2601.99999v1', source_id='src-new'))
        inherited = dict(
            request_uid=uid, origin_assignment_id='prior-a', origin_attempt_id='prior-t',
            origin_output_digest='0' * 64, original_inventory_digest='1' * 64,
            original_request=req, current_mapping=None, processing_status='pending',
            request_satisfied=False, settlement_provenance=None,
        )
        out = dict(requests=[], settled_requests=[])
        view = dict(
            inventory=dict(units=[unit]),
            state=dict(inherited_requests=[inherited]),
            carried_delivery=[],
            display_coverage=[],
            observations=[dict(
                assignment_id='comp-1', attempt_id='att-1',
                request_digest='2' * 64, output_digest=digest(out), output=out,
                deliveries=[dict(request_id='need-1', unit='u-new', start=0, end=len(text),
                                 sha256=sha, status='delivered', request_complete=True)],
            )],
        )
        bar_assignment = dict(self.assignment, role='bar', reviewer_id='r1', author_id='a1',
                              dossier_id='d1', slot_id='slot-1')
        ledger = bar_delivery._ledger(self.artifacts, bar_assignment, view)
        entry = ledger['requests'][0]
        self.assertEqual(entry['status'], 'delivered')
        self.assertTrue(entry['request_complete'])
        self.assertTrue(entry['request_satisfied'])
        self.assertTrue(entry['whole_source_delivered'])
        # already_delivered without prior coverage must still fail coverage validation.
        bad_view = copy.deepcopy(view)
        bad_view['observations'][0]['deliveries'] = [
            dict(request_id='need-1', status='already_delivered', request_complete=True)
        ]
        with self.assertRaises(ResearchError):
            bar_delivery._ledger(self.artifacts, bar_assignment, bad_view)
        # Terminal historical pending=False entry keeps its historical outcome unchanged.
        term_view = copy.deepcopy(view)
        term_view['state']['inherited_requests'][0].update(processing_status='terminal', request_satisfied=False)
        term_view['observations'] = []
        term_view['predecessor_delivery'] = dict(requests=[dict(
            request_uid=uid, status='unavailable', request_satisfied=False, whole_source_delivered=False,
        )])
        term_ledger = bar_delivery._ledger(self.artifacts, bar_assignment, term_view)
        self.assertEqual(term_ledger['requests'][0]['status'], 'unavailable')
        self.assertFalse(term_ledger['requests'][0]['request_satisfied'])
        self.assertEqual(term_ledger['requests'][0]['targets'], [])

    def test_p2_3_resolved_citation_only_source_need_plans_packs_and_verifies_ledger(self):
        import hashlib
        from research_harness import review_bar_delivery_v1 as bar_delivery, review_session_v5_runtime as runtime
        from research_harness.evidence import digest
        text = 'Acquired full text for resolved citation-only request. ' * 20
        ref = self.artifacts.put(text.encode('utf-8'), 'text/plain; charset=utf-8')
        sha = hashlib.sha256(text.encode('utf-8')).hexdigest()
        req = dict(id='need-cit', kind='source_need', version_id=None, depth='fulltext',
                   citation='Smith (2024), Theorem 1', reason='Verify exact statement.')
        uid = digest(['prior-a', 'prior-t', 'need-cit'])
        predecessor_delivery = dict(requests=[dict(
            request_uid=uid, status='source_identity_unresolved',
            request_satisfied=False, whole_source_delivered=False,
        )])
        completion_needs = [dict(
            origin='request',
            binding=dict(request_uid=uid, ledger_digest=digest(predecessor_delivery)),
            version_id='arxiv:2601.77777v1',
            depth='fulltext',
        )]
        unit = dict(handle='u-cit', kind='fulltext', representation='fulltext', artifact=ref,
                    sha256=sha, characters=len(text), required_display=[], label='Smith 2024',
                    identity=dict(version_id='arxiv:2601.77777v1', source_id='src-cit'))
        inherited = dict(
            request_uid=uid, origin_assignment_id='prior-a', origin_attempt_id='prior-t',
            origin_output_digest='0' * 64, original_inventory_digest='1' * 64,
            original_request=req, current_mapping=None, processing_status='pending',
            request_satisfied=False, settlement_provenance=None,
        )
        state = copy.deepcopy(self.state)
        state['inherited_requests'] = [inherited]
        state['pending_requests'] = [dict(req, status='pending', request_uid=uid)]
        state['requests'] = [dict(req, status='pending', request_uid=uid)]
        inventory = dict(copy.deepcopy(self.inventory), units=[unit])
        bar_assignment = dict(self.assignment, id='comp-1', role='bar', reviewer_id='r1', author_id='a1',
                              dossier_id='d1', slot_id='slot-1')
        view = dict(
            assignment_id='comp-1', inventory=inventory, state=state, observations=[],
            predecessor_delivery=predecessor_delivery, completion_needs=completion_needs,
            carried_delivery=[], display_coverage=[], material_objections=[],
            blind_context={}, standard=None, last_recorded_bar_assignment_id=None,
            completed=False, settled=True, head_assignment_id='comp-1',
            successor_assignment_id=None, revision=1,
        )
        records = dict(review_assignment={'comp-1': bar_assignment}, review_route={'route': self.route})
        planned = bar_delivery.plan_bar_source_request(
            records, self.artifacts, bar_assignment, req, read_session=lambda *a, **k: copy.deepcopy(view))
        self.assertEqual(planned['status'], 'pending')
        self.assertIsNone(planned['request']['version_id'])
        self.assertEqual(planned['deliveries'], [dict(unit='u-cit', ranges=[[0, len(text)]])])
        # Turn-1 admission via prepare_session_assignment with slot passed separately (no value['slot_id']).
        logical = dict(role='bar', source_completion=dict(bar_delivery=predecessor_delivery, needs=completion_needs))
        turn1_value = {k: v for k, v in bar_assignment.items() if k != 'slot_id'}
        from unittest import mock
        captured_plans = {}
        admission_stub = dict(
            logical_packet=logical,
            bodies={},
            inventory=dict(inventory=inventory, bodies={sha: text.encode('utf-8')}),
            capacity_members=dict(capacity_plan=bar_assignment['capacity_plan']),
            capacity_plan=self.plan,
        )
        class _StopAfterCapture(Exception):
            pass
        def spy_build(*args, **kwargs):
            captured_plans['bar_request_plans'] = kwargs.get('bar_request_plans')
            raise _StopAfterCapture()
        with mock.patch.object(session, 'prospective_logical_packet', return_value=logical), \
             mock.patch.object(session, 'check_v5_admission', return_value=admission_stub), \
             mock.patch.object(runtime, 'prepare_transition', return_value=None), \
             mock.patch.object(session, 'build_initial_session_state', return_value=copy.deepcopy(state)), \
             mock.patch.object(session, 'build_session_packet', side_effect=spy_build):
            with self.assertRaises(_StopAfterCapture):
                session.prepare_session_assignment(
                    records, self.artifacts, turn1_value, self.route, 1, logical=logical, slot='slot-1')
        self.assertEqual(captured_plans['bar_request_plans']['need-cit'], planned)
        # Packing succeeds via bar_request_plans and via _resolved_source_versions fallback,
        # marking the complete delivery request_complete=True so state advances directly to final.
        out = dict(requests=[], settled_requests=[])
        for extra in (
            dict(_bar_request_plans={'need-cit': planned}),
            dict(_resolved_source_versions=session._resolved_source_versions_for_logical(logical, state)),
        ):
            rows, evidence, _ = session._pack_session_deliveries(
                self.artifacts, self.route, inventory, dict(state, **extra), self.plan, 10000)
            delivered_row = next(row for row in rows if row.get('request_id') == 'need-cit')
            self.assertEqual(delivered_row['unit'], 'u-cit')
            self.assertEqual(delivered_row['characters'], len(text))
            self.assertTrue(delivered_row['request_complete'])
            self.assertTrue(evidence)
            rebuilt = session.build_session_state(
                inventory,
                [dict(number=1, assignment_id='comp-1', attempt_id='att-1',
                      deliveries=[dict(delivered_row, text=evidence[0]['content'])],
                      output=request_answer())],
                self.route, self.plan, initial_state=state)['state']
            self.assertEqual(rebuilt['pending_requests'], [])
            self.assertEqual(session.next_session_phase('bar', inventory, rebuilt), 'final')
            # Partial delivery under a smaller allowance stays incomplete.
            full_charge = session.capacity.measure_capacity_value(
                self.route, dict(row=delivered_row, evidence=evidence[0]))
            short_rows, _, _ = session._pack_session_deliveries(
                self.artifacts, self.route, inventory, dict(state, **extra), self.plan, full_charge - 200)
            short_delivered = [row for row in short_rows if row.get('request_id') == 'need-cit' and 'unit' in row]
            self.assertTrue(short_delivered)
            self.assertLess(sum(row['characters'] for row in short_delivered), len(text))
            self.assertFalse(short_delivered[-1]['request_complete'])
        # Ledger accepts the actual packed delivery row while preserving original version_id=None provenance.
        packed_rows, _, _ = session._pack_session_deliveries(
            self.artifacts, self.route, inventory, dict(state, _bar_request_plans={'need-cit': planned}), self.plan, 10000)
        packed_row = next(row for row in packed_rows if row.get('request_id') == 'need-cit')
        done_view = copy.deepcopy(view)
        done_view['observations'] = [dict(
            assignment_id='comp-1', attempt_id='att-1',
            request_digest='2' * 64, output_digest=digest(out), output=out,
            deliveries=[dict(request_id=packed_row['request_id'], unit=packed_row['unit'],
                             start=packed_row['start'], end=packed_row['end'],
                             sha256=packed_row['sha256'], status='delivered',
                             request_complete=packed_row['request_complete'])],
        )]
        ledger = bar_delivery._ledger(self.artifacts, bar_assignment, done_view)
        entry = ledger['requests'][0]
        self.assertIsNone(entry['request']['version_id'])
        self.assertEqual(entry['status'], 'delivered')
        self.assertTrue(entry['request_satisfied'])
        self.assertTrue(entry['whole_source_delivered'])
        # Resolved version missing from inventory maps to unavailable (not source_identity_unresolved).
        missing_view = copy.deepcopy(view)
        missing_view['inventory'] = dict(inventory, units=[])
        missing_plan = bar_delivery.plan_bar_source_request(
            records, self.artifacts, bar_assignment, req, read_session=lambda *a, **k: copy.deepcopy(missing_view))
        self.assertEqual(missing_plan['status'], 'unavailable')
        bad_unresolved = copy.deepcopy(missing_view)
        bad_unresolved['observations'] = [dict(
            assignment_id='comp-1', attempt_id='att-1',
            request_digest='2' * 64, output_digest=digest(out), output=out,
            deliveries=[dict(request_id='need-cit', status='source_identity_unresolved', request_complete=True)],
        )]
        with self.assertRaises(ResearchError):
            bar_delivery._ledger(self.artifacts, bar_assignment, bad_unresolved)
        missing_ledger = bar_delivery._ledger(self.artifacts, bar_assignment, missing_view)
        self.assertEqual(missing_ledger['sources'][0]['reason'], 'source_unavailable')
        # Mismatched ledger_digest does not resolve the citation-only request.
        forged_view = copy.deepcopy(view)
        forged_view['completion_needs'][0]['binding']['ledger_digest'] = 'f' * 64
        forged_plan = bar_delivery.plan_bar_source_request(
            records, self.artifacts, bar_assignment, req, read_session=lambda *a, **k: copy.deepcopy(forged_view))
        self.assertEqual(forged_plan['status'], 'source_identity_unresolved')

    def test_p2_3_subsequent_completion_preserves_satisfied_inherited_request_without_prior_capture(self):
        import hashlib
        from research_harness import (
            review_bar_delivery_v1 as bar_delivery,
            review_session_carry_v1 as carry,
            review_session_v5_runtime as runtime,
        )
        from research_harness.evidence import digest
        text = 'Acquired full text preserved across chained source completions.'
        ref = self.artifacts.put(text.encode('utf-8'), 'text/plain; charset=utf-8')
        sha = hashlib.sha256(text.encode('utf-8')).hexdigest()
        req_ok = dict(id='need-ok', kind='source_need', version_id=None, depth='fulltext',
                      citation='Jones (2025), Lemma 2', reason='Check hypothesis.')
        req_miss = dict(id='need-miss', kind='source', version_id='arxiv:2601.88888v1', depth='fulltext')
        uid_ok = digest(['orig-a', 'orig-t', 'need-ok'])
        uid_miss = digest(['orig-a', 'orig-t', 'need-miss'])
        orig_ledger = dict(requests=[
            dict(request_uid=uid_ok, status='source_identity_unresolved',
                 request_satisfied=False, whole_source_delivered=False),
            dict(request_uid=uid_miss, status='unavailable',
                 request_satisfied=False, whole_source_delivered=False),
        ])
        completion_needs = [dict(
            origin='request',
            binding=dict(request_uid=uid_ok, ledger_digest=digest(orig_ledger)),
            version_id='arxiv:2601.55555v1',
            depth='fulltext',
        )]
        unit = dict(handle='u-ok', kind='fulltext', representation='fulltext', artifact=ref,
                    sha256=sha, characters=len(text), required_display=[], label='Jones 2025',
                    identity=dict(version_id='arxiv:2601.55555v1', source_id='src-ok'))
        inventory = dict(copy.deepcopy(self.inventory), units=[unit])
        inherited_ok = dict(
            original_request_id='need-ok', request_uid=uid_ok, origin_assignment_id='orig-a',
            origin_attempt_id='orig-t', origin_protocol=session.PROTOCOL,
            origin_output_digest='0' * 64, original_inventory_digest='1' * 64,
            original_request=req_ok, current_mapping=None, remaining_intervals=[],
            processing_status='pending', status='pending', request_satisfied=False,
            request_complete=False, settlement_provenance=None,
        )
        inherited_miss = dict(
            original_request_id='need-miss', request_uid=uid_miss, origin_assignment_id='orig-a',
            origin_attempt_id='orig-t', origin_protocol=session.PROTOCOL,
            origin_output_digest='0' * 64, original_inventory_digest='1' * 64,
            original_request=req_miss, current_mapping=None, remaining_intervals=[],
            processing_status='pending', status='pending', request_satisfied=False,
            request_complete=False, settlement_provenance=None,
        )
        state = copy.deepcopy(self.state)
        state['inherited_requests'] = [inherited_ok, inherited_miss]
        state['requests'] = [
            dict(req_ok, request_uid=uid_ok, status='delivered'),
            dict(req_miss, request_uid=uid_miss, status='unavailable'),
        ]
        state['pending_requests'] = []
        state['deliveries'] = [dict(unit='u-ok', part=1, start=0, end=len(text), characters=len(text),
                                    sha256=sha, request_id='need-ok', status='delivered', request_complete=True)]
        logical = dict(role='bar', source_completion=dict(bar_delivery=orig_ledger, needs=completion_needs))
        prior = dict(
            self.assignment, id='comp-1', role='bar', reviewer_id='r1', author_id='a1',
            dossier_id='d1', slot_id='slot-1', recorded_revision=5,
            prompt=dict(parameters=dict(source_rules=session.PROTOCOL, response_contract=session.RESPONSE_CONTRACT)),
            session_chain=dict(
                first_assignment_id='comp-1', turn=1,
                inventory=protocol._put_json(self.artifacts, inventory),
                logical=protocol._put_json(self.artifacts, logical),
                state=protocol._put_json(self.artifacts, state),
            ),
        )
        out = dict(requests=[], settled_requests=[])
        comp1_ledger = bar_delivery._ledger(self.artifacts, prior, dict(
            inventory=inventory, state=state, carried_delivery=[], display_coverage=[],
            predecessor_delivery=orig_ledger, completion_needs=completion_needs,
            observations=[dict(
                assignment_id='comp-1', attempt_id='att-1',
                request_digest='2' * 64, output_digest=digest(out), output=out,
                deliveries=[dict(request_id='need-ok', unit='u-ok', start=0, end=len(text),
                                 sha256=sha, status='delivered', request_complete=True),
                            dict(request_id='need-miss', status='unavailable', request_complete=True)],
            )],
        ))
        by_id_1 = {row['request']['id']: row for row in comp1_ledger['requests']}
        self.assertTrue(by_id_1['need-ok']['request_satisfied'])
        self.assertTrue(by_id_1['need-ok']['whole_source_delivered'])
        self.assertFalse(by_id_1['need-miss']['request_satisfied'])
        records = dict(
            review_assignment={'comp-1': prior},
            review_attempt={},
            review_route={'route': self.route},
            source_version={'arxiv:2601.55555v1': dict(id='arxiv:2601.55555v1', source_id='src-ok', artifact=ref)},
            value_review={},
        )
        from unittest import mock
        with mock.patch.object(runtime, 'at_revision', return_value=(records, self.artifacts)), \
             mock.patch.object(runtime, 'authenticate_frozen_sources', return_value=None), \
             mock.patch.object(runtime, 'selected_observations', return_value=[]):
            snapshot = runtime.AuthenticatedState(records, prior).authenticate_carry_state(self.artifacts, 'comp-1', 5)
        mapped, _ = carry._requests(snapshot, {}, {}, [], [], inventory)
        comp2 = dict(prior, id='comp-2')
        comp2_ledger = bar_delivery._ledger(self.artifacts, comp2, dict(
            inventory=inventory,
            state=dict(inherited_requests=mapped),
            carried_delivery=[],
            display_coverage=[],
            predecessor_delivery=comp1_ledger,
            completion_needs=[],
            observations=[],
        ))
        by_id_2 = {row['request']['id']: row for row in comp2_ledger['requests']}
        self.assertTrue(by_id_2['need-ok']['historical_terminal'])
        self.assertTrue(by_id_2['need-ok']['request_complete'])
        self.assertTrue(by_id_2['need-ok']['request_satisfied'])
        self.assertTrue(by_id_2['need-ok']['whole_source_delivered'])
        self.assertTrue(by_id_2['need-ok']['inherited_outcome']['request_satisfied'])
        self.assertTrue(by_id_2['need-miss']['historical_terminal'])
        self.assertFalse(by_id_2['need-miss']['request_satisfied'])


if __name__ == '__main__':
    unittest.main()
