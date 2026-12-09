"""Focused selections of the original test_route_capacity_properties tests."""
from __future__ import annotations

import test_route_capacity_properties as fixtures
from test_route_capacity_properties import (
    ResearchError,
    capacity,
    copy,
    digest,
    json,
    patch,
    reading,
    reading_fixtures,
    v7,
)


class ReadingCapacityCommandTests(fixtures.ReadingCapacityCommandTests):
    def test_every_adapter_and_profile_class_executes_a_finding_or_declared_stop(self):
        from research_harness import review_protocol as protocol, review_codex_visual_transport as visual
        from capacity_evidence_fixtures import build_capacity_runtime
        from test_review_output_profile import build_row
        from test_openness_reading_v7_refusal import V7RefusalTests
        for adapter in capacity.CAPACITY_ADAPTERS:
            for category in ('fits', 'over_limit_expected', 'unlisted'):
                with self.subTest(adapter=adapter, category=category):
                    case = self.make_case()
                    if adapter == visual.ADAPTER:
                        runtime = patch.object(visual, 'runtime', return_value=build_capacity_runtime(adapter))
                        runtime.start()
                        case.addCleanup(runtime.stop)
                    route = reading_fixtures.build_reading_route(adapter, category)
                    route.pop('runtime', None)
                    route['id'] = 'property-route'
                    case.mutate(protocol.record_route, route)
                    def respond(selected, request, credential):
                        supplied = reading.review_excerpts.read_sent_packet(request)
                        return reading_fixtures.build_adapter_response(selected, request, dict(
                            allowed_control=supplied['allowed_control'], evidence_control=supplied['evidence_control'],
                            excluded_controls=[]))
                    if adapter != visual.ADAPTER:
                        with patch.object(protocol.transport, 'send_request', side_effect=respond):
                            case.mutate(protocol.probe_route, dict(id='property-probe', route_id=route['id']), credential='fixture')
                    def invoke(identifier, output, attempt=None):
                        with patch.object(protocol.transport, 'send_request', side_effect=lambda selected, request,
                                credential: reading_fixtures.build_adapter_response(selected, request, output)):
                            return case.mutate(protocol.invoke_assignment, dict(id=attempt or 'attempt-' + identifier,
                                assignment_id=identifier), credential='fixture')
                    case.invoke = invoke
                    def assign(identifier, native, prior=None):
                        context = dict(native_packet=native)
                        if prior is not None:
                            context['prior_assignment_id'] = prior
                        return case.mutate(protocol.record_assignment, dict(id=identifier, route_id=route['id'],
                            dossier_id=None, role='native_math', reviewer_id='openness-reviewer', author_id='problem-author',
                            context=context))['result']
                    case.assign = assign
                    over = int(category == 'over_limit_expected')
                    priors = [] if category == 'unlisted' else [build_row(level=None, thinking=1000, count=8, over=over),
                        build_row(kind='final', level=None, thinking=1000, count=8, over=over)]
                    with patch.object(reading, 'NEW_PROBLEM_CHAIN_PROTOCOLS', (v7.PROTOCOL, reading.PROTOCOL_V6)), patch.object(
                            capacity, 'read_profile_priors', return_value=priors):
                        native = case.export()
                        try:
                            receipt = case.assign('turn-1', native)
                        except ResearchError as error:
                            if adapter == visual.ADAPTER:
                                self.assertEqual(error.code, v7.VISUAL_TEXT_ROUTE_CODE)
                                self.assertNotIn('turn-1', case.store.snapshot()['records'].get('review_assignment', {}))
                                reading_fixtures.execute_visual_text_answer(self, route, error.details, case=case)
                                print('READING_COMMAND_END ' + json.dumps(dict(adapter=adapter, category=category,
                                    end=error.code)), flush=True)
                                continue
                            self.assertEqual(error.code, 'review_route_capacity_below_floor')
                            self.assertNotIn('turn-1', case.store.snapshot()['records'].get('review_assignment', {}))
                            print('READING_COMMAND_END ' + json.dumps(dict(adapter=adapter, category=category,
                                end=error.code)), flush=True)
                            continue
                        if receipt['protocol_selection']['protocol'] == reading.PROTOCOL_V6:
                            V7RefusalTests.finish_from(case, native, 'turn-1')
                            print('READING_COMMAND_END ' + json.dumps(dict(adapter=adapter, category=category,
                                end='recorded_finding_v6')), flush=True)
                        else:
                            if category != 'unlisted':
                                plan = capacity.read_chain_capacity_plan(case.artifacts, receipt)
                                self.assertEqual(plan['task']['reading']['state'], category)
                            self.assertEqual(self.drive_commands(case, native)['end'], 'recorded_finding')
                            print('READING_COMMAND_END ' + json.dumps(dict(adapter=adapter, category=category,
                                end='recorded_finding_v7')), flush=True)

    def test_k4_pending_material_and_completed_argument_packets_record_a_finding(self):
        from research_harness import review_protocol as protocol
        from research_harness.review_continuation import plan_next
        from ci.capacity_packet_inventory import read_packet_registry, validate_packet
        case = self.make_case()
        with patch.object(reading, 'NEW_PROBLEM_CHAIN_PROTOCOLS', (v7.PROTOCOL, reading.PROTOCOL_V6)):
            native = case.export()
            case.assign('turn-1', native)
            head = self.drive_commands(case, native, stub='fill_final')['head']
            for part in (1, 2):
                case.invoke(head, dict(stage='material', title='A finite argument', part=part,
                    text='A checked step.', more=part == 1))
                action = plan_next(case.store.snapshot()['records'], case.artifacts, head)
                self.assertEqual(action['state'], 'continue', action)
                head = case.mutate(protocol.record_assignment, action['payload'])['result']['id']
                packet = case.read_packet(head)
                self.assertEqual(validate_packet('native_math', packet, read_packet_registry()), [])
                if part == 1:
                    self.assertEqual(packet['reading_final']['material_request']['part'], 2)
            self.assertEqual(self.drive_commands(case, native, head=head)['end'], 'recorded_finding')

    def test_ruling39_a_refused_full_final_keeps_its_level_material_and_records(self):
        from research_harness import review_protocol as protocol
        from research_harness.review_continuation import plan_next
        from test_review_output_profile import build_row
        from test_research_problem_openness_minimum import ProblemOpennessMinimumTests
        from research_harness.problem_openness import export_openness
        case = self.make_case()
        case.selected = case.select_statement(identifier='four-targets', candidate_id='candidate-1',
            neighbours=['Nearby one.', 'Nearby two.', 'Nearby three.'])
        searches = [case.search] + [ProblemOpennessMinimumTests.search(case, formulation=formulation)
            for formulation in case.selected['neighbours']]
        priors = [build_row(kind='final', level=240000, thinking=1000, count=8),
                  build_row(kind='final', level=None, thinking=1000, count=8, over=1)]
        with patch.object(reading, 'NEW_PROBLEM_CHAIN_PROTOCOLS', (v7.PROTOCOL, reading.PROTOCOL_V6)), patch.object(
                capacity, 'read_profile_priors', return_value=priors):
            native = export_openness(case.store, dict(assignment_id='turn-1', reviewer_id='openness-reviewer',
                minimum=dict(searches=[dict(formulation=row['question'], search_id=row['id']) for row in searches],
                    settling_work_id=None, duplicate_resolutions=[])), case.root / 'ruling39-export')['native_packet']
            case.assign('turn-1', native)
            head = self.drive_commands(case, native, stub='fill_final')['head']
            before = case.read_packet(head)
            self.assertEqual(before['reading_final']['capacity']['material_allowance'], 120000)
            case.invoke(head, dict(schema_version=3, decision='revise', reason='x' * 100000))
            frozen_records = copy.deepcopy(case.store.snapshot()['records'])
            action = plan_next(case.store.snapshot()['records'], case.artifacts, head)
            self.assertEqual((action['state'], action.get('command')), ('replace', 'review-assignment'), action)
            replacement = case.mutate(protocol.record_assignment, action['payload'])['result']
            after = case.read_packet(replacement['id'])
            self.assertIn('output_refusal', after)
            for field in v7.FINAL_MATERIAL_FIELDS:
                self.assertEqual(digest(after['reading_final'][field]), digest(before['reading_final'][field]), field)
            self.assertEqual(after['reading_final']['capacity']['material_allowance'],
                             before['reading_final']['capacity']['material_allowance'])
            self.assertEqual(self.drive_commands(case, native, head=replacement['id'])['end'], 'recorded_finding')
            recorded = case.store.snapshot()['records']
            for group in ('review_assignment', 'review_attempt', 'review_output_refusal'):
                for key, row in frozen_records.get(group, {}).items():
                    self.assertEqual(digest(recorded[group][key]), digest(row))

    def test_v7_allowance_and_over_bound_stubs_execute_planner_to_recorded_finding(self):
        for stub in ('shortest', 'longest', 'twice_bound', 'once'):
            with self.subTest(stub=stub):
                case = self.make_case()
                with patch.object(reading, 'NEW_PROBLEM_CHAIN_PROTOCOLS', (v7.PROTOCOL, reading.PROTOCOL_V6)):
                    native = case.export()
                    case.assign('turn-1', native)
                    result = self.drive_commands(case, native, stub=stub)
                self.assertEqual(result['end'], 'recorded_finding')

    def test_v7_new_search_and_twenty_percent_denser_measurement_export_then_record(self):
        from research_harness import review_protocol as protocol
        from research_harness.review_continuation import plan_next
        from research_harness.check_mode import check_mutation
        from test_research_problem_openness_minimum import ProblemOpennessMinimumTests
        case, native, plan, old = self.make_dense_reading_case()
        case.searches.append(ProblemOpennessMinimumTests.search(case, case.versions,
            query='A distinct search after the measured first turn.'))
        from research_harness.problem_openness import assess_packet_freshness
        changed = assess_packet_freshness(case.store.snapshot()['records'], case.artifacts,
                                         json.loads(case.artifacts.read(native)))
        self.assertFalse(changed['current'], changed)
        action = plan_next(case.store.snapshot()['records'], case.artifacts, 'turn-1')
        self.assertEqual((action['state'], action.get('command')), ('handoff', 'export'), action)
        successor = case.export(name='changed-export', assignment_id='successor')
        payload = dict(id='successor', route_id='route', dossier_id=None, role='native_math',
            reviewer_id='openness-reviewer', author_id='problem-author', context=dict(native_packet=successor))
        checked = check_mutation(case.store, protocol.record_assignment, payload,
            expected_revision=case.store.revision, request_id='changed-check', bounded_payload=payload)
        assigned = case.mutate(protocol.record_assignment, payload)['result']
        self.assertEqual(checked['protocol_selection'], assigned['protocol_selection'])
        stored = capacity.read_chain_capacity_plan(case.artifacts, assigned)
        self.assertLessEqual(stored['measure']['characters_per_token'], plan['measure']['characters_per_token'] / 1.2)
        self.assertEqual(stored['measure']['source'], dict(chain='turn-1', attempt='dense-first'))
        self.assertTrue(assigned['carried_readings']['chains'])
        self.assertEqual(self.drive_commands(case, successor, head='successor')['end'], 'recorded_finding')
        self.assertEqual(case.store.snapshot()['records']['review_attempt']['dense-first'], old)

    def test_v7_output_cap_at_every_level_reaches_the_floor_before_decision(self):
        case = self.make_case()
        with patch.object(reading, 'NEW_PROBLEM_CHAIN_PROTOCOLS', (v7.PROTOCOL, reading.PROTOCOL_V6)):
            native = case.export()
            case.assign('turn-1', native)
            self.assertEqual(self.drive_commands(case, native, stub='every_level')['end'], 'decision_after_floor')

    def test_v7_thirty_failed_attempts_with_sixty_character_ids_then_records(self):
        from research_harness import review_protocol as protocol
        from codex_route_fixtures import build_codex_response, bind_codex_response
        case = self.make_case()
        with patch.object(reading, 'NEW_PROBLEM_CHAIN_PROTOCOLS', (v7.PROTOCOL, reading.PROTOCOL_V6)):
            native = case.export()
            case.assign('turn-1', native)
            def respond(route, request, credential):
                response = build_codex_response(route, request, {})
                response['status'] = 'incomplete'
                return bind_codex_response(route, request, response)
            with patch.object(protocol.transport, 'send_request', side_effect=respond):
                for number in range(30):
                    case.mutate(protocol.invoke_assignment, dict(id='a' + str(number).zfill(59),
                        assignment_id='turn-1'), credential='fixture')
            attempts = [row for row in case.store.snapshot()['records']['review_attempt'].values()]
            self.assertEqual(len({row['request']['sha256'] for row in attempts}), 1)
            from research_harness.review_continuation import plan_next
            stop = plan_next(case.store.snapshot()['records'], case.artifacts, 'turn-1')
            self.assertEqual(stop['code'], 'review_turn_failures_exhausted')
            self.assertEqual(stop['details']['decision']['then'][1]['steps'][0]['command'], 'review-context')
            evidence = case.artifacts.put(b'Synthetic owner authorization to continue this fixture.', 'text/plain')
            from research_harness import review_failure_class
            for number in range(30):
                records = case.store.snapshot()['records']
                position = review_failure_class.count_position(records, case.artifacts,
                    records['review_assignment']['turn-1'])
                if position['permitted_sequences'] > position['sequence']:
                    break
                case.mutate(protocol.record_context_event, dict(id='grant-after-thirty-%d' % number,
                    assignment_id='turn-1', source='owner', kind='observation',
                    reason='Continue this synthetic review.', evidence=[evidence]))
            from datetime import datetime, timedelta, timezone
            class AfterCooldown(datetime):
                @classmethod
                def now(cls, tz=None):
                    return datetime.now(timezone.utc) + timedelta(days=1)
            with patch.object(review_failure_class, 'datetime', AfterCooldown):
                self.assertEqual(self.drive_commands(case, native)['end'], 'recorded_finding')

    def test_v7_twenty_percent_denser_measurement_keeps_fitting_turns_and_records(self):
        from research_harness import review_protocol as protocol
        from research_harness.review_continuation import plan_next
        case, native, plan, old = self.make_dense_reading_case()
        action = plan_next(case.store.snapshot()['records'], case.artifacts, 'turn-1')
        self.assertEqual(action['state'], 'continue', action)
        following = case.mutate(protocol.record_assignment, action['payload'])['result']
        result = self.drive_commands(case, native, head=following['id'])
        self.assertEqual(result['end'], 'recorded_finding')
        final = case.read_packet(result['turns'][-1])['reading_final']
        self.assertLessEqual(final['capacity']['material_allowance'], plan['task']['final']['material_allowance'])
        self.assertLess(capacity.measure_attempt_ratio(old, margin=plan['measure']['ratio_margin']),
                        plan['measure']['characters_per_token'] / 1.2)
        self.assertEqual(case.store.snapshot()['records']['review_attempt']['dense-first'], old)
