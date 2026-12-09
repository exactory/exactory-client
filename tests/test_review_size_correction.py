"""A reading correction changes one bounded string and spends one position opportunity."""

from __future__ import annotations

import copy
import json
import tempfile
import unittest
from contextlib import ExitStack, contextmanager
from pathlib import Path
from unittest.mock import patch

from research_harness import openness_reading_v7 as v7, review_output_correction as legacy
from research_harness import review_protocol as protocol, review_size_correction as correction
from research_harness import review_session_v4 as session, review_transport as transport
from research_harness import review_route_capacity as capacity
from research_harness import problem_claims, review_stop
from research_harness.errors import ResearchError
from research_harness.evidence import digest
from research_harness.storage import Store
from test_openness_reading_v7_refusal_details import ReadingRefusalCase
from test_openness_reading_v7_turns import MemoryArtifacts
from v7_capacity_fixtures import build_route


class StringSizeTests(unittest.TestCase):
    def setUp(self):
        self.route = build_route()

    def test_character_and_serialized_cost_boundaries_are_independent(self):
        for value, maximum, cost_bound, count in (
                ('g' * 600, 600, None, 0), ('g' * 601, 600, None, 1),
                ('p' * 200, 200, None, 0), ('p' * 201, 200, None, 1),
                ('a\n', 4, 4, 0), ('a\n', 4, 3, 1),
                ('x' * 4, 3, 4, 1)):
            with self.subTest(characters=len(value), maximum=maximum, cost_bound=cost_bound):
                failures = []
                correction.collect_size_failure(failures, self.route, value, path='/notes',
                    maximum_characters=maximum, maximum_cost=cost_bound)
                self.assertEqual(len(failures), count)
        failures = []
        correction.collect_size_failure(failures, self.route, 'a\n', path='/notes',
                                        maximum_characters=4, maximum_cost=3)
        self.assertEqual(failures[0], dict(path='/notes', characters=2, serialized_cost=4,
            maximum_characters=4, maximum_cost=3, character_costs=dict(quote=4, backslash=4, line_break=3)))

    def test_non_size_string_errors_are_never_collectable(self):
        for value in (None, 3, '\x00', '\ud800'):
            with self.subTest(value=repr(value)), self.assertRaises(ResearchError):
                correction.collect_size_failure([], self.route, value, path='/notes', maximum_characters=1)


class ReadingSizeTests(ReadingRefusalCase):
    def setUp(self):
        super().setUp()
        # Use the measured Claude representation while retaining the real v7 packet and validator.
        self.route = build_route()
        plan = capacity.read_chain_capacity_plan(self.artifacts, self.assignment)
        plan['route_class'].update(adapter=self.route['adapter'], model=self.route['model'], effort='max')
        self.binding['plan_digest'] = digest(plan)
        self.assignment['capacity_plan'] = dict(protocol=capacity.CAPACITY_PLAN_PROTOCOL,
            digest=digest(plan), artifact=self.artifacts.put_json(plan))
        self.assignment.update(id='reading', role='native_math', route_id='route', reviewer_id='reader',
            recorded_revision=1, route_digest=digest(self.route), packet=self.artifacts.put_json(self.packet))
        self.assignment['reading_chain'] = dict(self.chain, capacity_plan=self.assignment['capacity_plan'])

    def collect_failures(self, records, artifacts, assignment, packet, output):
        return legacy.collect_failures(records, artifacts, assignment, packet, output)

    def validate_answer(self, records, artifacts, assignment, packet, output):
        v7.validate_turn_output(packet, output, artifacts=artifacts, assignment=assignment)

    def make_packet(self, output):
        failures = self.collect_failures({}, self.artifacts, self.assignment, self.packet, output)
        return correction.build_packet(output, failures, assignment_id='reading', attempt_id='refused',
            request_digest='a' * 64, reviewer_id='reader', source_packet_digest=digest(self.packet))

    def compose(self, packet, output):
        return correction.validate_output({}, self.artifacts, self.assignment, packet, output,
            validate_answer=self.validate_answer)

    @contextmanager
    def retained_answer(self, output):
        from research_harness import review_refusal
        self.assignment['context_state'] = dict(context_status='verified_for_route')
        request = dict(original='request')
        attempt = dict(id='refused', assignment_id='reading', recorded_revision=2, status='completed',
            origin='instrumented', request=self.artifacts.put_json(request), response=None,
            request_digest=digest(request), output=self.artifacts.put_json(output))
        certificate = dict(protocol=review_refusal.PROTOCOL, assignment_id='reading', attempt_id='refused',
            output_digest=digest(output), request_digest=digest(request), recorded_revision=3)
        records = dict(review_assignment={'reading': self.assignment}, review_attempt={'refused': attempt},
            review_route={'route': self.route}, review_output_refusal={'refused': certificate})
        with ExitStack() as stack:
            stack.enter_context(patch('research_harness.review_failure_class.list_failure_position_assignments',
                                      return_value=['reading']))
            stack.enter_context(patch('research_harness.review_refusal_replacement.read_replacement_link',
                                      return_value=(None, None)))
            stack.enter_context(patch('research_harness.review_context_repair.require_current_slot'))
            stack.enter_context(patch('research_harness.problem_delivery.require_unposted_review'))
            stack.enter_context(patch.object(protocol, 'validate_assignment_inventories'))
            stack.enter_context(patch.object(protocol, '_prompt_matches', return_value=True))
            stack.enter_context(patch.object(protocol, 'authenticate_attempt', return_value=True))
            stack.enter_context(patch.object(protocol, 'route_state', return_value=dict(context_status='verified_for_route')))
            yield records

    def test_admission_retains_the_authenticated_refusal_and_measures_the_complete_request(self):
        with self.retained_answer(self.answer(notes='n' * (self.bound + 1))) as records:
            self.assignment['capacity_plan_kind'] = 'reading'
            before = copy.deepcopy(records)
            built = correction.build_request(records, self.artifacts, 'reading', 'route',
                                              collect_failures=self.collect_failures)
            self.assertEqual(built['packet']['diagnostic']['attempt_id'], 'refused')
            self.assertEqual(built['packet']['delivered_source_units'], 0)
            self.assertEqual(built['request']['instructions'], correction.PROMPT)
            self.assertEqual(records, before)
            for field, changed in (('output_digest', '0' * 64), ('request_digest', '0' * 64),
                                   ('recorded_revision', 2)):
                certificate = records['review_output_refusal']['refused']
                saved = certificate[field]
                certificate[field] = changed
                with self.subTest(field=field), self.assertRaises(ResearchError):
                    correction.prepare_packet(records, self.artifacts, 'reading', collect_failures=self.collect_failures)
                certificate[field] = saved
            with patch.object(protocol, 'authenticate_attempt', return_value=False), self.assertRaises(ResearchError):
                correction.prepare_packet(records, self.artifacts, 'reading', collect_failures=self.collect_failures)
            measure = capacity.measure_request
            with patch.object(capacity, 'measure_request', side_effect=lambda *args, **kwargs:
                              dict(measure(*args, **kwargs), fits=False)), self.assertRaises(ResearchError):
                correction.build_request(records, self.artifacts, 'reading', 'route', collect_failures=self.collect_failures)

    def test_earlier_failed_observation_does_not_block_correction_of_the_latest_refusal(self):
        with self.retained_answer(self.answer(notes='n' * (self.bound + 1))) as records:
            earlier = dict(records['review_attempt']['refused'], id='earlier', recorded_revision=1, output=None)
            records['review_attempt']['earlier'] = earlier
            with patch('research_harness.review_failure_class.classify_attempt', return_value=dict(outcome='answer_malformed')):
                packet = correction.prepare_packet(records, self.artifacts, 'reading', collect_failures=self.collect_failures)
                self.assertEqual(packet['diagnostic']['attempt_id'], 'refused')
            with patch('research_harness.review_failure_class.classify_attempt', return_value=None):
                with self.assertRaises(ResearchError):
                    correction.prepare_packet(records, self.artifacts, 'reading', collect_failures=self.collect_failures)

    def test_correction_cannot_borrow_a_larger_request_bound_than_the_original_turn(self):
        plan = capacity.read_chain_capacity_plan(self.artifacts, self.assignment)
        smallest = min(row['material_allowance'] for row in plan['task']['reading']['levels'])
        for level in plan['task']['reading']['levels']:
            if level['material_allowance'] == smallest:
                level['task_characters'] = 1
        self.binding['capacity']['level_material_allowance'] = smallest
        self.binding['plan_digest'] = digest(plan)
        self.assignment['packet'] = self.artifacts.put_json(self.packet)
        self.assignment['capacity_plan_kind'] = 'reading'
        self.assignment['capacity_plan'] = dict(protocol=capacity.CAPACITY_PLAN_PROTOCOL,
            digest=digest(plan), artifact=self.artifacts.put_json(plan))
        with self.retained_answer(self.answer(notes='n' * (self.bound + 1))) as records:
            with self.assertRaises(ResearchError) as caught:
                correction.build_request(records, self.artifacts, 'reading', 'route', collect_failures=self.collect_failures)
            self.assertEqual(caught.exception.code, 'review_route_capacity_plan_violated')

    def test_only_the_same_current_provider_and_model_can_correct(self):
        with self.retained_answer(self.answer()) as records:
            self.assertEqual(correction.read_correction_route(records, self.artifacts, self.assignment, 'route'), self.route)
            for change in (dict(adapter='responses_v1'), dict(model='another'), dict(endpoint='another')):
                records['review_route']['changed'] = dict(self.route, id='changed', **change)
                with self.subTest(change=change), self.assertRaises(ResearchError):
                    correction.read_correction_route(records, self.artifacts, self.assignment, 'changed')
            with patch.object(protocol, 'retired_routes', return_value={'route'}), self.assertRaises(ResearchError):
                correction.read_correction_route(records, self.artifacts, self.assignment, 'route')
            with patch.object(protocol, 'route_state', return_value=dict(context_status='unverified')):
                with self.assertRaises(ResearchError):
                    correction.read_correction_route(records, self.artifacts, self.assignment, 'route')

    def test_session_v4_request_uses_its_retained_contract_and_complete_validator(self):
        plan = dict(route_class=dict(adapter=self.route['adapter'], model=self.route['model'], effort='max'),
                    limits=dict(output_tokens=dict(value=128000)), targets=dict(handles=['t1']))
        body = 'Delivered source text.'
        reference = self.artifacts.put(body.encode('utf-8'), 'text/plain')
        inventory = dict(units=[dict(handle='u1', kind='fulltext', artifact=reference,
                                     identity=dict(version_id='work-v1', source_id='source'))])
        state = dict(pending_requests=[], requests=[], deliveries=[], excerpts=[],
                     allowances=dict(passages=dict(characters=1000, used=0)))
        source = dict(source_rules=session.PROTOCOL, session_turn=dict(allowances=dict(notes=20000),
            capacity=dict(answer_bound=20000),
            plan=dict(now=[dict(kind='fulltext', unit='u1', part=1, start=0, end=len(body))])),
            evidence=[dict(content=body, artifact=reference)])
        self.assignment['packet'] = self.artifacts.put_json(source)
        original = dict(schema_version=1, stage='request', notes='n' * 19500 + '\n' * 200,
                        excerpts=[], requests=[], settled_requests=[])

        validate = legacy.validate_answer
        collect = legacy.collect_failures

        with patch.object(session, 'read_bound_session', return_value=(plan, inventory, state)):
            binding = source['session_turn']
            for form in ('session_turn', 'session_final'):
                with self.subTest(form=form):
                    packet_source = (source if form == 'session_turn' else dict(source_rules=session.PROTOCOL,
                        session_final=dict(binding, request_allowances=binding['allowances']), evidence=source['evidence']))
                    self.assignment['packet'] = self.artifacts.put_json(packet_source)
                    if form == 'session_final':
                        # The original single-final validator forbids request members before size eligibility.
                        with self.assertRaises(ResearchError):
                            collect({}, self.artifacts, self.assignment, packet_source, original)
                        continue
                    with self.retained_answer(original) as records:
                        packet = correction.prepare_packet(records, self.artifacts, 'reading', collect_failures=collect)
                        corrected = correction.validate_output(records, self.artifacts, self.assignment, packet,
                            dict(path='/notes', text='The source and its qualifications remain recorded.'), validate_answer=validate)
                        self.assertEqual(corrected['requests'], [])
                        self.assertEqual(corrected['settled_requests'], [])
                        bad = dict(original, excerpts=[dict(unit='u1', text='Absent quotation.', purpose='p', targets=['t1'])])
                        with self.assertRaises(ResearchError):
                            collect(records, self.artifacts, self.assignment, packet_source, bad)

    def test_claude_notes_cost_correction_changes_only_notes_and_delivers_no_units(self):
        notes = 'n' * 19500 + '\n' * 200
        original = self.answer(notes=notes)
        before = copy.deepcopy(original)
        packet = self.make_packet(original)
        self.assertEqual(packet['diagnostic']['size']['characters'], 19700)
        self.assertEqual(packet['diagnostic']['size']['serialized_cost'], 20100)
        self.assertEqual(packet['delivered_source_units'], 0)
        self.assertEqual(set(packet), {'protocol', 'original_output', 'diagnostic', 'delivered_source_units'})
        corrected = self.compose(packet, dict(path='/notes', text='Retained qualifications and references.'))
        self.assertEqual(corrected, dict(original, notes='Retained qualifications and references.'))
        self.assertEqual(original, before)
        self.assertEqual(packet['original_output'], before)

    def test_gap_and_purpose_are_eligible_and_their_exact_upper_bound_is_accepted(self):
        excerpt = dict(unit=self.row['handle'], text=self.content[:40], purpose='p' * 201, targets=['t1'])
        for original, path, replacement in (
                (self.answer(gaps=[dict(formulation='t1', text='g' * 610)]), '/gaps/0/text', 'g' * 600),
                (self.answer(gaps=[dict(formulation='t1', text='First gap.'),
                                   dict(formulation='t2', text='g' * 610)]), '/gaps/1/text', 'g' * 600),
                (self.answer(excerpts=[excerpt]), '/excerpts/0/purpose', 'p' * 200)):
            with self.subTest(path=path):
                corrected = self.compose(self.make_packet(original), dict(path=path, text=replacement))
                self.validate_answer({}, self.artifacts, self.assignment, self.packet, corrected)

    def test_all_other_rules_must_pass_even_after_an_oversized_member(self):
        excerpt = dict(unit=self.row['handle'], text='This is absent.', purpose='A purpose.', targets=['t1'])
        for original in (self.answer(notes='n' * (self.bound + 1), excerpts=[excerpt]),
                         self.answer(gaps=[dict(formulation='t1', text='')]),
                         self.answer(notes='n' * (self.bound + 1), passage_requests=[dict(id='bad')])):
            with self.subTest(original=str(original)[:70]), self.assertRaises(ResearchError):
                self.make_packet(original)

    def test_zero_or_two_failing_members_and_scientific_answers_are_ineligible(self):
        for original in (self.answer(),
                         self.answer(notes='n' * (self.bound + 1), gaps=[dict(formulation='t1', text='g' * 610)])):
            with self.subTest(failures='none' if original == self.answer() else 'two'):
                with self.assertRaises(ResearchError) as caught:
                    self.make_packet(original)
                self.assertEqual(caught.exception.code, 'review_size_correction_ineligible')
        for stage in ('final', 'material', 'bar'):
            with self.subTest(stage=stage), self.assertRaises(ResearchError):
                correction.build_packet(dict(stage=stage, notes='x' * 3),
                    [dict(path='/notes', characters=3, maximum_characters=2)], assignment_id='a',
                    attempt_id='b', request_digest='a' * 64, reviewer_id='r', source_packet_digest='b' * 64)

    def test_output_cannot_change_another_field_or_pointer_and_is_fully_revalidated(self):
        packet = self.make_packet(self.answer(notes='n' * (self.bound + 1)))
        for output in (dict(path='/notes', text='Short', gaps=[]),
                       dict(path='/gaps/0/text', text='Short'),
                       dict(path='/notes', text='n' * (self.bound + 1)),
                       dict(path='/notes', text='n' * 19500 + '\n' * 200),
                       dict(path='/notes', text=''), dict(path='/notes', text=7),
                       dict(path='/notes', text='\x00'),
                       dict(correction='declined', reason=''),
                       dict(correction='declined', reason='Declined.', text='injected')):
            with self.subTest(output=str(output)[:80]), self.assertRaises(ResearchError):
                self.compose(packet, output)
        tampered = copy.deepcopy(packet)
        tampered['original_output']['gaps'] = [dict(formulation='t1', text='Changed.')]
        with self.assertRaises(ResearchError):
            self.compose(tampered, dict(path='/notes', text='Short'))
        self.assertIsNone(self.compose(packet, dict(correction='declined', reason='I cannot preserve the meaning.')))

    def test_target_pointers_are_canonical_and_exclude_excerpt_text_and_anchors(self):
        for path in ('/excerpts/0/text', '/passage_requests/0/anchor', '/gaps/00/text', '/gaps/-1/text',
                     '/gaps/1/text', '/notes/extra', '/value/reason'):
            with self.subTest(path=path), self.assertRaises(ResearchError):
                correction.build_packet(self.answer(notes='n' * (self.bound + 1)),
                    [dict(path=path, characters=self.bound + 1, maximum_characters=self.bound)],
                    assignment_id='a', attempt_id='b', request_digest='a' * 64,
                    reviewer_id='r', source_packet_digest='b' * 64)


class PositionAllowanceTests(unittest.TestCase):
    def setUp(self):
        self.assignment = dict(id='head')
        self.records = dict(review_assignment={'root': dict(id='root'), 'head': self.assignment})
        self.artifacts = MemoryArtifacts()

    def read_allowance(self):
        return correction.read_position_allowance(self.records, self.artifacts, self.assignment)

    def test_one_invocation_spends_an_opportunity_even_without_a_completed_observation(self):
        with patch('research_harness.review_failure_class.list_failure_position_assignments',
                   return_value=['root', 'head']), patch(
                   'research_harness.review_refusal_replacement.read_replacement_link', return_value=(None, None)):
            self.assertEqual(self.read_allowance()['remaining_replacements'], 2)
            for status in (None, 'failed', 'invalid', 'declined', 'accepted'):
                self.records['review_output_correction_invocation'] = {'size': dict(
                    id='size', assignment_id='root', protocol=correction.PROTOCOL)}
                self.records['review_output_correction'] = {} if status is None else {'size': dict(correction_status=status)}
                self.assertEqual(self.read_allowance()['remaining_replacements'], 1)
                with self.subTest(status=status), self.assertRaises(ResearchError) as caught:
                    correction.require_position_available(self.records, self.artifacts, self.assignment)
                self.assertEqual(caught.exception.code, 'review_correction_exhausted')

    def test_replacement_exhaustion_and_stops_refuse_before_building_any_request(self):
        with patch('research_harness.review_failure_class.list_failure_position_assignments',
                   return_value=['root', 'head']), patch(
                   'research_harness.review_refusal_replacement.read_replacement_link',
                   return_value=('output_refused', dict(assignment_id='prior'))):
            self.records['review_assignment']['third'] = dict(id='third')
            with patch('research_harness.review_failure_class.list_failure_position_assignments',
                       return_value=['root', 'head', 'third']):
                self.assertEqual(self.read_allowance()['remaining_replacements'], 0)
                with self.assertRaises(ResearchError):
                    correction.require_position_available(self.records, self.artifacts, self.assignment)
        self.records['review_stop'] = {'stop': dict(id='stop', scope=dict(kind='store'), release=None,
                                                   requested_revision=1, mode='graceful', reason='Owner stop.')}
        with patch.object(transport, 'request_body', side_effect=AssertionError('A stopped request was built.')):
            with self.assertRaises(ResearchError) as caught:
                correction.build_request(self.records, self.artifacts, 'head', 'route', collect_failures=None)
        self.assertEqual(caught.exception.code, 'review_chain_stopped')

    def test_the_last_opportunity_is_consumed_and_legacy_invocations_are_not_size_starts(self):
        def link(member):
            return ('output_refused', {}) if member['id'] == 'head' else (None, None)
        with patch('research_harness.review_failure_class.list_failure_position_assignments',
                   return_value=['root', 'head']), patch(
                   'research_harness.review_refusal_replacement.read_replacement_link', side_effect=link):
            self.records['review_output_correction_invocation'] = {'old': dict(
                id='old', assignment_id='root', protocol=legacy.PROTOCOL)}
            self.assertEqual(self.read_allowance()['remaining_replacements'], 1)
            self.records['review_output_correction_invocation']['size'] = dict(
                id='size', assignment_id='head', protocol=correction.PROTOCOL)
            self.assertEqual(self.read_allowance()['remaining_replacements'], 0)

    def test_a_replaced_assignment_cannot_reopen_the_same_position(self):
        self.assignment['recorded_revision'] = 1
        self.records['review_assignment']['replacement'] = dict(id='replacement', recorded_revision=2)
        with patch('research_harness.review_failure_class.list_failure_position_assignments',
                   return_value=['head', 'replacement']), patch(
                   'research_harness.review_refusal_replacement.read_replacement_link', return_value=(None, None)):
            with self.assertRaises(ResearchError) as caught:
                correction.require_position_available(self.records, self.artifacts, self.assignment)
            self.assertEqual(caught.exception.code, 'review_assignment_superseded')


class CorrectionAuthenticationTests(unittest.TestCase):
    def setUp(self):
        from research_harness import review_refusal
        self.artifacts = MemoryArtifacts()
        self.route = dict(build_route('codex_cli_v1', 'gpt-6-astra'), runtime=dict(version='fixture'))
        source = dict(reading_turn=dict(protocol=v7.PROTOCOL))
        self.assignment = dict(id='reading', route_id='route', role='result', dossier_id=None,
            reviewer_id='reader', author_id='author', recorded_revision=1, context={},
            subject=dict(kind='problem', statement_id='statement'), route_digest=digest(self.route),
            context_state=dict(context_status='verified_for_route'), packet=self.artifacts.put_json(source))
        original = dict(stage='reading', notes='long')
        original_request = dict(original='request')
        attempt = dict(id='raw', assignment_id='reading', recorded_revision=2, status='completed',
            origin='instrumented', request=self.artifacts.put_json(original_request), response=None,
            request_digest=digest(original_request), output=self.artifacts.put_json(original))
        certificate = dict(protocol=review_refusal.PROTOCOL, assignment_id='reading', attempt_id='raw',
            output_digest=digest(original), request_digest=digest(original_request), recorded_revision=3)
        self.packet = correction.build_packet(original,
            self.collect_failures({}, self.artifacts, self.assignment, source, original),
            assignment_id='reading', attempt_id='raw', request_digest=digest(original_request),
            reviewer_id='reader', source_packet_digest=digest(source))
        self.output = dict(path='/notes', text='ok')
        request = transport.request_body(self.route, correction.PROMPT, self.packet)
        response = dict(id='response', status='completed', model=self.route['model'], output=[dict(type='message', content=[dict(
            type='output_text', text=json.dumps(self.output))])])
        events = [dict(type='turn_context', payload=dict(model=self.route['model'], effort='high'))]
        response['context_evidence'] = dict(rollout_digest=digest(events))
        self.invocation = dict(id='size', assignment_id='reading', route_id='route', protocol=correction.PROTOCOL,
            recorded_revision=4, diagnostic=self.packet['diagnostic'], packet_digest=digest(self.packet),
            prompt_hash=digest(correction.PROMPT), route_digest=digest(self.route),
            request=self.artifacts.put_json(request))
        self.result = dict(self.invocation, origin='instrumented', invocation_id='size', recorded_revision=5,
            correction_status='accepted', composition=correction.COMPOSITION, status='completed',
            request_digest=digest(request), runtime=self.route['runtime'], observed_model=self.route['model'],
            response=self.artifacts.put_json(response), output=self.artifacts.put_json(self.output),
            native_rollout=self.artifacts.put_json(events), usage=dict(output_tokens=12),
            corrected_output=self.artifacts.put_json(dict(stage='reading', notes='ok')))
        self.records = dict(review_assignment={'reading': self.assignment}, review_route={'route': self.route},
            workspace=dict(problem={}), problem_selection=dict(current=dict(statement_id='statement')),
            problem_statement=dict(statement=dict(id='statement', statement='A synthetic statement.',
                                                  resolution_criteria='Prove or refute the statement.')),
            review_attempt={'raw': attempt}, review_output_refusal={'raw': certificate},
            review_output_correction_invocation={'size': self.invocation}, review_output_correction={'size': self.result})
        self.stack = ExitStack()
        self.addCleanup(self.stack.close)
        # Native authentication and inventory admission have separate integration tests.
        self.stack.enter_context(patch.object(protocol, 'verify_route_context', return_value=True))
        self.stack.enter_context(patch.object(protocol, 'authenticate_attempt', return_value=True))
        self.stack.enter_context(patch.object(protocol, 'validate_assignment_inventories'))
        self.stack.enter_context(patch.object(protocol, '_prompt_matches', return_value=True))
        self.stack.enter_context(patch.object(correction, 'read_correction_route', return_value=self.route))

    def collect_failures(self, records, artifacts, assignment, packet, output):
        failures = []
        correction.collect_size_failure(failures, self.route, output['notes'], path='/notes', maximum_characters=3)
        return failures

    def select(self):
        def validate(records, artifacts, assignment, packet, output):
            if output != dict(stage='reading', notes='ok'):
                raise ResearchError('fixture_invalid', 'The composed answer changed.')
        return correction.selected_correction(self.records, self.artifacts, 'reading',
                                              collect_failures=self.collect_failures, validate_answer=validate)

    def test_only_authenticated_composition_is_selected_and_raw_records_are_unchanged(self):
        before = copy.deepcopy(self.records)
        _, _, observed = correction.authenticate_observation(self.records, self.artifacts,
            self.invocation, self.result, collect_failures=self.collect_failures)
        self.assertEqual(observed, self.output)
        selected = self.select()
        self.assertEqual(selected['output'], dict(stage='reading', notes='ok'))
        self.assertEqual(selected['attempt_id'], 'raw')
        self.assertEqual(self.records, before)

    def test_unauthenticated_or_changed_output_is_never_selected(self):
        changes = [dict(origin='owner'), dict(protocol=legacy.PROTOCOL), dict(status='failed'),
                   dict(request_digest='0' * 64), dict(observed_model='other'), dict(runtime={}),
                   dict(recorded_revision=4), dict(composition='other'),
                   dict(output=self.artifacts.put_json(dict(path='/notes', text='injected'))),
                   dict(corrected_output=self.artifacts.put_json(dict(stage='reading', notes='injected'))),
                   dict(native_rollout=self.artifacts.put_json([])),
                   dict(usage=dict(output_tokens=128000)), dict(native_rollout_error=dict(code='invalid'))]
        for changeset in changes:
            with self.subTest(changes=changeset):
                self.records['review_output_correction']['size'] = dict(self.result, **changeset)
                self.assertIsNone(self.select())

    def test_legacy_or_duplicate_invocations_do_not_select_a_size_correction(self):
        self.invocation['protocol'] = legacy.PROTOCOL
        self.assertIsNone(self.select())
        self.invocation['protocol'] = correction.PROTOCOL
        self.records['review_output_correction_invocation']['duplicate'] = dict(self.invocation, id='duplicate')
        self.assertIsNone(self.select())

    def boundary_store(self):
        temporary = tempfile.TemporaryDirectory(dir=Path(__file__).resolve().parents[1])
        self.addCleanup(temporary.cleanup)
        store = Store(Path(temporary.name), create=True)

        def seed(tx):
            for kind in ('workspace', 'problem_statement', 'problem_selection', 'review_assignment'):
                for key, row in self.records[kind].items():
                    tx.put(kind, key, row)

        store.mutate('fixture.seed', {}, seed, expected_revision=0, request_id='seed')
        return store

    def advance_to(self, store, revision):
        while store.revision < revision:
            store.mutate('fixture.advance', {}, lambda tx: None,
                         expected_revision=store.revision, request_id='advance-' + str(store.revision))

    def retain_stop(self, requested_revision, release_revision=None, *, scope='store'):
        store = self.boundary_store()
        self.advance_to(store, requested_revision - 1)
        payload = dict(id='stop', action='stop', mode='after_turn', reason='Pause the review.')
        payload.update(scope='store') if scope == 'store' else payload.update(assignment_id='reading')
        review_stop.request_stop(store, payload, request_id='stop')
        if release_revision is not None:
            self.advance_to(store, release_revision - 1)
            review_stop.release_stop(store, dict(id='release', action='release', stop_id='stop',
                reason='Resume the review.'), request_id='release')
        self.records['review_stop'] = store.snapshot()['records']['review_stop']

    def retain_post(self, recorded_revision):
        store = self.boundary_store()
        self.advance_to(store, recorded_revision - 1)
        problem_claims.record_post_external(store, dict(id='post',
            problem_id='656c336e-e892-4c47-80d2-a71d022f4116',
            statement_digest=problem_claims.compute_statement_digest(self.records['problem_statement']['statement']),
            reason='Record the already published statement.', evidence='A synthetic external delivery receipt.'),
            expected_revision=store.revision, request_id='post')
        self.records['problem_post'] = store.snapshot()['records']['problem_post']

    def test_later_stop_does_not_invalidate_accepted_correction(self):
        for scope in ('store', 'chain'):
            with self.subTest(scope=scope):
                self.retain_stop(10, scope=scope)
                before = copy.deepcopy(self.records)
                selected = self.select()
                self.assertIsNotNone(selected)
                self.assertEqual(selected['output'], dict(stage='reading', notes='ok'))
                self.assertEqual(self.records, before)

    def test_later_post_does_not_invalidate_accepted_correction(self):
        self.retain_post(10)
        before = copy.deepcopy(self.records)
        selected = self.select()
        self.assertIsNotNone(selected)
        self.assertEqual(selected['output'], dict(stage='reading', notes='ok'))
        self.assertEqual(self.records, before)

    def test_standing_stop_at_invocation_blocks_even_when_released_later(self):
        for scope in ('store', 'chain'):
            for release_revision in (None, 8):
                with self.subTest(scope=scope, release_revision=release_revision):
                    self.retain_stop(2, release_revision, scope=scope)
                    before = copy.deepcopy(self.records)
                    with self.assertRaises(ResearchError) as caught:
                        correction.authenticate_observation(self.records, self.artifacts,
                            self.invocation, self.result, collect_failures=self.collect_failures)
                    self.assertEqual(caught.exception.code, 'review_chain_stopped')
                    self.assertIsNone(self.select())
                    self.assertEqual(self.records, before)

    def test_stop_released_before_invocation_does_not_block_correction(self):
        for scope in ('store', 'chain'):
            with self.subTest(scope=scope):
                self.retain_stop(2, 3, scope=scope)
                before = copy.deepcopy(self.records)
                selected = self.select()
                self.assertIsNotNone(selected)
                self.assertEqual(selected['output'], dict(stage='reading', notes='ok'))
                self.assertEqual(self.records, before)

    def test_post_recorded_before_invocation_blocks_correction(self):
        self.retain_post(3)
        before = copy.deepcopy(self.records)
        with self.assertRaises(ResearchError) as caught:
            correction.authenticate_observation(self.records, self.artifacts,
                self.invocation, self.result, collect_failures=self.collect_failures)
        self.assertEqual(caught.exception.code, 'problem_already_posted')
        self.assertIsNone(self.select())
        self.assertEqual(self.records, before)

    def assert_invalid_revision_is_not_selected(self, name):
        before = copy.deepcopy(self.records)
        with self.assertRaises(ResearchError) as caught:
            correction.authenticate_observation(self.records, self.artifacts,
                self.invocation, self.result, collect_failures=self.collect_failures)
        self.assertEqual(caught.exception.code, 'review_size_correction_ineligible')
        self.assertIn(name, caught.exception.message)
        self.assertIsNone(self.select())
        self.assertEqual(self.records, before)

    def test_invalid_stop_request_revisions_are_never_selected(self):
        self.retain_stop(2, 3)
        self.assertIsNotNone(self.select())
        stop = self.records['review_stop']['stop']
        for value in (False, True, None, 0, -1, '2'):
            with self.subTest(value=value):
                stop['requested_revision'] = value
                self.assert_invalid_revision_is_not_selected('requested_revision')
        with self.subTest(value='missing'):
            del stop['requested_revision']
            self.assert_invalid_revision_is_not_selected('requested_revision')

    def test_invalid_stop_release_revisions_are_never_selected(self):
        self.retain_stop(2, 3)
        self.assertIsNotNone(self.select())
        release = self.records['review_stop']['stop']['release']
        for value in (False, True, None, 0, -1, '3'):
            with self.subTest(value=value):
                release['revision'] = value
                self.assert_invalid_revision_is_not_selected('release.revision')
        with self.subTest(value='missing'):
            del release['revision']
            self.assert_invalid_revision_is_not_selected('release.revision')

    def test_non_object_stop_releases_are_never_selected(self):
        self.retain_stop(2, 3)
        self.assertIsNotNone(self.select())
        for value in (False, True, 0, 'released', []):
            with self.subTest(value=value):
                self.records['review_stop']['stop']['release'] = value
                self.assert_invalid_revision_is_not_selected('release.revision')

    def test_invalid_post_revisions_are_never_selected(self):
        self.retain_post(10)
        self.assertIsNotNone(self.select())
        post = self.records['problem_post']['post']
        for value in (False, True, None, 0, -1, '10'):
            with self.subTest(value=value):
                post['recorded_revision'] = value
                self.assert_invalid_revision_is_not_selected('recorded_revision')
        with self.subTest(value='missing'):
            del post['recorded_revision']
            self.assert_invalid_revision_is_not_selected('recorded_revision')

    def test_invalid_historical_boundaries_are_never_selected(self):
        self.assertIsNotNone(self.select())
        for value in (False, True, None, 0, -1, '4'):
            with self.subTest(value=value):
                self.invocation['recorded_revision'] = value
                self.assert_invalid_revision_is_not_selected('as_of_revision')
        with self.subTest(value='missing'):
            del self.invocation['recorded_revision']
            self.assert_invalid_revision_is_not_selected('as_of_revision')

    def test_prospective_request_is_blocked_by_current_stop(self):
        self.retain_stop(10)
        self.assert_prospective_blocked('review_chain_stopped')

    def test_prospective_request_is_blocked_by_current_post(self):
        self.retain_post(10)
        self.assert_prospective_blocked('problem_already_posted')

    def assert_prospective_blocked(self, code):
        prospective = {kind: rows for kind, rows in self.records.items()
                       if kind not in ('review_output_correction_invocation', 'review_output_correction')}
        before = copy.deepcopy(prospective)
        with self.assertRaises(ResearchError) as caught:
            correction.build_request(prospective, self.artifacts, 'reading', 'route',
                                     collect_failures=self.collect_failures)
        self.assertEqual(caught.exception.code, code)
        self.assertEqual(prospective, before)


if __name__ == '__main__':
    unittest.main()
