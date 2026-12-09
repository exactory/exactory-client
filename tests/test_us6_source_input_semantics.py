"""Source input diagnostics preserve provenance and measured acquisition facts."""

from __future__ import annotations

import copy
import importlib
import io
import socket
import tempfile
import unittest
from pathlib import Path

import test_research_problem_openness_minimum as minimum_fixtures
from research_harness import acquisition, problem_openness, reading
from research_harness.artifacts import ArtifactStore
from research_harness.errors import ResearchError
from research_harness.evidence import prepare_sources
from research_harness.http import HttpFailure, RawResponse
from research_fixtures import make_http_client


IDENTIFIER = "doi:10.1234/example"
PUBLIC_URL = "https://publisher.example/article"


def load_diagnostics():
    return importlib.import_module("research_harness.source_acquisition_diagnostics")


class SourceInputSemanticsTests(unittest.TestCase):
    def test_fixed_supplied_notes_accept_only_the_two_supported_statements(self):
        diagnostics = load_diagnostics()
        neutral = ("The saver named in saved_by reported this text. The harness did not fetch it and did not "
                   "verify its origin. A finding states when a decisive judgment rests on this supplied text.")
        legacy = ("A person saved this text. The harness did not fetch it and did not verify its origin. "
                  "A finding states when a decisive judgment rests on this supplied text.")
        self.assertEqual(diagnostics.SUPPLIED_TEXT_NOTE, neutral)
        self.assertEqual(diagnostics.LEGACY_SUPPLIED_TEXT_NOTE, legacy)
        for value in (neutral, legacy):
            self.assertTrue(diagnostics.is_supported_supplied_note(value))
        for value in (None, [], {}, 1, neutral + " ", legacy.replace("did not verify", "verified")):
            with self.subTest(value=value):
                self.assertFalse(diagnostics.is_supported_supplied_note(value))

    def test_supplied_note_support_does_not_qualify_forged_provenance_labels(self):
        source = {"id": "supplied", "provider": "fulltext", "capture_method": "supplied_file",
            "origin_verified": False, "imported": True, "http_status": None,
            "supplied": {"saved_by": "A synthetic agent", "obtained_from": PUBLIC_URL,
                         "obtained_at": "2026-12-08T12:00:00Z", "statement": "Saved the complete file.",
                         "evidence": "reported_by_agent", "note": acquisition.SUPPLIED_TEXT_NOTE}}
        self.assertEqual(acquisition.check_supplied_sources({"source": {"supplied": source}}), ["supplied"])
        for changes in ({"origin_verified": True}, {"capture_method": "http"}, {"http_status": 200},
                        {"imported": False}, {"provider": "arxiv"}):
            with self.subTest(changes=changes), self.assertRaises(ResearchError) as caught:
                acquisition.check_supplied_sources({"source": {"supplied": dict(source, **changes)}})
            self.assertEqual(caught.exception.code, "source_mismatch")
        bad = copy.deepcopy(source)
        bad["supplied"]["evidence"] = "verified_by_harness"
        with self.assertRaises(ResearchError):
            acquisition.check_supplied_sources({"source": {"supplied": bad}})

    def test_timeout_and_unread_http_status_retain_distinct_facts_without_availability_credit(self):
        class StalledBody(io.BytesIO):
            def read(self, amount):
                if self.tell():
                    raise socket.timeout("synthetic body stall")
                return super().read(3)

        for streaming in (False, True):
            for status in (200, 403):
                with self.subTest(streaming=streaming, status=status), tempfile.TemporaryDirectory() as directory:
                    artifacts = ArtifactStore(Path(directory))
                    http = make_http_client(max_retries=0, resolver=lambda host, timeout: ["93.184.216.34"],
                        transport=lambda *args, **kwargs: RawResponse(status, {"Content-Length": "9"},
                                                                    StalledBody(b"prefix"), kwargs["address"]))
                    with self.assertRaises(HttpFailure) as caught:
                        if streaming:
                            http.get_stream(PUBLIC_URL, artifacts, max_bytes=32, max_retained_bytes=64, total_timeout=30)
                        else:
                            http.get(PUBLIC_URL)
                    failure = caught.exception
                    pending = load_diagnostics().describe_fulltext_failure(IDENTIFIER, PUBLIC_URL, failure)
                    timeout = pending[0]
                    self.assertEqual(timeout["code"], "timeout")
                    self.assertEqual(timeout["bytes_received"], 3)
                    self.assertEqual(timeout["timeout_seconds"], 30)
                    self.assertIn("elapsed_seconds", timeout)
                    self.assertEqual(timeout["message"], "The transfer timed out after receiving 3 bytes. Use "
                        "fulltext-start and fulltext-resume for a resumable transfer if the server supports byte "
                        "ranges, or save the complete file and use import-fulltext.")
                    self.assertEqual([step["command"] for step in timeout["next_steps"]],
                                     ["fulltext-start", "fulltext-resume", "import-fulltext"])
                    self.assertEqual(pending[1]["code"], "incomplete_http_body")
                    self.assertEqual(pending[1]["http_status"], status)
                    self.assertEqual(pending[1]["message"], f"The server returned HTTP {status}, but the response "
                        "body was not captured completely. This does not establish source unavailability. "
                        "Retain the source gap or supply a complete capture.")
                    source = prepare_sources(artifacts, failure.attempts, "fulltext", "stalled",
                                             requested_identifier=IDENTIFIER)[0]
                    self.assertEqual(source["http_status"], status)
                    self.assertFalse(source["response_complete"])
                    self.assertFalse(reading._terminal_origin_capture({}, source, IDENTIFIER, "fulltext",
                                                                     {"allowed_statuses": [403]}))

    def test_network_failure_after_unread_403_does_not_establish_unavailability(self):
        class UnreadBody:
            def read(self, amount):
                raise OSError("synthetic connection closed")

            def close(self):
                pass

        for streaming in (False, True):
            with self.subTest(streaming=streaming), tempfile.TemporaryDirectory() as directory:
                artifacts = ArtifactStore(Path(directory))
                http = make_http_client(max_retries=0, resolver=lambda host, timeout: ["93.184.216.34"],
                    transport=lambda *args, **kwargs: RawResponse(403, {}, UnreadBody(), kwargs["address"]))
                with self.assertRaises(HttpFailure) as caught:
                    if streaming:
                        http.get_stream(PUBLIC_URL, artifacts, max_bytes=32, max_retained_bytes=64, total_timeout=30)
                    else:
                        http.get(PUBLIC_URL)
                pending = load_diagnostics().describe_fulltext_failure(IDENTIFIER, PUBLIC_URL, caught.exception)
                self.assertEqual(pending[0], {"code": "network_error"})
                self.assertEqual(pending[1]["http_status"], 403)
                source = prepare_sources(artifacts, caught.exception.attempts, "fulltext", "unread",
                                         requested_identifier=IDENTIFIER)[0]
                self.assertFalse(source["response_complete"])
                self.assertFalse(reading._terminal_origin_capture({}, source, IDENTIFIER, "fulltext",
                                                                 {"allowed_statuses": [403]}))

    def test_failure_diagnostics_discard_unstructured_error_details(self):
        secret = "synthetic-diagnostic-credential-605"
        failure = HttpFailure("network_error", secret, [], {"location": secret, "target": secret})
        pending = load_diagnostics().describe_fulltext_failure(IDENTIFIER, PUBLIC_URL, failure)
        self.assertEqual(pending, [{"code": "network_error"}])
        self.assertNotIn(secret, repr(pending))


class ScreeningInputTests(unittest.TestCase):
    def setUp(self):
        self.case = minimum_fixtures.ProblemOpennessMinimumTests()
        self.addCleanup(self.case.doCleanups)
        self.case.setUp()
        search = self.case.search()
        self.spec = {"assignment_id": "screening", "reviewer_id": "synthetic-assessor",
            "minimum": {"searches": [{"formulation": self.case.selected["statement"], "search_id": search["id"]}],
                        "settling_work_id": None, "duplicate_resolutions": []}}

    def test_empty_and_omitted_screening_evidence_produce_identical_packet_bytes(self):
        f = self.case
        omitted = problem_openness.export_openness(f.store, self.spec, f.root / "omitted")
        empty = problem_openness.export_openness(f.store, dict(self.spec, source_evidence=[]), f.root / "empty")
        self.assertEqual(f.artifacts.read(omitted["native_packet"]), f.artifacts.read(empty["native_packet"]))

    def test_malformed_screening_values_refuse_with_actionable_type_guidance(self):
        for value in (None, "", {}, False, 0):
            with self.subTest(value=value), self.assertRaises(ResearchError) as caught:
                problem_openness.export_openness(self.case.store, dict(self.spec, source_evidence=value),
                                                self.case.root / "invalid")
            self.assertEqual(caught.exception.code, "openness_screening_evidence_mismatch")
            self.assertEqual(caught.exception.message, "source_evidence must be a list. Omit it or use [] when "
                             "no captured response is supplied as screening evidence.")

    def test_nonempty_screening_list_keeps_existing_binding_validation(self):
        with self.assertRaises(ResearchError):
            problem_openness.export_openness(self.case.store, dict(self.spec,
                source_evidence=[{"source_id": "absent", "reason": "Inspect this source."}]), self.case.root / "unknown")


if __name__ == "__main__":
    unittest.main()
