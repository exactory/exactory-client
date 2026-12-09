"""Focused selections of the original test_openness_reading_v7_refusal tests."""
from __future__ import annotations

import test_openness_reading_v7_refusal as fixtures
from test_openness_reading_v7_refusal import (
    capacity,
    copy,
    digest,
    json,
    notices,
    patch,
    plan_next,
    protocol,
    turn_fixtures,
    v7,
)


class FullGrantFinalRefusalTests(fixtures.FullGrantFinalRefusalTests):
    def test_t1_large_refused_full_final_replaces_with_bounded_notice_and_records(self):
        self.check_full_final_replacement(100000, 'bounded')

    def test_t1_short_refused_full_final_replaces_with_whole_notice_and_records(self):
        self.check_full_final_replacement(4000, 'whole')

    def test_t3_refused_full_final_exports_after_a_denser_ratio_lowers_its_level(self):
        from codex_route_fixtures import build_codex_response, bind_codex_response
        head = self.prepare_full_final()
        self.refuse_final(head, characters_per_token=4)
        records = self.store.snapshot()['records']
        prior = records['review_assignment'][head]
        plan = capacity.read_chain_capacity_plan(self.artifacts, prior)
        self.assertGreater(capacity.measure_attempt_ratio(records['review_attempt']['attempt-' + head],
            margin=plan['measure']['ratio_margin']), plan['measure']['characters_per_token'])
        self.assertEqual(capacity.derive_turn_task_limits(records, self.artifacts, prior, kind='final')['material_allowance'], 480000)
        action = plan_next(records, self.artifacts, head)
        self.assertEqual((action['state'], action.get('command')), ('replace', 'review-assignment'), action)
        replacement = self.replace_head(head)
        original = self.read_packet(replacement['id'])
        def respond(route, request, credential):
            response = build_codex_response(route, request, dict(decision='revise', objections=[], reason='r' * 100000))
            response['usage']['input_tokens'] = capacity.measure_request(route, request)['text_characters'] * 2
            return bind_codex_response(route, request, response)
        with patch.object(protocol.transport, 'send_request', side_effect=respond):
            response = self.mutate(protocol.invoke_assignment,
                dict(id='dense-refused-final', assignment_id=replacement['id']), credential='fixture')
        self.assertEqual(response['output_refusal']['check'], 'openness.finding')
        records = self.store.snapshot()['records']
        route = records['review_route']['route']
        limits = capacity.derive_turn_task_limits(records, self.artifacts, replacement, kind='final')
        material = {key: original['reading_final'][key] for key in v7.FINAL_MATERIAL_FIELDS}
        self.assertLess(limits['material_allowance'], v7._measure_final_material(route, material))
        action = plan_next(records, self.artifacts, replacement['id'])
        self.assertEqual((action['state'], action.get('command')), ('handoff', 'export'), action)
        successor = action['details']['successor']
        self.assertEqual(successor['protocol'], v7.PROTOCOL)
        self.assertEqual(successor['measure']['characters_per_token'], .47)
        self.assertEqual(successor['measure']['source'], dict(chain='turn-1', attempt='dense-refused-final'))
        self.assertTrue(successor['carried_readings']['chains'])


class NoticeRoomTests(fixtures.NoticeRoomTests):
    def test_a7_bounded_45000_character_notice_fits_lowest_reading_level(self):
        fixture = turn_fixtures.TurnPacketTests()
        fixture.setUp()
        packet, chain = fixture.prepare()
        plan = capacity.read_chain_capacity_plan(fixture.artifacts, chain)
        state = json.loads(fixture.artifacts.read(chain['state']))
        inventory = json.loads(fixture.artifacts.read(chain['inventory']))
        limits = capacity.derive_plan_task_limits(plan, 'reading', [dict(material_allowance=15000)],
                                                 notice_characters=45000)
        self.assertEqual(limits['material_allowance'], 15000)
        supplied = v7.build_turn_packet(fixture.artifacts, fixture.route, fixture.packet, 'chain', 1,
                                        inventory, state, plan, limits, 'reading')
        notice = self.build_bounded_notice(fixture.artifacts)
        self.assertEqual(len(json.dumps(notice, ensure_ascii=False, sort_keys=True)), 45000)
        self.assertTrue(all(len(json.dumps(entry, sort_keys=True)) <= 6000 for entry in notice['refused']))
        self.assertLessEqual(len(json.dumps(notice['refused_part'], sort_keys=True)), 20000)
        self.assertEqual(supplied['reading_turn']['capacity']['level_material_allowance'], 15000)
        supplied = notices.attach_refusal_notice(supplied, notice)
        from research_harness import review_prompt_paragraphs as paragraphs, review_preflight
        prompt = protocol.canonical_prompt('native_math', reading_stage='reading', reading_protocol=v7.PROTOCOL,
            capacity=supplied['reading_turn']['capacity'],
            **paragraphs.select_prompt_parameters('native_math', supplied))
        # The assignment holds every member of a recorded one, the context included, as the fixture assigned it.
        assignment = dict(fixture.value, prompt=prompt,
            reading_chain=chain, capacity_plan=chain['capacity_plan'], capacity_plan_kind='reading',
            packet=fixture.artifacts.put_json(supplied))
        self.assertTrue(v7.matches_turn_prompt(assignment, supplied))
        records = dict(review_route=dict(route=fixture.route))
        request = protocol.transport.request_body(fixture.route, prompt['text'], supplied)
        report = review_preflight.build_assignment_report(records, fixture.artifacts, assignment, request)
        self.assertTrue(report['plan_comparison']['fits'], report)
        review_preflight.check_request(report, request, packet=supplied, artifacts=fixture.artifacts)

    def test_t2_every_admitted_count_at_floor_and_highest_level_has_reserved_wire_room(self):
        self.run_final_wire_matrix()

    def test_t2_long_reviewer_identity_fits_the_frame_inline_and_after_native_frame_moves(self):
        from research_harness.operations import text
        from test_review_capacity_closure import build_capacity_records
        fixture = turn_fixtures.TurnPacketTests()
        fixture.setUp()
        records = build_capacity_records(fixture.route, tokens=487900, capacity_probe=True)
        for characters, compact in ((120, False), (3000, True), (20000, True)):
            with self.subTest(characters=characters, compact=compact):
                native = self.build_label_native(fixture.route, 1, 'short')
                native['reviewer'] = dict(actor_id='\x01' * characters, source='host',
                                          attestation_id='review-assignment:synthetic')
                text(native['reviewer']['actor_id'], 'Reviewer identifier')
                if compact:
                    native['contract'] = dict(question='x' * 100001)
                with patch.object(v7, 'build_inventory', return_value=fixture.built), patch.object(
                        capacity, 'read_profile_priors', return_value=[]):
                    admission = v7.check_v7_admission(records, fixture.artifacts, fixture.route, native)
                if characters == 20000:
                    self.assertEqual(admission['state'], 'stop')
                    self.assertEqual(admission['details']['reason'], 'fixed_frame')
                    continue
                self.assertEqual(admission['state'], 'record')
                moved = any(row['identity'].get('field') == 'native_frame'
                            for row in admission['inventory']['inventory']['units'])
                self.assertEqual(moved, compact)
                for pending, carried in ((False, False), (True, False), (False, True), (True, True)):
                    with self.subTest(pending=pending, carried=carried):
                        self.check_final_wire_case(fixture, records, native, admission,
                                                   pending=pending, carried=carried)

    def test_t2_review_regression_17_mixed_targets_at_level_240000_has_reserved_wire_room(self):
        from test_review_output_profile import build_row
        fixture = turn_fixtures.TurnPacketTests()
        fixture.setUp()
        native = self.build_label_native(fixture.route, 17, 'mixed')
        with patch.object(v7, 'build_inventory', return_value=fixture.built), patch.object(capacity,
                'read_profile_priors', return_value=[build_row(level=None, thinking=1000, count=8),
                    build_row(kind='final', level=None, thinking=1000, count=8)]):
            admission = v7.check_v7_admission({}, fixture.artifacts, fixture.route, native)
        self.assertEqual(admission['state'], 'record')
        self.assertEqual(admission['capacity_plan']['task']['final']['material_allowance'], 240000)
        result = self.check_final_wire_case(fixture, {}, native, admission)
        print(json.dumps(dict(f14_review_17_targets=result), sort_keys=True))

    def test_t7_no_notice_packets_change_only_plan_digest_and_keep_prompt_hashes(self):
        import hashlib
        fixture = turn_fixtures.TurnPacketTests()
        fixture.setUp()
        with turn_fixtures.use_earlier_v7_frames():
            self.assertEqual(digest(v7.measure_turn_frames(fixture.route, fixture.native)['reading']),
                             '5d2b6f8d1bf5363349635ebc453371fddbd97c88a142ef9484894aae0756b00e')
            packet, chain = fixture.prepare(finding_version=1)
        plan = capacity.read_chain_capacity_plan(fixture.artifacts, chain)
        inventory = json.loads(fixture.artifacts.read(chain['inventory']))
        before = json.loads(fixture.artifacts.read(chain['state']))
        projection = v7.project_own_turn(fixture.artifacts, fixture.route, packet, fixture.answer(packet),
            'chain', 'attempt', state=before, inventory=inventory)
        state = v7.build_chain_state(inventory, [projection], route=fixture.route, plan=plan,
                                     initial_state=before)['state']
        final = v7.build_turn_packet(fixture.artifacts, fixture.route, fixture.packet, 'chain', 2,
            inventory, state, plan, capacity.derive_plan_task_limits(plan, 'final'), 'final')
        for kind, value, expected_packet, expected_prompt, expected_without_plan in (
            ('reading', packet, '009cfbd13dfc38e448b577aea7aab531234a1ff8ffaab4509fae689fd414f49f',
             '45a806cdb6b91eed5ed0776364abec5063cdbf94c5821f9677e999cc0cc05d72',
             '7c92fc4865879fa862e2457584a85ed254d566b92046941468d99ecc9082746e'),
            ('final', final, '8b8d6484d26bb8505becb7122d3c6db1ec19a7fda252f8f1a8b8c54b0590bc1a',
             '914e559bee9bffe4897dec8d7349f9931ec29f47397ad79d2299b832298c21c0',
             'dcd8258c3094e36e171c94bcfb046b494e3936b624695a99db364585f76eeb75')):
            with self.subTest(kind=kind):
                self.assertNotIn('output_refusal', value)
                self.assertEqual(value['digest'], expected_packet)
                normalized = copy.deepcopy(value)
                normalized.pop('digest')
                normalized.get('reading_turn', normalized.get('reading_final')).pop('plan_digest')
                self.assertEqual(hashlib.sha256(v7.serialize_record(normalized)).hexdigest(), expected_without_plan)
                prompt = protocol.canonical_prompt('native_math', reading_stage=kind, reading_protocol=v7.PROTOCOL)
                self.assertEqual(prompt['rendered_prompt_hash'], expected_prompt)
