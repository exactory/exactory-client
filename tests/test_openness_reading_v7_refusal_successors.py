"""Focused selections of the original test_openness_reading_v7_refusal tests."""
from __future__ import annotations

import test_openness_reading_v7_refusal as fixtures
from test_openness_reading_v7_refusal import (
    copy,
    digest,
    json,
    patch,
    plan_next,
    protocol,
    reading,
    v7,
)


class LegacySuccessorTests(fixtures.LegacySuccessorTests):
    def test_k7_measured_uncalled_final_exports_before_any_provider_call(self):
        head = self.fail_legacy_final(fail=False)
        with patch.object(reading, 'NEW_PROBLEM_CHAIN_PROTOCOLS', (v7.PROTOCOL, reading.PROTOCOL_V6)), patch.object(
                protocol.transport, 'CODEX_INPUT_LIMIT_CHARS', 230000):
            records = self.store.snapshot()['records']
            self.assertFalse(any(row['assignment_id'] == head for row in records.get('review_attempt', {}).values()))
            action = plan_next(records, self.artifacts, head)
            self.assertEqual((action['state'], action.get('command')), ('handoff', 'export'), action)
            reference, _ = self.execute_export(action)
            self.finish_from(reference, 'successor')

    def test_k7_named_reading_with_nine_targets_exports_to_v6_and_records(self):
        self.check_bound_reading_successor(targets=9)

    def test_k7_nine_targets_v7_refuses_v6_exports_reads_again_and_records(self):
        self.select_targets(9)
        with patch.object(reading, 'NEW_PROBLEM_CHAIN_PROTOCOLS', (v7.PROTOCOL, reading.PROTOCOL_V6)):
            self.check_v6_successor()

    def test_k7_nine_targets_with_v6_only_reads_again_and_records(self):
        self.select_targets(9)
        with patch.object(reading, 'NEW_PROBLEM_CHAIN_PROTOCOLS', (reading.PROTOCOL_V6,)):
            self.check_v6_successor()

    def test_k7_no_successor_stops_with_two_answers_and_an_executable_route(self):
        """Keep the ledger's test ID and execute the route answer when the only target cannot fit."""
        from research_harness import review_claude_transport as claude
        from research_harness.check_mode import check_mutation
        from test_research_claude_transport import clean_stream, completed
        from v7_capacity_fixtures import build_route
        head = self.fail_legacy_final()
        records = self.store.snapshot()['records']
        old = copy.deepcopy(records)
        for protocols in ((v7.PROTOCOL, reading.PROTOCOL_V6), (reading.PROTOCOL_V6,)):
            with patch.object(reading, 'NEW_PROBLEM_CHAIN_PROTOCOLS', protocols), patch.object(
                    protocol.transport, 'CODEX_INPUT_LIMIT_CHARS', 60000):
                action = plan_next(records, self.artifacts, head)
                self.assertEqual(action['state'], 'stop', action)
                self.assertIsNone(action['details']['successor']['protocol'])
                self.assertEqual(action['details']['largest_one_request_targets'], 0)
                self.assertEqual(action['details']['decision']['owner_decides'],
                                 'Whether this review runs on another route.')
                answers = action['details']['decision']['then']
                self.assertEqual([[step['id'] for step in answer['steps']] for answer in answers], [[7, 4]])
                self.assertTrue(action['details']['unserved_range'])
                self.assertTrue(all(row['state'] == 'stop' for row in action['details']['successor']['admissions']))
        for kind in ('review_assignment', 'review_attempt'):
            self.assertEqual(records[kind], old[kind])
        # Execute the route and probe prerequisites before the export and check.
        route_step = answers[0]['steps'][0]
        self.assertEqual(route_step['command'], 'review-route')
        export_step = answers[0]['steps'][1]
        self.assertEqual(export_step['command'], 'export')
        route = dict(build_route(effort='xhigh'), id='serving-route')
        def probe(route, request, credential):
            supplied = reading.review_excerpts.read_sent_packet(request)
            output = dict(allowed_control=supplied['allowed_control'], evidence_control=supplied['evidence_control'],
                          excluded_controls=[])
            with patch.object(claude, '_run_owned', return_value=completed(clean_stream(request, output=json.dumps(output), model=route['model']))):
                return claude.send_request(route, request, credential)
        # Keep the old adapter's physical limit in force; the new adapter supplies its own serving capacity.
        with patch.object(reading, 'NEW_PROBLEM_CHAIN_PROTOCOLS', (v7.PROTOCOL, reading.PROTOCOL_V6)), patch.object(
                protocol.transport, 'CODEX_INPUT_LIMIT_CHARS', 60000), patch.object(
                claude, '_cli', return_value=('fixture-claude', 'fixture-version')), patch.object(
                protocol.transport, 'send_request', side_effect=probe):
            self.mutate(protocol.record_route, route)
            self.mutate(protocol.probe_route, dict(id='serving-probe', route_id='serving-route'), credential='fixture')
            reference = self.export(name='recovered-export', assignment_id='recovered')
            payload = dict(id='recovered', route_id='serving-route', dossier_id=None, role='native_math',
                reviewer_id='openness-reviewer', author_id='problem-author', context=dict(native_packet=reference))
            checked = check_mutation(self.store, protocol.record_assignment, payload,
                expected_revision=self.store.revision, request_id='recovered-check', bounded_payload=payload)
            receipt = self.mutate(protocol.record_assignment, payload)['result']
            self.assertEqual(checked['protocol_selection'], receipt['protocol_selection'])
            self.assertEqual(receipt['protocol_selection']['protocol'], v7.PROTOCOL)
            self.assertNotEqual(plan_next(self.store.snapshot()['records'], self.artifacts, 'recovered')['state'], 'stop')

    def test_k7_output_cap_decision_names_admitted_export(self):
        self.check_output_cap_export(False)

    def test_k7_reading_output_cap_decision_names_admitted_export(self):
        self.check_output_cap_export(True)

    def test_k7_v5_head_whose_search_names_a_reading_exports_to_v7_and_records(self):
        self.check_bound_reading_successor()

    def test_k7_v5_head_with_a_family_reading_exports_to_v7_and_records(self):
        self.check_bound_reading_successor(family=True)

    def test_k7_v5_input_limit_exports_to_v7_carries_and_records(self):
        head = self.fail_legacy_final()
        with patch.object(reading, 'NEW_PROBLEM_CHAIN_PROTOCOLS', (v7.PROTOCOL, reading.PROTOCOL_V6)):
            plan = plan_next(self.store.snapshot()['records'], self.artifacts, head)
            self.assertEqual((plan['state'], plan.get('command')), ('handoff', 'export'), plan)
            self.assertEqual(plan['details']['successor']['protocol'], v7.PROTOCOL)
            reference, receipt = self.execute_export(plan)
            self.assertEqual(receipt['protocol_selection']['protocol'], v7.PROTOCOL)
            self.assertTrue(receipt['carried_readings']['chains'])
            self.assertEqual(receipt['carried_readings'], plan['details']['successor']['carried_readings'])
            self.assertNotEqual(plan_next(self.store.snapshot()['records'], self.artifacts, 'successor')['state'], 'stop')
            self.finish_from(reference, 'successor')

    def test_k7_v6_input_limit_exports_to_v7_carries_and_records(self):
        self.historical_v5 = False
        with patch.object(reading, 'NEW_PROBLEM_CHAIN_PROTOCOLS', (reading.PROTOCOL_V6,)):
            head = self.fail_legacy_final(expected_protocol=reading.PROTOCOL_V6)
        with patch.object(reading, 'NEW_PROBLEM_CHAIN_PROTOCOLS', (v7.PROTOCOL, reading.PROTOCOL_V6)):
            action = plan_next(self.store.snapshot()['records'], self.artifacts, head)
            self.assertEqual((action['state'], action.get('command')), ('handoff', 'export'), action)
            self.assertEqual(action['details']['successor']['protocol'], v7.PROTOCOL)
            reference, receipt = self.execute_export(action)
            self.assertTrue(receipt['carried_readings']['chains'])
            self.finish_from(reference, 'successor')

    def test_k7_v6_only_input_limit_exports_reads_again_and_records(self):
        with patch.object(reading, 'NEW_PROBLEM_CHAIN_PROTOCOLS', (reading.PROTOCOL_V6,)):
            self.check_v6_successor()

    def test_math_solver_input_stop_keeps_its_answers_in_both_protocol_states(self):
        from research_harness.review_plan_steps import complete_plan
        released = patch.object(reading, 'NEW_MATH_CHAIN_PROTOCOLS', (reading.MATH_PROTOCOL,))
        released.start()
        self.addCleanup(released.stop)
        head = self.fail_legacy_final()
        records = self.store.snapshot()['records']
        assignment = copy.deepcopy(records['review_assignment'][head])
        native = json.loads(self.artifacts.read(assignment['context']['native_packet']))
        native['contract'].pop('orchestration')
        assignment['context']['native_packet'] = protocol._put_json(self.artifacts, native)
        packet = copy.deepcopy(self.read_packet(head))
        packet['native'] = native
        packet[reading.RECORD_KEY]['protocol'] = reading.MATH_PROTOCOL
        assignment['packet'] = protocol._put_json(self.artifacts, packet)
        for protocols in ((v7.PROTOCOL, reading.PROTOCOL_V6), (reading.PROTOCOL_V6,)):
            with patch.object(reading, 'NEW_PROBLEM_CHAIN_PROTOCOLS', protocols):
                action = complete_plan(records, self.artifacts, assignment,
                    dict(state='stop', code=reading.PROJECTION_STOP, details={}))
                self.assertEqual(action['state'], 'stop')
                self.assertIn(reading.WAIT_MATH_ANSWER,
                              [answer['answer'] for answer in action['details']['decision']['then']])


class SuccessorProjectionTests(fixtures.SuccessorProjectionTests):
    def test_projected_packet_carries_every_record_that_its_minimum_binds(self):
        from research_harness.native_review import load_packet
        from research_harness.openness_successor import _project_successor_native
        for family in (False, True):
            with self.subTest(family=family):
                case = fixtures.SuccessorProjectionTests()
                case.setUp()
                try:
                    supporting = case.prepare_bound_readings(family=family)
                    reference = case.export()
                    native = json.loads(case.artifacts.read(reference))
                    records = case.store.snapshot()['records']
                    files = {path.relative_to(case.root): path.read_bytes()
                             for path in case.root.rglob('*') if path.is_file()}
                    overlay = v7._PlanningArtifacts(case.artifacts)
                    projected = _project_successor_native(records, overlay, native)
                    rows = reading.list_record_rows(overlay, projected)
                    self.assertEqual({row['record_id'] for row in rows if row.get('role') == 'supporting'},
                                     {row['id'] for row in supporting})
                    texts = reading.list_reading_texts(records, projected, artifacts=overlay)
                    self.assertEqual({row['version_id'] for row in texts}, set(case.versions))
                    minimum = projected['scientific_context']['openness_minimum']
                    self.assertEqual(minimum['schema_version'], 2)
                    self.assertEqual(len(minimum['family_readings']), int(family))
                    if family:
                        self.assertEqual(projected['scientific_context']['family_reading_plan_version'],
                                         reading.FAMILY_READING_PLAN_VERSION)
                    stored = overlay.put(v7.serialize_record(projected), 'application/json')
                    self.assertEqual(load_packet(overlay, stored, 'openness-reviewer'), projected)
                    self.assertEqual(_project_successor_native(records, overlay, projected), projected)
                    self.assertEqual(json.loads(case.artifacts.read(reference)), native)
                    self.assertEqual(case.store.snapshot()['records'], records)
                    self.assertEqual({path.relative_to(case.root): path.read_bytes()
                        for path in case.root.rglob('*') if path.is_file()}, files)
                finally:
                    case.doCleanups()

    def test_projection_equals_the_export_of_the_same_declarations(self):
        from research_harness.openness_successor import _project_successor_native
        from research_harness.problem_openness import export_openness
        self.prepare_bound_readings()
        native = json.loads(self.artifacts.read(self.export()))
        minimum = native['scientific_context']['openness_minimum']
        records = self.store.snapshot()['records']
        searches = {digest(row): row for row in records['literature_search'].values()}
        spec = dict(assignment_id='turn-1', reviewer_id='openness-reviewer', minimum=dict(
            searches=[dict(formulation=row['formulation'], search_id=searches[row['search_digest']]['id'])
                      for row in minimum['searches']], settling_work_id=minimum['settling_work_id'],
            duplicate_resolutions=minimum['duplicate_resolutions']))
        projected = _project_successor_native(records, v7._PlanningArtifacts(self.artifacts), native)
        reference = export_openness(self.store, spec, self.root / 'current-export')['native_packet']
        exported = json.loads(self.artifacts.read(reference))
        self.assertEqual([row['digest'] for row in projected['evidence']],
                         [row['digest'] for row in exported['evidence']])
        for key in ('openness_minimum', 'minimum_gaps', 'audit_forecast', 'decisive_work_ids'):
            self.assertEqual(projected['scientific_context'][key], exported['scientific_context'][key], key)
