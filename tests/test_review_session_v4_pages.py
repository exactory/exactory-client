"""Bounded final pages of source sessions v4, through ordinary review recording."""
from __future__ import annotations
import copy
import json
import unittest
from unittest.mock import patch

from codex_route_fixtures import invoke_codex, build_codex_response
import test_review_session_v4_turns as turn_fixtures
import test_review_session_v4_turns_journeys_3 as turn_journeys
from research_harness import review_session_v4 as session, review_protocol as protocol
from research_harness import review_route_capacity as capacity, review_composition as composition
from research_harness import review_composite as composite, research_decisions as decisions
from research_harness.evidence import digest


class SessionPagesSupport(unittest.TestCase):
    setUp = turn_fixtures.SessionTurnsTests.setUp
    read_packet = turn_fixtures.SessionTurnsTests.read_packet
    add_sources = turn_fixtures.SessionTurnsTests.add_sources
    respond = turn_fixtures.SessionTurnsTests.respond
    record_legacy_bars = turn_fixtures.SessionTurnsTests.record_legacy_bars

    def start(self, role='bar', targets=9, request_answer=None, continuation_prefix='read-', check=False,
              *, distinct_objections=False):
        if role != 'bar':
            self.record_legacy_bars()
        original = protocol.build_packet
        def build(*args, **kwargs):
            packet = original(*args, **kwargs)
            if packet['role'] == role:
                objections = [dict(id='objection-%d' % n,
                    claim='A synthetic material gap %d.' % n if distinct_objections else 'A synthetic material gap.',
                    evidence=[self.case.supporting], severity='material') for n in range(targets)]
                packet['historical_reviews'] = [dict(id='history', objections=objections)]
                packet['digest'] = digest({key: value for key, value in packet.items() if key != 'digest'})
            return packet
        with patch.object(protocol, 'build_packet', side_effect=build):
            if check:
                from research_harness.check_mode import check_mutation
                payload = dict(id='start', route_id='route', dossier_id=None, role=role, reviewer_id='first', author_id='author', context={})
                revision = self.case.store.revision
                self.admission_check = check_mutation(self.case.store, protocol.record_assignment, payload,
                    expected_revision=revision, request_id='check-pages', bounded_payload=payload)
                self.assertEqual(self.case.store.revision, revision)
            current = self.case.assign(role, 'first', identifier='start')
        self.assertIn('session_chain', current)
        for number in range(100):
            if 'session_turn' not in self.read_packet(current):
                return current
            if request_answer is None:
                self.respond(current)
            else:
                request_answer(number, current, self.read_packet(current))
            current = self.case.assign(role, 'first', identifier=continuation_prefix + str(number),
                                       prior_assignment_id=current['id'])
        self.fail('The frame did not complete')

    def answer(self, assignment, evidence=()):
        plan, inventory, state = session.read_bound_session(self.case.artifacts, assignment)
        logical = protocol._read_json(self.case.artifacts, assignment['session_chain']['logical'])
        output = self.case.build_review_output(assignment['role'])
        output['value'].update(status='unresolved', evidence=list(evidence) or [self.case.supporting],
            objection_findings=[dict(id=row['id'], status='continuing', reason='A gap remains.', evidence=[self.case.supporting])
                                for row in logical.get('historical_reviews', [{}])[0].get('objections', [])])
        if assignment['role'] == 'slate':
            output['value']['rubric_potential'] = {}
            for row in output['value']['assurances']:
                row['status'] = 'not_assessed'
        packet = self.read_packet(assignment)
        binding = session.read_session_binding(packet)
        if 'session_combine' in packet:
            answer = dict(block=binding['block']['handle'], summary='Condensed entries.',
                refs=[binding['block']['entries'][0].get('handle', binding['block']['entries'][0].get('block'))])
            if getattr(self, 'fill_combinations', False):
                route = self.case.read_records()['review_route'][assignment['route_id']]
                low, high = 0, binding['capacity']['answer_bound']
                while low < high:
                    size = (low + high + 1) // 2
                    if capacity.measure_capacity_value(route, dict(answer, summary='x' * size)) <= binding['capacity']['answer_bound']:
                        low = size
                    else:
                        high = size - 1
                answer['summary'] = 'x' * low
            return answer
        if 'page_plan_digest' not in binding:
            return output
        rule_packet = session.build_composition_packet(self.case.artifacts, assignment, packet)
        rule = composition.find_rule(assignment['role'], rule_packet)
        targets = binding.get('page', {}).get('targets', plan['targets']['handles'])
        pages, closing = composition.split_output(rule, rule_packet, output, [targets])
        return closing if 'closing' in binding else pages[0]['output']

    def finish_pages(self, current):
        from ci.capacity_packet_inventory import read_packet_registry, validate_packet
        registry = read_packet_registry()
        seen = []
        for number in range(500):
            packet = self.read_packet(current)
            binding = session.read_session_binding(packet)
            self.assertEqual(validate_packet(
                current['role'], packet, registry,
                request_limit_characters=binding['capacity']['request_bound']), [])
            seen.append(packet)
            request = protocol.build_assignment_request(self.case.read_records(), self.case.artifacts, current)
            route = self.case.read_records()['review_route']['route']
            self.assertLessEqual(capacity.measure_request(route, request)['text_characters'], binding['capacity']['request_bound'])
            if 'session_final' in packet:
                self.assertLessEqual(session.measure_final_material(route, binding), binding['capacity']['material_allowance'])
            if getattr(self, 'steady_output_tokens', None) is not None:
                self.invoke_usage(current, self.answer(current), self.steady_output_tokens)
            else:
                invoke_codex(self.case, current['id'], self.answer(current))
            checked = protocol.assignment_state(self.case.read_records(), self.case.artifacts, current['id'])
            self.assertTrue(checked['ready'], (checked['obligations'], self.case.read_records().get('review_output_refusal')))
            if 'closing' in binding:
                records = self.case.read_records()
                output, record = composite.read_final_output(records, self.case.artifacts, current)
                self.assertIsNotNone(record)
                self.assertEqual(output, composite.authenticate_composite(records, self.case.artifacts, record))
                saved = self.case.mutate(decisions.record_value_review, dict(output, id='review-pages',
                    dossier_id=None, assignment_id=current['id']))['result']
                self.assertEqual(saved['composite']['id'], record['id'])
                return current, seen, record
            current = self.case.assign(current['role'], 'first', identifier='final-%d' % self.case.store.revision,
                                       prior_assignment_id=current['id'])
        self.fail('The final did not close')


    def advance(self, current, output=None):
        output = self.answer(current) if output is None else output
        if getattr(self, 'steady_output_tokens', None) is not None:
            self.invoke_usage(current, output, self.steady_output_tokens)
        else:
            invoke_codex(self.case, current['id'], output)
        checked = protocol.assignment_state(self.case.read_records(), self.case.artifacts, current['id'])
        self.assertTrue(checked['ready'], (checked['obligations'], self.case.read_records().get('review_output_refusal')))
        return self.case.assign(current['role'], 'first', identifier='advance-%d' % self.case.store.revision,
                                prior_assignment_id=current['id'])

    def fail_capacity(self, current, outcome='output_over_cap'):
        from research_harness import review_failure_class as failures
        def respond(route, request, credential):
            response = build_codex_response(route, request, {})
            if outcome == 'output_over_cap':
                response['usage']['output_tokens'] = route['configuration']['max_output_tokens']
            else:
                from research_harness.errors import ResearchError
                if outcome == 'input_over_limit':
                    raise ResearchError('review_input_too_large', 'Synthetic input limit.')
                response.update(status='incomplete', execution=dict(timeout=True))
            return response
        with patch.object(protocol.transport, 'send_request', side_effect=respond):
            self.case.mutate(protocol.invoke_assignment, dict(id='cap-%d' % self.case.store.revision,
                assignment_id=current['id']), credential='test-only')
        return failures.plan_after_failure(self.case.read_records(), self.case.artifacts, current['id'])

    def replace_capacity(self, current, outcome='output_over_cap'):
        step = self.fail_capacity(current, outcome)
        if step['state'] == 'run':
            step = self.fail_capacity(current, outcome)
        self.assertEqual(step['state'], 'replace', step)
        return self.case.mutate(protocol.record_assignment, step['details']['recovery']['payload'])['result']


    def invoke_usage(self, current, output, output_tokens=64000, room=None):
        import math
        plan = capacity.read_chain_capacity_plan(self.case.artifacts, current)
        def respond(route, request, credential):
            response = build_codex_response(route, request, output)
            response['usage']['output_tokens'] = output_tokens
            if room is not None:
                # A measured ratio is kept to hundredths, so the page room moves in steps of one hundredth of the
                # input limit. The reported tokens give the smallest such room at or above the requested one.
                fixed = plan['frame']['final']['bound'] + plan['task']['final']['notice_characters']
                ratio = math.ceil((fixed + room) * 100 / plan['limits']['input_tokens']['value']) / 100
                size = capacity.measure_request(route, request)['text_characters']
                response['usage']['input_tokens'] = math.floor(size * (1 - capacity.TOKEN_RATIO_MARGIN) / ratio)
            return response
        with patch.object(protocol.transport, 'send_request', side_effect=respond):
            self.case.mutate(protocol.invoke_assignment, dict(id='attempt-' + current['id'], assignment_id=current['id']), credential='test-only')

    def limit_observed_input(self, tokens):
        """The route's probe observed this many input tokens, so a measured ratio moves the page room in steps of
        tokens / 100 characters. A room between the floor and the notes needs steps finer than the fixture probe's."""
        from research_harness import review_capacity_evidence as evidence
        read = evidence.read_capacity_evidence
        patcher = patch.object(evidence, 'read_capacity_evidence',
                               side_effect=lambda *args, **kwargs: dict(read(*args, **kwargs), input_tokens=tokens))
        patcher.start()
        self.addCleanup(patcher.stop)

    def install_final_profile(self, thinking=109000, rows=()):
        original = capacity.read_output_profile
        def profile(records, route, **kwargs):
            value = original(records, route, **kwargs)
            additions = []
            for level, tokens in [(None, thinking)] + list(rows):
                row = capacity._create_profile_row('final', level)
                row.update(attempts=10, completed_attempts=10, largest_output_tokens=100, largest_thinking_tokens=tokens)
                additions.append(row)
            value['rows'] = [row for row in value['rows'] if row['kind'] != 'final'] + additions
            return value
        return patch.object(capacity, 'read_output_profile', side_effect=profile)


    def start_condensing_session(self, characters=600000, room=25000, notes_characters=6000):
        self.add_sources([characters])
        def answer(number, current, packet):
            plan, inventory, state = session.read_bound_session(self.case.artifacts, current)
            unit = next(row for row in inventory['units'] if row['kind'] == 'fulltext')
            requests = [dict(id='full', kind='unit', unit=unit['handle'])] if number == 0 else []
            excerpts = []
            for row, entry in zip(packet['session_turn']['plan']['now'], packet['evidence']):
                if row.get('kind') == 'fulltext':
                    route = self.case.read_records()['review_route'][current['route_id']]
                    remaining = state['allowances']['targets'][0]['characters'] - state['allowances']['targets'][0]['used']
                    unit_row = next(unit for unit in inventory['units'] if unit['handle'] == row['unit'])
                    source_charge = capacity.measure_capacity_value(route, {key: unit_row[key] for key in ('handle', 'kind', 'label')})
                    def charge(size):
                        excerpt = dict(unit=row['unit'], text=entry['content'][:size], purpose='A retained field comparison.', targets=['t1'])
                        observation = dict(number=packet['session_turn']['turn'], assignment_id=current['id'], attempt_id='sizing',
                            deliveries=[dict(row, text=entry['content'])], output=dict(stage='request', notes='',
                            excerpts=excerpts + [excerpt], requests=[], settled_requests=[]))
                        projected = session.project_session_turn(inventory, observation)['excerpts'][-1]
                        return capacity.measure_capacity_value(route, projected) + source_charge
                    low, high = 0, min(6000, len(entry['content']))
                    budget = min(remaining, packet['session_turn']['allowances']['excerpts'])
                    while low < high:
                        size = (low + high + 1) // 2
                        if charge(size) <= budget:
                            low = size
                        else:
                            high = size - 1
                    if low:
                        excerpts.append(dict(unit=row['unit'], text=entry['content'][:low], purpose='A retained field comparison.', targets=['t1']))
            output = dict(schema_version=1, stage='request', notes='n' * min(notes_characters, packet['session_turn']['allowances']['notes']),
                          excerpts=excerpts, requests=requests, settled_requests=[])
            self.invoke_usage(current, output, output_tokens=64000, room=room)
        return self.start(targets=1, request_answer=answer)


class SessionPagesTests(SessionPagesSupport):
    test_v2_and_v3_running_sessions_keep_exact_bytes = (
        turn_journeys.SessionTurnsTests.test_running_v2_and_v3_continuations_keep_exact_check_bytes)
