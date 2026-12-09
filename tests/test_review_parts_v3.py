"""Parts v3 uses actual rendered delivery charges and authenticated group cards."""
from __future__ import annotations
import copy
import json
import math
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from research_harness import review_parts as legacy, review_parts_v3 as parts
from research_harness import review_route_capacity as capacity, review_protocol as protocol
from research_harness.artifacts import ArtifactStore
from research_harness.errors import ResearchError
from research_harness.evidence import digest
from review_parts_fixtures import make_packet as make_legacy_packet
from test_review_route_capacity import build_route
from review_parts_fixtures import PartsResultCase


def make_packet(*args, **kwargs):
    packet = make_legacy_packet(*args, **kwargs)
    packet["protocol"] = protocol._PROBLEM_PROTOCOL
    return packet


class RequestAnswerTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.artifacts = ArtifactStore(Path(directory.name))
        self.route = build_route()
        self.inventory = dict(units=[dict(handle='u1', text='Original.', required=True,
            components=[dict(kind='item', start=0, end=9)]),
            dict(handle='u2', text='Abstract.', required=False,
                 source=dict(kind='abstract', identity=dict(version_id='source')))])
        self.plan = dict(task={kind: dict(levels=[dict(material_allowance=60000)])
                              for kind in ('combine', 'check')})
        self.state = parts.build_series_state([])
        self.state['cards'] = [dict(id='g1', output=dict(summary='A stored card.'))]
        block = dict(handle='b1', entries=['g1'], characters=1000)
        self.state['combinations'] = [dict(id='b1', mode='condense', block=block, output=dict(block='b1'))]
        self.header = dict(kind='combine', turn=2, adapter='problem_result', targets=[dict(id='target')],
                           entries_artifact=parts._put_value(self.artifacts, ['g1']))
        self.combination = dict(units=['u1'], question='What follows?', view='The claim follows.',
                                read=[dict(unit='u1')])

    def validate(self, output, **header):
        return parts.validate_planned_output({legacy.KEY: dict(self.header, **header)}, output, self.inventory,
            self.plan, self.state, self.route, artifacts=self.artifacts, assignment={})

    def check_refusal(self, output, **header):
        with self.assertRaises(ResearchError) as caught:
            self.validate(output, **header)
        self.assertEqual(caught.exception.code, 'invalid_value_review')

    def combination_answer(self, **changes):
        return dict(kind='combine', turn=2, combinations=[dict(self.combination, **changes)], rest='Reviewed.')

    def test_combination_bearing_names_distinct_targets(self):
        for bearing in (['target'], 'target', [dict(target='unknown')],
                        [dict(target='target')] * 2, [dict(target='target', reason='Extra')]):
            with self.subTest(bearing=bearing):
                self.check_refusal(self.combination_answer(bearing=bearing))
        result = self.validate(self.combination_answer(bearing=[dict(target='target')]))
        self.assertEqual(result['combinations'][0]['output']['bearing'], [dict(target='target')])

    def test_combination_read_names_only_inventory_ranges(self):
        for scope in (dict(unit='g1'), dict(unit='b1', entries=True), dict(unit='u1', item=True),
                      dict(unit='u1', start=0), dict(unit='u1', extra=True)):
            with self.subTest(scope=scope):
                self.check_refusal(self.combination_answer(read=[scope]))
        for scope in (dict(unit='u1'), dict(unit='u1', start=0, end=4)):
            with self.subTest(scope=scope):
                self.validate(self.combination_answer(read=[scope]))

    def test_malformed_answers_get_contract_refusals(self):
        def request(scope):
            return dict(kind='requests', unit_requests=[scope], source_requests=[])
        for scope in ('u1', {}, dict(unit=[])):
            with self.subTest(scope=scope, form='combine'):
                self.check_refusal(self.combination_answer(read=[scope]))
            with self.subTest(scope=scope, form='request'):
                self.check_refusal(request(scope), kind='final')
        for scope in (dict(unit='u1', why=[]), dict(unit='u1', item='yes'), dict(unit='u1', entries={}),
                      dict(unit='u1', body=[]), dict(unit='u1', start=False, end=4)):
            with self.subTest(scope=scope):
                self.check_refusal(request(scope), kind='final')
        self.check_refusal(self.combination_answer(units=[[]]))
        finding = dict(combination='c2-1', finding='The claim follows.', effect='supports', statements=[])
        self.state['combinations'] = [dict(id='c2-1', output=self.combination)]
        for row in ('finding', {}, dict(finding, combination=[]),
                    dict(finding, statements=[dict(unit=[], text='Original.', why='Evidence.')])):
            with self.subTest(finding=row):
                self.check_refusal(dict(kind='check', turn=2, findings=[row]), kind='check',
                                   check_combinations=['c2-1'])
        source = dict(kind='source', id='r', version_id='source', depth='abstract')
        for changes in (dict(depth='full'), dict(id=[]), dict(version_id=[]), dict(why={})):
            with self.subTest(source=changes):
                self.check_refusal(dict(kind='requests', unit_requests=[], source_requests=[dict(source, **changes)]),
                                   kind='final')

class InventoryTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.artifacts = ArtifactStore(Path(directory.name))
        self.route = build_route()

    def test_inventory_counts_the_descriptor_and_every_body_character(self):
        self.assertTrue(hasattr(parts, 'build_series_inventory'))
        packet = make_packet(10, 200)
        inventory = parts.build_series_inventory(self.route, packet, 'problem_result')
        self.assertEqual(len(inventory['units']), 10)
        for row in inventory['units']:
            self.assertGreaterEqual(row['characters'], 264)
            self.assertEqual(len(row['digest']), 64)
            self.assertLessEqual(capacity.measure_capacity_value(self.route, row['descriptor']),
                                 parts.UNIT_ROW_CHARACTERS)
        self.assertEqual(inventory['characters'], sum(row['characters'] for row in inventory['units']))

    def test_delivery_value_measure_uses_only_route_serialization(self):
        from research_harness import review_transport as transport
        for adapter in ('claude_cli_v1', 'codex_cli_v1', 'codex_cli_framed_v1'):
            route = build_route(adapter)
            for value in ('', '"\\\nあ', dict(handle='u3', text='A quoted "value".'), [1, 2, 'λ']):
                request = transport._build_local_request(route, '', dict(carried=value), [])
                empty = transport._build_local_request(route, '', dict(carried=None), [])
                expected = (capacity.measure_request(route, request)['text_characters'] -
                            capacity.measure_request(route, empty)['text_characters'] + 4)
                with patch.object(capacity, 'describe_route_capacity', side_effect=AssertionError('Value serialization needs no priors.')):
                    self.assertEqual(capacity.measure_capacity_value(route, value), expected)

    def test_reference_overflow_retains_complete_inventory_lists(self):
        self.assertTrue(hasattr(parts, 'build_series_inventory'))
        packet = make_packet(1, 11)
        unit = legacy.enumerate_units(packet, 'problem_result')[0]
        unit['occurrences'] = [dict(path=['problem_evidence', 'openness_searches'], index=i)
                               for i in range(1000)]
        with patch.object(legacy, 'enumerate_units', return_value=[unit]):
            inventory = parts.build_series_inventory(self.route, packet, 'problem_result')
        owner = inventory['units'][0]
        self.assertEqual(len(owner['occurrences']), 1000)
        references = owner['descriptor']['references']['rows'][:]
        for row in inventory['units'][1:]:
            self.assertEqual(row['kind'], 'reference')
            self.assertLessEqual(capacity.measure_capacity_value(self.route, row['descriptor']),
                                 parts.UNIT_ROW_CHARACTERS)
            references.extend(row['descriptor']['references']['rows'])
        self.assertEqual([row['index'] for row in references], list(range(1000)))

    def test_late_duplicate_occurrences_append_reference_units(self):
        packet = make_packet(1, 11)
        before = parts.build_series_inventory(self.route, packet, 'problem_result')
        packet['problem_evidence']['openness_searches'].append(copy.deepcopy(packet['problem_evidence']['openness_searches'][0]))
        after = parts.build_series_inventory(self.route, packet, 'problem_result', previous=before)
        self.assertEqual(len(after['units'][0]['occurrences']), 2)
        self.assertEqual(after['units'][0]['text'], before['units'][0]['text'])
        self.assertEqual(after['units'][0]['characters'], before['units'][0]['characters'])
        extra = after['units'][len(before['units']):]
        self.assertTrue(extra)
        self.assertTrue(all(row['late'] and row['kind'] == 'reference' for row in extra))
        self.assertEqual(sum(row['descriptor']['references']['count'] for row in extra), 1)

    def test_real_read_packets_deliver_escaped_characters_once_within_plan(self):
        self.assertTrue(hasattr(parts, 'admit_packet'))
        packet = make_packet(80, 1200)
        packet['problem_evidence']['openness_searches'][0]['reason'] = '"\\\nあ' * 6000
        admitted = parts.admit_packet({}, self.artifacts, self.route, packet, 'problem_result')
        self.assertEqual(admitted['state'], 'accept')
        plan, inventory = admitted['plan'], admitted['inventory']
        cursor, chunks, sizes = None, {}, []
        level = plan['task']['read']['material_allowance']
        while True:
            turn = parts.size_read_turn(plan, level, inventory['units'], position=cursor)
            if turn is None:
                break
            material, context = parts.deliver_read_interval(self.route, inventory, turn)
            charge = capacity.measure_capacity_value(self.route, material)
            self.assertLess(abs(charge - turn['unit_characters']), parts.UNIT_ROW_CHARACTERS)
            for row in parts.read_material_texts(inventory, turn, material, context):
                chunks.setdefault(row['unit'], []).append(row['text'])
            sizes.append(turn['unit_characters'])
            cursor = turn['next']
        self.assertLessEqual(len(sizes), math.ceil(inventory['characters'] / level))
        for row in inventory['units']:
            self.assertEqual(''.join(chunks.get(row['handle'], [])), row['text'])


    def test_one_oversized_reference_row_is_text_and_keeps_its_digest(self):
        packet = make_packet(1, 11)
        unit = legacy.enumerate_units(packet, 'problem_result')[0]
        citation = dict(kind='record', record_kind='literature_search', id='long-' + 'x' * 30000, digest='a' * 64)
        unit['citations'] = [citation]
        with patch.object(legacy, 'enumerate_units', return_value=[unit]):
            admission = parts.admit_packet({}, self.artifacts, self.route, packet, 'problem_result')
        self.assertEqual(admission['state'], 'accept', admission)
        inventory, plan = admission['inventory'], admission['plan']
        reference = next(row for row in inventory['units'] if row['kind'] == 'reference')
        self.assertEqual(reference['digest'], digest(json.loads(reference['text'])))
        chunks, position = [], None
        while True:
            turn = parts.size_read_turn(plan, plan['task']['read']['material_allowance'], inventory['units'], position=position)
            if turn is None: break
            material, context = parts.deliver_read_interval(self.route, inventory, turn)
            chunks.extend(fragment['text'] for fragment in parts.read_material_texts(inventory, turn, material, context)
                          if fragment['unit'] == reference['handle'])
            position = turn['next']
        self.assertEqual(''.join(chunks), reference['text'])
        self.assertLessEqual(capacity.measure_capacity_value(self.route, reference['descriptor']), parts.UNIT_ROW_CHARACTERS)

    def test_binary_body_coverage_and_oversized_binary_admission(self):
        import base64
        for size in (200, 1000000):
            packet = make_packet(1, 11)
            data = bytes(range(256)) * (size // 256) + bytes(range(size % 256))
            artifact = self.artifacts.put(data, 'application/octet-stream')
            packet['problem_evidence']['assessment_evidence'] = [artifact]
            packet['evidence'] = [dict(artifact=artifact, encoding='base64', content=base64.b64encode(data).decode('ascii'))]
            if size > 15000:
                with self.assertRaises(ResearchError) as refused:
                    parts.admit_packet({}, self.artifacts, self.route, packet, 'problem_result')
                self.assertEqual(refused.exception.code, 'review_parts_inventory_too_large')
                continue
            admission = parts.admit_packet({}, self.artifacts, self.route, packet, 'problem_result')
            self.assertEqual(admission['state'], 'accept', admission)
            inventory, plan = admission['inventory'], admission['plan']
            fragments, position = {}, None
            while True:
                turn = parts.size_read_turn(plan, plan['task']['read']['material_allowance'], inventory['units'], position=position)
                if turn is None: break
                material, context = parts.deliver_read_interval(self.route, inventory, turn)
                for fragment in parts.read_material_texts(inventory, turn, material, context):
                    fragments.setdefault(fragment['unit'], []).append(fragment)
                position = turn['next']
            entries = list(parts._list_binary_entries(inventory, fragments))
            self.assertEqual([legacy._read_entry_bytes(entry) for entry in entries], [data])


    def test_requested_reference_row_is_delivered_even_with_no_body(self):
        packet = make_packet(1, 11)
        unit = legacy.enumerate_units(packet, 'problem_result')[0]
        unit['occurrences'] = [dict(path=['problem_evidence', 'openness_searches'], index=index) for index in range(1000)]
        with patch.object(legacy, 'enumerate_units', return_value=[unit]):
            inventory = parts.build_series_inventory(self.route, packet, 'problem_result')
        row = next(row for row in inventory['units'] if row['kind'] == 'reference')
        scopes = parts._resolve_requests(inventory, dict(unit_requests=[dict(unit=row['handle'])], source_requests=[]))
        state = parts.build_series_state([])
        state['pending_requests'] = copy.deepcopy(scopes)
        parts._advance_requested_ranges(state, {legacy.KEY: dict(kind='final')}, inventory)
        self.assertEqual(state['pending_requests'], scopes)
        deliveries = parts._deliver_requested_units(self.route, inventory, scopes, 15000)
        self.assertEqual(deliveries[0]['descriptor'], row['descriptor'])
        parts._advance_requested_ranges(state, {legacy.KEY: dict(kind='final'), 'review_parts_requests': deliveries}, inventory)
        self.assertEqual(state['pending_requests'], [])


def set_up_parts_v2_fixture(test, case):
    """Set up, inside a test of parts v3, a fixture whose own tests are of parts v2. The fixture states parts v2 alone
    in its setUp, so the order with parts v3 first is stated again after it."""
    test.addCleanup(case.doCleanups)
    case.setUp()
    selected = patch.object(legacy, 'NEW_SERIES_PROTOCOLS', (parts.PROTOCOL, legacy.PROTOCOL))
    selected.start()
    test.addCleanup(selected.stop)
    return case


class AdapterJourneyTests(unittest.TestCase):
    def setUp(self):
        from research_harness import bar_sources, review_protocol
        released = patch.object(review_protocol, 'NEW_SESSION_RULES', (bar_sources.PROTOCOL_V3,))
        released.start()
        self.addCleanup(released.stop)
        original = capacity.plan_chain_capacity
        def build_request_plan(*args, **kwargs):
            kwargs['final_pages'] = False
            return original(*args, **kwargs)
        pinned = patch.object(capacity, 'plan_chain_capacity', side_effect=build_request_plan)
        pinned.start()
        self.addCleanup(pinned.stop)
        from test_review_output_profile import build_row
        for patcher in (
            patch.object(legacy, 'NEW_SERIES_PROTOCOLS', (parts.PROTOCOL, legacy.PROTOCOL)),
            patch.object(capacity, 'read_profile_priors', return_value=[
                dict(build_row(level=None, kind=kind, thinking=1), largest_output_tokens=12)
                for kind in ('read', 'combine', 'check', 'final')])):
            patcher.start()
            self.addCleanup(patcher.stop)


class BuilderScaleTests(unittest.TestCase):
    setUp = InventoryTests.setUp
    def run_inventory(self, state_name, count, body_characters, *, use_allowances=False, logical_override=None):
        route = build_route(model='unlisted-model' if state_name == 'unmeasured' else 'claude-opus-5-5',
                            effort='max' if state_name == 'over_limit_expected' else 'xhigh',
                            output=32000 if state_name == 'unmeasured' else 128000)
        profile = capacity.read_output_profile({}, route)
        from test_review_output_profile import build_row
        if state_name == 'fits':
            profile = capacity.read_output_profile({}, route, priors=[
                dict(build_row(level=None, kind=kind, thinking=1), largest_output_tokens=12)
                for kind in ('read', 'combine', 'check', 'final')])
        elif state_name == 'over_limit_expected':
            row = copy.deepcopy(next(row for row in profile['rows'] if row['kind'] == 'reading' and row['task_level'] == 240000))
            row['kind'] = 'read'
            profile = capacity.read_output_profile({}, route, priors=[row])
        limit = capacity.describe_route_capacity(route, profile)['input_text_characters']['value']
        if body_characters is None:
            body_characters = math.ceil(30 * limit / count)
        logical = dict(protocol=protocol.PROTOCOL, role='verification', reviewer_id='reviewer', dossier_id=None,
            paper=dict(kind='verification', task_digest='a' * 64, sources=dict(work={
                'entry-' + str(index): dict(id='record-' + str(index), reason='x' * body_characters) for index in range(count)})), evidence=[])
        if logical_override is not None:
            logical = logical_override
        with patch.object(capacity, 'read_output_profile', return_value=profile):
            admission = parts.admit_packet({}, self.artifacts, route, logical, 'study_verification')
        self.assertEqual(admission['state'], 'accept', admission)
        plan, inventory = admission['plan'], admission['inventory']
        self.assertEqual(sum(row['kind'] == 'record' for row in inventory['units']), count)
        plan_ref = dict(protocol=capacity.CAPACITY_PLAN_PROTOCOL, digest=digest(plan), artifact=parts._put_value(self.artifacts, plan))
        inventory_ref = parts._put_value(self.artifacts, inventory)
        logical_ref = parts._put_value(self.artifacts, logical)
        inventory_digest, logical_digest = digest(inventory), digest(logical)
        series_state = parts.build_series_state([])
        chunks, references, counts = {}, [], dict(read=0, combine=0, condense=0, check=0, final=0)
        largest, request_count = 0, 0
        from research_harness.evaluation import Evaluation
        turn_records = dict(review_route=dict(route=route))
        evaluated_artifacts = Evaluation.of(turn_records, self.artifacts)
        observations_by_kind = {kind: [] for kind in legacy.KINDS}
        usage_rows = []
        while True:
            limits = {kind: capacity.derive_plan_task_limits(plan, kind, observations_by_kind[kind]) for kind in legacy.KINDS}
            binding = dict(adapter='study_verification', series_assignment_id='scale', series_key='a' * 64,
                plan_digest=plan_ref['digest'], inventory=inventory_ref, inventory_digest=inventory_digest,
                logical_packet=logical_ref, logical_packet_digest=logical_digest,
                state=parts._put_value(self.artifacts, series_state), state_digest=digest(series_state),
                _targets=admission['targets'])
            packet = parts.plan_series_turn(route, self.artifacts, logical, inventory, plan, series_state,
                                           binding=binding, limits_by_kind=limits)
            kind = packet[legacy.KEY]['kind']
            self.assertLessEqual(capacity.measure_capacity_value(route, packet[legacy.KEY]), parts.PROTOCOL_FRAME_CHARACTERS)
            counts[kind] += 1
            if packet[legacy.KEY].get('mode') == 'condense':
                counts['condense'] += 1
            prompt = legacy.build_turn_prompt('verification', {}, packet[legacy.KEY])
            request = protocol.transport.request_body(route, prompt['text'], packet, [], order=())
            measured = capacity.measure_request(route, request)['text_characters']
            largest = max(largest, measured)
            self.assertLessEqual(measured, limits[kind]['request_bound']['text_characters'])
            request_count += 1
            self.assertLess(request_count, 10000)
            if kind == 'final':
                break
            if kind == 'read':
                interval = parts._read_interval(packet)
                material = packet[parts.MATERIAL_KEY]
                charge = capacity.measure_capacity_value(route, material)
                self.assertLess(abs(charge - interval['unit_characters']), parts.UNIT_ROW_CHARACTERS)
                for fragment in parts.read_material_texts(inventory, interval, material, packet[parts.CONTEXT_KEY]):
                    chunks.setdefault(fragment['unit'], []).append(fragment['text'])
                references.extend(row for value in material if isinstance(value, dict)
                                  for row in value.get('references', {}).get('rows', []))
            output = make_turn_output(packet)
            if use_allowances and kind == 'read':
                for card in output['cards']:
                    target = card['group']['characters']
                    card['summary'] = 'x'
                    room = target - capacity.measure_capacity_value(route, card)
                    self.assertGreaterEqual(room, 0)
                    card['summary'] += 'x' * room
                    self.assertEqual(capacity.measure_capacity_value(route, card), target)
            assignment = dict(route_id='route', capacity_plan=plan_ref)
            delta = parts.validate_planned_output(packet, output, inventory, plan, series_state, route,
                                                 artifacts=evaluated_artifacts, assignment=assignment)
            observation = dict(packet=packet, output=output, delta=delta, inventory=inventory,
                receipt=dict(turn=request_count, assignment_id='scale-' + str(request_count),
                             attempt_id='attempt-' + str(request_count), output_digest=digest(output)))
            parts.advance_series_state(series_state, observation)
            usage = dict(output_tokens=plan['limits']['output_tokens']['value'] // 2,
                         material_allowance=limits[kind]['material_allowance'])
            observations_by_kind[kind].append(usage)
            usage_rows.append(dict(kind=kind, turn=request_count, **usage))
        recorded_usage = parts._read_value(self.artifacts, parts._put_value(self.artifacts, usage_rows))
        self.assertTrue(all(35 <= row['output_tokens'] * 100 / plan['limits']['output_tokens']['value'] <= 75
                            for row in recorded_usage))
        self.assertLessEqual(counts['read'], math.ceil(inventory['characters'] / plan['task']['read']['material_allowance']))
        for row in inventory['units']:
            self.assertGreaterEqual(row['characters'], len(row['text']) + 64)
            self.assertEqual(''.join(chunks.get(row['handle'], [])), row['text'])
        expected_references = sum(row['descriptor']['references']['count'] for row in inventory['units']
                                  if row['kind'] != 'reference')
        self.assertEqual(len(references), expected_references)
        items = {row['handle']: json.loads(row['text'][:row['components'][0]['end']])
                 for row in inventory['units'] if row['required'] and row['kind'] != 'reference'}
        rebuilt = list(legacy._rebuild_occurrences(items, inventory))
        self.assertEqual(len(rebuilt), sum(len(row['occurrences']) for row in inventory['units']))
        frame_occurrences = {digest(occurrence) for row in inventory['units'] if row['kind'] == 'frame'
                             for occurrence in row['occurrences']}
        for occurrence, item in rebuilt:
            original = inventory['frame_source'] if digest(occurrence) in frame_occurrences else logical
            self.assertEqual(digest(item), digest(legacy._find_collection(original, occurrence['path'])[legacy._find_address(occurrence)]))
        result = dict(state=state_name, units=count, body=body_characters,
                      delivery_characters=inventory['characters'], row_bound=parts.UNIT_ROW_CHARACTERS,
                      read_level=plan['task']['read']['material_allowance'],
                      final_level=plan['task']['final']['material_allowance'], largest_request=largest, turns=counts)
        print('parts-v3 builder scale ' + json.dumps(result, sort_keys=True), flush=True)
        return result


def build_native_acceptance_case(test, module_name):
    """Build the acceptance fixture of the math harness at the output limit.

    The fixture imports modules from the harness tree. Each of them, and each attribute that its import sets on a
    package that was already loaded, is restored when the test ends, and the last cleanup checks that.
    """
    import importlib.util
    import sys
    import tests as package
    harness = Path(__file__).resolve().parents[1] / 'skills/math-solver/harness'
    missing = object()
    original_modules = dict(sys.modules)
    original_packages = {name: dict(vars(module)) for name, module in original_modules.items()
                         if module is not None and hasattr(module, '__path__')}
    restored_attributes = []

    def list_temporary_imports():
        return [name for name, module in list(sys.modules.items())
                if module is not original_modules.get(name)
                and getattr(module, '__file__', None)
                and Path(module.__file__).is_relative_to(harness)]

    def assert_imports_restored():
        test.assertEqual(list_temporary_imports(), [])
        for name, attribute in restored_attributes:
            test.assertIs(vars(original_modules[name]).get(attribute, missing),
                          original_packages[name].get(attribute, missing))

    def restore_imports():
        for name in list_temporary_imports():
            original = original_modules.get(name, missing)
            if original is missing:
                sys.modules.pop(name)
            else:
                sys.modules[name] = original
            parent, _, attribute = name.rpartition('.')
            if parent in original_packages:
                attributes = vars(original_modules[parent])
                before = original_packages[parent].get(attribute, missing)
                if before is missing:
                    attributes.pop(attribute, None)
                else:
                    attributes[attribute] = before
                restored_attributes.append((parent, attribute))

    test.addCleanup(assert_imports_restored)
    test.addCleanup(restore_imports)
    sys.path.insert(0, str(harness))
    original_paths = package.__path__
    package.__path__ = list(original_paths) + [str(harness / 'tests')]
    test.addCleanup(lambda: sys.path.remove(str(harness)))
    test.addCleanup(setattr, package, '__path__', original_paths)
    spec = importlib.util.spec_from_file_location(module_name, harness / 'tests/test_review_parts_native.py')
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    case = module.NativePartsAcceptanceTests()
    test.addCleanup(case.doCleanups)
    case.setUp()
    import tests.openness_chain_support as support
    original_route = support.record_codex_route
    with patch.object(support, 'record_codex_route',
                      side_effect=lambda fixture: original_route(fixture, output_tokens=128000)):
        case.build_native_fixture()
    return case


def make_turn_output(packet):
    header = packet[legacy.KEY]
    if header['kind'] == 'read':
        return dict(kind='read', turn=header['turn'], cards=[
            dict(group=copy.deepcopy(group), summary='The delivered evidence was reviewed.',
                 bearing=[], statements=[], depends_on='', questions='')
            for group in packet[parts.GROUPS_KEY]], unborne=[
                dict(target=row['id'], reason='No material bearing.') for row in header['targets']])
    if header['kind'] == 'combine' and header.get('mode') == 'condense':
        return dict(block=header['block']['handle'], summary='The entries retain their evidence.',
                    refs=[next(iter(packet[legacy.STATE_KEY]['cards']))['group']['handle']] if 'group' in packet[legacy.STATE_KEY]['cards'][0] else [packet[legacy.STATE_KEY]['cards'][0].get('id', packet[legacy.STATE_KEY]['cards'][0].get('block'))])
    if header['kind'] == 'combine':
        return dict(kind='combine', turn=header['turn'], combinations=[], rest='No interactions require a check.')
    return dict(kind='check', turn=header['turn'], findings=[])


class RecordedSeriesTests(PartsResultCase):
    output_tokens = 128000

    def setUp(self):
        from research_harness import bar_sources, review_protocol
        released = patch.object(review_protocol, 'NEW_SESSION_RULES', (bar_sources.PROTOCOL_V3,))
        released.start()
        self.addCleanup(released.stop)
        super().setUp()
        # Keep these existing journeys on the stored request-plan shape. The
        # page module exercises prospective admission with final_pages=True.
        original = capacity.plan_chain_capacity
        def build_request_plan(*args, **kwargs):
            kwargs['final_pages'] = False
            return original(*args, **kwargs)
        pinned = patch.object(capacity, 'plan_chain_capacity', side_effect=build_request_plan)
        pinned.start()
        self.addCleanup(pinned.stop)
        patcher = patch.object(legacy, 'NEW_SERIES_PROTOCOLS', (parts.PROTOCOL, legacy.PROTOCOL), create=True)
        patcher.start()
        self.addCleanup(patcher.stop)

    def output(self, assignment):
        return make_turn_output(self.packet(assignment))

    def record_final(self, assignment, output=None):
        from research_harness import research_decisions
        output = output or self.final_output()
        self.invoke(assignment, output)
        _, output = protocol.read_assignment_output(self.case.read_records(), self.case.artifacts, assignment['id'])
        verified = legacy.verify_series(self.case.read_records(), self.case.artifacts, assignment['id'])
        self.assertTrue(verified['complete'], verified['issues'])
        return self.case.mutate(research_decisions.record_value_review,
            dict(output, id='review-' + assignment['id'], dossier_id=None, assignment_id=assignment['id']))['result']

    def start_grouped_series(self):
        from test_review_output_profile import build_row
        profile = patch.object(capacity, 'read_profile_priors', return_value=[
            dict(build_row(level=None, kind=kind, thinking=1), largest_output_tokens=12)
            for kind in ('single', 'read', 'combine', 'check', 'final')])
        profile.start()
        self.addCleanup(profile.stop)
        self.oversized(count=3, characters=220000, limit=1300000)
        first = self.assign()
        self.assertGreater(len(self.packet(first)[parts.GROUPS_KEY]), 1)
        return first


    def append_search(self, identifier, characters, prefix=''):
        search = dict(id=identifier, queries=['bounded sequence'], reason=prefix + 'x' * characters)
        self.case.put('literature_search', identifier, search)
        self.case.expected['openness_searches'].append(dict(search=search, sources=[]))


    def cap_attempt(self, assignment, identifier):
        from codex_route_fixtures import build_codex_response
        from research_harness import review_transport as transport
        def at_limit(route, request, credential):
            response = build_codex_response(route, request, {})
            response['usage']['output_tokens'] = route['configuration']['max_output_tokens']
            response['status'] = 'incomplete'
            response['incomplete_details'] = dict(reason='max_output_tokens')
            return response
        with patch.object(transport, 'send_request', side_effect=at_limit):
            protocol.invoke_assignment(self.case.store, dict(id=identifier, assignment_id=assignment['id']),
                credential='test', expected_revision=self.case.store.revision, request_id=identifier)


class PlanProtocolTests(unittest.TestCase):
    setUp = InventoryTests.setUp
    def test_default_late_example_rebuilds_paid_and_unfunded_card_counters(self):
        from test_review_parts_v3_budget import LateCardRegressionTests
        fixture = LateCardRegressionTests()
        plan, turns, _, _ = fixture.run_appended_units(7500, [15000] * 40)
        state = parts.build_series_state([])
        for number, turn in enumerate(turns, 1):
            packet = {legacy.KEY: dict(protocol=parts.PROTOCOL, kind='read', turn=number,
                        delivery_projection=True, interval={key: value for key, value in turn.items() if key != 'cards'}),
                      parts.GROUPS_KEY: turn['cards']}
            cards = [dict(id=group['handle'], group=group, output={}, statements=[], unverified_statements=0)
                     for group in turn['cards']]
            parts.advance_series_state(state, dict(packet=packet, delta=dict(cards=cards), inventory={}, output={},
                receipt=dict(turn=number)))
        self.assertEqual((state['late_unit_reserve'], state['late_characters_beyond_reserve']), (10240, 79200))
        self.assertEqual(state['cursor']['card_budget'], 180)
        self.assertEqual(state['cursor']['card_reserve'], 2200)

    def test_final_needs_pages_is_admitted_with_the_page_allocation(self):
        from research_harness import review_parts_roles as roles
        packet = make_packet(3, 100000)
        adapter = roles.get_adapter('problem_result')
        with patch.object(roles, 'get_adapter', return_value=dict(adapter,
                targets=lambda packet: [dict(id='target-' + str(index)) for index in range(40)])):
            admission = parts.admit_packet({}, self.artifacts, build_route(output=32000), packet, 'problem_result')
        self.assertEqual(admission['state'], 'accept')
        self.assertEqual(admission['plan']['allocation']['final_form'], 'pages')
        self.assertLess(admission['plan']['task']['final']['target_allowance'], 40)

    def test_turn_header_two_and_two_hundred_only_grow_with_counters(self):
        packet = make_packet(2, 100000)
        admission = parts.admit_packet({}, self.artifacts, self.route, packet, 'problem_result')
        self.assertEqual(admission['state'], 'accept', admission)
        plan, inventory = admission['plan'], admission['inventory']
        binding = dict(adapter='problem_result', series_assignment_id='series', series_key='a' * 64,
            plan_digest=digest(plan), inventory=parts._put_value(self.artifacts, inventory), inventory_digest=digest(inventory),
            logical_packet=parts._put_value(self.artifacts, packet), logical_packet_digest=digest(packet),
            state=parts._put_value(self.artifacts, {}), state_digest='b' * 64, _targets=admission['targets'])
        limits = {kind: capacity.derive_plan_task_limits(plan, kind) for kind in legacy.KINDS}
        headers = []
        for count in (1, 199):
            state = parts.build_series_state([])
            state['turns'] = [dict(kind='read', turn=index) for index in range(count)]
            planned = parts.plan_series_turn(self.route, self.artifacts, packet, inventory, plan, state,
                                            binding=binding, limits_by_kind=limits)
            headers.append(planned[legacy.KEY])
        for header in headers:
            header.pop('turn')
            header.pop('counts')
        self.assertEqual(len(legacy.render_json(headers[0])), len(legacy.render_json(headers[1])))
        self.assertLess(capacity.measure_capacity_value(self.route, headers[1]), parts.PROTOCOL_FRAME_CHARACTERS)

    def test_three_thousand_units_share_one_complete_group_card(self):
        from research_harness import review_parts_roles as roles
        from test_review_output_profile import build_row
        packet = make_packet(0)
        adapter = roles.get_adapter('problem_result')
        sources = [dict(item=index, occurrences=[], bodies=[]) for index in range(3000)]
        with patch.object(roles, 'get_adapter', return_value=dict(adapter, enumerate_record_units=lambda packet: sources, citations=lambda unit: [])), \
                patch.object(capacity, 'read_profile_priors', return_value=[
                    dict(build_row(level=None, kind=kind, thinking=109360 if kind == 'read' else 1), largest_output_tokens=12)
                    for kind in legacy.KINDS]):
            admission = parts.admit_packet({}, self.artifacts, self.route, packet, 'problem_result')
        self.assertEqual(admission['state'], 'accept', admission)
        plan, inventory = admission['plan'], admission['inventory']
        turn = parts.size_read_turn(plan, plan['task']['read']['material_allowance'], inventory['units'])
        self.assertEqual(turn['cards'][0]['unit_count'], 3000)
        self.assertEqual(len(turn['cards']), 1)
        binding = dict(adapter='problem_result', series_assignment_id='group', series_key='a' * 64,
            plan_digest=digest(plan), inventory=parts._put_value(self.artifacts, inventory), inventory_digest=digest(inventory),
            logical_packet=parts._put_value(self.artifacts, packet), logical_packet_digest=digest(packet),
            state=parts._put_value(self.artifacts, parts.build_series_state([])), state_digest=digest(parts.build_series_state([])),
            _targets=admission['targets'])
        planned = parts.plan_series_turn(self.route, self.artifacts, packet, inventory, plan, parts.build_series_state([]),
            binding=binding, limits_by_kind={kind: capacity.derive_plan_task_limits(plan, kind) for kind in legacy.KINDS})
        output = make_turn_output(planned)
        output['cards'][0]['statements'] = [dict(unit='u' + str(index + 1), text=str(index), why='This exact value was delivered.')
                                            for index in (0, 100, 2999)]
        assignment = dict(route_id='route', capacity_plan=dict(protocol=capacity.CAPACITY_PLAN_PROTOCOL,
            artifact=parts._put_value(self.artifacts, plan), digest=digest(plan)))
        delta = parts.validate_turn_output(dict(review_route=dict(route=self.route)), self.artifacts, assignment, planned, output)
        self.assertEqual(len(delta['cards'][0]['statements']), 3)
        oversized = copy.deepcopy(output)
        oversized['cards'][0]['summary'] = 'x' * 12000
        with self.assertRaises(ResearchError) as refused:
            parts.validate_turn_output(dict(review_route=dict(route=self.route)), self.artifacts, assignment, planned, oversized)
        self.assertEqual(refused.exception.message, parts.READ_ANSWER_LIMIT_MESSAGE)
        oversized = copy.deepcopy(output)
        card = oversized['cards'][0]
        card['summary'] = 'x'
        room = planned[legacy.KEY]['capacity']['answer_bound'] - capacity.measure_capacity_value(self.route, card)
        card['summary'] += 'x' * room
        self.assertEqual(capacity.measure_capacity_value(self.route, card), planned[legacy.KEY]['capacity']['answer_bound'])
        with self.assertRaises(ResearchError) as refused:
            parts.validate_turn_output(dict(review_route=dict(route=self.route)), self.artifacts, assignment, planned, oversized)
        self.assertEqual(refused.exception.message, parts.READ_ANSWER_LIMIT_MESSAGE)
        oversized = copy.deepcopy(output)
        oversized['unborne'][0]['reason'] = 'x' * 401
        with self.assertRaises(ResearchError):
            parts.validate_turn_output(dict(review_route=dict(route=self.route)), self.artifacts, assignment, planned, oversized)
        output['cards'].append(copy.deepcopy(output['cards'][0]))
        with self.assertRaises(ResearchError):
            parts.validate_turn_output(dict(review_route=dict(route=self.route)), self.artifacts, assignment, planned, output)


if __name__ == '__main__':
    unittest.main()
