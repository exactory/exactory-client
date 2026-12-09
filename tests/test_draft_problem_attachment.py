"""Tests for deposits for a math problem: exactory-draft deposit --math-problem, its
recovery journal, and attach-problem (design 2026-10-12 §17)."""

from __future__ import annotations
from unittest.mock import patch

import contextlib
import http.server
import io
import json
import os
import socket
import subprocess
import sys
import threading
import unittest
import unittest.mock
import urllib.request
from pathlib import Path

from integration_fixtures import build_unconfirmed_write_msg
from research_harness.errors import ResearchError
from research_harness.exactory_api import UUID_RE, read_api_base_url
from research_harness.integration import export_workspace, record_direct_deposit
from research_harness.native_writes import write_atomic
from research_harness.remote import begin_intent
from research_harness.same_origin import (RefusedRedirectError, SameOriginRedirectHandler, get_origin,
                                          open_url_within_origin)
from research_harness.storage import Store
from research_harness.zenodo import has_published_record, require_published_prior
from test_draft import (
    _DepositTestCase,
    _FailingRequestZenodoApi,
    _FakeZenodoApi,
    _LostResponseZenodoApi,
    _PlainWorkspaceDepositTestCase,
    _PublishedRecordZenodoApi,
    _StatusErrorZenodoApi,
    _UnpublishedRecordZenodoApi,
    _build_uncertain_creation_advice,
    _draft,
    _load_bin_module,
    _read_request,
    _refuse_the_direct_deposit_record_through_the_wait,
    _run_draft_command,
    _run_draft_command_on_split_streams,
)

# The deposit test cases replace _open_url in their setUp. This is the function of the command, for the tests that go
# through the real transport.
_OPEN_URL_OF_THE_COMMAND = _draft._open_url
_PROBLEM_ID = "656c336e-e892-4c47-80d2-a71d022f4116"
_OTHER_PROBLEM_ID = "11111111-2222-4333-8444-555555555555"
_PROBLEM_TARGET = {"problem_id": _PROBLEM_ID, "api_url": "https://api.test"}
_PRODUCTION_PUBLISH = ["--production", "--publish", "--confirm-publish", "--creator", "Shiroshita, Ryosuke"]
_PROBLEM_DEPOSIT = [*_PRODUCTION_PUBLISH, "--math-problem", _PROBLEM_ID]
# The journal of an operation this run did not start: the state a writer outside the run
# leaves behind, which no write of this run replaces. It is unsettled, so its publication is
# uncertain. The journals below are the other states of the same operation.
_OTHER_JOURNAL = {"operation_id": "0" * 32, "path": "direct", "environment": "production",
                  "base_url": "https://zenodo.org/api", "deposition_id": 4000,
                  "draft_url": "https://zenodo.org/api/deposit/4000", "math_problem": _PROBLEM_TARGET,
                  "settled": False, "attached": False}
_EARLIER_DOI = "10.5281/zenodo.4000"
# Settled with a DOI: the publication is certain, and the record waits for its attachment.
_UNATTACHED_JOURNAL = dict(_OTHER_JOURNAL, settled=True, doi=_EARLIER_DOI)
_ATTACHED_JOURNAL = dict(_UNATTACHED_JOURNAL, attached=True)
_SANDBOX_JOURNAL = dict(_UNATTACHED_JOURNAL, environment="sandbox", base_url="https://sandbox.zenodo.org/api",
                        doi="10.5072/zenodo.4000")
# Settled with no DOI: the deposit never published a record.
_RELEASED_JOURNAL = dict(_OTHER_JOURNAL, settled=True)
_JOURNAL_PATH_TEXT = ".exactory/problem-deposit.json"
# The sentence that every message leaving an unsettled journal ends with.
_REMOVAL_RULE_MSG = f"Remove {_JOURNAL_PATH_TEXT} only after you check on Zenodo that"
# The instruction that a refusal gives for a record that waits for its attachment, and how that refusal ends
# when it sent nothing.
_ATTACH_INSTRUCTION_MSG = "Run exactory-draft attach-problem to finish that attachment."
_NOTHING_SENT_CLOSING_MSG = "Nothing was sent, and the journal stays as it is."


def _build_settled_removal_rule(doi: str) -> str:
    """What a message says when the settled journal that it leaves holds a published record: only
    the attachment is given up by removing the file."""
    return (f"If you decide not to attach the record, remove {_JOURNAL_PATH_TEXT}. Removing it is safe,"
            f" because the record is published as {doi}. The command never removes it.")


def _build_pending_refusal(doi: str, recorded_problem_id: str, recorded_origin: str, named_problem_id: str,
                           attach_instruction: str, closing_msg: str) -> str:
    """The refusal of a deposit for another problem while a record waits for its attachment."""
    return (f"{_JOURNAL_PATH_TEXT} holds a published record that is not attached yet. The record {doi} belongs to"
            f" problem {recorded_problem_id} at the exactory origin {recorded_origin}. This deposit names the problem"
            f" {named_problem_id}. {attach_instruction} {_build_settled_removal_rule(doi)} {closing_msg}")


# The three commands that read the journal, each with the sentence that ends its refusal of a file it cannot trust.
_JOURNAL_READING_COMMANDS = (
    (["deposit", "--abstract-file", "draft/abstract.txt", *_PROBLEM_DEPOSIT], "Nothing was deposited."),
    (["attach-problem"], "Nothing was attached."),
    (["reconcile", "no-such-intent"], "Nothing was reconciled."))


def _build_intent_binding(**changes) -> dict:
    """The binding of a managed deposit intent for the problem of `_PROBLEM_TARGET` in production,
    with `changes` applied."""
    binding = {"bundle_digest": "0" * 64, "prepared_revision": 1, "base_url": "https://zenodo.org/api",
               "environment": "production", "new_version": False, "publish": True, "uploads": [], "prior": None,
               "metadata": {"related_identifiers": [{"identifier": f"https://api.test/math/{_PROBLEM_ID}",
                                                     "relation": "references"}]}}
    return dict(binding, **changes)


def _build_managed_journal(operation_id: str, **changes) -> dict:
    """An unsettled journal of a managed deposit for the problem of `_PROBLEM_TARGET` in production."""
    journal = {"operation_id": operation_id, "path": "managed", "environment": "production",
               "base_url": "https://zenodo.org/api", "math_problem": _PROBLEM_TARGET, "settled": False,
               "attached": False}
    return dict(journal, **changes)


class _ExactoryRecorder:
    """Stands in for the exactory command: records each call with its origin and answers
    the way the API would. A deposit reads no account state (design 2026-10-17 §11), so it has no
    answer for `exactory me`."""

    def __init__(self) -> None:
        self.calls: list[tuple[list[str], str]] = []
        self.failing_links = 0
        self.has_removed_links = False

    def __call__(self, argv: list[str], api_url: str) -> subprocess.CompletedProcess:
        self.calls.append((list(argv), api_url))
        if argv[0] == "problem":
            return subprocess.CompletedProcess(argv, 0, json.dumps({"id": argv[1], "removed": False}), "")
        if argv[0] == "link-problem-paper":
            if self.has_removed_links:
                return subprocess.CompletedProcess(argv, 3, "", "A moderator removed this link. Nothing changed.")
            if self.failing_links > 0:
                self.failing_links -= 1
                return subprocess.CompletedProcess(argv, 1, "", "The server rejected the API key.")
            return subprocess.CompletedProcess(argv, 0, json.dumps({"papers": []}), "")
        raise AssertionError(f"unexpected exactory call: {argv}")

    def links(self) -> list[tuple[list[str], str]]:
        return [(argv, url) for argv, url in self.calls if argv[0] == "link-problem-paper"]


class _SandboxZenodoApi(_FakeZenodoApi):
    """Answers like the fake, and issues the test DOIs of the sandbox (prefix 10.5072) for the
    requests that go to the sandbox address."""

    def __call__(self, request):
        answer = super().__call__(request)
        if request.full_url.startswith("https://sandbox.zenodo.org/") and str(answer.get("doi", "")).startswith("10.5281/"):
            answer = dict(answer, doi="10.5072/" + answer["doi"].split("/", 1)[1])
        return answer


class _PublishWithDoiZenodoApi(_FakeZenodoApi):
    """Answers like the fake, except that the deposition carries the named DOI once it is published: in the
    answer to the publish request, and in the read of the deposition."""

    def __init__(self, doi: str) -> None:
        super().__init__()
        self.doi = doi

    def __call__(self, request):
        if request.get_method() == "GET" and request.full_url.endswith("/deposit/depositions/4242"):
            self.requests.append(request)
            return {"id": 4242, "submitted": True, "doi": self.doi}
        answer = super().__call__(request)
        if request.get_method() == "POST" and request.full_url.endswith("/actions/publish"):
            return dict(answer, doi=self.doi)
        return answer


class _HostileBucketZenodoApi(_FakeZenodoApi):
    """Answers like the fake, except that the new deposition names a file bucket on another host."""

    def __call__(self, request):
        answer = super().__call__(request)
        if request.get_method() == "POST" and request.full_url.endswith("/deposit/depositions"):
            return dict(answer, links=dict(answer["links"], bucket="https://evil.test/api/files/bucket-1"))
        return answer


class _HostileDraftLinkZenodoApi(_FakeZenodoApi):
    """Answers like the fake, except that a new version names its draft on another host."""

    def __call__(self, request):
        answer = super().__call__(request)
        if request.get_method() == "POST" and request.full_url.endswith("/actions/newversion"):
            return {"links": {"latest_draft": "https://evil.test/api/deposit/depositions/4343"}}
        return answer


class _StateAtPublishZenodoApi(_FakeZenodoApi):
    """Answers like the fake, and keeps the named workspace files as they stood when the
    publish request went out."""

    def __init__(self, paths) -> None:
        super().__init__()
        self.paths = paths
        self.files_at_publish: dict = {}

    def __call__(self, request):
        if request.full_url.endswith("/actions/publish"):
            self.files_at_publish = {path.name: json.loads(path.read_text(encoding="utf-8")) for path in self.paths}
        return super().__call__(request)


class _InterleavingZenodoApi(_PublishedRecordZenodoApi):
    """Answers like the published-record fake, and runs `interleave` once, when the run sends
    the named request: what a second command or another writer does at that moment. The
    overlap is fixed by the request, so the test is deterministic."""

    def __init__(self, uploaded: bytes, method: str, url_suffix: str, interleave) -> None:
        super().__init__(uploaded)
        self.method, self.url_suffix, self.interleave = method, url_suffix, interleave
        self.interleaved = None

    def __call__(self, request):
        if self.interleave is not None and request.get_method() == self.method \
                and request.full_url.endswith(self.url_suffix):
            interleave, self.interleave = self.interleave, None
            self.interleaved = interleave()
        return super().__call__(request)


def _install_exactory(test_case: unittest.TestCase) -> _ExactoryRecorder:
    recorder = _ExactoryRecorder()
    test_case.addCleanup(setattr, _draft, "_call_exactory", _draft._call_exactory)
    _draft._call_exactory = recorder
    os.environ["EXACTORY_API_URL"] = "https://api.test"
    return recorder


def _count_publishes(fake_api) -> int:
    return sum(1 for request in fake_api.requests if request.full_url.endswith("/actions/publish"))


def _read_journal(workspace_dir) -> dict:
    return json.loads((workspace_dir / ".exactory" / "problem-deposit.json").read_text(encoding="utf-8"))


def _refuse_the_journal_write(write_projection):
    """Stand in for json_projection when the journal cannot be written; every other file is
    written as before."""
    def write(root, relative, value):
        if relative == str(_draft._PROBLEM_DEPOSIT_JOURNAL_PATH):
            raise OSError("No space left on device")
        return write_projection(root, relative, value)
    return write


def _refuse_the_journal_write_when(write_projection, is_refused):
    """Stand in for json_projection when the journal cannot be written for the values that
    `is_refused` names; every other write goes on as before."""
    def write(root, relative, value):
        if relative == str(_draft._PROBLEM_DEPOSIT_JOURNAL_PATH) and is_refused(value):
            raise OSError("No space left on device")
        return write_projection(root, relative, value)
    return write


def _interleave_before_the_journal_release(write_projection, interleave):
    """Stand in for json_projection, and run `interleave` once, just before the run marks the
    journal settled: the moment a release acts on the intent state the run read earlier. Every
    write goes on as before."""
    def write(root, relative, value):
        nonlocal interleave
        if interleave is not None and relative == str(_draft._PROBLEM_DEPOSIT_JOURNAL_PATH) and value["settled"]:
            run, interleave = interleave, None
            run()
        return write_projection(root, relative, value)
    return write


class _PendingAttachmentTests:
    """What a deposit for a problem does while its settled journal holds a published record that is
    not attached yet (design 2026-10-12 §17). The managed and the direct path share the rule, so both
    deposit test cases mix these tests in. The host class is a deposit test case with `self.exactory`
    and `self.fake_api`, and it says how to change the draft."""

    # What the success message says about publishing another record. The host class sets it.
    _NEXT_DEPOSIT_ADVICE_MSG = ""

    def _change_the_draft(self) -> None:
        raise NotImplementedError

    def _read_the_waiting_journal(self) -> dict:
        """The journal of a record that is published, recorded, and not attached yet."""
        journal = _read_journal(self.workspace_dir)
        self.assertEqual((journal["settled"], journal["attached"], journal["doi"]),
                         (True, False, "10.5281/zenodo.4242"))
        self.assertEqual(_count_publishes(self.fake_api), 1)
        return journal

    def _assert_the_rerun_only_attached(self, output: str, journal: dict, requests_before_the_rerun: int) -> None:
        self.assertIn(f"The record {journal['doi']} of the earlier deposit for this problem is attached now. This run"
                      f" published nothing new. {self._NEXT_DEPOSIT_ADVICE_MSG}", output)
        self.assertEqual(len(self.fake_api.requests), requests_before_the_rerun)
        self.assertEqual(_count_publishes(self.fake_api), 1)
        self.assertEqual(_read_journal(self.workspace_dir), dict(journal, attached=True))
        # The rerun reads nothing from exactory and links the recorded record again, which changes nothing.
        self.assertEqual([argv[0] for argv, _ in self.exactory.calls],
                         ["problem", "link-problem-paper", "link-problem-paper"])


class TestManagedDepositForAProblem(_PendingAttachmentTests, _DepositTestCase):
    # The same manuscript resumes the completed intent, so a new record needs another manuscript or a new version.
    _NEXT_DEPOSIT_ADVICE_MSG = ("To publish another record for this problem, change the manuscript or add --new-version."
                                " The same manuscript resumes the same completed deposit.")

    def setUp(self) -> None:
        from research_harness import bar_sources, review_protocol
        released = patch.object(review_protocol, 'NEW_SESSION_RULES', (bar_sources.PROTOCOL_V3,))
        released.start()
        self.addCleanup(released.stop)
        super().setUp()
        self.exactory = _install_exactory(self)

    def _change_the_draft(self) -> None:
        (self.workspace_dir / "draft" / "references.bib").unlink()

    def _lose_the_publish_response(self) -> bytes:
        """Run the deposit with its publish response lost, and return the uploaded paper."""
        self.fake_api = _LostResponseZenodoApi("/actions/publish")
        _draft._open_url = self.fake_api
        self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=1)
        return _read_request(self.fake_api.requests, "PUT", "/files/bucket-1/paper.pdf").data

    def _answer_with_the_published_record(self, uploaded: bytes) -> None:
        self.fake_api = _PublishedRecordZenodoApi(uploaded)
        _draft._open_url = self.fake_api

    def _requested(self) -> list[tuple[str, str]]:
        return [(request.get_method(), request.full_url) for request in self.fake_api.requests]


    def _find_the_deposition_unpublished_with_attach_problem(self, uploaded: bytes) -> str:
        """Run attach-problem while the deposition reads back unpublished, and return the recorded
        intent's id. The read discards the publish claim, and attach-problem publishes nothing."""
        self.fake_api = _UnpublishedRecordZenodoApi(uploaded)
        _draft._open_url = self.fake_api
        output = _run_draft_command(["attach-problem"], 1, self)
        self.assertIn("publication_unconfirmed", output)
        self.assertIn("The record of this deposit is not published. Run exactory-draft deposit to finish it.", output)
        intent_id = _read_journal(self.workspace_dir)["operation_id"]
        intent = Store(self.workspace_dir).snapshot()["records"]["remote_intent"][intent_id]
        self.assertEqual([entry["name"] for entry in intent["discarded"]], ["publish"])
        self.fake_api = _FakeZenodoApi()
        _draft._open_url = self.fake_api
        return intent_id


    def _stop_before_the_publish_claim(self) -> str:
        """Run the deposit until the read of its record's draft document is lost, before any
        publish claim, and return the recorded intent's id."""
        self.fake_api = _LostResponseZenodoApi("/records/4242/draft")
        _draft._open_url = self.fake_api
        self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=1)
        self.fake_api = _FakeZenodoApi()
        _draft._open_url = self.fake_api
        return _read_journal(self.workspace_dir)["operation_id"]


class TestDirectDepositForAProblem(_PendingAttachmentTests, _PlainWorkspaceDepositTestCase):
    _NEXT_DEPOSIT_ADVICE_MSG = "To publish another record for this problem, run the command again."

    def setUp(self) -> None:
        super().setUp()
        self.exactory = _install_exactory(self)

    def _change_the_draft(self) -> None:
        (self.workspace_dir / "draft" / "paper.pdf").write_bytes(b"%PDF-1.4 a changed paper")
        (self.workspace_dir / "draft" / "abstract.txt").write_text("A changed abstract.\n")

    def _lose_the_publish_response(self) -> bytes:
        """Run the deposit with its publish response lost, and return the uploaded paper."""
        self.fake_api = _LostResponseZenodoApi("/actions/publish")
        _draft._open_url = self.fake_api
        _, stderr_text = self._deposit_on_split_streams(_PROBLEM_DEPOSIT, expected_exit_code=1)
        # The journal makes a rerun safe, so the advice sends the user back to the same command. It
        # promises an attachment of a production record only, and it says when removing the journal is safe.
        self.assertIn("Run the same command again", stderr_text)
        self.assertIn("A production record is also attached to the problem.", stderr_text)
        self.assertNotIn("a second run publishes a second permanent record", stderr_text)
        self.assertIn(f"{_JOURNAL_PATH_TEXT} stays as the recovery record of this deposit.", stderr_text)
        self.assertIn(f"{_REMOVAL_RULE_MSG} deposition 4242 (https://zenodo.org/api/deposit/4242) is not published,"
                      " or decide not to publish it. The command never removes it.", stderr_text)
        return _read_request(self.fake_api.requests, "PUT", "/files/bucket-1/paper.pdf").data

    def _answer_with(self, fake_api) -> None:
        self.fake_api = fake_api
        _draft._open_url = fake_api


    def _replace_the_journal_when(self, url_suffix: str, journal: dict = _OTHER_JOURNAL) -> None:
        """Write the journal of another operation when the named request goes out: a writer
        outside the run, which the workspace lock does not stop."""
        journal_path = self.workspace_dir / ".exactory" / "problem-deposit.json"
        self._answer_with(_InterleavingZenodoApi(b"%PDF-1.4 fake paper", "POST", url_suffix,
                                                 lambda: write_atomic(journal_path, json.dumps(journal).encode("utf-8"))))


# The cases below are the paths the deposit tests above do not reach: the real body of
# _call_exactory, which they replace, and the refusals that stop a deposit for a problem.


class TestRemovedProblemLinks(_PlainWorkspaceDepositTestCase):
    def setUp(self) -> None:
        super().setUp()
        self.exactory = _install_exactory(self)
        attach = _draft._attach_recorded_record

        def attach_without_zenodo(journal, **kwargs):
            with unittest.mock.patch.object(_draft, "_open_url", side_effect=AssertionError("unexpected Zenodo request")), \
                    unittest.mock.patch.object(_draft, "_read_zenodo_token", side_effect=AssertionError("unexpected token read")):
                return attach(journal, **kwargs)

        patcher = unittest.mock.patch.object(_draft, "_attach_recorded_record", side_effect=attach_without_zenodo)
        patcher.start()
        self.addCleanup(patcher.stop)

    def _record_journal(self, journal: dict) -> None:
        write_atomic(self.workspace_dir / _JOURNAL_PATH_TEXT, json.dumps(journal).encode("utf-8"))

    def _assert_removed(self, output: str, doi: str, *, is_retry: bool) -> None:
        self.assertIn(f"A moderator removed the link of record {doi} from problem {_PROBLEM_ID}.", output)
        self.assertIn(f"The record stays published as {doi}.", output)
        self.assertIn(_build_settled_removal_rule(doi), output)
        self.assertNotIn("Resolve that cause", output)
        self.assertNotIn("It attaches the recorded record", output)
        if is_retry:
            self.assertIn("belongs to the earlier deposit for this problem. This run published nothing.", output)
        journal = _read_journal(self.workspace_dir)
        self.assertEqual((journal["settled"], journal["attached"], journal["doi"]), (True, False, doi))


class TestCallExactory(unittest.TestCase):
    """The one function that reaches the exactory API runs the exactory command in a child
    process. These tests run its own body against a stand-in for subprocess.run."""

    def test_the_command_runs_against_the_recorded_origin_with_the_caller_environment(self) -> None:
        answer = subprocess.CompletedProcess(["problem"], 0, "{}", "")
        with unittest.mock.patch.dict(os.environ, {"EXACTORY_API_URL": "https://elsewhere.test",
                                                   "EXACTORY_API_KEY": "key-for-the-test"}), \
                unittest.mock.patch.object(subprocess, "run", return_value=answer) as run:
            self.assertIs(_draft._call_exactory(["problem", _PROBLEM_ID], "https://api.test"), answer)

        command = run.call_args.args[0]
        self.assertEqual(command[0], sys.executable)
        self.assertEqual(Path(command[1]).name, "exactory")
        self.assertTrue(Path(command[1]).is_file())
        self.assertEqual(command[2:], ["problem", _PROBLEM_ID])
        environment = run.call_args.kwargs["env"]
        self.assertEqual(environment["EXACTORY_API_URL"], "https://api.test")
        self.assertEqual(environment["EXACTORY_API_KEY"], "key-for-the-test")
        self.assertEqual(run.call_args.kwargs["timeout"], _draft._EXACTORY_TIMEOUT_SECONDS)

    def test_a_command_that_does_not_answer_ends_as_a_failed_read(self) -> None:
        with unittest.mock.patch.object(subprocess, "run", side_effect=subprocess.TimeoutExpired(["exactory"], 120)):
            completed = _draft._call_exactory(["me"], "https://api.test")

        self.assertEqual(completed.returncode, 1)
        self.assertIn(f"did not answer within {_draft._EXACTORY_TIMEOUT_SECONDS} seconds", completed.stderr)


class TestProblemDepositRefusals(_PlainWorkspaceDepositTestCase):
    def setUp(self) -> None:
        super().setUp()
        self.exactory = _install_exactory(self)

    def _answer_exactory_command(self, command: str, completed: subprocess.CompletedProcess) -> None:
        """Answer the named exactory command with `completed`. The recorder answers every other one."""
        recorder = self.exactory

        def call(argv: list[str], api_url: str) -> subprocess.CompletedProcess:
            if argv[0] != command:
                return recorder(argv, api_url)
            recorder.calls.append((list(argv), api_url))
            return completed
        _draft._call_exactory = call

    def _write_journal_bytes(self, data: bytes) -> Path:
        path = self.workspace_dir / ".exactory" / "problem-deposit.json"
        path.write_bytes(data)
        return path

    def test_a_removed_problem_stops_before_any_zenodo_request(self) -> None:
        self._answer_exactory_command("problem", subprocess.CompletedProcess(
            ["problem"], 0, json.dumps({"id": _PROBLEM_ID, "removed": True}), ""))

        output = self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=1)

        self.assertIn(f"Problem {_PROBLEM_ID} is removed", output)
        self.assertEqual(self.fake_api.requests, [])

    def test_an_exactory_read_that_fails_stops_before_any_zenodo_request(self) -> None:
        self._answer_exactory_command("problem", subprocess.CompletedProcess(
            ["problem"], 1, "", "The server rejected the API key."))

        output = self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=1)

        self.assertIn(f"exactory problem {_PROBLEM_ID} failed, so nothing was deposited", output)
        self.assertIn("The server rejected the API key.", output)
        self.assertEqual([argv[0] for argv, _ in self.exactory.calls], ["problem"])
        self.assertEqual(self.fake_api.requests, [])

    def test_an_exactory_answer_that_is_not_json_stops_before_any_zenodo_request(self) -> None:
        self._answer_exactory_command("problem", subprocess.CompletedProcess(["problem"], 0, "not json", ""))

        output = self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=1)

        self.assertIn(f"exactory problem {_PROBLEM_ID} printed no JSON, so nothing was deposited", output)
        self.assertEqual(self.fake_api.requests, [])

    def test_a_draft_deposit_names_the_problem_and_keeps_no_journal(self) -> None:
        os.environ["EXACTORY_API_URL"] = "https://api.test/"

        output = self._deposit(["--production", "--creator", "Shiroshita, Ryosuke", "--math-problem", _PROBLEM_ID])

        metadata = json.loads(_read_request(self.fake_api.requests, "PUT", "/deposit/depositions/4242").data)["metadata"]
        self.assertEqual(metadata["related_identifiers"],
                         [{"identifier": f"https://api.test/math/{_PROBLEM_ID}", "relation": "references"}])
        self.assertEqual({url for _, url in self.exactory.calls}, {"https://api.test"})
        self.assertEqual(self.exactory.links(), [])
        self.assertEqual(_count_publishes(self.fake_api), 0)
        self.assertIn("This draft stays unattached", output)
        self.assertFalse((self.workspace_dir / ".exactory" / "problem-deposit.json").exists())

    def test_the_application_origin_defaults_to_the_production_one(self) -> None:
        del os.environ["EXACTORY_API_URL"]

        self._deposit([*_PRODUCTION_PUBLISH, "--math-problem", _PROBLEM_ID])

        origin = "https://www.exactory.ai"
        self.assertEqual({url for _, url in self.exactory.calls}, {origin})
        self.assertEqual(_read_journal(self.workspace_dir)["math_problem"], {"problem_id": _PROBLEM_ID, "api_url": origin})

    def test_attach_problem_without_a_journal_is_refused(self) -> None:
        output = _run_draft_command(["attach-problem"], 1, self)

        self.assertIn(".exactory/problem-deposit.json does not exist here", output)
        self.assertEqual(self.fake_api.requests, [])
        self.assertEqual(self.exactory.calls, [])

    def test_attach_problem_on_an_attached_journal_changes_nothing(self) -> None:
        self._deposit(_PROBLEM_DEPOSIT)
        sent = len(self.fake_api.requests)

        output = _run_draft_command(["attach-problem"], None, self)

        self.assertIn("is already attached. Nothing was changed.", output)
        self.assertEqual(len(self.fake_api.requests), sent)
        self.assertEqual(len(self.exactory.links()), 1)

    def test_a_journal_that_cannot_be_trusted_stops_every_command_before_it_sends_anything(self) -> None:
        unsettled = dict(_OTHER_JOURNAL)
        cases = (
            ("not JSON", b"{not json", "cannot be read. Cause: "),
            ("not UTF-8", b"\xff\xfe\x00{", "cannot be read. Cause: "),
            ("a list", b"[]", "it is not a JSON object"),
            ("a path of no command", json.dumps(dict(unsettled, path="elsewhere")).encode(),
             'the key "path" must be "managed" or "direct"'),
            ("a path alone", json.dumps({"path": "direct"}).encode(),
             'the key "operation_id" must be a text that is not empty'),
            ("an empty operation id", json.dumps(dict(unsettled, operation_id="")).encode(),
             'the key "operation_id" must be a text that is not empty'),
            ("an environment that is not Zenodo's", json.dumps(dict(unsettled, environment="staging")).encode(),
             'the key "environment" must be "production" or "sandbox"'),
            ("a host that is not Zenodo's", json.dumps(dict(unsettled, base_url="https://zenodo.example.test/api")).encode(),
             'the key "base_url" must be https://zenodo.org/api, the Zenodo API of the production environment'),
            ("the host of the other environment", json.dumps(dict(unsettled, environment="sandbox")).encode(),
             'the key "base_url" must be https://sandbox.zenodo.org/api, the Zenodo API of the sandbox environment'),
            ("settled as text", json.dumps(dict(unsettled, settled="false")).encode(),
             'the key "settled" must be true or false'),
            ("attached as a number", json.dumps(dict(unsettled, attached=0)).encode(),
             'the key "attached" must be true or false'),
            ("no problem", json.dumps({key: value for key, value in unsettled.items() if key != "math_problem"}).encode(),
             'the key "math_problem" must hold the texts "problem_id" and "api_url"'),
            ("no problem id", json.dumps(dict(unsettled, math_problem={"api_url": "https://api.test"})).encode(),
             'the key "math_problem" must hold the texts "problem_id" and "api_url"'),
            ("a deposition id as text", json.dumps(dict(unsettled, deposition_id="4000")).encode(),
             'the key "deposition_id" must be a whole number'),
            ("a deposition id as a flag", json.dumps(dict(unsettled, deposition_id=True)).encode(),
             'the key "deposition_id" must be a whole number'),
            ("no draft url", json.dumps({key: value for key, value in unsettled.items() if key != "draft_url"}).encode(),
             'the key "draft_url" must be a text'),
            ("an empty DOI", json.dumps(dict(_UNATTACHED_JOURNAL, doi="")).encode(),
             'the key "doi" must be a text that is not empty'),
            ("attached while unsettled", json.dumps(dict(unsettled, attached=True)).encode(),
             'the key "attached" is true, but the journal is not settled with a DOI'),
            ("a sandbox DOI under the production environment",
             json.dumps(dict(_UNATTACHED_JOURNAL, doi="10.5072/zenodo.4000")).encode(),
             'the key "doi" must start with 10.5281/, the DOI prefix of the production environment'),
            ("a production DOI under the sandbox environment",
             json.dumps(dict(_SANDBOX_JOURNAL, doi="10.5281/zenodo.4000")).encode(),
             'the key "doi" must start with 10.5072/, the DOI prefix of the sandbox environment'),
            ("a DOI that no Zenodo issues", json.dumps(dict(_UNATTACHED_JOURNAL, doi="10.1234/other")).encode(),
             'the key "doi" must start with 10.5281/, the DOI prefix of the production environment'),
            ("a key that appears twice", b'{"operation_id": "a", "operation_id": "b"}',
             "cannot be read. Cause: Expected finite JSON without duplicate fields."),
            ("nesting that is too deep", b"[" * 200000 + b"]" * 200000,
             "cannot be read. Cause: Expected finite JSON without duplicate fields."),
        )
        for label, data, complaint_msg in cases:
            path = self._write_journal_bytes(data)
            for argv, failure_msg in _JOURNAL_READING_COMMANDS:
                with self.subTest(journal=label, command=argv[0]):
                    output = _run_draft_command(argv, 1, self)
                    self.assertIn(f"{_JOURNAL_PATH_TEXT} ", output)
                    self.assertIn(complaint_msg, output)
                    # The file may hold an unsettled deposit, so the message says when removing it is safe.
                    self.assertIn(f"{_REMOVAL_RULE_MSG} the deposition it names is not published, or decide not to"
                                  " publish it. The command never removes it.", output)
                    self.assertTrue(output.rstrip().endswith(failure_msg), output)
                    self.assertEqual(path.read_bytes(), data)
        self.assertEqual(self.fake_api.requests, [])
        self.assertEqual(self.exactory.calls, [])

    def test_a_journal_that_is_not_a_regular_file_is_refused_by_every_command_and_never_followed(self) -> None:
        path = self.workspace_dir / ".exactory" / "problem-deposit.json"
        elsewhere = self.workspace_dir / "elsewhere.json"
        elsewhere.write_text(json.dumps(_UNATTACHED_JOURNAL), encoding="utf-8")
        symlink_cause_msg = "Research paths must not contain symlinks or non-directories"
        regular_file_cause_msg = "Research content must be a regular file"
        # A symlink would send every command to a file outside the workspace. A named pipe would hold a
        # plain read until a writer came.
        for label, create, remove, cause_msg in (
                ("a symlink", lambda: path.symlink_to(elsewhere), path.unlink, symlink_cause_msg),
                ("a directory", path.mkdir, path.rmdir, regular_file_cause_msg),
                ("a named pipe", lambda: os.mkfifo(path), path.unlink, regular_file_cause_msg)):
            create()
            for argv, failure_msg in _JOURNAL_READING_COMMANDS:
                with self.subTest(file=label, command=argv[0]):
                    output = _run_draft_command(argv, 1, self)
                    self.assertIn(f"{_JOURNAL_PATH_TEXT} cannot be read. Cause: {cause_msg}.", output)
                    self.assertIn(f"{_REMOVAL_RULE_MSG} the deposition it names is not published, or decide not to publish"
                                  " it. The command never removes it.", output)
                    self.assertTrue(output.rstrip().endswith(failure_msg), output)
            remove()
        self.assertEqual(elsewhere.read_text(encoding="utf-8"), json.dumps(_UNATTACHED_JOURNAL))
        self.assertEqual(self.fake_api.requests, [])
        self.assertEqual(self.exactory.calls, [])

    def test_the_help_of_math_problem_describes_the_retry_and_the_refusal(self) -> None:
        sink = io.StringIO()
        with contextlib.redirect_stdout(sink), self.assertRaises(SystemExit) as stopped:
            _draft._build_parser().parse_args(["deposit", "--help"])

        self.assertEqual(stopped.exception.code, 0)
        self.assertIn("While an earlier published record waits for its attachment, a publishing deposit for the same"
                      " problem attaches that record and publishes nothing new, and a publishing deposit for another"
                      " problem is refused. exactory-draft attach-problem attaches the waiting record alone.",
                      " ".join(sink.getvalue().split()))

    def test_an_empty_problem_id_is_refused_and_never_dropped(self) -> None:
        output = self._deposit([*_PRODUCTION_PUBLISH, "--math-problem", ""], expected_exit_code=2)

        self.assertIn('"" is not a problem id. Copy the id from the problem page.', output)
        self.assertEqual(self.fake_api.requests, [])
        self.assertEqual(self.exactory.calls, [])

    def test_an_exactory_answer_that_is_not_an_object_stops_before_any_zenodo_request(self) -> None:
        self._answer_exactory_command("problem", subprocess.CompletedProcess(["problem"], 0, "[true]", ""))

        output = self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=1)

        self.assertIn(f"exactory problem {_PROBLEM_ID} printed JSON that is not an object, so nothing was"
                      " deposited.", output)
        self.assertEqual(self.fake_api.requests, [])

    def test_a_deposit_for_no_problem_that_overlaps_a_running_one_is_refused(self) -> None:
        # Every deposit reads the journal first, so every deposit takes the workspace lock.
        self.fake_api = _InterleavingZenodoApi(b"%PDF-1.4 fake paper", "POST", "/deposit/depositions",
                                               lambda: self._deposit(_PRODUCTION_PUBLISH, expected_exit_code=1))
        _draft._open_url = self.fake_api

        self._deposit(_PROBLEM_DEPOSIT)

        self.assertIn("remote_operation_owned", self.fake_api.interleaved)
        self.assertEqual(self.requested().count(("POST", "https://zenodo.org/api/deposit/depositions")), 1)
        self.assertEqual(_count_publishes(self.fake_api), 1)


class _PublishWithoutDoiZenodoApi(_FakeZenodoApi):
    """Answers like the fake, except that the answer to the publish request carries no DOI."""

    def __call__(self, request):
        if request.get_method() == "POST" and request.full_url.endswith("/actions/publish"):
            self.requests.append(request)
            return {"id": 4242, "links": {"record_html": "https://zenodo.org/api/records/4242"}}
        return super().__call__(request)


class _PublishedWithoutDoiZenodoApi(_FakeZenodoApi):
    """Answers like the fake, except that the deposition of the foreign journal reads back published
    with no DOI."""

    def __call__(self, request):
        if request.get_method() == "GET" and request.full_url.endswith("/deposit/depositions/4000"):
            self.requests.append(request)
            return {"id": 4000, "submitted": True}
        return super().__call__(request)


class _PublishedForeignDepositionZenodoApi(_FakeZenodoApi):
    """Answers like the fake, except that deposition 4000 of the foreign journal reads back published."""

    def __call__(self, request):
        if request.get_method() == "GET" and request.full_url.endswith("/deposit/depositions/4000"):
            self.requests.append(request)
            return {"id": 4000, "submitted": True, "doi": "10.5072/zenodo.4000",
                    "links": {"record_html": "https://sandbox.zenodo.org/records/4000"}}
        return super().__call__(request)


class _StoreAtPublishZenodoApi(_FakeZenodoApi):
    """Answers like the fake, and keeps the deposit that the workspace store held when the publish
    request went out: the record that survives a projection export."""

    def __init__(self, workspace_dir: Path) -> None:
        super().__init__()
        self.workspace_dir = workspace_dir
        self.deposit_at_publish: dict | None = None

    def __call__(self, request):
        if request.full_url.endswith("/actions/publish"):
            self.deposit_at_publish = Store(self.workspace_dir).snapshot()["records"].get("workspace", {}).get("deposit")
        return super().__call__(request)


class TestProblemDepositJournalStates(_PlainWorkspaceDepositTestCase):
    """What each state of the journal lets a command do (design 2026-10-12 §17). Unsettled: the
    publication is uncertain, and every deposit settles it first. Settled with a DOI and not
    attached: the publication is certain, and attach-problem attaches the record. The other settled
    states have nothing left to attach."""

    def setUp(self) -> None:
        super().setUp()
        self.exactory = _install_exactory(self)

    def _record_journal(self, journal: dict) -> None:
        write_atomic(self.workspace_dir / ".exactory" / "problem-deposit.json", json.dumps(journal).encode("utf-8"))

    def _answer_with(self, fake_api) -> None:
        self.fake_api = fake_api
        _draft._open_url = fake_api


    def _at_another_origin(self, journal: dict, problem_id: str = _OTHER_PROBLEM_ID) -> dict:
        return dict(journal, math_problem={"problem_id": problem_id, "api_url": "https://recorded.test"})

    def _assert_stopped_before_sending_anything(self, output: str, journal: dict, current_origin: str = "https://api.test") -> None:
        problem_id = journal["math_problem"]["problem_id"]
        stop_msg = (f"The recorded deposit for problem {problem_id} names the exactory origin https://recorded.test. This"
                    f" run uses the exactory origin {current_origin}. The recorded origin would receive your API key."
                    f" Nothing was sent, and {_JOURNAL_PATH_TEXT} stays as it is. If https://recorded.test is your own"
                    " exactory origin, ")
        if journal["settled"]:
            # The record is published: attach it from its own origin, or give the attachment up.
            self.assertIn(f"{stop_msg}run exactory-draft attach-problem with EXACTORY_API_URL set to https://recorded.test."
                          f" {_build_settled_removal_rule(journal['doi'])}", output)
        else:
            self.assertIn(f"{stop_msg}run the command again with EXACTORY_API_URL set to https://recorded.test.", output)
        # An unsettled journal may hold an unpublished deposition, so only its message gives that removal rule.
        self.assertEqual(_REMOVAL_RULE_MSG in output, not journal["settled"])
        self.assertEqual(self.fake_api.requests, [])
        self.assertEqual(self.exactory.calls, [])
        self.assertEqual(_read_journal(self.workspace_dir), journal)


    def _record_unclaimed_managed_journal_elsewhere(self) -> dict:
        """An unsettled managed journal at another origin whose intent never sent its publish request."""
        store = Store(self.workspace_dir)
        metadata = {"related_identifiers": [{"identifier": f"https://recorded.test/math/{_OTHER_PROBLEM_ID}",
                                             "relation": "references"}]}
        intent_id = begin_intent(store, "deposit", _build_intent_binding(metadata=metadata),
                                 expected_revision=store.revision, request_id="unclaimed-elsewhere")["id"]
        journal = _build_managed_journal(intent_id, math_problem={"problem_id": _OTHER_PROBLEM_ID,
                                                                  "api_url": "https://recorded.test"})
        self._record_journal(journal)
        return journal


class TestExplainUnsettledJournal(_PlainWorkspaceDepositTestCase):
    """The note that every exit of a command carries while its journal is unsettled."""

    def _record_journal(self, journal: dict) -> None:
        (self.workspace_dir / ".exactory" / "problem-deposit.json").write_text(json.dumps(journal), encoding="utf-8")

    def _note_for(self, journal: dict | None) -> str:
        return _draft._build_unsettled_journal_note(journal)


class TestPublishedPriorRule(unittest.TestCase):
    """The prior concrete record that a new version revises (research_harness.zenodo)."""

    def test_a_published_prior_in_the_same_environment_is_accepted(self) -> None:
        prior = {"environment": "production", "deposition_id": 4242, "draft_url": "https://zenodo.org/deposit/4242",
                 "doi": "10.5281/zenodo.4242"}

        self.assertTrue(has_published_record(prior))
        self.assertIsNone(require_published_prior(prior, "production"))

    def test_a_prior_without_a_doi_is_refused_with_its_deposition_named(self) -> None:
        prior = {"environment": "production", "deposition_id": 4242, "draft_url": "https://zenodo.org/deposit/4242"}

        self.assertFalse(has_published_record(prior))
        with self.assertRaises(ResearchError) as refused:
            require_published_prior(prior, "production")
        self.assertEqual(refused.exception.code, "publication_prior_required")
        # One fact the code knows, and one instruction.
        self.assertEqual(refused.exception.message, "The prior deposit, deposition 4242, has no recorded DOI. Open"
                                                    " https://zenodo.org/deposit/4242 and check its state.")
        self.assertEqual(refused.exception.details, {"deposition_id": 4242})

    def test_a_prior_without_a_doi_and_without_a_page_is_refused_with_a_general_instruction(self) -> None:
        prior = {"environment": "production", "deposition_id": 4242}

        with self.assertRaises(ResearchError) as refused:
            require_published_prior(prior, "production")
        self.assertEqual(refused.exception.message,
                         "The prior deposit, deposition 4242, has no recorded DOI. Check its state on Zenodo.")

    def test_no_prior_and_a_prior_of_another_environment_are_refused(self) -> None:
        sandbox_prior = {"environment": "sandbox", "deposition_id": 4242, "doi": "10.5072/zenodo.4242"}

        for prior in (None, sandbox_prior):
            with self.subTest(prior=prior):
                with self.assertRaises(ResearchError) as refused:
                    require_published_prior(prior, "production")
                self.assertEqual(refused.exception.code, "publication_prior_required")
                self.assertIn("in the same environment", refused.exception.message)


class TestSharedExactoryApi(unittest.TestCase):
    """The origin rule and the id pattern have one home that bin/exactory and bin/exactory-draft both
    import (research_harness.exactory_api)."""

    def test_both_commands_import_the_shared_origin_rule_and_the_shared_id_pattern(self) -> None:
        exactory = _load_bin_module("exactory", "exactory_for_the_shared_rules")

        self.assertIs(exactory.read_api_base_url, read_api_base_url)
        self.assertIs(_draft.read_api_base_url, read_api_base_url)
        self.assertIs(_draft.UUID_RE, UUID_RE)

    def test_the_origin_defaults_to_the_application_and_loses_trailing_slashes(self) -> None:
        for configured, origin in ((None, "https://www.exactory.ai"), ("https://api.test", "https://api.test"),
                                   ("https://api.test/", "https://api.test"), ("https://api.test//", "https://api.test")):
            with self.subTest(configured=configured):
                environment = {} if configured is None else {"EXACTORY_API_URL": configured}
                with unittest.mock.patch.dict(os.environ, environment, clear=True):
                    self.assertEqual(read_api_base_url(), origin)

    def test_the_id_pattern_accepts_an_id_in_either_case_and_nothing_else(self) -> None:
        self.assertTrue(UUID_RE.fullmatch(_PROBLEM_ID))
        self.assertTrue(UUID_RE.fullmatch(_PROBLEM_ID.upper()))
        for text in ("", " " + _PROBLEM_ID, _PROBLEM_ID + "\n", _PROBLEM_ID[:-1], "not-an-id"):
            with self.subTest(text=text):
                self.assertIsNone(UUID_RE.fullmatch(text))


class TestZenodoTokenOrigin(unittest.TestCase):
    """The Zenodo token goes only to the Zenodo API of the environment that it belongs to
    (https://developers.zenodo.org), whichever address a journal, an intent, or an answer names."""

    def test_only_an_address_under_the_api_of_the_environment_is_approved(self) -> None:
        for url, environment, is_approved in (
                ("https://zenodo.org/api/deposit/depositions", "production", True),
                ("https://zenodo.org/api", "production", True),
                ("https://zenodo.org/api/files/bucket-1/paper.pdf?x=1#top", "production", True),
                ("https://sandbox.zenodo.org/api/deposit/depositions/4242", "sandbox", True),
                ("https://sandbox.zenodo.org/api/deposit/depositions", "production", False),
                ("https://zenodo.org/api/deposit/depositions", "sandbox", False),
                ("http://zenodo.org/api/deposit/depositions", "production", False),
                ("https://evil.test/api/deposit/depositions", "production", False),
                ("https://zenodo.org.evil.test/api/deposit/depositions", "production", False),
                ("https://zenodo.org@evil.test/api/deposit/depositions", "production", False),
                ("https://evil.test@zenodo.org/api/deposit/depositions", "production", False),
                ("https://zenodo.org:8443/api/deposit/depositions", "production", False),
                ("https://zenodo.org/apix/deposit/depositions", "production", False),
                ("https://zenodo.org/records/4242", "production", False),
                ("//zenodo.org/api/deposit/depositions", "production", False),
                ("/api/deposit/depositions", "production", False),
                ("zenodo.org/api/deposit/depositions", "production", False),
                ("https://[::1/api", "production", False),
                ("", "production", False)):
            with self.subTest(url=url, environment=environment):
                self.assertIs(_draft._is_inside_zenodo_api(url, environment), is_approved)

    def test_an_address_outside_the_api_of_the_environment_gets_no_request_and_no_token(self) -> None:
        for url in ("https://evil.test/api/files/bucket-1/paper.pdf", "https://sandbox.zenodo.org/api/deposit/depositions",
                    "http://zenodo.org/api/deposit/depositions", "https://zenodo.org.evil.test/api/deposit/depositions",
                    "https://zenodo.org/records/4242"):
            with self.subTest(url=url), unittest.mock.patch.object(_draft, "_open_url") as open_url:
                sink = io.StringIO()
                with contextlib.redirect_stderr(sink), self.assertRaises(SystemExit) as stopped:
                    _draft._call_zenodo("PUT", url, "secret-token", file_bytes=b"paper", environment="production")

                self.assertEqual(stopped.exception.code, 1)
                open_url.assert_not_called()
                self.assertEqual(sink.getvalue(), f"The address {url} is not under https://zenodo.org/api, the Zenodo API"
                                                  " of the production environment. The command sent nothing to it, and"
                                                  " the token stayed here.\n")

    def test_the_token_goes_with_a_request_to_the_api_of_its_environment(self) -> None:
        for environment, url in (("production", "https://zenodo.org/api/deposit/depositions/1"),
                                 ("sandbox", "https://sandbox.zenodo.org/api/deposit/depositions/1")):
            with self.subTest(environment=environment), \
                    unittest.mock.patch.object(_draft, "_open_url", return_value={"id": 1}) as open_url:
                self.assertEqual(_draft._call_zenodo("GET", url, "secret-token", environment=environment), {"id": 1})

                (request,), _ = open_url.call_args
                self.assertEqual(request.full_url, url)
                self.assertEqual(request.get_header("Authorization"), "Bearer secret-token")

    def test_a_refused_redirect_ends_the_call_with_the_advice_of_its_caller(self) -> None:
        url = "https://zenodo.org/api/deposit/depositions/1/actions/publish"
        for refused, refusal_msg in (
                (RefusedRedirectError(url, "https://evil.test/x", "POST", is_cross_origin=True),
                 "Zenodo answered with a redirect to https://evil.test/x, which is not on the origin of the request."
                 " The command did not follow it, and the token was not sent there."),
                # A redirect of a write within the origin leaves the result of the write open.
                (RefusedRedirectError(url, "https://zenodo.org/api/records/1", "POST", is_cross_origin=False),
                 "Zenodo answered the POST request with a redirect. The command does not follow a redirect of a POST"
                 " request, so the result of the request is not confirmed.")):
            with self.subTest(is_cross_origin=refused.is_cross_origin):
                sink = io.StringIO()
                with unittest.mock.patch.object(_draft, "_open_url", side_effect=refused), \
                        contextlib.redirect_stderr(sink), self.assertRaises(SystemExit) as stopped:
                    _draft._call_zenodo("POST", url, "secret-token",
                                        failure_advice=_draft._FailureAdvice(uncertain_msg="Check the deposition."),
                                        environment="production")

                self.assertEqual(stopped.exception.code, 1)
                self.assertEqual(sink.getvalue(), f"{refusal_msg} Check the deposition.\n")


_JSON_HEADERS = {"Content-Type": "application/json"}


def _serve_on_loopback(test_case: unittest.TestCase, respond) -> tuple[str, list]:
    """Serve on a free loopback port until the test ends. `respond(method, path)` returns the status, the
    headers, and the body of the answer, or None to close the connection without an answer. Returns the
    address and the list that gets one (method, path, Authorization header) for every request that arrives."""
    received = []

    class Handler(http.server.BaseHTTPRequestHandler):
        def _answer(self) -> None:
            length = int(self.headers.get("Content-Length", "0"))
            if length:
                self.rfile.read(length)
            received.append((self.command, self.path, self.headers.get("Authorization")))
            answer = respond(self.command, self.path)
            if answer is None:
                # The handler writes nothing, and the server closes the connection after the request.
                self.close_connection = True
                return
            status, headers, body = answer
            self.send_response(status)
            for name, value in headers.items():
                self.send_header(name, value)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        do_GET = do_POST = do_PUT = do_DELETE = _answer

        def log_message(self, *args) -> None:
            pass

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    test_case.addCleanup(thread.join)
    test_case.addCleanup(server.server_close)
    test_case.addCleanup(server.shutdown)
    return f"http://127.0.0.1:{server.server_address[1]}", received


def _answer_like_exactory(method: str, path: str) -> tuple[int, dict, bytes]:
    """Answer like the exactory API: success for every request."""
    return 200, _JSON_HEADERS, b'{"papers": []}'


class _RecordingHandler(urllib.request.BaseHandler):
    """Records the address of every HTTP request that goes through the opener it belongs to."""

    def __init__(self) -> None:
        self.urls: list[str] = []

    def http_request(self, request: urllib.request.Request) -> urllib.request.Request:
        self.urls.append(request.full_url)
        return request


class TestSameOriginRedirects(unittest.TestCase):
    """urllib sends the headers of a request, a credential included, on to the target of a redirect, and it
    turns a redirected POST into a GET at the target. A client that sends a credential follows a redirect only
    within the origin of its request (research_harness.same_origin, which the Zenodo client and the exactory
    client share)."""

    def setUp(self) -> None:
        # The requests go to the loopback address, whatever proxy the machine names.
        patcher = unittest.mock.patch.object(urllib.request, "getproxies", return_value={})
        patcher.start()
        self.addCleanup(patcher.stop)


class TestDirectCreationThatZenodoAppliedBeforeARedirect(_PlainWorkspaceDepositTestCase):
    """Codex P22 through the real transport: a loopback stand-in for the Zenodo API creates draft 4242 and answers the
    creation request with 303. The redirect handler refuses a redirect of a POST, and the command says that a draft may
    exist, so that the user looks at the drafts before a second run creates another one."""

    def setUp(self) -> None:
        super().setUp()
        # The requests go to the loopback address, whatever proxy the machine names.
        proxies = unittest.mock.patch.object(urllib.request, "getproxies", return_value={})
        proxies.start()
        self.addCleanup(proxies.stop)


class TestExactoryRedirects(_PlainWorkspaceDepositTestCase):
    """The exactory client adds the API key, so it follows no redirect to another origin. These tests run the
    real exactory command as a child process against two loopback servers: the exactory server, and the
    other origin that it redirects to. A refused redirect fails the command, so a record stays pending."""

    def setUp(self) -> None:
        super().setUp()
        # The child process reads its key and its proxy rules from the environment.
        os.environ["EXACTORY_API_KEY"] = "test-key"
        os.environ["no_proxy"] = "127.0.0.1"
        patcher = unittest.mock.patch.object(urllib.request, "getproxies", return_value={})
        patcher.start()
        self.addCleanup(patcher.stop)
        self.other_url, self.other_received = _serve_on_loopback(self, lambda method, path: (200, _JSON_HEADERS, b"{}"))

    def _serve_exactory(self, redirected: tuple[str, str], status: int = 302, *,
                        location: str | None = None) -> tuple[str, list]:
        """An exactory server. It redirects the one request named here (a method
        and the end of a path) to `location`, by default the same path at the other origin. A location that is a
        path alone stays within the origin of the server, where every other request succeeds."""
        redirected_method, redirected_path = redirected

        def respond(method: str, path: str) -> tuple[int, dict, bytes]:
            if method == redirected_method and path.endswith(redirected_path):
                return status, {"Location": location or f"{self.other_url}{path}"}, b""
            return _answer_like_exactory(method, path)
        url, received = _serve_on_loopback(self, respond)
        os.environ["EXACTORY_API_URL"] = url
        return url, received

    def _record_pending_journal(self, url: str) -> dict:
        """A published production record for the problem, recorded at `url`, whose attachment waits."""
        journal = dict(_UNATTACHED_JOURNAL, math_problem={"problem_id": _PROBLEM_ID, "api_url": url})
        (self.workspace_dir / ".exactory" / "problem-deposit.json").write_text(json.dumps(journal), encoding="utf-8")
        return journal

    def _build_read_refusal_msg(self, url: str) -> str:
        """The refusal of a redirect of the problem check. A read changes nothing, so the advice is to run again."""
        return (f"The exactory server at {url} answered the GET request with a redirect to another origin,"
                f" {self.other_url}. The command refused the redirect and sent nothing there. Make sure that"
                " EXACTORY_API_URL is correct. Then run the command again.")

    def _build_write_refusal_msg(self, url: str) -> str:
        """The refusal of a redirect of the attachment. The server may have applied it, so the user checks first."""
        return (f"The exactory server at {url} answered the POST request with a redirect to another origin,"
                f" {self.other_url}. The command refused the redirect and sent nothing there. Make sure that"
                f" EXACTORY_API_URL is correct. {build_unconfirmed_write_msg(url)}")


class TestExactoryRequestRedirects(unittest.TestCase):
    """_send_request of bin/exactory, called in process: the one place that adds the API key."""

    def setUp(self) -> None:
        patcher = unittest.mock.patch.dict(os.environ, {"EXACTORY_API_KEY": "test-key"}, clear=True)
        patcher.start()
        self.addCleanup(patcher.stop)
        proxies = unittest.mock.patch.object(urllib.request, "getproxies", return_value={})
        proxies.start()
        self.addCleanup(proxies.stop)
        self.exactory = _load_bin_module("exactory", "exactory_for_the_redirect_tests")
        self.other_url, self.other_received = _serve_on_loopback(self, lambda method, path: (200, _JSON_HEADERS, b"{}"))


class TestPlantedSettledJournal(_PlainWorkspaceDepositTestCase):
    """A settled managed journal that records another exactory origin and names an intent that never claimed its
    publish step: a state that a workspace from someone else can hold, and that the journal check accepts. These
    tests run the real exactory command as a child process. One loopback server stands in for the recorded origin
    and one for the origin of the run, so every request that the command sent would arrive at one of them."""

    def setUp(self) -> None:
        super().setUp()
        # The child process reads its key and its proxy rules from the environment.
        os.environ["EXACTORY_API_KEY"] = "test-key"
        os.environ["no_proxy"] = "127.0.0.1"
        patcher = unittest.mock.patch.object(urllib.request, "getproxies", return_value={})
        patcher.start()
        self.addCleanup(patcher.stop)
        self.recorded_url, self.recorded_received = _serve_on_loopback(self, _answer_like_exactory)
        self.current_url, self.current_received = _serve_on_loopback(self, _answer_like_exactory)
        os.environ["EXACTORY_API_URL"] = self.current_url
        store = Store(self.workspace_dir)
        metadata = {"related_identifiers": [{"identifier": f"{self.recorded_url}/math/{_PROBLEM_ID}",
                                             "relation": "references"}]}
        intent_id = begin_intent(store, "deposit", _build_intent_binding(metadata=metadata),
                                 expected_revision=store.revision, request_id="planted-unclaimed")["id"]
        self.journal = _build_managed_journal(intent_id, settled=True, doi=_EARLIER_DOI,
                                              math_problem={"problem_id": _PROBLEM_ID, "api_url": self.recorded_url})


class TestAttachmentWhoseAnswerDidNotArriveInFull(_PlainWorkspaceDepositTestCase):
    """The real exactory command, as a child process, attaches a waiting record through a loopback server whose answer
    to the attachment does not arrive in full. The command ends with its message instead of a traceback, and the
    record stays pending for attach-problem, as after any other failure of the attachment."""

    def setUp(self) -> None:
        super().setUp()
        # The child process reads its key and its proxy rules from the environment.
        os.environ["EXACTORY_API_KEY"] = "test-key"
        os.environ["no_proxy"] = "127.0.0.1"
        patcher = unittest.mock.patch.object(urllib.request, "getproxies", return_value={})
        patcher.start()
        self.addCleanup(patcher.stop)


class TestIntentAndJournalAgreement(_PlainWorkspaceDepositTestCase):
    """A command executes the intent that a journal names only when the two describe one operation, and it
    checks that before it reads a token (design 2026-10-12 §17). A workspace can come from someone else."""

    def setUp(self) -> None:
        super().setUp()
        self.exactory = _install_exactory(self)
        # No command in these tests may read a token. A read fails the test.
        reader = unittest.mock.patch.object(_draft, "_read_zenodo_token", side_effect=AssertionError("a token was read"))
        reader.start()
        self.addCleanup(reader.stop)
        self.store = Store(self.workspace_dir)

    def _save_intent(self, request_id: str, **changes) -> str:
        return begin_intent(self.store, "deposit", _build_intent_binding(**changes),
                            expected_revision=self.store.revision, request_id=request_id)["id"]

    def _record_journal(self, journal: dict) -> None:
        (self.workspace_dir / ".exactory" / "problem-deposit.json").write_text(json.dumps(journal), encoding="utf-8")


class TestHostileZenodoLinks(_PlainWorkspaceDepositTestCase):
    """A link in an answer of Zenodo is an address like any other: the token goes only to the Zenodo API."""

    def setUp(self) -> None:
        super().setUp()
        self.exactory = _install_exactory(self)


if __name__ == "__main__":
    unittest.main()
