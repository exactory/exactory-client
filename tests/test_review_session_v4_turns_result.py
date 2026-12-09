"""Focused selections of the original test_review_session_v4_turns tests."""
from __future__ import annotations

import test_review_session_v4_turns as fixtures
from test_review_session_v4_turns import (
    bar_sources,
    copy,
    patch,
    protocol,
    session,
)


class SessionTurnsTests(fixtures.SessionTurnsTests):
    def test_dossier_result_records_native_support_from_frozen_assessor(self):
        import test_research_strategic_source_requests as strategic
        case = strategic.ResultSourceRequestTests()
        self.addCleanup(case.doCleanups)
        record_route = protocol.record_route
        def register_session_route(store, payload, **kwargs):
            # The legacy fixture's 1,500 tokens cannot hold the v4 final floor.
            value = dict(payload, configuration=dict(payload['configuration'], max_output_tokens=16000))
            return record_route(store, value, **kwargs)
        with patch.object(protocol, 'NEW_SESSION_RULES', (bar_sources.PROTOCOL_V3,)), patch.object(
                protocol, 'record_route', side_effect=register_session_route):
            case.setUp()
        self.install_measured_profile()
        current = case.assignment('dossier-request')
        self.assertIn('session_chain', current)
        _, inventory, _ = session.read_bound_session(case.artifacts, current)
        requested = [dict(id='native-' + unit['handle'], kind='source',
                          version_id=unit['identity']['version_id'], depth='fulltext')
                     for unit in inventory['units'] if unit['kind'] == 'fulltext']
        for number in range(30):
            packet = protocol._read_json(case.artifacts, current['packet'])
            if 'session_final' in packet:
                break
            output = dict(schema_version=1, stage='request', notes='Current dossier notes.', excerpts=[], requests=requested, settled_requests=[])
            case.invoke(output, current['id'])
            current = case.assignment('dossier-next-%d' % number, context=dict(prior_assignment_id=current['id']))
        else:
            self.fail('The dossier frame never finished')
        logical = protocol._read_json(case.artifacts, current['session_chain']['logical'])
        output = case.review_response('result')
        support = case.review(case.execution_payload, identifier='native-support')
        support['assessor'] = copy.deepcopy(logical['assessor'])
        references = support['checks'][0]['evidence']
        self.assertLessEqual(len(references), len(support['checks']))
        for index, check in enumerate(support['checks']):
            check['evidence'] = [references[index % len(references)]]
        output['support'] = support
        from research_harness import review_composition as composition, review_composite
        for number in range(30):
            packet = protocol._read_json(case.artifacts, current['packet'])
            binding = session.read_session_binding(packet)
            answer = output
            if 'session_combine' in packet:
                block = binding['block']
                answer = dict(block=block['handle'], summary='Retain the native support assessment.',
                    refs=[block['entries'][0].get('handle', block['entries'][0].get('block'))])
            elif 'page_plan_digest' in binding:
                plan, _, _ = session.read_bound_session(case.artifacts, current)
                envelope = session.build_composition_packet(case.artifacts, current, packet)
                rule = composition.find_rule('result', envelope)
                targets = binding.get('page', {}).get('targets', plan['targets']['handles'])
                pages, closing = composition.split_output(rule, envelope, output, [targets])
                answer = closing if 'closing' in binding else pages[0]['output']
            case.invoke(answer, current['id'])
            checked = protocol.assignment_state(case.store.snapshot()['records'], case.artifacts, current['id'])
            self.assertTrue(checked['ready'], (checked['obligations'], case.store.snapshot()['records'].get('review_output_refusal')))
            if 'page_plan_digest' not in binding or 'closing' in binding:
                output, _ = review_composite.read_final_output(case.store.snapshot()['records'], case.artifacts, current)
                saved = case.record_final(output, current['id'])['result']
                break
            current = case.assignment('dossier-final-%d' % number, context=dict(prior_assignment_id=current['id']))
        else:
            self.fail('The dossier final never closed')
        self.assertEqual(saved['assignment_id'], current['id'])
        self.assertTrue(case.store.snapshot()['records']['research_support'])
