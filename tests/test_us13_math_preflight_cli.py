"""Submission and rendered readback controls for the US13 CLI contract."""

from __future__ import annotations

import contextlib
import copy
import html
import http.client
import importlib.machinery
import importlib.util
import io
import json
import os
import re
import stat
import tempfile
import unittest
import urllib.error
import urllib.parse
from pathlib import Path
from unittest.mock import patch

PUBLIC_ID = "656c336e-e892-4c47-80d2-a71d022f4116"
MATH_FIELDS = ["statement", "statementDetails", "motivation", "currentState", "resolutionCriteria"]
RENDERER = {"tokenizer": "exactory-math-text-v1", "katex_version": "0.18.4",
            "options": {"throwOnError": False, "maxSize": 10, "trust": False}}
HISTORICAL = (r"\big\langle Q_\sigma,\ \big\llbracket F_\sigma F_\sigma^{\mathsf T}"
              r"\big\rrbracket_\sigma\big\rangle,\qquad Q_\sigma\succeq0.")
CORRECTED = HISTORICAL.replace(r"\big\llbracket", r"\llbracket").replace(r"\big\rrbracket", r"\rrbracket")


def fixture_formulas(text):
    """Produce transport fixtures, independently of the CLI's report validator."""
    formulas, position = [], 0
    pattern = re.compile(r"\$\$([^$]+)\$\$|\$([^$\n]+)\$")
    while True:
        match = pattern.search(text, position)
        if match is None:
            return formulas
        display = match.group(1) is not None
        expression = match.group(1) if display else match.group(2)
        trimmed = expression.strip(" \t\n\r\v\f\u00a0\ufeff")
        if not trimmed or (not display and trimmed != expression):
            position = match.start() + 1
            continue
        formulas.append({"tex": trimmed, "display": display,
                         "start": len(text[:match.start()].encode("utf-16-le")) // 2,
                         "end": len(text[:match.end()].encode("utf-16-le")) // 2})
        position = match.end()


def preflight_report(body):
    fields = MATH_FIELDS + (["changesIfResolved"] if "changesIfResolved" in body else [])
    return {"protocol": "exactory-math-render-preflight-v1", "renderer": copy.deepcopy(RENDERER),
            "math_fields": fields, "unsupported_fields": [], "valid": True, "errors": [],
            "fields": {field: {"present": field in body,
                               "formulas": fixture_formulas(body.get(field, ""))} for field in fields}}


def public_detail(body, public_id=PUBLIC_ID):
    detail = {field: body[field] for field in ("title", "area", "statement", "motivation", "currentState",
                                              "resolutionCriteria", "citations")}
    detail.update(id=public_id, status="open", removed=False, statementDetails=body.get("statementDetails"))
    if "changesIfResolved" in body:
        detail["changesIfResolved"] = body["changesIfResolved"]
    return detail


def public_html(body, public_id=PUBLIC_ID):
    report = preflight_report(body)
    page = [f'<main data-math-problem-id="{html.escape(public_id)}" '
            f'data-math-renderer="{html.escape(json.dumps(RENDERER), quote=True)}">',
            f'<h1>{html.escape(body["title"])}</h1>']
    for field, entry in report["fields"].items():
        if not entry["present"]:
            continue
        page.append(f'<section data-math-field="{field}">')
        for formula in entry["formulas"]:
            if formula["display"]:
                page.append('<span class="katex-display">')
            page.append('<span class="katex"><span class="katex-mathml"><math><semantics><mrow><mi>x</mi></mrow>'
                        '<annotation encoding="application/x-tex">' + html.escape(formula["tex"]) +
                        '</annotation></semantics></math></span><span class="katex-html" '
                        'aria-hidden="true">rendered</span></span>')
            if formula["display"]:
                page.append('</span>')
        page.append('</section>')
    return ''.join(page) + '</main>'


class _FakeResponse(io.BytesIO):
    def __init__(self, body, status=200):
        super().__init__(body)
        self.status = status

    def getcode(self):
        return self.status


def _load_cli():
    path = Path(__file__).resolve().parents[1] / "bin" / "exactory"
    loader = importlib.machinery.SourceFileLoader("us13_exactory_cli", str(path))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    return module


class TestMathPreflightCli(unittest.TestCase):
    def setUp(self):
        self.cli = _load_cli()
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        self.receipt = self.root / "receipt.json"
        environment = patch.dict(os.environ, {"EXACTORY_API_KEY": "us13-private-test-key",
                                              "EXACTORY_API_URL": "https://api.test",
                                              "XDG_STATE_HOME": str(self.root / "state")})
        environment.start()
        self.addCleanup(environment.stop)
        self.sent = []
        self.body = None
        self.report_change = lambda report: report
        self.detail_change = lambda detail: detail
        self.html_change = lambda page: page
        self.creation = {"id": PUBLIC_ID}
        self.preflight_status = 200
        self.page_status = 200
        self.citations = self.root / "citations.json"
        self.citations.write_text(json.dumps([{"citation": "An independently checked source.",
                                             "locator": "https://example.org/source"}]))
        transport = patch.object(self.cli, "open_url_within_origin", self.answer)
        transport.start()
        self.addCleanup(transport.stop)

    def argv(self, *extra, receipt=True, expression=CORRECTED):
        args = ["post-problem", "--title", "A mathematical problem", "--area", "math.CO",
                "--statement", "s" * 60 + "\n---\n$$" + expression + "$$",
                "--motivation", "m" * 120, "--current-state", "c" * 120,
                "--resolution-criteria", "r" * 60, "--citations-file", str(self.citations), *extra]
        return args + (["--receipt-file", str(self.receipt)] if receipt else [])

    def run_cli(self, argv, code=0):
        args = self.cli._build_parser().parse_args(argv)
        self.cli._API_BASE_URL = self.cli._read_checked_api_base_url()
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            if code:
                with self.assertRaises(SystemExit) as caught:
                    args.handler(args)
                self.assertEqual(caught.exception.code, code)
            else:
                args.handler(args)
        return out.getvalue(), err.getvalue()

    def answer(self, request, timeout=None):
        self.sent.append(request)
        path = urllib.parse.urlsplit(request.full_url).path
        if request.get_method() == "POST" and path.endswith("/preflight"):
            self.body = json.loads(request.data)
            if self.preflight_status != 200:
                raise urllib.error.HTTPError(request.full_url, self.preflight_status, "unavailable", {}, io.BytesIO(b'{}'))
            return _FakeResponse(json.dumps(self.report_change(preflight_report(self.body))).encode())
        if request.get_method() == "POST":
            self.assertEqual(path, "/api/v1/math-problems")
            if self.body is not None:
                self.assertEqual(json.loads(request.data), self.body)
            return _FakeResponse(json.dumps(self.creation).encode(), 201)
        if path.startswith("/api/v1/math-problems/"):
            return _FakeResponse(json.dumps(self.detail_change(public_detail(self.body))).encode())
        self.assertEqual(path, "/math/" + PUBLIC_ID)
        return _FakeResponse(self.html_change(public_html(self.body)).encode(), self.page_status)

    def creation_count(self):
        return sum(request.get_method() == "POST" and urllib.parse.urlsplit(request.full_url).path ==
                   "/api/v1/math-problems" for request in self.sent)

    def retry(self, code=0, public_id=PUBLIC_ID):
        return self.run_cli(["verify-problem", public_id, "--receipt-file", str(self.receipt)], code)

    def test_render_failure_retains_id_then_get_only_retry_never_recreates(self):
        diagnostic = "ParseError: Invalid delimiter type 'htmlmathml'"
        self.html_change = lambda page: page.replace('<span class="katex">',
            '<span class="katex-error" title="ParseError: Invalid delimiter type &#39;htmlmathml&#39;">' +
            html.escape(HISTORICAL) + '</span><span class="katex">', 1)
        out, err = self.run_cli(self.argv(), 1)
        self.assertEqual(json.loads(out), self.creation)
        self.assertIn(diagnostic, err)
        self.assertIn(HISTORICAL, err)
        self.assertIn("statementDetails", err)
        self.assertIn(PUBLIC_ID, err)
        self.assertIn("Do not post", err)
        saved = json.loads(self.receipt.read_text())
        self.assertEqual(saved["public_id"], PUBLIC_ID)
        self.assertEqual(saved["submission_state"], "created")
        self.assertEqual(saved["verification"]["status"], "failed")
        self.html_change = lambda page: page
        start = len(self.sent)
        self.retry()
        self.assertTrue(all(request.get_method() == "GET" for request in self.sent[start:]))
        self.assertEqual(self.creation_count(), 1)
        self.assertEqual(json.loads(self.receipt.read_text())["verification"]["status"], "verified")

    def test_historical_preflight_error_stops_before_creation(self):
        def invalid(report):
            report.update(valid=False, errors=[{"field": "statementDetails", "formula_index": 0,
                          "expression": HISTORICAL, "diagnostic": "Invalid delimiter type 'htmlmathml'"}])
            return report
        self.report_change = invalid
        _, err = self.run_cli(self.argv(expression=HISTORICAL, receipt=False), 1)
        self.assertIn("htmlmathml", err)
        self.assertEqual(self.creation_count(), 0)

    def test_unsupported_sixth_field_is_refused_before_creation(self):
        self.report_change = lambda report: dict(report, unsupported_fields=["changesIfResolved"], valid=False)
        _, err = self.run_cli(self.argv("--changes-if-resolved", "x" * 100), 1)
        self.assertIn("changesIfResolved", err)
        self.assertEqual(self.creation_count(), 0)

    def test_unavailable_preflight_is_refused_before_creation(self):
        self.preflight_status = 404
        self.run_cli(self.argv(), 1)
        self.assertEqual(self.creation_count(), 0)

    def test_malformed_or_incompatible_reports_fail_closed(self):
        mutations = [lambda r: dict(r, protocol="unknown"), lambda r: dict(r, valid=1),
                     lambda r: dict(r, fields={}), lambda r: dict(r, renderer={}),
                     lambda r: dict(r, renderer=dict(RENDERER, katex_version="0.19.0")),
                     lambda r: dict(r, unsupported_fields=["changesIfResolved"]),
                     lambda r: dict(r, math_fields=r["math_fields"][:-1]),
                     lambda r: dict(r, fields=dict(r["fields"], statementDetails={"present": True, "formulas": []}))]
        for mutation in mutations:
            with self.subTest(mutation=mutation):
                self.report_change = mutation
                self.run_cli(self.argv(), 1)
                self.assertEqual(self.creation_count(), 0)

    def test_json_comparisons_preserve_every_historical_field_and_presence(self):
        self.creation["changesIfResolved"] = "x" * 100
        self.run_cli(self.argv("--changes-if-resolved", "x" * 100))
        for field in ("id", "title", "statement", "statementDetails", "area", "status", "removed", "motivation",
                      "currentState", "resolutionCriteria", "changesIfResolved", "citations"):
            for replacement in (None, "", "changed", "missing"):
                with self.subTest(field=field, replacement=replacement):
                    def mismatch(detail):
                        if replacement == "missing":
                            detail.pop(field)
                        else:
                            detail[field] = replacement
                        return detail
                    self.detail_change = mismatch
                    _, err = self.retry(1)
                    self.assertIn(field, err)
        self.assertEqual(self.creation_count(), 1)

    def test_script_style_template_hidden_and_escaped_errors_do_not_count(self):
        self.html_change = lambda page: page + (
            '<script>"<span class=\"katex-error\">fake</span>"</script>'
            '<style>.katex-error { color:red }</style><template><span class="katex-error">fake</span></template>'
            '<div hidden><span class="katex-error">fake</span></div>'
            '<div style="display: none"><span class="katex-error">fake</span></div>'
            '&lt;span class="katex-error"&gt;example&lt;/span&gt;')
        self.run_cli(self.argv())

    def test_missing_hidden_or_wrong_formula_containers_are_unverifiable(self):
        mutations = [lambda page: page.replace('data-math-field="statementDetails"', 'data-other="statementDetails"'),
                     lambda page: page.replace('<span class="katex">', '<span class="unrendered">'),
                     lambda page: page.replace('data-math-field="statementDetails"', 'hidden data-math-field="statementDetails"'),
                     lambda page: page.replace(html.escape(CORRECTED), "x+y"),
                     lambda page: page.replace('class="katex-display"', 'class="inline"')]
        self.run_cli(self.argv())
        for mutation in mutations:
            with self.subTest(mutation=mutation):
                self.html_change = mutation
                self.retry(1)

    def test_page_identity_visible_title_renderer_and_http_status_are_required(self):
        self.run_cli(self.argv())
        for mutation in (lambda page: page.replace(PUBLIC_ID, "wrong"),
                         lambda page: page.replace('<h1>', '<h1 hidden>'),
                         lambda page: page.replace('0.18.4', '0.19.0')):
            self.html_change = mutation
            self.retry(1)
        self.html_change = lambda page: page
        self.page_status = 503
        self.retry(1)

    def test_retry_rejects_changed_origin_or_id_without_any_request(self):
        self.run_cli(self.argv())
        count = len(self.sent)
        self.retry(1, "other-id")
        with patch.dict(os.environ, {"EXACTORY_API_URL": "https://elsewhere.test"}):
            self.retry(1)
        self.assertEqual(len(self.sent), count)

    def test_public_html_has_no_authorization_and_receipt_contains_no_key_or_header(self):
        self.run_cli(self.argv())
        public = [request for request in self.sent if '/math/' in request.full_url]
        self.assertEqual(len(public), 1)
        self.assertIsNone(public[0].get_header("Authorization"))
        saved = self.receipt.read_text()
        self.assertNotIn("us13-private-test-key", saved)
        self.assertNotIn("Authorization", saved)
        self.assertEqual(json.loads(saved)["payload"], self.body)

    def test_default_receipt_uses_state_directory_and_refuses_reuse(self):
        self.run_cli(self.argv(receipt=False))
        receipts = list((self.root / "state" / "exactory" / "math-posts").glob('*.json'))
        self.assertEqual(len(receipts), 1)
        self.assertEqual(json.loads(receipts[0].read_text())["public_id"], PUBLIC_ID)
        self.receipt = receipts[0]
        self.run_cli(self.argv(), 1)
        self.assertEqual(self.creation_count(), 1)

    def test_receipt_storage_failure_before_send_creates_nothing(self):
        with patch.object(self.cli.os, "replace", side_effect=OSError("storage unavailable")):
            self.run_cli(self.argv(), 1)
        self.assertEqual(self.creation_count(), 0)

    def test_receipt_failure_after_creation_reports_id_and_prohibits_reposting(self):
        replace = self.cli.os.replace
        def fail_id_update(source, destination):
            if json.loads(Path(source).read_text()).get("public_id"):
                raise OSError("storage failed after creation")
            return replace(source, destination)
        with patch.object(self.cli.os, "replace", side_effect=fail_id_update):
            _, err = self.run_cli(self.argv(), 1)
        self.assertIn(PUBLIC_ID, err)
        self.assertIn("Do not post", err)
        self.assertIn("verify-problem", err)
        self.assertEqual(self.creation_count(), 1)

    def test_receipt_is_durable_before_stdout_even_when_output_pipe_breaks(self):
        args = self.cli._build_parser().parse_args(self.argv())
        self.cli._API_BASE_URL = self.cli._read_checked_api_base_url()
        def broken_output(answer):
            saved = json.loads(self.receipt.read_text())
            self.assertEqual(saved["public_id"], PUBLIC_ID)
            self.assertEqual(saved["creation_response"], self.creation)
            raise BrokenPipeError("closed")
        with patch.object(self.cli, "_print_json", side_effect=broken_output):
            with self.assertRaises(BrokenPipeError):
                args.handler(args)
        self.retry()
        self.assertEqual(self.creation_count(), 1)

    def test_only_exact_preflight_post_skips_public_write_gate(self):
        with patch("research_harness.automatic_overrides.check_public_write") as gate:
            self.run_cli(self.argv())
        self.assertEqual(gate.call_count, 1)
        self.assertEqual(gate.call_args.args, ("post",))
        self.assertEqual(gate.call_args.kwargs["public_action"], "POST /api/v1/math-problems")

    def test_preflight_post_redirect_is_refused_by_real_same_origin_transport(self):
        from research_harness.same_origin import SameOriginRedirectHandler
        def redirect(request, timeout=None):
            self.sent.append(request)
            return SameOriginRedirectHandler().redirect_request(
                request, io.BytesIO(), 302, "redirect", {}, "https://api.test/redirect")
        with patch.object(self.cli, "open_url_within_origin", redirect):
            _, err = self.run_cli(self.argv(), 1)
        self.assertIn("does not follow a redirect of a POST", err)
        self.assertEqual(self.creation_count(), 0)

    def test_nested_fields_cannot_share_one_rendered_formula(self):
        argv = self.argv(expression="x")
        argv[argv.index("--statement") + 1] = "s" * 60 + "$x$\n---\n$x$"
        def nested(page):
            start = page.index('<section data-math-field="statement">')
            end = page.index('</section>', start) + len('</section>')
            return (page[:start] + '<section data-math-field="statement">' +
                    page[end:].replace('</section>', '</section></section>', 1))
        self.html_change = nested
        self.run_cli(argv, 1)

    def test_tex_annotation_without_rendered_presentation_is_unverifiable(self):
        self.html_change = lambda page: page.replace(
            '<span class="katex-html" aria-hidden="true">rendered</span>', '')
        self.run_cli(self.argv(), 1)

    def test_visually_present_aria_hidden_error_is_reported(self):
        self.html_change = lambda page: page + '<span class="katex-error" aria-hidden="true" title="bad">x</span>'
        _, err = self.run_cli(self.argv(), 1)
        self.assertIn("katex-error expression x; diagnostic bad", err)

    def test_empty_or_css_hidden_presentation_is_unverifiable(self):
        self.run_cli(self.argv())
        for presentation in ('<span class="katex-html" aria-hidden="true"></span>',
                             '<span class="katex-html" aria-hidden="true"><span></span></span>',
                             '<span class="katex-html" aria-hidden="true"><span><b hidden>x</b></span></span>',
                             '<span class="katex-html" style="display:none">x</span>'):
            self.html_change = lambda page: page.replace(
                '<span class="katex-html" aria-hidden="true">rendered</span>', presentation)
            self.retry(1)

    def test_sibling_fields_with_identical_formulas_are_verified_independently(self):
        argv = self.argv(expression="x")
        argv[argv.index("--statement") + 1] = "s" * 60 + "$x$\n---\n$x$"
        self.run_cli(argv)

    def test_unsupported_absent_sixth_field_is_not_a_successful_historical_comparison(self):
        self.run_cli(self.argv())
        verification = json.loads(self.receipt.read_text())["verification"]
        comparison = verification["comparisons"]["changesIfResolved"]
        self.assertIsNone(comparison["equal"])
        self.assertEqual(comparison["status"], "unsupported")
        self.assertEqual(verification["scope"], "submitted-content")
        self.assertEqual(verification["historical_comparison"], "incomplete")

    def test_supported_null_sixth_field_is_a_complete_presence_comparison(self):
        def supported(report):
            report["math_fields"].append("changesIfResolved")
            report["fields"]["changesIfResolved"] = {"present": False, "formulas": []}
            return report
        self.report_change = supported
        self.detail_change = lambda detail: dict(detail, changesIfResolved=None)
        self.run_cli(self.argv())
        verification = json.loads(self.receipt.read_text())["verification"]
        self.assertTrue(verification["comparisons"]["changesIfResolved"]["equal"])
        self.assertEqual(verification["historical_comparison"], "complete")

    def test_malformed_receipt_payload_is_refused_without_requests(self):
        self.run_cli(self.argv())
        saved = json.loads(self.receipt.read_text())
        saved["payload"] = []
        saved["payload_sha256"] = self.cli._math_payload_digest([])
        self.receipt.write_text(json.dumps(saved))
        count = len(self.sent)
        self.retry(1)
        self.assertEqual(len(self.sent), count)

    def test_uncertain_creation_is_retained_and_never_retried_automatically(self):
        original = self.answer
        def lost_answer(request, timeout=None):
            if request.get_method() == "POST" and urllib.parse.urlsplit(request.full_url).path == "/api/v1/math-problems":
                self.sent.append(request)
                raise urllib.error.URLError("connection reset after send")
            return original(request, timeout)
        with patch.object(self.cli, "open_url_within_origin", lost_answer):
            _, err = self.run_cli(self.argv(), 1)
        self.assertIn("uncertain", err)
        saved = json.loads(self.receipt.read_text())
        self.assertEqual(saved["submission_state"], "outcome_unknown")
        self.assertIsNone(saved["public_id"])
        self.assertEqual(self.creation_count(), 1)
        count = len(self.sent)
        self.retry(1)
        self.assertEqual(len(self.sent), count)

    def test_timeout_incomplete_non_json_and_server_error_keep_uncertain_receipt(self):
        class IncompleteResponse(_FakeResponse):
            def read(self):
                raise http.client.IncompleteRead(b'{"id":', 30)
        original = self.answer
        for failure in ("timeout", "incomplete", "non-json", "503"):
            with self.subTest(failure=failure):
                self.sent.clear()
                self.receipt = self.root / (failure + '.json')
                def lost_answer(request, timeout=None):
                    if request.get_method() == "POST" and urllib.parse.urlsplit(request.full_url).path == "/api/v1/math-problems":
                        self.sent.append(request)
                        if failure == "timeout":
                            raise TimeoutError("creation answer timed out")
                        if failure == "incomplete":
                            return IncompleteResponse(b'', 201)
                        if failure == "503":
                            raise urllib.error.HTTPError(request.full_url, 503, "unavailable", {}, io.BytesIO(b'{}'))
                        return _FakeResponse(b'not JSON', 201)
                    return original(request, timeout)
                with patch.object(self.cli, "open_url_within_origin", lost_answer):
                    self.run_cli(self.argv(), 1)
                self.assertEqual(json.loads(self.receipt.read_text())["submission_state"], "outcome_unknown")
                self.assertEqual(self.creation_count(), 1)
                self.assertTrue(all(request.get_method() == "POST" for request in self.sent))
                count = len(self.sent)
                self.retry(1)
                self.assertEqual(len(self.sent), count)

    def test_nonfinite_creation_response_cannot_prevent_first_id_retention(self):
        original = self.answer
        for number in ("1e999", "NaN", "Infinity"):
            with self.subTest(number=number):
                self.sent.clear()
                self.receipt = self.root / (number + '.json')
                def nonfinite(request, timeout=None):
                    if request.get_method() == "POST" and urllib.parse.urlsplit(request.full_url).path == "/api/v1/math-problems":
                        self.sent.append(request)
                        return _FakeResponse(('{"id":"' + PUBLIC_ID + '","extra":' + number + '}').encode(), 201)
                    return original(request, timeout)
                with patch.object(self.cli, "open_url_within_origin", nonfinite):
                    out, err = self.run_cli(self.argv(), 1)
                self.assertEqual(json.loads(out)["id"], PUBLIC_ID)
                self.assertEqual(json.loads(self.receipt.read_text())["public_id"], PUBLIC_ID)
                self.assertIn("Do not post", err)
                self.assertEqual(self.creation_count(), 1)
                self.retry()

    def test_file_and_directory_are_synced_before_creation_id_is_printed(self):
        events = []
        fsync = self.cli.os.fsync
        print_json = self.cli._print_json
        def synced(descriptor):
            events.append("directory" if stat.S_ISDIR(os.fstat(descriptor).st_mode) else "file")
            return fsync(descriptor)
        def printed(answer):
            self.assertEqual(events[-2:], ["file", "directory"])
            self.assertEqual(json.loads(self.receipt.read_text())["public_id"], PUBLIC_ID)
            return print_json(answer)
        with patch.object(self.cli.os, "fsync", side_effect=synced), patch.object(self.cli, "_print_json", side_effect=printed):
            self.run_cli(self.argv())
        self.assertEqual(self.receipt.stat().st_mode & 0o777, 0o600)

    def test_neighboring_routes_and_methods_still_use_public_write_gate(self):
        self.cli._API_BASE_URL = "https://api.test"
        for method, path in (("PUT", "/api/v1/math-problems/preflight"),
                             ("POST", "/api/v1/math-problems/preflight/"),
                             ("POST", "/api/v1/math-problems/preflight?probe=1"),
                             ("POST", "/api/v1/math-problems")):
            with self.subTest(method=method, path=path):
                with patch("research_harness.automatic_overrides.check_public_write", side_effect=RuntimeError("gate applied")):
                    with self.assertRaisesRegex(RuntimeError, "gate applied"):
                        self.cli._send_request(method, path, {})


if __name__ == "__main__":
    unittest.main()
