"""Focused selections of the original slate_series_fixtures tests."""
from __future__ import annotations

import slate_series_fixtures as fixtures
from slate_series_fixtures import (
    bar_sources,
    copy,
    json,
    parts,
    patch,
    protocol,
    v3,
)


class SlateSeriesTests(fixtures.SlateSeriesTests):
    def test_A1_incident_28600000_character_slate_reaches_value_review(self):
        case = self.make_case()
        packet, cite = self.make_imported_packet(case)
        self.assertEqual(len(packet['evidence']), 106)
        self.assertEqual(sum(len(entry['content']) for entry in packet['evidence']), 24500000)
        self.assertGreater(len(parts.render_json(packet)), 28500000)
        self.assertLess(len(parts.render_json(packet)), 28700000)
        original_evidence = protocol._evidence

        def build_evidence(artifacts, value, *args, **kwargs):
            if isinstance(value, dict) and value.get('role') == 'slate':
                return copy.deepcopy(packet['evidence'])
            return original_evidence(artifacts, value, *args, **kwargs)

        # This inventory never changes. Reuse its real initial bodies instead of
        # reopening the legacy import snapshot once per artifact on every turn.
        # The smaller imported journey exercises the unmodified evidence builder.
        with patch.object(bar_sources, 'SESSION_PROTOCOL', bar_sources.PROTOCOL), \
                patch.object(protocol, '_evidence', side_effect=build_evidence):
            first = self.assign(case)
            self.assertEqual(first[parts.KEY]['protocol'], v3.PROTOCOL)
            result = self.drive_series(case, first, cite)
        print('SLATE_INCIDENT_MEASUREMENTS ' + json.dumps(result, sort_keys=True))
