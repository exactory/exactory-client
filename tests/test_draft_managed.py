"""Focused selections of the original test_draft tests."""
from __future__ import annotations

import test_draft as fixtures
from test_draft import (
    Store,
    _AGENT_WROTE_THE_PAPER_RECORD_TEXT,
    _AUTHORSHIP_RECORDER_SCRIPT_PATH,
    _DEPOSITED_THROUGH_EXACTORY_SENTENCE,
    _FakeZenodoApi,
    _FirstRequestRecordingZenodoApi,
    _LostResponseZenodoApi,
    _PublishedRecordZenodoApi,
    _UnpublishedRecordZenodoApi,
    _WRITTEN_BY_EXACTORY_KEYWORD,
    _WRITTEN_BY_EXACTORY_SENTENCE,
    _draft,
    _read_pinned_abstract_bytes,
    _read_request,
    _run_draft_command,
    _write_authorship_record,
    json,
    os,
    prepare_manuscript,
    subprocess,
    sys,
    tempfile,
    time,
)


class TestDeposit(fixtures.TestDeposit):
    pass


class TestDepositPreconditions(fixtures.TestDepositPreconditions):
    def test_deposit_from_a_subdirectory_names_the_directory_that_holds_the_marker(self) -> None:
        # The command reads the title from .exactory/draft.json under the
        # current directory, so a run from a subdirectory finds no marker. The
        # message sends the user to the workspace root instead of to init,
        # which would make a second workspace inside this one.
        os.chdir(self.workspace_dir / "draft")
        stderr_text = self._deposit(["--creator", "Shiroshita, Ryosuke"], expected_exit_code=2)
        self.assertIn(".exactory/draft.json does not exist here.", stderr_text)
        self.assertIn("The deposit runs in the directory that holds it.", stderr_text)
        self.assertEqual(self.fake_api.requests, [])

    def test_deposit_outside_a_workspace_points_at_init(self) -> None:
        outside_dir = tempfile.TemporaryDirectory()
        self.addCleanup(outside_dir.cleanup)
        os.chdir(outside_dir.name)
        stderr_text = self._deposit(["--creator", "Shiroshita, Ryosuke"], expected_exit_code=2)
        self.assertIn("init", stderr_text)

    def test_deposit_without_a_pdf_is_an_error(self) -> None:
        (self.workspace_dir / "draft" / "paper.pdf").unlink()
        stderr_text = self._deposit(["--creator", "Shiroshita, Ryosuke"], expected_exit_code=2)
        self.assertIn("--pdf", stderr_text)


class TestDepositState(fixtures.TestDepositState):
    def test_deposit_records_the_deposition_in_the_workspace(self) -> None:
        self._deposit(["--creator", "Shiroshita, Ryosuke"])
        state = self.read_deposit_state()
        self.assertEqual(state["environment"], "sandbox")
        self.assertEqual(state["deposition_id"], 4242)
        self.assertIn("deposit/4242", state["draft_url"])
        self.assertNotIn("doi", state)

    def test_publish_adds_the_dois_to_the_deposit_state(self) -> None:
        self._deposit(["--publish", "--creator", "Shiroshita, Ryosuke"])
        state = self.read_deposit_state()
        self.assertEqual(state["doi"], "10.5281/zenodo.4242")
        self.assertEqual(state["concept_doi"], "10.5281/zenodo.4241")
        self.assertIn("records/4242", state["record_url"])


class TestManagedDepositAfterALostCreateResponse(fixtures.TestManagedDepositAfterALostCreateResponse):
    def test_the_advice_is_to_run_the_same_command_again(self) -> None:
        self.fake_api = _LostResponseZenodoApi("/deposit/depositions")
        _draft._open_url = self.fake_api
        output = self._deposit(["--publish", "--creator", "Shiroshita, Ryosuke"],
                               expected_exit_code=1)
        self.assertIn("The client cannot read the answer of the Zenodo API. Cause: connection reset by peer."
                      " Then run the command again.", output)
        self.assertNotIn("may have created a draft deposition", output)


class TestManagedDepositAfterALostPublishResponse(fixtures.TestManagedDepositAfterALostPublishResponse):
    def test_a_publish_that_never_landed_is_sent_to_the_same_record_and_finishes(self) -> None:
        self.fake_api = _LostResponseZenodoApi("/actions/publish")
        _draft._open_url = self.fake_api
        self._deposit(["--publish", "--creator", "Shiroshita, Ryosuke"], expected_exit_code=1)
        uploaded_bytes = _read_request(self.fake_api.requests, "PUT",
                                       "/files/bucket-1/paper.pdf").data

        self.fake_api = _UnpublishedRecordZenodoApi(uploaded_bytes)
        _draft._open_url = self.fake_api
        output = self._deposit(["--publish", "--creator", "Shiroshita, Ryosuke"])
        # The record reads back as a draft, so the publish never landed. The
        # same deposition is published, which Zenodo publishes once, so the
        # deposit finishes on the record the interrupted run created.
        self.assertEqual([(request.get_method(), request.full_url) for request in self.fake_api.requests],
                         [("GET", "https://sandbox.zenodo.org/api/deposit/depositions/4242"),
                          ("POST", "https://sandbox.zenodo.org/api/deposit/depositions/4242/actions/publish")])
        self.assertIn('"doi": "10.5281/zenodo.4242"', output)
        intents = Store(self.workspace_dir).snapshot()["records"]["remote_intent"]
        self.assertEqual(len(intents), 1)
        intent = next(iter(intents.values()))
        self.assertEqual(intent["status"], "complete")
        self.assertEqual([entry["name"] for entry in intent["discarded"]], ["publish"])
        receipts = Store(self.workspace_dir).snapshot()["records"]["publication_receipt"]
        self.assertEqual(len(receipts), 1)
        self.assertEqual(next(iter(receipts.values()))["doi"], "10.5281/zenodo.4242")

    def test_the_same_command_reads_the_record_and_sends_no_second_publish(self) -> None:
        self.fake_api = _LostResponseZenodoApi("/actions/publish")
        _draft._open_url = self.fake_api
        interrupted_output = self._deposit(["--publish", "--creator", "Shiroshita, Ryosuke"],
                                           expected_exit_code=1)
        # The managed publish is resumable, so it keeps the plain advice, and
        # the deposition line belongs to the direct path alone.
        self.assertIn("Then run the command again.", interrupted_output)
        self.assertNotIn("is open on Zenodo", interrupted_output)
        uploaded_bytes = _read_request(self.fake_api.requests, "PUT",
                                       "/files/bucket-1/paper.pdf").data

        self.fake_api = _PublishedRecordZenodoApi(uploaded_bytes)
        _draft._open_url = self.fake_api
        output = self._deposit(["--publish", "--creator", "Shiroshita, Ryosuke"])
        self.assertEqual([(request.get_method(), request.full_url) for request in self.fake_api.requests],
                         [("GET", "https://sandbox.zenodo.org/api/deposit/depositions/4242")])
        self.assertIn('"doi": "10.5281/zenodo.4242"', output)
        intents = Store(self.workspace_dir).snapshot()["records"]["remote_intent"]
        self.assertEqual(len(intents), 1)
        self.assertEqual(next(iter(intents.values()))["status"], "complete")
        receipts = Store(self.workspace_dir).snapshot()["records"]["publication_receipt"]
        self.assertEqual(len(receipts), 1)
        self.assertEqual(next(iter(receipts.values()))["doi"], "10.5281/zenodo.4242")


class TestNewVersion(fixtures.TestNewVersion):
    def test_a_lost_new_version_response_finishes_on_the_next_run(self) -> None:
        # https://developers.zenodo.org states that the new-version action has
        # no effect while the draft of the first call is unpublished. The next
        # run sends that same action again, so the deposit finishes on the draft
        # the lost call left, and it creates no second record.
        self.record_prior_deposit()
        self.fake_api = _LostResponseZenodoApi("/actions/newversion")
        _draft._open_url = self.fake_api
        interrupted_output = self._deposit(
            ["--new-version", "--creator", "Shiroshita, Ryosuke"], expected_exit_code=1)
        self.assertIn("Then run the command again.", interrupted_output)

        self.fake_api = _FakeZenodoApi()
        _draft._open_url = self.fake_api
        self._deposit(["--new-version", "--creator", "Shiroshita, Ryosuke"])
        requested = [(request.get_method(), request.full_url)
                     for request in self.fake_api.requests]
        self.assertEqual(
            requested[:2],
            [("POST", "https://sandbox.zenodo.org/api/deposit/depositions"
                      "/4242/actions/newversion"),
             ("GET", "https://sandbox.zenodo.org/api/deposit/depositions/4343")],
        )
        self.assertEqual([url for _, url in requested
                          if url.endswith("/deposit/depositions")], [])
        self.assertEqual(self.read_deposit_state()["deposition_id"], 4343)
        intents = [record for record
                   in Store(self.workspace_dir).snapshot()["records"]["remote_intent"].values()
                   if record["binding"]["new_version"]]
        self.assertEqual(len(intents), 1)
        intent = intents[0]
        self.assertEqual(intent["status"], "complete")
        self.assertEqual([entry["name"] for entry in intent["discarded"]], ["create"])

    def test_new_version_refuses_an_environment_mismatch(self) -> None:
        self.record_prior_deposit("production")
        stderr_text = self._deposit(
            ["--new-version", "--creator", "Shiroshita, Ryosuke"],
            expected_exit_code=1,
        )
        self.assertIn("same environment", stderr_text)
        self.assertEqual(self.fake_api.requests, [])

    def test_new_version_reuses_the_stored_deposition(self) -> None:
        self.record_prior_deposit()
        prior = self.read_deposit_state()
        self._deposit(["--new-version", "--creator", "Shiroshita, Ryosuke"])
        requested = [(request.get_method(), request.full_url)
                     for request in self.fake_api.requests]
        self.assertEqual(
            requested[0],
            ("POST", "https://sandbox.zenodo.org/api/deposit/depositions/4242"
                     "/actions/newversion"),
        )
        self.assertEqual(
            requested[1],
            ("GET", "https://sandbox.zenodo.org/api/deposit/depositions/4343"),
        )
        upload_urls = [url for method, url in requested
                       if method == "PUT" and "/files/" in url]
        self.assertEqual(
            upload_urls,
            ["https://sandbox.zenodo.org/api/files/bucket-2/paper.pdf"],
        )
        self.assertEqual(self.read_deposit_state()["deposition_id"], 4343)
        self.assertEqual(self.read_deposit_state().get("concept_doi"), prior["concept_doi"])
        self.fake_api.requests.clear()

        self._deposit(["--new-version", "--publish", "--creator", "Shiroshita, Ryosuke"])

        requested = [(request.get_method(), request.full_url) for request in self.fake_api.requests]
        self.assertEqual(requested[0], ("GET", "https://sandbox.zenodo.org/api/deposit/depositions/4343"))
        self.assertEqual(sum(url.endswith("/actions/publish") for _, url in requested), 1)
        self.assertFalse(any(url.endswith("/actions/newversion") for _, url in requested))

    def test_new_version_states_the_same_authorship_as_a_first_deposit(self) -> None:
        self.record_prior_deposit()
        _write_authorship_record(self.workspace_dir, _AGENT_WROTE_THE_PAPER_RECORD_TEXT)
        self._deposit(["--new-version", "--creator", "Shiroshita, Ryosuke"])
        metadata_request = _read_request(self.fake_api.requests, "PUT",
                                         "/deposit/depositions/4343")
        metadata = json.loads(metadata_request.data.decode())["metadata"]
        self.assertIn(_WRITTEN_BY_EXACTORY_SENTENCE, metadata["description"])
        self.assertEqual(metadata["keywords"], [_WRITTEN_BY_EXACTORY_KEYWORD])

    def test_new_version_without_a_stored_deposit_is_an_error(self) -> None:
        stderr_text = self._deposit(
            ["--new-version", "--creator", "Shiroshita, Ryosuke"],
            expected_exit_code=1,
        )
        self.assertIn("prior concrete record", stderr_text)


class TestProductionDepositCitationReport(fixtures.TestProductionDepositCitationReport):
    def test_a_changed_bibliography_moves_the_deposit_to_the_direct_path(self) -> None:
        (self.workspace_dir / ".exactory" / "citation-check.json").unlink()
        (self.workspace_dir / "draft" / "references.bib").unlink()
        output = self._deposit(["--creator", "Shiroshita, Ryosuke"])
        self.assertIn("Managed record skipped (", output)
        self.assertEqual(self.fake_api.requests[0].get_method(), "POST")
        self.assertNotIn("publication_receipt", Store(self.workspace_dir).snapshot()["records"])

    def test_a_failing_report_is_printed_and_the_managed_deposit_continues(self) -> None:
        (self.workspace_dir / ".exactory" / "citation-check.json").unlink()
        output = self._deposit(["--production", "--creator", "Shiroshita, Ryosuke"])
        self.assertIn("Citation report: ", output)
        self.assertIn("exactory-check lookup", output)
        self.assertTrue(self.fake_api.requests[0].full_url.startswith("https://zenodo.org/api/"))
        self.assertIn("publication_receipt", Store(self.workspace_dir).snapshot()["records"])

    def test_the_report_reaches_the_user_before_the_first_remote_write(self) -> None:
        (self.workspace_dir / ".exactory" / "citation-check.json").unlink()
        self.fake_api = _FirstRequestRecordingZenodoApi()
        _draft._open_url = self.fake_api
        self._deposit(["--production", "--creator", "Shiroshita, Ryosuke"])
        self.assertIn("Citation report: ", self.fake_api.printed_before_the_first_request)


class TestProductionPublishConfirmation(fixtures.TestProductionPublishConfirmation):
    def test_publishes_with_the_confirm_publish_flag_and_prints_both_dois(self) -> None:
        stdout_text = self._deposit(
            ["--production", "--publish", "--confirm-publish",
             "--creator", "Shiroshita, Ryosuke"]
        )
        publish_urls = [
            request.full_url for request in self.fake_api.requests
            if request.full_url.endswith("/actions/publish")
        ]
        self.assertEqual(len(publish_urls), 1)
        self.assertIn("10.5281/zenodo.4242", stdout_text)  # record DOI
        self.assertIn("10.5281/zenodo.4241", stdout_text)  # concept DOI
        self.assertIn("records/4242", stdout_text)

    def test_refuses_without_the_confirm_publish_flag(self) -> None:
        stderr_text = self._deposit(
            ["--production", "--publish", "--creator", "Shiroshita, Ryosuke"],
            expected_exit_code=1,
        )
        self.assertIn("--confirm-publish", stderr_text)
        self.assertEqual(self.fake_api.requests, [])

    def test_sandbox_publish_needs_no_confirmation_flag(self) -> None:
        self._deposit(["--publish", "--creator", "Shiroshita, Ryosuke"])
        publish_urls = [
            request.full_url for request in self.fake_api.requests
            if request.full_url.endswith("/actions/publish")
        ]
        self.assertEqual(len(publish_urls), 1)
