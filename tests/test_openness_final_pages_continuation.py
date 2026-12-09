"""Focused selections of the original test_openness_final_pages tests."""
from __future__ import annotations

import test_openness_final_pages as fixtures
from test_openness_final_pages import (
    capacity,
    copy,
    digest,
    json,
    patch,
    protocol,
    v7,
)


class AllowanceForecastCommandTests(fixtures.AllowanceForecastCommandTests):
    def test_check_forecasts_the_assigned_pages_with_retained_entries_at_allowances(self):
        from research_harness.check_mode import check_mutation
        native = self.export_targets()
        payload = dict(id='turn-1', route_id='route', dossier_id=None, role='native_math', reviewer_id='openness-reviewer',
                       author_id='problem-author', context=dict(native_packet=native))
        revision = self.store.revision
        checked = check_mutation(self.store, protocol.record_assignment, payload, expected_revision=revision,
                                 request_id='final-page-check', bounded_payload=payload)
        self.assertEqual(self.store.revision, revision)
        forecast = checked['capacity_forecast']['by_kind']['final']
        self.assertEqual(forecast['pages'], 9)
        remaining = ['t%d' % n for repetition in range(4) for n in range(1,10)]
        def answer(current, packet):
            if 'reading_turn' in packet:
                response = self.build_v7_answer(packet)
                response['notes'] = 'n' * 20000
                source = next((row for row in packet['evidence'] if len(row['content']) >= 6000), None)
                if source is not None:
                    for index in range(min(5, len(remaining))):
                        response['excerpts'].append(dict(unit=source['handle'], text=source['content'][:6000],
                            purpose='A retained supporting range.', targets=[remaining.pop(0)]))
                return response
            self.assertFalse(remaining)
            return None
        final, packets = self.finish_pages(native, before_answer=answer)
        composite = self.assert_recorded_composite(final)
        self.assertEqual(len(composite['pages']), forecast['pages'])
        self.assertEqual(len(composite['closing']['condensing']), forecast['condensing_turns'])


class FinalLevelSuccessorTests(fixtures.FinalLevelSuccessorTests):
    def test_completed_pages_replay_high_low_and_ratio_successors(self):
        from codex_route_fixtures import build_codex_response
        original = capacity.read_output_profile
        def profile(records, route, **kwargs):
            value = original(records, route, **kwargs)
            row = capacity._create_profile_row('final', None)
            row.update(attempts=10, completed_attempts=10, largest_output_tokens=100,
                       largest_thinking_tokens=109000)
            value['rows'] = [item for item in value['rows'] if item['kind'] != 'final'] + [row]
            return value
        native = self.export_targets()
        with patch.object(capacity, 'read_output_profile', side_effect=profile):
            current, packet = self.start_final(native)
        saved = {}
        for index, output_tokens in enumerate((100000, 10000, 64000)):
            assigned = self.store.snapshot()['records']['review_assignment'][current]
            saved[current] = digest(assigned)
            plan = capacity.read_chain_capacity_plan(self.artifacts, assigned)
            before = json.loads(self.artifacts.read(assigned['reading_chain']['final_page_plan']['artifact']))
            output = dict(targets=[dict(formulation=target, coverage='Read.', grounds=[], sentence='Unresolved.')
                                  for target in packet['reading_final']['page']['targets']])
            def respond(route, request, credential):
                response = build_codex_response(route, request, output)
                response['usage']['output_tokens'] = output_tokens
                if index == 2:
                    import math
                    fixed = plan['frame']['final']['bound'] + plan['task']['final']['notice_characters']
                    ratio = (fixed + 30000) / plan['limits']['input_tokens']['value']
                    size = capacity.measure_request(route, request)['text_characters']
                    response['usage']['input_tokens'] = math.ceil(size * (1 - capacity.TOKEN_RATIO_MARGIN) / ratio)
                return response
            with patch('research_harness.review_transport.send_request', side_effect=respond):
                self.mutate(protocol.invoke_assignment, dict(id='attempt-' + current, assignment_id=current), credential='test-only')
            following = 'level-%d' % index
            self.assign(following, native, prior=current)
            current, packet = following, self.read_packet(following)
            reference = self.store.snapshot()['records']['review_assignment'][current]['reading_chain']['final_page_plan']
            after = json.loads(self.artifacts.read(reference['artifact']))
            self.assertEqual(after['cause']['kind'], 'ratio' if index == 2 else 'level')
            self.assertIn(before['turns'][index]['number'], after['cause']['completed'])
            self.assertLessEqual(after['turns'][-1]['context']['page_room'], (240000,480000,30000)[index])
        final, _ = self.finish_pages(native, first=current, assign=False)
        self.assert_recorded_composite(final)
        for identifier, expected in saved.items():
            self.assertEqual(digest(self.store.snapshot()['records']['review_assignment'][identifier]), expected)


class HeldPageAllowanceTests(fixtures.HeldPageAllowanceTests):
    def test_split_four_and_three_then_allow_one_preserves_pending_work_and_unique_targets(self):
        from research_harness import review_final_pages as pages, review_condensing, review_composition
        from test_openness_finding_answer import build_packet, build_answer
        targets = [dict(handle='t%d' % n, entries=[dict(handle='e%d'%n,characters=1000)],rows=[]) for n in range(1,8)]
        inputs = dict(page_room=60000,target_allowance=7,target_minimum=6700,notes=1000,pool=[],targets=targets,
                      closing_room=60000,row_characters=360,condense=review_condensing.plan_condensing)
        first = pages.plan_final_turns(**inputs)
        initial_digest = digest(first)
        divided = pages.split_final_turn(first, 1, 6000, review_condensing.plan_condensing)
        groups = [row['targets'] for row in divided if row['kind']=='page']
        self.assertEqual([len(group) for group in groups], [4,3])
        pending = [divided[0]['number']]
        repacked = pages.repack_final_turns(divided,[],pending,60000,1,condense=review_condensing.plan_condensing)
        for selected in list(repacked):
            if selected['kind']=='page':
                repacked = pages.prepare_final_turn(repacked, selected['number'],60000,1,6000,
                    review_condensing.plan_condensing,pending=pending)
        assigned = [row for row in repacked if row['kind']=='page']
        self.assertTrue(all(len(row['targets'])==1 for row in assigned))
        self.assertEqual([target for row in assigned for target in row['targets']], [row['handle'] for row in targets])
        self.assertTrue(all(any(set(row['targets'])<=set(group) for group in groups) for row in assigned))
        self.assertTrue(all(row['pending_of']==pending[0] for row in assigned[:4]))
        self.assertEqual(digest(first),initial_digest)
        packet=build_packet('blocked')
        packet['native']['scientific_context']['openness_minimum']['neighbours']=['Neighbour %d'%n for n in range(1,7)]
        packet['reading_final']=dict(protocol=v7.PROTOCOL,page_plan_digest='p',page=dict(targets=[row['handle'] for row in targets]))
        rule=review_composition.find_rule('native_math',packet)
        outputs=[dict(targets=row['targets'],output=dict(targets=[dict(formulation=row['targets'][0],coverage='Read.',grounds=[],sentence='Assessed.')])) for row in assigned]
        closing=dict({key:'Assessed.' for key in ('statement','assumptions','scope','dependencies','policy')},
                     outcome='unresolved',reason='A remaining gap.',grounds=[])
        composed=review_composition.compose_output(rule,packet,outputs,closing)
        from research_harness.native_review import validate_finding
        validate_finding(packet,composed)
        self.assertEqual(len(composed['findings']['openness']['coverage']),7)


class HeldPendingCommandTests(fixtures.HeldPendingCommandTests):
    def test_split_seven_four_three_then_one_resumes_passage_and_argument_and_records(self):
        from codex_route_fixtures import build_codex_response
        original = capacity.read_output_profile
        def profile(records, route, **kwargs):
            value = original(records, route, **kwargs)
            rows = []
            for level, thinking in ((None, 99000), (480000, 109000)):
                row = capacity._create_profile_row('final', level)
                row.update(attempts=10, completed_attempts=10, largest_output_tokens=100,
                           largest_thinking_tokens=thinking)
                rows.append(row)
            value['rows'] = [item for item in value['rows'] if item['kind'] != 'final'] + rows
            return value
        native = self.export_targets(14)
        with patch.object(capacity, 'read_output_profile', side_effect=profile):
            self.assign('turn-1', native)
        current = 'turn-1'
        targets = ['t%d' % n for repeat in range(4) for n in range(1,15)]
        for index in range(30):
            packet = self.read_packet(current)
            if 'reading_final' in packet:
                break
            output = self.build_v7_answer(packet)
            source = next((row for row in packet['evidence'] if len(row['content']) >= 1500), None)
            if source is not None:
                for _ in range(min(15,len(targets))):
                    output['excerpts'].append(dict(unit=source['handle'],text=source['content'][:1500],
                        purpose='A supporting entry.',targets=[targets.pop(0)]))
            self.invoke(current,output)
            following = 'held-reading-%d' % index
            self.assign(following,native,prior=current)
            current = following
        self.assertFalse(targets)
        records = self.store.snapshot()['records']
        assigned = records['review_assignment'][current]
        plan = capacity.read_chain_capacity_plan(self.artifacts,assigned)
        first = json.loads(self.artifacts.read(assigned['reading_chain']['final_page_plan']['artifact']))
        self.assertEqual(len(packet['reading_final']['page']['targets']),7)
        turn = first['turns'][0]
        sizes = [sum(row['characters'] for row in part['entries']+part['rows']) for part in turn['parts']]
        room = turn['context']['notes'] + turn['context']['pool'] + sum(sizes[:4]) + 7000
        self.assertLess(room,60000)
        fixed = plan['frame']['final']['bound'] + plan['task']['final']['notice_characters']
        response = self.build_v7_answer(packet)
        response['passage_requests'] = [dict(id='held-passage',unit=packet['reading_final']['minimum']['gaps_unit'],
                                            anchor=None,characters=100)]
        fixtures.CondensingCommandTests.invoke_with_ratio(self,current,response,(fixed+room)/plan['limits']['input_tokens']['value'])
        self.assign('held-four',native,prior=current)
        packet = self.read_packet('held-four')
        assigned = self.store.snapshot()['records']['review_assignment']['held-four']
        reference = assigned['reading_chain']['final_page_plan']
        divided = json.loads(self.artifacts.read(reference['artifact']))
        groups = [row['targets'] for row in divided['turns'] if row.get('pending_of')==turn['number'] and row['kind']=='page']
        self.assertEqual([len(group) for group in groups],[4,3],dict(room=room,before=turn['context'],
            after=divided['turns'][-1]['context'],cause=divided['cause'],capacity=packet['reading_final']['capacity']))
        self.assertGreaterEqual(len(reference['predecessors']),2)
        self.assertTrue(packet['evidence'],json.loads(self.artifacts.read(assigned['reading_chain']['state']))['pending_requests'])
        earlier = {key:digest(row) for key,row in self.store.snapshot()['records']['review_assignment'].items()}
        output = self.build_v7_answer(packet)
        output['passage_requests'] = [dict(id='held-again',unit=packet['reading_final']['minimum']['gaps_unit'],
                                          anchor=None,characters=100)]
        def respond(route,request,credential):
            response=build_codex_response(route,request,output)
            response['usage']['output_tokens']=100000
            return response
        with patch('research_harness.review_transport.send_request',side_effect=respond):
            self.mutate(protocol.invoke_assignment,dict(id='attempt-held-four',assignment_id='held-four'),credential='test-only')
        self.assign('held-one',native,prior='held-four')
        packet=self.read_packet('held-one')
        self.assertEqual(len(packet['reading_final']['page']['targets']),1)
        self.assertTrue(packet['evidence'])
        fixtures.CondensingCommandTests.invoke_with_ratio(self,'held-one',dict(stage='material',title='The pending split argument',
            part=1,text='First part.',more=True),(fixed+20000)/plan['limits']['input_tokens']['value'])
        self.assign('held-argument',native,prior='held-one')
        packet=self.read_packet('held-argument')
        self.assertEqual(len(packet['reading_final']['page']['targets']),1)
        self.assertEqual(packet['reading_final']['material_request']['part'],2)
        self.invoke('held-argument',dict(stage='material',title='The pending split argument',part=2,text='Last part.',more=False))
        self.assign('held-complete',native,prior='held-argument')
        def answer(current,packet):
            binding=packet.get('reading_final',{})
            if 'page' in binding:
                self.assertLessEqual(len(binding['page']['targets']),1)
                if set(binding['page']['targets']) <= set(turn['targets']):
                    self.assertTrue(any(set(binding['page']['targets'])<=set(group) for group in groups))
                return dict(targets=[dict(formulation=target,coverage='Read.',sentence='A gap remains.',
                    grounds=[dict(kind='own_argument',text='The recorded argument explains the gap.',refs=[dict(ref='m1')])])
                    for target in binding['page']['targets']])
            return None
        def invoke(current,output,attempt=None):
            def respond(route,request,credential):
                response=build_codex_response(route,request,output)
                response['usage']['output_tokens']=64000
                return response
            with patch('research_harness.review_transport.send_request',side_effect=respond):
                return self.mutate(protocol.invoke_assignment,dict(id=attempt or 'attempt-'+current,
                    assignment_id=current),credential='test-only')
        with patch.object(self,'invoke',side_effect=invoke):
            final,_=self.finish_pages(native,first='held-complete',assign=False,before_answer=answer)
        composite=self.assert_recorded_composite(final)
        self.assertEqual(sum(len(row['targets']) for row in composite['pages']),14)
        self.assertEqual(len({target for row in composite['pages'] for target in row['targets']}),14)
        for identifier,expected in earlier.items():
            self.assertEqual(digest(self.store.snapshot()['records']['review_assignment'][identifier]),expected)


class PagePlannerIntegrationTests(fixtures.PagePlannerIntegrationTests):
    def test_condensed_pool_has_a_page_and_a_recordable_closing(self):
        from research_harness import review_final_pages as pages, review_condensing
        inputs = dict(page_room=60000, target_allowance=1, target_minimum=6700, notes=1000,
            pool=[dict(handle='p%d' % n, characters=20000) for n in range(4)],
            targets=[dict(handle='t1', entries=[], rows=[])], closing_room=60000, row_characters=360,
            condense=review_condensing.plan_condensing)
        turns = pages.plan_final_turns(**inputs)
        self.assertEqual([row['kind'] for row in turns][-2:], ['page', 'closing'])

    def test_preserved_pending_page_with_new_entries_is_condensed_at_current_room(self):
        from research_harness import review_final_pages as pages, review_condensing
        target = dict(handle='t1', entries=[dict(handle='e1', characters=1000)], rows=[])
        inputs = dict(page_room=60000, target_allowance=1, target_minimum=6700, notes=1000,
            pool=[], targets=[target, dict(handle='t2', entries=[],rows=[])], closing_room=60000,
            row_characters=360,condense=review_condensing.plan_condensing)
        initial = pages.plan_final_turns(**inputs)
        fresh = copy.deepcopy(inputs)
        fresh['targets'][0]['entries'] += [dict(handle='e%d' % n, characters=6000) for n in range(2, 9)]
        prepared = pages.prepare_final_turn(initial, 1, 20000, 1, 6000, review_condensing.plan_condensing,
            pending=[1], completed=[], inputs=fresh)
        self.assertTrue(any(row['kind'] == 'combine' for row in prepared))
        self.assertTrue(all(row['characters'] <= 20000 for row in prepared if row['number'] != initial[-1]['number']))


class PendingClosingTests(fixtures.PendingClosingTests):
    def test_pending_closing_shrink_condenses_rows_and_preserves_passage(self):
        native = self.export_targets(70)
        requested = []
        original_invoke = self.invoke
        def invoke(current, output, attempt=None):
            if output.get('stage') == 'reading' and requested and current == requested[0]:
                assigned = self.store.snapshot()['records']['review_assignment'][current]
                plan = capacity.read_chain_capacity_plan(self.artifacts, assigned)
                fixed = plan['frame']['final']['bound'] + plan['task']['final']['notice_characters']
                return fixtures.CondensingCommandTests.invoke_with_ratio(self, current, output,
                    (fixed + 20000) / plan['limits']['input_tokens']['value'])
            return original_invoke(current, output, attempt)
        def answer(current, packet):
            binding = packet.get('reading_final', {})
            if 'closing' in binding and not requested:
                requested.append(current)
                response = self.build_v7_answer(packet)
                assignment = self.store.snapshot()['records']['review_assignment'][current]
                inventory = json.loads(self.artifacts.read(assignment['reading_chain']['inventory']))
                response['passage_requests'] = [dict(id='closing-pass', unit=inventory['material'][0]['handle'],
                                                   anchor=None, characters=100)]
                return response
            if 'closing' in binding and len(requested) == 1:
                self.assertTrue(packet['evidence'])
                self.assertLessEqual(capacity.measure_capacity_value(self.store.snapshot()['records']['review_route']['route'],
                    binding['closing']), binding['capacity']['material_allowance'])
                requested.append(current)
            return None
        with patch.object(self, 'invoke', side_effect=invoke):
            final, packets = self.finish_pages(native, before_answer=answer)
        self.assertGreater(sum('reading_combine' in packet for packet in packets), 0)
        self.assert_recorded_composite(final)
