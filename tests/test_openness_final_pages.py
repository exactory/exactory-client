"""V7 finals in pages, with the release switch enabled only in these tests."""
from __future__ import annotations

import copy
import json
import unittest
from unittest.mock import patch

from research_harness import openness_reading_v7 as v7, review_route_capacity as capacity
from test_openness_reading_v7_turns import MemoryArtifacts, build_native
from v7_capacity_fixtures import build_route


class FinalAllocationTests(unittest.TestCase):
    def setUp(self):
        self.artifacts = MemoryArtifacts()
        self.route = build_route('codex_cli_v1', 'gpt-6-astra')
        switch = patch.object(v7, 'V7_FINAL_FORMS', ('request', 'pages'))
        switch.start()
        self.addCleanup(switch.stop)

    def admit(self, count):
        with patch.object(v7, 'build_inventory', return_value=v7.plan_inventory([], {})):
            return v7.check_v7_admission({}, self.artifacts, self.route, build_native(count))

    def test_unmeasured_nine_targets_allow_eight_and_admit_pages(self):
        with patch.object(capacity, 'read_profile_priors', return_value=[]):
            result = self.admit(9)
        self.assertEqual(result['state'], 'record')
        self.assertEqual(result['final_form'], 'pages')
        plan = result['capacity_plan']
        floor = plan['task']['final']['levels'][-1]
        self.assertEqual(floor['target_allowance'], 8)
        self.assertEqual(plan['allocation']['final_form'], 'pages')

    def test_eight_targets_preserve_request_plan_bytes(self):
        with patch.object(v7, 'V7_FINAL_FORMS', ('request',)):
            old = self.admit(8)
        current = self.admit(8)
        self.assertEqual(current['state'], 'record')
        self.assertEqual(current['final_form'], 'request')
        self.assertEqual(current['capacity_plan'], old['capacity_plan'])
        self.assertEqual(current['capacity_members']['capacity_plan'], old['capacity_members']['capacity_plan'])

    def test_five_thousand_targets_are_admitted(self):
        result = self.admit(5000)
        self.assertEqual(result['state'], 'record')
        self.assertEqual(result['final_form'], 'pages')
        self.assertGreater(result['forecast']['by_kind']['final']['pages'], 1)


from openness_reading_fixtures import OpennessReadingCase
import test_openness_reading_v7_turns as turn_fixtures
from research_harness import openness_reading as reading, review_protocol as protocol, review_composite
from research_harness.problem_openness import serialize_record
from research_harness.evidence import digest


class FinalPagesSupport(OpennessReadingCase):
    capacity_probe_tokens = 487900


    reading_protocol = None


    route_model = 'gpt-6-astra'


    route_output_tokens = 128000


    text_sizes = (1000,)


    use_released_chain_default = True


    build_v7_answer = turn_fixtures.V7CommandTests.build_v7_answer


    def setUp(self):
        super().setUp()
        enabled = patch.object(v7, 'V7_FINAL_FORMS', ('request', 'pages'))
        enabled.start()
        self.addCleanup(enabled.stop)


    def export(self, priority=(), name='openness-packet', assignment_id='turn-1'):
        from research_harness.problem_openness import export_openness
        minimum = dict(searches=[dict(formulation=row['question'], search_id=row['id']) for row in self.searches],
                       settling_work_id=None, duplicate_resolutions=[])
        if priority:
            minimum['text_priority'] = list(priority)
        return export_openness(self.store, dict(assignment_id=assignment_id, reviewer_id='openness-reviewer',
            minimum=minimum), self.root / name)['native_packet']

    def export_targets(self, count=9, assignment_id='turn-1'):
        labels = ['Synthetic neighbour %d' % n for n in range(1, count)]
        self.selected = self.select_statement(identifier='statement-' + assignment_id, candidate_id='candidate-1', neighbours=labels)
        from test_research_problem_openness_minimum import ProblemOpennessMinimumTests
        known = {row['question'] for row in self.searches}
        for label in labels:
            if label not in known:
                self.searches.append(ProblemOpennessMinimumTests.search(self, formulation=label))
        reference = self.export(assignment_id=assignment_id, name=assignment_id + '-export')
        native = json.loads(self.artifacts.read(reference))
        return self.artifacts.put(serialize_record(native), 'application/json')


    def finish_pages(self, native, first='turn-1', before_answer=None, assign=True):
        if assign:
            self.assign(first, native)
        current, seen = first, []
        for number in range(1, 100):
            packet = self.read_packet(current)
            seen.append(packet)
            if 'reading_final' in packet and 'closing' not in packet['reading_final']:
                binding = packet['reading_final']
                material = {key: binding[key] for key in v7.FINAL_MATERIAL_FIELDS}
                route = self.store.snapshot()['records']['review_route']['route']
                self.assertLessEqual(v7._measure_final_material(route, material), binding['capacity']['material_allowance'])
            override = before_answer(current, packet) if before_answer is not None else None
            if 'reading_turn' in packet:
                output = self.build_v7_answer(packet)
            elif 'reading_combine' in packet:
                binding = packet['reading_combine']
                output = dict(block=binding['block']['handle'], summary='Condensed supporting entries.',
                              refs=[binding['block']['entries'][0].get('handle', binding['block']['entries'][0].get('block'))])
            elif 'closing' in packet['reading_final']:
                output = dict({key: 'Assessed the supplied subject.' for key in
                    ('statement', 'assumptions', 'scope', 'dependencies', 'policy')},
                    outcome='unresolved', reason='A remaining gap.', grounds=[])
            else:
                output = dict(targets=[dict(formulation=target, coverage='Required sources were read.',
                    grounds=[dict(kind='own_argument', text='The recorded argument requires further checking.')], sentence='The target remains unresolved.')
                    for target in packet['reading_final']['page']['targets']])
            if override is not None:
                output = override
            receipt = self.invoke(current, output)
            self.assertNotIn('output_refusal', receipt, receipt)
            if 'closing' in packet.get('reading_final', {}) and output.get('stage') not in ('reading', 'material'):
                return current, seen
            following = 'next-%d' % len(self.store.snapshot()['records']['review_assignment'])
            self.assign(following, native, prior=current)
            current = following
        self.fail('The chain must reach its closing finding.')


    def start_final(self, native):
        current = 'turn-1'
        self.assign(current, native)
        for number in range(30):
            packet = self.read_packet(current)
            if 'reading_final' in packet:
                return current, packet
            self.invoke(current, self.build_v7_answer(packet))
            following = 'read-%d' % number
            self.assign(following, native, prior=current)
            current = following
        self.fail('The fixture must finish reading.')


    def assert_recorded_composite(self, final):
        records = self.store.snapshot()['records']
        assignment = records['review_assignment'][final]
        self.assertTrue(reading.verify_chain(records, self.artifacts, assignment))
        output, composite = review_composite.read_final_output(records, self.artifacts, assignment)
        self.assertIsNotNone(composite)
        self.assertEqual(output, review_composite.authenticate_composite(records, self.artifacts, composite))
        result = self.mutate(self.load_problem_module().record_openness, dict(assignment_id=final))['result']
        self.assertEqual(result['outcome'], 'unresolved')
        self.assertTrue(result['reading_turns'])
        self.assertEqual(result['reading_turns'][-1]['assignment_id'], final)
        return composite


class FinalPagesCommandTests(FinalPagesSupport):


    pass


class CondensingCommandTests(FinalPagesSupport):
    # Only the new condensing scenarios live here; inherited command scenarios
    # use the same real transport capture and exercise the high starting level.
    text_sizes = (80000, 80000)

    def setUp(self):
        super().setUp()
        original = capacity.read_output_profile
        def high_start(records, route, **kwargs):
            profile = original(records, route, **kwargs)
            row = capacity._create_profile_row('final', None)
            row.update(attempts=10, completed_attempts=10, largest_thinking_tokens=100,
                       largest_output_tokens=100)
            profile['rows'] = [item for item in profile['rows'] if item['kind'] != 'final'] + [row]
            return profile
        prior = patch.object(capacity, 'read_output_profile', side_effect=high_start)
        prior.start()
        self.addCleanup(prior.stop)

    def invoke_with_ratio(self, identifier, output, ratio):
        import math
        from codex_route_fixtures import build_codex_response
        def respond(route, request, credential):
            response = build_codex_response(route, request, output)
            size = capacity.measure_request(route, request)['text_characters']
            response['usage']['input_tokens'] = int(math.ceil(size * (1 - capacity.TOKEN_RATIO_MARGIN) / ratio))
            return response
        with patch('research_harness.review_transport.send_request', side_effect=respond):
            return self.mutate(protocol.invoke_assignment, dict(id='attempt-' + identifier, assignment_id=identifier), credential='test-only')


class DensePendingCommandTests(FinalPagesSupport):


    pass


class UnreadPagesTests(FinalPagesSupport):
    text_sizes = (50000, 50000, 50000)


class IncidentFinalPagesTests(FinalPagesSupport):
    text_sizes = (150000,) * 29

    def record_searches(self):
        from test_research_problem_openness_minimum import ProblemOpennessMinimumTests
        return [ProblemOpennessMinimumTests.search(self, self.versions[start:start + 10])
                for start in range(0, len(self.versions), 10)]


class TargetAllowanceTests(unittest.TestCase):
    def build_plan(self, count, answer_room=None):
        route = build_route(effort='xhigh')
        profile = capacity.read_output_profile({}, route, priors=[])
        if answer_room is not None:
            row = capacity._create_profile_row('final', None)
            thinking = int((128000 - answer_room / 1.8) / 1.15) + 1
            row.update(attempts=10, completed_attempts=10, largest_thinking_tokens=thinking, largest_output_tokens=128000)
            profile['rows'] = [row]
        plan = capacity.plan_chain_capacity(route, profile, frames=dict(reading=dict(frame=3000),final=dict(frame=3000)),
            inventory=[], targets=['t%d' % n for n in range(1, count + 1)], allowance_rows_bound=3000, final_pages=True)
        return route, profile, plan

    def test_usable_row_below_one_target_minimum_pins_one_and_three_pages(self):
        route, profile, plan = self.build_plan(3, 5000)
        self.assertEqual(plan['task']['final']['target_allowance'], 1)
        self.assertTrue(all(row['target_allowance'] == 1 for row in plan['task']['final']['levels']))
        self.assertEqual(plan['task']['final']['smallest_answer_bound'], 7500)
        self.assertEqual(plan['allocation']['final_form'], 'pages')
        forecast = capacity.describe_capacity_forecast(plan, route, profile)['by_kind']['final']
        self.assertEqual((forecast['pages'], forecast['closing_pages']), (3, 1))

    def test_measured_answer_room_holds_twenty_of_forty_targets(self):
        route, profile, plan = self.build_plan(40, 36002)
        self.assertEqual(plan['task']['final']['target_allowance'], 20)
        self.assertEqual([row['target_allowance'] for row in plan['task']['final']['levels']], [20, 20, 17, 8])
        self.assertEqual(plan['allocation']['final_form'], 'pages')

    def test_output_limit_below_one_target_answer_refuses_first_plan(self):
        from research_harness.errors import ResearchError
        route = build_route('codex_cli_v1', 'gpt-6-astra', output=1000)
        with self.assertRaises(ResearchError) as refused:
            capacity.plan_chain_capacity(route, capacity.read_output_profile({}, route, priors=[]),
                frames=dict(final=dict(frame=1000)), inventory=[], targets=['t1'], allowance_rows_bound=1000, final_pages=True)
        self.assertEqual(refused.exception.code, 'review_route_capacity_below_floor')

    def test_exact_answer_count_and_input_count_without_a_usable_row(self):
        route, profile, plan = self.build_plan(9)
        self.assertEqual([row['target_allowance'] for row in plan['task']['final']['levels']], [9, 9, 9, 8])
        self.assertEqual(plan['task']['final']['target_allowance'], 8)

    def test_request_packets_and_prompts_preserve_one_eight_and_seventy_target_bytes(self):
        from research_harness import review_final_pages
        artifacts = MemoryArtifacts()
        for count in (1, 8, 70):
            route = (build_route(effort='xhigh') if count == 70 else build_route('codex_cli_v1', 'gpt-6-astra'))
            profile = capacity.read_output_profile({}, route, priors=[])
            if count == 70:
                row = capacity._create_profile_row('final', None)
                row.update(attempts=10, completed_attempts=10, largest_thinking_tokens=0, largest_output_tokens=100)
                profile['rows'] = [row]
            kwargs = dict(frames=dict(reading=dict(frame=3000), final=dict(frame=3000)), inventory=[],
                          targets=['t%d' % n for n in range(1, count + 1)], allowance_rows_bound=3000)
            before = capacity.plan_chain_capacity(route, profile, **kwargs)
            after = capacity.plan_chain_capacity(route, profile, final_pages=True, **kwargs)
            self.assertEqual(digest(before), digest(after))
            self.assertEqual(serialize_record(before), serialize_record(after))
            native = build_native(count)
            native['scientific_context']['minimum_gaps'] = []
            gap_reference = artifacts.put(b'[]')
            base = v7.plan_inventory([dict(kind='record', record_kind='minimum_gaps', record_id='minimum_gaps', artifact=gap_reference)],
                {gap_reference['sha256']: b'[]'})
            built = v7.prepare_inventory(base, native, route)
            inventory = built['inventory']
            for content in built['bodies'].values():
                artifacts.put(content)
            state = v7.build_chain_state(inventory, [], route=route, plan=after)['state']
            logical = dict(protocol=protocol.PROTOCOL, role='native_math', reviewer_id='fixture', dossier_id=None, native=native)
            old_packet = v7.build_turn_packet(artifacts, route, logical, 'chain', 2, inventory, state, before,
                                            capacity.derive_plan_task_limits(before,'final'), 'final')
            new_packet = v7.build_turn_packet(artifacts, route, logical, 'chain', 2, inventory, state, after,
                                            capacity.derive_plan_task_limits(after,'final'), 'final')
            self.assertEqual(serialize_record(old_packet), serialize_record(new_packet))
            self.assertEqual(protocol.canonical_prompt('native_math', reading_protocol=v7.PROTOCOL, reading_stage='final'),
                             protocol.canonical_prompt('native_math', reading_protocol=v7.PROTOCOL, reading_stage=reading.find_stage(new_packet)))


class PagePlannerIntegrationTests(unittest.TestCase):

    pass


class PendingClosingTests(FinalPagesSupport):
    pass


class AllowanceForecastCommandTests(FinalPagesSupport):
    text_sizes = (200000, 200000, 200000)


class PageExcerptChargeTests(unittest.TestCase):
    def test_other_page_exhausted_target_and_page_overflow_get_over_allowance(self):
        artifacts = MemoryArtifacts()
        route = build_route('codex_cli_v1', 'gpt-6-astra')
        body = 'Synthetic passage.'
        reference = artifacts.put(body.encode(), 'text/plain')
        binding = dict(turn=2, protocol=v7.PROTOCOL, chain='chain', page_plan_digest='a'*64, final_turn=1,
            page=dict(targets=['t1', 't2']), notes='Notes.', entries=[], gaps=[],material=[],sources=[],fill=[],
            capacity=dict(material_allowance=1200), plan=dict(now=[dict(handle='u1', kind='fulltext', part=1,
            start=0,end=len(body),characters=len(body),artifact=reference)]))
        packet = dict(reading_final=binding, evidence=[dict(handle='u1', content=body)])
        state = dict(turns=[],gaps=[],latest_notes='Notes.', allowances=dict(targets=[dict(handle=target, characters=30000, used=0)
            for target in ('t1','t2','t3')]))
        def project(targets, count=1, budget=None):
            current = copy.deepcopy(state)
            if budget is not None:
                current['allowances']['targets'][1]['characters'] = budget
            output = dict(notes='Notes.', excerpts=[dict(unit='u1', text=body, purpose='Relevant.', targets=targets) for _ in range(count)])
            return v7.project_own_turn(artifacts,route,packet,output,'page','attempt',state=current)
        self.assertEqual(project(['t3'])['entries'][0]['status'], 'over_allowance')
        self.assertEqual(project(['t1','t2'],budget=0)['entries'][0]['status'], 'over_allowance')
        result = project(['t1'], 5)
        self.assertEqual(result['entries'][0]['status'], 'verified')
        self.assertEqual(result['entries'][-1]['status'], 'over_allowance')
        self.assertEqual(state['allowances']['targets'][0]['used'], 0)


class HeldPageAllowanceTests(unittest.TestCase):
    pass


class AdmissionCheckTests(FinalPagesSupport):
    def test_five_thousand_targets_check_admits_without_a_write(self):
        from research_harness.check_mode import check_mutation
        native = json.loads(self.artifacts.read(self.export_targets(1)))
        native['scientific_context']['openness_minimum']['neighbours'] = ['Check-only neighbour %d' % n for n in range(4999)]
        reference = self.artifacts.put(serialize_record(native), 'application/json')
        payload = dict(id='turn-1', route_id='route', dossier_id=None, role='native_math', reviewer_id='openness-reviewer',
                       author_id='problem-author', context=dict(native_packet=reference))
        revision = self.store.revision
        checked = check_mutation(self.store, protocol.record_assignment, payload, expected_revision=revision,
                                 request_id='large-final-check', bounded_payload=payload)
        self.assertEqual(self.store.revision,revision)
        self.assertEqual(checked['reading_chain_admission']['final_form'],'pages')
        self.assertGreater(checked['reading_chain_admission']['pages'],1)
        self.assertEqual(checked['protocol_selection']['protocol'], v7.PROTOCOL)

    def test_ratio_below_the_smallest_page_plans_export(self):
        from research_harness.review_continuation import plan_next
        native=self.export_targets(1)
        self.assign('turn-1',native)
        output=self.build_v7_answer(self.read_packet('turn-1'))
        CondensingCommandTests.invoke_with_ratio(self,'turn-1',output,.01)
        action=plan_next(self.store.snapshot()['records'],self.artifacts,'turn-1')
        self.assertEqual(action['command'],'export')


class FinalAdmissionFloorTests(FinalPagesSupport):
    def test_first_assignment_stops_when_route_cannot_answer_one_target(self):
        from codex_route_fixtures import record_codex_route
        from research_harness.errors import ResearchError
        native=self.export_targets(1)
        record_codex_route(self,'low-output',output_tokens=1000,model='gpt-6-astra')
        with self.assertRaises(ResearchError) as refused:
            self.mutate(protocol.record_assignment,dict(id='turn-1',route_id='low-output',dossier_id=None,
                role='native_math',reviewer_id='openness-reviewer',author_id='problem-author',context=dict(native_packet=native)))
        self.assertEqual(refused.exception.code,'review_route_capacity_below_floor')
        self.assertNotIn('turn-1',self.store.snapshot()['records'].get('review_assignment',{}))

    def test_malformed_closing_is_kept_and_refused_at_closing(self):
        native=self.export_targets()
        tested=[]
        def answer(current,packet):
            if 'closing' in packet.get('reading_final',{}) and not tested:
                refused=self.invoke(current,dict(unexpected='value'),attempt='malformed-closing')
                self.assertEqual(refused['output_refusal']['check'],'native.output')
                tested.append(True)
            return None
        final,_=self.finish_pages(native,before_answer=answer)
        self.assert_recorded_composite(final)


class OversizedNotesTests(unittest.TestCase):
    def test_notes_larger_than_a_page_are_segmented_then_condensed_before_page_and_closing(self):
        from research_harness import openness_final_pages,review_final_pages
        artifacts=MemoryArtifacts()
        route,_,plan=TargetAllowanceTests().build_plan(1)
        native=build_native(1)
        gap_ref=artifacts.put(b'[]')
        base=v7.plan_inventory([dict(kind='record',record_kind='minimum_gaps',record_id='minimum_gaps',artifact=gap_ref)],
                              {gap_ref['sha256']:b'[]'})
        prepared=v7.prepare_inventory(base,native,route)
        for content in prepared['bodies'].values():artifacts.put(content)
        inventory=prepared['inventory']
        state=v7.build_chain_state(inventory,[],route=route,plan=plan)['state']
        state.update(latest_notes='n'*20000,notes=[dict(turn=1,classification='current',text='n'*20000)])
        logical=dict(protocol=protocol.PROTOCOL,role='native_math',reviewer_id='fixture',dossier_id=None,native=native)
        inputs,_,_=openness_final_pages.build_final_inputs(artifacts,route,logical,'chain',2,inventory,state,plan,
            capacity.derive_plan_task_limits(plan,'final'),15000)
        turns=review_final_pages.plan_final_turns(**inputs)
        self.assertEqual([turn['kind'] for turn in turns][-2:],['page','closing'])
        self.assertTrue(all(entry['characters'] <= 8300 for entry in inputs['pool']))
        self.assertTrue(any(turn['kind']=='combine' for turn in turns))


class DecisionRowHandleTests(FinalPagesSupport):
    def test_expanded_argument_reference_reaches_closing_decision_row(self):
        native=self.export_targets()
        material=[]
        def answer(current,packet):
            binding=packet.get('reading_final',{})
            if 'page' in binding and not material:
                material.append(True)
                return dict(stage='material',title='A target argument',part=1,text='Argument detail.',more=False)
            if 'page' in binding and len(material)==1:
                material.append(True)
                return dict(targets=[dict(formulation=target,coverage='Read.',sentence='An argument remains.',
                    grounds=[dict(kind='own_argument',text='The stored argument has the detail.',refs=[dict(ref='m1')])])
                    for target in binding['page']['targets']])
            if 'closing' in binding:
                self.assertTrue(any('m1' in row[3] for row in binding['closing']['rows']))
            return None
        final,_=self.finish_pages(native,before_answer=answer)
        self.assert_recorded_composite(final)


class ByteAnswerCountTests(unittest.TestCase):
    def test_byte_measured_plan_uses_its_pinned_answer_room_for_target_allowance(self):
        route,profile,_=TargetAllowanceTests().build_plan(40,36002)
        plan=capacity.plan_chain_capacity(route,profile,frames=dict(reading=dict(frame=3000),final=dict(frame=3000)),
            inventory=[],targets=['t%d'%n for n in range(1,41)],allowance_rows_bound=3000,final_pages=True,
            measure=dict(rule='bytes',characters_per_token=1))
        self.assertEqual(plan['allocation']['final_form'],'pages')
        self.assertEqual(plan['task']['final']['target_allowance'],5)


class PageRoomMeasureTests(unittest.TestCase):
    def build_inputs(self, ratio):
        prior = dict(id='turn', context={}, role='bar', route_id='route', dossier_id=None,
                     author_id='author', reviewer_id='reviewer')
        records = dict(review_assignment=dict(turn=prior), review_attempt=dict(attempt=dict(
            assignment_id='turn', usage=dict(sends=1, input_tokens=100000, request_characters=80000))))
        plan = dict(measure=dict(characters_per_token=ratio, ratio_margin=0),
            allocation=dict(page_room=60000), limits=dict(input_tokens=dict(value=100000)),
            frame=dict(final=dict(bound=10000)), task=dict(final=dict(notice_characters=45000)))
        return records, prior, plan

    def test_byte_measured_room_keeps_the_pinned_room_and_current_level(self):
        from research_harness.openness_final_pages import measure_page_room
        records, prior, plan = self.build_inputs(None)
        for level, expected in ((30000, 30000), (120000, 60000)):
            with self.subTest(level=level):
                self.assertEqual(measure_page_room(records, None, prior, plan,
                    dict(material_allowance=level)), expected)

    def test_calibrated_room_still_shrinks_from_recorded_input_ratio(self):
        from research_harness.openness_final_pages import measure_page_room
        records, prior, plan = self.build_inputs(2)
        self.assertEqual(measure_page_room(records, None, prior, plan,
            dict(material_allowance=60000)), 25000)


class FinalLevelSuccessorTests(FinalPagesSupport):
    pass


class CompositeEnvelopeBoundTests(unittest.TestCase):
    def test_complete_native_envelope_enforces_v7_ground_and_reason_bounds(self):
        from research_harness import openness_final_pages
        from research_harness.native_review import validate_finding
        from research_harness.errors import ResearchError
        from test_openness_finding_answer import build_packet, build_answer
        packet = build_packet('blocked')
        artifacts = MemoryArtifacts()
        assignment = dict(context=dict(native_packet=artifacts.put(serialize_record(packet['native']))))
        envelope = openness_final_pages.build_validation_envelope(artifacts, assignment,
            dict(reading_final=dict(protocol=v7.PROTOCOL, page_plan_digest='p')), ['t1'])
        self.assertEqual(envelope['native'], packet['native'])
        output = build_answer(packet)
        for field, text, rule in (('reason', 'r' * 4001, 'reason_bound'), ('grounds', 'g' * 601, 'ground_bound')):
            changed = copy.deepcopy(output)
            if field == 'reason':
                changed['findings']['openness']['reason'] = text
            else:
                changed['findings']['openness']['grounds'] = [dict(kind='reviewer_gap', text=text)]
            with self.assertRaises(ResearchError) as refused:
                validate_finding(envelope, changed)
            self.assertEqual(refused.exception.details['rule'], rule)


class HeldPendingCommandTests(FinalPagesSupport):
    text_sizes = (100000, 100000)
