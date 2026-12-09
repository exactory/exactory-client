"""Capacity recovery retains failures and grants credit only to verified sends."""
from __future__ import annotations

import copy
import json
import os
import sqlite3
from pathlib import Path
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import codex_route_fixtures as native
from literature_fixtures import LiteratureCase
from test_review_capacity_probe import build_route
from research_harness import cli, review_protocol as protocol
from research_harness import review_route_capacity as capacity, review_transport as transport
from research_harness import review_codex_transport as plain, review_codex_framed_transport as framed
from research_harness.evidence import digest


class RetainedProbeTests(LiteratureCase):
    def setUp(self):
        super().setUp()
        native.install_codex_runtime(self)
        self.native_home = Path(self.temporary.name) / 'native'
        environment = patch.dict(os.environ, CODEX_HOME=str(self.native_home))
        environment.start()
        self.addCleanup(environment.stop)
        network = patch('http.client.HTTPSConnection', side_effect=AssertionError('Network access is forbidden'))
        network.start()
        self.addCleanup(network.stop)

    def route(self, adapter, identifier):
        value = dict(build_route(adapter, 'unlisted', output=1000), id=identifier)
        self.mutate(protocol.record_route, {key: value for key, value in value.items() if key != 'runtime'})

    def send(self, route, request, credential, *, kind='refusal'):
        from research_harness.review_excerpts import read_sent_packet
        packet = read_sent_packet(request)
        output = dict(allowed_control=packet['allowed_control'], evidence_control=packet['evidence_control'],
                      excluded_controls=[])
        response = native.build_codex_response(route, request, output)
        if kind == 'success':
            response['usage']['input_tokens'] = 6000
            return response
        response.update(status='completed' if kind == 'malformed' else 'incomplete',
                        output=([dict(type='message', role='assistant', content=[dict(
                            type='output_text', text='{')])] if kind == 'malformed' else []),
                        usage={}, execution=dict(returncode=1, timeout=False, malformed_line_digests=[],
                            event_types=['thread.started', 'turn.started', 'error', 'turn.failed']))
        native.bind_codex_response(route, request, response)
        adapter = plain if route['adapter'] == plain.ADAPTER else framed
        events = copy.deepcopy(adapter._rollout.return_value)
        if kind == 'refusal':
            events.append(dict(type='event_msg', payload=dict(type='task_complete', error=dict(
                codex_error_info='context_window_exceeded', message='The input exceeded the context window.'))))
        evidence = adapter.inspect_rollout(events, request, response['id'], '/fixture', [])
        evidence.update(inspected=True, route_digest=digest(route), runtime=adapter.runtime(), event_digest=digest(events))
        response['context_evidence'] = evidence
        adapter._rollout.return_value = events
        path = self.native_home / 'sessions' / ('rollout-' + response['id'] + '.jsonl')
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text('\n'.join(json.dumps(row) for row in events) + '\n')
        if kind == 'refusal':
            stream = [dict(type='thread.started', thread_id=response['id']), dict(type='turn.started'),
                      dict(type='error', message='The input exceeded the context window.'),
                      dict(type='turn.failed')]
            process = SimpleNamespace(stdout='\n'.join(json.dumps(row) for row in stream),
                                      stderr='', returncode=1)
            with patch.object(adapter, '_run_owned', return_value=process):
                return adapter.send_request(route, request, credential)
        return response

    def test_r57_structured_diagnostic_survives_parse_failure_without_credit(self):
        for index, adapter in enumerate(('codex_cli_v1', 'codex_cli_framed_v1')):
            with self.subTest(adapter=adapter):
                route_id = 'route-' + str(index)
                self.route(adapter, route_id)
                payload = dict(id='r57-' + str(index), route_id=route_id, capacity=dict(input_tokens=5000))
                with patch.object(transport, 'send_request', side_effect=self.send) as sender:
                    receipt = protocol.probe_route(self.store, payload, expected_revision=self.store.revision,
                                                   request_id='request-' + payload['id'])
                    stored = copy.deepcopy(receipt)
                    with sqlite3.connect(str(self.store._path)) as connection:
                        original_rows = connection.execute('SELECT * FROM receipts ORDER BY request_id').fetchall()
                    result = receipt['result']
                    self.assertEqual(result.get('outcome'), 'input_over_limit')
                    self.assertEqual(result['signal'], dict(source='provider_diagnostic.codex_error_info',
                                                           value='context_window_exceeded'))
                    self.assertEqual(result['error']['kind'], 'JSONDecodeError')
                    self.assertEqual(result['provider_diagnostic']['codex_error_info'], 'context_window_exceeded')
                    self.assertEqual(result['usage']['sends'], 1)
                    self.assertFalse(result['capacity_verified'])
                    self.assertFalse(result['capacity_evidence_verified'])
                    self.assertIsNone(result['verified_input_tokens'])
                    self.assertTrue(result['request'] and result['response'])
                    replay = protocol.probe_route(self.store, payload, expected_revision=self.store.revision,
                                                  request_id='request-' + payload['id'])
                    for _ in range(2):
                        report = cli.describe_review_receipt(self.store, 'review-probe', payload, replay)
                        self.assertEqual(report['probe_diagnosis']['outcome'], 'input_over_limit')
                        self.assertEqual(report['result'], stored['result'])
                    self.assertEqual(sender.call_count, 1)
                    self.assertEqual(replay, stored)
                    with sqlite3.connect(str(self.store._path)) as connection:
                        self.assertEqual(connection.execute('SELECT * FROM receipts ORDER BY request_id').fetchall(),
                                         original_rows)

    def test_only_authenticated_refusal_preserves_verified_context(self):
        from research_harness.review_probe_reasons import is_non_generating_capacity_refusal
        for index, adapter in enumerate(('codex_cli_v1', 'codex_cli_framed_v1')):
            route_id = 'route-' + str(index)
            self.route(adapter, route_id)
            with patch.object(transport, 'send_request', side_effect=lambda *args: self.send(*args, kind='success')):
                self.mutate(protocol.probe_route, dict(id='good-' + str(index), route_id=route_id))
            evidence = self.artifacts.put(b'The primary source gives a finite example.', 'text/plain')
            head_id = 'head-' + str(index)
            self.mutate(protocol.record_assignment, dict(id=head_id, route_id=route_id, role='standalone',
                dossier_id=None, reviewer_id='reviewer', author_id='author', context=dict(artifact_refs=[evidence])))
            with patch.object(transport, 'send_request', side_effect=self.send):
                failed = self.mutate(protocol.probe_route, dict(id='failed-' + str(index), route_id=route_id,
                                    capacity=dict(input_tokens=5000)))['result']
            records = self.store.snapshot()['records']
            route = records['review_route'][route_id]
            response = json.loads(self.artifacts.read(failed['response']))
            request = json.loads(self.artifacts.read(failed['request']))
            self.assertEqual(response['output'], [dict(type='message', role='assistant',
                content=[dict(type='output_text', text='')])])
            self.assertEqual(response['context_evidence']['assistant_output_digest'], digest([]))
            self.assertFalse(protocol.verify_route_context(self.artifacts, route, request, response, required=True))
            with self.subTest(adapter=adapter):
                self.assertTrue(is_non_generating_capacity_refusal(self.artifacts, route, failed))
                self.assertEqual(protocol.route_state(records, self.artifacts, route_id)['probe_id'], 'good-' + str(index))
                self.assertEqual(protocol.assignment_state(records, self.artifacts, head_id)['context_status'], 'verified_for_route')
            for defect in ('diagnostic_only', 'compacted', 'partial', 'nonempty', 'whitespace',
                           'native_assistant', 'native_reasoning', 'timeout', 'uncertain',
                           'contaminated', 'runtime', 'digest'):
                changed = copy.deepcopy(failed)
                response = json.loads(self.artifacts.read(changed['response']))
                if defect == 'diagnostic_only':
                    response.pop('codex_invocation')
                elif defect == 'compacted':
                    response['context_evidence']['issues'] = ['uninspected_compaction']
                elif defect == 'partial':
                    response['usage'] = dict(output_tokens=1)
                elif defect in ('nonempty', 'whitespace'):
                    response['output'][0]['content'][0]['text'] = 'partial' if defect == 'nonempty' else ' '
                elif defect in ('native_assistant', 'native_reasoning'):
                    payload = (dict(type='message', role='assistant', content=[dict(type='output_text', text='')])
                               if defect == 'native_assistant' else dict(type='reasoning'))
                    events = response['codex_invocation']['native_rollout']
                    events.append(dict(type='response_item', payload=payload))
                    sender = plain if adapter == plain.ADAPTER else framed
                    inspected = sender.inspect_rollout(events, request, response['id'], '/fixture',
                                                        response['context_evidence']['excluded_controls'])
                    response['context_evidence'].update(inspected)
                elif defect == 'timeout':
                    response['execution']['timeout'] = True
                elif defect == 'uncertain':
                    response['execution']['returncode'] = None
                elif defect == 'contaminated':
                    controls = json.loads(self.artifacts.read(changed['controls']))
                    response['output'] = [dict(type='message', content=[dict(type='output_text', text=next(iter(controls.values())))])]
                elif defect == 'runtime':
                    changed['runtime']['version'] = 'different'
                else:
                    changed['request_digest'] = '0' * 64
                changed['response'] = self.artifacts.put(json.dumps(response).encode(), 'application/json')
                with self.subTest(adapter=adapter, defect=defect):
                    self.assertFalse(is_non_generating_capacity_refusal(self.artifacts, route, changed))
                    view = dict(records, review_route_probe=dict(records['review_route_probe'], **{changed['id']: changed}))
                    if defect not in ('runtime',):
                        self.assertNotEqual(protocol._route_state(view, self.artifacts, route_id)['context_status'], 'verified_for_route')

    def test_malformed_raw_output_finishes_failed_probe_and_replays_without_credit(self):
        self.route(transport.ADAPTER, 'https')
        original_observe = protocol._observe_https_capacity_probe
        cases = ((None, 'TypeError', False), (7, 'TypeError', False),
                 ({}, 'JSONDecodeError', False), ('', 'JSONDecodeError', False),
                 ([None], 'AttributeError', True), ([7], 'AttributeError', True),
                 (['bad'], 'AttributeError', True))
        attempts = [(raw, error, retained, pending) for raw, error, retained in cases for pending in (False, True)]
        for index, (raw_output, expected_kind, retained, pending) in enumerate(attempts):
            with self.subTest(output=raw_output, replay_pending=pending):
                payload = dict(id='raw-' + str(index), route_id='https', capacity=dict(input_tokens=5000))

                def observe(route, request, credential):
                    response = dict(id='malformed-response', model=route['model'], status='incomplete',
                                    output=raw_output, usage={})
                    # Preserve the original observation before testing receipt completion.
                    if not retained:
                        with patch.object(transport, 'send_request', return_value=response):
                            return original_observe(route, request, credential)
                    return dict(request_digest=digest(request), route_digest=digest(route),
                        runtime=route['runtime'], response=response, output=None, status='failed',
                        error=dict(kind='AttributeError', code='review_transport_failure'),
                        usage=dict(input_tokens=None, output_tokens=None))

                with patch.object(protocol, '_observe_https_capacity_probe', side_effect=observe) as sender:
                    request_id = 'request-' + payload['id']
                    if pending:
                        with patch.object(protocol, '_finish_call', side_effect=RuntimeError('Interrupted before finish')):
                            with self.assertRaisesRegex(RuntimeError, 'Interrupted before finish'):
                                protocol.probe_route(self.store, payload, expected_revision=self.store.revision,
                                                     request_id=request_id, credential='test-only')
                    receipt = protocol.probe_route(self.store, payload, expected_revision=self.store.revision,
                                                   request_id=request_id, credential='test-only')
                    result = receipt['result']
                    self.assertEqual(result['status'], 'failed')
                    self.assertEqual(result['error'], dict(kind=expected_kind, code='review_transport_failure'))
                    self.assertEqual(result['unverified_reasons'], ['call_incomplete'])
                    self.assertFalse(result['capacity_verified'])
                    self.assertFalse(result['capacity_evidence_verified'])
                    self.assertIsNone(result['verified_input_tokens'])
                    self.assertEqual(json.loads(self.artifacts.read(result['response']))['output'], raw_output)
                    revision = self.store.revision
                    for _ in range(2):
                        replay = protocol.probe_route(self.store, payload, expected_revision=revision,
                                                      request_id=request_id)
                        self.assertEqual(replay, receipt)
                        self.assertEqual(self.store.revision, revision)
                    self.assertEqual(sender.call_count, 1)

    def test_malformed_native_context_payload_finishes_failed_probe_and_replays(self):
        self.route(transport.ADAPTER, 'https')
        for index, event in enumerate((dict(type='turn_context'), dict(type='turn_context', payload=None),
                                       dict(type='turn_context', payload='bad'))):
            with self.subTest(event=event):
                payload = dict(id='context-' + str(index), route_id='https', capacity=dict(input_tokens=5000))
                response = dict(id='malformed-context', status='incomplete', output=[], usage={},
                                codex_invocation=dict(native_rollout=[event]))
                with patch.object(transport, 'send_request', return_value=response) as sender:
                    request_id = 'request-' + payload['id']
                    receipt = protocol.probe_route(self.store, payload, expected_revision=self.store.revision,
                                                   request_id=request_id, credential='test-only')
                    self.assertEqual(receipt['result']['error']['kind'], 'JSONDecodeError')
                    self.assertFalse(receipt['result']['capacity_verified'])
                    replay = protocol.probe_route(self.store, payload, expected_revision=self.store.revision,
                                                  request_id=request_id)
                    self.assertEqual(replay, receipt)
                    self.assertEqual(sender.call_count, 1)

    def test_malformed_and_unknown_failures_do_not_get_capacity_diagnosis(self):
        for index, kind in enumerate(('malformed', 'unknown')):
            self.route('codex_cli_v1', 'control-' + str(index))
            with patch.object(transport, 'send_request', side_effect=lambda *args: self.send(*args, kind=kind)):
                result = self.mutate(protocol.probe_route, dict(id=kind, route_id='control-' + str(index),
                                     capacity=dict(input_tokens=5000)))['result']
            self.assertNotIn('outcome', result)
            self.assertEqual(result['error']['kind'], 'JSONDecodeError')
            self.assertFalse(result['capacity_verified'])

    def test_historical_diagnosis_is_advisory_and_corrupt_evidence_is_uncertain(self):
        from research_harness.review_failure_class import describe_probe_failure
        self.route('codex_cli_v1', 'historical')
        with patch.object(transport, 'send_request', side_effect=self.send):
            result = self.mutate(protocol.probe_route, dict(id='old', route_id='historical',
                                capacity=dict(input_tokens=5000)))['result']
        result.pop('outcome')
        result.pop('signal')
        before = copy.deepcopy(result)
        route = self.store.snapshot()['records']['review_route']['historical']
        self.assertEqual(describe_probe_failure(route, self.artifacts, result)['outcome'], 'input_over_limit')
        self.assertEqual(result, before)
        bad = self.artifacts.put(b'{', 'application/json')
        self.assertIsNone(describe_probe_failure(route, self.artifacts, dict(result, response=bad)))

    def test_failed_B_uses_A_capacity_without_acquiring_A_context(self):
        for index, adapter in enumerate(('codex_cli_v1', 'codex_cli_framed_v1')):
            first, second = 'A-' + str(index), 'B-' + str(index)
            self.route(adapter, first)
            self.route(adapter, second)
            with patch.object(transport, 'send_request', side_effect=lambda *args: self.send(*args, kind='success')):
                self.mutate(protocol.probe_route, dict(id='measure-' + str(index), route_id=first,
                    capacity=dict(input_tokens=5000)))
            with patch.object(transport, 'send_request', side_effect=self.send):
                payload = dict(id='refused-' + str(index), route_id=second, capacity=dict(input_tokens=5000))
                receipt = self.mutate(protocol.probe_route, payload)
                report = cli.describe_review_receipt(self.store, 'review-probe', payload, receipt)
            recovery = report['probe_recovery']
            self.assertEqual(recovery['route_capacity']['input_tokens']['value'], 5000)
            self.assertEqual(recovery['route_context']['context_status'], 'unverified')
            self.assertEqual(recovery['failed_probe_capacity_credit'], 0)
            self.assertFalse(receipt['result']['capacity_verified'])


class ProspectiveSizingTests(LiteratureCase):
    def seed(self, route, *, target=10000, actual=7000, ordinary=500, utf8=False):
        records = dict(review_route={route['id']: route}, review_route_probe={})
        packet = dict(allowed_control='a' * 32, evidence_control='b' * 32, evidence='')
        request = capacity.build_capacity_probe_request(route, protocol.build_probe_prompt(route), packet, target)
        if utf8:
            self.assertGreater(capacity.measure_request(route, request)['non_ascii_share'], .05)
        key = capacity.describe_capacity_key(route)
        witness = dict(key=key, input_tokens=actual)
        records['review_route_probe']['sized'] = dict(id='sized', route_id=route['id'],
            capacity=dict(input_tokens=target), capacity_verified=True, capacity_evidence_verified=True,
            capacity_evidence=witness, request=self.artifacts.put(json.dumps(request).encode(), 'application/json'),
            usage=dict(input_tokens=actual, sends=1), recorded_revision=2)
        if ordinary is not None:
            ordinary_request = transport.request_body(route, protocol.build_probe_prompt(route),
                dict(allowed_control='a' * 32, evidence_control='b' * 32,
                     evidence='Both control strings are permitted primary evidence.'))
            records['review_route_probe']['frame'] = dict(id='frame', route_id=route['id'],
                capacity_evidence=dict(key=key, input_tokens=ordinary), capacity_evidence_verified=True,
                request=self.artifacts.put(json.dumps(ordinary_request).encode(), 'application/json'),
                usage=dict(input_tokens=ordinary, sends=1), recorded_revision=1)
        return records

    def test_calibrated_claude_offer_includes_margin_and_affine_padding(self):
        route = build_route('claude_cli_v1', 'unlisted', output=1000)
        records = self.seed(route)
        records['review_route_probe']['sized']['capacity']['input_tokens'] = 7000
        offer = capacity.describe_capacity_probe_offer(records, self.artifacts, route,
                                                       dict(tokens_upper=8000, characters=10000))
        self.assertEqual(offer['kind'], 'recovery')
        self.assertEqual(offer['input_tokens'], 9032)
        self.assertEqual(offer['reservation_tokens'], 1000)
        self.assertEqual(offer['margin_tokens'], 32)
        packet = dict(allowed_control='a' * 32, evidence_control='b' * 32, evidence='')
        request, sizing = capacity.prepare_capacity_probe_request(records, self.artifacts, route,
            protocol.build_probe_prompt(route), packet, offer['input_tokens'])
        self.assertEqual(packet['evidence'], '')
        self.assertTrue(sizing['calibrated'])
        self.assertGreater(capacity.measure_request(route, request)['tokens_upper'], 9032)
        # The provider can miss the target by 20 and still admit the original 8000 tokens.
        records['review_route_probe']['next'] = dict(id='next', route_id=route['id'],
            capacity=dict(input_tokens=9032), capacity_evidence=dict(key=capacity.describe_capacity_key(route),
            input_tokens=9012), capacity_verified=True, recorded_revision=3)
        self.assertGreaterEqual(capacity.describe_route_capacity(route, records=records)['input_tokens']['value'], 8000)

    def test_form_switch_does_not_reuse_ascii_calibration(self):
        route = build_route('claude_cli_v1', 'unlisted', output=1000)
        records = self.seed(route)
        with patch('research_harness.review_claude_transport.INPUT_LIMIT_CHARACTERS', 10000):
            packet = dict(allowed_control='a' * 32, evidence_control='b' * 32, evidence='')
            request, sizing = capacity.prepare_capacity_probe_request(records, self.artifacts, route,
                protocol.build_probe_prompt(route), packet, 20000)
        self.assertFalse(sizing['calibrated'])
        self.assertEqual(capacity.measure_request(route, request)['tokens_upper'], 20000)

    def test_descending_calibration_must_raise_the_existing_bound(self):
        route = build_route('codex_cli_v1', 'unlisted', output=1000)
        records = self.seed(route, actual=6000, ordinary=None)
        records['review_route_probe']['failed'] = dict(id='failed', route_id=route['id'],
            capacity=dict(input_tokens=10000), capacity_verified=False, recorded_revision=3)
        offer = capacity.describe_capacity_probe_offer(records, self.artifacts, route,
            dict(tokens_upper=8000, characters=8000))
        self.assertEqual((offer['kind'], offer['reason']), ('unavailable', 'calibration_cannot_raise_bound'))
        records['review_route_probe']['failed']['capacity']['input_tokens'] = 16000
        offer = capacity.describe_capacity_probe_offer(records, self.artifacts, route,
            dict(tokens_upper=12000, characters=12000))
        self.assertEqual((offer['kind'], offer['input_tokens']), ('calibration', 8000))

    def test_claude_reservation_is_capped_and_shortfall_margin_is_reported(self):
        route = build_route('claude_cli_v1', 'claude-opus-5-5', output=10000000)
        offer = capacity.describe_capacity_probe_offer(dict(review_route={route['id']: route}), self.artifacts,
                                                       route, dict(tokens_upper=700000, characters=10000))
        self.assertEqual(offer['reservation_tokens'], 128000)
        self.assertEqual(offer['required_input_tokens'], 828032)
        route = build_route('claude_cli_v1', 'unlisted', output=1000)
        records = self.seed(route)
        offer = capacity.describe_capacity_probe_offer(records, self.artifacts, route,
                                                       dict(tokens_upper=8000, characters=10000))
        self.assertEqual(offer['margin_tokens'], 3001)

    def test_floor_uses_the_same_offer_and_unbuildable_probe_does_not_claim_closure(self):
        from research_harness.errors import ResearchError
        route = build_route('codex_cli_v1', 'unlisted', output=10000000)
        records = self.seed(route, target=10000, actual=10000, ordinary=None)
        with patch.object(transport, 'CODEX_INPUT_LIMIT_CHARS', 20000):
            with self.assertRaises(ResearchError) as caught:
                capacity.require_covered_assignment(records, self.artifacts,
                    dict(id='head', route_id=route['id'], role='standalone', context={}),
                    {}, 'Return JSON.', request=transport.request_body(route, 'Return JSON.', {}), explain=True)
        self.assertNotEqual(caught.exception.details['closing_unit'], 'capacity-probe')
        self.assertIsNone(capacity.describe_floor_probe_tokens(records, self.artifacts, route,
            dict(room=0, minimum=5000000)))

    def test_documented_ceiling_visual_and_unbuildable_offer_are_unavailable(self):
        cases = ((build_route('claude_cli_v1', 'claude-opus-5-5', output=128000), 839001, 1000),
                 (build_route('codex_cli_visual_v1', 'unlisted'), 5000, 1000),
                 (build_route('codex_cli_v1', 'unlisted'), 5000000, 5000000))
        for route, tokens, characters in cases:
            offer = capacity.describe_capacity_probe_offer(dict(review_route={route['id']: route}), self.artifacts,
                                                           route, dict(tokens_upper=tokens, characters=characters))
            self.assertEqual(offer['kind'], 'unavailable')
            self.assertIsNone(offer['input_tokens'])

    def test_same_key_capacity_recomputes_receiving_reservation_without_context_credit(self):
        route = build_route('codex_cli_v1', 'unlisted', output=1000)
        records = self.seed(route, actual=6000, ordinary=None)
        receiving = dict(route, id='B', configuration=dict(route['configuration'], max_output_tokens=2000))
        records['review_route']['B'] = receiving
        report = capacity.describe_route_capacity(receiving, records=records)
        self.assertEqual(report['input_tokens']['value'], 4000)
        self.assertEqual(protocol.route_state(records, self.artifacts, 'B')['context_status'], 'unverified')
        for scope, field, value in (('route', 'endpoint', 'codex://other'), ('route', 'model', 'other'),
                ('route', 'adapter', 'codex_cli_framed_v1'), ('configuration', 'effort', 'xhigh'),
                ('runtime', 'adapter', 'other'), ('runtime', 'version', 'other'),
                ('runtime', 'controls', ['other']), ('runtime', 'credential_mode', 'other'),
                ('runtime', 'input_contract', 'other'), ('runtime', 'implementation_sha256', 'b' * 64)):
            changed = copy.deepcopy(receiving)
            (changed if scope == 'route' else changed[scope])[field] = value
            with self.subTest(scope=scope, field=field):
                self.assertEqual(capacity.describe_route_capacity(changed, records=records)['input_tokens']['value'], 0)


class ProjectionOfferTests(unittest.TestCase):
    def test_only_projected_input_gets_recovery_first_on_the_same_head(self):
        from test_session_forecast import SessionForecastTests
        from research_harness.review_plan_steps import complete_plan
        fixture = SessionForecastTests()
        self.addCleanup(fixture.doCleanups)
        fixture.setUp()
        fixture.request_texts([180000])
        plan = fixture.plan()
        records = fixture.case.read_records()
        route = records['review_route'][fixture.assignment['route_id']]
        self.artifacts = fixture.case.artifacts
        synthetic = ProspectiveSizingTests.seed(self, route, target=200000, actual=100000, ordinary=500)
        synthetic['review_route_probe']['frame']['recorded_revision'] = fixture.case.store.revision + 1
        synthetic['review_route_probe']['sized']['recorded_revision'] = fixture.case.store.revision + 2
        records['review_route_probe'].update(synthetic['review_route_probe'])
        before = copy.deepcopy(records)
        plan['details'].pop('probe_offer', None)
        result = complete_plan(records, self.artifacts, fixture.assignment, plan)
        self.assertEqual(result['details']['probe_offer']['kind'], 'recovery')
        step = result['details']['decision']['then'][0]['steps'][0]
        self.assertEqual(step['command'], 'review-probe')
        self.assertEqual(step['then'], [dict(command='review-series', assignment_id=fixture.assignment['id'])])
        self.assertEqual(records, before)
        pending = copy.deepcopy(plan)
        pending['details']['capacity_forecast']['reason'] = 'pending_turns'
        result = complete_plan(records, self.artifacts, fixture.assignment, pending)
        steps = [step for answer in result['details']['decision']['then'] for step in answer['steps']]
        self.assertFalse(any(step['command'] == 'review-probe' and 'capacity' in step.get('payload', {}) for step in steps))


if __name__ == '__main__':
    unittest.main()
