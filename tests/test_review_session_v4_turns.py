"""Fresh bounded sessions for the two source-turn capacity incidents (D1/N3)."""
from __future__ import annotations

import copy
import json
import unittest
from datetime import datetime, timezone
from unittest.mock import patch

from codex_route_fixtures import invoke_codex, record_codex_route
import test_research_problem_reviews as problem_fixtures
from research_harness import bar_sources, research_decisions as decisions
from research_harness import review_handles, review_protocol as protocol
from research_harness import review_route_capacity as capacity, review_session_v4 as session
from research_harness.evidence import digest
from research_harness.errors import ResearchError
from research_harness.review_bodies import read_history


class ProbeClock(datetime):
    """The fixed instant of the fixture route's capacity probe. Its UTC date enters the output profile of every
    capacity plan, so the pinned packet and plan bytes must not take it from the wall clock."""
    @classmethod
    def now(cls, tz=None):
        return cls(2026, 11, 17, tzinfo=timezone.utc).astimezone(tz)


class SessionTurnsTests(unittest.TestCase):
    def setUp(self):
        self.case = problem_fixtures.ProblemReviewTests()
        self.addCleanup(self.case.doCleanups)
        self.case.setUp()
        self.case.supporting = self.case.artifacts.put(b'A synthetic field standard.', 'text/plain')
        with patch.object(protocol, 'datetime', ProbeClock):
            record_codex_route(self.case, model='gpt-6-astra', output_tokens=128000)
        preferred = patch.object(protocol, 'NEW_SESSION_RULES', (session.PROTOCOL, bar_sources.PROTOCOL_V3))
        preferred.start()
        self.addCleanup(preferred.stop)
        self.sizes = []

    def add_sources(self, sizes):
        versions = []
        for number, size in enumerate(sizes, 1):
            version = self.case.metadata(number)
            self.case.capture(version, pdf_text=('Source %d. ' % number + 'x' * size)[:size - 18] + ' References: none.')
            versions.append(version)
        return versions

    def read_packet(self, assignment):
        return protocol._read_json(self.case.artifacts, assignment['packet'])

    def respond(self, assignment, requests=(), excerpts=(), notes='Latest bounded notes.'):
        packet = self.read_packet(assignment)
        self.assertNotIn('handle_table', packet)
        self.assertEqual(read_history(self.case.artifacts, assignment), [])
        request = protocol.build_assignment_request(self.case.read_records(), self.case.artifacts, assignment)
        measured = capacity.measure_request(self.case.read_records()['review_route']['route'], request)['text_characters']
        plan = capacity.read_chain_capacity_plan(self.case.artifacts, assignment)
        binding = packet.get('session_turn', packet.get('session_final'))
        bound = binding['capacity']['request_bound']
        self.assertLessEqual(measured, bound)
        self.sizes.append(measured)
        if 'session_turn' in packet:
            output = dict(schema_version=1, stage='request', notes=notes, excerpts=list(excerpts),
                          requests=list(requests), settled_requests=[])
        else:
            output = self.case.build_review_output(assignment['role'])
            output['value'].update(status='unresolved', evidence=[])
        invoke_codex(self.case, assignment['id'], output)
        state = protocol.assignment_state(self.case.read_records(), self.case.artifacts, assignment['id'])
        self.assertTrue(state['ready'], (state['obligations'], self.case.read_records().get('review_output_refusal')))
        return output

    def finish(self, assignment, evidence=()):
        if not evidence:
            plan, inventory, state = session.read_bound_session(self.case.artifacts, assignment)
            delivered = {row['unit'] for row in state['deliveries']}
            evidence = [dict(ref=next(row['handle'] for row in inventory['units']
                                      if row['kind'] == 'fulltext' and row['handle'] in delivered))]
        plan, inventory, state = session.read_bound_session(self.case.artifacts, assignment)
        for reference in evidence:
            unit = next((row for row in inventory['units'] if row['handle'] == reference.get('ref')), None)
            if unit and unit['kind'] == 'fulltext':
                from research_harness.literature import import_bundle
                from research_harness.reading import record_reading
                version = unit['identity']['version_id']
                capture = self.case.read_records()['work'][version]['fulltexts'][0]
                bundle = self.case.bundle(version, capture=capture, bundle_id='bundle-' + unit['handle'])
                self.case.mutate(import_bundle, bundle)
                self.case.mutate(record_reading, self.case.full_note(bundle, note_id='read-' + unit['handle']))
        output = self.case.build_review_output(assignment['role'])
        output['value'].update(status='unresolved', evidence=list(evidence))
        if assignment['role'] == 'slate':
            output['value']['rubric_potential'] = {}
            for check in output['value']['assurances']:
                check['status'] = 'not_assessed'
        invoke_codex(self.case, assignment['id'], output)
        records = self.case.read_records()
        state = protocol.assignment_state(records, self.case.artifacts, assignment['id'])
        self.assertTrue(state['ready'], (state['obligations'], self.case.read_records().get('review_output_refusal')))
        expanded, _ = __import__('research_harness.review_composite', fromlist=['read_final_output']).read_final_output(
            records, self.case.artifacts, assignment)
        saved = self.case.mutate(decisions.record_value_review,
            dict(expanded, id='review-' + assignment['id'], dossier_id=None, assignment_id=assignment['id']))['result']
        self.assertEqual(saved['assignment_id'], assignment['id'])
        return saved


    def install_measured_profile(self):
        route = self.case.read_records()['review_route']['route']
        profile = capacity.read_output_profile({}, route)
        rows = []
        for kind in ('request', 'final'):
            row = capacity._create_profile_row(kind, None)
            row.update(attempts=4, completed_attempts=4, measurement_attempts=4,
                       largest_thinking_tokens=1000, largest_output_tokens=2000)
            rows.append(row)
        profile.update(rows=rows, digest=digest(rows))
        patcher = patch.object(capacity, 'read_output_profile', return_value=profile)
        patcher.start()
        self.addCleanup(patcher.stop)
        return profile

    def build_final(self):
        self.add_sources([2000])
        current = self.case.assign('bar', 'first', identifier='request')
        plan, inventory, state = session.read_bound_session(self.case.artifacts, current)
        unit = next(row for row in inventory['units'] if row['kind'] == 'fulltext')
        self.respond(current, [dict(id='source', kind='source', version_id=unit['identity']['version_id'], depth='fulltext')])
        for number in range(20):
            current = self.case.assign('bar', 'first', identifier='next-%d' % number, prior_assignment_id=current['id'])
            if 'session_final' in self.read_packet(current):
                return current, unit
            self.respond(current)
        self.fail('No final was reached')


    def record_legacy_bars(self):
        with patch.object(protocol, 'NEW_SESSION_RULES', (bar_sources.PROTOCOL_V3,)):
            for reviewer in ('first', 'second'):
                context = self.case.deliver_supporting(reviewer)
                assignment = self.case.assign('bar', reviewer, **context)
                output = self.case.build_review_output('bar')
                invoke_codex(self.case, assignment['id'], output)
                self.case.mutate(decisions.record_value_review,
                    dict(output, id='review-' + assignment['id'], dossier_id=None, assignment_id=assignment['id']))

    def run_allowance_case(self, role, length):
        if role != 'bar':
            self.record_legacy_bars()
        self.install_measured_profile()
        versions = self.add_sources([12000] * 10)
        requests = [dict(id='source-%d' % number, kind='source', version_id=version, depth='fulltext')
                    for number, version in enumerate(versions)]
        current = self.case.assign(role, 'first', identifier=role + '-start')
        for number in range(30):
            packet = self.read_packet(current)
            if 'session_final' in packet:
                break
            binding = packet['session_turn']
            excerpts = []
            for delivery, entry in zip(binding['plan']['now'], packet['evidence']):
                if delivery.get('kind') == 'fulltext' and len(entry['content']) >= length:
                    for target in binding['targets']:
                        excerpts.append(dict(unit=delivery['unit'], text=entry['content'][:length],
                                             purpose='Retain the field comparison.', targets=[target['handle']]))
            self.respond(current, requests, excerpts, notes='n' * binding['allowances']['notes'])
            current = self.case.assign(role, 'first', identifier=role + '-next-%d' % number,
                                       prior_assignment_id=current['id'])
        else:
            self.fail('Stable requests never settled')
        self.finish(current)
        self.assertEqual(len(self.case.read_records()['value_review']), 1 if role == 'bar' else 3)
