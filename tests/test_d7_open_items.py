"""D7 diagnostics and additive prompt contracts preserve historical review chains."""

from __future__ import annotations

import copy
import json
import unittest
from dataclasses import replace
from unittest.mock import patch

from research_harness import review_refusal_notice as notices
from research_harness import review_continuation as continuation, review_protocol as protocol
from research_harness import review_prompt_paragraphs as paragraphs, review_session_v4 as session
from research_harness import review_route_capacity as capacity, openness_reading as reading
from research_harness.errors import ResearchError
from research_harness.evidence import digest
import test_review_session_v4_turns as turn_fixtures
import test_review_session_v4_pages as page_fixtures
import test_review_parts_v3_pages as parts_fixtures
import test_openness_page_replacement as openness_fixtures
import test_openness_reading_math_v2_default as math_fixtures
import test_chain_stop_math_successor as successor_fixtures
import test_review_refusal_notice as notice_fixtures


CLOSING_VERSION = 'exactory-session-closing-notes-v1'
CLOSING_TEXT = ('If you return a request answer in this closing turn, notes must be nonblank, but no later turn '
                'reads them. A short remark is enough.')
HANDLES_VERSION = 'exactory-math-v2-handle-roles-v1'
HANDLES_TEXT = ('One record may appear under two handles: a handle for the body delivered in a reading turn and a '
                'handle for its inventory unit. Each handle keeps its meaning throughout the chain. In a final, '
                'page or closing answer, use the inventory citation handle allowed by that turn\'s instructions. '
                'A delivery handle is not interchangeable with it.')


class D7Case(unittest.TestCase):
    def fixture(self, kind):
        case = kind()
        self.addCleanup(case.doCleanups)
        case.setUp()
        return case


class SessionBindingTests(D7Case):
    def test_public_plan_preserves_the_binding_cause(self):
        for cause in ('missing_member', 'capacity_kind_differs', 'state_binding_differs'):
            with self.subTest(cause=cause):
                self.doCleanups()
                case = self.fixture(turn_fixtures.SessionTurnsTests)
                assignment = case.case.assign('bar', 'first', identifier='binding')
                changed = copy.deepcopy(assignment)
                if cause == 'missing_member':
                    del changed['capacity_plan_kind']
                elif cause == 'capacity_kind_differs':
                    changed['capacity_plan_kind'] = 'final'
                else:
                    _, _, state = session.read_bound_session(case.case.artifacts, assignment)
                    state = dict(state, latest_notes='A different retained state.')
                    changed['session_chain']['state'] = protocol._put_json(case.case.artifacts, state)
                case.case.put('review_assignment', assignment['id'], changed)
                action = continuation.plan_next(case.case.read_records(), case.case.artifacts, assignment['id'])
                self.assertEqual((action['state'], action['code'], action['details']['message']),
                                 ('stop', 'review_invocation_unverified', session.TURN_BINDING_MESSAGE))
                self.assertEqual(action['details'].get('cause'), cause)


class MathStopTests(D7Case):
    def test_blocked_cap_uses_the_registry_answer_and_keeps_the_refusal_message(self):
        case = self.fixture(math_fixtures.MathV2RequestTests)
        head = case.reach_request_final('math-1', case.build_math_packet(neighbours=1))
        case.send_turn(head, capped=True)
        retry = case.plan(head)
        case.send_turn(head, capped=True, attempt_id=retry['payload']['id'])
        stopped = case.plan(head)
        self.assertEqual(stopped['details']['decision']['then'][0]['answer'], 'List what this workspace holds')
        refusal = stopped['details']['export_refusal']
        self.assertEqual(refusal['code'], 'native_review_objective_unavailable')
        self.assertIn('message', refusal)
        self.assertGreater(len(refusal['message']), len('List what this workspace holds'))

    def test_checked_export_removes_only_completed_prerequisites(self):
        from research_harness import openness_successor as successor
        from research_harness.review_plan_steps import describe_step
        fixture = self.fixture(successor_fixtures.MathSuccessorSubjectTests)
        case = fixture.prepare_math_case()
        controller, claim = fixture.start_controller(case)
        minimum = fixture.build_minimum(case, 'read-1')
        spec = dict(kind='result', subject=dict(evidence_digests=[]), claim_digest=digest(claim),
                    reviewer=fixture.build_reviewer('math-1'), inputs=[], openness=minimum)
        native_ref = controller.command('review-packet', spec, None, None)['native_packet']
        head, _ = case.reach_final(native_ref)
        records = case.store.snapshot()['records']
        assignment = records['review_assignment'][head]
        native = json.loads(case.artifacts.read(native_ref))
        for open_minimum, mode in ((False, 'cap'), (True, 'cap'), (True, 'nonapproval')):
            with self.subTest(open_minimum=open_minimum, mode=mode):
                step = describe_step(records, case.artifacts, assignment, 5, open_minimum=open_minimum,
                                     checked_export=True)
                retained = copy.deepcopy(step['prerequisites'])
                completed = {'Meet the math controller review-packet requirements.',
                             'Assign its attested reviewer on a verified route.',
                             successor.MATH_REVIEWER_PREREQUISITE, successor.MATH_FRESH_ATTESTATION}
                expected = [row for row in retained if row['condition'] not in completed]
                if mode == 'nonapproval':
                    expected.append(dict(condition=continuation.MATH_REVIEW_REVISION_PREREQUISITE))
                step = continuation.describe_checked_math_export(records, case.artifacts, assignment, native,
                                                                 step, mode)
                self.assertEqual(step['prerequisites'], expected)
                self.assertEqual(step['chooses'], ['subject', 'claim_digest', 'openness', 'inputs']
                                 if mode == 'nonapproval' else ['openness'] if open_minimum else [])
                self.assertEqual(step['then'][1]['prerequisites'],
                                 [dict(condition=continuation.MATH_REVIEW_ROUTE_PREREQUISITE)])


class PromptContractTests(D7Case):
    def test_saved_contract_selects_its_version_after_a_new_version_is_registered(self):
        for name, version, packet, options in (
                ('session-closing-notes', CLOSING_VERSION, {},
                 dict(session_rules=session.PROTOCOL, turn_kind='closing')),
                ('math-v2-handle-roles', HANDLES_VERSION,
                 dict(reading_turn=dict(protocol=reading.MATH_PROTOCOL_V2)), {})):
            with self.subTest(paragraph=name):
                role = 'bar' if name == 'session-closing-notes' else 'native_math'
                registered = tuple(replace(row, versions=row.versions + ((version[:-1] + '2', '\n\nFuture text.'),))
                                   if row.name == name else row for row in paragraphs.PARAGRAPHS)
                plan = dict(prompt_contracts=dict(protocol='exactory-review-prompt-contracts-v1',
                                                  paragraph_versions=[version]))
                with patch.object(paragraphs, 'PARAGRAPHS', registered):
                    selected = paragraphs.select_prompt_parameters(role, packet, capacity_plan=plan, **options)
                self.assertEqual(selected.get('problem_paragraphs'), [version])

    def test_session_closing_notes_are_reserved_and_legacy_plans_keep_their_prompt(self):
        for legacy in (False, True):
            with self.subTest(legacy=legacy):
                self.doCleanups()
                case = self.fixture(page_fixtures.SessionPagesTests)
                original = session.check_v4_admission

                def admit(*args, **kwargs):
                    admitted = original(*args, **kwargs)
                    if legacy and admitted['state'] == 'record':
                        plan = admitted['capacity_plan']
                        plan.pop('prompt_contracts', None)
                        overlay = protocol._put_json(case.case.artifacts, plan)
                        admitted['capacity_members']['capacity_plan'].update(artifact=overlay,
                            digest=digest(plan))
                    return admitted

                with patch.object(session, 'check_v4_admission', side_effect=admit):
                    current = case.start()
                plan = capacity.read_chain_capacity_plan(case.case.artifacts, current)
                self.assertEqual(CLOSING_VERSION in plan.get('prompt_contracts', {}).get('paragraph_versions', []),
                                 not legacy)
                self.assertNotIn(CLOSING_TEXT, current['prompt']['text'])
                while 'closing' not in case.read_packet(current).get('session_final', {}):
                    current = case.advance(current)
                self.assertEqual(CLOSING_TEXT in current['prompt']['text'], not legacy)
                self.assertEqual(CLOSING_VERSION in current['prompt']['parameters'].get('problem_paragraphs', []),
                                 not legacy)
                self.assertTrue(session.authenticate_session_binding(case.case.read_records(), case.case.artifacts,
                                                                     current, case.read_packet(current)))
                request = protocol.build_assignment_request(case.case.read_records(), case.case.artifacts, current)
                bound = case.read_packet(current)['session_final']['capacity']['request_bound']
                route = case.case.read_records()['review_route'][current['route_id']]
                self.assertLessEqual(capacity.measure_request(route, request)['text_characters'], bound)
                with self.assertRaises(ResearchError) as caught:
                    session.validate_final_turn_output(case.case.read_records(), case.case.artifacts, current,
                        case.read_packet(current), dict(schema_version=1, stage='request', notes=' ', excerpts=[],
                                                       requests=[], settled_requests=[]))
                self.assertEqual(caught.exception.details['path'], '/notes')
                self.assertEqual(caught.exception.details['predicate'], 'nonblank')

    def test_closing_reservation_charges_the_entire_serialized_addition(self):
        from research_harness import review_field_classes as classes
        case = self.fixture(turn_fixtures.SessionTurnsTests)
        assignment = case.case.assign('bar', 'first', identifier='reserve')
        logical = protocol._read_json(case.case.artifacts, assignment['session_chain']['logical'])
        route = case.case.read_records()['review_route'][assignment['route_id']]
        admitted = session.check_v4_admission(case.case.read_records(), case.case.artifacts, route, 'bar', logical)
        with patch.object(paragraphs, 'SESSION_CLOSING_NOTES_PROMPT', ''):
            without = session.check_v4_admission(case.case.read_records(), case.case.artifacts, route, 'bar', logical)
        before = without['capacity_plan']['frame']['final']['fields'][classes.FRAME_DESCRIPTOR_FIELD]
        after = admitted['capacity_plan']['frame']['final']['fields'][classes.FRAME_DESCRIPTOR_FIELD]
        # The Codex packet framing escapes each of the two paragraph-separating newlines twice.
        self.assertEqual(after - before, len(CLOSING_TEXT) + 6)

    def test_math_handle_roles_are_reserved_for_new_chains_and_replay_legacy_plans(self):
        from research_harness import openness_reading_v7 as v7
        case = self.fixture(math_fixtures.MathV2RequestTests)
        native = json.loads(case.artifacts.read(case.build_math_packet()))
        route = case.read_records()['review_route']['route']
        artifacts = case.artifacts
        admitted = v7.check_v7_admission(case.read_records(), artifacts, route, native)
        self.assertEqual(admitted['state'], 'record')
        plan = admitted['capacity_plan']
        self.assertIn(HANDLES_VERSION, plan.get('prompt_contracts', {}).get('paragraph_versions', []))
        logical = dict(protocol=protocol.PROTOCOL, role='native_math', reviewer_id=native['reviewer'],
                       dossier_id=None, native=native)
        for legacy in (False, True):
            frozen = copy.deepcopy(admitted)
            if legacy:
                frozen['capacity_plan'].pop('prompt_contracts')
            packet, _ = v7.prepare_first_assignment(case.read_records(), artifacts, dict(id='handles'), route, logical, [],
                                                    admission=frozen)
            for stage in ('reading', 'final', 'page', 'closing', 'combine'):
                selected = paragraphs.select_prompt_parameters('native_math', packet,
                                                                capacity_plan=frozen['capacity_plan'])
                prompt = protocol.canonical_prompt('native_math', reading_stage=stage,
                    reading_protocol=reading.MATH_PROTOCOL_V2, **selected)
                self.assertEqual(HANDLES_TEXT in prompt['text'], not legacy)
            if not legacy:
                base = protocol.canonical_prompt('native_math', reading_stage='reading',
                                                 reading_protocol=reading.MATH_PROTOCOL_V2)
                self.assertGreaterEqual(plan['frame']['reading']['fields']['instructions'],
                                        len(base['text']) + len(HANDLES_TEXT) + 2)

    def test_math_final_still_refuses_an_unadvertised_delivery_handle(self):
        case = self.fixture(math_fixtures.MathV2RequestTests)
        head = case.reach_request_final('math-1', case.build_math_packet())
        packet = case.read_packet(head)
        assignment = case.read_records()['review_assignment'][head]
        inventory = json.loads(case.artifacts.read(assignment['reading_chain']['inventory']))
        shown = {row['handle'] for row in packet['reading_final']['evidence_units']['rows']}
        alias = next(body['handle'] for body in inventory['material']
                     if len(body['units']) == 1 and body['units'][0] in shown and body['handle'] not in shown)
        output = math_fixtures.drivers.stub.build_math_final(packet, packet['reading_final'])
        output['findings']['openness']['evidence'] = [dict(ref=alias)]
        refusal = case.invoke(head, output)['output_refusal']
        self.assertEqual(refusal['code'], 'invalid_reference_handle')
        self.assertEqual(refusal['details']['path'], '/findings/openness/evidence/0')


class PageOwnershipTests(D7Case):
    def test_closing_owned_composed_refusal_keeps_its_replacement_notice(self):
        from codex_route_fixtures import invoke_codex
        from research_harness import review_failure_class as failures
        case = self.fixture(page_fixtures.SessionPagesTests)
        current = case.start()
        while 'closing' not in case.read_packet(current).get('session_final', {}):
            current = case.advance(current)
        output = case.answer(current)
        output['bindings'].remove('/stage')
        invoke_codex(case.case, current['id'], output)
        frozen = copy.deepcopy(case.case.read_records())
        action = failures.plan_after_failure(frozen, case.case.artifacts, current['id'])
        self.assertEqual(action['state'], 'replace')
        following = case.case.mutate(protocol.record_assignment, action['payload'])['result']
        notice = case.read_packet(following)['output_refusal']
        self.assertIn('composed_finding', notice)
        self.assertNotIn('composed_review', notice['refused'][-1]['details'])
        self.assertIn(CLOSING_TEXT, following['prompt']['text'])
        for kind, rows in frozen.items():
            for identifier, row in rows.items():
                self.assertEqual(case.case.read_records()[kind][identifier], row)

    def test_parts_page_checks_the_citation_locator_before_accepting_the_page(self):
        case = self.fixture(parts_fixtures.PagedSeriesTests)
        assignment = case.reach_page(case.start(0))
        text = 'A delivered part.'
        reference = case.case.artifacts.put(text.encode(), 'text/plain')
        citation = dict(kind='source', link=dict(version_id='arxiv:0001.00000v1', source_id='synthetic-source',
            artifact=reference, locator=dict(kind='span', start=0, end=len(text) + 1, sha256='0' * 64,
                                             excerpt=text)))
        output, field = case.answer_citing(assignment, citation)
        receipt = case.invoke(assignment, output)
        refusal = receipt['output_refusal']
        self.assertEqual((refusal['code'], refusal['check']), ('invalid_locator', 'evidence.locator'))
        self.assertEqual(refusal['details']['path'],
                         '/targets/0/fields/' + field.replace('~', '~0').replace('/', '~1'))
        action = continuation.plan_next(case.case.read_records(), case.case.artifacts, assignment['id'])
        self.assertEqual(action['state'], 'replace')

    def test_composed_refusal_stops_only_when_an_authenticated_page_owns_the_path(self):
        from codex_route_fixtures import invoke_codex
        from research_harness import review_failure_class as failures, openness_final_pages
        for family in ('session-v4', 'v7', 'parts-v3'):
            with self.subTest(family=family):
                self.doCleanups()
                if family == 'session-v4':
                    case = self.fixture(page_fixtures.SessionPagesTests)
                    current = case.start()
                    page_id = current['id']
                    path = next(iter(case.answer(current)['targets'][0]['fields']))
                    while 'closing' not in case.read_packet(current).get('session_final', {}):
                        current = case.advance(current)
                    head, artifacts = current['id'], case.case.artifacts
                    store = case.case.store
                    records = case.case.read_records
                    output = case.answer(current)
                    invoke = lambda answer: invoke_codex(case.case, head, answer)
                    flag, code, check = 'composed_review', 'invalid_value_review', 'review.value'
                    owner_module = session
                elif family == 'parts-v3':
                    case = self.fixture(parts_fixtures.PagedSeriesTests)
                    current = case.reach_page(case.start(0))
                    page_id = current['id']
                    path = next(iter(case.answer(current)['targets'][0]['fields']))
                    while case.packet(current)['review_parts'].get('final_form') != 'closing':
                        current = case.advance(current)
                    head, artifacts = current['id'], case.case.artifacts
                    store = case.case.store
                    records = case.case.read_records
                    output = case.answer(current)
                    invoke = lambda answer: case.invoke(current, answer)
                    flag, code, check = 'composed_output', 'invalid_value_review', 'review.value'
                    owner_module = parts_fixtures.parts
                else:
                    case = self.fixture(openness_fixtures.PageReplacementTests)
                    native = case.export_targets(9)
                    head, _ = case.start_final(native)
                    page_id = head
                    path = '/findings/openness/coverage/0'
                    while reading.find_stage(case.read_packet(head)) != 'closing':
                        receipt = case.invoke(head, case.answer(case.read_packet(head)))
                        self.assertNotIn('output_refusal', receipt)
                        following = 'ownership-%d' % len(case.store.snapshot()['records']['review_assignment'])
                        case.assign(following, native, prior=head)
                        head = following
                    artifacts = case.artifacts
                    store = case.store
                    records = lambda: case.store.snapshot()['records']
                    output = case.answer(case.read_packet(head))
                    invoke = lambda answer: case.invoke(head, answer)
                    flag, code, check = 'composed_finding', 'openness_finding_invalid', 'openness.finding'
                    owner_module = openness_final_pages

                def composed_only(*args, **kwargs):
                    error = ResearchError(code, 'A composed-only page rule failed.', dict(path=path, **{flag: True}))
                    error.contract_check = check
                    raise error

                with patch.object(owner_module, 'validate_composite_output', side_effect=composed_only):
                    invoke(output)
                    frozen = records()
                    assignment = frozen['review_assignment'][head]
                    attempt = next(row for row in frozen['review_attempt'].values() if row['assignment_id'] == head)
                    notice = notices.build_refusal_notice(frozen, artifacts, (attempt['id'],),
                                                          enforce_bounded_limit=True)
                    self.assertIn('composed_finding', notice)
                    self.assertNotIn(flag, notice['refused'][0]['details'])
                    action = failures.plan_after_failure(frozen, artifacts, head)
                    self.assertEqual((action['state'], action['code']), ('stop', 'review_slot_exhausted'))
                    self.assertEqual(action['details']['page_assignment_id'], page_id)
                    self.assertEqual(action['details']['path'], path)
                    self.assertIn('A replacement closing answer cannot change that page.', action['details']['message'])
                    self.assertNotIn('payload', action)
                    public = continuation.plan_next(frozen, artifacts, head)
                    self.assertIn(public['state'], ('handoff', 'stop'))
                    self.assertEqual(public['details']['page_assignment_id'], page_id)
                    self.assertEqual(public['details']['refusal']['details']['message'],
                                     'A composed-only page rule failed.')
                    from research_harness.review_series import run_series
                    with patch.object(protocol.transport, 'send_request', side_effect=AssertionError('No closing call')):
                        self.assertEqual(run_series(store, head, emit=lambda row: None), 3)


class ComposedNoticeTests(unittest.TestCase):
    def test_generic_details_omit_composed_flags(self):
        records, _, diagnoses = notice_fixtures.WireNoticeTests().build_records(dict(value='A refused finding.'))
        details = diagnoses['attempt']['details']
        details.update(composed_finding=True, composed_review=True, composed_output=True)
        entry = notices._build_refused_entry(records['review_output_refusal']['attempt'], diagnoses['attempt'],
                                             notices._measure_serialized_value)
        self.assertEqual(entry['details'], {})
