"""Shared setup for the ordinary slate tests and the A1 incident."""
from __future__ import annotations

import copy
import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from research_harness import bar_sources, review_parts as parts, review_parts_v3 as v3
from research_harness import review_protocol as protocol, review_route_capacity as capacity
from research_harness.evidence import digest
from research_harness.errors import ResearchError
from research_harness.artifacts import ArtifactStore
from test_review_route_capacity import build_route
import test_research_problem_slate as slate_fixtures
from test_review_output_profile import build_row
from test_review_parts_v3 import make_turn_output
from codex_route_fixtures import record_codex_route, build_codex_response, invoke_codex, limit_codex_input

LIMITED_ROUTE_CHARACTERS = 200000
ROUTE_OUTPUT_TOKENS = 128000


class SlateSeriesTests(unittest.TestCase):
    def setUp(self):
        from research_harness import review_parts_roles
        self.assertIn('problem_slate', review_parts_roles.ADAPTERS)
        for patcher in (
            patch.object(parts, 'NEW_SERIES_PROTOCOLS', (v3.PROTOCOL, parts.PROTOCOL)),
            patch.object(protocol, 'NEW_SESSION_RULES', (bar_sources.PROTOCOL_V3,)),
            patch.object(capacity, 'read_profile_priors', return_value=[
                dict(build_row(level=None, kind=kind, thinking=1), largest_output_tokens=12)
                for kind in ('single', 'read', 'combine', 'check', 'final')])):
            patcher.start()
            self.addCleanup(patcher.stop)
    def make_case(self, input_tokens=None, *, candidate=True):
        """With input_tokens, the route takes that input token limit and a character limit of 200,000."""
        case = slate_fixtures.ProblemSlateTests()
        self.addCleanup(case.doCleanups)
        case.setUp()
        if candidate:
            case.record_candidate()
        case.observe_bars()
        if input_tokens is not None:
            # The observed input limit of a route is the input of its probe less the output reservation.
            case.capacity_probe_tokens = input_tokens + ROUTE_OUTPUT_TOKENS
            limit_codex_input(case, LIMITED_ROUTE_CHARACTERS)
        record_codex_route(case, 'local', output_tokens=ROUTE_OUTPUT_TOKENS)
        return case
    def assign(self, case, identifier='slate-series', **context):
        return case.mutate(protocol.record_assignment, dict(id=identifier, route_id='local', dossier_id=None,
            role='slate', reviewer_id='first', author_id='problem-author', context=context))['result']
    def make_imported_packet(self, case, body_characters=24500000, record_characters=4000000):
        import test_problem_forming_import as import_fixtures
        from research_harness import problem_forming
        from test_research_problem_forming import build_forming
        fixture = import_fixtures.FormingImportTests()
        fixture.setUp()
        self.addCleanup(fixture.doCleanups)
        bodies = []
        for number in range(106):
            size = body_characters // 106 + (number < body_characters % 106)
            content = ('Synthetic computation %03d. ' % number + 'x' * size)[:size]
            bodies.append(fixture.source.artifacts.put(content.encode(), 'text/plain'))
        call = fixture.source.mutate(problem_forming.record_forming, build_forming('imported-call', forms=[],
            inputs=[dict(description='Synthetic forming inputs.', evidence=bodies)],
            stopping_reason='Synthetic forming record. ' + 'r' * record_characters,
            performer=dict(kind='model_lane', lane_id='fixture', model='fixture-model', effort='reported',
                           prompt=bodies[0], output=bodies[-1])))['result']
        imported = fixture.import_history(destination=case)
        cite = fixture.reference('forming_call', call, imported['source_origin'])
        for identifier in ('candidate-2', 'candidate-3'):
            case.record_candidate(identifier, source=dict(kind='computation',
                reference='The imported finite computations.', evidence=[cite]))
        # Retain the incident's pre-descriptor packet shape with a real imported
        # snapshot. Its synthetic record and bodies come from the ordinary builder.
        with patch.object(bar_sources, 'SESSION_PROTOCOL', bar_sources.PROTOCOL):
            packet = protocol.build_packet(case.read_records(), case.artifacts, None, 'slate', 'first')
        return packet, cite
    def drive_series(self, case, first, final_cite, *, requested_body=None):
        from research_harness.review_series import run_series
        from research_harness.review_excerpts import read_sent_packet
        sizes, kinds, lines = [], [], []
        requested = False
        body_handle = None
        if requested_body is not None:
            first_packet = protocol._read_json(case.artifacts, first['packet'])
            inventory = protocol._read_json(case.artifacts, first_packet[parts.KEY]['inventory'])
            reference, content = requested_body
            unit = next((row for row in inventory['units'] if any(component.get('artifact') == reference
                         for component in row['components'])), None)
            self.assertIsNotNone(unit, 'The forming original must have an addressable body')

        def respond(route, request, credential):
            nonlocal requested, body_handle
            packet = read_sent_packet(request)
            header = packet[parts.KEY]
            if requested_body is not None and header['kind'] == 'read':
                for row in packet[v3.MATERIAL_KEY]:
                    if isinstance(row, dict) and row['digest'] == unit['digest']:
                        body_handle = row['handle']
                    if isinstance(row, str):
                        self.assertNotIn(content, row)
            measured = capacity.measure_request(route, request)['text_characters']
            self.assertLessEqual(measured, header['capacity']['request_bound']['text_characters'])
            sizes.append(measured)
            kinds.append(header['kind'])
            output = (case.build_slate_output(list(case.read_records()['problem_candidate'])) if header['kind'] == 'final'
                      else make_turn_output(packet))
            if header['kind'] == 'final':
                if requested_body is not None:
                    if not requested:
                        requested = True
                        self.assertEqual(body_handle, unit['handle'])
                        return build_codex_response(route, request, dict(kind='requests', source_requests=[],
                            unit_requests=[dict(unit=body_handle, body=reference['sha256'])]))
                    self.assertIn(content, [row['text'] for row in packet['review_parts_requests']])
                output['value']['evidence'] = [final_cite]
                for assurance in output['value']['assurances']:
                    assurance.update(evidence=[final_cite], reason='Not assessed in this slate review.')
            return build_codex_response(route, request, output)

        def emit(row):
            if lines and lines[-1]['state'] == 'record':
                self.assertEqual(row['state'], 'done', row)
            lines.append(row)

        # Rendering is covered by the view suites. Re-rendering the entire 28.6M
        # packet after every mutation would dominate this delivery regression.
        with patch('research_harness.review_transport.send_request', side_effect=respond), \
                patch('research_harness.review_series._render_views'), \
                patch('research_harness.cli.render_workspace_views'):
            code = run_series(case.store, first['id'], emit=emit)
        self.assertEqual(code, 0, lines[-1])
        self.assertEqual(lines[-1]['state'], 'done')
        records = case.read_records()
        reviews = [row for row in records['value_review'].values() if row['payload']['stage'] == 'slate']
        self.assertEqual(len(reviews), 1)
        review = reviews[0]
        self.assertEqual(review['payload']['value']['evidence'], [final_cite])
        verified = parts.verify_series(records, case.artifacts, review['assignment_id'])
        self.assertTrue(verified['complete'], verified['issues'])
        return dict(turns=len(sizes), kinds={kind: kinds.count(kind) for kind in set(kinds)},
                    largest_request=max(sizes))
    def import_one_body(self, case, content=b'x', media_type='text/plain', *, native=(), reason_characters=145000,
                        import_id='import-1', forming_id='imported-call', cite_candidate=True):
        from research_harness import problem_forming
        from test_problem_forming_import import FormingImportTests
        from test_research_problem_candidates import build_candidate
        from test_research_problem_forming import build_forming

        fixture = FormingImportTests()
        self.addCleanup(fixture.doCleanups)
        source = fixture.fixture()
        body = source.artifacts.put(content, media_type) if content is not None else None
        call = source.mutate(problem_forming.record_forming, build_forming(
            forming_id, forms=[], stopping_reason='a' * reason_characters,
            **({'inputs': [dict(description='One input', evidence=[body])]} if body else {})))['result']
        candidate = build_candidate()
        candidate['source']['evidence'] = [fixture.reference('forming_call', call)]
        source.mutate(slate_fixtures.problem_candidates.record_candidate, candidate)
        imported = fixture.import_history(destination=case, source=source, identifier=import_id)
        cite = fixture.reference('forming_call', call, imported['source_origin'])
        if cite_candidate:
            case.record_candidate('imported-candidate', source=dict(kind='computation', reference='Imported record',
                                                                  evidence=[cite, *native]))
        return cite, body
