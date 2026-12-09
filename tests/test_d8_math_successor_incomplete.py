"""D8: missing captured evidence preserves the math projection stop."""

from __future__ import annotations

import copy
import json
import unittest
from unittest.mock import patch

import test_openness_carried_math as math_fixtures
import openness_legacy_fixtures as legacy_fixtures
from research_harness import openness_reading as reading, openness_reading_v7 as v7
from research_harness import openness_successor as successor
from research_harness import review_protocol as protocol
from research_harness.errors import ResearchError
from research_harness.problem_openness import serialize_record
from research_harness.review_plan_steps import complete_plan


class MathSuccessorIncompleteTests(math_fixtures.MathCarriedCase):
    text_sizes = (120001,)
    route_output_tokens = 128000

    def test_preserve_projection_stop_when_successor_lacks_a_captured_response(self):
        reference = self.build_math_packet()
        self.assign('math-1', reference)
        self.assertEqual(reading.find_protocol(self.read_packet('math-1')), reading.MATH_PROTOCOL)
        before = self.store.snapshot()['records']
        records = copy.deepcopy(before)
        assignment = records['review_assignment']['math-1']
        native = json.loads(self.artifacts.read(reference))
        source_id = self.search['responses'][0]['source_id']
        response = records['source'][source_id]['response']
        native['evidence'] = [row for row in native['evidence'] if row['digest'] != response['sha256']]
        artifacts = v7._PlanningArtifacts(self.artifacts)
        assignment['context']['native_packet'] = artifacts.put(serialize_record(native), 'application/json')
        stopped = dict(state='stop', code=reading.PROJECTION_STOP, details=dict(
            estimate=False, request_measure=dict(characters=2000, character_limit=1000, fits=False)))
        original = copy.deepcopy(stopped)

        for estimate in (False, True):
            with self.subTest(estimate=estimate), \
                    patch.object(reading, 'NEW_MATH_CHAIN_PROTOCOLS', (reading.MATH_PROTOCOL_V2, reading.MATH_PROTOCOL)), \
                    patch.object(protocol.transport, 'send_request') as send:
                stopped['details']['estimate'] = estimate
                original['details']['estimate'] = estimate
                try:
                    result = complete_plan(records, artifacts, assignment, stopped)
                except ResearchError as error:
                    self.fail('The projection stop must be returned instead of raising ' + error.code)

                send.assert_not_called()
                self.assertEqual((result['state'], result['code']), ('stop', reading.PROJECTION_STOP))
                for key, value in original['details'].items():
                    self.assertEqual(result['details'][key], value)
                self.assertEqual(result['details']['successor'], dict(protocol=None, admitted=False, refusal=dict(
                    code='openness_reading_incomplete',
                    message='The openness packet does not carry the captured response of a bound search',
                    details=dict(source_id=source_id))))
                decision = result['details']['decision']
                self.assertEqual(decision['then'], [
                    dict(answer='Check the retained record', steps=[dict(command='record-check')]),
                    dict(answer='List what the workspace owes', steps=[dict(command='status')])])
                self.assertIn(
                    'No successor was admitted because required captured evidence is missing. The original projection '
                    'stop and its measurements remain recorded. Check the named source and retained record; a capacity '
                    'increase does not supply the missing evidence.', decision['owner_decides'])
                self.assertNotIn('command', result)
                self.assertNotIn('payload', result)
                self.assertEqual(stopped, original)
        self.assertEqual(self.store.snapshot()['records'], before)

    def test_refuse_assignment_when_packet_lacks_a_captured_response(self):
        native = json.loads(self.artifacts.read(self.build_math_packet()))
        records = self.store.snapshot()['records']
        source_id = self.search['responses'][0]['source_id']
        response = records['source'][source_id]['response']
        native['evidence'] = [row for row in native['evidence'] if row['digest'] != response['sha256']]
        native['reviewer']['attestation_id'] = 'review-assignment:incomplete'
        reference = self.artifacts.put(serialize_record(native), 'application/json')
        with patch.object(reading, 'NEW_MATH_CHAIN_PROTOCOLS', (reading.MATH_PROTOCOL_V2, reading.MATH_PROTOCOL)), \
                patch.object(protocol.transport, 'send_request') as send:
            with self.assertRaises(ResearchError) as caught:
                self.assign('incomplete', reference)
        self.assertEqual(caught.exception.code, 'openness_reading_incomplete')
        actual_details = {key: value for key, value in (caught.exception.details or {}).items()
                          if key != 'operation_context'}
        self.assertEqual(actual_details, dict(source_id=source_id))
        send.assert_not_called()
        self.assertEqual(self.store.snapshot()['records'], records)

    def test_admit_valid_successor_and_keep_frozen_v1_continuation(self):
        reference = self.build_math_packet()
        self.assign('math-1', reference)
        self.invoke('math-1', self.build_reading_response(self.read_packet('math-1')))
        records = self.store.snapshot()['records']
        assignment = records['review_assignment']['math-1']
        value = dict(id='math-2', role='native_math', route_id='route', dossier_id=None,
            reviewer_id='openness-reviewer', author_id='problem-author',
            context=dict(native_packet=reference, prior_assignment_id='math-1'))
        logical = protocol.build_packet(records, self.artifacts, None, 'native_math', value['reviewer_id'],
                                        **value['context'])
        expected, _ = legacy_fixtures.load_0_87_0_openness_reading().prepare_packet(
            records, self.artifacts, value, records['review_route']['route'], logical)
        with patch.object(reading, 'NEW_MATH_CHAIN_PROTOCOLS', (reading.MATH_PROTOCOL_V2, reading.MATH_PROTOCOL)), \
                patch.object(protocol.transport, 'send_request') as send:
            answer, admitted = successor.describe_math_successor_answer(records, self.artifacts, assignment)
            continuation = self.assign('math-2', reference, 'math-1')
        send.assert_not_called()
        self.assertEqual(admitted['protocol'], reading.MATH_PROTOCOL_V2)
        self.assertEqual(answer['answer'], successor.MATH_SUCCESSOR_ANSWER)
        self.assertEqual(answer['steps'][0]['command'], 'search review-packet')
        self.assertEqual(self.read_packet('math-2'), expected)
        self.assertEqual(continuation['packet_digest'], expected['digest'])
        self.assertEqual(reading.find_protocol(expected), reading.MATH_PROTOCOL)

    def test_propagate_unexpected_successor_admission_errors(self):
        reference = self.build_math_packet()
        assignment = self.assign('math-1', reference)
        records = self.store.snapshot()['records']
        for error in (ResearchError('artifact_corrupt', 'Synthetic corrupt artifact.'),
                      ValueError('Synthetic unexpected admission error.')):
            with self.subTest(error=type(error).__name__), \
                    patch.object(successor, 'admit_successor_chain', side_effect=error):
                with self.assertRaises(type(error)) as caught:
                    successor.describe_math_successor_answer(records, self.artifacts, assignment)
                self.assertIs(caught.exception, error)


if __name__ == '__main__':
    unittest.main()
