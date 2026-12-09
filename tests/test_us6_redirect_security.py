"""Refused redirects never read or publish credential-bearing response bytes."""

from __future__ import annotations

import io
import json
import tempfile
import traceback
import unittest
from pathlib import Path
from unittest.mock import patch

from research_harness import acquisition, principles
from research_harness.artifacts import ArtifactStore
from research_harness.evidence import prepare_sources, put_sources
from research_harness.http import HttpFailure, RawResponse
from research_harness.storage import Store
from research_fixtures import client, crossref, json_response, make_http_client


PUBLIC_URL = "https://publisher.example/article"
IDENTIFIER = "doi:10.1234/example"
SENTINEL = "synthetic-redirect-credential-605"
SIGNED_URL = "https://files.example/article.pdf?sig=" + SENTINEL


class CountReads(io.BytesIO):
    def __init__(self, body):
        super().__init__(body)
        self.reads = 0

    def read(self, amount):
        self.reads += 1
        return super().read(amount)


class RedirectSecurityTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.artifacts = ArtifactStore(self.root)

    def make_redirect(self, target=SIGNED_URL, *, extra_headers=None):
        body = ("Moved to " + target).encode()
        stream = CountReads(body)
        requests, resolutions = [], []

        def resolve(host, timeout):
            resolutions.append(host)
            return ["93.184.216.34"]

        def send(url, headers, *, address, timeout):
            requests.append((url, dict(headers)))
            if len(requests) > 1:
                raise AssertionError("A refused target must not be requested")
            response_headers = {"Location": target, "Content-Length": str(len(body))}
            response_headers.update(extra_headers or {})
            return RawResponse(302, response_headers, stream, address)

        http = make_http_client(transport=send, resolver=resolve, max_retries=0)
        return http, stream, requests, resolutions, len(body)

    def fetch(self, http, streaming):
        if streaming:
            return http.get_stream(PUBLIC_URL, self.artifacts, max_bytes=4096,
                                   max_retained_bytes=8192, total_timeout=30)
        return http.get(PUBLIC_URL)

    def test_signed_redirect_omits_body_before_reads_or_artifact_writes(self):
        for streaming in (False, True):
            with self.subTest(streaming=streaming):
                http, stream, requests, resolutions, declared = self.make_redirect()
                with patch.object(self.artifacts, "put", wraps=self.artifacts.put) as put, \
                     patch.object(self.artifacts, "put_stream", wraps=self.artifacts.put_stream) as put_stream:
                    with self.assertRaises(HttpFailure) as caught:
                        self.fetch(http, streaming)
                    failure = caught.exception
                    self.assertEqual(stream.reads, 0)
                    sources = prepare_sources(self.artifacts, failure.attempts, "fulltext", "refused",
                                              requested_identifier=IDENTIFIER)
                    self.assertEqual(put.call_count, 0)
                    self.assertEqual(put_stream.call_count, 0)
                self.assertEqual(failure.code, "unsafe_url")
                self.assertEqual(resolutions, ["publisher.example"])
                self.assertEqual([row[0] for row in requests], [PUBLIC_URL])
                self.assertTrue(stream.closed)
                attempt = failure.attempts[0]
                self.assertIn("response", attempt)
                self.assertIsNone(attempt["response"])
                self.assertNotIn("body", attempt)
                self.assertNotIn("size", attempt)
                self.assertNotIn("sha256", attempt)
                self.assertFalse(attempt["complete"])
                self.assertEqual(attempt["body_retention"], "omitted_unsafe_redirect")
                self.assertEqual(attempt["declared_content_length"], declared)
                hop = {"number": 1, "from": PUBLIC_URL, "target_host": "files.example",
                       "refused_parameters": ["sig"]}
                self.assertEqual(attempt["redirect"], hop)
                self.assertEqual(failure.details, {"redirect": hop})
                self.assertEqual(sources[0]["redirect"], hop)
                self.assertEqual(sources[0]["body_retention"], "omitted_unsafe_redirect")
                self.assertEqual(sources[0]["declared_content_length"], declared)
                self.assertIsNone(sources[0]["response"])
                self.assertFalse(sources[0]["response_complete"])
                for value in (failure.attempts, failure.as_dict(), sources, str(failure)):
                    self.assertNotIn(SENTINEL, repr(value))
                    self.assertNotIn(SIGNED_URL, repr(value))
                self.assertEqual(list(self.root.rglob("objects/*")), [])

    def test_acquisition_persists_no_credential_in_receipts_records_or_files(self):
        store = Store(self.root, create=True)
        principles.initialize_research(store, {"profile": "research", "target": None,
            "preparation_policy": "exhaustive-v1"}, expected_revision=0, request_id="init")
        http, _, _ = client([json_response(crossref())])
        acquisition.acquire_work(store, IDENTIFIER, http=http,
            expected_revision=store.revision, request_id="metadata")
        http, stream, _, _, _ = self.make_redirect()
        result = acquisition.acquire_fulltext(store, IDENTIFIER, PUBLIC_URL, http=http,
            expected_revision=store.revision, request_id="refused")
        self.assertEqual(stream.reads, 0)
        self.assertEqual(result["status"], "pending")
        source = store.snapshot()["records"]["source"][result["capture"]["source_id"]]
        self.assertIsNone(source["response"])
        self.assertFalse(source["response_complete"])
        self.assertNotIn(SENTINEL, json.dumps(store.snapshot()))
        self.assertNotIn(SENTINEL, json.dumps(result))
        for path in self.root.rglob("*"):
            if path.is_file():
                self.assertNotIn(SENTINEL.encode(), path.read_bytes(), str(path.relative_to(self.root)))

    def test_redirect_guidance_keeps_the_original_public_origin(self):
        from research_harness.source_acquisition_diagnostics import describe_fulltext_failure

        for streaming in (False, True):
            with self.subTest(streaming=streaming):
                http, _, _, _, _ = self.make_redirect()
                with self.assertRaises(HttpFailure) as caught:
                    self.fetch(http, streaming)
                [pending] = describe_fulltext_failure(IDENTIFIER, PUBLIC_URL, caught.exception)
                self.assertEqual(pending["message"], "Fulltext acquisition stopped at redirect 1 from "
                    "https://publisher.example/article to host files.example. The target failed the public-URL "
                    "policy. The target URL and redirect body were not retained. Save the source through an "
                    "authorized method, then use import-fulltext with the original public URL as origin.obtained_from.")
                self.assertEqual(pending["next_steps"], [{"command": "import-fulltext", "payload": {
                    "identifier": IDENTIFIER, "origin": {"obtained_from": PUBLIC_URL}}}])
                self.assertNotIn(SENTINEL, json.dumps(pending))

    def test_safe_redirects_preserve_bodies_and_strip_cross_host_request_credentials(self):
        for streaming in (False, True):
            with self.subTest(streaming=streaming):
                http, wire, _ = client([(302, {"Location": "https://files.example/article.pdf"}, b"Moved."),
                    (200, {"Content-Type": "application/pdf"}, b"%PDF-synthetic")], max_retries=0)
                if streaming:
                    result = http.get_stream(PUBLIC_URL, self.artifacts, max_bytes=4096, max_retained_bytes=8192,
                        total_timeout=30, headers={"Authorization": "synthetic-header"})
                    self.assertEqual(self.artifacts.read(result.response), b"%PDF-synthetic")
                    self.assertEqual(self.artifacts.read(result.attempts[0]["response"]), b"Moved.")
                else:
                    result = http.get(PUBLIC_URL, headers={"Authorization": "synthetic-header"})
                    self.assertEqual(result.body, b"%PDF-synthetic")
                    self.assertEqual(result.attempts[0]["body"], b"Moved.")
                self.assertEqual(len(wire.requests), 2)
                self.assertNotIn("Authorization", wire.requests[1][1])
                self.assertTrue(all(attempt["complete"] for attempt in result.attempts))

    def test_refused_parameters_and_exception_chains_never_expose_url_components(self):
        targets = [
            ("https://files.example/private?X-Amz-Signature=" + SENTINEL, ["X-Amz-Signature"]),
            ("https://files.example/private?%73ig=" + SENTINEL, ["sig"]),
            ("https://files.example/private?custom-token=" + SENTINEL, ["credential_parameter"]),
            ("https://files.example/private?bad%0Aname=value&sig=" + SENTINEL, ["credential_parameter", "sig"]),
            ("https://user:" + SENTINEL + "@files.example/private", []),
            ("https://files.example:" + SENTINEL + "/private", []),
            ("https://[invalid/" + SENTINEL, []),
            ("http://files.example/private?sig=" + SENTINEL, ["sig"]),
        ]
        for streaming in (False, True):
            for target, parameters in targets:
                with self.subTest(streaming=streaming, target=target):
                    http, stream, requests, resolutions, _ = self.make_redirect(target)
                    with self.assertRaises(HttpFailure) as caught:
                        self.fetch(http, streaming)
                    failure = caught.exception
                    self.assertEqual(failure.code, "unsafe_url")
                    self.assertEqual(stream.reads, 0)
                    self.assertEqual(len(requests), 1)
                    self.assertEqual(resolutions, ["publisher.example"])
                    hop = failure.details["redirect"]
                    self.assertEqual(hop["refused_parameters"], parameters)
                    self.assertEqual(hop["target_host"], "unknown" if "[invalid" in target else "files.example")
                    self.assertNotIn(SENTINEL, repr(failure.attempts))
                    self.assertNotIn(SENTINEL, "".join(traceback.format_exception(type(failure), failure, failure.__traceback__)))

    def test_refusal_precedes_length_encoding_and_retry_after_processing(self):
        for streaming in (False, True):
            for headers in ({"Content-Length": "999999", "Content-Encoding": "gzip", "Retry-After": "3600"},
                            {"Content-Length": "not-a-length"}):
                with self.subTest(streaming=streaming, headers=headers):
                    http, stream, _, _, _ = self.make_redirect(extra_headers=headers)
                    with self.assertRaises(HttpFailure) as caught:
                        self.fetch(http, streaming)
                    self.assertEqual(caught.exception.code, "unsafe_url")
                    self.assertEqual(stream.reads, 0)
                    attempt = caught.exception.attempts[0]
                    if headers["Content-Length"] == "999999":
                        self.assertEqual(attempt["declared_content_length"], 999999)
                    else:
                        self.assertNotIn("declared_content_length", attempt)
                    self.assertNotIn("body", attempt)
                    self.assertIsNone(attempt["response"])

    def test_refused_redirect_does_not_retain_headers_echoing_the_target_credentials(self):
        for streaming in (False, True):
            with self.subTest(streaming=streaming):
                http, stream, _, _, _ = self.make_redirect(extra_headers={
                    "ETag": SIGNED_URL, "Content-Length": SENTINEL, "Content-Type": SENTINEL})
                with self.assertRaises(HttpFailure) as caught:
                    self.fetch(http, streaming)
                self.assertEqual(stream.reads, 0)
                self.assertNotIn(SENTINEL, repr(caught.exception.attempts))
                sources = prepare_sources(self.artifacts, caught.exception.attempts, "fulltext", "echoed-headers")
                self.assertNotIn(SENTINEL, repr(sources))

    def test_invalid_redirect_header_is_refused_before_url_normalization(self):
        for streaming in (False, True):
            with self.subTest(streaming=streaming):
                http, stream, _, _, _ = self.make_redirect("\nhttps://files.example/article")
                with self.assertRaises(HttpFailure) as caught:
                    self.fetch(http, streaming)
                self.assertEqual(caught.exception.code, "unsafe_url")
                self.assertEqual(stream.reads, 0)

    def test_streamed_refusal_persists_only_sanitized_source_and_pending_receipt(self):
        from research_harness.source_acquisition_diagnostics import describe_fulltext_failure

        http, stream, _, _, _ = self.make_redirect()
        with self.assertRaises(HttpFailure) as caught:
            self.fetch(http, True)
        failure = caught.exception
        sources = prepare_sources(self.artifacts, failure.attempts, "fulltext", "streamed-refusal",
                                  requested_identifier=IDENTIFIER)
        pending = describe_fulltext_failure(IDENTIFIER, PUBLIC_URL, failure)
        store = Store(self.root, create=True)

        def commit(transaction):
            put_sources(transaction, sources)
            return {"status": "pending", "pending": pending, "source_ids": [source["id"] for source in sources]}

        receipt = store.mutate("source.capture", {}, commit, expected_revision=0, request_id="streamed-refusal")
        self.assertEqual(stream.reads, 0)
        self.assertNotIn(SENTINEL, json.dumps(receipt))
        self.assertNotIn(SENTINEL, json.dumps(store.snapshot()))
        for path in self.root.rglob("*"):
            if path.is_file():
                self.assertNotIn(SENTINEL.encode(), path.read_bytes(), str(path.relative_to(self.root)))

    def test_later_refusal_numbers_hops_and_keeps_the_first_origin_for_import(self):
        from research_harness.source_acquisition_diagnostics import describe_fulltext_failure

        for streaming in (False, True):
            with self.subTest(streaming=streaming):
                http, wire, _ = client([(302, {"Location": "/public-step"}, b"Safe redirect."),
                    (302, {"Location": SIGNED_URL}, SENTINEL.encode())], max_retries=0)
                with self.assertRaises(HttpFailure) as caught:
                    self.fetch(http, streaming)
                hop = caught.exception.details["redirect"]
                self.assertEqual(hop["number"], 2)
                self.assertEqual(hop["from"], "https://publisher.example/public-step")
                self.assertEqual(len(wire.requests), 2)
                [pending] = describe_fulltext_failure(IDENTIFIER, PUBLIC_URL, caught.exception)
                self.assertEqual(pending["next_steps"][0]["payload"]["origin"], {"obtained_from": PUBLIC_URL})
                self.assertNotIn(SENTINEL, repr(caught.exception.attempts))

    def test_missing_location_and_redirect_limit_omit_headers_and_body(self):
        cases = [
            ("missing_location", [(302, {"ETag": SENTINEL, "Content-Length": "12"}, SENTINEL.encode())], {}, "invalid_redirect"),
            ("empty_location", [(302, {"Location": "", "ETag": SENTINEL}, SENTINEL.encode())], {}, "invalid_redirect"),
            ("redirect_limit", [(302, {"Location": "/next-hop", "ETag": SENTINEL, "Content-Length": "9"}, SENTINEL.encode())], {"max_redirects": 0}, "redirect_limit"),
        ]
        for label, responses, kwargs, expected_code in cases:
            for streaming in (False, True):
                with self.subTest(case=label, streaming=streaming):
                    http, wire, _ = client(responses, max_retries=0, **kwargs)
                    with self.assertRaises(HttpFailure) as caught:
                        self.fetch(http, streaming)
                    self.assertEqual(caught.exception.code, expected_code)
                    self.assertEqual(len(wire.requests), 1)
                    [attempt] = caught.exception.attempts
                    self.assertEqual(attempt["headers"], {})
                    self.assertNotIn("body", attempt)
                    self.assertIsNone(attempt["response"])
                    self.assertFalse(attempt["complete"])
                    self.assertEqual(attempt["body_retention"], "omitted_unsafe_redirect")
                    self.assertNotIn(SENTINEL, repr(caught.exception.attempts))
                    sources = prepare_sources(self.artifacts, caught.exception.attempts, "fulltext", f"refused-{label}")
                    self.assertNotIn(SENTINEL, repr(sources))


if __name__ == "__main__":
    unittest.main()
