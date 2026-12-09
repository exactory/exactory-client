"""Focused selections of the original test_openness_final_pages tests."""
from __future__ import annotations

import test_openness_final_pages as fixtures
from test_openness_final_pages import (
    capacity,
    copy,
    digest,
    json,
    patch,
    reading,
    review_composite,
    serialize_record,
    v7,
)


class CondensingCommandTests(fixtures.CondensingCommandTests):
    def test_stored_request_plan_condenses_at_measured_ratio_and_ignores_new_priors(self):
        native = self.export_targets(1)
        with patch.object(v7, 'V7_FINAL_FORMS', ('request',)):
            self.assign('turn-1', native)
        original = self.store.snapshot()['records']['review_assignment']['turn-1']
        plan_ref = copy.deepcopy(original['capacity_plan'])
        plan = capacity.read_chain_capacity_plan(self.artifacts, original)
        self.assertNotIn('combine', plan['task'])
        self.assertEqual(plan['task']['final']['material_allowance'], 480000)
        current = 'turn-1'
        for index in range(20):
            packet = self.read_packet(current)
            binding = packet['reading_turn']
            output = self.build_v7_answer(packet)
            allowance = binding['allowances']['targets'][0]['remaining']
            for source in packet['evidence']:
                if any(row['handle'] == source['handle'] and row['kind'] == 'fulltext' for row in binding['plan']['now']):
                    for offset in range(0, min(len(source['content']), 30000), 6000):
                        if allowance < 7200:
                            break
                        output['excerpts'].append(dict(unit=source['handle'], text=source['content'][offset:offset + 6000],
                            purpose='Relevant supporting material.', targets=['t1']))
                        allowance -= 7200
            delivered = sum(row['characters'] for row in binding['plan']['now'])
            last = delivered >= binding['plan']['remaining']['characters']
            if last:
                # Leave 18,000 material characters beside the pinned frame and notice.
                fixed = plan['frame']['final']['bound'] + plan['task']['final']['notice_characters']
                ratio = (fixed + 18000) / plan['limits']['input_tokens']['value']
                self.invoke_with_ratio(current, output, ratio)
            else:
                self.invoke(current, output)
            following = 'dense-%d' % index
            self.assign(following, native, prior=current)
            current = following
            if last:
                break
        first_combine = self.read_packet(current)
        self.assertIn('reading_combine', first_combine)
        from ci.capacity_packet_inventory import read_packet_registry, validate_packet
        self.assertEqual(validate_packet('native_math', first_combine, read_packet_registry()), [])
        records = self.store.snapshot()['records']
        assigned = records['review_assignment'][current]
        self.assertEqual(assigned['capacity_plan_kind'], 'final')
        self.assertEqual(assigned['capacity_plan'], plan_ref)
        binding = first_combine['reading_combine']
        self.assertLessEqual(binding['block']['characters'], binding['capacity']['material_allowance'])
        self.assertLessEqual(binding['capacity']['answer_bound'], binding['block']['characters'] // 4)
        old_digests = {kind: {key: digest(value) for key, value in records.get(kind, {}).items()}
                       for kind in ('review_assignment', 'review_attempt')}
        # Use an actual citation in a combination through capture and authentication.
        cited, requested = False, []
        def cite(current, packet):
            nonlocal cited
            if 'reading_combine' in packet:
                block = packet['reading_combine']['block']
                cited = True
                return dict(block=block['handle'], summary='Condensed material.', refs=[dict(ref=block['entries'][0].get('handle', block['entries'][0].get('block')))])
            if 'page' in packet.get('reading_final', {}) and not requested:
                requested.append(True)
                response = self.build_v7_answer(packet)
                response['passage_requests'] = [dict(id='block-entries', kind='list_page',
                    list=first_combine['reading_combine']['block']['handle'], after=None),
                    dict(id='original-entry', unit=first_combine['reading_combine']['block']['entries'][0]['handle'],
                         anchor=None, characters=1000)]
                return response
            if len(requested) == 1:
                kinds = {row['kind'] for row in packet['reading_final']['plan']['now']}
                self.assertIn('list_page', kinds)
                self.assertIn('final_entry', kinds)
                requested.append(True)
            return None
        final, packets = self.finish_pages(native, first=current, before_answer=cite, assign=False)
        self.assertTrue(cited)
        self.assertGreater(sum('reading_combine' in packet for packet in packets), 1)
        page = next(packet['reading_final'] for packet in packets if 'page' in packet.get('reading_final', {}))
        self.assertEqual(page['notes'], 'The delivered units have been read.')
        self.assert_recorded_composite(final)
        after = self.store.snapshot()['records']
        for kind, rows in old_digests.items():
            for key, expected in rows.items():
                self.assertEqual(digest(after[kind][key]), expected)
        with patch.object(capacity, 'read_output_profile', side_effect=AssertionError('current prior entered replay')):
            self.assertTrue(reading.verify_chain(after, self.artifacts, after['review_assignment'][final]))


class DensePendingCommandTests(fixtures.DensePendingCommandTests):
    def test_pending_multipart_argument_survives_ratio_successor(self):
        native = self.export_targets()
        head, packet = self.start_final(native)
        assigned = self.store.snapshot()['records']['review_assignment'][head]
        plan = capacity.read_chain_capacity_plan(self.artifacts, assigned)
        fixed = plan['frame']['final']['bound'] + plan['task']['final']['notice_characters']
        ratio = (fixed + 45000) / plan['limits']['input_tokens']['value']
        fixtures.CondensingCommandTests.invoke_with_ratio(self, head, dict(stage='material', title='Pending argument', part=1,
            text='First part of the argument.', more=True), ratio)
        self.assign('argument-pending', native, prior=head)
        resumed = self.read_packet('argument-pending')
        self.assertEqual(resumed['reading_final']['page']['targets'], packet['reading_final']['page']['targets'])
        self.assertEqual(resumed['reading_final']['material_request']['part'], 2)
        self.invoke('argument-pending', dict(stage='material', title='Pending argument', part=2,
            text='Last part of the argument.', more=False))
        self.assign('argument-complete', native, prior='argument-pending')
        final, _ = self.finish_pages(native, first='argument-complete', assign=False)
        self.assert_recorded_composite(final)

    def test_pending_request_ratio_successor_condenses_closing_rows(self):
        native = self.export_targets(70)
        head, packet = self.start_final(native)
        assigned = self.store.snapshot()['records']['review_assignment'][head]
        plan = capacity.read_chain_capacity_plan(self.artifacts, assigned)
        response = self.build_v7_answer(packet)
        response['passage_requests'] = [dict(id='pending', unit=packet['reading_final']['minimum']['gaps_unit'], anchor=None, characters=100)]
        fixed = plan['frame']['final']['bound'] + plan['task']['final']['notice_characters']
        ratio = (fixed + 20000) / plan['limits']['input_tokens']['value']
        fixtures.CondensingCommandTests.invoke_with_ratio(self, head, response, ratio)
        self.assign('dense-pending', native, prior=head)
        resumed = self.read_packet('dense-pending')
        self.assertEqual(resumed['reading_final']['page']['targets'], packet['reading_final']['page']['targets'])
        self.assertTrue(resumed['evidence'])
        record = self.store.snapshot()['records']['review_assignment']['dense-pending']
        page_plan = json.loads(self.artifacts.read(record['reading_chain']['final_page_plan']['artifact']))
        self.assertIn(page_plan['cause']['kind'], ('ratio', 'level'))
        self.assertIn(packet['reading_final']['final_turn'], page_plan['cause']['pending'])
        final, packets = self.finish_pages(native, first='dense-pending', assign=False)
        composite = self.assert_recorded_composite(final)
        self.assertEqual(sum(len(row['targets']) for row in composite['pages']), 70)
        self.assertTrue(any('reading_combine' in item for item in packets))

    def test_q8_two_thousand_forecast_gaps_are_condensed_before_target_page(self):
        native_ref = self.export_targets(1)
        native = json.loads(self.artifacts.read(native_ref))
        context = native['scientific_context']
        context['minimum_gaps'] = [dict(formulation=context['openness_minimum']['statement'],
            condition='reading_missing', outcomes=['supported_open', 'already_solved'], details=dict(index=n)) for n in range(2000)]
        native_ref = self.artifacts.put(serialize_record(native), 'application/json')
        final, packets = self.finish_pages(native_ref)
        self.assertTrue(any('reading_combine' in packet for packet in packets))
        self.assert_recorded_composite(final)


class FinalPagesCommandTests(fixtures.FinalPagesCommandTests):
    def test_a14_forty_targets_reach_recorded_finding(self):
        native = self.export_targets(40)
        final, packets = self.finish_pages(native)
        composite = self.assert_recorded_composite(final)
        self.assertEqual(sum(len(row['targets']) for row in composite['pages']), 40)
        self.assertLessEqual(len(composite['pages'][0]['targets']), 8)

    def test_a5_q7_nine_targets_record_one_authenticated_composite(self):
        native = self.export_targets()
        final, packets = self.finish_pages(native)
        from research_harness import openness_final_pages, review_prompt_paragraphs as paragraphs
        self.assertEqual(sum('page_plan_digest' in p.get('reading_final', {}) and 'closing' not in p['reading_final'] for p in packets), 2)
        records = self.store.snapshot()['records']
        members = reading._list_chain(records, records['review_assignment'][final])
        plan = capacity.read_chain_capacity_plan(self.artifacts, members[0])
        route = records['review_route']['route']
        self.assertEqual(len(members), len(packets))
        self.assertEqual([reading.find_stage(packet) for packet in packets],
                         ['reading', 'reading', 'page', 'page', 'closing'])
        for member, packet in zip(members, packets):
            with self.subTest(assignment=member['id']):
                request, sent = self.read_sent_packet(member['id'])
                self.assertEqual(request['instructions'], member['prompt']['text'])
                self.assertIn(paragraphs.NOTES_COST_PROMPT, request['instructions'])
                self.assertIn(paragraphs.LIST_ROWS_PROMPT, request['instructions'])
                self.assertTrue(v7.matches_turn_prompt(member, packet))
                binding = openness_final_pages.read_binding(packet)
                for field in ('notes_cost', 'lists'):
                    self.assertIn(field, binding)
                    self.assertEqual(openness_final_pages.read_binding(sent)[field], binding[field])
                kind = member['capacity_plan_kind']
                report = capacity.describe_plan_preflight({}, route, request, plan, kind)
                self.assertTrue(report['plan_comparison']['fits'], report['plan_comparison'])
        composite = next(iter(records['review_composite'].values()))
        self.assertEqual(len(review_composite.authenticate_composite(records, self.artifacts, composite)['findings']['openness']['coverage']), 9)
        self.assertTrue(reading.verify_chain(records, self.artifacts, records['review_assignment'][final]))
        result = self.mutate(self.load_problem_module().record_openness, dict(assignment_id=final))['result']
        self.assertEqual(result['outcome'], 'unresolved')
        self.assertEqual(result['composite'],dict(id=composite['id'],digest=digest(composite)))
        self.assertEqual(result['reading_turns'][-1]['assignment_id'],final)
        from ci.reviewer_program_guard import use_absent_programs
        from research_harness.record_check import check_record
        # The record check lists the path of the Codex program beside each runtime read. The test states that
        # the machine has none.
        use_absent_programs(self)
        checked = check_record(self.root, isolate=False)
        self.assertTrue(checked['ready'], checked)

    def test_closing_material_two_parts_expand_m_handle_and_authenticate(self):
        native = self.export_targets()
        parts = []
        def answer(current, packet):
            if 'closing' not in packet.get('reading_final', {}):
                return None
            if len(parts) < 2:
                parts.append(current)
                return dict(stage='material', title='Independent argument', part=len(parts), text='Argument part %d.' % len(parts), more=len(parts) == 1)
            self.assertEqual(packet['reading_final']['material'][0]['handle'], 'm1')
            return dict({key: 'Assessed.' for key in ('statement', 'assumptions', 'scope', 'dependencies', 'policy')},
                outcome='unresolved', reason='The independent argument has a gap.',
                grounds=[dict(kind='own_argument', text='The stored argument explains the gap.', refs=[dict(ref='m1')])])
        final, _ = self.finish_pages(native, before_answer=answer)
        composite = self.assert_recorded_composite(final)
        output = review_composite.authenticate_composite(self.store.snapshot()['records'], self.artifacts, composite)
        reference = output['findings']['openness']['grounds'][-1]['refs'][0]
        self.assertIn(b'Argument part 1.', self.artifacts.read(reference))
        self.assertIn(b'Argument part 2.', self.artifacts.read(reference))

    def test_new_templates_match_packets_and_no_transmitted_handle_table(self):
        native = self.export_targets()
        final, packets = self.finish_pages(native)
        records = self.store.snapshot()['records']
        for member in reading._list_chain(records, records['review_assignment'][final]):
            packet = self.read_packet(member['id'])
            self.assertTrue(v7.matches_turn_prompt(member, packet))
            self.assertNotIn('handle_table', packet)
            self.assertNotIn('handle_table', self.read_sent_packet(member['id']))
            from ci.capacity_packet_inventory import read_packet_registry, validate_packet
            self.assertEqual(validate_packet('native_math', packet, read_packet_registry()), [])

    def test_page_and_cross_page_contradictions_are_refused_at_their_owner(self):
        native = self.export_targets()
        head, packet = self.start_final(native)
        target = packet['reading_final']['page']['targets'][0]
        bad = dict(targets=[dict(formulation=handle, coverage='c' * 801, sentence='Too long.', grounds=[])
                            for handle in packet['reading_final']['page']['targets']])
        receipt = self.invoke(head, bad)
        self.assertEqual(receipt['output_refusal']['check'], 'openness.finding')
        # The ordinary refused-page replacement belongs to the next lane. Use
        # a fresh fixture chain to test the composed scientific refusal here.
        def answer(current, supplied):
            if 'closing' in supplied.get('reading_final', {}):
                return dict({key: 'Assessed.' for key in ('statement', 'assumptions', 'scope', 'dependencies', 'policy')},
                    outcome='supported_open', reason='Claimed resolved despite a page ground.', grounds=[])
            return None
        with self.assertRaises(AssertionError):
            self.finish_pages(self.export_targets(assignment_id='other'), first='other', before_answer=answer)
        records = self.store.snapshot()['records']
        refusal = max(records['review_output_refusal'].values(), key=lambda row: row['recorded_revision'])
        self.assertEqual(refusal['check'], 'openness.finding')
        closing = records['review_assignment'][records['review_attempt'][refusal['id']]['assignment_id']]
        self.assertIn('closing', self.read_packet(closing['id'])['reading_final'])

    def test_page_material_resumes_the_same_targets_and_authenticates(self):
        native = self.export_targets()
        requested = []
        def answer(current, packet):
            binding = packet.get('reading_final', {})
            if 'page' in binding and not requested:
                requested.append(list(binding['page']['targets']))
                return dict(stage='material', title='Target argument', part=1, text='An argument on this target.', more=False)
            if 'page' in binding and len(requested) == 1:
                self.assertEqual(binding['page']['targets'], requested[0])
                requested.append(current)
                return dict(targets=[dict(formulation=target, coverage='Read.', sentence='A gap remains.',
                    grounds=[dict(kind='own_argument', text='The argument holds the detail.', refs=[dict(ref='m1')])])
                    for target in binding['page']['targets']])
            return None
        final, _ = self.finish_pages(native, before_answer=answer)
        self.assert_recorded_composite(final)

    def test_page_passage_request_keeps_excerpt_and_resumes(self):
        native = self.export_targets()
        requested = []
        def answer(current, packet):
            binding = packet.get('reading_final', {})
            if 'page' not in binding:
                return None
            if not requested:
                source = binding['minimum']['gaps_unit']
                requested.append((binding['final_turn'], binding['page']['targets']))
                response = self.build_v7_answer(packet)
                response['passage_requests'] = [dict(id='gaps', unit=source, anchor=None, characters=1000)]
                return response
            if len(requested) == 1:
                self.assertEqual(binding['final_turn'], requested[0][0])
                self.assertEqual(binding['page']['targets'], requested[0][1])
                self.assertTrue(packet['evidence'])
                response = self.build_v7_answer(packet)
                source = packet['evidence'][0]
                response['excerpts'] = [dict(unit=source['handle'], text=source['content'][:10], purpose='Relevant gap record.',
                                             targets=[binding['page']['targets'][0]])]
                response['passage_requests'] = [dict(id='again', unit=source['handle'], anchor=None, characters=1000)]
                requested.append(True)
                return response
            if len(requested) == 2:
                assignment = self.store.snapshot()['records']['review_assignment'][current]
                state = json.loads(self.artifacts.read(assignment['reading_chain']['state']))
                self.assertEqual(state['entries'][-1]['status'], 'verified')
                requested.append(True)
            return None
        final, _ = self.finish_pages(native, before_answer=answer)
        self.assert_recorded_composite(final)

    def test_verify_refuses_changed_plan_target_output_missing_page_and_currency(self):
        from research_harness.errors import ResearchError
        native = self.export_targets()
        final, _ = self.finish_pages(native)
        original = self.store.snapshot()['records']
        composite = next(iter(original['review_composite'].values()))
        page_id = composite['pages'][0]['assignment_id']
        for change in ('plan', 'target', 'output', 'missing', 'currency'):
            with self.subTest(change=change):
                records = copy.deepcopy(original)
                member = records['review_assignment'][page_id]
                if change == 'plan':
                    reference = member['reading_chain']['final_page_plan']
                    value = json.loads(self.artifacts.read(reference['artifact']))
                    value['turns'][0]['targets'].append('t999')
                    reference['artifact'] = self.artifacts.put(serialize_record(value), 'application/json')
                elif change == 'target':
                    value = json.loads(self.artifacts.read(member['packet']))
                    value['reading_final']['page']['targets'] = ['t9']
                    member['packet'] = self.artifacts.put(serialize_record(value), 'application/json')
                elif change == 'output':
                    records['review_attempt'][composite['pages'][0]['attempt_id']]['output'] = self.artifacts.put(b'{}', 'application/json')
                elif change == 'missing':
                    del records['review_attempt'][composite['pages'][0]['attempt_id']]
                else:
                    records['review_composite'][composite['id']]['currency']['packet_digest'] = '0' * 64
                with self.assertRaises(ResearchError):
                    reading.verify_chain(records, self.artifacts, records['review_assignment'][final])


class UnreadPagesTests(fixtures.UnreadPagesTests):
    def test_page_citing_the_unread_set_is_refused_at_the_page(self):
        """S-F1 of the review of the merged tree of 0.93.0. The checks of a composed v7 finding that read stored bytes
        are those of the unread set. A page holds no unread set: a page that cites the set is refused at its own
        place, and the plan replaces the page. The closing holds the set and answers for it."""
        import test_openness_unread_final as unread_fixtures
        from research_harness.review_continuation import plan_next
        native = self.export_targets()
        self.assign('turn-1', native)
        self.invoke('turn-1', self.build_v7_answer(self.read_packet('turn-1')))
        self.assign('refused', native, prior='turn-1')
        self.refuse_provider = unread_fixtures.UnreadFinalSupport.refuse_provider.__get__(self)
        native, assigned, packet = unread_fixtures.UnreadFinalSupport.exhaust_head(self, native, 'refused')
        self.assertIn('page', packet['reading_final'])
        output = dict(targets=[dict(formulation=target, coverage='Required sources were read.',
            grounds=[dict(kind='packet_defect', text='Required ranges remain unread.', refs=[dict(ref='x1')])],
            sentence='The target remains unresolved.') for target in packet['reading_final']['page']['targets']])
        refusal = self.invoke(assigned['id'], output)['output_refusal']
        self.assertEqual(refusal['details']['path'], '/targets/0/grounds/0/refs/0', refusal)
        action = plan_next(self.store.snapshot()['records'], self.artifacts, assigned['id'])
        self.assertEqual(action['state'], 'replace', action)

    def test_unread_pages_close_with_x1_and_record_unresolved(self):
        import test_openness_unread_final as unread_fixtures
        native = self.export_targets()
        self.assign('turn-1', native)
        self.invoke('turn-1', self.build_v7_answer(self.read_packet('turn-1')))
        self.assign('refused', native, prior='turn-1')
        self.refuse_provider = unread_fixtures.UnreadFinalSupport.refuse_provider.__get__(self)
        native, assigned, packet = unread_fixtures.UnreadFinalSupport.exhaust_head(self, native, 'refused')
        self.assertIn('unread_summary', packet['reading_final'])
        self.assertNotIn('unread', packet['reading_final'])
        def answer(current, supplied):
            if 'closing' in supplied.get('reading_final', {}):
                self.assertIn('unread', supplied['reading_final'])
                bad = dict({key: 'Assessed.' for key in ('statement', 'assumptions', 'scope', 'dependencies', 'policy')},
                    outcome='supported_open', reason='Claimed resolved over unread ranges.', grounds=[])
                refused = self.invoke(current, bad, attempt='refused-' + current)
                self.assertEqual(refused['output_refusal']['check'], 'openness.finding')
                self.assertEqual(refused['output_refusal']['details']['rule'], 'unread_outcome')
                return dict({key: 'Assessed.' for key in ('statement', 'assumptions', 'scope', 'dependencies', 'policy')},
                    outcome='unresolved', reason='Required ranges remain unread.', grounds=[dict(kind='packet_defect',
                        text='The unread set prevents a resolved finding.', refs=[dict(ref='x1')])])
            return None
        final, _ = self.finish_pages(native, first=assigned['id'], before_answer=answer, assign=False)
        self.assert_recorded_composite(final)
        stored = self.store.snapshot()['records']['problem_openness'][final]
        self.assertTrue(stored['unread']['rows'])
