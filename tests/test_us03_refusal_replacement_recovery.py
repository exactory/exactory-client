"""Prospective refusal slots, measured caps and append-only origin recovery."""

from __future__ import annotations

import copy
import hashlib
import json
import unittest
from pathlib import Path
from unittest.mock import patch

from research_harness import review_parts as legacy, review_parts_v3 as parts
from research_harness import review_protocol as protocol, review_refusal as refusal
from research_harness import review_refusal_notice as notices
from research_harness import review_refusal_replacement as replacement
from research_harness import review_route_capacity as capacity
from research_harness.evidence import digest
from research_harness.errors import ResearchError
from codex_route_fixtures import invoke_codex, limit_codex_input
import test_review_parts_native as native_fixtures
from test_review_parts_v3 import make_turn_output
from test_review_parts_v3_turn import read_case
from test_review_route_capacity import build_route


class ProspectiveRefusalTests(unittest.TestCase):
    def native_case(self, *, output_tokens=20000):
        case = native_fixtures.NativePartsTests()
        record_route = native_fixtures.record_codex_route

        def configure_route(*args, **kwargs):
            return record_route(*args, **dict(kwargs, output_tokens=output_tokens))

        with patch.object(native_fixtures, 'record_codex_route', side_effect=configure_route):
            case.setUp()
        self.addCleanup(case.doCleanups)
        selected = patch.object(legacy, 'NEW_SERIES_PROTOCOLS', (parts.PROTOCOL, legacy.PROTOCOL))
        selected.start()
        self.addCleanup(selected.stop)
        case.limit_input()
        limit_codex_input(case, 100000)
        return case

    def refused_root(self, defect='handle'):
        case = self.native_case()
        first = case.assign()
        self.assertEqual(first[legacy.KEY]['protocol'], parts.PROTOCOL)
        self.assertNotIn('slot_id', first)
        self.assertNotIn('prior_assignment_id', first['context'])
        packet = case.read_packet(first)
        self.assertEqual(len(packet[parts.GROUPS_KEY]), 1)
        output = make_turn_output(packet)
        if defect == 'handle':
            output['cards'][0]['group']['handle'] = 'altered'
        else:
            output['cards'][0]['summary'] = 'x' * 5000
        receipt = invoke_codex(case, first['id'], output)
        self.assertEqual(receipt['output_refusal']['code'], 'invalid_value_review')
        return case, first

    def refusal_payload(self, first, identifier='replacement'):
        return dict({key: copy.deepcopy(first[key]) for key in
                    ('role', 'route_id', 'dossier_id', 'reviewer_id', 'author_id')},
                    id=identifier, context=dict(first['context'], output_refusal={'assignment_id': first['id']}))

    def test_implicit_v3_root_materializes_slot_for_handle_and_length_refusals(self):
        for defect in ('handle', 'length'):
            with self.subTest(defect=defect):
                case, first = self.refused_root(defect)
                records = case.store.snapshot()['records']
                before = digest(records)
                successor = protocol.record_assignment(case.store, self.refusal_payload(first),
                    expected_revision=case.store.revision, request_id='replace')['result']
                self.assertEqual(successor.get('slot_id'), protocol.context_repair.slot_id(records, first))
                replacement.validate_replacement_origin(case.store.snapshot()['records'], case.artifacts, successor)
                self.assertEqual(digest({kind: {key: case.store.snapshot()['records'][kind][key] for key in rows}
                                         for kind, rows in records.items()}), before)

    def test_sibling_parts_constructors_preserve_implicit_and_explicit_slots(self):
        from research_harness import operations
        import review_parts_fixtures as fixtures
        for selected_protocol in (legacy.PROTOCOL, parts.PROTOCOL):
            for explicit in (False, True):
                with self.subTest(protocol=selected_protocol, explicit=explicit):
                    case = self.native_case()
                    freeze = operations.immutable_record

                    def explicit_root(records, kind, identifier, record):
                        if explicit and kind == 'review_assignment' and identifier == 'first':
                            record['slot_id'] = 'first'
                        return freeze(records, kind, identifier, record)

                    with patch.object(legacy, 'NEW_SERIES_PROTOCOLS', (selected_protocol,)), \
                            patch.object(operations, 'immutable_record', side_effect=explicit_root):
                        first = case.assign()
                    self.assertEqual(first[legacy.KEY]['protocol'], selected_protocol)
                    packet = case.read_packet(first)
                    output = make_turn_output(packet) if selected_protocol == parts.PROTOCOL else fixtures.make_output(packet)
                    output.pop('kind')
                    invoke_codex(case, first['id'], output)
                    successor = protocol.record_assignment(case.store, self.refusal_payload(first),
                        expected_revision=case.store.revision, request_id='replace')['result']
                    records = case.store.snapshot()['records']
                    self.assertEqual(successor['slot_id'], protocol.context_repair.slot_id(records, first))
                    replacement.validate_replacement_origin(records, case.artifacts, successor)

    def test_capacity_inherited_v3_predecessor_keeps_the_original_slot(self):
        from codex_route_fixtures import build_codex_response
        from test_review_output_profile import build_row
        measured = patch.object(capacity, 'read_profile_priors', return_value=[
            dict(build_row(level=None, kind=kind, thinking=1), largest_output_tokens=12)
            for kind in ('single', 'read', 'combine', 'check', 'final')])
        measured.start()
        self.addCleanup(measured.stop)
        case = self.native_case(output_tokens=128000)
        first = case.assign()

        def incomplete(route, request, credential):
            response = build_codex_response(route, request, {})
            response['status'] = 'incomplete'
            response['usage']['output_tokens'] = route['configuration']['max_output_tokens']
            return response

        with patch.object(protocol.transport, 'send_request', side_effect=incomplete):
            protocol.invoke_assignment(case.store, dict(id='over-cap', assignment_id=first['id']),
                credential='fixture', expected_revision=case.store.revision, request_id='over-cap')
        capacity_payload = self.refusal_payload(first, 'smaller')
        capacity_payload['context'] = dict(capacity_replacement=first['id'])
        smaller = protocol.record_assignment(case.store, capacity_payload,
            expected_revision=case.store.revision, request_id='smaller')['result']
        self.assertEqual(smaller['capacity_replacement_of'], first['id'])
        bad = make_turn_output(case.read_packet(smaller))
        bad['cards'][0]['group']['handle'] = 'altered'
        invoke_codex(case, smaller['id'], bad)
        successor = protocol.record_assignment(case.store, self.refusal_payload(smaller),
            expected_revision=case.store.revision, request_id='replace')['result']
        records = case.store.snapshot()['records']
        self.assertEqual(successor['slot_id'], protocol.context_repair.slot_id(records, first))
        replacement.validate_replacement_origin(records, case.artifacts, successor)


class MeasuredReadCapTests(unittest.TestCase):
    def measured_answer(self, route, target):
        packet, output, plan = read_case()
        packet[legacy.KEY]['capacity']['answer_bound'] = 4000
        output['cards'][0]['summary'] = 'a'
        output['cards'][0]['summary'] += 'x' * (target - capacity.measure_capacity_value(route, output))
        self.assertEqual(capacity.measure_capacity_value(route, output), target)
        return packet, output, plan

    def test_plain_and_framed_whole_answer_boundaries(self):
        for adapter in ('codex_cli_v1', 'codex_cli_framed_v1'):
            route = build_route(adapter)
            for measured in (3999, 4000, 4001):
                with self.subTest(adapter=adapter, measured=measured):
                    packet, output, plan = self.measured_answer(route, measured)
                    if measured <= 4000:
                        parts._validate_read(packet, output, {}, route, plan)
                        continue
                    with self.assertRaises(ResearchError) as caught:
                        parts._validate_read(packet, output, {}, route, plan)
                    details = caught.exception.details
                    self.assertEqual(details['whole_answer_characters'], measured)
                    self.assertEqual(details['whole_answer_allowance'], 4000)
                    self.assertEqual(details['cards_characters'], capacity.measure_capacity_value(route, output['cards']))
                    self.assertEqual(details['cards_allowance'], 80000)
                    self.assertEqual(details['measurement'], 'route-framed-serialized-characters-v1')

    def test_cards_bound_is_independent_and_reports_both_failed_bounds(self):
        for adapter in ('codex_cli_v1', 'codex_cli_framed_v1'):
            route = build_route(adapter)
            for cards_size in (79999, 80000, 80001):
                packet, _, plan = read_case()
                packet[parts.GROUPS_KEY] = [dict(handle='g%d' % i, characters=10000) for i in range(8)]
                output = make_turn_output(packet)
                for card in output['cards']:
                    card['summary'] = 'a' * 9800
                room = cards_size - capacity.measure_capacity_value(route, output['cards'])
                output['cards'][0]['summary'] += 'x' * room
                self.assertEqual(capacity.measure_capacity_value(route, output['cards']), cards_size)
                for whole_bound in (4000, 100000):
                    packet[legacy.KEY]['capacity']['answer_bound'] = whole_bound
                    with self.subTest(adapter=adapter, cards=cards_size, whole=whole_bound):
                        if cards_size <= 80000 and whole_bound == 100000:
                            parts._validate_read(packet, output, {}, route, plan)
                        else:
                            with self.assertRaises(ResearchError) as caught:
                                parts._validate_read(packet, output, {}, route, plan)
                            self.assertEqual(caught.exception.details['cards_characters'], cards_size)
                            if cards_size > 80000:
                                self.assertIn('Shorten both.' if whole_bound == 4000 else 'Shorten the cards array.',
                                              caught.exception.message)

    def test_raw_3990_bytes_can_exceed_the_measured_limit(self):
        route = build_route('codex_cli_v1')
        packet, output, plan = read_case()
        packet[legacy.KEY]['capacity']['answer_bound'] = 4000
        output['cards'][0]['summary'] = '\n' * 100
        serialize = lambda: json.dumps(output, ensure_ascii=False, separators=(',', ':')).encode()
        output['cards'][0]['summary'] += 'x' * (3990 - len(serialize()))
        self.assertEqual(len(serialize()), 3990)
        self.assertGreater(capacity.measure_capacity_value(route, output), 4000)
        with self.assertRaises(ResearchError) as caught:
            parts._validate_read(packet, output, {}, route, plan)
        self.assertGreater(caught.exception.details['whole_answer_characters'], 4000)


class VersionedNoticeTests(unittest.TestCase):
    def test_old_cap_certificate_is_derived_without_rewriting_it(self):
        helper = ProspectiveRefusalTests()
        self.addCleanup(helper.doCleanups)
        case, first = helper.refused_root('length')
        records = case.store.snapshot()['records']
        certificate = records['review_output_refusal']['attempt-first']
        for key in refusal.READ_CAP_NOTICE_FIELDS:
            certificate['details'].pop(key)
        certificate['details']['message'] = parts.READ_ANSWER_LIMIT_MESSAGE
        before = digest(records)
        for form in ('whole', 'bounded'):
            notice = notices.build_refusal_notice(records, case.artifacts, ('attempt-first',), form=form)
            entry = notice['refused'][0]
            self.assertEqual(entry['cap_diagnostics_source'], 'authenticated_output')
            self.assertEqual(entry['details']['whole_answer_allowance'],
                             case.read_packet(first)[legacy.KEY]['capacity']['answer_bound'])
            self.assertTrue(all(type(entry['details'][key]) is int for key in refusal.READ_CAP_NOTICE_FIELDS[:-1]))
        self.assertEqual(digest(records), before)
        certificate['details']['whole_answer_characters'] = 1
        with self.assertRaises(ResearchError):
            notices.build_refusal_notice(records, case.artifacts, ('attempt-first',))

    def test_v1_notice_bytes_match_the_retained_golden(self):
        import test_review_refusal_notice as fixtures
        helper = fixtures.WireNoticeTests()
        golden = json.loads((Path(__file__).parent / 'fixtures' /
                             'refusal-notice-no-plan-2f9507fd.json').read_text())
        for shape in ('quotes', 'backslashes', 'newlines', 'json'):
            records, artifacts, diagnoses = helper.build_records(helper.build_refused_output(shape, 10000))
            for form in ('whole', 'bounded'):
                notice = notices.build_refusal_notice(records, artifacts, ('attempt',), form=form,
                                                     diagnoses=diagnoses, protocol=notices.PROTOCOL)
                self.assertEqual(hashlib.sha256(notices._serialize_value(notice).encode()).hexdigest(),
                                 golden['notices'][shape + '-10000'][form])

    def test_whole_and_bounded_v2_keep_cap_numbers_and_exact_paragraph_versions(self):
        from research_harness import review_prompt_paragraphs as paragraphs
        helper = ProspectiveRefusalTests()
        self.addCleanup(helper.doCleanups)
        case, first = helper.refused_root('length')
        records = case.store.snapshot()['records']
        certificate = records['review_output_refusal']['attempt-first']
        for form in ('whole', 'bounded'):
            notice = notices.build_refusal_notice(records, case.artifacts, ('attempt-first',), form=form)
            self.assertEqual(notice['protocol'], 'exactory-review-output-refusal-notice-v2')
            entry = notice['refused'][0]
            self.assertEqual(entry['cap_diagnostics_source'], 'refusal_certificate')
            for key in refusal.READ_CAP_NOTICE_FIELDS:
                self.assertEqual(entry['details'][key], certificate['details'][key])
            packet = notices.attach_refusal_notice(case.read_packet(first), notice)
            prompt = legacy.build_packet_prompt('native_math', first['prompt']['parameters']['base_prompt']['parameters'], packet)
            self.assertIn(paragraphs.refusal_paragraph_version(notice), prompt['parameters'][paragraphs.PARAMETER])
            self.assertTrue(paragraphs.matches_packet_paragraphs(prompt, 'native_math', packet))
            bad = copy.deepcopy(prompt)
            bad['parameters'][paragraphs.PARAMETER][-1] = paragraphs.REFUSAL_PARAGRAPH_VERSIONS[form]
            self.assertFalse(paragraphs.matches_packet_paragraphs(bad, 'native_math', packet))


class HistoricalRecoveryTests(unittest.TestCase):
    def historical_case(self, ordinal=1, *, revived=False):
        from research_harness import operations, automatic_overrides
        helper = ProspectiveRefusalTests()
        self.addCleanup(helper.doCleanups)
        case, prior = helper.refused_root()
        if ordinal == 2:
            prior = protocol.record_assignment(case.store, helper.refusal_payload(prior, 'ordinary-one'),
                expected_revision=case.store.revision, request_id='ordinary-one')['result']
            bad = make_turn_output(case.read_packet(prior))
            bad['cards'][0]['group']['handle'] = 'altered-again'
            invoke_codex(case, prior['id'], bad)
        if revived:
            classify = refusal.classify_observed_output

            def upgraded(records, artifacts, identifier):
                return None if identifier == 'attempt-first' else classify(records, artifacts, identifier)

            upgrade = patch.object(refusal, 'classify_observed_output', side_effect=upgraded)
            upgrade.start()
            self.addCleanup(upgrade.stop)
        freeze, build = operations.immutable_record, notices.build_refusal_notice

        def legacy_freeze(records, kind, identifier, value):
            if kind == 'review_assignment' and identifier == 'malformed':
                value.pop('slot_id', None)
            return freeze(records, kind, identifier, value)

        def legacy_notice(*args, **kwargs):
            kwargs.setdefault('protocol', notices.PROTOCOL)
            return build(*args, **kwargs)

        with patch.object(operations, 'immutable_record', side_effect=legacy_freeze), \
                patch.object(notices, 'build_refusal_notice', side_effect=legacy_notice):
            malformed = protocol.record_assignment(case.store, helper.refusal_payload(prior, 'malformed'),
                expected_revision=case.store.revision, request_id='malformed')['result']
        records = case.store.snapshot()['records']
        self.assertNotIn('slot_id', malformed)
        with self.assertRaises(ResearchError) as caught:
            replacement.validate_replacement_origin(records, case.artifacts, malformed)
        self.assertEqual(caught.exception.code, 'review_refusal_replacement_origin_invalid')
        stop = automatic_overrides.record_series_stop(case.store,
            dict(state='stop', head_id=malformed['id'], code=caught.exception.code, details={}))
        self.assertFalse(stop.get('read_errors'))
        return case, prior, malformed, stop

    def recovery_payload(self, prior, malformed, stop, ordinal=1, identifier='recovered'):
        binding = dict(assignment_id=prior['id'],
            recovery_protocol='exactory-review-output-refusal-recovery-v1', assignment_digest=digest(prior),
            malformed_assignment_id=malformed['id'], malformed_assignment_digest=digest(malformed),
            stop_id=stop['id'], stop_digest=digest(stop), replacement_ordinal=ordinal)
        return dict({key: copy.deepcopy(malformed[key]) for key in
                    ('route_id', 'dossier_id', 'role', 'reviewer_id', 'author_id')}, id=identifier,
                    context=dict(replacement.read_position_context(malformed), output_refusal=binding))

    def test_append_only_recovery_selects_head_and_replays_assignment_and_run_once(self):
        from research_harness import review_continuation as continuation, review_failure_class as failures
        from codex_route_fixtures import build_codex_response
        case, prior, malformed, stop = self.historical_case()
        before = case.store.snapshot()['records']
        frozen = digest(before)
        old_artifacts = {path: path.read_bytes() for path in (case.root / 'research' / 'sources').rglob('*')
                         if path.is_file()}
        self.assertTrue(old_artifacts)
        counts = failures.count_position(before, case.artifacts, malformed)
        payload = self.recovery_payload(prior, malformed, stop)
        receipt = protocol.record_assignment(case.store, payload,
            expected_revision=case.store.revision, request_id='recover')
        recovered = receipt['result']
        self.assertEqual(protocol.record_assignment(case.store, payload,
            expected_revision=0, request_id='recover'), receipt)
        records = case.store.snapshot()['records']
        self.assertEqual(digest({kind: {key: records[kind][key] for key in rows}
                                 for kind, rows in before.items()}), frozen)
        self.assertTrue(all(path.read_bytes() == body for path, body in old_artifacts.items()))
        self.assertEqual(protocol.find_replacement(records, prior)['id'], malformed['id'])
        self.assertEqual(protocol.find_replacement(records, malformed)['id'], recovered['id'])
        self.assertIsNone(protocol.find_replacement(records, recovered))
        for member in (prior, malformed, recovered):
            self.assertEqual(continuation._find_head(records, case.artifacts, member['id'])['id'], recovered['id'])
            if member != recovered:
                with self.assertRaises(ResearchError) as caught:
                    replacement.require_selected_output(records, member)
                self.assertEqual(caught.exception.details['assignment_id'], recovered['id'])
        self.assertEqual(failures.count_position(records, case.artifacts, recovered), counts)
        self.assertEqual(set(failures.list_failure_position_assignments(records, case.artifacts, recovered)),
                         {prior['id'], malformed['id'], recovered['id']})
        self.assertEqual([row[0]['id'] for row in parts.list_series(records, case.artifacts, recovered['id'])],
                         [prior['id'], malformed['id'], recovered['id']])
        packet = case.read_packet(recovered)
        old_packet = case.read_packet(malformed)
        self.assertEqual({k: v for k, v in packet.items() if k not in ('digest', 'output_refusal')},
                         {k: v for k, v in old_packet.items() if k not in ('digest', 'output_refusal')})
        self.assertEqual(parts.observe_series(records, case.artifacts, recovered['id']), [])
        output = make_turn_output(packet)
        calls = []

        def send(route, request, credential):
            calls.append(request)
            return build_codex_response(route, request, output)

        with patch.object(protocol.transport, 'send_request', side_effect=send):
            run_payload = dict(id='recovered-attempt', assignment_id=recovered['id'])
            run = protocol.invoke_assignment(case.store, run_payload, credential='fixture',
                expected_revision=case.store.revision, request_id='run-recovered')
            self.assertEqual(protocol.invoke_assignment(case.store, run_payload, credential='fixture',
                expected_revision=0, request_id='run-recovered'), run)
        self.assertEqual(len(calls), 1)
        records = case.store.snapshot()['records']
        replacement.validate_recovery_origin(records, case.artifacts, recovered)
        self.assertEqual(len(parts.observe_series(records, case.artifacts, recovered['id'])), 1)
        self.assertFalse(parts.verify_series(records, case.artifacts, recovered['id'])['complete'])
        hook = replacement.validate_administrative_recovery_edge(records, case.artifacts, recovered)
        self.assertEqual(hook['protocol'], 'exactory-review-refusal-recovery-v1')
        self.assertEqual(hook['replaced_assignment_id'], malformed['id'])
        self.assertEqual(hook['refusal_assignment_id'], prior['id'])
        capacity_child = dict(copy.deepcopy(recovered), id='capacity-descendant',
            capacity_replacement_of=recovered['id'], recorded_revision=case.store.revision + 1)
        self.assertIsNone(replacement.read_recovery_closure_edge(records, capacity_child))
        replacement.validate_replacement_origin(records, case.artifacts, capacity_child)
        from research_harness import problem_delivery
        closure_records = dict(records)
        closure_records['review_assignment'] = dict(records['review_assignment'], **{capacity_child['id']: capacity_child})
        closure_records['problem_post'] = {'unrelated': {'statement_digest': '0' * 64}}
        self.assertEqual(problem_delivery.find_review_closure_root(
            closure_records, capacity_child, case.artifacts)['id'], prior['id'])
        self.assertEqual(continuation.list_chain_heads(closure_records, case.artifacts), [capacity_child['id']])
        later = copy.deepcopy(records)
        later.setdefault('review_invocation', {})['late-pending'] = dict(id='late-pending',
            assignment_id=prior['id'], recorded_revision=case.store.revision + 1)
        replacement.validate_recovery_origin(later, case.artifacts, recovered)
        with self.assertRaises(ResearchError) as caught:
            replacement.require_current_recovery_position(later, case.artifacts, recovered)
        self.assertEqual(caught.exception.code, 'review_invocation_pending')

    def test_recovery_and_capacity_descendant_share_posted_closure_and_head_selection(self):
        from research_harness import operations, automatic_overrides, problem_claims, problem_delivery
        from research_harness import review_continuation as continuation
        from test_review_parts_v3 import RecordedSeriesTests
        # Load the stop workflow before this fixture installs its claim-contract stub.
        __import__('research_harness.review_series')
        fixture = RecordedSeriesTests()
        self.addCleanup(fixture.doCleanups)
        fixture.setUp()
        from test_review_output_profile import build_row
        measured = patch.object(capacity, 'read_profile_priors', return_value=[
            dict(build_row(level=None, kind=kind, thinking=1), largest_output_tokens=12)
            for kind in ('single', 'read', 'combine', 'check', 'final')])
        measured.start()
        self.addCleanup(measured.stop)
        fixture.oversized(count=3, characters=60000, limit=100000)
        prior = fixture.assign()
        self.assertEqual(prior['review_parts']['protocol'], parts.PROTOCOL)
        bad = make_turn_output(fixture.packet(prior))
        bad.pop('kind')
        fixture.invoke(prior, bad)
        case = fixture.case
        freeze, build = operations.immutable_record, notices.build_refusal_notice
        def retain_missing_slot(records, kind, identifier, value):
            if kind == 'review_assignment' and identifier == 'malformed':
                value.pop('slot_id', None)
            return freeze(records, kind, identifier, value)
        def legacy_notice(*args, **kwargs):
            kwargs.setdefault('protocol', notices.PROTOCOL)
            return build(*args, **kwargs)
        helper = ProspectiveRefusalTests()
        with patch.object(operations, 'immutable_record', side_effect=retain_missing_slot), \
                patch.object(notices, 'build_refusal_notice', side_effect=legacy_notice):
            malformed = case.mutate(protocol.record_assignment, helper.refusal_payload(prior, 'malformed'))['result']
        stop = automatic_overrides.record_series_stop(case.store, dict(state='stop', head_id=malformed['id'],
            code='review_refusal_replacement_origin_invalid', details={}))
        recovered = case.mutate(protocol.record_assignment, self.recovery_payload(prior, malformed, stop))['result']
        records = case.read_records()
        self.assertEqual(problem_delivery.find_review_closure_root(records, recovered, case.artifacts)['id'], prior['id'])
        self.assertEqual([key for key in continuation.list_chain_heads(records, case.artifacts)
                          if records['review_assignment'][key]['role'] == 'result'], [recovered['id']])
        from codex_route_fixtures import build_codex_response
        def incomplete(route, request, credential):
            response = build_codex_response(route, request, {})
            response['status'] = 'incomplete'
            response['usage']['output_tokens'] = route['configuration']['max_output_tokens']
            return response
        with patch.object(protocol.transport, 'send_request', side_effect=incomplete):
            case.mutate(protocol.invoke_assignment, dict(id='recovered-cap', assignment_id=recovered['id']),
                        credential='fixture')
        payload = {key: copy.deepcopy(recovered[key]) for key in
                   ('route_id', 'dossier_id', 'role', 'reviewer_id', 'author_id')}
        payload.update(id='capacity-descendant', context=dict(capacity_replacement=recovered['id']))
        child = case.mutate(protocol.record_assignment, payload)['result']
        self.assertEqual(child['capacity_replacement_of'], recovered['id'])
        self.assertEqual(replacement.read_recovery_binding(child), replacement.read_recovery_binding(recovered))
        self.assertLess(fixture.packet(child)['review_parts']['capacity']['material_allowance'],
                        fixture.packet(recovered)['review_parts']['capacity']['material_allowance'])
        statement = problem_claims.find_current_statement(case.read_records())
        case.mutate(problem_claims.record_post_external, dict(id='post',
            problem_id='656c336e-e892-4c47-80d2-a71d022f4116',
            statement_digest=problem_claims.compute_statement_digest(statement),
            reason='The exact synthetic claim was published.', evidence='Synthetic publication receipt.'))
        records = case.read_records()
        self.assertIsNone(replacement.read_recovery_closure_edge(records, child))
        self.assertEqual([key for key in continuation.list_chain_heads(records, case.artifacts)
                          if records['review_assignment'][key]['role'] == 'result'], [child['id']])
        for row in (prior, recovered, child):
            with self.subTest(assignment=row['id']):
                self.assertEqual(problem_delivery.find_review_post(records, row, case.artifacts)['id'], 'post')
                self.assertEqual(problem_delivery.find_review_closure_root(records, row, case.artifacts)['id'], prior['id'])
                with self.assertRaises(ResearchError) as caught:
                    problem_delivery.require_unposted_review(records, row, case.artifacts)
                self.assertEqual(caught.exception.code, 'problem_already_posted')
        with self.assertRaises(ResearchError):
            problem_delivery.find_review_post(records, malformed, case.artifacts)
        report = continuation.annotate_review_obligations(records, case.artifacts,
            dict(review={}, obligations=[], next=None), context_failures=[])
        self.assertEqual(report['next']['code'], 'problem_already_posted')
        for field in ('slot_id', 'reviewer_id', 'route_id'):
            corrupted = copy.deepcopy(records)
            corrupted['review_assignment'][child['id']][field] = 'forged'
            with self.subTest(field=field), self.assertRaises(ResearchError):
                problem_delivery.find_review_post(corrupted, corrupted['review_assignment'][child['id']], case.artifacts)

    def test_schema_and_record_binding_tamper_controls(self):
        case, prior, malformed, stop = self.historical_case()
        payload = self.recovery_payload(prior, malformed, stop)
        for key, value in (('recovery_protocol', 'unknown'), ('replacement_ordinal', True),
                           ('assignment_digest', 'A' * 64), ('extra', 1)):
            changed = copy.deepcopy(payload)
            changed['context']['output_refusal'][key] = value
            with self.subTest(key=key), self.assertRaises(ResearchError) as caught:
                protocol.record_assignment(case.store, changed, expected_revision=case.store.revision,
                                           request_id='tamper-' + key)
            self.assertEqual(caught.exception.code, 'review_refusal_recovery_invalid')

    def test_planner_proposes_deterministic_recovery(self):
        from research_harness import review_failure_class as failures
        case, prior, malformed, stop = self.historical_case()
        records = case.store.snapshot()['records']
        plan = failures.plan_origin_recovery(records, case.artifacts, malformed)
        self.assertEqual(plan['state'], 'replace')
        self.assertEqual(plan['command'], 'review-assignment')
        self.assertEqual(plan['payload']['id'], 'refusal-recovery-' + digest([
            replacement.RECOVERY_PROTOCOL, malformed['id'], digest(malformed)])[:32])
        self.assertEqual(plan['request_id'], 'review-refusal-recovery:' +
                         digest(plan['payload']['context']['output_refusal']))

    def test_both_consumed_ordinals_are_preserved_and_not_renewed(self):
        from research_harness import review_failure_class as failures
        helper = ProspectiveRefusalTests()
        for ordinal in (1, 2):
            with self.subTest(ordinal=ordinal):
                case, prior, malformed, stop = self.historical_case(ordinal)
                payload = self.recovery_payload(prior, malformed, stop, ordinal)
                recovered = protocol.record_assignment(case.store, payload,
                    expected_revision=case.store.revision, request_id='recover')['result']
                records = case.store.snapshot()['records']
                self.assertEqual(failures.count_position(records, case.artifacts, recovered)['replacements'],
                                 dict(capacity=0, output_refused=ordinal))
                edge = replacement.read_recovery_closure_edge(records, recovered)
                self.assertEqual(edge['replacement_ordinal'], ordinal)
                bad = make_turn_output(case.read_packet(recovered))
                bad['cards'][0]['group']['handle'] = 'refused-after-recovery'
                invoke_codex(case, recovered['id'], bad)
                next_payload = helper.refusal_payload(recovered, 'next-ordinary')
                if ordinal == 1:
                    following = protocol.record_assignment(case.store, next_payload,
                        expected_revision=case.store.revision, request_id='next-ordinary')['result']
                    self.assertEqual(failures.count_position(case.store.snapshot()['records'], case.artifacts,
                        following)['replacements']['output_refused'], 2)
                else:
                    with self.assertRaises(ResearchError) as caught:
                        protocol.record_assignment(case.store, next_payload,
                            expected_revision=case.store.revision, request_id='next-ordinary')
                    self.assertEqual(caught.exception.code, 'review_slot_exhausted')

    def test_recovery_rejects_independent_identity_and_evidence_tampering(self):
        from research_harness.review_staged_protocol import ControllerArtifacts
        case, prior, malformed, stop = self.historical_case()
        base = case.store.snapshot()['records']
        for member in ('reviewer_id', 'author_id', 'route_id', 'subject', 'slot_id', 'session_id', 'cursor',
                       'request', 'certificate', 'output', 'missing_stop', 'wrong_stop', 'pending', 'ambiguous',
                       'same_slot_competitor', 'used_failed', 'pending_prior', 'uncertified_completed'):
            records = copy.deepcopy(base)
            p = records['review_assignment'][prior['id']]
            m = records['review_assignment'][malformed['id']]
            retained_stop = records['review_series_stop'][stop['id']]
            if member in ('reviewer_id', 'author_id', 'route_id', 'subject', 'slot_id', 'session_id'):
                m[member] = 'changed'
            elif member == 'cursor':
                packet = case.read_packet(m)
                packet[legacy.KEY]['turn'] += 1
                packet['digest'] = digest({k: v for k, v in packet.items() if k != 'digest'})
                m['packet'] = protocol._put_json(case.artifacts, packet)
                m['packet_digest'] = packet['digest']
            elif member in ('request', 'output'):
                records['review_attempt']['attempt-first'][member] = case.artifacts.put(b'{}', 'application/json')
            elif member == 'certificate':
                records['review_output_refusal']['attempt-first']['output_digest'] = '0' * 64
            elif member == 'missing_stop':
                records['review_series_stop'].clear()
            elif member == 'wrong_stop':
                retained_stop['plan']['head_id'] = prior['id']
            elif member == 'pending':
                records.setdefault('review_invocation', {})['pending'] = dict(
                    id='pending', assignment_id=malformed['id'], recorded_revision=stop['recorded_revision'])
            elif member == 'ambiguous':
                records.setdefault('review_reservation', {})['waiting'] = dict(
                    id='waiting', assignment_id=malformed['id'], state='waiting',
                    recorded_revision=stop['recorded_revision'])
            elif member == 'same_slot_competitor':
                competitor = dict(copy.deepcopy(p), id='competing-reviewer', reviewer_id='another-reviewer',
                    slot_id=protocol.context_repair.slot_id(records, p), recorded_revision=stop['recorded_revision'])
                records['review_assignment'][competitor['id']] = competitor
            elif member == 'used_failed':
                records.setdefault('review_attempt', {})['used'] = dict(id='used', assignment_id=m['id'],
                    status='failed', recorded_revision=stop['recorded_revision'])
            elif member == 'uncertified_completed':
                unproven = dict(copy.deepcopy(records['review_attempt']['attempt-first']),
                    id='uncertified', recorded_revision=m['recorded_revision'] - 1)
                records['review_attempt'][unproven['id']] = unproven
            else:
                records.setdefault('review_invocation', {})['pending-prior'] = dict(
                    id='pending-prior', assignment_id=p['id'], recorded_revision=stop['recorded_revision'])
            payload = self.recovery_payload(p, m, retained_stop)
            with self.subTest(member=member), self.assertRaises(ResearchError) as caught:
                replacement.prepare_origin_recovery(records, ControllerArtifacts(case.artifacts), payload,
                    case.store.revision + 1, read_committed_request=case.store.committed_request)
            self.assertIn(caught.exception.code, ('review_refusal_recovery_invalid',
                'review_refusal_recovery_conflict', 'review_refusal_recovery_ambiguous', 'review_invocation_pending'))

    def test_competing_recovery_and_different_request_inputs_are_refused(self):
        case, prior, malformed, stop = self.historical_case()
        payload = self.recovery_payload(prior, malformed, stop)
        protocol.record_assignment(case.store, payload, expected_revision=case.store.revision, request_id='recover')
        with self.assertRaises(ResearchError) as caught:
            protocol.record_assignment(case.store, payload, expected_revision=case.store.revision,
                                       request_id='second-recovery')
        self.assertEqual(caught.exception.code, 'review_refusal_recovery_conflict')
        with self.assertRaises(ResearchError) as caught:
            protocol.record_assignment(case.store, dict(payload, id='different'),
                                       expected_revision=case.store.revision, request_id='recover')
        self.assertEqual(caught.exception.code, 'request_id_conflict')

    def test_recovery_preserves_a_revived_ancestor_in_the_frozen_notice(self):
        case, prior, malformed, stop = self.historical_case(2, revived=True)
        old_notice = case.read_packet(malformed)['output_refusal']
        self.assertEqual([entry['status'] for entry in old_notice['refused']], ['not_refused', 'refused'])
        recovered = protocol.record_assignment(case.store, self.recovery_payload(prior, malformed, stop, ordinal=2),
            expected_revision=case.store.revision, request_id='recover')['result']
        notice = case.read_packet(recovered)['output_refusal']
        self.assertEqual([entry['status'] for entry in notice['refused']], ['not_refused', 'refused'])
        self.assertEqual(notice['refused'][0], old_notice['refused'][0])
        replacement.validate_recovery_origin(case.store.snapshot()['records'], case.artifacts, recovered)

    def test_receipt_capability_and_stop_receipt_are_required(self):
        from research_harness.review_staged_protocol import ControllerArtifacts
        case, prior, malformed, stop = self.historical_case()
        records = case.store.snapshot()['records']
        payload = self.recovery_payload(prior, malformed, stop)
        for reader in (None, lambda key: None,
                       lambda key: dict(operation='review.assignment', payload={'stop': stop},
                                        response=dict(result=stop, revision=stop['recorded_revision']))):
            with self.subTest(reader=reader), self.assertRaises(ResearchError) as caught:
                replacement.prepare_origin_recovery(records, ControllerArtifacts(case.artifacts), payload,
                    case.store.revision + 1, read_committed_request=reader)
            self.assertEqual(caught.exception.code, 'review_refusal_recovery_invalid')

    def test_exhausted_ordinal_and_retained_requested_stop_are_not_reset(self):
        from research_harness.review_staged_protocol import ControllerArtifacts
        case, prior, malformed, stop = self.historical_case()
        records = case.store.snapshot()['records']
        payload = self.recovery_payload(prior, malformed, stop, ordinal=3)
        with self.assertRaises(ResearchError) as caught:
            replacement.prepare_origin_recovery(records, ControllerArtifacts(case.artifacts), payload,
                case.store.revision + 1, read_committed_request=case.store.committed_request)
        self.assertEqual(caught.exception.code, 'review_slot_exhausted')
        records = copy.deepcopy(records)
        records['review_stop'] = {'retained-stop': dict(id='retained-stop', release=None, requested_revision=1,
            mode='chain', reason='Requested stop.', scope=dict(kind='chain', root_assignment_id=malformed['id'],
                                                             slot_id=None, role=malformed['role'], dossier_id=None))}
        payload = self.recovery_payload(prior, malformed, stop)
        with self.assertRaises(ResearchError) as caught:
            replacement.prepare_origin_recovery(records, ControllerArtifacts(case.artifacts), payload,
                case.store.revision + 1, read_committed_request=case.store.committed_request)
        self.assertEqual(caught.exception.code, 'review_chain_stopped')

    def test_recovery_traversal_rejects_missing_parents_cycles_and_competing_edges(self):
        from research_harness import review_continuation as continuation
        case, prior, malformed, stop = self.historical_case()
        recovered = protocol.record_assignment(case.store, self.recovery_payload(prior, malformed, stop),
            expected_revision=case.store.revision, request_id='recover')['result']
        base = case.store.snapshot()['records']
        for defect in ('missing', 'cycle', 'competitor', 'crossed_slot', 'same_slot'):
            records = copy.deepcopy(base)
            r = records['review_assignment'][recovered['id']]
            if defect == 'missing':
                records['review_assignment'].pop(malformed['id'])
            elif defect == 'cycle':
                records['review_assignment'][malformed['id']]['context']['output_refusal']['assignment_id'] = r['id']
            elif defect == 'competitor':
                other = dict(copy.deepcopy(malformed), id='other', recorded_revision=r['recorded_revision'] + 1)
                records['review_assignment'][other['id']] = other
            elif defect == 'same_slot':
                other = dict(copy.deepcopy(prior), id='other', reviewer_id='another-reviewer',
                    slot_id=r['slot_id'], recorded_revision=r['recorded_revision'] + 1)
                records['review_assignment'][other['id']] = other
            else:
                r['slot_id'] = 'crossed'
            with self.subTest(defect=defect):
                with self.assertRaises(ResearchError):
                    continuation._find_head(records, case.artifacts, prior['id'])
                with self.assertRaises(ResearchError):
                    replacement.read_recovery_closure_edge(records, r)


class ReplacementLookupBoundaryTests(unittest.TestCase):
    def assignment(self, identifier='a', **changes):
        row = dict(id=identifier, role='bar', dossier_id='dossier', route_id='route',
                   route_digest='0' * 64, reviewer_id='reviewer', author_id='author',
                   context={}, recorded_revision=1)
        row.update(changes)
        return row

    def test_crossed_slot_capacity_child_is_not_selected(self):
        parent = self.assignment()
        child = self.assignment('child', capacity_replacement_of='a', slot_id='crossed', recorded_revision=2)
        records = {'review_assignment': {'a': parent, 'child': child}}
        self.assertIsNone(protocol.find_replacement(records, parent))

    def test_capacity_child_keeps_same_position_identity(self):
        parent = self.assignment()
        for field in ('role', 'dossier_id', 'subject', 'route_id', 'reviewer_id', 'author_id', 'context'):
            child = self.assignment('child', capacity_replacement_of='a', slot_id='a', recorded_revision=2)
            child[field] = ({'prior_assignment_id': 'other'} if field == 'context' else
                            {'kind': 'problem'} if field == 'subject' else 'other')
            records = {'review_assignment': {'a': parent, 'child': child}}
            with self.subTest(field=field):
                self.assertIsNone(protocol.find_replacement(records, parent))

    def test_rejected_capacity_child_cannot_reenter_successor_fallbacks(self):
        from research_harness.storage import _FILTER_FIELDS
        original = _FILTER_FIELDS['review_assignment'] - replacement.REPLACEMENT_ASSIGNMENT_FILTER_FIELDS
        for registered in (False, True):
            filters = original | (replacement.REPLACEMENT_ASSIGNMENT_FILTER_FIELDS if registered else frozenset())
            for fallback in ('continuation', 'unread', 'initial'):
                for field in ('slot_id', 'reviewer_id', 'route_id'):
                    scientific = self.assignment('scientific')
                    parent = self.assignment(context={'prior_assignment_id': 'scientific'}, recorded_revision=2)
                    if fallback == 'initial':
                        parent.update(role='adjudicator', context={})
                    child = dict(copy.deepcopy(parent), id='child', capacity_replacement_of='a',
                                 slot_id='a', recorded_revision=3)
                    if fallback == 'unread':
                        child['context']['unread'] = {'assignment_id': 'a'}
                    child[field] = 'crossed'
                    records = {'review_assignment': {'scientific': scientific, 'a': parent, 'child': child}}
                    with self.subTest(registered=registered, fallback=fallback, field=field), \
                            patch.dict(_FILTER_FIELDS, review_assignment=filters):
                        self.assertIsNone(protocol.find_replacement(records, parent))

    def test_rejected_capacity_child_cannot_reenter_output_successor_fallback(self):
        for field in ('slot_id', 'reviewer_id', 'route_id'):
            scientific = self.assignment('scientific')
            parent = self.assignment(context={'context_repair': {'assignment_id': 'scientific'}}, recorded_revision=2)
            child = dict(copy.deepcopy(parent), id='child', capacity_replacement_of='a',
                         slot_id='a', recorded_revision=3)
            child[field] = 'crossed'
            records = {'review_assignment': {'scientific': scientific, 'a': parent, 'child': child}}
            with self.subTest(field=field):
                self.assertIsNone(replacement.find_output_successor(records, parent))

    def test_matching_capacity_child_of_a_scientific_continuation_is_selected(self):
        from research_harness.storage import _FILTER_FIELDS
        original = _FILTER_FIELDS['review_assignment'] - replacement.REPLACEMENT_ASSIGNMENT_FILTER_FIELDS
        for registered in (False, True):
            filters = original | (replacement.REPLACEMENT_ASSIGNMENT_FILTER_FIELDS if registered else frozenset())
            scientific = self.assignment('scientific')
            parent = self.assignment(context={'prior_assignment_id': 'scientific'}, recorded_revision=2)
            child = dict(copy.deepcopy(parent), id='child', capacity_replacement_of='a', slot_id='a', recorded_revision=3)
            records = {'review_assignment': {'scientific': scientific, 'a': parent, 'child': child}}
            with self.subTest(registered=registered), patch.dict(_FILTER_FIELDS, review_assignment=filters):
                self.assertEqual(protocol.find_replacement(records, parent)['id'], 'child')

    def test_unrelated_malformed_refusal_does_not_break_ordinary_lookup(self):
        parent = self.assignment()
        for binding in ({'assignment_id': 'unrelated', 'unexpected': True},
                        {'malformed_assignment_id': 'unrelated'}, ['invalid'], None):
            other = self.assignment('other', context={'output_refusal': binding}, recorded_revision=2)
            records = {'review_assignment': {'a': parent, 'other': other}}
            with self.subTest(binding=binding):
                self.assertIsNone(protocol.find_replacement(records, parent))

    def test_relevant_malformed_refusal_is_still_rejected(self):
        parent = self.assignment()
        other = self.assignment('other', context={'output_refusal': {'assignment_id': 'a', 'unexpected': True}},
                                recorded_revision=2)
        with self.assertRaises(ResearchError) as caught:
            protocol.find_replacement({'review_assignment': {'a': parent, 'other': other}}, parent)
        self.assertEqual(caught.exception.code, 'review_refusal_recovery_invalid')

    def test_registered_parent_predicates_preserve_slots_and_lookup_isolation(self):
        from research_harness.storage import _FILTER_FIELDS
        self.assertEqual(replacement.REPLACEMENT_ASSIGNMENT_FILTER_FIELDS, frozenset((
            'capacity_replacement_of', 'context.output_refusal.malformed_assignment_id')))
        registered = _FILTER_FIELDS['review_assignment'] | replacement.REPLACEMENT_ASSIGNMENT_FILTER_FIELDS
        with patch.dict(_FILTER_FIELDS, review_assignment=registered):
            parent = self.assignment()
            other = self.assignment('other', context={'output_refusal': {'assignment_id': 'unrelated', 'extra': 1}},
                                    recorded_revision=2)
            records = {'review_assignment': {'a': parent, 'other': other}}
            self.assertIsNone(protocol.find_replacement(records, parent))
            child = self.assignment('child', capacity_replacement_of='a', slot_id='crossed', recorded_revision=3)
            records['review_assignment']['child'] = child
            self.assertIsNone(protocol.find_replacement(records, parent))
            child.update(slot_id='a', reviewer_id=' REVIEWER ')
            self.assertEqual(protocol.find_replacement(records, parent)['id'], 'child')


class RecoveryRecordBoundaryTests(unittest.TestCase):
    def retained_recovery(self):
        prior = ReplacementLookupBoundaryTests().assignment()
        malformed = dict(copy.deepcopy(prior), id='malformed', recorded_revision=2,
                         review_parts={'protocol': 'exactory-review-parts-v3'},
                         context={'output_refusal': {'assignment_id': 'a'}})
        stop = dict(id='stop', recorded_revision=3, assignment_id='malformed', origin='harness',
                    code='review_refusal_replacement_origin_invalid',
                    plan={'code': 'review_refusal_replacement_origin_invalid', 'head_id': 'malformed', 'state': 'stop'})
        recovered = dict(copy.deepcopy(malformed), id='recovered', slot_id='a', recorded_revision=4)
        recovered['context']['output_refusal'] = dict(
            assignment_id='a', assignment_digest=digest(prior), malformed_assignment_id='malformed',
            malformed_assignment_digest=digest(malformed), stop_id='stop', stop_digest=digest(stop),
            recovery_protocol=replacement.RECOVERY_PROTOCOL, replacement_ordinal=1)
        records = dict(review_assignment={'a': prior, 'malformed': malformed, 'recovered': recovered},
                       review_series_stop={'stop': stop})
        return records, recovered

    def refresh_digests(self, records, recovered):
        binding = recovered['context']['output_refusal']
        for kind, identifier, field in (('review_assignment', 'a', 'assignment_digest'),
                                        ('review_assignment', 'malformed', 'malformed_assignment_digest'),
                                        ('review_series_stop', 'stop', 'stop_digest')):
            binding[field] = digest(records[kind][identifier])

    def assert_invalid_nested_assignment(self, field, value):
        for identifier in ('a', 'malformed', 'recovered'):
            records, recovered = self.retained_recovery()
            row = records['review_assignment'][identifier]
            row[field] = copy.deepcopy(value)
            self.refresh_digests(records, recovered)
            for reader in (lambda: replacement._validate_assignment_record(row),
                           lambda: replacement.read_recovery_closure_edge(records, recovered),
                           lambda: replacement.require_current_recovery_position(records, None, recovered)):
                with self.subTest(identifier=identifier):
                    with self.assertRaises(ResearchError) as caught:
                        reader()
                    self.assertEqual(caught.exception.code, 'review_refusal_recovery_invalid')

    def test_prompt_parameters_require_an_object(self):
        for value in ([], None, 'invalid'):
            self.assert_invalid_nested_assignment('prompt', {'parameters': value})

    def test_prompt_review_parts_require_an_object_or_array(self):
        for value in (None, 'invalid', 1):
            self.assert_invalid_nested_assignment('prompt', {'parameters': {'review_parts': value}})

    def test_staged_controller_requires_a_string_epoch(self):
        for value in ({'kind': 'controller'}, {'kind': 'controller', 'epoch_id': []}):
            self.assert_invalid_nested_assignment('staged_review', value)

    def test_reading_chain_requires_its_first_assignment(self):
        for value in ({'final_position': 1}, {'cursor': 0}, {'first_assignment_id': []}):
            self.assert_invalid_nested_assignment('reading_chain', value)

    def test_session_chain_requires_its_first_assignment(self):
        for value in ({'final_page_plan': {}}, {'cursor': 0}, {'first_assignment_id': []}):
            self.assert_invalid_nested_assignment('session_chain', value)

    def test_valid_records_only_recovery_is_readable(self):
        from research_harness.storage import _FILTER_FIELDS
        records, recovered = self.retained_recovery()
        self.assertEqual(replacement.read_recovery_closure_edge(records, recovered)['execution_parent_id'], 'malformed')
        registered = _FILTER_FIELDS['review_assignment'] | replacement.REPLACEMENT_ASSIGNMENT_FILTER_FIELDS
        with patch.dict(_FILTER_FIELDS, review_assignment=registered):
            self.assertEqual(protocol.find_replacement(records, records['review_assignment']['malformed'])['id'],
                             'recovered')

    def test_nested_context_bindings_are_validated_before_slot_lineage(self):
        for identifier in ('a', 'malformed', 'recovered'):
            for key in ('staged_upgrade', 'context_repair', 'session_refresh', 'unread'):
                for value in ([], None, 'invalid'):
                    records, recovered = self.retained_recovery()
                    records['review_assignment'][identifier]['context'][key] = value
                    self.refresh_digests(records, recovered)
                    with self.subTest(identifier=identifier, key=key, value=value):
                        with self.assertRaises(ResearchError) as caught:
                            replacement.validate_recovery_record_binding(records, recovered)
                        self.assertEqual(caught.exception.code, 'review_refusal_recovery_invalid')

    def test_competing_owner_requires_a_string_identity_and_valid_revision(self):
        for defect in ('missing_id', 'list_id', 'null_revision', 'bool_revision', 'list_context'):
            records, recovered = self.retained_recovery()
            other = dict(copy.deepcopy(records['review_assignment']['a']), id='other', slot_id='a', recorded_revision=5)
            if defect == 'missing_id':
                other.pop('id')
            elif defect == 'list_id':
                other['id'] = []
            elif defect == 'list_context':
                other['context'] = []
            else:
                other['recorded_revision'] = None if defect == 'null_revision' else True
            records['review_assignment']['other'] = other
            with self.subTest(defect=defect):
                with self.assertRaises(ResearchError) as caught:
                    replacement.read_recovery_closure_edge(records, recovered)
                self.assertEqual(caught.exception.code, 'review_refusal_recovery_invalid')

    def test_public_recovery_boundaries_validate_every_historical_assignment_revision(self):
        for revision in (None, True, '1', 0, -1):
            for reader in (replacement.validate_recovery_origin, replacement.prepare_origin_recovery):
                records, recovered = self.retained_recovery()
                records['review_assignment']['additional'] = dict(
                    ReplacementLookupBoundaryTests().assignment('additional'), recorded_revision=revision)
                with self.subTest(revision=revision, reader=reader.__name__):
                    with self.assertRaises(ResearchError) as caught:
                        if reader is replacement.prepare_origin_recovery:
                            records['review_assignment'].pop('recovered')
                            reader(records, None, recovered, 4, read_committed_request=lambda _: None)
                        else:
                            reader(records, None, recovered)
                    self.assertEqual(caught.exception.code, 'review_refusal_recovery_invalid')

    def test_historical_recovery_rejects_non_object_attempt_group(self):
        records, recovered = self.retained_recovery()
        records['review_attempt'] = []
        with self.assertRaises(ResearchError) as caught:
            replacement.validate_recovery_origin(records, None, recovered)
        self.assertEqual(caught.exception.code, 'review_refusal_recovery_invalid')

    def test_recovery_requires_packet_references_before_reading_artifacts(self):
        records, recovered = self.retained_recovery()
        with self.assertRaises(ResearchError) as caught:
            replacement.validate_recovery_origin(records, None, recovered)
        self.assertEqual(caught.exception.code, 'review_refusal_recovery_invalid')

    def test_slot_lineage_validates_each_scientific_ancestor(self):
        for defect in ('row', 'id', 'revision', 'binding'):
            records, recovered = self.retained_recovery()
            ancestor = ReplacementLookupBoundaryTests().assignment('ancestor', slot_id='a')
            records['review_assignment']['a']['context']['prior_assignment_id'] = 'ancestor'
            if defect == 'row':
                ancestor = []
            elif defect == 'id':
                ancestor['id'] = []
            elif defect == 'revision':
                ancestor['recorded_revision'] = True
            else:
                ancestor['context']['staged_upgrade'] = []
            records['review_assignment']['ancestor'] = ancestor
            self.refresh_digests(records, recovered)
            with self.subTest(defect=defect):
                with self.assertRaises(ResearchError) as caught:
                    replacement.validate_recovery_record_binding(records, recovered)
                self.assertEqual(caught.exception.code, 'review_refusal_recovery_invalid')

    def test_current_recovery_validates_call_and_stop_rows(self):
        for kind, row in (('review_invocation', []), ('review_output_correction_invocation', []),
                          ('review_output_correction_invocation', {'assignment_id': 'a'}),
                          ('review_stop', []), ('review_stop', {'scope': []})):
            records, recovered = self.retained_recovery()
            records[kind] = {'invalid': row}
            with self.subTest(kind=kind, row=row):
                with self.assertRaises(ResearchError) as caught:
                    replacement.require_current_recovery_position(records, None, recovered)
                self.assertEqual(caught.exception.code, 'review_refusal_recovery_invalid')

    def test_historical_admission_validates_sibling_assignment_contexts(self):
        records, recovered = self.retained_recovery()
        records['review_assignment']['additional'] = dict(
            ReplacementLookupBoundaryTests().assignment('additional'), context=[])
        with self.assertRaises(ResearchError) as caught:
            replacement.validate_recovery_origin(records, None, recovered)
        self.assertEqual(caught.exception.code, 'review_refusal_recovery_invalid')

    def test_every_historical_group_validates_rows_and_revisions_before_filtering(self):
        kinds = ('review_assignment', 'review_attempt', 'review_output_refusal', 'review_invocation',
                 'review_output_correction_invocation', 'review_output_correction', 'review_context_event',
                 'review_series_stop', 'review_stop', 'review_reservation', 'review_pool_membership',
                 'review_call_observation', 'review_observation', 'review_execution_plan',
                 'review_task_execution', 'review_task_acceptance', 'value_review', 'review_adjudication',
                 'problem_openness')
        for kind in kinds:
            for row in ([], None, {}, {'recorded_revision': None}, {'recorded_revision': True},
                        {'recorded_revision': '1'}, {'recorded_revision': 0}, {'recorded_revision': -1}):
                with self.subTest(kind=kind, row=row):
                    with self.assertRaises(ResearchError) as caught:
                        replacement._historical_recovery_records({kind: {'invalid': row}}, 4)
                    self.assertEqual(caught.exception.code, 'review_refusal_recovery_invalid')

    def test_historical_filter_keeps_only_rows_before_the_recovery_revision(self):
        records = {'review_attempt': {'old': {'recorded_revision': 3}, 'same': {'recorded_revision': 4},
                                      'later': {'recorded_revision': 5}},
                   'review_stop': {'stop': {'requested_revision': 3}}}
        historical = replacement._historical_recovery_records(records, 4)
        self.assertEqual(set(historical['review_attempt']), {'old'})
        self.assertEqual(set(historical['review_stop']), {'stop'})
        self.assertEqual(set(records['review_attempt']), {'old', 'same', 'later'})

    def test_malformed_record_shapes_raise_structured_errors_at_public_boundaries(self):
        defects = ('missing_predecessor_id', 'list_recovery_id', 'missing_reviewer', 'null_stop_plan',
                   'list_context', 'null_predecessor', 'list_stop', 'null_parts', 'zero_revision',
                   'bool_revision', 'negative_revision', 'list_binding', 'list_parent_id', 'null_context')
        readers = (replacement.validate_recovery_record_binding, replacement.read_recovery_closure_edge,
                   replacement.validate_administrative_recovery_edge, replacement.validate_recovery_origin,
                   replacement.require_current_recovery_position, replacement.prepare_origin_recovery)
        for defect in defects:
            for reader in readers:
                records, recovered = self.retained_recovery()
                if defect == 'missing_predecessor_id':
                    records['review_assignment']['a'].pop('id')
                elif defect == 'list_recovery_id':
                    recovered['id'] = []
                elif defect == 'missing_reviewer':
                    records['review_assignment']['a'].pop('reviewer_id')
                elif defect == 'null_stop_plan':
                    records['review_series_stop']['stop']['plan'] = None
                elif defect == 'list_context':
                    recovered['context'] = []
                elif defect == 'null_predecessor':
                    records['review_assignment']['a'] = None
                elif defect == 'list_stop':
                    records['review_series_stop']['stop'] = []
                elif defect == 'null_parts':
                    records['review_assignment']['malformed']['review_parts'] = None
                elif defect in ('zero_revision', 'bool_revision', 'negative_revision'):
                    records['review_assignment']['a']['recorded_revision'] = {
                        'zero_revision': 0, 'bool_revision': True, 'negative_revision': -1}[defect]
                elif defect == 'list_binding':
                    recovered['context']['output_refusal'] = []
                elif defect == 'list_parent_id':
                    recovered['context']['output_refusal']['assignment_id'] = []
                else:
                    recovered['context'] = None
                if isinstance(recovered.get('context'), dict) and isinstance(recovered['context']['output_refusal'], dict):
                    self.refresh_digests(records, recovered)
                with self.subTest(defect=defect, reader=reader.__name__):
                    with self.assertRaises(ResearchError) as caught:
                        if reader is replacement.prepare_origin_recovery:
                            records['review_assignment'].pop('recovered')
                            reader(records, None, recovered, 4, read_committed_request=lambda _: None)
                        elif reader in (replacement.validate_administrative_recovery_edge, replacement.validate_recovery_origin,
                                      replacement.require_current_recovery_position):
                            reader(records, None, recovered)
                        else:
                            reader(records, recovered)
                    self.assertEqual(caught.exception.code, 'review_refusal_recovery_invalid')

    def test_records_only_readers_reject_non_object_containers(self):
        for records in (None, [], {'review_assignment': []}, {'review_series_stop': []}):
            _, recovered = self.retained_recovery()
            for reader in (replacement.validate_recovery_record_binding, replacement.read_recovery_closure_edge):
                with self.subTest(records=records, reader=reader.__name__):
                    with self.assertRaises(ResearchError) as caught:
                        reader(records, recovered)
                    self.assertEqual(caught.exception.code, 'review_refusal_recovery_invalid')
        for assignment in (None, [], {'context': None}, {'context': []}):
            for reader in (replacement.read_recovery_binding, replacement.read_replacement_link,
                           replacement.read_position_context):
                with self.subTest(assignment=assignment, reader=reader.__name__):
                    with self.assertRaises(ResearchError) as caught:
                        reader(assignment)
                    self.assertEqual(caught.exception.code, 'review_refusal_recovery_invalid')

    def test_recovery_readers_validate_identity_before_using_capacity_or_recovery_links(self):
        for capacity_child in (False, True):
            for defect in ('missing_id', 'list_id', 'missing_reviewer', 'null_context', 'bool_revision'):
                for reader in (replacement.read_replacement_link, protocol.find_replacement,
                               replacement.validate_replacement_origin):
                    records, recovered = self.retained_recovery()
                    if capacity_child:
                        recovered['capacity_replacement_of'] = 'malformed'
                    if defect == 'missing_id':
                        recovered.pop('id')
                    elif defect == 'list_id':
                        recovered['id'] = []
                    elif defect == 'missing_reviewer':
                        recovered.pop('reviewer_id')
                    elif defect == 'null_context':
                        recovered['context'] = None
                    else:
                        recovered['recorded_revision'] = True
                    with self.subTest(capacity=capacity_child, defect=defect, reader=reader.__name__):
                        with self.assertRaises(ResearchError) as caught:
                            if reader is replacement.read_replacement_link:
                                reader(recovered)
                            elif reader is protocol.find_replacement:
                                reader(records, recovered)
                            else:
                                reader(records, None, recovered)
                        self.assertEqual(caught.exception.code, 'review_refusal_recovery_invalid')


class RefusalMetadataBoundaryTests(unittest.TestCase):
    def test_long_optional_missing_fields_fit_the_actual_merged_details_limit(self):
        details = dict(whole_answer_characters=5000, whole_answer_allowance=4000,
                       cards_characters=4500, cards_allowance=80000,
                       measurement='route-framed-serialized-characters-v1', missing_fields=['x' * 10000])
        certificate = dict(assignment_id='a', attempt_id='attempt', output_digest='0' * 64)
        diagnosis = dict(code='invalid_value_review', check='review.shape', details=details)
        before = copy.deepcopy(details)
        entry = notices._build_refused_entry(certificate, diagnosis, notices._measure_serialized_value,
                                            cap_source='refusal_certificate')
        self.assertLessEqual(len(notices._serialize_value(entry['details'])), 4000)
        self.assertLessEqual(len(notices._serialize_value(entry)), 6000)
        for key in refusal.READ_CAP_NOTICE_FIELDS:
            self.assertEqual(entry['details'][key], details[key])
        self.assertEqual(details, before)

    def test_session_prompt_refusal_version_must_match_its_recorded_notice(self):
        from research_harness import review_session_v4 as session, review_prompt_paragraphs as paragraphs
        for version in notices.SUPPORTED_PROTOCOLS:
            for form in ('whole', 'bounded'):
                notice = dict(protocol=version, form=form)
                packet = dict(source_rules=session.PROTOCOL, session_turn=dict(capacity={}), output_refusal=notice)
                selected = {paragraphs.PARAMETER: [paragraphs.refusal_paragraph_version(notice)]}
                assignment = dict(role='bar', prompt=session.build_turn_prompt('bar', 'request', {}, orchestration=None, paragraphs=selected))
                with self.subTest(version=version, form=form):
                    self.assertTrue(session.matches_turn_prompt(assignment, packet, {}))
                    mismatched = copy.deepcopy(packet)
                    mismatched['output_refusal']['protocol'] = next(v for v in notices.SUPPORTED_PROTOCOLS if v != version)
                    self.assertFalse(session.matches_turn_prompt(assignment, mismatched, {}))
                    mismatched.pop('output_refusal')
                    self.assertFalse(session.matches_turn_prompt(assignment, mismatched, {}))

    def test_recovery_stop_codes_and_parent_predicates_are_registered(self):
        from research_harness.stop_classes import STOP_REGISTRY
        from research_harness.storage import _FILTER_FIELDS
        self.assertLessEqual(replacement.REPLACEMENT_ASSIGNMENT_FILTER_FIELDS, _FILTER_FIELDS['review_assignment'])
        for code in ('review_refusal_recovery_invalid', 'review_refusal_recovery_conflict',
                     'review_refusal_recovery_ambiguous'):
            with self.subTest(code=code):
                stop = STOP_REGISTRY[code]
                self.assertEqual((stop['class'], stop['owner']), ('decision', 'D2'))
                self.assertEqual(stop['next']['then'], [dict(answer='Check the retained record',
                                                           steps=[dict(command='record-check')])])

    def test_version_registries_and_nested_contract_entries_are_immutable(self):
        from research_harness import review_prompt_paragraphs as paragraphs
        mappings = [paragraphs.REFUSAL_PARAGRAPH_VERSIONS, paragraphs.REFUSAL_PARAGRAPH_VERSIONS_V2,
                    paragraphs.REFUSAL_PARAGRAPH_VERSIONS_BY_NOTICE, refusal.CONTRACT_CHECKS_V1,
                    refusal.CONTRACT_CHECKS]
        mappings.extend(paragraphs.REFUSAL_PARAGRAPH_VERSIONS_BY_NOTICE.values())
        mappings.extend(refusal.CONTRACT_CHECKS_V1.values())
        mappings.extend(refusal.CONTRACT_CHECKS.values())
        for mapping in mappings:
            key = next(iter(mapping))
            original = mapping[key]
            with self.subTest(key=key):
                try:
                    with self.assertRaises(TypeError):
                        mapping[key] = None
                finally:
                    if mapping[key] is None:
                        mapping[key] = original

    def test_released_v1_refusal_paragraph_hashes_are_unchanged(self):
        from research_harness import review_prompt_paragraphs as paragraphs
        for text, expected in (
                (paragraphs.REFUSAL_WHOLE_PROMPT, 'a88f7b5fbe7e14971371e9e7b6956202ccb49a2a207e74d8946502884e8d0b75'),
                (paragraphs.REFUSAL_BOUNDED_PROMPT, '61d96ac0b67b91f1890d4c5c8216fc7e995b85859e1afeaf744f2dedafa4db65')):
            self.assertEqual(hashlib.sha256(text.encode()).hexdigest(), expected)


if __name__ == '__main__':
    unittest.main()
