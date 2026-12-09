"""Focused selections of the original test_draft tests."""
from __future__ import annotations

import test_draft as fixtures
from test_draft import (
    Store,
    _CreatedBeforeItsAnswerZenodoApi,
    _DEPOSITED_THROUGH_EXACTORY_SENTENCE,
    _FailingRequestZenodoApi,
    _FakeZenodoApi,
    _LostResponseZenodoApi,
    _REQUEST_FAILURES,
    _StatusErrorZenodoApi,
    _StdoutRecordingZenodoApi,
    _build_fresh_draft_advice,
    _build_uncertain_creation_advice,
    _draft,
    _link_deposit_state_elsewhere,
    _read_request,
    _refuse_the_direct_deposit_record_through_the_wait,
    _run_draft_command,
    http,
    io,
    json,
    urllib,
    zipfile,
)


class TestDirectDeposit(fixtures.TestDirectDeposit):
    def test_a_blank_abstract_file_is_refused_before_any_request(self) -> None:
        (self.workspace_dir / "draft" / "abstract.txt").write_text(" \n\n")
        stderr_text = self._deposit(["--creator", "Shiroshita, Ryosuke"], expected_exit_code=2)
        self.assertIn("abstract", stderr_text)
        self.assertEqual(self.fake_api.requests, [])

    def test_a_creation_that_did_not_go_out_keeps_the_advice_to_run_the_command_again(self) -> None:
        # A connection refusal proves that Zenodo received no request, so no draft exists.
        self.fake_api = _FailingRequestZenodoApi("POST", "/deposit/depositions", lambda request: urllib.error.URLError(
            ConnectionRefusedError(61, "Connection refused")))
        _draft._open_url = self.fake_api
        output = self._deposit(["--publish", "--creator", "Shiroshita, Ryosuke"], expected_exit_code=1)
        self.assertIn("The client cannot reach the Zenodo API. Cause: [Errno 61] Connection refused. Make sure that the"
                      " network is available. Then run the command again.\n", output)
        self.assertNotIn("may have created a draft deposition", output)

    def test_a_creation_that_zenodo_applied_before_a_server_error_names_the_draft_that_may_exist(self) -> None:
        self.fake_api = _CreatedBeforeItsAnswerZenodoApi(lambda request: urllib.error.HTTPError(
            request.full_url, 503, "Zenodo error", {}, io.BytesIO(b"the gateway answered")))
        _draft._open_url = self.fake_api
        output = self._deposit(["--production", "--creator", "Shiroshita, Ryosuke"], expected_exit_code=1)
        self.assertIn("The Zenodo API returned HTTP 503.\nthe gateway answered\nThe server states no outcome for this"
                      f" request. {_build_uncertain_creation_advice('https://zenodo.org')}\n", output)
        self.assertNotIn("Then run the command again", output)
        self.assertEqual(self.fake_api.created_deposition_ids, [4242])
        self.assertEqual(self.requested(), [("POST", "https://zenodo.org/api/deposit/depositions")])

    def test_a_creation_whose_answer_breaks_off_or_is_not_json_names_the_draft_that_may_exist(self) -> None:
        # What the real _open_url raises for an answer that breaks off, and for a body that is not JSON.
        for label, error, cause in (
                ("an answer that breaks off", http.client.IncompleteRead(b'{"id": 42', 200),
                 "IncompleteRead(9 bytes read, 200 more expected)"),
                ("a body that is not JSON", json.JSONDecodeError("Expecting value", "<html>", 0),
                 "the body of the answer is not JSON")):
            with self.subTest(answer=label):
                self.fake_api = _CreatedBeforeItsAnswerZenodoApi(lambda request, error=error: error)
                _draft._open_url = self.fake_api
                output = self._deposit(["--publish", "--creator", "Shiroshita, Ryosuke"], expected_exit_code=1)
                self.assertIn(f"The client cannot read the answer of the Zenodo API. Cause: {cause}."
                              f" {_build_uncertain_creation_advice('https://sandbox.zenodo.org')}\n", output)
                self.assertEqual(self.fake_api.created_deposition_ids, [4242])

    def test_a_draft_state_that_is_not_an_object_is_refused_before_any_request(self) -> None:
        # A JSON scalar is valid JSON and names no title, so it lands on the
        # same refusal a state without a title lands on.
        for state_text in ("null", "7"):
            with self.subTest(state=state_text):
                (self.workspace_dir / ".exactory" / "draft.json").chmod(0o600)
                (self.workspace_dir / ".exactory" / "draft.json").write_text(
                    state_text + "\n", encoding="utf-8"
                )
                stderr_text = self._deposit(["--creator", "Shiroshita, Ryosuke"], expected_exit_code=2)
                self.assertIn("names no title", stderr_text)
                self.assertEqual(self.fake_api.requests, [])

    def test_a_draft_state_without_a_title_is_refused_before_any_request(self) -> None:
        (self.workspace_dir / ".exactory" / "draft.json").chmod(0o600)
        (self.workspace_dir / ".exactory" / "draft.json").write_text(
            json.dumps({"version": 1, "category": "cs.MA"}) + "\n", encoding="utf-8"
        )
        stderr_text = self._deposit(["--creator", "Shiroshita, Ryosuke"], expected_exit_code=2)
        self.assertIn("names no title", stderr_text)
        self.assertEqual(self.fake_api.requests, [])

    def test_a_failure_after_a_new_version_draft_says_that_a_second_run_continues_with_it(self) -> None:
        # https://developers.zenodo.org states that a new version call has no effect while the draft of the first
        # call is a draft, so a second run continues with that draft and creates no other.
        self._deposit(["--publish", "--creator", "Shiroshita, Ryosuke"])
        self.fake_api = _FailingRequestZenodoApi("PUT", "/files/bucket-2/paper.pdf", lambda request: OSError("reset"))
        _draft._open_url = self.fake_api

        _, stderr_text = self._deposit_on_split_streams(["--new-version", "--creator", "Shiroshita, Ryosuke"],
                                                        expected_exit_code=1)

        self.assertTrue(stderr_text.endswith(
            "Deposition 4343 of this run stays a draft on Zenodo: https://sandbox.zenodo.org/api/deposit/4343. Run the"
            " same command again with --new-version. It reads the workspace's record first. If that record has no"
            " DOI, it reads deposition 4242 back first. It continues with this draft while it is unpublished, and"
            " never publishes a second record.\n"), stderr_text)

    def test_a_lost_create_response_names_the_draft_that_may_exist(self) -> None:
        # Zenodo can have created the draft before the answer was lost, and a
        # second run creates another one, so the advice is to look at the
        # drafts first.
        self.fake_api = _LostResponseZenodoApi("/deposit/depositions")
        _draft._open_url = self.fake_api
        output = self._deposit(["--publish", "--creator", "Shiroshita, Ryosuke"],
                               expected_exit_code=1)
        self.assertIn("The client cannot read the answer of the Zenodo API. Cause: connection reset by peer."
                      f" {_build_uncertain_creation_advice('https://sandbox.zenodo.org')}", output)
        self.assertNotIn("Then run the command again", output)
        self.assertEqual(self.requested(),
                         [("POST", "https://sandbox.zenodo.org/api/deposit/depositions")])

    def test_a_lost_publish_response_names_the_record_instead_of_a_second_run(self) -> None:
        # A plain deposit saves no intent. The advice names the record to open
        # before another plain run, and the advice to send the request
        # again stays off this one request. The advice stands on stderr alone,
        # because the caller that reads it there holds no stdout line.
        self.fake_api = _LostResponseZenodoApi("/actions/publish")
        _draft._open_url = self.fake_api
        stdout_text, stderr_text = self._deposit_on_split_streams(
            ["--publish", "--creator", "Shiroshita, Ryosuke"], expected_exit_code=1)
        self.assertIn("Deposition 4242 is open on Zenodo:", stdout_text)
        self.assertIn("The client cannot read the answer of the Zenodo API.", stderr_text)
        self.assertIn("Deposition 4242 may be published already. Open"
                      " https://sandbox.zenodo.org/api/deposit/4242 and read its state.",
                      stderr_text)
        self.assertIn("a second plain run publishes a second permanent record", stderr_text)
        self.assertIn("If it is still a draft, delete it with the Delete button on its page, then run the command again.",
                      stderr_text)

    def test_a_lost_publish_response_of_a_new_version_says_that_a_second_run_reads_back_its_record(self) -> None:
        # The next --new-version reads the recorded deposition back before writing.
        self._deposit(["--publish", "--creator", "Shiroshita, Ryosuke"])
        self.fake_api = _FailingRequestZenodoApi("POST", "/deposit/depositions/4343/actions/publish",
                                                 lambda request: OSError("connection reset by peer"))
        _draft._open_url = self.fake_api

        _, stderr_text = self._deposit_on_split_streams(
            ["--new-version", "--publish", "--creator", "Shiroshita, Ryosuke"], expected_exit_code=1)

        self.assertTrue(stderr_text.endswith(
            "The client cannot read the answer of the Zenodo API. Cause: connection reset by peer. Deposition 4343 may"
            " be published already. Open https://sandbox.zenodo.org/api/deposit/4343 and read its state. Run the same"
            " command again with --new-version. It reads deposition 4343 back first. It continues a draft only when"
            " its record carries a concept DOI, and never publishes a second record.\n"), stderr_text)
        self.fake_api = _FakeZenodoApi()
        _draft._open_url = self.fake_api
        self._deposit(["--new-version", "--publish", "--creator", "Shiroshita, Ryosuke"])
        self.assertEqual(self.requested()[0], ("GET", "https://sandbox.zenodo.org/api/deposit/depositions/4343"))

    def test_a_new_version_refuses_an_environment_mismatch(self) -> None:
        self._deposit(["--production", "--publish", "--confirm-publish", "--creator", "Shiroshita, Ryosuke"])
        self.fake_api.requests.clear()
        stderr_text = self._deposit(["--new-version", "--creator", "Shiroshita, Ryosuke"], expected_exit_code=1)
        self.assertIn("same environment", stderr_text)
        self.assertEqual(self.fake_api.requests, [])

    def test_a_new_version_reuses_the_stored_deposition(self) -> None:
        self._deposit(["--publish", "--creator", "Shiroshita, Ryosuke"])
        self.fake_api.requests.clear()
        self._deposit(["--new-version", "--creator", "Shiroshita, Ryosuke"])
        self.assertEqual(self.requested()[0],
                         ("POST", "https://sandbox.zenodo.org/api/deposit/depositions/4242/actions/newversion"))
        self.assertEqual(self.requested()[1], ("GET", "https://sandbox.zenodo.org/api/deposit/depositions/4343"))
        self.assertIn(("PUT", "https://sandbox.zenodo.org/api/files/bucket-2/paper.pdf"), self.requested())
        self.assertEqual(self.read_deposit_state()["deposition_id"], 4343)

    def test_a_new_version_without_a_prior_record_is_an_error(self) -> None:
        stderr_text = self._deposit(["--new-version", "--creator", "Shiroshita, Ryosuke"], expected_exit_code=1)
        self.assertIn("Run a plain deposit first", stderr_text)
        self.assertEqual(self.fake_api.requests, [])

    def test_a_new_version_without_a_stored_deposition_id_is_an_error(self) -> None:
        (self.workspace_dir / ".exactory" / "deposit.json").write_text(
            json.dumps({"environment": "sandbox"}) + "\n", encoding="utf-8"
        )
        stderr_text = self._deposit(["--new-version", "--creator", "Shiroshita, Ryosuke"], expected_exit_code=1)
        self.assertIn("names no deposition_id", stderr_text)
        self.assertEqual(self.fake_api.requests, [])

    def test_a_pdf_path_that_is_a_directory_is_refused_before_any_request(self) -> None:
        directory_path = self.workspace_dir / "draft" / "paper-directory"
        directory_path.mkdir()
        stderr_text = self._deposit(["--pdf", str(directory_path), "--creator", "Shiroshita, Ryosuke"],
                                    expected_exit_code=2)
        self.assertIn("cannot read the file", stderr_text)
        self.assertEqual(self.fake_api.requests, [])

    def test_a_production_deposit_prints_a_failing_citation_report_and_continues(self) -> None:
        (self.workspace_dir / ".exactory" / "citation-check.json").unlink()
        output = self._deposit(["--production", "--creator", "Shiroshita, Ryosuke"])
        self.assertIn("Citation report: ", output)
        self.assertIn("exactory-check lookup", output)
        self.assertEqual(self.requested()[0], ("POST", "https://zenodo.org/api/deposit/depositions"))

    def test_a_production_publish_still_needs_confirmation(self) -> None:
        stderr_text = self._deposit(["--production", "--publish", "--creator", "Shiroshita, Ryosuke"],
                                    expected_exit_code=1)
        self.assertIn("--confirm-publish", stderr_text)
        self.assertEqual(self.fake_api.requests, [])

    def test_a_publish_that_did_not_go_out_or_that_zenodo_refused_names_the_draft_that_stays_unpublished(self) -> None:
        advice = _build_fresh_draft_advice(4242, "https://sandbox.zenodo.org/api/deposit/4242")
        for label, build_error, lead in (_REQUEST_FAILURES[0], _REQUEST_FAILURES[1]):
            with self.subTest(failure=label):
                self.fake_api = _FailingRequestZenodoApi("POST", "/actions/publish", build_error)
                _draft._open_url = self.fake_api

                _, stderr_text = self._deposit_on_split_streams(["--publish", "--creator", "Shiroshita, Ryosuke"],
                                                                expected_exit_code=1)

                self.assertTrue(stderr_text.endswith(f"{lead}{advice}\n"), stderr_text)
                self.assertNotIn("may be published already", stderr_text)
