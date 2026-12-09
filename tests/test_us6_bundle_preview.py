"""Bundle citation preview checks capture prerequisites without granting reading credit."""
from __future__ import annotations

import copy

from research_harness.evidence import digest
from test_research_problem_claims import ProblemCase


class BundlePreviewTests(ProblemCase):
    def test_preview_distinguishes_verified_from_supplied_and_suggests_only(self):
        from research_harness.bundle_citation_diagnostics import describe_bundle_citation_warning
        self.initialize_problem()
        version = self.metadata()
        capture = self.capture(version)
        records = self.store.snapshot()["records"]
        work = records["work"][version]
        url_work = copy.deepcopy(work)
        url_work["id"] = "url:https://example.org/paper.pdf"
        url_work["aliases"] = []
        source = records["source"][capture["source_id"]]
        source["url"] = url_work["id"][4:]
        before = self.store.snapshot()
        warning = describe_bundle_citation_warning(records, self.artifacts, url_work, [], capture["original"]["sha256"])
        self.assertEqual(warning["suggested_unit_url"], url_work["id"][4:])
        self.assertEqual(warning["verified_captures"], [dict(source_id=source["id"], source_digest=digest(source),
            url=source["url"], original_sha256=capture["original"]["sha256"])])
        self.assertIsNotNone(warning["after_reading_message"])
        source["origin_verified"] = False
        supplied = describe_bundle_citation_warning(records, self.artifacts, url_work, [], capture["original"]["sha256"])
        self.assertEqual(supplied["verified_captures"], [])
        self.assertIsNone(supplied["after_reading_message"])
        self.assertEqual(self.store.snapshot(), before)
        self.assertIsNone(describe_bundle_citation_warning(records, self.artifacts, url_work,
            [{"url": url_work["id"][4:]}], capture["original"]["sha256"]))
        self.assertIsNone(describe_bundle_citation_warning(records, self.artifacts, work, [], capture["original"]["sha256"]))

    def test_url_work_id_does_not_itself_grant_a_locator_or_verified_capture(self):
        from research_harness.bundle_citation_diagnostics import describe_bundle_citation_warning
        warning = describe_bundle_citation_warning({}, None,
            {"id": "url:https://example.org/supplied.pdf", "aliases": []}, [], "0" * 64)
        self.assertEqual(set(warning), {"code", "message", "suggested_unit_url", "verified_captures", "after_reading_message"})
        self.assertEqual(warning["verified_captures"], [])
        self.assertEqual(warning["code"], "problem_citation_locator_missing")
