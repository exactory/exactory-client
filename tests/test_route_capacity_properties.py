"""The shipped parts planner stays bounded as text grows; gaps remain explicit."""
from __future__ import annotations

import copy
import json
import unittest
from unittest.mock import patch

from ci import capacity_guard
from research_harness import review_parts as parts
from research_harness.errors import ResearchError
import review_parts_fixtures as fixtures
import reading_capacity_fixtures as reading_fixtures
from research_harness import openness_reading as reading, openness_reading_v7 as v7
from research_harness import review_route_capacity as capacity, review_transport
from research_harness.evidence import digest

PARTS_END_MESSAGE = 'A finite text did not finish its declared parts.'
# K6 for the series of the parts protocol v3 and the sessions under the rules v4. A series delivers every unit by
# the offsets of its intervals (decision 31), reference rows included (C11); a session delivers every unit by the
# offsets of its parts. No unit kind of either inventory is delivered whole.
SERIES_DELIVERY_RULES = {kind: dict(delivery='segments') for kind in ('record', 'frame', 'reference', 'source')}
SESSION_DELIVERY_RULES = {kind: dict(delivery='segments')
                          for kind in ('source', 'abstract', 'fulltext', 'artifact', 'history', 'frame')}


def read_unit_kinds(functions, writers):
    """Read the unit kinds that inventory functions write, from their source.

    writers maps the name of a function that writes a unit to the position of its kind argument. A kind is a
    string constant or a conditional of constants, given to such a writer, as the default of its kind parameter,
    as a loop constant that the writer receives, or as the member kind of a mapping. The kinds of the components of
    a unit (components=[...]) are no unit kinds.
    """
    import ast
    import inspect
    import textwrap
    def read_strings(node):
        if isinstance(node, ast.Constant) and isinstance(node.value, str):
            return {node.value}
        if isinstance(node, ast.IfExp):
            return read_strings(node.body) | read_strings(node.orelse)
        return set()
    kinds = set()
    for function in functions:
        tree = ast.parse(textwrap.dedent(inspect.getsource(function)))
        loops = {}
        for node in ast.walk(tree):
            if isinstance(node, ast.For) and isinstance(node.target, ast.Tuple) and isinstance(node.iter, ast.Tuple):
                for row in node.iter.elts:
                    if isinstance(row, ast.Tuple) and isinstance(node.target.elts[0], ast.Name):
                        loops.setdefault(node.target.elts[0].id, set()).update(read_strings(row.elts[0]))
            if isinstance(node, ast.FunctionDef) and node.name in writers:
                names = [argument.arg for argument in node.args.args]
                defaults = dict(zip(names[len(names) - len(node.args.defaults):], node.args.defaults))
                kinds.update(read_strings(defaults.get('kind', ast.Constant(value=None))))
        components = [node.value for node in ast.walk(tree) if isinstance(node, ast.keyword) and node.arg == 'components']
        components += [node.value for node in ast.walk(tree) if isinstance(node, ast.Assign)
                       and any(isinstance(target, ast.Name) and target.id == 'components' for target in node.targets)]
        components += [node for node in ast.walk(tree) if isinstance(node, ast.Call)
                       and isinstance(node.func, ast.Attribute) and node.func.attr == 'append'
                       and isinstance(node.func.value, ast.Name) and node.func.value.id == 'components']
        skipped = {id(child) for value in components for child in ast.walk(value)}
        for node in ast.walk(tree):
            if id(node) in skipped or not isinstance(node, ast.Call):
                continue
            name = node.func.id if isinstance(node.func, ast.Name) else getattr(node.func, 'attr', None)
            if name in writers:
                position = writers[name]
                argument = node.args[position] if len(node.args) > position else next(
                    (item.value for item in node.keywords if item.arg == 'kind'), None)
                if isinstance(argument, ast.Name):
                    kinds.update(loops.get(argument.id, set()))
                elif argument is not None:
                    kinds.update(read_strings(argument))
            elif name == 'dict':
                kinds.update(value for item in node.keywords if item.arg == 'kind' for value in read_strings(item.value))
    return kinds


def read_series_unit_kinds():
    from research_harness import review_parts_v3
    return read_unit_kinds((review_parts_v3.build_series_inventory, review_parts_v3._describe_inventory_unit,
                            review_parts_v3._describe_reference_units), {'_describe_inventory_unit': 2})


def read_session_unit_kinds():
    from research_harness import review_session_v4
    return read_unit_kinds((review_session_v4.build_session_inventory, review_session_v4.check_v4_admission),
                           {'append_unit': 0})


def read_required_stops(matrix, identifier):
    """Return the codes of the required stops of a closure entry that have tests."""
    entry = next(row for row in matrix['entries'] if row['id'] == identifier)
    return {stop['code'] for stop in entry['required_stops'] if stop['tests']}


class CapacityPropertyTests(unittest.TestCase):
    def test_text_sizes_to_thirty_route_limits_have_finite_fitting_turns(self):
        room = 80000
        limit = fixtures.measure_input_limit(room)
        # This drives the parts protocol v2, whose ends stay the required stops of A6 after parts v3 constructs A6,
        # Q2 and Q17 (capacity-guard-3).
        stops = read_required_stops(capacity_guard.read_matrix(), 'A6')
        for numerator in (9, 10, 11, 30, 300):
            with self.subTest(tenths=numerator):
                packet = fixtures.make_packet(count=1, characters=limit * numerator // 10)
                observations = []
                for number in range(500):
                    try:
                        turn = fixtures.plan(packet, observations, room=room)
                    except ResearchError as error:
                        self.assertIn(error.code, ('review_parts_final_too_large', 'review_parts_inventory_too_large'))
                        self.assertIn(error.code, stops)
                        break
                    clean = {key: value for key, value in turn.items() if key != '_test_inventory'}
                    self.assertLessEqual(fixtures.measure_packet(clean), limit)
                    if parts.find_kind(turn) == 'final':
                        break
                    observations.append(fixtures.observe(turn, output_tokens=1000))
                else:
                    self.fail(PARTS_END_MESSAGE)
                if observations and parts.find_kind(turn) == 'final':
                    inventory = turn['_test_inventory']
                    self.assertTrue(parts.covers_items([row['packet'] for row in observations],
                        packet['problem_evidence'], 'openness_searches', inventory))
                    self.assertEqual(parts.build_inventory(packet, 'problem_result', inventory), inventory)

    def test_ten_thousand_units_end_at_the_declared_inventory_boundary(self):
        packet = fixtures.make_packet(count=10000, characters=200)
        before = copy.deepcopy(packet)
        with self.assertRaises(ResearchError) as caught:
            fixtures.plan(packet, room=80000)
        self.assertIn(caught.exception.code, ('review_parts_frame_too_large',
            'review_parts_inventory_too_large', 'review_parts_final_too_large'))
        self.assertIn(caught.exception.code, read_required_stops(capacity_guard.read_matrix(), 'A6'))
        self.assertEqual(packet, before)


class ReadingCapacityPropertyTests(unittest.TestCase):
    def setUp(self):
        self.assertIn('capacity-guard-2', capacity_guard.read_matrix()['installed_units'])

    def drive_inventory(self, route, built, native=None, shape_name=None):
        artifacts = self.artifacts
        native = native or reading_fixtures.build_native()
        logical = dict(protocol='exactory-independent-review-v1', role='native_math', dossier_id=None,
                       reviewer_id=native['reviewer'], native=native)
        with patch.object(v7, 'build_inventory', return_value=built):
            admission = v7.check_v7_admission({}, artifacts, route, native)
        if admission['state'] == 'stop':
            if admission.get('code') == v7.VISUAL_TEXT_ROUTE_CODE:
                self.assertEqual(route['adapter'], 'codex_cli_visual_v1')
                self.assertEqual(admission['reason'], 'text_route_required')
                following = reading_fixtures.execute_visual_text_answer(self, route, admission['details'], built=built)
                self.assertEqual(following['capacity_plan_kind'], 'reading')
                return admission
            self.assertIn(admission['reason'], ('below_floor', 'final_needs_pages'))
            if admission['reason'] == 'final_needs_pages':
                declared = capacity_guard.read_matrix()['reading_property_ends']
                self.assertIn(shape_name, declared, 'A final-pages stop must name its explicit gap.')
                self.assertEqual(declared[shape_name]['closing_unit'], 'final-pages')
            return admission
        packet, chain = v7.prepare_first_assignment({}, artifacts, dict(id='property-chain'), route,
                                                   logical, [], admission=admission)
        plan = capacity.read_chain_capacity_plan(artifacts, chain)
        inventory = json.loads(artifacts.read(chain['inventory']))
        state = json.loads(artifacts.read(chain['state']))
        state['carried_readings'] = [row['handle'] for row in inventory['units']
                                    if row['kind'] == 'carried_reading']
        turns = []
        # Each successful reading removes at least one character. This is a
        # termination bound derived from the fixture, not a fixed turn ceiling.
        maximum = sum(row['characters'] for row in inventory['material']) + len(inventory['material']) + 2
        delivered = {}
        for number in range(1, maximum):
            state['carried_readings'] = [row['handle'] for row in inventory['units']
                                        if row['kind'] == 'carried_reading']
            kind = 'reading' if v7._find_remaining_ranges(inventory, state) else 'final'
            limits = capacity.derive_plan_task_limits(plan, kind)
            packet = v7.build_turn_packet(artifacts, route, logical, 'property-chain', number,
                                         inventory, state, plan, limits, kind)
            reading_fixtures.assert_turn_fits(self, route, packet, plan, kind)
            if kind == 'final':
                for body in inventory['material']:
                    self.assertEqual(delivered[body['handle']], body['characters'])
                self.assertEqual(state['inventory_digest'], digest(inventory))
                return dict(state='final', turns=number, plan=plan, packet=packet)
            self.assertEqual(packet['reading_turn']['capacity']['material_allowance'], limits['material_allowance'])
            now = packet['reading_turn']['plan']['now']
            self.assertTrue(now, 'An admitted finite inventory must make progress.')
            self.assertLessEqual(capacity.measure_capacity_value(route, now) +
                capacity.measure_capacity_value(route, packet['evidence']), limits['material_allowance'])
            for row in now:
                self.assertGreater(row['end'], row['start'])
                self.assertEqual(row['start'], delivered.get(row['handle'], 0))
                delivered[row['handle']] = row['end']
            output = reading_fixtures.build_reading_answer(packet)
            v7.validate_turn_output(packet, output)
            projected = v7.project_own_turn(artifacts, route, packet, output,
                'turn-%d' % number, 'attempt-%d' % number, state=state, inventory=inventory)
            turns.append(projected)
            state = v7.build_chain_state(inventory, turns, route=route, plan=plan)['state']
        self.fail('An admitted finite inventory did not finish.')

    def test_v7_every_adapter_and_profile_class_delivers_scaled_bodies(self):
        from test_review_output_profile import build_row
        adapters = (review_transport.ADAPTER,) + tuple(review_transport.LOCAL_ADAPTERS)
        for adapter in adapters:
            for category in ('fits', 'over_limit_expected', 'unlisted'):
                route = reading_fixtures.build_reading_route(adapter, category)
                priors = ([build_row(level=None, count=8, thinking=1000),
                           build_row(kind='final', level=None, count=8, thinking=1000)]
                          if category == 'fits' else
                          [build_row(level=None, count=8, over=1, thinking=1000),
                           build_row(kind='final', level=None, count=8, over=1, thinking=1000)]
                          if category == 'over_limit_expected' else [])
                with patch.object(capacity, 'read_profile_priors', return_value=priors):
                    self.artifacts = reading_fixtures.MemoryArtifacts()
                    room = capacity.describe_route_capacity(route)['input_text_characters']['value']
                    for numerator in (9, 10, 11, 30, 300):
                        with self.subTest(adapter=adapter, category=category, tenths=numerator):
                            built = reading_fixtures.build_shape_inventory(self.artifacts,
                                characters=max(200, room * numerator // 10))
                            result = self.drive_inventory(route, built)
                            print('READING_PROPERTY_END ' + json.dumps(dict(adapter=adapter, category=category,
                                tenths=numerator, end=result['state'], reason=result.get('reason'),
                                turns=result.get('turns'))), flush=True)
                            self.assertIn(result['state'], ('stop', 'final'))
                            if category == 'fits' and result['state'] == 'final':
                                self.assertEqual(result['plan']['task']['reading']['state'], 'fits')
                            if category == 'over_limit_expected' and result['state'] == 'final':
                                self.assertEqual(result['plan']['task']['reading']['state'], 'over_limit_expected')

    def test_v7_ten_thousand_units_and_non_ascii_have_declared_ends(self):
        route = reading_fixtures.build_reading_route('codex_cli_v1', 'over_limit_expected')
        for count, characters, non_ascii in ((10000, 200, False), (1, 200000, True)):
            with self.subTest(count=count, non_ascii=non_ascii):
                self.artifacts = reading_fixtures.MemoryArtifacts()
                built = reading_fixtures.build_shape_inventory(self.artifacts, count=count,
                    characters=characters, non_ascii=non_ascii)
                result = self.drive_inventory(route, built)
                if non_ascii:
                    self.assertIn(result['state'], ('final', 'stop'))
                    if result['state'] == 'stop':
                        self.assertEqual(result['code'], 'review_route_capacity_below_floor')
                else:
                    self.assertEqual(result['state'], 'final')

    def test_k6_each_source_inventory_kind_delivers_three_material_allowances(self):
        kinds, records = reading_fixtures.read_inventory_kinds()
        self.assertEqual(kinds - set(reading_fixtures.DELIVERY_RULES), set())
        self.assertEqual(records - set(reading_fixtures.RECORD_DELIVERY_RULES), set())
        self.assertTrue({'carried_reading', 'target_page'} <= kinds)
        self.assertEqual(reading_fixtures.DELIVERY_RULES['list_page']['largest_size'],
                         max(capacity.describe_material_levels('reading')))
        self.assertEqual(reading_fixtures.DELIVERY_RULES['list_page']['largest_serialized_row'], v7.LIST_ROW_CHARACTERS)
        route = reading_fixtures.build_reading_route('codex_cli_v1', 'over_limit_expected')
        self.artifacts = reading_fixtures.MemoryArtifacts()
        initial = self.drive_inventory(route, reading_fixtures.build_shape_inventory(self.artifacts))
        allowance = initial['plan']['task']['reading']['material_allowance']
        for kind, record_kind in ([(kind, None) for kind in sorted(kinds - {'list_page', 'record'})]
                                 + [('record', name) for name in sorted(records)]):
            with self.subTest(kind=kind, record_kind=record_kind):
                self.artifacts = reading_fixtures.MemoryArtifacts()
                built = reading_fixtures.build_shape_inventory(self.artifacts, kind=kind,
                    record_kind=record_kind, characters=allowance * 3)
                result = self.drive_inventory(route, built)
                self.assertEqual(result['state'], 'final')
                self.assertGreater(result['turns'], 3)

    def test_k6_an_unexecuted_new_kind_requires_its_own_delivery_rule(self):
        kinds, records = reading_fixtures.read_inventory_kinds(dict(
            future='def build():\n    return dict(kind="new_unit", record_kind="new_record")\n'))
        self.assertEqual(kinds - set(reading_fixtures.DELIVERY_RULES), {'new_unit'})
        self.assertEqual(records - set(reading_fixtures.RECORD_DELIVERY_RULES), {'new_record'})

    def test_k6_list_pages_split_three_material_allowances_in_fixed_bounded_rows(self):
        route = reading_fixtures.build_reading_route('codex_cli_v1', 'over_limit_expected')
        allowance = 15000
        handles = ['t%d' % number for number in range(1000)]
        plan = dict(targets=dict(handles=handles))
        state = dict(allowances=dict(targets=[dict(handle=handle, characters=30000, used=0)
            for handle in handles]), list_pages={})
        self.assertGreater(capacity.measure_capacity_value(route, state['allowances']['targets']), 3 * allowance)
        after, seen = None, []
        for number in range(len(handles)):
            page = v7.build_list_page('allowances', after, plan, state, route, allowance)
            self.assertLessEqual(capacity.measure_capacity_value(route, page), allowance)
            self.assertTrue(page['rows'])
            for row in page['rows']:
                self.assertLessEqual(capacity.measure_capacity_value(route, row), 2000)
            seen.extend(row['id'] for row in page['rows'])
            state['list_pages']['allowances'] = dict(next=page['next'], ended=page['next'] is None)
            if page['next'] is None:
                break
            self.assertNotEqual(page['next'], after)
            after = page['next']
        else:
            self.fail('A finite list did not finish its bounded pages.')
        self.assertEqual(seen, handles)

    def test_two_thousand_gaps_remain_an_explicit_final_pages_gap(self):
        from research_harness import openness_reading_v7
        released = patch.object(openness_reading_v7, 'V7_FINAL_FORMS', ('request',))
        released.start()
        self.addCleanup(released.stop)
        self.artifacts = reading_fixtures.MemoryArtifacts()
        native = reading_fixtures.build_native()
        native['scientific_context']['minimum_gaps'] = [dict(formulation=
            native['scientific_context']['openness_minimum']['statement'], text='Gap %d' % number)
            for number in range(2000)]
        result = self.drive_inventory(reading_fixtures.build_reading_route('codex_cli_v1', 'over_limit_expected'),
            reading_fixtures.build_shape_inventory(self.artifacts), native, shape_name='gaps_2000')
        self.assertEqual(result['state'], 'stop')
        row = capacity_guard.read_matrix()['reading_property_ends']['gaps_2000']
        self.assertEqual((row['entry'], row['closing_unit']), ('Q8', 'final-pages'))


class Stage3PropertyCoverageTests(unittest.TestCase):
    def test_every_family_subject_and_property_is_driven_or_a_named_gap(self):
        from research_harness import bar_sources, review_parts_roles
        matrix = capacity_guard.read_matrix()
        self.assertEqual(capacity_guard.inspect_property_coverage(matrix), [])
        families = matrix['property_coverage']['families']
        self.assertEqual(set(families), {'session-v4', 'parts-v3', 'math-v2', 'v7-pages'})
        self.assertEqual(capacity_guard.read_family_subjects(families['session-v4']), bar_sources.ROLES)
        self.assertEqual(capacity_guard.read_family_subjects(families['parts-v3']), tuple(review_parts_roles.ADAPTERS))
        tests = capacity_guard.collect_evidence_tests(matrix)
        self.assertTrue(all(test in tests for row in matrix['property_coverage']['rows'] for test in row['tests']))
        # A new adapter, a removed gap and a gap that a row also covers each fail.
        with patch.dict(review_parts_roles.ADAPTERS, new_adapter=review_parts_roles.ADAPTERS['problem_result']):
            self.assertEqual(capacity_guard.inspect_property_coverage(matrix), [capacity_guard.PROPERTY_COVERAGE_MESSAGE])
        removed = copy.deepcopy(matrix)
        removed['property_coverage']['gaps'].pop()
        self.assertEqual(capacity_guard.inspect_property_coverage(removed), [capacity_guard.PROPERTY_COVERAGE_MESSAGE])
        doubled = copy.deepcopy(matrix)
        doubled['property_coverage']['gaps'].append(dict(family='parts-v3', subject='*', property='late_units', reason='x'))
        self.assertEqual(capacity_guard.inspect_property_coverage(doubled), [capacity_guard.PROPERTY_COVERAGE_MESSAGE])


class Stage3DeliveryRuleTests(unittest.TestCase):
    def test_k6_every_series_session_and_math_unit_kind_has_a_delivery_rule(self):
        import ast
        import inspect
        import textwrap
        self.assertEqual(read_series_unit_kinds(), set(SERIES_DELIVERY_RULES))
        self.assertEqual(read_session_unit_kinds(), set(SESSION_DELIVERY_RULES))
        for rules in (SERIES_DELIVERY_RULES, SESSION_DELIVERY_RULES):
            self.assertTrue(all(rule['delivery'] == 'segments' or rule.get('largest_size') for rule in rules.values()))
        # The math chain of protocol v2 builds its inventory with the functions of protocol v7, whose kinds the K6
        # test of the reading chains reads; its own record kinds are those of its context units.
        description = v7.PROTOCOL_DESCRIPTIONS[reading.MATH_PROTOCOL_V2]
        self.assertIs(description['list_context_units'], v7._list_math_context_units)
        tree = ast.parse(textwrap.dedent(inspect.getsource(v7._list_math_context_units)))
        records = {node.elts[0].value for node in ast.walk(tree) if isinstance(node, ast.Tuple)
                   and node.elts and isinstance(node.elts[0], ast.Constant)}
        self.assertTrue(records)
        self.assertEqual(records - set(reading_fixtures.RECORD_DELIVERY_RULES), set())

    def test_k6_a_new_series_or_session_unit_kind_requires_its_own_rule(self):
        self.assertEqual(read_unit_kinds((write_future_series_unit,), {'_describe_inventory_unit': 2}), {'new_unit'})
        self.assertEqual(read_unit_kinds((write_future_session_unit,), {'append_unit': 0}), {'new_session_unit'})


def write_future_series_unit(route, source):
    from research_harness import review_parts_v3
    return review_parts_v3._describe_inventory_unit(route, source, 'new_unit')


def write_future_session_unit(append_unit):
    for kind, captures in (('new_session_unit', []),):
        append_unit(kind, captures)


class ReadingCapacityCommandTests(unittest.TestCase):
    def setUp(self):
        self.assertIn('capacity-guard-2', capacity_guard.read_matrix()['installed_units'])

    def make_case(self, characters=50000):
        from openness_reading_fixtures import OpennessReadingCase
        from test_openness_reading_v7_turns import V7CommandTests
        case = OpennessReadingCase()
        case.text_sizes = (characters,)
        case.reading_protocol = None
        case.route_model = 'gpt-6-astra'
        case.route_output_tokens = 128000
        case.capacity_probe_tokens = 487900
        case.setUp()
        self.addCleanup(case.doCleanups)
        case.build_v7_answer = V7CommandTests.build_v7_answer.__get__(case)
        case.build_v7_finding = V7CommandTests.build_v7_finding.__get__(case)
        return case


    def drive_commands(self, case, native, head='turn-1', stub='plain'):
        from research_harness import review_protocol as protocol
        from research_harness.review_continuation import plan_next
        from codex_route_fixtures import build_codex_response, bind_codex_response
        from ci.capacity_packet_inventory import read_packet_registry, validate_packet
        registry = read_packet_registry()
        observed, replacements = [], []
        for number in range(1, 2000):
            records = case.store.snapshot()['records']
            assignment = records['review_assignment'][head]
            packet = case.read_packet(head)
            kind = 'reading' if 'reading_turn' in packet else 'final'
            binding = packet['reading_turn' if kind == 'reading' else 'reading_final']
            route = records['review_route'][assignment['route_id']]
            plan = capacity.read_chain_capacity_plan(case.artifacts, assignment)
            self.assertEqual(validate_packet('native_math', packet, registry,
                request_limit_characters=plan['limits']['input_text_characters']['value']), [])
            request = protocol.build_assignment_request(records, case.artifacts, assignment)
            comparison = capacity.describe_plan_preflight(records, route, request, plan, kind)
            self.assertTrue(comparison['plan_comparison']['fits'], comparison)
            action = plan_next(records, case.artifacts, head)
            self.assertEqual(action['state'], 'run', action)
            if kind == 'final' and stub == 'fill_final':
                return dict(end='pending_final', head=head)
            overflow = stub == 'every_level' or stub == 'once' and not replacements
            if overflow:
                def respond(selected, sent, credential):
                    response = build_codex_response(selected, sent, {})
                    response['status'] = 'incomplete'
                    response['usage']['output_tokens'] = binding['capacity']['output_tokens']
                    return bind_codex_response(selected, sent, response)
                with patch.object(protocol.transport, 'send_request', side_effect=respond):
                    case.mutate(protocol.invoke_assignment, dict(id='over-%d' % number, assignment_id=head), credential='fixture')
                action = plan_next(case.store.snapshot()['records'], case.artifacts, head)
                if action['state'] == 'stop':
                    self.assertEqual(stub, 'every_level')
                    self.assertIn('decision', action['details'])
                    self.assertEqual(binding['capacity']['material_allowance'],
                        min(row['material_allowance'] for row in plan['task'][kind]['levels']),
                        dict(code=action.get('code'), stopped_level=binding['capacity']['material_allowance'],
                             next_level=action['details'].get('material_allowance'), replacements=replacements))
                    return dict(end='decision_after_floor', replacements=replacements)
                self.assertEqual((action['state'], action['command']), ('replace', 'review-assignment'), action)
                replacement = case.mutate(protocol.record_assignment, action['payload'])['result']
                new_packet = case.read_packet(replacement['id'])
                new_binding = new_packet.get('reading_turn', new_packet.get('reading_final'))
                levels = [row['material_allowance'] for row in plan['task'][kind]['levels']]
                previous = binding['capacity']['material_allowance']
                self.assertEqual(new_binding['capacity']['material_allowance'], max(value for value in levels if value < previous))
                self.assertEqual(replacement['route_id'], assignment['route_id'])
                replacements.append((previous, new_binding['capacity']['material_allowance']))
                head = replacement['id']
                continue
            if kind == 'final':
                output = case.build_v7_finding(packet, binding['notes_handle'])
                if stub == 'twice_bound':
                    output['findings']['statement'] = 's' * (2 * binding['capacity']['answer_bound'])
            else:
                output = case.build_v7_answer(packet)
                output['notes'] = 'n' * binding['allowances']['notes']
                width = 1 if stub == 'shortest' else 6000
                room = binding['allowances']['excerpts']
                for target in binding['allowances']['targets']:
                    target_room = target['remaining']
                    for row, body in zip(binding['plan']['now'], packet['evidence']):
                        if row['kind'] == 'list_page':
                            continue
                        def measure_excerpt(length):
                            text = body['content'][:length]
                            return capacity.measure_capacity_value(route, dict(kind='excerpt', handle='e999999999',
                                unit=row['handle'], text=text, purpose='p' * 200, targets=[target['handle']],
                                start=row['start'], end=row['start'] + len(text), sha256='x' * 64, status='verified')) + capacity.measure_capacity_value(
                                    route, {key: row[key] for key in ('handle', 'kind', 'label')})
                        while measure_excerpt(1) <= min(room, target_room):
                            low, high = 1, min(width, len(body['content']))
                            while low < high:
                                middle = (low + high + 1) // 2
                                if measure_excerpt(middle) <= min(room, target_room):
                                    low = middle
                                else:
                                    high = middle - 1
                            text = body['content'][:low]
                            cost = measure_excerpt(low)
                            output['excerpts'].append(dict(unit=row['handle'], text=text, purpose='p' * 200, targets=[target['handle']]))
                            room -= cost
                            target_room -= cost
                if stub == 'twice_bound':
                    row, body = binding['plan']['now'][0], packet['evidence'][0]
                    while len(json.dumps(output)) <= 2 * binding['capacity']['answer_bound']:
                        output['excerpts'].append(dict(unit=row['handle'], text=body['content'][:1000],
                            purpose='p' * 200, targets=['t1']))
            case.invoke(head, output)
            records = case.store.snapshot()['records']
            attempt = records['review_attempt']['attempt-' + head]
            self.assertTrue(protocol.authenticate_attempt(records, case.artifacts, assignment, attempt))
            if stub == 'twice_bound':
                self.assertGreater(attempt['answer']['characters'], 2 * attempt['answer']['bound'])
            observed.append(head)
            action = plan_next(records, case.artifacts, head)
            if kind == 'final':
                self.assertEqual(action['state'], 'record', action)
                result = case.mutate(case.load_problem_module().record_openness, dict(assignment_id=head))['result']
                self.assertEqual(result['outcome'], 'unresolved')
                self.assertEqual(reading.verify_chain(case.store.snapshot()['records'], case.artifacts, assignment)[-1]['assignment_id'], head)
                return dict(end='recorded_finding', turns=observed, replacements=replacements)
            self.assertEqual((action['state'], action['command']), ('continue', 'review-assignment'), action)
            head = case.mutate(protocol.record_assignment, action['payload'])['result']['id']
        self.fail('The finite command chain did not reach a finding or a declared stop.')


    def make_dense_reading_case(self):
        import math
        from codex_route_fixtures import build_codex_response, bind_codex_response
        from research_harness import review_protocol as protocol
        from test_review_output_profile import build_row
        case = self.make_case(characters=200000)
        priors = [build_row(level=None, thinking=1000, count=8),
                  build_row(kind='final', level=None, thinking=1000, count=8)]
        for active in (patch.object(reading, 'NEW_PROBLEM_CHAIN_PROTOCOLS', (v7.PROTOCOL, reading.PROTOCOL_V6)),
                       patch.object(capacity, 'read_profile_priors', return_value=priors)):
            active.start()
            case.addCleanup(active.stop)
        native = case.export()
        first = case.assign('turn-1', native)
        plan = capacity.read_chain_capacity_plan(case.artifacts, first)
        output = case.build_v7_answer(case.read_packet('turn-1'))
        def respond(route, request, credential):
            response = build_codex_response(route, request, output)
            characters = capacity.measure_request(route, request)['text_characters']
            response['usage']['input_tokens'] = math.ceil(characters / plan['measure']['characters_per_token'] * 1.2)
            return bind_codex_response(route, request, response)
        with patch.object(protocol.transport, 'send_request', side_effect=respond):
            case.mutate(protocol.invoke_assignment, dict(id='dense-first', assignment_id='turn-1'), credential='fixture')
        old = copy.deepcopy(case.store.snapshot()['records']['review_attempt']['dense-first'])
        return case, native, plan, old
