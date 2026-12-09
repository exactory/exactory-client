"""Focused selections of the original test_draft_problem_attachment tests."""
from __future__ import annotations

import test_draft_problem_attachment as fixtures
from test_draft_problem_attachment import (
    Store,
    _ATTACH_INSTRUCTION_MSG,
    _EARLIER_DOI,
    _FailingRequestZenodoApi,
    _HostileBucketZenodoApi,
    _InterleavingZenodoApi,
    _JOURNAL_PATH_TEXT,
    _LostResponseZenodoApi,
    _NOTHING_SENT_CLOSING_MSG,
    _OTHER_JOURNAL,
    _OTHER_PROBLEM_ID,
    _PROBLEM_DEPOSIT,
    _PROBLEM_ID,
    _PROBLEM_TARGET,
    _PRODUCTION_PUBLISH,
    _PublishWithDoiZenodoApi,
    _PublishedRecordZenodoApi,
    _REMOVAL_RULE_MSG,
    _SandboxZenodoApi,
    _StateAtPublishZenodoApi,
    _UNATTACHED_JOURNAL,
    _UnpublishedRecordZenodoApi,
    _build_pending_refusal,
    _build_settled_removal_rule,
    _count_publishes,
    _draft,
    _interleave_before_the_journal_release,
    _read_journal,
    _read_request,
    _refuse_the_direct_deposit_record_through_the_wait,
    _refuse_the_journal_write,
    _refuse_the_journal_write_when,
    _run_draft_command,
    _run_draft_command_on_split_streams,
    export_workspace,
    json,
    os,
    record_direct_deposit,
    subprocess,
    unittest,
)


class TestDirectDepositForAProblem(fixtures.TestDirectDepositForAProblem):
    def test_a_deposit_for_another_problem_goes_ahead_once_attach_problem_has_finished_the_attachment(self) -> None:
        self.exactory.failing_links = 1
        self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=1)
        self._deposit([*_PRODUCTION_PUBLISH, "--math-problem", _OTHER_PROBLEM_ID], expected_exit_code=1)
        self.assertEqual(_count_publishes(self.fake_api), 1)

        _run_draft_command(["attach-problem"], None, self)
        self._deposit([*_PRODUCTION_PUBLISH, "--math-problem", _OTHER_PROBLEM_ID])

        self.assertEqual(_count_publishes(self.fake_api), 2)
        self.assertEqual([argv[1] for argv, _ in self.exactory.links()], [_PROBLEM_ID, _PROBLEM_ID, _OTHER_PROBLEM_ID])
        journal = _read_journal(self.workspace_dir)
        self.assertEqual((journal["math_problem"]["problem_id"], journal["attached"]), (_OTHER_PROBLEM_ID, True))

    def test_a_deposit_for_another_problem_is_refused_before_any_request_while_the_attachment_waits(self) -> None:
        self.exactory.failing_links = 1
        self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=1)
        journal = self._read_the_waiting_journal()
        deposit_file = self.workspace_dir / ".exactory" / "deposit.json"
        deposit_bytes = deposit_file.read_bytes()
        requests_before, exactory_calls_before = len(self.fake_api.requests), list(self.exactory.calls)

        output = self._deposit([*_PRODUCTION_PUBLISH, "--math-problem", _OTHER_PROBLEM_ID], expected_exit_code=1)

        self.assertIn(_build_pending_refusal("10.5281/zenodo.4242", _PROBLEM_ID, "https://api.test", _OTHER_PROBLEM_ID,
                                             _ATTACH_INSTRUCTION_MSG, _NOTHING_SENT_CLOSING_MSG), output)
        self.assertEqual(len(self.fake_api.requests), requests_before)
        self.assertEqual(self.exactory.calls, exactory_calls_before)
        self.assertEqual(_count_publishes(self.fake_api), 1)
        self.assertEqual(_read_journal(self.workspace_dir), journal)
        self.assertEqual(deposit_file.read_bytes(), deposit_bytes)

    def test_a_deposit_that_overlaps_a_running_one_is_refused_and_one_record_is_published(self) -> None:
        # Two runs that both read no journal each created and published a record. The second
        # run starts while the first creates its deposition, and the workspace lock refuses it.
        self._answer_with(_InterleavingZenodoApi(b"%PDF-1.4 fake paper", "POST", "/deposit/depositions",
                                                 lambda: self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=1)))

        self._deposit(_PROBLEM_DEPOSIT)

        self.assertIn("remote_operation_owned", self.fake_api.interleaved)
        self.assertIn("Another exactory-draft run owns the deposits of this workspace. Wait for that run to end."
                      " Then run this command again.", self.fake_api.interleaved)
        self.assertEqual(self.requested().count(("POST", "https://zenodo.org/api/deposit/depositions")), 1)
        self.assertEqual(_count_publishes(self.fake_api), 1)
        self.assertEqual([argv[0] for argv, _ in self.exactory.calls], ["problem", "link-problem-paper"])
        self.assertTrue(_read_journal(self.workspace_dir)["settled"])

    def test_a_failure_before_the_journal_names_the_draft_and_its_deletion_before_retry(self) -> None:
        # Before the publish request the deposit keeps no journal, so the draft is deleted before a second run.
        self._answer_with(_FailingRequestZenodoApi("PUT", "/files/bucket-1/paper.pdf", lambda request: OSError("reset")))

        _, stderr_text = self._deposit_on_split_streams(_PROBLEM_DEPOSIT, expected_exit_code=1)

        self.assertTrue(stderr_text.endswith(
            "Deposition 4242 of this run stays a draft on Zenodo: https://zenodo.org/api/deposit/4242. A second run"
            " creates another draft. Before you run the command again, delete this draft with the Delete button on its"
            " page.\n"),
            stderr_text)
        self.assertFalse((self.workspace_dir / ".exactory" / "problem-deposit.json").exists())
        self.assertEqual(self.exactory.links(), [])

    def test_a_failure_before_the_journal_of_a_sandbox_deposit_names_no_attachment(self) -> None:
        # A sandbox draft is also deleted before a second run, with no attachment step.
        self._answer_with(_FailingRequestZenodoApi("PUT", "/files/bucket-1/paper.pdf", lambda request: OSError("reset")))

        _, stderr_text = self._deposit_on_split_streams(["--publish", "--creator", "Shiroshita, Ryosuke",
                                                         "--math-problem", _PROBLEM_ID], expected_exit_code=1)

        self.assertTrue(stderr_text.endswith(
            "Deposition 4242 of this run stays a draft on Zenodo: https://sandbox.zenodo.org/api/deposit/4242. A second"
            " run creates another draft. Before you run the command again, delete this draft with the Delete button on"
            " its page.\n"), stderr_text)

    def test_a_journal_that_cannot_be_written_stops_before_the_publish_call(self) -> None:
        with unittest.mock.patch.object(_draft, "json_projection", _refuse_the_journal_write(_draft.json_projection)):
            output = self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=1)
        self.assertNotIn(("POST", "https://zenodo.org/api/deposit/depositions/4242/actions/publish"), self.requested())
        self.assertIn("so it was not published", output)
        self.assertEqual(self.exactory.links(), [])

    def test_a_record_that_waits_for_its_attachment_and_appears_before_the_journal_write_stops_the_run(self) -> None:
        # A writer outside the run leaves a published record for another problem unattached while this
        # run creates its deposition. The run must not replace that journal with its own.
        waiting = dict(_UNATTACHED_JOURNAL, math_problem={"problem_id": _OTHER_PROBLEM_ID, "api_url": "https://api.test"})
        self._replace_the_journal_when("/deposit/depositions", waiting)

        output = self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=1)

        self.assertIn(_build_pending_refusal(_EARLIER_DOI, _OTHER_PROBLEM_ID, "https://api.test", _PROBLEM_ID,
                                             _ATTACH_INSTRUCTION_MSG,
                                             "The journal stays as it is. The recovery record of deposition 4242 could"
                                             " not be written, so it was not published. It stays a draft on Zenodo:"
                                             " https://zenodo.org/api/deposit/4242."), output)
        self.assertEqual(_count_publishes(self.fake_api), 0)
        self.assertEqual(_read_journal(self.workspace_dir), waiting)
        self.assertEqual(self.exactory.links(), [])

    def test_a_refused_store_record_and_a_lost_publish_survive_a_projection_export(self) -> None:
        store = Store(self.workspace_dir)
        earlier = {"environment": "production", "deposition_id": 4000, "draft_url": "https://zenodo.org/deposit/4000",
                   "doi": "10.5281/zenodo.4000", "concept_doi": "10.5281/zenodo.3999",
                   "record_url": "https://zenodo.org/records/4000"}
        record_direct_deposit(store, earlier, expected_revision=store.revision, request_id="direct-deposit-earlier")
        with _refuse_the_direct_deposit_record_through_the_wait():
            uploaded = self._lose_the_publish_response()
        # An export rewrites the deposit file from the store's earlier record. It never writes the journal.
        export_workspace(Store(self.workspace_dir))
        self.assertEqual(self.read_deposit_state()["deposition_id"], 4000)
        self._answer_with(_PublishedRecordZenodoApi(uploaded))

        self._deposit(_PROBLEM_DEPOSIT)

        self.assertEqual(self.requested(), [("GET", "https://zenodo.org/api/deposit/depositions/4242")])
        self.assertEqual(self.read_deposit_state()["doi"], "10.5281/zenodo.4242")
        self.assertEqual(len(self.exactory.links()), 1)

    def test_a_rerun_after_a_lost_publish_reads_the_deposition_back_and_creates_nothing(self) -> None:
        uploaded = self._lose_the_publish_response()
        self._answer_with(_PublishedRecordZenodoApi(uploaded))

        output = self._deposit(_PROBLEM_DEPOSIT)

        self.assertEqual(self.requested(), [("GET", "https://zenodo.org/api/deposit/depositions/4242")])
        self.assertEqual(self.read_deposit_state()["doi"], "10.5281/zenodo.4242")
        self.assertEqual(len(self.exactory.links()), 1)
        # A direct deposit creates a record on every run, so the same command publishes another one.
        self.assertIn(f"It deposited nothing new. {self._NEXT_DEPOSIT_ADVICE_MSG}", output)

    def test_a_rerun_publishes_the_same_deposition_when_it_reads_back_unpublished(self) -> None:
        uploaded = self._lose_the_publish_response()
        self._answer_with(_UnpublishedRecordZenodoApi(uploaded))

        self._deposit(_PROBLEM_DEPOSIT)

        self.assertEqual(self.requested(), [("GET", "https://zenodo.org/api/deposit/depositions/4242"),
                                            ("POST", "https://zenodo.org/api/deposit/depositions/4242/actions/publish")])
        self.assertEqual(self.read_deposit_state()["doi"], "10.5281/zenodo.4242")
        self.assertEqual(len(self.exactory.links()), 1)

    def test_a_rerun_whose_attachment_fails_again_keeps_the_journal_and_publishes_nothing_new(self) -> None:
        self.exactory.failing_links = 2
        self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=1)
        journal = self._read_the_waiting_journal()
        requests_before_the_rerun = len(self.fake_api.requests)
        self._change_the_draft()

        output = self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=1)

        # The failure of a retry says that the record belongs to the earlier deposit and that this run published nothing.
        self.assertIn(f"Record {journal['doi']} belongs to the earlier deposit for this problem. This run published"
                      f" nothing. Attaching it to problem {_PROBLEM_ID} failed:", output)
        self.assertIn("Then run exactory-draft attach-problem. It attaches the recorded record and publishes nothing."
                      f" {_build_settled_removal_rule(journal['doi'])}", output)
        self.assertNotIn("is attached now", output)
        self.assertEqual(len(self.fake_api.requests), requests_before_the_rerun)
        self.assertEqual(_count_publishes(self.fake_api), 1)
        self.assertEqual(_read_journal(self.workspace_dir), journal)
        self.assertEqual(len(self.exactory.links()), 2)

    def test_a_rerun_with_a_changed_draft_for_the_same_problem_attaches_the_recorded_record_and_publishes_nothing_new(self) -> None:
        self.exactory.failing_links = 1
        self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=1)
        journal = self._read_the_waiting_journal()
        requests_before_the_rerun = len(self.fake_api.requests)
        # Without the journal, the changed draft starts another operation, which publishes a second record.
        self._change_the_draft()

        output = self._deposit(_PROBLEM_DEPOSIT)

        self._assert_the_rerun_only_attached(output, journal, requests_before_the_rerun)

    def test_a_settled_mark_leaves_the_journal_of_another_operation_as_it_is(self) -> None:
        self._replace_the_journal_when("/actions/publish")

        output = self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=1)

        self.assertIn(f"records operation {_OTHER_JOURNAL['operation_id']}", output)
        self.assertIn("Run exactory-draft attach-problem", output)
        # The file records another operation, so the note on this run's journal stays silent.
        self.assertNotIn("stays as the recovery record of this deposit", output)
        self.assertEqual(_count_publishes(self.fake_api), 1)
        self.assertEqual(_read_journal(self.workspace_dir), _OTHER_JOURNAL)

    def test_an_identical_rerun_attaches_the_recorded_record_and_publishes_nothing_new(self) -> None:
        self.exactory.failing_links = 1
        failed_run_output = self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=1)
        # The failed run says how to finish, and when removing the journal is safe.
        self.assertIn(f"Record 10.5281/zenodo.4242 is published. Attaching it to problem {_PROBLEM_ID} failed:",
                      failed_run_output)
        self.assertIn("Then run exactory-draft attach-problem. It attaches the recorded record and publishes nothing."
                      f" {_build_settled_removal_rule('10.5281/zenodo.4242')}", failed_run_output)
        journal = self._read_the_waiting_journal()
        requests_before_the_rerun = len(self.fake_api.requests)

        output = self._deposit(_PROBLEM_DEPOSIT)

        self._assert_the_rerun_only_attached(output, journal, requests_before_the_rerun)

    def test_an_interruption_right_after_the_settled_mark_leaves_a_record_that_the_next_run_attaches(self) -> None:
        recorder = self.exactory

        def interrupt_the_attachment(argv: list[str], api_url: str) -> subprocess.CompletedProcess:
            if argv[0] != "link-problem-paper":
                return recorder(argv, api_url)
            recorder.calls.append((list(argv), api_url))
            raise KeyboardInterrupt

        _draft._call_exactory = interrupt_the_attachment
        with self.assertRaises(KeyboardInterrupt):
            self._deposit(_PROBLEM_DEPOSIT)
        _draft._call_exactory = recorder
        journal = self._read_the_waiting_journal()
        requests_before_the_rerun = len(self.fake_api.requests)

        output = self._deposit(_PROBLEM_DEPOSIT)

        self._assert_the_rerun_only_attached(output, journal, requests_before_the_rerun)

    def test_attach_problem_leaves_an_unpublished_deposition_unpublished(self) -> None:
        uploaded = self._lose_the_publish_response()
        self._answer_with(_UnpublishedRecordZenodoApi(uploaded))

        output = _run_draft_command(["attach-problem"], 1, self)

        self.assertEqual(self.requested(), [("GET", "https://zenodo.org/api/deposit/depositions/4242")])
        self.assertIn("Deposition 4242 is not published. Run exactory-draft deposit to publish it. That command"
                      " publishes this deposition and creates no other.", output)
        self.assertEqual(self.exactory.links(), [])

    def test_attach_problem_outside_the_workspace_root_is_refused_and_leaves_no_lock_there(self) -> None:
        os.chdir(self.workspace_dir / "draft")

        output = _run_draft_command(["attach-problem"], 2, self)

        self.assertIn(".exactory/draft.json does not exist here.", output)
        self.assertFalse((self.workspace_dir / "draft" / "research").exists())

    def test_attach_problem_reads_a_lost_publish_back_and_never_publishes(self) -> None:
        uploaded = self._lose_the_publish_response()
        self._answer_with(_PublishedRecordZenodoApi(uploaded))

        _run_draft_command(["attach-problem"], None, self)

        self.assertEqual(self.requested(), [("GET", "https://zenodo.org/api/deposit/depositions/4242")])
        self.assertEqual(self.read_deposit_state()["doi"], "10.5281/zenodo.4242")
        self.assertEqual(len(self.exactory.links()), 1)

    def test_attach_problem_retries_a_failed_attachment_without_zenodo_and_without_a_token(self) -> None:
        self.exactory.failing_links = 1
        output = self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=1)
        # The failed run names attach-problem, and says when removing the journal is safe.
        self.assertIn("Resolve that cause. Then run exactory-draft attach-problem. It attaches the recorded record"
                      f" and publishes nothing. {_build_settled_removal_rule('10.5281/zenodo.4242')}", output)
        self.assertNotIn("the same deposit command", output)
        journal = _read_journal(self.workspace_dir)
        self.assertEqual((journal["settled"], journal["attached"], journal["doi"]),
                         (True, False, "10.5281/zenodo.4242"))
        sent = len(self.fake_api.requests)
        del os.environ["ZENODO_TOKEN"], os.environ["ZENODO_SANDBOX_TOKEN"]

        _run_draft_command(["attach-problem"], None, self)

        self.assertEqual(len(self.fake_api.requests), sent)
        self.assertEqual([url for _, url in self.exactory.links()], ["https://api.test", "https://api.test"])
        self.assertTrue(_read_journal(self.workspace_dir)["attached"])

    def test_attach_problem_that_overlaps_a_running_deposit_is_refused(self) -> None:
        # attach-problem starts while the publish request is out and the journal is unsettled.
        # The lock refuses it, so the deposit alone records and attaches the record.
        self._answer_with(_InterleavingZenodoApi(b"%PDF-1.4 fake paper", "POST", "/actions/publish",
                                                 lambda: _run_draft_command(["attach-problem"], 1, self)))

        self._deposit(_PROBLEM_DEPOSIT)

        self.assertIn("remote_operation_owned", self.fake_api.interleaved)
        self.assertNotIn(("GET", "https://zenodo.org/api/deposit/depositions/4242"), self.requested())
        self.assertEqual(len(self.exactory.links()), 1)
        self.assertTrue(_read_journal(self.workspace_dir)["settled"])

    def test_the_journal_and_the_deposit_record_are_kept_before_the_publish_call(self) -> None:
        exactory_dir = self.workspace_dir / ".exactory"
        self._answer_with(_StateAtPublishZenodoApi([exactory_dir / "problem-deposit.json", exactory_dir / "deposit.json"]))

        self._deposit(_PROBLEM_DEPOSIT)

        journal = self.fake_api.files_at_publish["problem-deposit.json"]
        self.assertRegex(journal.pop("operation_id"), r"^[0-9a-f]{32}$")
        self.assertEqual(journal, {"path": "direct", "environment": "production", "base_url": "https://zenodo.org/api",
                                   "deposition_id": 4242, "draft_url": "https://zenodo.org/api/deposit/4242",
                                   "math_problem": _PROBLEM_TARGET, "settled": False, "attached": False})
        self.assertEqual(self.fake_api.files_at_publish["deposit.json"]["deposition_id"], 4242)
        self.assertNotIn("doi", self.fake_api.files_at_publish["deposit.json"])
        self.assertEqual(self.read_deposit_state()["doi"], "10.5281/zenodo.4242")
        # Recorded and attached: the journal is settled with the DOI, and nothing is left to do.
        final_journal = _read_journal(self.workspace_dir)
        self.assertEqual((final_journal["settled"], final_journal["attached"], final_journal["doi"]),
                         (True, True, "10.5281/zenodo.4242"))
        self.assertEqual(len(self.exactory.links()), 1)

    def test_the_journal_of_another_operation_stops_the_run_before_its_publish_call(self) -> None:
        self._replace_the_journal_when("/deposit/depositions")

        output = self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=1)

        self.assertIn(f"records operation {_OTHER_JOURNAL['operation_id']}", output)
        self.assertIn("so it was not published", output)
        # That journal is unsettled, so the message says when removing it is safe.
        self.assertIn(f"{_REMOVAL_RULE_MSG} deposition 4000 (https://zenodo.org/api/deposit/4000) is not published,"
                      " or decide not to publish it. The command never removes it.", output)
        self.assertEqual(_count_publishes(self.fake_api), 0)
        self.assertEqual(_read_journal(self.workspace_dir), _OTHER_JOURNAL)

    def test_the_next_run_deposits_normally_once_the_attachment_is_done(self) -> None:
        self.exactory.failing_links = 1
        self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=1)
        self._deposit(_PROBLEM_DEPOSIT)
        self.assertTrue(_read_journal(self.workspace_dir)["attached"])
        self.assertEqual(_count_publishes(self.fake_api), 1)

        output = self._deposit(_PROBLEM_DEPOSIT)

        # The journal is attached, so this run is a new deposit: it creates, publishes, and attaches another record.
        self.assertNotIn("is attached now", output)
        self.assertEqual(self.requested().count(("POST", "https://zenodo.org/api/deposit/depositions")), 2)
        self.assertEqual(_count_publishes(self.fake_api), 2)
        self.assertEqual(len(self.exactory.links()), 3)
        journal = _read_journal(self.workspace_dir)
        self.assertEqual((journal["settled"], journal["attached"]), (True, True))

    def test_the_rerun_prints_the_attached_record_as_json_on_stdout(self) -> None:
        self.exactory.failing_links = 1
        self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=1)
        journal = self._read_the_waiting_journal()

        stdout_text, stderr_text = _run_draft_command_on_split_streams(
            ["deposit", "--abstract-file", "draft/abstract.txt", *_PROBLEM_DEPOSIT], None, self)

        # A caller that reads only stdout gets the record, as it does from a settle.
        self.assertEqual(json.loads(stdout_text), dict(journal, attached=True))
        self.assertIn("is attached now. This run published nothing new.", stderr_text)
        self.assertNotIn("is attached now", stdout_text)


class TestManagedDepositForAProblem(fixtures.TestManagedDepositForAProblem):
    def test_a_deposit_for_another_problem_is_refused_before_any_request_while_the_attachment_waits(self) -> None:
        self.exactory.failing_links = 1
        self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=1)
        journal = self._read_the_waiting_journal()
        deposit_file = self.workspace_dir / ".exactory" / "deposit.json"
        deposit_bytes = deposit_file.read_bytes()
        requests_before, exactory_calls_before = len(self.fake_api.requests), list(self.exactory.calls)

        output = self._deposit([*_PRODUCTION_PUBLISH, "--math-problem", _OTHER_PROBLEM_ID], expected_exit_code=1)

        self.assertIn(_build_pending_refusal("10.5281/zenodo.4242", _PROBLEM_ID, "https://api.test", _OTHER_PROBLEM_ID,
                                             _ATTACH_INSTRUCTION_MSG, _NOTHING_SENT_CLOSING_MSG), output)
        self.assertEqual(len(self.fake_api.requests), requests_before)
        self.assertEqual(self.exactory.calls, exactory_calls_before)
        self.assertEqual(_count_publishes(self.fake_api), 1)
        self.assertEqual(_read_journal(self.workspace_dir), journal)
        self.assertEqual(deposit_file.read_bytes(), deposit_bytes)

    def test_a_file_bucket_on_another_host_gets_neither_the_paper_nor_the_token(self) -> None:
        self.fake_api = _HostileBucketZenodoApi()
        _draft._open_url = self.fake_api

        output = self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=1)

        self.assertIn("The address https://evil.test/api/files/bucket-1/paper.pdf is not under https://zenodo.org/api,"
                      " the Zenodo API of the production environment. The command sent nothing to it, and the token"
                      " stayed here.", output)
        self.assertEqual(self._requested(), [("POST", "https://zenodo.org/api/deposit/depositions")])
        self.assertNotIn("production-token", output)
        self.assertIn(f"{_JOURNAL_PATH_TEXT} stays as the recovery record of this deposit.", output)
        self.assertFalse(_read_journal(self.workspace_dir)["settled"])

    def test_a_journal_that_cannot_be_written_stops_before_any_zenodo_request(self) -> None:
        with unittest.mock.patch.object(_draft, "json_projection", _refuse_the_journal_write(_draft.json_projection)):
            output = self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=1)
        self.assertEqual(self.fake_api.requests, [])
        self.assertIn("nothing was sent to Zenodo", output)

    def test_a_lost_publish_response_is_read_back_by_the_same_command_and_then_attached(self) -> None:
        uploaded = self._lose_the_publish_response()
        self.assertEqual(self.exactory.links(), [])
        self._answer_with_the_published_record(uploaded)

        output = self._deposit(_PROBLEM_DEPOSIT)

        self.assertEqual(self._requested(), [("GET", "https://zenodo.org/api/deposit/depositions/4242")])
        self.assertEqual(len(self.exactory.links()), 1)
        # The advice says what makes another record, because the same command resumes the completed deposit.
        self.assertIn(f"It deposited nothing new. {self._NEXT_DEPOSIT_ADVICE_MSG}", output)
        self.assertNotIn("to start a new deposit", output)
        requests_before_the_next_run = len(self.fake_api.requests)

        self._deposit(_PROBLEM_DEPOSIT)

        self.assertEqual(len(self.fake_api.requests), requests_before_the_next_run)
        self.assertEqual(_count_publishes(self.fake_api), 0)

    def test_a_problem_id_that_is_not_an_id_is_refused_before_any_request(self) -> None:
        self._deposit([*_PRODUCTION_PUBLISH, "--math-problem", "not-an-id"], expected_exit_code=2)
        self.assertEqual(self.fake_api.requests, [])
        self.assertEqual(self.exactory.calls, [])

    def test_a_production_publish_names_the_problem_journals_it_and_attaches(self) -> None:
        self._deposit(_PROBLEM_DEPOSIT)

        metadata = json.loads(_read_request(self.fake_api.requests, "PUT", "/deposit/depositions/4242").data)["metadata"]
        self.assertEqual(metadata["related_identifiers"],
                         [{"identifier": f"https://api.test/math/{_PROBLEM_ID}", "relation": "references"}])
        intent_id = next(iter(Store(self.workspace_dir).snapshot()["records"]["remote_intent"]))
        self.assertEqual(_read_journal(self.workspace_dir),
                         {"operation_id": intent_id, "path": "managed", "environment": "production",
                          "base_url": "https://zenodo.org/api", "math_problem": _PROBLEM_TARGET,
                          "settled": True, "attached": True, "doi": "10.5281/zenodo.4242"})
        self.assertEqual(self.exactory.links(),
                         [(["link-problem-paper", _PROBLEM_ID, "--identifier", "10.5281/zenodo.4242"], "https://api.test")])

    def test_a_reconcile_during_the_release_of_an_unclaimed_journal_is_refused_and_one_record_is_published(self) -> None:
        intent_id = self._stop_before_the_publish_claim()
        # attach-problem never publishes, so it leaves the unclaimed deposit as it is and names the command to run.
        # The note that follows says what that run does: the intent never published, so it releases the journal.
        stopped_output = _run_draft_command(["attach-problem"], 1, self)
        self.assertIn("The recorded deposit never sent its publish request, so there is no record to attach."
                      " Run exactory-draft deposit to deposit the paper.", stopped_output)
        self.assertIn(f"{_JOURNAL_PATH_TEXT} stays as the recovery record of this deposit. The next deposit run"
                      " releases it and deposits as usual.", stopped_output)
        self.assertNotIn("to finish it", stopped_output)
        self.assertNotIn("reads the deposition back", stopped_output)
        self.assertFalse(_read_journal(self.workspace_dir)["settled"])
        self.assertEqual(self.fake_api.requests, [])
        # A release that cannot be written leaves the journal as it is, and the message says so.
        refuse = _refuse_the_journal_write_when(_draft.json_projection, lambda value: value["settled"])
        with unittest.mock.patch.object(_draft, "json_projection", refuse):
            refused_output = self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=1)
        self.assertIn("The recovery record could not be released. Nothing was deposited.", refused_output)
        self.assertIn(f"{_JOURNAL_PATH_TEXT} stays as the recovery record of this deposit. The next deposit run"
                      " releases it and deposits as usual.", refused_output)
        self.assertFalse(_read_journal(self.workspace_dir)["settled"])
        self.assertEqual(self.fake_api.requests, [])
        # Another problem makes another deposit, so the released run selects another operation. A
        # reconcile that published the recorded intent while this run released its journal left two
        # published records.
        reconcile_outputs, journal_writes = [], []

        def spy_on_the_journal_writes(write_projection):
            def write(root, relative, value):
                if relative == str(_draft._PROBLEM_DEPOSIT_JOURNAL_PATH):
                    journal_writes.append(dict(value))
                return write_projection(root, relative, value)
            return write
        with unittest.mock.patch.object(_draft, "json_projection", _interleave_before_the_journal_release(
                spy_on_the_journal_writes(_draft.json_projection),
                lambda: reconcile_outputs.append(_run_draft_command(["reconcile", intent_id], 1, self)))):
            self._deposit([*_PRODUCTION_PUBLISH, "--math-problem", _OTHER_PROBLEM_ID])

        # The release marks the unclaimed operation settled with no DOI: it never published a record.
        self.assertEqual(journal_writes[0], {"operation_id": intent_id, "path": "managed", "environment": "production",
                                             "base_url": "https://zenodo.org/api", "math_problem": _PROBLEM_TARGET,
                                             "settled": True, "attached": False})
        self.assertIn("remote_operation_owned", reconcile_outputs[0])
        self.assertEqual(_count_publishes(self.fake_api), 1)
        records = Store(self.workspace_dir).snapshot()["records"]
        self.assertNotEqual(records["remote_intent"][intent_id]["status"], "complete")
        self.assertNotIn(intent_id, records["publication_receipt"])
        self.assertEqual(self.exactory.links(), [(["link-problem-paper", _OTHER_PROBLEM_ID, "--identifier",
                                                   "10.5281/zenodo.4242"], "https://api.test")])

    def test_a_reconcile_error_on_the_intent_of_the_journal_carries_the_note_and_the_removal_rule(self) -> None:
        intent_id = self._stop_before_the_publish_claim()
        # The draft changes, so the manuscript check of the intent stops the reconcile.
        (self.workspace_dir / "draft" / "references.bib").unlink()

        output = _run_draft_command(["reconcile", intent_id], 1, self)

        self.assertIn("readiness_required", output)
        # The intent never sent its publish request, so the next deposit run releases the journal.
        self.assertIn(f"{_JOURNAL_PATH_TEXT} stays as the recovery record of this deposit. The next deposit run"
                      " releases it and deposits as usual.", output)
        self.assertIn(f"{_REMOVAL_RULE_MSG} the deposition whose notes read", output)
        self.assertIn(f"Exactory publication intent {intent_id}", output)
        self.assertFalse(_read_journal(self.workspace_dir)["settled"])
        self.assertEqual(_count_publishes(self.fake_api), 0)

    def test_a_record_of_another_environment_is_neither_settled_nor_attached(self) -> None:
        # Zenodo issues the test DOIs of the sandbox with the prefix 10.5072 (https://developers.zenodo.org).
        self.fake_api = _PublishWithDoiZenodoApi("10.5072/zenodo.4242")
        _draft._open_url = self.fake_api

        output = self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=1)

        # The receipt proves the publication, so the refusal gives the way out for a published record.
        self.assertIn(f"{_JOURNAL_PATH_TEXT} is not a journal this command can trust: the DOI 10.5072/zenodo.4242 does"
                      " not start with 10.5281/, the DOI prefix of the production environment. Nothing was attached."
                      f" {_build_settled_removal_rule('10.5072/zenodo.4242')}", output)
        self.assertNotIn("stays as the recovery record", output)
        self.assertEqual(self.exactory.links(), [])
        self.assertFalse(_read_journal(self.workspace_dir)["settled"])

    def test_a_removed_link_after_managed_publication_does_not_claim_nothing_was_published(self) -> None:
        self._find_the_deposition_unpublished_with_attach_problem(self._lose_the_publish_response())
        self.exactory.has_removed_links = True
        output = self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=3)
        self.assertNotIn("This run published nothing", output)
        self.assertIn("The record stays published as 10.5281/zenodo.4242.", output)
        self.assertEqual(self._requested(), [("POST", "https://zenodo.org/api/deposit/depositions/4242/actions/publish")])
        journal = _read_journal(self.workspace_dir)
        self.assertEqual((journal["settled"], journal["attached"]), (True, False))

    def test_a_removed_link_after_managed_read_back_names_the_earlier_deposit(self) -> None:
        self._answer_with_the_published_record(self._lose_the_publish_response())
        self.exactory.has_removed_links = True
        output = self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=3)
        self.assertIn("belongs to the earlier deposit for this problem. This run published nothing.", output)
        self.assertIn(f"A moderator removed the link of record 10.5281/zenodo.4242 from problem {_PROBLEM_ID}.", output)
        self.assertIn(_build_settled_removal_rule("10.5281/zenodo.4242"), output)
        self.assertEqual(self._requested(), [("GET", "https://zenodo.org/api/deposit/depositions/4242")])
        journal = _read_journal(self.workspace_dir)
        self.assertEqual((journal["settled"], journal["attached"]), (True, False))

    def test_a_removed_link_on_a_completed_managed_deposit_names_the_earlier_publication(self) -> None:
        self._deposit(_PROBLEM_DEPOSIT)
        requests_before = len(self.fake_api.requests)
        self.exactory.has_removed_links = True

        output = self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=3)

        self.assertIn("belongs to the earlier deposit for this problem. This run published nothing.", output)
        self.assertIn(f"A moderator removed the link of record 10.5281/zenodo.4242 from problem {_PROBLEM_ID}.", output)
        self.assertIn(_build_settled_removal_rule("10.5281/zenodo.4242"), output)
        self.assertEqual(len(self.fake_api.requests), requests_before)
        self.assertEqual(_count_publishes(self.fake_api), 1)
        journal = _read_journal(self.workspace_dir)
        self.assertEqual((journal["settled"], journal["attached"]), (True, False))

    def test_a_rerun_publishes_the_deposition_attach_problem_found_unpublished(self) -> None:
        intent_id = self._find_the_deposition_unpublished_with_attach_problem(self._lose_the_publish_response())

        output = self._deposit(_PROBLEM_DEPOSIT)

        self.assertEqual(self._requested(), [("POST", "https://zenodo.org/api/deposit/depositions/4242/actions/publish")])
        # The run completes the operation that the earlier run approved with its own flags.
        self.assertIn("completed the earlier deposit for problem", output)
        self.assertIn("which the earlier run started with its own approval", output)
        self.assertIn("deposited nothing new", output)
        self.assertEqual([argv[0] for argv, _ in self.exactory.calls], ["problem", "link-problem-paper"])
        self.assertEqual(list(Store(self.workspace_dir).snapshot()["records"]["publication_receipt"]), [intent_id])
        journal = _read_journal(self.workspace_dir)
        self.assertEqual((journal["settled"], journal["attached"], journal["doi"]), (True, True, "10.5281/zenodo.4242"))

    def test_a_rerun_settles_the_recorded_intent_whatever_the_draft_says(self) -> None:
        uploaded = self._lose_the_publish_response()
        # The draft changes. Without the journal, the changed draft sends the rerun down the direct
        # path, which creates and publishes a second record.
        (self.workspace_dir / "draft" / "references.bib").unlink()
        self._answer_with_the_published_record(uploaded)

        self._deposit(_PROBLEM_DEPOSIT)

        self.assertEqual(self._requested(), [("GET", "https://zenodo.org/api/deposit/depositions/4242")])
        self.assertEqual([argv[0] for argv, _ in self.exactory.calls], ["problem", "link-problem-paper"])
        self.assertEqual([url for _, url in self.exactory.links()], ["https://api.test"])
        receipts = Store(self.workspace_dir).snapshot()["records"]["publication_receipt"]
        self.assertEqual([receipt["doi"] for receipt in receipts.values()], ["10.5281/zenodo.4242"])

    def test_a_rerun_whose_attachment_fails_again_keeps_the_journal_and_publishes_nothing_new(self) -> None:
        self.exactory.failing_links = 2
        self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=1)
        journal = self._read_the_waiting_journal()
        requests_before_the_rerun = len(self.fake_api.requests)
        self._change_the_draft()

        output = self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=1)

        # The failure of a retry says that the record belongs to the earlier deposit and that this run published nothing.
        self.assertIn(f"Record {journal['doi']} belongs to the earlier deposit for this problem. This run published"
                      f" nothing. Attaching it to problem {_PROBLEM_ID} failed:", output)
        self.assertIn("Then run exactory-draft attach-problem. It attaches the recorded record and publishes nothing."
                      f" {_build_settled_removal_rule(journal['doi'])}", output)
        self.assertNotIn("is attached now", output)
        self.assertEqual(len(self.fake_api.requests), requests_before_the_rerun)
        self.assertEqual(_count_publishes(self.fake_api), 1)
        self.assertEqual(_read_journal(self.workspace_dir), journal)
        self.assertEqual(len(self.exactory.links()), 2)

    def test_a_rerun_with_a_changed_draft_for_the_same_problem_attaches_the_recorded_record_and_publishes_nothing_new(self) -> None:
        self.exactory.failing_links = 1
        self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=1)
        journal = self._read_the_waiting_journal()
        requests_before_the_rerun = len(self.fake_api.requests)
        # Without the journal, the changed draft starts another operation, which publishes a second record.
        self._change_the_draft()

        output = self._deposit(_PROBLEM_DEPOSIT)

        self._assert_the_rerun_only_attached(output, journal, requests_before_the_rerun)

    def test_a_sandbox_publish_names_the_problem_and_attaches_nothing(self) -> None:
        # The sandbox issues test DOIs with the prefix 10.5072 (https://developers.zenodo.org).
        self.fake_api = _SandboxZenodoApi()
        _draft._open_url = self.fake_api
        output = self._deposit(["--publish", "--creator", "Shiroshita, Ryosuke", "--math-problem", _PROBLEM_ID])
        metadata = json.loads(_read_request(self.fake_api.requests, "PUT", "/deposit/depositions/4242").data)["metadata"]
        self.assertEqual(metadata["related_identifiers"][0]["relation"], "references")
        self.assertEqual(self.exactory.links(), [])
        self.assertIn("Only a published production record is attached to a problem. This sandbox record stays"
                      " unattached.", output)
        journal = _read_journal(self.workspace_dir)
        self.assertEqual((journal["settled"], journal["attached"], journal["doi"]), (True, False, "10.5072/zenodo.4242"))

    def test_after_the_retry_a_new_version_publishes_another_record(self) -> None:
        self.exactory.failing_links = 1
        self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=1)
        self._deposit(_PROBLEM_DEPOSIT)

        self._deposit([*_PROBLEM_DEPOSIT, "--new-version"])

        self.assertIn(("POST", "https://zenodo.org/api/deposit/depositions/4242/actions/newversion"), self._requested())
        self.assertEqual(_count_publishes(self.fake_api), 2)
        journal = _read_journal(self.workspace_dir)
        self.assertEqual((journal["settled"], journal["attached"], journal["doi"]), (True, True, "10.5281/zenodo.4343"))
        self.assertEqual(len(self.exactory.links()), 3)

    def test_after_the_retry_the_same_manuscript_resumes_the_same_completed_deposit(self) -> None:
        self.exactory.failing_links = 1
        self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=1)
        self._deposit(_PROBLEM_DEPOSIT)
        requests_before = len(self.fake_api.requests)

        self._deposit(_PROBLEM_DEPOSIT)

        # The advice says so: the same manuscript finds its completed intent, and Zenodo gets nothing.
        self.assertEqual(len(self.fake_api.requests), requests_before)
        self.assertEqual(_count_publishes(self.fake_api), 1)
        journal = _read_journal(self.workspace_dir)
        self.assertEqual((journal["settled"], journal["attached"], journal["doi"]), (True, True, "10.5281/zenodo.4242"))

    def test_an_attachment_failure_leaves_a_settled_journal_that_attach_problem_retries_alone(self) -> None:
        self.exactory.failing_links = 1
        output = self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=1)
        self.assertIn("is published", output)
        self.assertIn("run exactory-draft attach-problem", output)
        self.assertIn(_build_settled_removal_rule("10.5281/zenodo.4242"), output)
        # The publication is certain and recorded, so only the attachment is open.
        journal = _read_journal(self.workspace_dir)
        self.assertEqual((journal["settled"], journal["attached"], journal["doi"]),
                         (True, False, "10.5281/zenodo.4242"))
        sent = len(self.fake_api.requests)

        # Another environment does not move the attachment: the recorded origin must be the origin of
        # the run, so the command stops before it sends anything, and the journal stays.
        os.environ["EXACTORY_API_URL"] = "https://elsewhere.test"
        del os.environ["ZENODO_TOKEN"], os.environ["ZENODO_SANDBOX_TOKEN"]
        stopped_output = _run_draft_command(["attach-problem"], 1, self)
        self.assertIn("names the exactory origin https://api.test. This run uses the exactory origin"
                      " https://elsewhere.test.", stopped_output)
        # The advice for a record that is published: attach it from its own origin, or give the attachment up.
        self.assertIn("If https://api.test is your own exactory origin, run exactory-draft attach-problem with"
                      f" EXACTORY_API_URL set to https://api.test. {_build_settled_removal_rule('10.5281/zenodo.4242')}",
                      stopped_output)
        self.assertEqual(len(self.exactory.links()), 1)
        self.assertFalse(_read_journal(self.workspace_dir)["attached"])

        # On the recorded origin, the journal holds the record, so the retry reads no Zenodo token and
        # sends no Zenodo request.
        os.environ["EXACTORY_API_URL"] = "https://api.test"
        _run_draft_command(["attach-problem"], None, self)

        self.assertEqual(len(self.fake_api.requests), sent)
        self.assertEqual([url for _, url in self.exactory.links()], ["https://api.test", "https://api.test"])
        self.assertTrue(_read_journal(self.workspace_dir)["attached"])

    def test_an_identical_rerun_attaches_the_recorded_record_and_publishes_nothing_new(self) -> None:
        self.exactory.failing_links = 1
        failed_run_output = self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=1)
        # The failed run says how to finish, and when removing the journal is safe.
        self.assertIn(f"Record 10.5281/zenodo.4242 is published. Attaching it to problem {_PROBLEM_ID} failed:",
                      failed_run_output)
        self.assertIn("Then run exactory-draft attach-problem. It attaches the recorded record and publishes nothing."
                      f" {_build_settled_removal_rule('10.5281/zenodo.4242')}", failed_run_output)
        journal = self._read_the_waiting_journal()
        requests_before_the_rerun = len(self.fake_api.requests)

        output = self._deposit(_PROBLEM_DEPOSIT)

        self._assert_the_rerun_only_attached(output, journal, requests_before_the_rerun)

    def test_an_interruption_right_after_the_settled_mark_leaves_a_record_that_the_next_run_attaches(self) -> None:
        recorder = self.exactory

        def interrupt_the_attachment(argv: list[str], api_url: str) -> subprocess.CompletedProcess:
            if argv[0] != "link-problem-paper":
                return recorder(argv, api_url)
            recorder.calls.append((list(argv), api_url))
            raise KeyboardInterrupt

        _draft._call_exactory = interrupt_the_attachment
        with self.assertRaises(KeyboardInterrupt):
            self._deposit(_PROBLEM_DEPOSIT)
        _draft._call_exactory = recorder
        journal = self._read_the_waiting_journal()
        requests_before_the_rerun = len(self.fake_api.requests)

        output = self._deposit(_PROBLEM_DEPOSIT)

        self._assert_the_rerun_only_attached(output, journal, requests_before_the_rerun)

    def test_attach_problem_settles_a_lost_publish_without_a_deposit_projection(self) -> None:
        uploaded = self._lose_the_publish_response()
        # The managed path writes the deposit projection only when its intent completes.
        self.assertFalse((self.workspace_dir / ".exactory" / "deposit.json").exists())
        self._answer_with_the_published_record(uploaded)

        _run_draft_command(["attach-problem"], None, self)

        self.assertEqual(self._requested(), [("GET", "https://zenodo.org/api/deposit/depositions/4242")])
        self.assertEqual(len(self.exactory.links()), 1)
        deposit_state = json.loads((self.workspace_dir / ".exactory" / "deposit.json").read_text(encoding="utf-8"))
        self.assertEqual(deposit_state["doi"], "10.5281/zenodo.4242")

    def test_changed_inputs_after_attach_problem_found_the_deposition_unpublished_select_no_new_operation(self) -> None:
        intent_id = self._find_the_deposition_unpublished_with_attach_problem(self._lose_the_publish_response())
        # The draft changes. A released journal would let this run select another operation: the
        # changed draft takes the direct path, which creates and publishes a second record.
        (self.workspace_dir / "draft" / "references.bib").unlink()

        output = self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=1)

        # The recorded intent still binds the run, and its manuscript check stops the publish. The
        # message says that the journal stays, which deposition it names, and when removing it is safe.
        self.assertIn("readiness_required", output)
        self.assertIn(f"must match the saved publication intent. {_JOURNAL_PATH_TEXT} stays as the recovery record of"
                      " this deposit", output)
        self.assertIn(f"{_REMOVAL_RULE_MSG} the deposition whose notes read", output)
        self.assertIn(f"Exactory publication intent {intent_id}", output)
        self.assertEqual(self.fake_api.requests, [])
        self.assertEqual([argv[0] for argv, _ in self.exactory.calls], ["problem"])
        records = Store(self.workspace_dir).snapshot()["records"]
        self.assertEqual(list(records["remote_intent"]), [intent_id])
        self.assertNotIn("direct_deposit", records)
        journal = _read_journal(self.workspace_dir)
        self.assertEqual((journal["operation_id"], journal["settled"]), (intent_id, False))

    def test_new_version_refuses_a_fresh_draft_that_has_no_concept_doi(self) -> None:
        self._deposit(["--creator", "Shiroshita, Ryosuke"])
        prior = json.loads((self.workspace_dir / ".exactory/deposit.json").read_text())
        self.fake_api.requests.clear()

        output = self._deposit(["--new-version", "--creator", "Shiroshita, Ryosuke"], expected_exit_code=1)

        # The managed check refuses a prior with no DOI; the direct path then reads that prior back.
        self.assertIn("Managed record skipped (publication_prior_required): The prior deposit, deposition 4242,"
                      " has no recorded DOI. Open https://sandbox.zenodo.org/api/deposit/4242 and check its state.",
                      output)
        self.assertNotIn("not a published record", output)
        self.assertIn("fresh draft, not a version of the workspace's published record", output)
        self.assertIn("Delete button", output)
        self.assertEqual((self.fake_api.requests[0].get_method(), self.fake_api.requests[0].full_url),
                         ("GET", "https://sandbox.zenodo.org/api/deposit/depositions/4242"))
        self.assertEqual(len(self.fake_api.requests), 1)
        self.assertEqual(json.loads((self.workspace_dir / ".exactory/deposit.json").read_text()), prior)

    def test_reconcile_from_a_subdirectory_finishes_the_recorded_intent(self) -> None:
        intent_id = self._stop_before_the_publish_claim()
        os.chdir(self.workspace_dir / "draft")

        output = _run_draft_command(["reconcile", intent_id], None, self)

        self.assertEqual(_count_publishes(self.fake_api), 1)
        intent = Store(self.workspace_dir).snapshot()["records"]["remote_intent"][intent_id]
        self.assertEqual(intent["status"], "complete")
        # The deposit belongs to the recorded deposit for the problem, and its record is not attached yet.
        self.assertIn(f"This deposit belongs to the recorded deposit for problem {_PROBLEM_ID}, and its record"
                      f" is not attached yet. Run exactory-draft attach-problem from {self.workspace_dir.resolve()}.",
                      output)
        self.assertEqual(self.exactory.links(), [])

    def test_the_rerun_prints_the_attached_record_as_json_on_stdout(self) -> None:
        self.exactory.failing_links = 1
        self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=1)
        journal = self._read_the_waiting_journal()

        stdout_text, stderr_text = _run_draft_command_on_split_streams(
            ["deposit", "--abstract-file", "draft/abstract.txt", *_PROBLEM_DEPOSIT], None, self)

        # A caller that reads only stdout gets the record, as it does from a settle.
        self.assertEqual(json.loads(stdout_text), dict(journal, attached=True))
        self.assertIn("is attached now. This run published nothing new.", stderr_text)
        self.assertNotIn("is attached now", stdout_text)


class TestRemovedProblemLinks(fixtures.TestRemovedProblemLinks):
    def test_a_deposit_retry_preserves_the_removal_exit_without_publishing(self) -> None:
        self._record_journal(_UNATTACHED_JOURNAL)
        self.exactory.has_removed_links = True
        with unittest.mock.patch.object(_draft, "_open_url", side_effect=AssertionError("unexpected Zenodo request")):
            output = self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=3)
        self._assert_removed(output, _EARLIER_DOI, is_retry=True)

    def test_a_deposit_that_reads_back_a_published_record_names_the_earlier_deposit_on_removal(self) -> None:
        fake = _LostResponseZenodoApi("/actions/publish")
        _draft._open_url = fake
        self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=1)
        uploaded = _read_request(fake.requests, "PUT", "/files/bucket-1/paper.pdf").data
        published = _PublishedRecordZenodoApi(uploaded)
        _draft._open_url = published
        self.exactory.has_removed_links = True
        output = self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=3)
        self._assert_removed(output, "10.5281/zenodo.4242", is_retry=True)
        self.assertEqual([(request.get_method(), request.full_url) for request in published.requests],
                         [("GET", "https://zenodo.org/api/deposit/depositions/4242")])

    def test_a_link_removed_before_the_first_attachment_keeps_the_published_record_unattached(self) -> None:
        self.exactory.has_removed_links = True
        output = self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=3)
        self._assert_removed(output, "10.5281/zenodo.4242", is_retry=False)
        self.assertEqual(_count_publishes(self.fake_api), 1)
        self.assertEqual(len(self.exactory.links()), 1)

    def test_a_lost_attachment_mark_then_removal_is_reported_by_attach_problem(self) -> None:
        refuse = _refuse_the_journal_write_when(_draft.json_projection, lambda value: value["attached"])
        with unittest.mock.patch.object(_draft, "json_projection", refuse):
            self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=1)
        self.exactory.has_removed_links = True
        with unittest.mock.patch.object(_draft, "_open_url", side_effect=AssertionError("unexpected Zenodo request")):
            output = _run_draft_command(["attach-problem"], 3, self)
        self._assert_removed(output, "10.5281/zenodo.4242", is_retry=True)
        self.assertEqual(_count_publishes(self.fake_api), 1)
        self.assertEqual(len(self.exactory.links()), 2)

    def test_a_settlement_that_publishes_does_not_claim_this_run_published_nothing(self) -> None:
        fake = _LostResponseZenodoApi("/actions/publish")
        _draft._open_url = fake
        self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=1)
        uploaded = _read_request(fake.requests, "PUT", "/files/bucket-1/paper.pdf").data
        unpublished = _UnpublishedRecordZenodoApi(uploaded)
        _draft._open_url = unpublished
        self.exactory.has_removed_links = True
        output = self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=3)
        self._assert_removed(output, "10.5281/zenodo.4242", is_retry=False)
        self.assertNotIn("This run published nothing", output)
        self.assertEqual([(request.get_method(), request.full_url) for request in unpublished.requests],
                         [("GET", "https://zenodo.org/api/deposit/depositions/4242"),
                          ("POST", "https://zenodo.org/api/deposit/depositions/4242/actions/publish")])

    def test_a_standing_link_marks_the_journal_attached_without_a_zenodo_request(self) -> None:
        self._record_journal(_UNATTACHED_JOURNAL)
        with unittest.mock.patch.object(_draft, "_open_url", side_effect=AssertionError("unexpected Zenodo request")):
            _run_draft_command(["attach-problem"], None, self)
        self.assertTrue(_read_journal(self.workspace_dir)["attached"])
        self.assertEqual(len(self.exactory.links()), 1)

    def test_settling_a_prior_publish_reports_removal_without_another_publish(self) -> None:
        fake = _LostResponseZenodoApi("/actions/publish")
        self.fake_api = fake
        _draft._open_url = fake
        self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=1)
        self.exactory.has_removed_links = True
        uploaded = _read_request(fake.requests, "PUT", "/files/bucket-1/paper.pdf").data
        published = _PublishedRecordZenodoApi(uploaded)
        _draft._open_url = published
        output = _run_draft_command(["attach-problem"], 3, self)
        self._assert_removed(output, "10.5281/zenodo.4242", is_retry=True)
        self.assertEqual(_count_publishes(fake), 1)
        self.assertEqual([(request.get_method(), request.full_url) for request in published.requests],
                         [("GET", "https://zenodo.org/api/deposit/depositions/4242")])
        self.assertEqual(len(self.exactory.links()), 1)
