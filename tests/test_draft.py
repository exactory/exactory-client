"""Tests for bin/exactory-draft: the init layout and the Zenodo deposit flow."""

from __future__ import annotations
from unittest.mock import patch

import contextlib
import hashlib
import http.client
import importlib.machinery
import importlib.util
import io
import json
import os
import subprocess
import sys
import tempfile
import time
import unittest
import unittest.mock
import urllib.error
import zipfile
from pathlib import Path

from integration_fixtures import prepare_research, prepare_manuscript
from research_harness import finishing
from research_harness.artifacts import ArtifactStore
from research_harness.errors import ResearchError
from research_harness.storage import Store

_PLUGIN_ROOT = Path(__file__).resolve().parent.parent


def _load_bin_module(command_name: str, module_name: str):
    loader = importlib.machinery.SourceFileLoader(
        module_name, str(_PLUGIN_ROOT / "bin" / command_name)
    )
    spec = importlib.util.spec_from_loader(module_name, loader)
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    return module


_draft = _load_bin_module("exactory-draft", "exactory_draft")

_WORKSPACE_DIR_NAMES = (".exactory", "draft", "evidence", "research", "learnings")


def _invoke_draft_command(argv: list[str], expected_exit_code: int | None,
                          test_case: unittest.TestCase,
                          out_sink: io.StringIO, err_sink: io.StringIO) -> None:
    args = _draft._build_parser().parse_args(argv)
    def invoke():
        try:
            args.handler(args)
        except ResearchError as error:
            _draft._exit_with_error(json.dumps({"error": error.as_dict()}))
    with contextlib.redirect_stdout(out_sink), contextlib.redirect_stderr(err_sink):
        if expected_exit_code is None:
            invoke()
        else:
            with test_case.assertRaises(SystemExit) as caught:
                invoke()
            test_case.assertEqual(caught.exception.code, expected_exit_code)


def _run_draft_command(argv: list[str], expected_exit_code: int | None,
                       test_case: unittest.TestCase) -> str:
    sink = io.StringIO()
    _invoke_draft_command(argv, expected_exit_code, test_case, sink, sink)
    return sink.getvalue()


def _run_draft_command_on_split_streams(argv: list[str], expected_exit_code: int | None,
                                        test_case: unittest.TestCase) -> tuple[str, str]:
    """Run the command with stdout and stderr apart, and return the two texts.

    An agent captures the two streams separately, so every instruction on stderr
    carries what it names instead of pointing at a line on the other stream."""
    out_sink, err_sink = io.StringIO(), io.StringIO()
    _invoke_draft_command(argv, expected_exit_code, test_case, out_sink, err_sink)
    return out_sink.getvalue(), err_sink.getvalue()


class _FakeZenodoApi:
    """Answer Zenodo API requests in memory and record every request."""

    def __init__(self) -> None:
        self.requests = []

    def __call__(self, request):
        if hasattr(request.data, "read"):
            # Consume the body while its command owns the stream, like urllib.
            # Keep received bytes for the existing recovery assertions.
            chunks = []
            while True:
                chunk = request.data.read(65536)
                if not chunk:
                    break
                chunks.append(chunk)
            request.data = b"".join(chunks)
        self.requests.append(request)
        url = request.full_url
        method = request.get_method()
        base_url = url.split("/api/")[0] + "/api"
        if method == "POST" and url.endswith("/deposit/depositions"):
            return {
                "id": 4242,
                "links": {
                    "bucket": f"{base_url}/files/bucket-1",
                    "html": f"{base_url}/deposit/4242",
                },
            }
        if method == "GET" and url.endswith("/deposit/depositions/4242"):
            return {"id": 4242, "submitted": False,
                    "links": {"bucket": f"{base_url}/files/bucket-1", "html": f"{base_url}/deposit/4242"}}
        if method == "PUT" and "/files/bucket-1/" in url:
            return {}
        if method == "GET" and url.endswith("/records/4242/draft"):
            return {"metadata": {"title": "Cohort Percentiles"},
                    "files": {"enabled": True}}
        if method == "PUT" and url.endswith("/records/4242/draft"):
            return {}
        if method == "PUT" and url.endswith("/deposit/depositions/4242"):
            return {"metadata": {"prereserve_doi": {"doi": "10.5281/zenodo.4242"}}}
        if method == "POST" and url.endswith("/deposit/depositions/4242/actions/publish"):
            return {
                "id": 4242, "submitted": True, "doi": "10.5281/zenodo.4242",
                "conceptdoi": "10.5281/zenodo.4241",
                "links": {"record_html": f"{base_url}/records/4242"},
            }
        if method == "POST" and url.endswith("/deposit/depositions/4242/actions/newversion"):
            return {"links": {"latest_draft": f"{base_url}/deposit/depositions/4343"}}
        if method == "GET" and url.endswith("/deposit/depositions/4343"):
            return {
                "id": 4343,
                "submitted": False,
                "links": {
                    "bucket": f"{base_url}/files/bucket-2",
                    "html": f"{base_url}/deposit/4343",
                },
            }
        if method == "PUT" and "/files/bucket-2/" in url:
            return {}
        if method == "GET" and url.endswith("/records/4343/draft"):
            return {"metadata": {"title": "Cohort Percentiles"},
                    "files": {"enabled": True}}
        if method == "PUT" and url.endswith("/records/4343/draft"):
            return {}
        if method == "PUT" and url.endswith("/deposit/depositions/4343"):
            return {"metadata": {"prereserve_doi": {"doi": "10.5281/zenodo.4343"}}}
        if method == "POST" and url.endswith("/deposit/depositions/4343/actions/publish"):
            return {
                "id": 4343, "submitted": True, "doi": "10.5281/zenodo.4343",
                "conceptdoi": "10.5281/zenodo.4241",
                "links": {"record_html": f"{base_url}/records/4343"},
            }
        raise AssertionError(f"unexpected Zenodo request in test: {method} {url}")


class _StdoutRecordingZenodoApi(_FakeZenodoApi):
    """Answer like the fake above, and keep what the command had printed when
    the publish request went out. A published record is permanent, so the test
    measures what the user holds before the response that can be lost."""

    def __init__(self) -> None:
        super().__init__()
        self.printed_before_publish = ""

    def __call__(self, request):
        if request.full_url.endswith("/actions/publish"):
            self.printed_before_publish = sys.stdout.getvalue()
        return super().__call__(request)


class _LostResponseZenodoApi(_FakeZenodoApi):
    """Answer like the fake above until one named request, whose response is
    lost on the way back. Zenodo may have acted on it already and the client
    cannot tell, which is the state the message on the screen has to answer."""

    def __init__(self, lost_url_suffix: str) -> None:
        super().__init__()
        self.lost_url_suffix = lost_url_suffix

    def __call__(self, request):
        if request.full_url.endswith(self.lost_url_suffix):
            self.requests.append(request)
            raise OSError("connection reset by peer")
        return super().__call__(request)


class _StatusErrorZenodoApi(_FakeZenodoApi):
    """Answer like the fake above until one named request, which the API answers
    with a status instead of a body. A 5xx states no outcome for the request,
    exactly as a lost response states none; a 4xx is the server's decision."""

    def __init__(self, failing_url_suffix: str, status_code: int) -> None:
        super().__init__()
        self.failing_url_suffix = failing_url_suffix
        self.status_code = status_code

    def __call__(self, request):
        if request.full_url.endswith(self.failing_url_suffix):
            self.requests.append(request)
            raise urllib.error.HTTPError(request.full_url, self.status_code, "Zenodo error",
                                         {}, io.BytesIO(b"the gateway answered"))
        return super().__call__(request)


class _CreatedBeforeItsAnswerZenodoApi(_FakeZenodoApi):
    """Answer like the fake above, except that the request which creates a deposition creates draft 4242 and then
    ends with the error that `build_error(request)` returns. The draft exists on Zenodo, and nothing the command
    received shows it."""

    def __init__(self, build_error) -> None:
        super().__init__()
        self.build_error = build_error
        self.created_deposition_ids: list[int] = []

    def __call__(self, request):
        if request.get_method() == "POST" and request.full_url.endswith("/deposit/depositions"):
            self.requests.append(request)
            self.created_deposition_ids.append(4242)
            raise self.build_error(request)
        return super().__call__(request)


def _build_uncertain_creation_advice(zenodo_site: str) -> str:
    """The advice after the request that creates a direct deposition ends with an outcome that does not show whether
    Zenodo created it: a draft may exist, and a second run creates another one."""
    return ("Zenodo may have created a draft deposition already, and a second run creates another one. Before you run"
            f" the command again, look at your drafts on {zenodo_site}. The My Uploads tab of My dashboard lists"
            " them. The draft of this run has no title and no files. If you find it, delete it with the Delete button"
            " on its page.")


class _FailingRequestZenodoApi(_FakeZenodoApi):
    """Answer like the fake above, except that the request whose URL ends with `url_suffix`, and whose method is
    `method`, ends with the error that `build_error(request)` returns."""

    def __init__(self, method: str, url_suffix: str, build_error) -> None:
        super().__init__()
        self.method = method
        self.url_suffix = url_suffix
        self.build_error = build_error

    def __call__(self, request):
        if request.get_method() == self.method and request.full_url.endswith(self.url_suffix):
            self.requests.append(request)
            raise self.build_error(request)
        return super().__call__(request)


# The ends of one request that the deposit tests make, each with the start of the message that it gives and the text
# that joins the advice to that start: a request that did not go out, a refusal (4xx), a server error, and a lost
# answer.
_REQUEST_FAILURES = (
    ("a request that did not go out",
     lambda request: urllib.error.URLError(ConnectionRefusedError(61, "Connection refused")),
     "The client cannot reach the Zenodo API. Cause: [Errno 61] Connection refused. Make sure that the network is"
     " available. "),
    ("a refusal", lambda request: urllib.error.HTTPError(request.full_url, 400, "Bad Request", {},
                                                          io.BytesIO(b"the API refused it")),
     "The Zenodo API returned HTTP 400.\nthe API refused it\n"),
    ("a server error", lambda request: urllib.error.HTTPError(request.full_url, 503, "Service Unavailable", {},
                                                               io.BytesIO(b"the gateway answered")),
     "The Zenodo API returned HTTP 503.\nthe gateway answered\nThe server states no outcome for this request. "),
    ("a lost answer", lambda request: OSError("connection reset by peer"),
     "The client cannot read the answer of the Zenodo API. Cause: connection reset by peer. "),
)


def _build_fresh_draft_advice(deposition_id: int, draft_url: str) -> str:
    """The advice after a failure that leaves the draft of a direct deposit for no problem, created by this run."""
    return (f"Deposition {deposition_id} of this run stays a draft on Zenodo: {draft_url}. A second run creates another"
            " draft. Before you run the command again, delete this draft with the Delete button on its page.")


class _PublishedRecordZenodoApi(_FakeZenodoApi):
    """Answer the reconciliation read of a deposition that is published: the
    record carries its DOI and the file the interrupted run uploaded."""

    def __init__(self, uploaded_bytes: bytes) -> None:
        super().__init__()
        self.uploaded_bytes = uploaded_bytes

    def __call__(self, request):
        if request.get_method() == "GET" and request.full_url.endswith("/deposit/depositions/4242"):
            self.requests.append(request)
            return {
                "id": 4242, "submitted": True, "doi": "10.5281/zenodo.4242",
                "conceptdoi": "10.5281/zenodo.4241",
                "links": {"record_html": "https://sandbox.zenodo.org/api/records/4242"},
                "files": [{"filename": "paper.pdf", "checksum": "md5:" + hashlib.md5(
                    self.uploaded_bytes, usedforsecurity=False).hexdigest()}],
            }
        return super().__call__(request)


class _UnpublishedRecordZenodoApi(_FakeZenodoApi):
    """Answer the reconciliation read of a deposition that is still a draft:
    the publish request never reached Zenodo, so the record holds the file the
    interrupted run uploaded and reads back unpublished."""

    def __init__(self, uploaded_bytes: bytes) -> None:
        super().__init__()
        self.uploaded_bytes = uploaded_bytes

    def __call__(self, request):
        if request.get_method() == "GET" and request.full_url.endswith("/deposit/depositions/4242"):
            self.requests.append(request)
            return {
                "id": 4242, "submitted": False,
                "links": {"bucket": "https://sandbox.zenodo.org/api/files/bucket-1",
                          "html": "https://sandbox.zenodo.org/api/deposit/4242"},
                "files": [{"filename": "paper.pdf", "checksum": "md5:" + hashlib.md5(
                    self.uploaded_bytes, usedforsecurity=False).hexdigest()}],
            }
        return super().__call__(request)


class _FirstRequestRecordingZenodoApi(_FakeZenodoApi):
    """Answer like the fake above, and keep what the command had printed when
    the first request went out. The citation report informs the user about the
    record that is about to exist, so it reaches the screen before that record
    does."""

    def __init__(self) -> None:
        super().__init__()
        self.printed_before_the_first_request = ""

    def __call__(self, request):
        if not self.requests:
            self.printed_before_the_first_request = sys.stderr.getvalue()
        return super().__call__(request)


def _read_pinned_abstract_bytes(workspace_dir: Path) -> bytes:
    """The abstract bytes the publication bundle pinned. The managed deposit of
    0.39.x built the record's description from these bytes, so they are the
    reference the description keeps matching."""
    store = Store(workspace_dir)
    records = store.snapshot()["records"]
    bundle = records["publication_bundle"][records["publication_selection"]["bundle"]["id"]]
    return ArtifactStore(store.root).read(bundle["files"]["abstract"]["artifact"])


def _write_passing_citation_report(workspace_dir: Path) -> None:
    """Write a references file and a fresh, clean citation report for it."""
    bib_path = workspace_dir / "draft" / "references.bib"
    bib_path.write_text(
        "@article{instance2023predicting,\n"
        "  title={Predicting Citation Impact with Cohort Percentiles},\n"
        "  author={Carol Instance and Dana Case},\n"
        "  year={2023},\n"
        "  doi={10.1234/exact.5678}\n"
        "}\n"
    )
    report = {
        "version": 2,
        "bib_sha256": hashlib.sha256(bib_path.read_bytes()).hexdigest(),
        "checked_at": "2026-08-08T00:00:00Z",
        "entries": [{
            "key": "instance2023predicting", "doi": "10.1234/exact.5678", "arxiv_id": "",
            "title": "Predicting Citation Impact with Cohort Percentiles",
            "status": "verified", "detail": "", "searches": [],
        }],
        "counts": {"verified": 1, "blocking": 0, "warning": 0, "incomplete": 0},
        "blocking": 0,
        "nothing_verified": False,
        "ok": True,
        "lookup_complete": True,
        "all_verified": True,
        "incomplete_keys": [],
        # What lookup records for a draft whose manuscript is paper.tex alone, or none.
        "manuscript": {
            "main": "paper.tex" if (bib_path.parent / "paper.tex").is_file() else None,
            "tex_sha256": {path.name: hashlib.sha256(path.read_bytes()).hexdigest()
                           for path in [bib_path.parent / "paper.tex"] if path.is_file()},
            "uncited_keys": [], "prior_art_without_citation": [],
        },
    }
    (workspace_dir / ".exactory" / "citation-check.json").write_text(
        json.dumps(report, indent=2)
    )


# The two disclosures, spelled out here so a change to either wording fails a
# test instead of reaching a permanent Zenodo record. Every deposit test names
# "Shiroshita, Ryosuke" first, so that is the author each sentence carries.
_WRITTEN_BY_EXACTORY_SENTENCE = (
    "This preprint was written by exactory.ai (https://www.exactory.ai), an AI"
    " research system. The human author, Shiroshita, Ryosuke, is responsible"
    " for its content."
)
_DEPOSITED_THROUGH_EXACTORY_SENTENCE = (
    "This preprint was prepared with AI assistance and deposited through"
    " exactory.ai (https://www.exactory.ai). The human author, Shiroshita,"
    " Ryosuke, is responsible for its content."
)

# The keyword the record carries with the first disclosure, spelled out here
# for the same reason.
_WRITTEN_BY_EXACTORY_KEYWORD = "Written by exactory.ai"

_AGENT_WROTE_THE_PAPER_RECORD_TEXT = json.dumps({"written_by_exactory": True})
_AUTHORSHIP_RECORDER_SCRIPT_PATH = _PLUGIN_ROOT / "hooks" / "record_paper_authorship.py"


def _write_authorship_record(workspace_dir: Path, record_text: str) -> None:
    """Write .exactory/authorship.json, the record the record_paper_authorship
    hook writes when an agent writes a LaTeX source under draft/. It takes the
    file's text, so a malformed record is as easy to set up as a valid one."""
    (workspace_dir / ".exactory" / "authorship.json").write_text(
        record_text, encoding="utf-8"
    )


def _link_deposit_state_elsewhere(workspace_dir: Path) -> Path:
    """Make .exactory/deposit.json a symlink and return the file it names.

    A writer that follows the symlink overwrites the named file and leaves the
    link in place; the projection primitive replaces the link itself."""
    elsewhere_path = workspace_dir / "draft" / "elsewhere.json"
    elsewhere_path.write_text("untouched\n", encoding="utf-8")
    (workspace_dir / ".exactory" / "deposit.json").symlink_to(elsewhere_path)
    return elsewhere_path


def _read_request(requests, method: str, url_suffix: str):
    """Read the first recorded request a test names.

    The match is checked here, so a test that names a request the run never sent
    fails with that name instead of ending in StopIteration."""
    for request in requests:
        if request.get_method() == method and request.full_url.endswith(url_suffix):
            return request
    raise AssertionError(f"The run sent no {method} to a URL ending {url_suffix}.")


def _refuse_the_direct_deposit_record(store, state, *, expected_revision, request_id):
    """Stand in for record_direct_deposit when the store cannot take the write."""
    raise ResearchError("store_busy", "Research store is busy; retry the same"
                                      " request after the writer finishes")


class _ElapsedWaitTime:
    """What research_harness.finishing sees as the time module: it never sleeps, and each reading of its clock passes
    ten seconds, so that the wait of a finishing write for a busy store ends without real time."""

    def __init__(self):
        self.now = 0.0

    def sleep(self, seconds):
        pass

    def monotonic(self):
        self.now += 10.0
        return self.now


@contextlib.contextmanager
def _refuse_the_direct_deposit_record_through_the_wait():
    """The store refuses the record of a direct deposit as busy for the whole wait of a finishing write."""
    with unittest.mock.patch.object(_draft, "record_direct_deposit", _refuse_the_direct_deposit_record), \
            unittest.mock.patch.object(finishing, "time", _ElapsedWaitTime()):
        yield


class TestInit(unittest.TestCase):
    def setUp(self) -> None:
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.workspace_dir = Path(scratch.name)

    def _init(self, expected_exit_code: int | None = None) -> str:
        return _run_draft_command(
            ["init", "--dir", str(self.workspace_dir),
             "--title", "Cohort Percentiles", "--category", "cs.MA"],
            expected_exit_code,
            self,
        )

    def test_init_creates_the_workspace_layout_and_the_seed_files(self) -> None:
        self._init()
        for dir_name in _WORKSPACE_DIR_NAMES:
            self.assertTrue((self.workspace_dir / dir_name).is_dir(), dir_name)
        # The harness renders reviews into final/ and intermediate/, so no reviews/ folder is made.
        self.assertFalse((self.workspace_dir / "reviews").exists())
        state = json.loads((self.workspace_dir / ".exactory" / "draft.json").read_text())
        self.assertEqual(state["version"], 2)
        self.assertEqual(state["title"], "Cohort Percentiles")
        self.assertEqual(state["corpus"], "arxiv")
        self.assertEqual(state["category"], "cs.MA")
        self.assertRegex(state["created"], r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z$")
        self.assertEqual(set(state), {"version", "title", "corpus", "category", "created", "research"})
        literature_lines = (
            (self.workspace_dir / "research" / "literature.md").read_text().splitlines()
        )
        self.assertEqual(len(literature_lines), 2)
        self.assertTrue(literature_lines[0].startswith("#"))

    def test_init_refuses_an_existing_workspace(self) -> None:
        self._init()
        stderr_text = self._init(expected_exit_code=1)
        self.assertIn("draft.json", stderr_text)

    def test_init_leaves_an_existing_reviews_folder_as_it_is(self) -> None:
        saved_review = self.workspace_dir / "reviews" / "review_001.json"
        saved_review.parent.mkdir(parents=True)
        saved_review.write_text("{}")
        self._init()
        self.assertEqual(saved_review.read_text(), "{}")


class _DepositTestCase(unittest.TestCase):
    prepare_stop = True

    def setUp(self) -> None:
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.workspace_dir = Path(scratch.name)
        _run_draft_command(
            ["init", "--dir", str(self.workspace_dir),
             "--title", "Cohort Percentiles", "--category", "cs.MA"],
            None,
            self,
        )
        (self.workspace_dir / "draft" / "paper.pdf").write_bytes(b"%PDF-1.4 fake paper")
        (self.workspace_dir / "draft" / "abstract.txt").write_text(
            "We predict cohort percentiles & bound their error.\n\n"
            "A second paragraph states the limits.\n"
        )
        _write_passing_citation_report(self.workspace_dir)
        self.research = prepare_research(self.workspace_dir, candidate=True)
        prepare_manuscript(self.research, stop=self.prepare_stop)
        self.addCleanup(os.chdir, os.getcwd())
        os.chdir(self.workspace_dir)

        self.fake_api = _FakeZenodoApi()
        self.addCleanup(setattr, _draft, "_open_url", _draft._open_url)
        _draft._open_url = self.fake_api

        env_patcher = unittest.mock.patch.dict(
            os.environ,
            {"ZENODO_SANDBOX_TOKEN": "sandbox-token", "ZENODO_TOKEN": "production-token"},
            clear=True,
        )
        env_patcher.start()
        self.addCleanup(env_patcher.stop)

    def _deposit(self, argv_tail: list[str], expected_exit_code: int | None = None) -> str:
        return _run_draft_command(
            ["deposit", "--abstract-file", "draft/abstract.txt", *argv_tail],
            expected_exit_code, self,
        )


class _PlainWorkspaceDepositTestCase(unittest.TestCase):
    """A draft workspace as `exactory-draft init` leaves it: a store, no research."""

    def setUp(self) -> None:
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.workspace_dir = Path(scratch.name)
        _run_draft_command(
            ["init", "--dir", str(self.workspace_dir),
             "--title", "Cohort Percentiles", "--category", "cs.MA"],
            None,
            self,
        )
        (self.workspace_dir / "draft" / "paper.pdf").write_bytes(b"%PDF-1.4 fake paper")
        (self.workspace_dir / "draft" / "abstract.txt").write_text(
            "We predict cohort percentiles & bound their error.\n"
        )
        _write_passing_citation_report(self.workspace_dir)
        self.addCleanup(os.chdir, os.getcwd())
        os.chdir(self.workspace_dir)
        self.fake_api = _FakeZenodoApi()
        self.addCleanup(setattr, _draft, "_open_url", _draft._open_url)
        _draft._open_url = self.fake_api
        env_patcher = unittest.mock.patch.dict(
            os.environ,
            {"ZENODO_SANDBOX_TOKEN": "sandbox-token", "ZENODO_TOKEN": "production-token"},
            clear=True,
        )
        env_patcher.start()
        self.addCleanup(env_patcher.stop)

    def _deposit(self, argv_tail: list[str], expected_exit_code: int | None = None) -> str:
        return _run_draft_command(
            ["deposit", "--abstract-file", "draft/abstract.txt", *argv_tail],
            expected_exit_code, self,
        )

    def _deposit_on_split_streams(self, argv_tail: list[str],
                                  expected_exit_code: int | None = None) -> tuple[str, str]:
        return _run_draft_command_on_split_streams(
            ["deposit", "--abstract-file", "draft/abstract.txt", *argv_tail],
            expected_exit_code, self,
        )

    def read_deposit_state(self) -> dict:
        return json.loads((self.workspace_dir / ".exactory" / "deposit.json").read_text())

    def requested(self) -> list[tuple[str, str]]:
        return [(request.get_method(), request.full_url) for request in self.fake_api.requests]


class _LegacyWorkspaceDepositTestCase(_PlainWorkspaceDepositTestCase):
    """A draft workspace from before 0.38.0: draft.json and no store."""

    def setUp(self) -> None:
        super().setUp()
        # The store and its journal files, which Store() looks for together.
        for path in (self.workspace_dir / ".exactory").glob("research.sqlite3*"):
            path.unlink()


class TestDeposit(_DepositTestCase):
    def setUp(self):
        from research_harness import bar_sources, review_protocol
        released = patch.object(review_protocol, 'NEW_SESSION_RULES', (bar_sources.PROTOCOL_V3,))
        released.start()
        self.addCleanup(released.stop)
        super().setUp()

    def _read_sent_metadata(self) -> dict:
        metadata_request = _read_request(self.fake_api.requests, "PUT",
                                         "/deposit/depositions/4242")
        metadata = json.loads(metadata_request.data.decode())["metadata"]
        intents = Store(self.workspace_dir).snapshot()["records"]["remote_intent"]
        self.assertEqual(len(intents), 1)
        intent = next(iter(intents.values()))
        self.assertEqual(metadata["description"], intent["binding"]["metadata"]["description"])
        self.assertNotIn("reviewed the full content", metadata["description"])
        return metadata


    def _assert_claims_only_the_deposit(self, metadata: dict) -> None:
        """Assert the record says nothing about who wrote the paper. The gate
        selects the disclosure and the keyword together, so every doubtful
        input is checked on both."""
        self.assertIn(_DEPOSITED_THROUGH_EXACTORY_SENTENCE, metadata["description"])
        self.assertNotIn("written by exactory.ai", metadata["description"])
        self.assertNotIn("keywords", metadata)


    def _write_pdf_outside_the_workspace(self) -> Path:
        """Write a PDF in a directory of its own, outside this workspace."""
        outside_scratch = tempfile.TemporaryDirectory()
        self.addCleanup(outside_scratch.cleanup)
        outside_pdf_path = Path(outside_scratch.name) / "paper.pdf"
        outside_pdf_path.write_bytes(b"%PDF-1.4 fake paper from elsewhere")
        return outside_pdf_path


class TestProductionPublishConfirmation(_DepositTestCase):
    def setUp(self):
        from research_harness import bar_sources, review_protocol
        released = patch.object(review_protocol, 'NEW_SESSION_RULES', (bar_sources.PROTOCOL_V3,))
        released.start()
        self.addCleanup(released.stop)
        super().setUp()


class TestManagedDepositAfterALostPublishResponse(_DepositTestCase):
    """The managed path holds the whole deposit as one saved intent, so the
    same command finishes it through remote reads. This is what the deposit
    skill sends an agent to do, and the record it protects is permanent."""
    def setUp(self):
        from research_harness import bar_sources, review_protocol
        released = patch.object(review_protocol, 'NEW_SESSION_RULES', (bar_sources.PROTOCOL_V3,))
        released.start()
        self.addCleanup(released.stop)
        super().setUp()


class TestManagedDepositAfterALostCreateResponse(_DepositTestCase):
    """The managed path holds the deposit as one saved intent and writes the
    intent's token into the notes of the deposition it creates. Its next run
    finds that deposition by the token before it creates anything
    (research_harness.zenodo), so its advice stays the plain one."""
    def setUp(self):
        from research_harness import bar_sources, review_protocol
        released = patch.object(review_protocol, 'NEW_SESSION_RULES', (bar_sources.PROTOCOL_V3,))
        released.start()
        self.addCleanup(released.stop)
        super().setUp()


class TestProductionDepositCitationReport(_DepositTestCase):
    def setUp(self):
        from research_harness import bar_sources, review_protocol
        released = patch.object(review_protocol, 'NEW_SESSION_RULES', (bar_sources.PROTOCOL_V3,))
        released.start()
        self.addCleanup(released.stop)
        super().setUp()


class TestParserStrictness(unittest.TestCase):
    def test_an_abbreviated_flag_is_rejected(self) -> None:
        with contextlib.redirect_stderr(io.StringIO()):
            with self.assertRaises(SystemExit) as caught:
                _draft._build_parser().parse_args(
                    ["deposit", "--prod", "--creator", "Shiroshita, Ryosuke"]
                )
        self.assertEqual(caught.exception.code, 2)


class TestDepositPreconditions(_DepositTestCase):
    def setUp(self):
        from research_harness import bar_sources, review_protocol
        released = patch.object(review_protocol, 'NEW_SESSION_RULES', (bar_sources.PROTOCOL_V3,))
        released.start()
        self.addCleanup(released.stop)
        super().setUp()


class TestInitLiteraturePreservation(unittest.TestCase):
    def test_init_seeds_the_literature_log_only_when_absent(self) -> None:
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        workspace_dir = Path(scratch.name)
        preserved_line = "## 2026-08-01T00:00Z - earlier pass\n"
        (workspace_dir / "research").mkdir()
        (workspace_dir / "research" / "literature.md").write_text(preserved_line)
        _run_draft_command(
            ["init", "--dir", str(workspace_dir),
             "--title", "Cohort Percentiles", "--category", "cs.MA"],
            None, self,
        )
        self.assertEqual(
            (workspace_dir / "research" / "literature.md").read_text(),
            preserved_line,
        )


class TestDepositState(_DepositTestCase):
    def setUp(self):
        from research_harness import bar_sources, review_protocol
        released = patch.object(review_protocol, 'NEW_SESSION_RULES', (bar_sources.PROTOCOL_V3,))
        released.start()
        self.addCleanup(released.stop)
        super().setUp()

    def read_deposit_state(self) -> dict:
        return json.loads(
            (self.workspace_dir / ".exactory" / "deposit.json").read_text()
        )


class TestNewVersion(_DepositTestCase):
    def setUp(self):
        from research_harness import bar_sources, review_protocol
        released = patch.object(review_protocol, 'NEW_SESSION_RULES', (bar_sources.PROTOCOL_V3,))
        released.start()
        self.addCleanup(released.stop)
        super().setUp()

    def record_prior_deposit(self, environment: str = "sandbox") -> None:
        args = ["--creator", "Shiroshita, Ryosuke", "--publish"]
        if environment == "production":
            args.extend(["--production", "--confirm-publish"])
        self._deposit(args)
        self.fake_api.requests.clear()


    def read_deposit_state(self) -> dict:
        return json.loads(
            (self.workspace_dir / ".exactory" / "deposit.json").read_text()
        )


class TestDirectDeposit(_PlainWorkspaceDepositTestCase):


    def _read_upload_body(self, upload_name: str) -> bytes:
        return _read_request(self.fake_api.requests, "PUT",
                             "/files/bucket-1/" + upload_name).data


class _AnswerThatBreaksOff(io.BytesIO):
    """An answer whose body does not arrive: reading it raises `error`, as http.client raises it for a dropped
    connection."""

    def __init__(self, error: Exception) -> None:
        super().__init__(b"")
        self.error = error

    def read(self, *args) -> bytes:
        raise self.error


class TestZenodoAnswersThatCannotBeRead(unittest.TestCase):
    """_call_zenodo with the real _open_url, and with one advice for each kind of failure, so each test shows which
    advice a failure gets. An answer that does not arrive in full, or whose body is not JSON, is an uncertain outcome.
    A request that did not go out changed nothing, and a refusal (4xx) is Zenodo's decision. Every one ends the command
    with one message, never with a traceback."""

    def call_zenodo(self, answer_or_error) -> str:
        """Send one creation request whose answer is `answer_or_error`: a response, or an error that the opener
        raises. Returns what the command printed."""
        failure_advice = _draft._FailureAdvice(uncertain_msg="Look at the depositions.", unsent_msg="Send it again.",
                                               refused_msg="Correct the request.")
        sink = io.StringIO()
        with unittest.mock.patch.object(_draft, "open_url_within_origin", side_effect=[answer_or_error]), \
                contextlib.redirect_stderr(sink), self.assertRaises(SystemExit) as stopped:
            _draft._call_zenodo("POST", "https://zenodo.org/api/deposit/depositions", "secret-token", json_body={},
                                failure_advice=failure_advice, environment="production")
        self.assertEqual(stopped.exception.code, 1)
        self.assertNotIn("secret-token", sink.getvalue())
        return sink.getvalue()


class TestCorruptStoreDeposit(_PlainWorkspaceDepositTestCase):
    """A draft workspace whose store exists and does not open."""

    def setUp(self) -> None:
        super().setUp()
        for path in (self.workspace_dir / ".exactory").glob("research.sqlite3-*"):
            path.unlink()
        (self.workspace_dir / ".exactory" / "research.sqlite3").write_bytes(b"not a database")


class TestLegacyWorkspaceDeposit(_LegacyWorkspaceDepositTestCase):

    pass


if __name__ == "__main__":
    unittest.main()
