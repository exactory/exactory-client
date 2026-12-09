"""Focused cross-lane wiring regressions for US6 source diagnostics and receipts."""

from __future__ import annotations

import tempfile
import unittest
from pathlib import Path

from research_harness import acquisition, literature, principles
from research_harness.errors import ResearchError
from research_harness.http import HttpFailure
from research_harness.source_acquisition_diagnostics import (
    LEGACY_SUPPLIED_TEXT_NOTE,
    SUPPLIED_TEXT_NOTE,
)
from research_harness.storage import Store
from research_fixtures import client, crossref, json_response


class _FailingHttp:
    def __init__(self, failure):
        self.failure = failure

    def get(self, url, **kwargs):
        raise self.failure


def _origin():
    return {
        "saved_by": "Author Name",
        "obtained_from": "https://example.org/paper.pdf",
        "obtained_at": "2026-12-08T00:00:00Z",
        "statement": "Saved directly from publisher page.",
    }


class TestUs6IntegrationWiring(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name) / "workspace"
        self.store = Store(self.root, create=True)
        principles.initialize_research(
            self.store,
            {"profile": "research", "target": None, "preparation_policy": "exhaustive-v1"},
            expected_revision=0,
            request_id="init",
        )
        http, _, _ = client([json_response(crossref())])
        acquisition.acquire_work(
            self.store,
            "10.1234/example",
            http=http,
            expected_revision=self.store.revision,
            request_id="metadata",
        )
        self.identifier = "doi:10.1234/example"

    def test_acquire_fulltext_uses_sanitized_redirect_and_incomplete_body_diagnostics(self):
        public_url = "https://example.org/articles/wire-1.pdf"
        failure = HttpFailure(
            "unsafe_url",
            "Refused redirect to https://cdn.private.example/secret?X-Amz-Signature=TOPSECRET",
            attempts=[],
            details={
                "redirect": {
                    "number": 1,
                    "from": public_url,
                    "target_host": "cdn.private.example",
                    "refused_parameters": ["X-Amz-Signature"],
                },
                "raw_url": "https://cdn.private.example/secret?X-Amz-Signature=TOPSECRET",
            },
        )
        receipt = acquisition.acquire_fulltext(
            self.store,
            self.identifier,
            public_url,
            request_id="req-redirect",
            expected_revision=self.store.revision,
            http=_FailingHttp(failure),
        )
        self.assertEqual(receipt["status"], "pending")
        self.assertNotIn("TOPSECRET", repr(receipt))
        self.assertEqual(receipt["pending"][0]["code"], "unsafe_url")
        self.assertEqual(receipt["pending"][0]["redirect"]["target_host"], "cdn.private.example")
        self.assertEqual(receipt["pending"][0]["next_steps"][0]["command"], "import-fulltext")

        timeout_failure = HttpFailure(
            "timeout",
            "Timed out",
            attempts=[{
                "url": public_url,
                "captured_at": "2026-12-08T00:00:00Z",
                "method": "GET",
                "status": 200,
                "headers": {},
                "body": b"",
                "complete": False,
                "error": "timeout",
            }],
            details={"bytes_received": 4096, "timeout_seconds": 30, "elapsed_seconds": 30.1, "secret_blob": "DROPME"},
        )
        timeout_receipt = acquisition.acquire_fulltext(
            self.store,
            self.identifier,
            public_url,
            request_id="req-timeout",
            expected_revision=self.store.revision,
            http=_FailingHttp(timeout_failure),
        )
        self.assertNotIn("DROPME", repr(timeout_receipt))
        codes = [entry["code"] for entry in timeout_receipt["pending"]]
        self.assertEqual(codes, ["timeout", "incomplete_http_body"])
        self.assertEqual(timeout_receipt["pending"][0]["bytes_received"], 4096)

    def test_check_supplied_sources_accepts_new_and_legacy_notes_and_rejects_other(self):
        self.assertEqual(acquisition.SUPPLIED_TEXT_NOTE, SUPPLIED_TEXT_NOTE)
        for label, note in (("new", SUPPLIED_TEXT_NOTE), ("legacy", LEGACY_SUPPLIED_TEXT_NOTE)):
            records = {
                "source": {
                    f"src-{label}": {
                        "id": f"src-{label}",
                        "provider": "fulltext",
                        "capture_method": "supplied_file",
                        "origin_verified": False,
                        "imported": True,
                        "http_status": None,
                        "supplied": dict(_origin(), evidence="reported_by_agent", note=note),
                    }
                }
            }
            self.assertEqual(acquisition.check_supplied_sources(records), [f"src-{label}"])
        bad_records = {
            "source": {
                "src-bad": {
                    "id": "src-bad",
                    "provider": "fulltext",
                    "capture_method": "supplied_file",
                    "origin_verified": False,
                    "imported": True,
                    "http_status": None,
                    "supplied": dict(_origin(), evidence="reported_by_agent", note="Unrecognized note."),
                }
            }
        }
        with self.assertRaises(ResearchError) as caught:
            acquisition.check_supplied_sources(bad_records)
        self.assertEqual(caught.exception.code, "source_mismatch")

    def test_build_search_receipt_groups_row_disposition_guidance_by_source(self):
        value = {"id": "search-1"}
        page_groups = [{"id": "g1", "query": "example", "excluded_items": []}]
        pending = [
            {"code": "invalid_work", "group_id": "g1", "source_id": "src-b", "index": 3},
            {"code": "invalid_work", "group_id": "g1", "source_id": "src-a", "index": 1},
            {"code": "invalid_work", "group_id": "g1", "source_id": "src-b", "index": 0},
            {"code": "invalid_work", "group_id": "g1", "source_id": "src-c"},
        ]
        receipt = literature.build_search_receipt(value, [], pending, page_groups, [])
        self.assertEqual(
            [(entry["source_id"], entry["indexes"]) for entry in receipt["row_disposition_guidance"]],
            [("src-a", [1]), ("src-b", [0, 3])],
        )
        clean = literature.build_search_receipt(value, [], [], page_groups, [])
        self.assertNotIn("row_disposition_guidance", clean)


if __name__ == "__main__":
    unittest.main()
