"""Small offline regressions for result phases and required-media admission."""

from __future__ import annotations

import base64
import copy
import importlib
from pathlib import Path
import tempfile
import unittest

from research_harness import cli, review_protocol as protocol, review_route_capacity as capacity
from research_harness.artifacts import ArtifactStore
from research_harness.evidence import digest
from v7_capacity_fixtures import build_route
from test_research_binary_pdf import authored_pdf


def session_module():
    name = 'research_harness.review_session_v5'
    return importlib.import_module(name)


def request_answer(**changes):
    return dict(dict(schema_version=1, stage='request', notes='Retained notes.', excerpts=[],
                     requests=[], settled_requests=[]), **changes)


class ObjectionTurnTests(unittest.TestCase):
    def setUp(self):
        self.session = session_module()
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.artifacts = ArtifactStore(Path(temporary.name))
        self.route = build_route(effort='xhigh')
        self.logical = dict(protocol=protocol._PROBLEM_PROTOCOL, role='result',
                            subject=dict(kind='problem'), reviewer_id='first')
        units = []
        for handle, phase, text in [('u1', 'core', 'First core.'), ('u2', 'core', 'Second core.'),
                                     ('u3', 'bulk', 'Required bulk.'), ('u4', 'bulk', 'Requested source.')]:
            artifact = self.artifacts.put(text.encode(), 'text/plain')
            units.append(dict(handle=handle, kind='artifact', phase=phase, identity=dict(sha256=artifact['sha256']),
                              artifact=artifact, sha256=artifact['sha256'], characters=len(text), label=handle,
                              required=handle != 'u4'))
        self.inventory = dict(protocol=self.session.PROTOCOL, units=units,
                              logical_fields=self.logical, targets=[dict(handle='t1', id='A1', label='A1')])
        frames = {kind: dict(instructions=2000, bindings=1000) for kind in ('request', 'final')}
        members = capacity.prepare_assignment_capacity({}, self.artifacts, self.route,
            self.session.describe_session_plan(self.route, frames, units, ['t1'], final_pages=True))
        self.members = members
        self.plan = capacity.read_chain_capacity_plan(self.artifacts, members)
        self.limits = capacity.derive_plan_task_limits(self.plan, 'request')
        self.limits['material_allowance'] = 1000
        self.state = self.session.build_session_state(self.inventory, [], self.route, self.plan)['state']

    def packet(self, number=1):
        return self.session.build_session_packet(self.artifacts, self.route, self.logical, 'root', number,
            self.inventory, self.state, self.plan, self.limits, 'request')

    def accept(self, packet, output):
        binding = packet['session_turn']
        observation = dict(number=binding['turn'], assignment_id='turn-' + str(binding['turn']),
            attempt_id='attempt-' + str(binding['turn']), packet_digest=packet['digest'],
            output_digest=digest(output), recorded_revision=binding['turn'] * 2,
            first_assignment_id='root', problem_review_currency='currency',
            deliveries=[dict(row, text=entry['content']) for row, entry in zip(binding['plan']['now'], packet['evidence'])],
            output=output)
        self.state = self.session.build_session_state(self.inventory, [observation], self.route,
            self.plan, initial_state=self.state)['state']

    def test_two_core_turns_then_objection_then_queued_request_before_bulk(self):
        first = self.packet()
        self.assertEqual(first['session_turn'].get('phase'), 'core')
        self.assertEqual([row['unit'] for row in first['session_turn']['plan']['now']], ['u1'])
        self.accept(first, request_answer(requests=[dict(id='support', kind='unit', unit='u4')]))
        second = self.packet(2)
        self.assertEqual([row['unit'] for row in second['session_turn']['plan']['now']], ['u2'])
        self.accept(second, request_answer())
        objection = self.packet(3)
        self.assertEqual(objection['session_turn']['phase'], 'objection')
        self.assertEqual(objection['session_turn']['plan']['now'], [])
        self.accept(objection, dict(schema_version=1, stage='objections', notes='One material concern.',
            objections=[dict(id='gap', claim='The comparison is incomplete.', reason='The core leaves a gap.',
                evidence=[dict(kind='record', record_kind='problem_value', id='value')],
                resolution_condition='Supply the missing comparison.')], requests=[], settled_requests=[]))
        self.assertEqual(self.state['interim_objections'][0]['id'], 'interim:root:3:gap')
        self.assertEqual(self.state['interim_objections'][0]['assignment_id'], 'turn-3')
        bulk = self.packet(4)
        self.assertEqual(bulk['session_turn']['phase'], 'bulk')
        self.assertEqual(bulk['session_turn']['plan']['now'][0]['request_id'], 'support')
        self.assertEqual(bulk['session_turn']['plan']['now'][0]['unit'], 'u4')




class RequiredMediaTests(unittest.TestCase):
    def test_required_representation_authenticates_original_bytes_before_capacity(self):
        from research_harness import review_parts
        from research_harness.artifacts import describe_artifact
        body = authored_pdf()
        artifact = describe_artifact(body, 'application/pdf')
        entry = dict(artifact=artifact, encoding='base64', content=base64.b64encode(body).decode())
        for change, expected, reason in [({}, 'complete', 'authenticated'),
                (dict(encoding='omitted', content=''), 'omitted', 'omitted_representation'),
                (dict(content='%%%'), 'invalid', 'invalid_base64'),
                (dict(content='é'), 'invalid', 'invalid_base64'),
                (dict(content=base64.b64encode(body[:-1]).decode()), 'invalid', 'size_mismatch'),
                (dict(content=base64.b64encode(body.replace(b'1.4', b'1.5')).decode()), 'invalid', 'digest_mismatch'),
                (dict(encoding='utf-8', content=body.decode()), 'complete', 'authenticated')]:
            with self.subTest(expected=expected, reason=reason):
                result = review_parts.classify_required_body(dict(entry, **change), body)
                self.assertEqual(result, dict(representation=expected, reason=reason))

    def test_missing_representation_and_ascii_pdf_are_media_failures(self):
        from review_parts_fixtures import make_packet
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        artifacts = ArtifactStore(Path(temporary.name))
        body = authored_pdf()
        reference = artifacts.put(body, 'application/pdf')
        value = dict(id='assignment', role='result', reviewer_id='reviewer', author_id='author', route_id='route')
        packet = make_packet(0)
        packet['problem_evidence']['assessment_evidence'] = [reference]
        route = dict(id='route', adapter='codex_cli_v1')
        for entry, code in [(None, 'review_required_media_unavailable'),
                (dict(artifact=reference, encoding='utf-8', content=body.decode()), 'review_required_media_unavailable'),
                (dict(artifact=dict(reference, media_type='text/plain'), encoding='utf-8', content=body.decode()),
                 'review_parts_delivery_invalid')]:
            with self.subTest(code=code), self.assertRaises(protocol.ResearchError) as failure:
                protocol.require_result_media({}, artifacts, value, route,
                    dict(packet, evidence=[] if entry is None else [entry]), slot_id='slot')
            self.assertEqual(failure.exception.code, code)
            self.assertEqual(failure.exception.details['bytes'], len(body))
            self.assertEqual(failure.exception.details['slot_id'], 'slot')


class ResultCommandTests(unittest.TestCase):
    def setUp(self):
        from unittest.mock import patch
        import test_review_session_v4_turns as fixtures
        self.fixture = fixtures.SessionTurnsTests()
        self.addCleanup(self.fixture.doCleanups)
        self.fixture.setUp()
        self.fixture.record_legacy_bars()
        self.case = self.fixture.case
        rules = patch.object(protocol, 'NEW_SESSION_RULES', ('exactory-independent-review-sources-v5',))
        rules.start()
        self.addCleanup(rules.stop)

    def test_accepted_objection_is_visible_in_status_before_successor(self):
        from codex_route_fixtures import invoke_codex
        from research_harness import cli
        current = self.case.assign('result', 'first', identifier='core')
        packet = protocol._read_json(self.case.artifacts, current['packet'])
        self.assertEqual(packet['source_rules'], 'exactory-independent-review-sources-v5')
        invoke_codex(self.case, current['id'], request_answer())
        self.assertTrue(protocol.assignment_state(self.case.read_records(), self.case.artifacts, current['id'])['ready'])
        objection = self.case.assign('result', 'first', identifier='objection', prior_assignment_id=current['id'])
        packet = protocol._read_json(self.case.artifacts, objection['packet'])
        self.assertEqual(packet['session_turn']['phase'], 'objection')
        invoke_codex(self.case, objection['id'], dict(schema_version=1, stage='objections',
            notes='A core concern.', objections=[dict(id='gap', claim='The statement needs a comparison.',
                reason='The comparison is missing.', evidence=[dict(kind='record', record_kind='problem_statement', id='statement-1')],
                resolution_condition='Supply the comparison.')], requests=[], settled_requests=[]))
        records = self.case.read_records()
        state = protocol.assignment_state(records, self.case.artifacts, objection['id'])
        self.assertTrue(state['ready'], (state['obligations'], records.get('review_output_refusal')))
        status = cli._review_status(records, self.case.artifacts)
        interim = status['result_sessions'][current['id']]['interim_objections']
        self.assertEqual(interim[0]['id'], 'interim:core:2:gap')
        self.assertEqual(interim[0]['attempt_id'], 'attempt-objection')
        self.assertNotIn('successor', records['review_assignment'])

    def test_objection_carries_authenticated_core_excerpt_and_source_identity(self):
        from codex_route_fixtures import invoke_codex
        from research_harness import review_session_v5 as session
        current = self.case.assign('result', 'first', identifier='excerpt-core')
        packet = protocol._read_json(self.case.artifacts, current['packet'])
        unit = packet['session_turn']['plan']['now'][0]['unit']
        quotation = packet['evidence'][0]['content'][:80]
        target = packet['session_turn']['targets'][0]['handle']
        invoke_codex(self.case, current['id'], request_answer(excerpts=[dict(unit=unit, text=quotation,
            purpose='Support a core concern.', targets=[target])]))
        objection = self.case.assign('result', 'first', identifier='excerpt-objection', prior_assignment_id=current['id'])
        packet = protocol._read_json(self.case.artifacts, objection['packet'])
        binding = packet['session_turn']
        self.assertEqual(binding['phase'], 'objection')
        entry, = binding['entries']
        self.assertEqual((entry['handle'], entry['text'], entry['unit']), ('e1_1', quotation, unit))
        _, inventory, state = session.read_bound_session(self.case.artifacts, objection)
        source, = binding['sources']
        original = next(row for row in inventory['units'] if row['handle'] == unit)
        self.assertEqual(source['identity'], original['identity'])
        self.assertEqual(source['artifact'], original['artifact'])
        answer = dict(schema_version=1, stage='objections', notes='Retain the concern.', requests=[], settled_requests=[],
            objections=[dict(id='retained', claim='A core comparison is absent.', reason='The retained core supports this concern.',
                evidence=[dict(ref='e1_1')], resolution_condition='Supply the comparison.')])
        invoke_codex(self.case, objection['id'], dict(answer, excerpts=[dict(unit=unit, text=quotation,
            purpose='This turn accepts no new excerpt.', targets=[target])]), 'new-excerpt-refused')
        self.assertEqual(self.case.read_records()['review_output_refusal']['new-excerpt-refused']['code'],
                         'invalid_review_session_turn')
        invoke_codex(self.case, objection['id'], answer, 'retained-excerpt-accepted')
        self.assertTrue(protocol.assignment_state(self.case.read_records(), self.case.artifacts, objection['id'])['ready'])
        plan, _, _ = session.read_bound_session(self.case.artifacts, objection)
        route = self.case.read_records()['review_route'][objection['route_id']]
        logical = protocol._read_json(self.case.artifacts, objection['session_chain']['logical'])
        limits = capacity.derive_plan_task_limits(plan, 'request')
        material = {key: binding[key] for key in ('notes', 'entries', 'sources')}
        limits['material_allowance'] = capacity.measure_capacity_value(route, material) - 1
        with self.assertRaises(protocol.ResearchError) as overflow:
            session.build_session_packet(self.case.artifacts, route, logical, current['id'], 2,
                inventory, state, plan, limits, 'request')
        self.assertEqual(overflow.exception.code, 'review_route_capacity_below_floor')

    def test_request_and_objection_outputs_cannot_cross_phases(self):
        from codex_route_fixtures import invoke_codex
        current = self.case.assign('result', 'first', identifier='phase-core')
        bad = dict(schema_version=1, stage='objections', notes='Wrong phase.', objections=[], requests=[], settled_requests=[])
        invoke_codex(self.case, current['id'], bad, 'wrong-core')
        self.assertEqual(self.case.read_records()['review_output_refusal']['wrong-core']['code'], 'invalid_review_session_turn')
        invoke_codex(self.case, current['id'], request_answer(), 'right-core')
        objection = self.case.assign('result', 'first', identifier='phase-objection', prior_assignment_id=current['id'])
        invoke_codex(self.case, objection['id'], request_answer(), 'wrong-objection')
        self.assertEqual(self.case.read_records()['review_output_refusal']['wrong-objection']['code'], 'invalid_review_session_turn')
        invoke_codex(self.case, objection['id'], bad, 'right-objection')
        final = self.case.assign('result', 'first', identifier='phase-final', prior_assignment_id=objection['id'])
        invoke_codex(self.case, final['id'], bad, 'wrong-final')
        self.assertFalse(protocol.assignment_state(self.case.read_records(), self.case.artifacts, final['id'])['ready'])

    def test_initial_pdf_refusal_preserves_both_slots_and_writes_nothing(self):
        from research_harness.check_mode import check_mutation
        body = authored_pdf()
        reference = self.case.artifacts.put(body, 'application/pdf')
        self.case.expected['results'] = [dict(kind='result', execution_id='execution', output_id='figure',
                                             artifact=reference, locator=dict(kind='whole'))]
        before = self.case.store.snapshot()
        from unittest.mock import patch
        for reviewer, limit in (('first', 500000), ('first', 1), ('second', 500000), ('second', 1)):
            payload = dict(id='pdf-' + reviewer, route_id='route', dossier_id=None, role='result',
                           reviewer_id=reviewer, author_id='author', context={})
            with patch.object(protocol.transport, 'CODEX_INPUT_LIMIT_CHARS', limit), self.assertRaises(protocol.ResearchError) as refused:
                check_mutation(self.case.store, protocol.record_assignment, payload,
                    expected_revision=self.case.store.revision, request_id='check-pdf-' + reviewer, bounded_payload=payload)
            self.assertEqual(refused.exception.code, 'review_required_media_unavailable')
            unit = refused.exception.details
            self.assertEqual(unit['bytes'], len(body))
            self.assertEqual(unit['reviewer'], reviewer)
            bar = next(row for row in before['records']['review_assignment'].values() if row['role'] == 'bar' and row['reviewer_id'] == reviewer)
            self.assertEqual(unit['slot_id'], bar['slot_id'])
        self.assertEqual(self.case.store.snapshot(), before)

    def test_result_final_freezes_interim_union_in_two_pages(self):
        from codex_route_fixtures import invoke_codex
        from research_harness import review_session_v5 as session, review_composition as composition
        from research_harness.review_refusal import evidence_arrays
        self.fixture.install_measured_profile()
        current = self.case.assign('result', 'first', identifier='pages-core')
        reference = dict(kind='record', record_kind='problem_statement', id='statement-1', digest=digest(self.case.statement))
        concerns = [dict(id='gap-' + str(index), claim='Missing comparison ' + str(index),
            reason='A material comparison is absent.', evidence=[reference], resolution_condition='Supply comparison ' + str(index))
            for index in range(2)]
        for number in range(10):
            packet = protocol._read_json(self.case.artifacts, current['packet'])
            if 'session_final' in packet:
                break
            answer = (dict(schema_version=1, stage='objections', notes='Retain both concerns.',
                objections=concerns, requests=[], settled_requests=[])
                if packet['session_turn']['phase'] == 'objection' else request_answer())
            invoke_codex(self.case, current['id'], answer)
            current = self.case.assign('result', 'first', identifier='pages-' + str(number), prior_assignment_id=current['id'])
        else:
            self.fail('No final was prepared.')
        packet = protocol._read_json(self.case.artifacts, current['packet'])
        self.assertEqual(packet['session_final']['page']['pages'], 2)
        _, inventory, state = session.read_bound_session(self.case.artifacts, current)
        frozen = session.final_targets(inventory, state)
        self.assertEqual(packet['session_final']['final_targets_digest'], digest(frozen))
        # A pending passage request holds the current final position until delivery.
        frozen_plan = copy.deepcopy(current['session_chain']['final_page_plan'])
        page_position = packet['session_final']['final_turn']
        requested_unit = inventory['units'][0]['handle']
        invoke_codex(self.case, current['id'], request_answer(requests=[dict(id='during-final', kind='passage',
            unit=requested_unit, anchor=None, characters=20)]), 'page-passage-request')
        current = self.case.assign('result', 'first', identifier='page-passage-delivery', prior_assignment_id=current['id'])
        delivery_packet = protocol._read_json(self.case.artifacts, current['packet'])
        self.assertEqual(current['session_chain']['final_page_plan'], frozen_plan)
        delivery_binding = session.read_session_binding(delivery_packet)
        self.assertEqual(delivery_binding.get('final_turn', page_position), page_position)
        delivered = delivery_binding['plan']['now']
        self.assertTrue(any(row.get('request_id') == 'during-final' and row.get('request_complete') for row in delivered))
        invoke_codex(self.case, current['id'], request_answer(), 'page-passage-delivered')
        current = self.case.assign('result', 'first', identifier='page-resumed', prior_assignment_id=current['id'])
        resumed = protocol._read_json(self.case.artifacts, current['packet'])['session_final']
        self.assertEqual(resumed['final_turn'], page_position)
        self.assertEqual(current['session_chain']['final_page_plan'], frozen_plan)
        self.assertEqual(resumed['final_targets_digest'], digest(frozen))
        all_pages = []
        for number in range(5):
            packet = protocol._read_json(self.case.artifacts, current['packet'])
            binding = packet['session_final']
            envelope = session.build_composition_packet(self.case.artifacts, current, packet)
            rule = composition.find_rule('result', envelope)
            output = self.case.build_review_output('result')
            output['value']['objection_findings'] = [dict(id=row['id'], status=status, reason='The concern remains.', evidence=[reference])
                for row, status in zip(state['interim_objections'], ('continuing', 'contested'))]
            output['objections'] = [{key: row[key] for key in ('id', 'claim', 'reason', 'evidence', 'resolution_condition')}
                                    for row in state['interim_objections']]
            for array in evidence_arrays(output):
                array[:] = [copy.deepcopy(reference)]
            if 'page' in binding:
                targets = binding['page']['targets']
                all_pages.extend(targets)
                pages, _ = composition.split_output(rule, envelope, output, [targets])
                answer = pages[0]['output']
            else:
                _, answer = composition.split_output(rule, envelope, output, [[]])
            invoke_codex(self.case, current['id'], answer)
            records = self.case.read_records()
            accepted = protocol.assignment_state(records, self.case.artifacts, current['id'])
            self.assertTrue(accepted['ready'], (accepted['obligations'], records.get('review_output_refusal')))
            if 'closing' in binding:
                break
            current = self.case.assign('result', 'first', identifier='final-page-' + str(number), prior_assignment_id=current['id'])
        self.assertEqual(all_pages, [row['handle'] for row in frozen])
        self.assertEqual(len(all_pages), len(set(all_pages)))
        from research_harness.review_composite import read_final_output
        from research_harness import research_decisions as decisions
        composed, _ = read_final_output(self.case.read_records(), self.case.artifacts, current)
        saved = self.case.mutate(decisions.record_value_review,
            dict(composed, id='review-pages', dossier_id=None, assignment_id=current['id']))['result']
        self.assertEqual([row['id'] for row in saved['payload']['value']['objection_findings']],
                         [row['id'] for row in state['interim_objections']])

    def test_final_invalid_values_and_interim_findings_have_refusal_attribution(self):
        from codex_route_fixtures import invoke_codex
        from research_harness import review_refusal
        from continuity_forms_fixtures import fork_store
        current = self.case.assign('result', 'first', identifier='contract-core')
        invoke_codex(self.case, current['id'], request_answer())
        objection = self.case.assign('result', 'first', identifier='contract-objection', prior_assignment_id=current['id'])
        reference = dict(kind='record', record_kind='problem_statement', id='statement-1')
        concern = dict(id='gap', claim='The comparison is incomplete.', reason='The core leaves a gap.',
                       evidence=[reference], resolution_condition='Supply the comparison.')
        invoke_codex(self.case, objection['id'], dict(schema_version=1, stage='objections', notes='Retain the concern.',
            objections=[concern], requests=[], settled_requests=[]))
        final = self.case.assign('result', 'first', identifier='contract-final', prior_assignment_id=objection['id'])
        for number in range(10):
            packet = protocol._read_json(self.case.artifacts, final['packet'])
            if 'session_final' in packet:
                break
            invoke_codex(self.case, final['id'], request_answer())
            final = self.case.assign('result', 'first', identifier='contract-bulk-' + str(number),
                                     prior_assignment_id=final['id'])
        self.assertIn('interim_objections', packet['session_final'])
        identifier = 'interim:contract-core:2:gap'
        base = self.case.build_review_output('result')
        base['value']['objection_findings'] = [dict(id=identifier, status='continuing', reason='A gap remains.', evidence=[reference])]
        base['objections'] = [dict(concern, id=identifier)]
        from research_harness import research_decisions as decisions
        cases = [('null', dict(base, value=None), '/value', 'review.value'),
                 ('missing-id', dict(base, value=dict(base['value'], objection_findings=[dict(status='continuing',
                     reason='A gap remains.', evidence=[reference])])), '/value/objection_findings/0', 'review.value'),
                 ('missing-finding', dict(base, value=dict(base['value'], objection_findings=[])),
                  '/value/objection_findings', 'review.value'),
                 ('lost-concern', dict(base, objections=[]), '/objections', 'review.objections')]
        for suffix, output, path, check in cases:
            with self.subTest(case=suffix):
                with self.assertRaises(protocol.ResearchError) as caught:
                    decisions.validate_review_contract(self.case.read_records(), self.case.artifacts,
                        final, output, composed=True, expanded=True)
                self.assertEqual(caught.exception.contract_check, check)
                self.assertEqual(caught.exception.details['path'], path)

    def test_observed_interim_refusal_is_classified_under_its_contract(self):
        from codex_route_fixtures import invoke_codex
        from continuity_forms_fixtures import fork_store
        from unittest.mock import patch
        from research_harness import bar_sources, review_refusal
        reference = dict(kind='record', record_kind='problem_statement', id='statement-1')
        concern = dict(id='interim:root:2:gap', claim='The comparison is incomplete.', reason='A gap remains.',
                       evidence=[reference], resolution_condition='Supply the comparison.')
        # Exercise the ordinary scientific validator with a frozen retained concern.
        # Provider calls and request authentication remain the real offline fixture path.
        build = protocol.build_packet
        def with_interim(*args, **kwargs):
            packet = build(*args, **kwargs)
            packet['interim_objections'] = [copy.deepcopy(concern)]
            packet['material_objections'] = packet.get('material_objections', []) + [copy.deepcopy(concern)]
            packet.pop('digest', None)
            packet['digest'] = digest(packet)
            return packet
        with patch.object(protocol, 'NEW_SESSION_RULES', (bar_sources.PROTOCOL_V3,)), \
                patch.object(protocol, 'build_packet', side_effect=with_interim):
            final = self.case.assign('result', 'first', identifier='observed-contract')
        self.assertNotIn('session_chain', final)
        base = self.case.build_review_output('result')
        base['value']['objection_findings'] = [dict(id=concern['id'], status='continuing', reason='Still open.', evidence=[reference])]
        base['objections'] = [concern]
        for name, output, path, check in [
                ('null', dict(base, value=None), '/value', 'review.value'),
                ('missing-id', dict(base, value=dict(base['value'], objection_findings=[dict(status='continuing',
                    reason='Still open.', evidence=[reference])])), '/value/objection_findings/0', 'review.value'),
                ('lost-concern', dict(base, objections=[]), '/objections', 'review.objections')]:
            with self.subTest(case=name), fork_store(self):
                invoke_codex(self.case, final['id'], output, 'observed-' + name)
                diagnosis = review_refusal.classify_observed_output(self.case.read_records(), self.case.artifacts, 'observed-' + name)
                self.assertIsNotNone(diagnosis)
                self.assertEqual(diagnosis['check'], check, diagnosis)
                self.assertEqual(diagnosis['details']['path'], path)
                from research_harness import research_decisions as decisions
                with self.assertRaises(protocol.ResearchError):
                    self.case.mutate(decisions.record_value_review,
                        dict(output, id='review-' + name, assignment_id=final['id'], dossier_id=None))
                self.assertEqual(self.case.read_records()['review_output_refusal']['observed-' + name]['check'], check)

    def test_whole_binary_normal_assignment_and_observed_request(self):
        import json
        from unittest.mock import patch
        from research_harness.review_input_projection import packets_from_request
        from visual_capacity_fixtures import install_bounded_binary_backend
        reference = self.case.artifacts.put(authored_pdf(), 'application/pdf')
        self.case.expected['results'] = [dict(kind='result', execution_id='execution', output_id='figure',
                                             artifact=reference, locator=dict(kind='whole'))]
        self.case.mutate(protocol.record_route, dict(id='binary', adapter='openai_responses_v1', model='fixture-model',
            endpoint='https://api.openai.com/v1/responses', configuration=dict(max_output_tokens=1000, timeout_seconds=5)))
        install_bounded_binary_backend(self, [self.case.read_records()['review_route']['binary']], tokens_upper=512)
        def probe(route, request, credential):
            packet = json.loads(request['input'][0]['content'].removeprefix('The packet below is JSON.\n'))
            return self.case.build_provider_response(dict(allowed_control=packet['allowed_control'],
                evidence_control=packet['evidence_control'], excluded_controls=[]))
        with patch.object(protocol.transport, 'send_request', side_effect=probe):
            self.case.mutate(protocol.probe_route, dict(id='binary-probe', route_id='binary'), credential='test-only')
        assignment = self.case.mutate(protocol.record_assignment, dict(id='binary-result', route_id='binary', dossier_id=None,
            role='result', reviewer_id='first', author_id='author', context={}))['result']
        answer = self.case.build_review_output('result')
        answer['value']['status'] = 'unresolved'
        with patch.object(protocol.transport, 'send_request', return_value=self.case.build_provider_response(answer)):
            attempt = self.case.mutate(protocol.invoke_assignment, dict(id='binary-attempt', assignment_id=assignment['id']),
                                      credential='test-only')['result']
        records = self.case.read_records()
        saved = records['review_attempt']['binary-attempt']
        self.assertTrue(protocol.authenticate_attempt(records, self.case.artifacts, assignment, saved))
        request = protocol._read_json(self.case.artifacts, saved['request'])
        bodies = [entry for packet in packets_from_request(request, native_attachments=True) for entry in packet.get('evidence', [])
                  if entry.get('artifact', {}).get('sha256') == reference['sha256']]
        self.assertTrue(bodies)
        self.assertEqual(base64.b64decode(bodies[-1]['content']), authored_pdf())

    def test_both_result_slots_and_author_exclusion(self):
        for reviewer in ('first', 'second'):
            assignment = self.case.assign('result', reviewer, identifier='slot-' + reviewer)
            bars = [row for row in self.case.read_records()['review_assignment'].values()
                    if row['role'] == 'bar' and row['reviewer_id'] == reviewer]
            self.assertEqual(assignment['slot_id'], bars[0]['slot_id'])
            self.assertEqual(assignment['reviewer_id'], reviewer)
        with self.assertRaises(protocol.ResearchError) as failure:
            self.case.assign('result', 'author', identifier='author-result')
        self.assertEqual(failure.exception.code, 'review_not_independent')

    def test_initial_complete_visible_keeps_its_eligibility_refusal(self):
        with self.assertRaises(protocol.ResearchError) as failure:
            self.case.assign('result', 'first', identifier='initial-complete', source_delivery='complete-visible-v1')
        self.assertEqual(failure.exception.code, 'invalid_review_context')


class FinalUnionTests(unittest.TestCase):
    def test_two_pages_cover_ordinary_and_interim_targets_once(self):
        from research_harness import review_composition as composition
        from research_harness.review_result_objections_v1 import validate_final_findings
        from test_review_composition import worked_result
        output = worked_result()
        identifier = 'interim:root:3:gap'
        concern = dict(id=identifier, claim='The claim lacks a comparison.', reason='A gap remains.',
                       evidence=output['value']['evidence'], resolution_condition='Supply a comparison.')
        packet = dict(protocol=protocol._PROBLEM_PROTOCOL, source_rules='exactory-independent-review-sources-v5',
            role='result', subject=dict(kind='problem'), bar_ids=['bar-A', 'bar-B'], material_objections=[dict(id='O7')],
            interim_objections=[concern])
        rule = composition.find_rule('result', packet)
        targets = composition.list_targets(rule, packet)
        self.assertIn(identifier, [row['id'] for row in targets])
        for status in ('continuing', 'contested', 'resolved'):
            with self.subTest(status=status):
                final = copy.deepcopy(output)
                final['value']['objection_findings'].append(dict(id=identifier, status=status,
                    reason='The comparison was reassessed.', evidence=output['value']['evidence']))
                final['objections'] = [] if status == 'resolved' else [copy.deepcopy(concern)]
                pages, closing = composition.split_output(rule, packet, final, [targets[:3], targets[3:]])
                self.assertEqual(len(pages), 2)
                composed = composition.compose_output(rule, packet, pages, closing)
                self.assertEqual(composed, final)
                validate_final_findings([concern], composed)
                for mutation in ('missing', 'duplicate', 'lost_concern'):
                    if mutation == 'lost_concern' and status == 'resolved':
                        continue
                    altered = copy.deepcopy(composed)
                    if mutation == 'missing':
                        altered['value']['objection_findings'].pop()
                    elif mutation == 'duplicate':
                        altered['value']['objection_findings'].append(altered['value']['objection_findings'][-1])
                    else:
                        altered['objections'] = []
                    with self.assertRaises(protocol.ResearchError):
                        validate_final_findings([concern], altered)

    def test_interim_final_validator_rejects_malformed_nested_shapes(self):
        from research_harness.review_result_objections_v1 import validate_final_findings
        concern = dict(id='interim:root:2:gap', claim='A gap.', resolution_condition='Resolve the gap.')
        for output, path in [(dict(value=None, objections=[]), '/value'),
                (dict(value=dict(objection_findings=[dict(status='continuing', reason='Still open.', evidence=[])]),
                      objections=[]), '/value/objection_findings/0')]:
            with self.subTest(path=path):
                with self.assertRaises(protocol.ResearchError) as caught:
                    validate_final_findings([concern], output)
                self.assertEqual(caught.exception.details['path'], path)
                self.assertEqual(caught.exception.contract_check, 'review.value')

    def test_protocol_selection_refuses_mixed_and_unknown_bindings(self):
        from research_harness import review_session_dispatch as dispatch
        from research_harness import review_session_v4 as legacy, review_session_v5 as current
        self.assertIs(dispatch.implementation_for_packet(dict(source_rules=legacy.PROTOCOL, session_turn={})), legacy)
        packet = dict(source_rules=current.PROTOCOL, response_contract=current.RESPONSE_CONTRACT, session_turn={})
        self.assertIs(dispatch.implementation_for_packet(packet), current)
        for change in (dict(response_contract='exactory-problem-review-v5'), dict(source_rules='unknown')):
            with self.subTest(change=change), self.assertRaises(protocol.ResearchError):
                dispatch.implementation_for_packet(dict(packet, **change))

    def test_v5_templates_keep_exact_ids_and_authenticate_selected_text(self):
        from research_harness import review_session_v5 as session, review_prompt_paragraphs as paragraphs
        logical = dict(subject=dict(kind='problem'), problem_areas=[dict(area='math.CO', reason='Counting.')])
        selected = paragraphs.select_prompt_parameters('result', logical, session_rules=session.PROTOCOL)
        for role, kinds in [('result', ('request', 'objection', 'final', 'page', 'closing', 'combine')),
                            ('bar', ('request', 'final', 'page', 'closing', 'combine'))]:
            for kind in kinds:
                with self.subTest(role=role, kind=kind):
                    prompt = session.build_turn_prompt(role, kind, {}, orchestration='problem_creation',
                        paragraphs=selected if role == 'result' else {})
                    self.assertEqual(prompt['template_id'], session.PROTOCOL + '/' + role + '/' + kind)
                    self.assertEqual(prompt['parameters']['response_contract'], 'exactory-problem-review-v6')
                    if role == 'result':
                        self.assertIn('In value.objection_findings, assess every required ordinary objection and every qualified interim objection exactly once', prompt['text'])
                    else:
                        self.assertNotIn('When the packet carries problem_refresh, this bar takes the place', prompt['text'])
                    names = {
                        ('result', 'request'): ['exactory-result-search-delivery-v1', 'exactory-result-request-phases-v1', 'exactory-session-passage-completion-v5', 'exactory-result-bar-delivery-limits-v1'],
                        ('result', 'objection'): ['exactory-result-search-delivery-v1', 'exactory-result-objection-turn-v1', 'exactory-session-passage-completion-v5', 'exactory-result-bar-delivery-limits-v1'],
                        ('result', 'final'): ['exactory-result-search-delivery-v1', 'exactory-result-interim-findings-v1', 'exactory-result-bar-delivery-limits-v1'],
                        ('result', 'page'): ['exactory-result-search-delivery-v1', 'exactory-result-interim-findings-v1', 'exactory-session-passage-completion-v5', 'exactory-result-bar-delivery-limits-v1'],
                        ('result', 'closing'): ['exactory-result-search-delivery-v1', 'exactory-result-interim-findings-v1', 'exactory-session-passage-completion-v5', 'exactory-result-bar-delivery-limits-v1'],
                        ('bar', 'request'): ['exactory-session-passage-completion-v5', 'exactory-bar-source-need-v1', 'exactory-bar-delivery-limits-v1'],
                        ('bar', 'final'): ['exactory-bar-delivery-limits-v1'],
                        ('bar', 'page'): ['exactory-session-passage-completion-v5', 'exactory-bar-source-need-v1', 'exactory-bar-delivery-limits-v1'],
                        ('bar', 'closing'): ['exactory-session-passage-completion-v5', 'exactory-bar-source-need-v1', 'exactory-bar-delivery-limits-v1']}
                    self.assertEqual(prompt['parameters']['session_paragraphs'], names.get((role, kind), []))
                    from research_harness.review_session_v5_texts import PARAGRAPHS
                    for identifier, body in PARAGRAPHS.items():
                        self.assertEqual(prompt['text'].count(body), int(identifier in names.get((role, kind), [])))
                    assignment = dict(role=role, subject=dict(kind='problem'), prompt=prompt)
                    self.assertTrue(session.matches_turn_prompt(assignment))
                    altered = dict(assignment, prompt=dict(prompt, text=prompt['text'] + ' '))
                    self.assertFalse(session.matches_turn_prompt(altered))


class LegacyRestartTests(unittest.TestCase):

    def test_two_accepted_parts_restart_after_third_capacity_stop(self):
        from unittest.mock import patch
        from review_parts_fixtures import PartsResultCase
        from research_harness import bar_sources, review_parts as parts, review_stop
        from research_harness.review_result_legacy_restart_v1 import plan_legacy_result_restart
        from research_harness import review_session_v5 as session
        case = PartsResultCase()
        case.output_tokens = 128000
        self.addCleanup(case.doCleanups)
        with patch.object(protocol, 'NEW_SESSION_RULES', (bar_sources.PROTOCOL_V3,)), patch.object(parts, 'NEW_SERIES_PROTOCOLS', (parts.PROTOCOL,)):
            case.setUp()
            case.oversized(count=3, characters=12000, limit=35000)
            case.case.expected['openness_searches'] = [dict(row, formulation=row['search']['id'],
                search_digest=digest(row['search'])) for row in case.case.expected['openness_searches']]
            first = case.assign('legacy-one')
            case.invoke(first)
            second = case.assign('legacy-two', first['id'])
            case.invoke(second)
            self.assertEqual(second['review_parts']['turn'], 2)
            with patch.object(protocol.transport, 'CODEX_INPUT_LIMIT_CHARS', 25000):
                with self.assertRaises(protocol.ResearchError) as stopped:
                    protocol.preview_parts_successor(case.case.read_records(), case.case.artifacts,
                        dict(id='legacy-three', route_id='route', dossier_id=None, role='result', reviewer_id='first',
                             author_id='author', context=dict(prior_assignment_id=second['id'])))
                self.assertEqual(stopped.exception.code, 'review_parts_inventory_too_large')
                case.case.mutate(review_stop.stop_review, dict(id='capacity-stop', action='stop', mode='after_turn',
                    assignment_id=second['id'], reason=stopped.exception.code + ': the next legacy turn exceeds capacity.'))
                context = plan_legacy_result_restart(case.case.read_records(), case.case.artifacts, second)
                case.case.mutate(review_stop.stop_review, dict(id='release-capacity-stop', action='release', stop_id='capacity-stop',
                    reason='The authenticated v5 restart replaces the stopped legacy delivery.'))
                with patch.object(protocol, 'NEW_SESSION_RULES', (session.PROTOCOL,)):
                    from research_harness.review_plan_steps import describe_capacity_steps
                    historical = case.case.read_records()
                    actions = describe_capacity_steps(case.case.read_records(), case.case.artifacts, second, [])
                    self.assertEqual(case.case.read_records(), historical)
                    action = next(row for row in actions if row['answer'] == 'Start a result session with the same reviewer')
                    self.assertEqual(action['forecast']['basis'], 'scheduled-result-delivery-v1')
                    self.assertEqual(action['capacity_explanation'],
                        'The retained capacity evidence does not establish every value needed for a numeric comparison. '
                        'See the structured capacity fields and the listed eligible recovery actions.')
                    self.assertIn('tokens_upper', action['capacity'])
                    self.assertEqual(case.case.read_records()['review_stop']['capacity-stop']['reason'],
                                     'review_parts_inventory_too_large: the next legacy turn exceeds capacity.')
                    restarted = case.case.assign('result', 'first', identifier='restart', **context)
        self.assertEqual(restarted['slot_id'], second['slot_id'])
        self.assertEqual(restarted['reviewer_id'], second['reviewer_id'])
        self.assertEqual(restarted['carried_reading_credit'], 0)
        _, _, state = session.read_bound_session(case.case.artifacts, restarted)
        self.assertEqual(state['deliveries'], [])
        self.assertEqual(state['excerpts'], [])
        self.assertEqual(state['interim_objections'], [])
        self.assertEqual(case.case.read_records()['review_assignment'][second['id']],
                         {key: second[key] for key in case.case.read_records()['review_assignment'][second['id']]})

    def test_restart_binding_is_an_explicit_same_slot_zero_credit_transition(self):
        from research_harness import review_result_legacy_restart_v1 as restart
        self.assertEqual(restart.PROTOCOL, 'result-review-restart-v1')
        # The stopped head must be named rather than guessed from a capacity error.
        for binding in ({}, dict(protocol=restart.PROTOCOL, assignment_id='missing', stop_id='missing')):
            with self.subTest(binding=binding), self.assertRaises(protocol.ResearchError):
                restart.validate_legacy_result_restart({}, None, dict(context=dict(result_session_restart=binding)))


class VisualAdmissionTests(unittest.TestCase):
    def test_eligible_visual_continuation_and_binding_tampering(self):
        import json
        from test_visual_assignment_integration import VisualAssignmentIntegrationTests
        fixture = VisualAssignmentIntegrationTests()
        self.addCleanup(fixture.doCleanups)
        fixture.setUp()
        saved = fixture.assign()
        packet = json.loads(fixture.case.artifacts.read(saved['packet']))
        self.assertEqual(saved['slot_id'], 'slot')
        self.assertEqual(packet['visual_route_transition']['previous_assignment_id'], 'prior')
        original_context = fixture.value['context']
        fixture.value['context'] = {}
        earlier_assignments = fixture.records['review_assignment']
        fixture.records['review_assignment'] = {}
        try:
            with self.assertRaises(protocol.ResearchError) as initial:
                fixture.assign()
            self.assertEqual(initial.exception.code, 'review_visual_route_mismatch')
        finally:
            fixture.records['review_assignment'] = earlier_assignments
            fixture.value['context'] = original_context
        from research_harness import review_visual_route as bridge
        for change in ('parent', 'model', 'effort', 'source', 'page', 'manifest'):
            with self.subTest(change=change):
                context = copy.deepcopy(fixture.case.context)
                route = copy.deepcopy(fixture.records['review_route']['visual'])
                parent = copy.deepcopy(fixture.case.prior)
                if change == 'parent':
                    parent['context']['source_delivery'] = 'forged-parent-contract'
                elif change == 'model':
                    route['model'] = 'gpt-6-sol'
                elif change == 'effort':
                    route['configuration']['effort'] = 'low'
                elif change == 'source':
                    context['packet']['visual_source_delivery']['sources'][0]['source_id'] = 'forged-source'
                elif change == 'page':
                    context['packet']['visual_source_delivery']['pages'][0]['page_index'] = 7
                else:
                    context['packet']['visual_source_delivery']['readings'][0]['digest'] = '0' * 64
                with self.assertRaises(protocol.ResearchError):
                    bridge.validate_transition(fixture.records, fixture.case.artifacts, parent, route, context)


if __name__ == '__main__':
    unittest.main()
