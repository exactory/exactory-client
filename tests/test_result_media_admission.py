"""Prospective result admission distinguishes media capability from capacity."""

import base64
import copy
import json
import unittest
from unittest.mock import patch

import test_research_problem_reviews as problem_fixtures
from codex_route_fixtures import invoke_codex, record_codex_route
from research_harness import bar_sources, research_decisions as decisions
from research_harness import review_parts as parts, review_protocol as protocol
from research_harness import review_transport as transport
from research_harness.check_mode import check_mutation
from research_harness.errors import ResearchError
from research_harness.evidence import digest
from research_harness.evaluation import Evaluation
from review_parts_fixtures import make_packet
from test_research_binary_pdf import authored_pdf


class ResultMediaAdmissionTests(unittest.TestCase):
    def setUp(self):
        self.case = case = problem_fixtures.ProblemReviewTests()
        self.addCleanup(case.doCleanups)
        case.setUp()
        case.supporting = case.artifacts.put(b'A captured field standard.', 'text/plain')
        record_codex_route(case, output_tokens=128000)
        with patch.object(protocol, 'NEW_SESSION_RULES', (bar_sources.PROTOCOL_V3,)):
            for reviewer in ('first', 'second'):
                assignment = case.assign('bar', reviewer, **case.deliver_supporting(reviewer))
                output = case.build_review_output('bar')
                invoke_codex(case, assignment['id'], output)
                case.mutate(decisions.record_value_review, dict(output, id='review-' + assignment['id'],
                    dossier_id=None, assignment_id=assignment['id']))

    def require_pdf(self, *, ascii_only=False):
        self.original = authored_pdf() + (b'' if ascii_only else b'%\xe2\xe3\xcf\xd3\n')
        self.pdf = self.case.artifacts.put(self.original, 'application/pdf')
        self.case.expected['assessment_evidence'] = [self.pdf]

    def payload(self, reviewer='first', **context):
        return dict(id='result-' + reviewer, route_id='route', dossier_id=None, role='result',
                    reviewer_id=reviewer, author_id='author', context=context)

    def refusal(self, payload, code='review_required_media_unavailable'):
        before = self.case.store.snapshot()
        with patch.object(transport, 'send_request', side_effect=AssertionError('Admission must not invoke a reviewer.')):
            for checking in (True, False):
                with self.assertRaises(ResearchError) as caught:
                    if checking:
                        check_mutation(self.case.store, protocol.record_assignment, payload,
                            expected_revision=self.case.store.revision, request_id='check-' + payload['id'], bounded_payload=payload)
                    else:
                        self.case.mutate(protocol.record_assignment, payload)
                self.assertEqual(caught.exception.code, code)
                self.assertEqual(self.case.store.snapshot(), before)
        return caught.exception.details

    def test_omitted_pdf_reports_original_bytes_for_both_slots_without_writes(self):
        self.require_pdf()
        for reviewer in ('first', 'second'):
            with self.subTest(reviewer=reviewer):
                details = self.refusal(self.payload(reviewer))
                self.assertEqual(details['slot_id'], 'bar-' + reviewer)
                self.assertEqual(details['reviewer'], reviewer)
                self.assertEqual(details['bytes'], len(self.original))
                self.assertEqual(details['artifact_sha256'], self.pdf['sha256'])
                self.assertEqual(details['representation'], 'omitted')
                self.assertEqual(details['outcome'], 'unavailable')
                self.assertEqual(details['assignment_id'], 'result-' + reviewer)
                self.assertEqual(details['author_id'], 'author')
                self.assertEqual(details['history_assignment_id'], 'bar-' + reviewer)
                prior = self.case.read_records()['review_assignment']['bar-' + reviewer]
                state = protocol.assignment_state(self.case.read_records(), self.case.artifacts, prior['id'])
                request = protocol.build_assignment_request(self.case.read_records(), self.case.artifacts, prior)
                history = transport.logical_messages(request) + [dict(role='assistant', content=json.dumps(state['output'], sort_keys=True))]
                self.assertEqual(details['history_digest'], digest(history))
                self.assertTrue({'slot_id', 'unit', 'artifact_sha256', 'representation', 'media_type', 'bytes',
                    'delivery_capability', 'outcome', 'next_action', 'assignment_id', 'reviewer', 'route_id',
                    'adapter', 'encoding', 'reason'} <= details.keys())
                self.assertNotIn('review_required_media_unavailable', parts.PLANNER_ROOM_CODES)
                self.assertNotIn('review-probe', json.dumps(details['next_action']))

    def test_ascii_only_pdf_cannot_enter_a_text_session(self):
        self.require_pdf(ascii_only=True)
        self.original.decode('ascii')
        details = self.refusal(self.payload())
        self.assertEqual(details['media_type'], 'application/pdf')
        self.assertEqual(details['delivery_capability'], 'text_only')

    def test_omission_precedes_capacity_and_extracted_text_does_not_replace_the_pdf(self):
        self.require_pdf()
        extraction = self.case.artifacts.put(b'An authored full text for acquisition testing.', 'text/plain')
        self.case.expected['assessment_evidence'].append(extraction)
        for limit in (100, 10000000):
            with self.subTest(limit=limit), patch.object(transport, 'CODEX_INPUT_LIMIT_CHARS', limit), \
                    patch.object(protocol, 'NEW_SESSION_RULES', (bar_sources.PROTOCOL_V3,)):
                details = self.refusal(self.payload())
                self.assertEqual(details['bytes'], len(self.original))
                self.assertEqual(details['artifact_sha256'], self.pdf['sha256'])

    def test_invalid_and_missing_projected_bodies_are_not_capacity_failures(self):
        self.require_pdf()
        original_evidence = protocol._evidence
        cases = [('invalid-base64', '%%%', 'review_parts_delivery_invalid'),
                 ('non-ascii-base64', '\u00e9', 'review_parts_delivery_invalid'),
                 ('altered', base64.b64encode(self.original[:-1] + b'!').decode(), 'review_parts_delivery_invalid'),
                 ('truncated', base64.b64encode(self.original[:-1]).decode(), 'review_parts_delivery_invalid'),
                 ('missing', None, 'review_required_media_unavailable')]
        for name, content, code in cases:
            def project(*args, **kwargs):
                entries = original_evidence(*args, **kwargs)
                if content is None:
                    return [entry for entry in entries if entry['artifact']['sha256'] != self.pdf['sha256']]
                for entry in entries:
                    if entry['artifact']['sha256'] == self.pdf['sha256']:
                        entry.update(encoding='base64', content=content)
                return entries
            with self.subTest(case=name), patch.object(protocol, '_evidence', side_effect=project):
                details = self.refusal(self.payload(), code)
                self.assertEqual(details['bytes'], len(self.original))
                self.assertEqual(details['representation'], 'omitted' if content is None else 'invalid')

    def test_missing_original_keeps_the_artifact_reader_failure(self):
        self.require_pdf()
        (self.case.root / self.pdf['path']).unlink()
        self.refusal(self.payload(), 'artifact_missing')

    def test_corrupt_original_keeps_the_artifact_reader_failure(self):
        self.require_pdf()
        path = self.case.root / self.pdf['path']
        path.unlink()
        path.write_bytes(self.original[:-1] + b'!')
        self.refusal(self.payload(), 'artifact_corrupt')

    def test_search_provenance_does_not_cancel_a_required_scientific_owner(self):
        self.require_pdf()
        packet = make_packet(0)
        packet['problem_evidence']['openness_searches'] = [dict(
            search=dict(id='search', queries=['bounded sequences']), sources=[dict(id='capture', response=self.pdf)])]
        packet['evidence'] = [dict(artifact=self.pdf, encoding='omitted', content='')]
        records = self.case.read_records()
        self.assertEqual(protocol.required_result_media(records, self.case.artifacts, self.payload(), packet), [])
        packet['problem_evidence']['assessment_evidence'] = [self.pdf]
        with self.assertRaises(ResearchError) as caught:
            protocol.require_result_media(records, self.case.artifacts, self.payload(), records['review_route']['route'],
                packet, slot_id='bar-first')
        self.assertEqual(caught.exception.code, 'review_required_media_unavailable')
        self.assertEqual(caught.exception.details['unit'], 'u3')
        self.assertEqual(caught.exception.details['bytes'], len(self.original))

    def test_compacted_continuation_retains_the_legacy_omitted_pdf_obligation(self):
        self.require_pdf()
        with patch.object(protocol, 'require_result_media'), \
                patch.object(parts, 'prepare_packet', side_effect=lambda records, artifacts, value, route, packet, *args, **kwargs: packet), \
                patch.object(protocol, 'NEW_SESSION_RULES', (bar_sources.PROTOCOL_V3,)):
            parent = self.case.assign('result', 'first', identifier='legacy-media')
        output = self.case.build_review_output('result')
        output['value'].update(status='unresolved', evidence=[])
        version = next(iter(self.case.read_records()['work']))
        output['source_requests'] = [dict(id='source', kind='source', version_id=version, depth='fulltext')]
        invoke_codex(self.case, parent['id'], output)
        details = self.refusal(self.payload(prior_assignment_id=parent['id']))
        self.assertEqual(details['artifact_sha256'], self.pdf['sha256'])
        self.assertEqual(details['history_assignment_id'], parent['id'])

    def test_initial_visual_and_complete_visible_keep_their_eligibility_refusals(self):
        self.require_pdf()
        self.refusal(self.payload(source_delivery='complete-visible-v1'), 'invalid_review_context')
        from capacity_evidence_fixtures import build_capacity_runtime
        from research_harness import review_codex_visual_transport as visual
        with patch.object(visual, 'runtime', return_value=build_capacity_runtime(visual.ADAPTER, fixture='initial-media')):
            self.case.mutate(protocol.record_route, dict(id='visual', adapter=visual.ADAPTER,
                model='fixture-model', endpoint='codex://local',
                configuration=dict(max_output_tokens=128000, timeout_seconds=5)))
            self.refusal(dict(self.payload(), route_id='visual'), 'review_visual_route_mismatch')

    def prepare_binary_route(self):
        from visual_capacity_fixtures import install_bounded_binary_backend
        self.case.mutate(protocol.record_route, dict(id='binary', adapter='openai_responses_v1',
            model='fixture-model', endpoint='https://api.openai.com/v1/responses',
            configuration=dict(max_output_tokens=128000, timeout_seconds=5)))
        install_bounded_binary_backend(self, [self.case.read_records()['review_route']['binary']])
        def respond_probe(route, request, credential):
            packet = json.loads(request['input'][0]['content'][len(transport.PACKET_LABEL):])
            return self.case.build_provider_response(dict(allowed_control=packet['allowed_control'],
                evidence_control=packet['evidence_control'], excluded_controls=[]))
        with patch.object(transport, 'send_request', side_effect=respond_probe):
            self.case.mutate(protocol.probe_route, dict(id='binary-probe', route_id='binary'), credential='fixture')

    def test_complete_pdf_requires_a_file_capable_representation(self):
        self.require_pdf(ascii_only=True)
        self.prepare_binary_route()
        original_evidence = protocol._evidence
        for representation in ('utf-8', 'inline-result-bytes'):
            def project(*args, **kwargs):
                entries = original_evidence(*args, **kwargs)
                for entry in entries:
                    if entry['artifact']['sha256'] == self.pdf['sha256']:
                        if representation == 'utf-8':
                            entry.update(encoding='utf-8', content=self.original.decode())
                        else:
                            entry['delivery'] = transport.RESULT_BYTES_DELIVERY
                return entries
            with self.subTest(representation=representation), patch.object(protocol, '_evidence', side_effect=project):
                details = self.refusal(dict(self.payload(), route_id='binary'))
                self.assertEqual(details['representation'], 'complete')
                self.assertEqual(details['reason'], 'required_media_representation_not_supported_by_route')

    def test_supported_whole_binary_assignment_authenticates_the_observed_original(self):
        self.require_pdf(ascii_only=True)
        self.prepare_binary_route()
        assignment = self.case.mutate(protocol.record_assignment, dict(self.payload(), route_id='binary'))['result']
        self.assertNotIn('session_chain', assignment)
        self.assertEqual(assignment['slot_id'], 'bar-first')
        output = self.case.build_review_output('result')
        output['value']['evidence'] = [self.pdf]
        output['value']['status'] = 'unresolved'
        version = next(iter(self.case.read_records()['work']))
        output['source_requests'] = [dict(id='source', kind='source', version_id=version, depth='fulltext')]
        observed = []
        def respond(route, request, credential):
            observed.append(copy.deepcopy(request))
            attached = [part for part in request['input'][-1]['content'] if part['type'] == 'input_file']
            self.assertEqual(len(attached), 1)
            self.assertEqual(base64.b64decode(attached[0]['file_data'].split(',', 1)[1]), self.original)
            return self.case.build_provider_response(output)
        with patch.object(transport, 'send_request', side_effect=respond):
            self.case.mutate(protocol.invoke_assignment, dict(id='binary-attempt', assignment_id=assignment['id']), credential='fixture')
        records = self.case.read_records()
        assignment = records['review_assignment'][assignment['id']]
        attempt = records['review_attempt']['binary-attempt']
        self.assertEqual(json.loads(self.case.artifacts.read(attempt['request'])), observed[0])
        self.assertTrue(protocol.authenticate_attempt(records, self.case.artifacts, assignment, attempt))
        from research_harness.review_delivered_evidence import read_attempt_delivery
        delivery = read_attempt_delivery(records, self.case.artifacts, assignment, attempt)
        self.assertIn(self.pdf['sha256'], delivery['current_input']['artifacts'])
        forged = copy.deepcopy(attempt)
        changed = copy.deepcopy(observed[0])
        changed['input'][-1]['content'] = changed['input'][-1]['content'][:1]
        forged['request'] = self.case.artifacts.put(json.dumps(changed).encode(), 'application/json')
        self.assertFalse(protocol.authenticate_attempt(records, self.case.artifacts, assignment, forged))
        continued = self.case.mutate(protocol.record_assignment,
            dict(self.payload(prior_assignment_id=assignment['id']), id='binary-next', route_id='binary'))['result']
        packet = json.loads(self.case.artifacts.read(continued['packet']))
        self.assertEqual(packet['problem_evidence']['delivery'], 'delivered-in-an-earlier-turn')
        self.assertEqual(continued['slot_id'], 'bar-first')


class RequiredBodyTests(unittest.TestCase):
    def test_missing_media_is_a_decision_handoff(self):
        from research_harness.stop_classes import describe_terminal
        terminal = describe_terminal('review_required_media_unavailable')
        self.assertEqual(terminal['stop_class'], 'decision')
        self.assertEqual(terminal['state'], 'handoff')
        self.assertEqual(terminal['command'], 'status')
        self.assertEqual(terminal['details']['next'], dict(kind='handoff'))

    def test_small_pdf_representation_controls(self):
        original = authored_pdf()
        import hashlib
        reference = dict(path='artifacts/pdf', sha256=hashlib.sha256(original).hexdigest(),
                         size=len(original), media_type='application/pdf')
        exact = dict(artifact=reference, encoding='base64', content=base64.b64encode(original).decode())
        cases = [(exact, 'complete', 'authenticated'),
                 (dict(exact, encoding='omitted', content=''), 'omitted', 'omitted_representation'),
                 (dict(exact, content='%%%'), 'invalid', 'invalid_base64'),
                 (dict(exact, content='\u00e9'), 'invalid', 'invalid_base64'),
                 (dict(exact, content=base64.b64encode(original[:-1] + b'!').decode()), 'invalid', 'digest_mismatch'),
                 (dict(exact, content=base64.b64encode(original[:-1]).decode()), 'invalid', 'size_mismatch'),
                 (None, 'omitted', 'missing_representation')]
        for entry, representation, reason in cases:
            with self.subTest(representation=representation, reason=reason):
                classified = parts.classify_required_body(entry, original)
                self.assertEqual(classified, dict(representation=representation, reason=reason))

    def test_malformed_entries_and_null_artifact_are_structured_refusals(self):
        from pathlib import Path
        import tempfile
        with tempfile.TemporaryDirectory() as directory:
            from research_harness.artifacts import ArtifactStore
            artifacts = ArtifactStore(Path(directory))
            original = authored_pdf()
            reference = artifacts.put(original, 'application/pdf')
            packet = make_packet(0)
            packet['problem_evidence']['assessment_evidence'] = [reference]
            for entry, reason in [([], 'invalid_representation'),
                    (dict(artifact=None, encoding='base64', content=base64.b64encode(original).decode()),
                     'invalid_artifact_binding')]:
                with self.subTest(reason=reason):
                    self.assertEqual(parts.classify_required_body(entry, original),
                                     dict(representation='invalid', reason=reason))
                    with self.assertRaises(ResearchError) as caught:
                        protocol.require_result_media({}, artifacts,
                            dict(id='result', role='result', reviewer_id='first', author_id='author'),
                            dict(id='text', adapter='codex_cli_v1'), dict(packet, evidence=[entry]), slot_id='slot')
                    self.assertEqual(caught.exception.code, 'review_parts_delivery_invalid')
                    self.assertEqual(caught.exception.details['path'], '/evidence/0')

    def test_authentic_pdf_has_distinct_sufficient_and_insufficient_capacity_results(self):
        original = authored_pdf()
        import hashlib
        reference = dict(path='artifacts/pdf', sha256=hashlib.sha256(original).hexdigest(),
                         size=len(original), media_type='application/pdf')
        packet = make_packet(0)
        packet['problem_evidence']['assessment_evidence'] = [reference]
        packet['evidence'] = [dict(artifact=reference, encoding='base64', content=base64.b64encode(original).decode())]
        inventory = parts.build_inventory(packet, 'problem_result')
        def plan(limit):
            return parts.plan_turn(packet, inventory, [], series_id='binary', input_limit=limit,
                measure=lambda value: len(parts.render_json(value)), output_tokens=128000)
        self.assertEqual(plan(50000)['review_parts']['kind'], 'read')
        with self.assertRaises(ResearchError) as caught:
            plan(100)
        self.assertIn(caught.exception.code, parts.PLANNER_ROOM_CODES)


class VisualMediaAdmissionTests(unittest.TestCase):
    def test_manifest_page_zero_cannot_satisfy_required_page_one(self):
        from test_visual_assignment_integration import VisualAssignmentIntegrationTests
        fixture = VisualAssignmentIntegrationTests()
        self.addCleanup(fixture.doCleanups)
        fixture.setUp()
        assignment = fixture.assign()
        artifacts = fixture.case.artifacts
        packet = json.loads(artifacts.read(assignment['packet']))
        manifest = packet['visual_source_delivery']
        self.assertEqual([row['page_index'] for row in manifest['pages']], [0])
        source = manifest['sources'][0]
        link = dict(version_id=source['version_id'], source_id=source['source_id'], artifact=source['original'],
                    locator=dict(kind='pdf', page_index=1, printed_page='2', region=[0, 0, 1, 1]))
        visible = copy.deepcopy(link)
        visible['locator'].update(page_index=0, printed_page='1')
        packet['problem_evidence']['assessment_evidence'] = [dict(kind='source', link=visible)]
        protocol.require_result_media(fixture.records, artifacts, assignment,
            fixture.records['review_route']['visual'], packet, slot_id=assignment['slot_id'])
        packet['problem_evidence']['assessment_evidence'] = [dict(kind='source', link=link)]
        with self.assertRaises(ResearchError) as caught:
            protocol.require_result_media(fixture.records, artifacts, assignment,
                fixture.records['review_route']['visual'], packet, slot_id=assignment['slot_id'])
        self.assertEqual(caught.exception.code, 'review_required_media_unavailable')
        self.assertEqual(caught.exception.details['artifact_sha256'], source['original']['sha256'])

    def test_visual_transition_validation_precedes_the_missing_text_capacity_path(self):
        import test_visual_result_delivery as visual_fixtures
        from research_harness import review_visual_route as bridge, review_route_capacity as capacity
        fixture = visual_fixtures.VisualResultDeliveryTests()
        self.addCleanup(fixture.doCleanups)
        admission, record, evidence, transition = (protocol.require_result_media, protocol.record_assignment,
                                                  protocol._evidence, bridge.validate_transition)
        def seed_released_parent(records, artifacts, value, route, packet, **kwargs):
            if route['adapter'] == 'codex_cli_visual_v1':
                return admission(records, artifacts, value, route, packet, **kwargs)
        def add_omitted_body(*args, **kwargs):
            entries = evidence(*args, **kwargs)
            original = fixture.artifacts.put(authored_pdf() + b'% A separate retained original.\n', 'application/pdf')
            entries.append(dict(artifact=original, encoding='omitted', content='', delivery='bytes-omitted-on-text-route'))
            self.assertIsNotNone(capacity._find_body_without_text(fixture.case.read_records(), dict(evidence=entries)))
            return entries
        def tamper_model(records, artifacts, parent, route, context):
            return transition(records, artifacts, parent, dict(route, model='different-model'), context)
        def prepare(store, payload, **kwargs):
            if payload.get('route_id') != 'visual-route':
                return record(store, payload, **kwargs)
            with patch.object(parts, 'READ_CHARACTERS', 1), \
                    patch.object(protocol, '_evidence', side_effect=add_omitted_body), \
                    patch.object(bridge, 'validate_transition', side_effect=tamper_model):
                return record(store, payload, **kwargs)
        with patch.object(protocol, 'require_result_media', side_effect=seed_released_parent), \
                patch.object(protocol, 'record_assignment', side_effect=prepare):
            with self.assertRaises(ResearchError) as caught:
                fixture.setUp()
        self.assertEqual(caught.exception.code, 'review_visual_route_mismatch')

    def test_eligible_visual_continuation_authenticates_native_manifest_and_observation(self):
        import test_visual_result_delivery as visual_fixtures
        from research_harness import review_visual_route as bridge, review_visual_sources as sources
        fixture = visual_fixtures.VisualResultDeliveryTests()
        self.addCleanup(fixture.doCleanups)
        # Seed the released text-only parent. The new visual assignment still uses
        # the prospective guard, real renderer, transition and observed-request checks.
        admission = getattr(protocol, 'require_result_media', None)
        def seed_released_parent(records, artifacts, value, route, packet, **kwargs):
            if route['adapter'] == 'codex_cli_visual_v1' and admission is not None:
                return admission(records, artifacts, value, route, packet, **kwargs)
            return None
        with patch.object(protocol, 'require_result_media', side_effect=seed_released_parent, create=True):
            fixture.setUp()
        assignment, artifacts = fixture.assignment, fixture.artifacts
        records = fixture.case.read_records()
        packet = json.loads(artifacts.read(assignment['packet']))
        parent = records['review_assignment'][assignment['history_assignment_id']]
        route = records['review_route'][assignment['route_id']]
        self.assertEqual(packet[bridge.MARKER]['previous_assignment_id'], parent['id'])
        self.assertEqual(assignment['slot_id'], parent['slot_id'])
        self.assertEqual(assignment['reviewer_id'], parent['reviewer_id'])
        self.assertEqual(assignment['author_id'], parent['author_id'])
        build_output = fixture.case.build_review_output
        def request_source(role):
            output = build_output(role)
            output['value']['status'] = 'unresolved'
            output['source_requests'] = [dict(id='visual-source', kind='source',
                version_id=fixture.native.version, depth='fulltext')]
            return output
        with patch.object(fixture.case, 'build_review_output', side_effect=request_source):
            output = fixture.observe([dict(kind='source', link=fixture.pdf_link)])
        self.assertEqual(output['value']['evidence'][-1]['link'], fixture.pdf_link)
        records = fixture.case.read_records()
        attempt = records['review_attempt']['actual-visual-attempt']
        self.assertTrue(protocol.authenticate_attempt(records, artifacts, assignment, attempt))
        self.assertTrue(sources.has_pdf_page(Evaluation.of(records, artifacts), packet, fixture.pdf_link))
        context = dict(packet=packet, history=assignment['history'], reviewer_id=assignment['reviewer_id'],
            author_id=assignment['author_id'], slot_id=assignment['slot_id'], subject=assignment['subject'], role='result')
        for change in ('parent', 'model', 'effort', 'source', 'page', 'manifest', 'renderer', 'history'):
            changed_context, changed_parent, changed_route = copy.deepcopy(context), copy.deepcopy(parent), copy.deepcopy(route)
            manifest = changed_context['packet'][sources.MARKER]
            if change == 'parent':
                changed_parent['context']['source_delivery'] = 'unverified'
            elif change == 'model':
                changed_route['model'] = 'different-model'
            elif change == 'effort':
                changed_route['configuration']['effort'] = 'low'
            elif change == 'source':
                manifest['sources'][0]['source_id'] = 'unrelated'
            elif change == 'page':
                manifest['pages'][0]['page_index'] = 1
            elif change == 'manifest':
                manifest['readings'][0]['digest'] = '0' * 64
            elif change == 'renderer':
                manifest['render_profile']['dpi'] = 1
            else:
                changed_context['history'].pop()
            with self.subTest(change=change), self.assertRaises(ResearchError):
                bridge.validate_transition(records, artifacts, changed_parent, changed_route, changed_context)
        continued = fixture.case.mutate(protocol.record_assignment, dict(id='visual-next', route_id=route['id'],
            dossier_id=None, role='result', reviewer_id='first', author_id='author',
            context=dict(prior_assignment_id=assignment['id'])))['result']
        next_packet = json.loads(artifacts.read(continued['packet']))
        self.assertEqual(next_packet['problem_evidence']['delivery'], 'delivered-in-an-earlier-turn')
        self.assertTrue(next_packet['evidence'])
        self.assertEqual(continued['slot_id'], assignment['slot_id'])
        images = {page['image']['sha256'] for page in packet[sources.MARKER]['pages']}
        damaged = dict(next_packet, evidence=[entry for entry in next_packet['evidence']
                                              if entry['artifact']['sha256'] not in images])
        with self.assertRaises(ResearchError) as caught:
            protocol.require_result_media(fixture.case.read_records(), artifacts, continued, route, damaged,
                slot_id=continued['slot_id'], history_assignment_id=assignment['id'], history=continued['history'])
        self.assertEqual(caught.exception.code, 'review_required_media_unavailable')


if __name__ == '__main__':
    unittest.main()
