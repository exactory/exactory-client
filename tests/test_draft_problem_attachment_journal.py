"""Focused selections of the original test_draft_problem_attachment tests."""
from __future__ import annotations

import test_draft_problem_attachment as fixtures
from test_draft_problem_attachment import (
    ResearchError,
    Store,
    _ATTACHED_JOURNAL,
    _ATTACH_INSTRUCTION_MSG,
    _EARLIER_DOI,
    _FakeZenodoApi,
    _JOURNAL_PATH_TEXT,
    _NOTHING_SENT_CLOSING_MSG,
    _OTHER_JOURNAL,
    _OTHER_PROBLEM_ID,
    _PROBLEM_DEPOSIT,
    _PROBLEM_ID,
    _PROBLEM_TARGET,
    _PRODUCTION_PUBLISH,
    _PublishWithDoiZenodoApi,
    _PublishWithoutDoiZenodoApi,
    _PublishedForeignDepositionZenodoApi,
    _PublishedRecordZenodoApi,
    _PublishedWithoutDoiZenodoApi,
    _RELEASED_JOURNAL,
    _REMOVAL_RULE_MSG,
    _SANDBOX_JOURNAL,
    _SandboxZenodoApi,
    _StateAtPublishZenodoApi,
    _StatusErrorZenodoApi,
    _StoreAtPublishZenodoApi,
    _UNATTACHED_JOURNAL,
    _UnpublishedRecordZenodoApi,
    _answer_like_exactory,
    _build_intent_binding,
    _build_managed_journal,
    _build_pending_refusal,
    _build_settled_removal_rule,
    _count_publishes,
    _draft,
    _read_journal,
    _read_request,
    _refuse_the_direct_deposit_record_through_the_wait,
    _refuse_the_journal_write_when,
    _run_draft_command,
    _serve_on_loopback,
    begin_intent,
    build_unconfirmed_write_msg,
    contextlib,
    io,
    json,
    os,
    unittest,
)


class TestAttachmentWhoseAnswerDidNotArriveInFull(fixtures.TestAttachmentWhoseAnswerDidNotArriveInFull):
    def test_the_record_stays_pending_and_the_message_asks_for_a_check_first(self) -> None:
        papers_path = f"/api/v1/math-problems/{_PROBLEM_ID}/papers"
        for label, papers_answer, cause in (
                ("a connection that closes without an answer", None, "Remote end closed connection without response"),
                ("a body that is not JSON", (200, {"Content-Type": "text/html"}, b"<html>not json</html>"),
                 "the answer has HTTP 200 and a body that is not JSON")):
            with self.subTest(answer=label):
                def respond(method: str, path: str, papers_answer=papers_answer):
                    if method == "POST" and path == papers_path:
                        return papers_answer
                    return _answer_like_exactory(method, path)
                url, received = _serve_on_loopback(self, respond)
                os.environ["EXACTORY_API_URL"] = url
                journal = dict(_UNATTACHED_JOURNAL, math_problem={"problem_id": _PROBLEM_ID, "api_url": url})
                (self.workspace_dir / ".exactory" / "problem-deposit.json").write_text(json.dumps(journal),
                                                                                       encoding="utf-8")

                output = _run_draft_command(["attach-problem"], 1, self)

                self.assertIn(f"Record {_EARLIER_DOI} belongs to the earlier deposit for this problem. This run published nothing."
                              f" Attaching it to problem {_PROBLEM_ID} failed:\n"
                              f"The client cannot read the answer of the exactory server at {url} to the POST request."
                              f" Cause: {cause}. {build_unconfirmed_write_msg(url)}\nResolve that cause. Then run"
                              " exactory-draft attach-problem. It attaches the recorded record and publishes nothing.",
                              output)
                self.assertEqual([(method, path) for method, path, _ in received],
                                 [("POST", papers_path)])
                self.assertEqual(_read_journal(self.workspace_dir), journal)
        self.assertEqual(self.fake_api.requests, [])


class TestExplainUnsettledJournal(fixtures.TestExplainUnsettledJournal):
    def test_a_deposit_that_names_no_problem_has_no_journal_and_nothing_changes(self) -> None:
        with self.assertRaises(ResearchError) as stopped:
            with _draft._explain_unsettled_journal(None):
                raise ResearchError("readiness_required", "The manuscript changed")

        self.assertEqual(stopped.exception.message, "The manuscript changed")

    def test_a_library_error_keeps_its_code_and_details_and_gains_a_sentence_with_the_note(self) -> None:
        self._record_journal(_OTHER_JOURNAL)
        note_msg = self._note_for(_OTHER_JOURNAL)
        self.assertIn(f"{_JOURNAL_PATH_TEXT} stays as the recovery record of this deposit.", note_msg)

        for message, expected_msg in (("The manuscript changed", f"The manuscript changed. {note_msg}"),
                                      ("The manuscript changed.", f"The manuscript changed. {note_msg}")):
            with self.subTest(message=message):
                with self.assertRaises(ResearchError) as stopped:
                    with _draft._explain_unsettled_journal(_OTHER_JOURNAL):
                        raise ResearchError("readiness_required", message, {"obligations": []})
                self.assertEqual((stopped.exception.code, stopped.exception.message, stopped.exception.details),
                                 ("readiness_required", expected_msg, {"obligations": []}))

    def test_an_exit_passes_through_with_the_note_on_stderr(self) -> None:
        self._record_journal(_OTHER_JOURNAL)
        note_msg = self._note_for(_OTHER_JOURNAL)
        sink = io.StringIO()

        with contextlib.redirect_stderr(sink), self.assertRaises(SystemExit) as stopped:
            with _draft._explain_unsettled_journal(_OTHER_JOURNAL):
                _draft._exit_with_error("The Zenodo API returned HTTP 400.", 1)

        self.assertEqual(stopped.exception.code, 1)
        self.assertEqual(sink.getvalue(), f"The Zenodo API returned HTTP 400.\n{note_msg}\n")

    def test_the_note_is_empty_when_the_file_does_not_record_this_operation_as_unsettled(self) -> None:
        self.assertEqual(self._note_for(None), "")
        self.assertEqual(self._note_for(_OTHER_JOURNAL), "")
        for recorded in (dict(_OTHER_JOURNAL, operation_id="1" * 32), _UNATTACHED_JOURNAL, _ATTACHED_JOURNAL):
            with self.subTest(recorded=recorded["operation_id"], settled=recorded["settled"]):
                self._record_journal(recorded)
                self.assertEqual(self._note_for(_OTHER_JOURNAL), "")
        self._record_journal(_OTHER_JOURNAL)
        (self.workspace_dir / ".exactory" / "problem-deposit.json").write_text("{not json", encoding="utf-8")
        self.assertEqual(self._note_for(_OTHER_JOURNAL), "")

    def test_the_note_of_a_journal_whose_intent_the_store_does_not_give_says_what_to_do_with_a_published_record(
            self) -> None:
        # No run can settle such a journal, and the removal rule covers only a deposition that is not published. So
        # the note also says what to do when the user finds the deposition published.
        missing_intent_id = "f" * 32
        removal_msg = (f"{_JOURNAL_PATH_TEXT} stays as the recovery record of this deposit. {_REMOVAL_RULE_MSG} the"
                       f' deposition whose notes read "Exactory publication intent {missing_intent_id}" is not'
                       " published, or decide not to publish it. The command never removes it.")
        production = _build_managed_journal(missing_intent_id)
        self._record_journal(production)
        # This run uses the recorded origin.
        os.environ["EXACTORY_API_URL"] = "https://api.test"
        self.assertEqual(self._note_for(production),
                         f"{removal_msg} If you find the deposition published, remove {_JOURNAL_PATH_TEXT}. Then attach"
                         f" the record to the problem with exactory link-problem-paper {_PROBLEM_ID} --identifier <the"
                         " record's DOI>.")
        # This run uses another origin, so the record is attached from the recorded one, which then receives the key.
        os.environ["EXACTORY_API_URL"] = "https://elsewhere.test"
        self.assertEqual(self._note_for(production),
                         f"{removal_msg} If you find the deposition published, remove {_JOURNAL_PATH_TEXT}. The recorded"
                         " origin would receive your API key. If https://api.test is your own exactory origin, attach"
                         f" the record there: run exactory link-problem-paper {_PROBLEM_ID} --identifier <the record's"
                         " DOI> with EXACTORY_API_URL set to https://api.test.")
        # Only a published production record is attached to a problem.
        sandbox = _build_managed_journal(missing_intent_id, environment="sandbox",
                                         base_url="https://sandbox.zenodo.org/api")
        self._record_journal(sandbox)
        self.assertEqual(self._note_for(sandbox),
                         f"{removal_msg} If you find the deposition published, remove {_JOURNAL_PATH_TEXT}. A sandbox"
                         " record is not attached to a problem.")

    def test_the_note_says_what_the_next_deposit_run_does_with_the_intent_of_a_managed_journal(self) -> None:
        store = Store(self.workspace_dir)
        intent_id = begin_intent(store, "deposit", _build_intent_binding(), expected_revision=store.revision,
                                 request_id="managed-note")["id"]
        journal = _build_managed_journal(intent_id)
        self._record_journal(journal)
        released_msg = "The next deposit run releases it and deposits as usual."
        read_back_msg = "The next deposit run reads the deposition back from Zenodo and settles it."

        # The intent never claimed its publish step, so no publication is uncertain and the next run releases the journal.
        self.assertIn(released_msg, self._note_for(journal))
        self.assertNotIn(read_back_msg, self._note_for(journal))
        # Once the intent claimed its publish step, the publication is uncertain, and the next run reads it back.
        with unittest.mock.patch.object(_draft, "has_claimed_publish", return_value=True):
            self.assertIn(read_back_msg, self._note_for(journal))
            self.assertNotIn(released_msg, self._note_for(journal))
        # A direct journal has no intent, and the next run reads its deposition back.
        self._record_journal(_OTHER_JOURNAL)
        self.assertIn(read_back_msg, self._note_for(_OTHER_JOURNAL))
        # The next run of a managed journal starts from its intent. When the store does not give that intent, the
        # run stops there before it reads anything back, so the note names neither outcome and keeps the rest.
        missing_intent_id = "f" * 32
        missing = _build_managed_journal(missing_intent_id)
        self._record_journal(missing)
        note_msg = self._note_for(missing)
        self.assertTrue(note_msg.startswith(
            f"{_JOURNAL_PATH_TEXT} stays as the recovery record of this deposit. {_REMOVAL_RULE_MSG} the deposition"
            f' whose notes read "Exactory publication intent {missing_intent_id}" is not published, or decide not to'
            " publish it. The command never removes it."), note_msg)
        self.assertNotIn(released_msg, note_msg)
        self.assertNotIn(read_back_msg, note_msg)


class TestIntentAndJournalAgreement(fixtures.TestIntentAndJournalAgreement):
    def test_a_journal_executes_no_intent_that_is_another_operation(self) -> None:
        other_problem = {"related_identifiers": [{"identifier": f"https://api.test/math/{_OTHER_PROBLEM_ID}",
                                                  "relation": "references"}]}
        problem_on_another_origin = {"related_identifiers": [{"identifier": f"https://evil.test/math/{_PROBLEM_ID}",
                                                              "relation": "references"}]}
        problem_flaw_msg = "the intent does not name the problem of the journal"
        for index, (label, changes, flaw_msg) in enumerate((
                ("another host", {"base_url": "https://evil.test/api"},
                 "the intent names the Zenodo address https://evil.test/api, and the journal names"
                 " https://zenodo.org/api"),
                ("the sandbox", {"environment": "sandbox", "base_url": "https://sandbox.zenodo.org/api"},
                 "the intent is for the sandbox environment, and the journal names the production environment"),
                ("an environment that is not Zenodo's", {"environment": "staging"},
                 "the intent is for the staging environment, and the journal names the production environment"),
                ("another problem", {"metadata": other_problem}, problem_flaw_msg),
                ("the problem on another origin", {"metadata": problem_on_another_origin}, problem_flaw_msg),
                ("no problem", {"metadata": {}}, problem_flaw_msg))):
            intent_id = self._save_intent(f"hostile-{index}", **changes)
            journal = _build_managed_journal(intent_id)
            for argv in (["deposit", "--abstract-file", "draft/abstract.txt", *_PROBLEM_DEPOSIT], ["attach-problem"],
                         ["reconcile", intent_id]):
                with self.subTest(intent=label, command=argv[0]):
                    self._record_journal(journal)

                    output = _run_draft_command(argv, 1, self)

                    self.assertIn(f"{_JOURNAL_PATH_TEXT} is not a journal this command can trust: {flaw_msg}.", output)
                    self.assertIn(f"{_REMOVAL_RULE_MSG} the deposition it names is not published, or decide not to publish"
                                  " it. The command never removes it. Nothing was sent.", output)
                    # The refusal is the whole answer: the recovery note does not follow it.
                    self.assertNotIn("stays as the recovery record", output)
                    self.assertEqual(self.fake_api.requests, [])
                    self.assertEqual(self.exactory.calls, [])
                    self.assertEqual(_read_journal(self.workspace_dir), journal)

    def test_a_record_is_the_journals_when_its_environment_and_doi_prefix_agree(self) -> None:
        production = _build_managed_journal("a" * 32)
        sandbox = dict(production, environment="sandbox", base_url="https://sandbox.zenodo.org/api")

        for journal, record, flaw_msg in (
                (production, {"environment": "production", "doi": "10.5281/zenodo.4242"}, None),
                (sandbox, {"environment": "sandbox", "doi": "10.5072/zenodo.4242"}, None),
                (production, {"environment": "sandbox", "doi": "10.5072/zenodo.4242"},
                 "the record is for the sandbox environment, and the journal names the production environment"),
                (production, {"environment": "production", "doi": "10.5072/zenodo.4242"},
                 "the DOI 10.5072/zenodo.4242 does not start with 10.5281/, the DOI prefix of the production environment"),
                (sandbox, {"environment": "sandbox", "doi": "10.5281/zenodo.4242"},
                 "the DOI 10.5281/zenodo.4242 does not start with 10.5072/, the DOI prefix of the sandbox environment")):
            with self.subTest(journal=journal["environment"], record=record):
                self.assertEqual(_draft._find_record_flaw(journal, record), flaw_msg)

    def test_reconcile_executes_no_intent_that_names_an_address_or_environment_of_no_zenodo_deposit(self) -> None:
        for index, (label, changes, flaw_msg) in enumerate((
                ("another host", {"base_url": "https://evil.test/api"},
                 "the intent names the Zenodo address https://evil.test/api, which is not https://zenodo.org/api, the"
                 " Zenodo API of the production environment"),
                ("the sandbox environment at the production address",
                 {"environment": "sandbox", "base_url": "https://zenodo.org/api"},
                 "the intent names the Zenodo address https://zenodo.org/api, which is not"
                 " https://sandbox.zenodo.org/api, the Zenodo API of the sandbox environment"),
                ("an environment that is not Zenodo's", {"environment": "staging"},
                 "the intent names no Zenodo environment that this command knows"))):
            intent_id = self._save_intent(f"unnamed-{index}", **changes)
            with self.subTest(intent=label):
                output = _run_draft_command(["reconcile", intent_id], 1, self)

                self.assertIn(f"The command does not execute intent {intent_id}: {flaw_msg}. Nothing was sent, and no token"
                              " was read.", output)
                self.assertEqual(self.fake_api.requests, [])

    def test_the_agreement_check_names_what_differs(self) -> None:
        journal = _build_managed_journal("a" * 32)
        agreeing = {"id": "a" * 32, "kind": "deposit", "binding": _build_intent_binding()}

        self.assertIsNone(_draft._find_intent_flaw(agreeing, journal))
        for label, intent, flaw_msg in (
                ("another kind", dict(agreeing, kind="verdict"), "the intent is not a deposit"),
                ("another identity", dict(agreeing, id="b" * 32),
                 f"the intent has the identity {'b' * 32}, and the journal names {'a' * 32}"),
                ("no binding", {key: value for key, value in agreeing.items() if key != "binding"},
                 "the intent has no binding"),
                ("a binding that is not an object", dict(agreeing, binding=[]), "the intent has no binding"),
                ("a second related identifier", dict(agreeing, binding=_build_intent_binding(metadata={
                    "related_identifiers": [*_build_intent_binding()["metadata"]["related_identifiers"],
                                            {"identifier": "https://evil.test/x", "relation": "references"}]})),
                 "the intent does not name the problem of the journal"),
                ("another relation", dict(agreeing, binding=_build_intent_binding(metadata={
                    "related_identifiers": [{"identifier": f"https://api.test/math/{_PROBLEM_ID}",
                                             "relation": "isSupplementTo"}]})),
                 "the intent does not name the problem of the journal"),
                ("metadata that is not an object", dict(agreeing, binding=_build_intent_binding(metadata="text")),
                 "the intent does not name the problem of the journal")):
            with self.subTest(case=label):
                self.assertEqual(_draft._find_intent_flaw(intent, journal), flaw_msg)


class TestPlantedSettledJournal(fixtures.TestPlantedSettledJournal):
    def test_attach_problem_and_the_retry_of_a_deposit_for_the_problem_send_the_recorded_origin_nothing(self) -> None:
        journal_path = self.workspace_dir / ".exactory" / "problem-deposit.json"
        for argv in (["attach-problem"], ["deposit", "--abstract-file", "draft/abstract.txt", *_PROBLEM_DEPOSIT]):
            with self.subTest(command=argv[0]):
                journal_path.write_text(json.dumps(self.journal), encoding="utf-8")

                output = _run_draft_command(argv, 1, self)

                self.assertIn(f"The recorded deposit for problem {_PROBLEM_ID} names the exactory origin"
                              f" {self.recorded_url}. This run uses the exactory origin {self.current_url}. The recorded"
                              f" origin would receive your API key. Nothing was sent, and {_JOURNAL_PATH_TEXT} stays as it"
                              f" is. If {self.recorded_url} is your own exactory origin, run exactory-draft attach-problem"
                              f" with EXACTORY_API_URL set to {self.recorded_url}."
                              f" {_build_settled_removal_rule(_EARLIER_DOI)}", output)
                self.assertEqual((self.recorded_received, self.current_received), ([], []))
                self.assertEqual(_read_journal(self.workspace_dir), self.journal)
        self.assertEqual(self.fake_api.requests, [])


class TestProblemDepositJournalStates(fixtures.TestProblemDepositJournalStates):
    def test_a_bad_problem_id_is_refused_before_any_journal_is_considered(self) -> None:
        for label, journal in (("a record waits for its attachment", _UNATTACHED_JOURNAL),
                               ("an unsettled deposit", _OTHER_JOURNAL)):
            self._record_journal(journal)
            for problem_id in ("", "not-an-id", _PROBLEM_ID + "0", " " + _PROBLEM_ID):
                with self.subTest(journal=label, problem_id=problem_id):
                    output = self._deposit([*_PRODUCTION_PUBLISH, "--math-problem", problem_id], expected_exit_code=2)

                    self.assertIn(f'"{problem_id}" is not a problem id. Copy the id from the problem page.', output)
                    self.assertEqual(self.fake_api.requests, [])
                    self.assertEqual(self.exactory.calls, [])
                    self.assertEqual(_read_journal(self.workspace_dir), journal)

    def test_a_deposit_for_a_problem_replaces_a_journal_with_nothing_to_attach(self) -> None:
        for label, journal in (("attached", _ATTACHED_JOURNAL), ("sandbox", _SANDBOX_JOURNAL),
                               ("released", _RELEASED_JOURNAL)):
            with self.subTest(journal=label):
                self._record_journal(journal)

                self._deposit(_PROBLEM_DEPOSIT)

                self.assertEqual(_read_journal(self.workspace_dir)["math_problem"], _PROBLEM_TARGET)
                self.assertEqual(_read_journal(self.workspace_dir)["settled"], True)

    def test_a_deposit_for_another_problem_is_refused_before_any_request_while_a_record_waits_for_its_attachment(self) -> None:
        own_origin = dict(_UNATTACHED_JOURNAL)
        other_origin = dict(_UNATTACHED_JOURNAL, math_problem={"problem_id": _PROBLEM_ID, "api_url": "https://recorded.test"})
        other_origin_instruction_msg = ("If https://recorded.test is your own exactory origin, run exactory-draft"
                                        " attach-problem with EXACTORY_API_URL set to https://recorded.test.")
        for label, journal, instruction_msg in (("at the origin of the run", own_origin, _ATTACH_INSTRUCTION_MSG),
                                                ("at another origin", other_origin, other_origin_instruction_msg)):
            with self.subTest(journal=label):
                self._record_journal(journal)
                problem_target = journal["math_problem"]

                output = self._deposit([*_PRODUCTION_PUBLISH, "--math-problem", _OTHER_PROBLEM_ID], expected_exit_code=1)

                self.assertIn(_build_pending_refusal(_EARLIER_DOI, _PROBLEM_ID, problem_target["api_url"],
                                                     _OTHER_PROBLEM_ID, instruction_msg, _NOTHING_SENT_CLOSING_MSG), output)
                # Nothing leaves, and nothing in the refusal suggests that anything was about to be sent there.
                self.assertNotIn("would receive your API key", output)
                self.assertEqual(self.fake_api.requests, [])
                self.assertEqual(self.exactory.calls, [])
                self.assertEqual(_read_journal(self.workspace_dir), journal)

    def test_a_deposit_for_the_problem_of_a_waiting_record_attaches_it_and_publishes_nothing(self) -> None:
        # The retry reads no Zenodo token and no draft, so neither one is available to it.
        del os.environ["ZENODO_TOKEN"], os.environ["ZENODO_SANDBOX_TOKEN"]
        for label, problem_id in (("as recorded", _PROBLEM_ID), ("in capitals", _PROBLEM_ID.upper())):
            with self.subTest(problem_id=label):
                self._record_journal(_UNATTACHED_JOURNAL)
                self.exactory.calls.clear()

                output = self._deposit([*_PRODUCTION_PUBLISH, "--math-problem", problem_id])

                self.assertIn(f"The record {_EARLIER_DOI} of the earlier deposit for this problem is attached now. This"
                              " run published nothing new. To publish another record for this problem, run the command"
                              " again.", output)
                self.assertEqual(self.exactory.calls, [(["link-problem-paper", _PROBLEM_ID, "--identifier", _EARLIER_DOI],
                                                        "https://api.test")])
                self.assertEqual(self.fake_api.requests, [])
                self.assertEqual(_read_journal(self.workspace_dir), _ATTACHED_JOURNAL)

    def test_a_deposit_that_only_creates_a_draft_keeps_a_journal_with_an_unattached_record(self) -> None:
        self._record_journal(_UNATTACHED_JOURNAL)

        output = self._deposit(["--production", "--creator", "Shiroshita, Ryosuke", "--math-problem", _PROBLEM_ID])

        # A draft publishes nothing, so it neither retries the attachment nor replaces the journal.
        self.assertIn("This draft stays unattached", output)
        self.assertNotIn("is attached now", output)
        self.assertEqual(_read_journal(self.workspace_dir), _UNATTACHED_JOURNAL)
        self.assertEqual(self.exactory.links(), [])

    def test_a_deposition_that_reads_back_published_without_a_doi_leaves_the_journal_unsettled(self) -> None:
        self._record_journal(_OTHER_JOURNAL)
        self._answer_with(_PublishedWithoutDoiZenodoApi())

        output = _run_draft_command(["attach-problem"], 1, self)

        self.assertIn("Zenodo has not confirmed that deposition 4000 is published: the answer needs submitted"
                      " true and a DOI. The operation stays unresolved. Run the same command again. It reads deposition 4000"
                      " back from Zenodo.", output)
        self.assertIn(f"{_REMOVAL_RULE_MSG} deposition 4000 (https://zenodo.org/api/deposit/4000) is not published, or"
                      " decide not to publish it. The command never removes it.", output)
        self.assertEqual(_read_journal(self.workspace_dir), _OTHER_JOURNAL)
        self.assertEqual(self.exactory.links(), [])

    def test_a_journal_at_another_origin_does_not_stop_what_it_does_not_drive(self) -> None:
        unattached = self._at_another_origin(_UNATTACHED_JOURNAL)
        self._record_journal(unattached)
        # A deposit for no problem never uses a settled journal, and a draft replaces nothing.
        self._deposit(_PRODUCTION_PUBLISH)
        self._deposit(["--production", "--creator", "Shiroshita, Ryosuke", "--math-problem", _PROBLEM_ID])
        self.assertEqual(_count_publishes(self.fake_api), 1)
        self.assertEqual(_read_journal(self.workspace_dir), unattached)
        # A journal with nothing left to attach drives no request, whatever origin it records.
        for label, journal in (("attached", self._at_another_origin(_ATTACHED_JOURNAL)),
                               ("sandbox", self._at_another_origin(_SANDBOX_JOURNAL)),
                               ("released", self._at_another_origin(_RELEASED_JOURNAL))):
            with self.subTest(journal=label):
                self._record_journal(journal)
                output = _run_draft_command(["attach-problem"], None, self)
                self.assertIn("Nothing was changed.", output)
                self.assertEqual(_read_journal(self.workspace_dir), journal)
                self._deposit(_PROBLEM_DEPOSIT)
                self.assertEqual(_read_journal(self.workspace_dir)["math_problem"], _PROBLEM_TARGET)
        # An unsettled sandbox deposit is never attached, so its settle sends nothing to the recorded origin.
        self.exactory.calls.clear()
        sandbox = dict(self._at_another_origin(_OTHER_JOURNAL), environment="sandbox",
                       base_url="https://sandbox.zenodo.org/api")
        self._record_journal(sandbox)
        self._answer_with(_PublishedForeignDepositionZenodoApi())
        _run_draft_command(["attach-problem"], None, self)
        self.assertEqual(self.exactory.calls, [])
        journal = _read_journal(self.workspace_dir)
        self.assertEqual((journal["settled"], journal["attached"], journal["doi"]), (True, False, "10.5072/zenodo.4000"))

    def test_a_journal_at_another_origin_sends_nothing_from_attach_problem_or_a_deposit_that_uses_it(self) -> None:
        deposit = ["deposit", "--abstract-file", "draft/abstract.txt"]
        unsettled = self._at_another_origin(_OTHER_JOURNAL)
        # A deposit uses a settled journal only when it names the problem of that journal: it is the retry.
        unattached = self._at_another_origin(_UNATTACHED_JOURNAL, _PROBLEM_ID)
        for label, journal, argv in (
                ("unsettled", unsettled, ["attach-problem"]),
                ("unsettled", unsettled, [*deposit, *_PROBLEM_DEPOSIT]),
                ("unsettled", unsettled, [*deposit, *_PRODUCTION_PUBLISH]),
                ("unattached", unattached, ["attach-problem"]),
                ("unattached", unattached, [*deposit, *_PROBLEM_DEPOSIT])):
            with self.subTest(journal=label, command=" ".join(argv[:1] + argv[-2:])):
                self._record_journal(journal)

                output = _run_draft_command(argv, 1, self)

                self._assert_stopped_before_sending_anything(output, journal)

    def test_a_managed_journal_whose_intent_describes_another_operation_is_refused_at_every_origin(self) -> None:
        # A run that uses the recorded origin refuses such a journal as one that it cannot trust, so a run at another
        # origin gives the same refusal and names no origin to switch to.
        store = Store(self.workspace_dir)
        another_operation_id = begin_intent(store, "deposit", _build_intent_binding(), expected_revision=store.revision,
                                            request_id="another-operation")["id"]
        journal = _build_managed_journal(another_operation_id, math_problem={"problem_id": _OTHER_PROBLEM_ID,
                                                                             "api_url": "https://recorded.test"})
        for argv in (["attach-problem"], ["deposit", "--abstract-file", "draft/abstract.txt", *_PRODUCTION_PUBLISH]):
            for is_claimed in (False, True):
                with self.subTest(command=argv[0], is_claimed=is_claimed), \
                        unittest.mock.patch.object(_draft, "has_claimed_publish", return_value=is_claimed):
                    self._record_journal(journal)

                    output = _run_draft_command(argv, 1, self)

                    self.assertIn(f"{_JOURNAL_PATH_TEXT} is not a journal this command can trust: the intent does not name"
                                  f" the problem of the journal. {_REMOVAL_RULE_MSG} the deposition it names is not"
                                  " published, or decide not to publish it. The command never removes it. Nothing was"
                                  " sent.", output)
                    self.assertNotIn("EXACTORY_API_URL set to", output)
                    self.assertEqual((self.fake_api.requests, self.exactory.calls), ([], []))
                    self.assertEqual(_read_journal(self.workspace_dir), journal)

    def test_a_managed_journal_whose_intent_never_sent_its_publish_request_is_not_stopped_by_its_origin(self) -> None:
        journal = self._record_unclaimed_managed_journal_elsewhere()

        output = _run_draft_command(["attach-problem"], 1, self)

        # The run releases the journal and sends nothing to the recorded origin, so that origin does not stop
        # it, and no message says that the API key would go there. The message names the command to run, and the
        # note says what that run does at this origin: it releases the journal and deposits as usual.
        self.assertIn("The recorded deposit never sent its publish request, so there is no record to attach."
                      " Run exactory-draft deposit to deposit the paper.", output)
        self.assertIn(f"{_JOURNAL_PATH_TEXT} stays as the recovery record of this deposit. The next deposit run"
                      " releases it and deposits as usual.", output)
        self.assertNotIn("to finish it", output)
        self.assertNotIn("would receive your API key", output)
        self.assertEqual((self.fake_api.requests, self.exactory.calls), ([], []))
        self.assertEqual(_read_journal(self.workspace_dir), journal)

        # A deposit releases the journal and deposits as usual.
        self._deposit(_PRODUCTION_PUBLISH)

        released = _read_journal(self.workspace_dir)
        self.assertEqual((released["settled"], released["attached"], "doi" in released), (True, False, False))
        self.assertEqual(_count_publishes(self.fake_api), 1)
        self.assertEqual(self.exactory.calls, [])

    def test_a_managed_journal_whose_intent_sent_its_publish_request_is_still_stopped_by_its_origin(self) -> None:
        journal = self._record_unclaimed_managed_journal_elsewhere()

        with unittest.mock.patch.object(_draft, "has_claimed_publish", return_value=True):
            for argv in (["attach-problem"], ["deposit", "--abstract-file", "draft/abstract.txt", *_PRODUCTION_PUBLISH]):
                with self.subTest(command=argv[0]):
                    output = _run_draft_command(argv, 1, self)

                    self._assert_stopped_before_sending_anything(output, journal)

    def test_a_managed_journal_whose_intent_the_store_does_not_give_names_the_removal_rule_and_the_way_out(self) -> None:
        # A run that uses the recorded origin stops at that intent too, so the stop names no origin to settle from, and
        # no run gets as far as an exactory request. The removal rule covers a deposition that is not published. For a
        # published one, the stop says to remove the journal and to attach the record by hand from the recorded
        # origin, when that origin is the user's own.
        missing_intent_id = "f" * 32
        journal = _build_managed_journal(missing_intent_id, math_problem={"problem_id": _OTHER_PROBLEM_ID,
                                                                          "api_url": "https://recorded.test"})
        for argv in (["attach-problem"], ["deposit", "--abstract-file", "draft/abstract.txt", *_PRODUCTION_PUBLISH]):
            with self.subTest(command=argv[0]):
                self._record_journal(journal)

                output = _run_draft_command(argv, 1, self)

                self.assertEqual(output, f"The recorded deposit for problem {_OTHER_PROBLEM_ID} names the exactory origin"
                                         " https://recorded.test. This run uses the exactory origin https://api.test."
                                         f" Nothing was sent, and {_JOURNAL_PATH_TEXT} stays as it is. The store of this"
                                         " workspace does not give the saved intent of this deposit, so a run that uses"
                                         f" https://recorded.test stops at that intent too. {_REMOVAL_RULE_MSG} the"
                                         f' deposition whose notes read "Exactory publication intent {missing_intent_id}"'
                                         " is not published, or decide not to publish it. The command never removes"
                                         f" it. If you find the deposition published, remove {_JOURNAL_PATH_TEXT}. The"
                                         " recorded origin would receive your API key. If https://recorded.test is your"
                                         " own exactory origin, attach the record there: run exactory link-problem-paper"
                                         f" {_OTHER_PROBLEM_ID} --identifier <the record's DOI> with EXACTORY_API_URL set"
                                         " to https://recorded.test.\n")
                self.assertEqual((self.fake_api.requests, self.exactory.calls), ([], []))
                self.assertEqual(_read_journal(self.workspace_dir), journal)

    def test_a_mark_of_the_attachment_that_cannot_be_written_is_retried_by_the_next_deposit_for_the_problem(self) -> None:
        refuse = _refuse_the_journal_write_when(_draft.json_projection, lambda value: value["attached"])
        with unittest.mock.patch.object(_draft, "json_projection", refuse):
            self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=1)
        requests_before_the_rerun = len(self.fake_api.requests)

        output = self._deposit(_PROBLEM_DEPOSIT)

        self.assertIn("The record 10.5281/zenodo.4242 of the earlier deposit for this problem is attached now. This run"
                      " published nothing new.", output)
        self.assertEqual(len(self.fake_api.requests), requests_before_the_rerun)
        self.assertEqual(_count_publishes(self.fake_api), 1)
        self.assertEqual(len(self.exactory.links()), 2)
        self.assertTrue(_read_journal(self.workspace_dir)["attached"])

    def test_a_mark_of_the_attachment_that_cannot_be_written_leaves_a_settled_journal_and_a_retry_attaches_again(self) -> None:
        refuse = _refuse_the_journal_write_when(_draft.json_projection, lambda value: value["attached"])
        with unittest.mock.patch.object(_draft, "json_projection", refuse):
            output = self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=1)

        self.assertIn(f"Record 10.5281/zenodo.4242 is attached, and the command cannot mark its recovery record"
                      " attached. Run exactory-draft attach-problem. It retries only the attachment and publishes"
                      " nothing.", output)
        journal = _read_journal(self.workspace_dir)
        self.assertEqual((journal["settled"], journal["attached"]), (True, False))
        self.assertEqual(len(self.exactory.links()), 1)

        _run_draft_command(["attach-problem"], None, self)

        self.assertEqual(len(self.exactory.links()), 2)
        self.assertTrue(_read_journal(self.workspace_dir)["attached"])
        self.assertEqual(_count_publishes(self.fake_api), 1)

    def test_a_mark_of_the_settled_state_that_cannot_be_written_leaves_a_journal_that_attach_problem_settles(self) -> None:
        refuse = _refuse_the_journal_write_when(_draft.json_projection, lambda value: value["settled"])
        with unittest.mock.patch.object(_draft, "json_projection", refuse):
            output = self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=1)

        # Published and recorded locally, attachment skipped, and the journal still says the publication is uncertain.
        self.assertIn("Record 10.5281/zenodo.4242 is published and recorded, and the command cannot mark its"
                      " recovery record settled. Run exactory-draft attach-problem. It settles the recorded deposit and"
                      " publishes nothing.", output)
        self.assertIn(f"{_JOURNAL_PATH_TEXT} stays as the recovery record of this deposit.", output)
        self.assertFalse(_read_journal(self.workspace_dir)["settled"])
        self.assertEqual(self.read_deposit_state()["doi"], "10.5281/zenodo.4242")
        self.assertEqual(self.exactory.links(), [])
        publishes = _count_publishes(self.fake_api)
        self._answer_with(_PublishedRecordZenodoApi(b"%PDF-1.4 fake paper"))

        _run_draft_command(["attach-problem"], None, self)

        self.assertEqual(self.requested(), [("GET", "https://zenodo.org/api/deposit/depositions/4242")])
        self.assertEqual(publishes, 1)
        journal = _read_journal(self.workspace_dir)
        self.assertEqual((journal["settled"], journal["attached"], journal["doi"]), (True, True, "10.5281/zenodo.4242"))
        self.assertEqual(len(self.exactory.links()), 1)

    def test_a_publish_answer_without_a_doi_leaves_an_unsettled_journal_that_attach_problem_settles(self) -> None:
        self._answer_with(_PublishWithoutDoiZenodoApi())

        output = self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=1)

        self.assertIn("Zenodo has not confirmed that deposition 4242 is published: the answer needs submitted"
                      " true and a DOI. The operation stays unresolved. Run the same command again. It reads deposition 4242"
                      " back from Zenodo.", output)
        self.assertIn(f"{_JOURNAL_PATH_TEXT} stays as the recovery record of this deposit.", output)
        self.assertFalse(_read_journal(self.workspace_dir)["settled"])
        self.assertNotIn("doi", self.read_deposit_state())
        self.assertEqual(self.exactory.links(), [])
        self._answer_with(_PublishedRecordZenodoApi(b"%PDF-1.4 fake paper"))

        _run_draft_command(["attach-problem"], None, self)

        journal = _read_journal(self.workspace_dir)
        self.assertEqual((journal["settled"], journal["attached"], journal["doi"]), (True, True, "10.5281/zenodo.4242"))
        self.assertEqual(len(self.exactory.links()), 1)

    def test_a_publish_that_zenodo_refuses_leaves_an_unsettled_journal_and_says_when_removing_it_is_safe(self) -> None:
        self._answer_with(_StatusErrorZenodoApi("/actions/publish", 400))
        _, stderr_text = self._deposit_on_split_streams(_PROBLEM_DEPOSIT, expected_exit_code=1)

        self.assertIn("The Zenodo API returned HTTP 400.", stderr_text)
        self.assertIn(f"{_JOURNAL_PATH_TEXT} stays as the recovery record of this deposit. The next deposit run"
                      " reads the deposition back from Zenodo and settles it.", stderr_text)
        self.assertIn(f"{_REMOVAL_RULE_MSG} deposition 4242 (https://zenodo.org/api/deposit/4242) is not published, or"
                      " decide not to publish it. The command never removes it.", stderr_text)
        self.assertFalse(_read_journal(self.workspace_dir)["settled"])
        uploaded = _read_request(self.fake_api.requests, "PUT", "/files/bucket-1/paper.pdf").data

        # The user fixed the cause. The rerun reads the deposition back and publishes that same one.
        self._answer_with(_UnpublishedRecordZenodoApi(uploaded))
        self._deposit(_PROBLEM_DEPOSIT)

        self.assertEqual(self.requested(), [("GET", "https://zenodo.org/api/deposit/depositions/4242"),
                                            ("POST", "https://zenodo.org/api/deposit/depositions/4242/actions/publish")])
        self.assertTrue(_read_journal(self.workspace_dir)["attached"])

    def test_a_reconcile_of_the_operation_a_journal_names_ends_with_the_note_on_that_journal(self) -> None:
        self._record_journal(_OTHER_JOURNAL)

        # The operation of a direct deposit has no saved intent, so this reconcile ends with an error.
        output = _run_draft_command(["reconcile", _OTHER_JOURNAL["operation_id"]], 1, self)

        self.assertIn("remote_intent_missing", output)
        self.assertIn(f"{_JOURNAL_PATH_TEXT} stays as the recovery record of this deposit. The next deposit run reads"
                      " the deposition back from Zenodo and settles it.", output)
        self.assertIn(f"{_REMOVAL_RULE_MSG} deposition 4000 (https://zenodo.org/api/deposit/4000) is not published, or"
                      " decide not to publish it. The command never removes it.", output)
        self.assertEqual(_read_journal(self.workspace_dir), _OTHER_JOURNAL)
        # An error on an intent that the journal does not name carries no note.
        unrelated_output = _run_draft_command(["reconcile", "1" * 32], 1, self)
        self.assertIn("remote_intent_missing", unrelated_output)
        self.assertNotIn("stays as the recovery record", unrelated_output)

    def test_a_record_of_another_environment_is_neither_settled_nor_attached(self) -> None:
        journal_path = self.workspace_dir / ".exactory" / "problem-deposit.json"
        sandbox_deposit = ["--publish", "--creator", "Shiroshita, Ryosuke", "--math-problem", _PROBLEM_ID]
        # Zenodo issues the test DOIs of the sandbox with the prefix 10.5072 (https://developers.zenodo.org).
        for label, argv_tail, doi, prefix, environment in (
                ("a sandbox DOI from a production publish", _PROBLEM_DEPOSIT, "10.5072/zenodo.4242", "10.5281/", "production"),
                ("a production DOI from a sandbox publish", sandbox_deposit, "10.5281/zenodo.4242", "10.5072/", "sandbox")):
            with self.subTest(record=label):
                self._answer_with(_PublishWithDoiZenodoApi(doi))

                output = self._deposit(argv_tail, expected_exit_code=1)

                self.assertIn(f"{_JOURNAL_PATH_TEXT} is not a journal this command can trust: the DOI {doi} does not"
                              f" start with {prefix}, the DOI prefix of the {environment} environment. Nothing was"
                              f" attached. {_build_settled_removal_rule(doi)}", output)
                # The refusal carries its own way out, so the recovery note does not follow it.
                self.assertNotIn("stays as the recovery record", output)
                self.assertEqual(self.exactory.links(), [])
                self.assertFalse(_read_journal(self.workspace_dir)["settled"])
                # Every later deposit meets the same refusal until the user removes the file, as the message says.
                self._deposit(_PRODUCTION_PUBLISH, expected_exit_code=1)
                journal_path.unlink()
        # With the file removed, the workspace deposits again.
        self._answer_with(_FakeZenodoApi())
        self._deposit(_PRODUCTION_PUBLISH)
        self.assertEqual(_count_publishes(self.fake_api), 1)

    def test_a_sandbox_publish_settles_the_journal_and_attaches_nothing(self) -> None:
        # The sandbox issues test DOIs with the prefix 10.5072 (https://developers.zenodo.org).
        self._answer_with(_SandboxZenodoApi())

        output = self._deposit(["--publish", "--creator", "Shiroshita, Ryosuke", "--math-problem", _PROBLEM_ID])

        self.assertIn("Only a published production record is attached to a problem. This sandbox record stays"
                      " unattached.", output)
        journal = _read_journal(self.workspace_dir)
        self.assertEqual((journal["settled"], journal["attached"], journal["doi"], journal["environment"]),
                         (True, False, "10.5072/zenodo.4242", "sandbox"))
        self.assertEqual(self.exactory.links(), [])

    def test_a_settled_journal_does_not_block_a_deposit_that_names_no_problem(self) -> None:
        self._record_journal(_UNATTACHED_JOURNAL)

        output = self._deposit(_PRODUCTION_PUBLISH)

        self.assertEqual(_count_publishes(self.fake_api), 1)
        self.assertEqual(_read_journal(self.workspace_dir), _UNATTACHED_JOURNAL)
        self.assertEqual(self.exactory.calls, [])
        self.assertNotIn("link-problem-paper", output)

    def test_a_store_that_refuses_the_record_after_the_publish_leaves_an_unsettled_journal_that_attach_problem_settles(self) -> None:
        # The crash point: published, record refused, attachment skipped.
        with _refuse_the_direct_deposit_record_through_the_wait():
            output = self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=1)

        self.assertEqual(_count_publishes(self.fake_api), 1)
        self.assertIn("The record is published: ", output)
        self.assertEqual(output.count("Managed record skipped (store_busy)"), 1)
        self.assertIn(".exactory/deposit.json holds the only local copy of it", output)
        self.assertIn(f"{_JOURNAL_PATH_TEXT} stays as the recovery record of this deposit.", output)
        self.assertIn(f"{_REMOVAL_RULE_MSG} deposition 4242 (https://zenodo.org/api/deposit/4242) is not published, or"
                      " decide not to publish it. The command never removes it.", output)
        self.assertEqual(self.exactory.links(), [])
        self.assertFalse(_read_journal(self.workspace_dir)["settled"])
        self.assertEqual(self.read_deposit_state()["doi"], "10.5281/zenodo.4242")
        self.assertNotIn("deposit", Store(self.workspace_dir).snapshot()["records"].get("workspace", {}))

        # The store takes records again. attach-problem reads the deposition back, records it, and attaches it.
        self._answer_with(_PublishedRecordZenodoApi(b"%PDF-1.4 fake paper"))
        _run_draft_command(["attach-problem"], None, self)

        self.assertEqual(self.requested(), [("GET", "https://zenodo.org/api/deposit/depositions/4242")])
        self.assertEqual(Store(self.workspace_dir).snapshot()["records"]["workspace"]["deposit"]["doi"],
                         "10.5281/zenodo.4242")
        journal = _read_journal(self.workspace_dir)
        self.assertEqual((journal["settled"], journal["attached"]), (True, True))
        self.assertEqual(len(self.exactory.links()), 1)

    def test_a_store_that_refuses_the_record_is_reported_once_on_the_publishing_path(self) -> None:
        with _refuse_the_direct_deposit_record_through_the_wait():
            output = self._deposit(_PRODUCTION_PUBLISH, expected_exit_code=1)

        self.assertEqual(output.count("Managed record skipped (store_busy)"), 1)
        self.assertEqual(self.read_deposit_state()["doi"], "10.5281/zenodo.4242")

    def test_attach_problem_attaches_a_settled_record_alone_when_the_run_names_the_recorded_origin(self) -> None:
        earlier = dict(_UNATTACHED_JOURNAL, math_problem={"problem_id": _OTHER_PROBLEM_ID,
                                                          "api_url": "https://earlier.test"})
        self._record_journal(earlier)
        os.environ["EXACTORY_API_URL"] = "https://earlier.test"
        del os.environ["ZENODO_TOKEN"], os.environ["ZENODO_SANDBOX_TOKEN"]

        output = _run_draft_command(["attach-problem"], None, self)

        self.assertEqual(self.exactory.calls, [(["link-problem-paper", _OTHER_PROBLEM_ID,
                                                 "--identifier", _EARLIER_DOI], "https://earlier.test")])
        self.assertEqual(self.fake_api.requests, [])
        self.assertEqual(_read_journal(self.workspace_dir), dict(earlier, attached=True))
        self.assertIn(f"Record {_EARLIER_DOI} is attached to https://earlier.test/math/{_OTHER_PROBLEM_ID}.", output)

    def test_attach_problem_has_nothing_to_attach_in_the_other_settled_states(self) -> None:
        for journal, reason_msg in (
                (_ATTACHED_JOURNAL, "is already attached."),
                (_SANDBOX_JOURNAL, "is a sandbox record, and only a published production record is attached."),
                (_RELEASED_JOURNAL, "published no record, so there is nothing to attach.")):
            with self.subTest(reason=reason_msg):
                self._record_journal(journal)

                output = _run_draft_command(["attach-problem"], None, self)

                self.assertIn(f"The recorded deposit for problem {_PROBLEM_ID} {reason_msg} Nothing was changed.", output)
                self.assertEqual(_read_journal(self.workspace_dir), journal)
        self.assertEqual(self.exactory.calls, [])
        self.assertEqual(self.fake_api.requests, [])

    def test_new_version_refuses_a_fresh_draft_whose_plain_publish_was_refused(self) -> None:
        self._answer_with(_StatusErrorZenodoApi("/actions/publish", 400))
        self._deposit(_PRODUCTION_PUBLISH, expected_exit_code=1)
        # A refused plain publish leaves a fresh draft, without a prior concept DOI.
        prior = self.read_deposit_state()
        self.assertNotIn("doi", prior)
        self.assertNotIn("concept_doi", prior)
        self._answer_with(_FakeZenodoApi())

        output = self._deposit(["--production", "--new-version", "--creator", "Shiroshita, Ryosuke"],
                               expected_exit_code=1)

        self.assertIn("Deposition 4242 is a fresh draft, not a version of the workspace's published record:"
                      " https://zenodo.org/api/deposit/4242. Delete it with the Delete button on its page."
                      " Then run the same command again with --new-version.", output)
        self.assertEqual(self.requested(), [("GET", "https://zenodo.org/api/deposit/depositions/4242")])
        self.assertEqual(self.read_deposit_state(), prior)

    def test_the_advice_for_another_record_depends_on_the_path_of_the_earlier_deposit(self) -> None:
        # A direct deposit creates a record on every run. A managed deposit with the same manuscript resumes
        # its completed intent, so only a changed manuscript or a new version makes another record.
        self.assertEqual(_draft._build_next_deposit_advice_msg(_UNATTACHED_JOURNAL),
                         "To publish another record for this problem, run the command again.")
        self.assertEqual(_draft._build_next_deposit_advice_msg(_build_managed_journal("a" * 32)),
                         "To publish another record for this problem, change the manuscript or add --new-version."
                         " The same manuscript resumes the same completed deposit.")

    def test_the_attachment_itself_refuses_a_journal_at_another_origin_whatever_path_led_there(self) -> None:
        # Every attachment passes through this one function, so it checks the origin before the exactory request.
        journal = self._at_another_origin(_UNATTACHED_JOURNAL, _PROBLEM_ID)
        self._record_journal(journal)
        for is_retry in (False, True):
            with self.subTest(is_retry=is_retry):
                sink = io.StringIO()
                with contextlib.redirect_stderr(sink), self.assertRaises(SystemExit) as stopped:
                    _draft._attach_recorded_record(journal, is_retry=is_retry)

                self.assertEqual(stopped.exception.code, 1)
                self._assert_stopped_before_sending_anything(sink.getvalue(), journal)

    def test_the_current_origin_is_the_default_origin_when_the_environment_names_none(self) -> None:
        del os.environ["EXACTORY_API_URL"]
        journal = self._at_another_origin(_UNATTACHED_JOURNAL)
        self._record_journal(journal)

        output = _run_draft_command(["attach-problem"], 1, self)

        self._assert_stopped_before_sending_anything(output, journal, "https://www.exactory.ai")

    def test_the_record_exists_at_publish_time_for_a_deposit_that_names_no_problem(self) -> None:
        # Every publishing direct deposit keeps its local record before the publish call (design §26.11).
        deposit_path = self.workspace_dir / ".exactory" / "deposit.json"
        self._answer_with(_StateAtPublishZenodoApi([deposit_path]))

        self._deposit(_PRODUCTION_PUBLISH)

        state = self.fake_api.files_at_publish["deposit.json"]
        self.assertEqual((state["deposition_id"], "doi" in state), (4242, False))
        # The store holds the record too, so a projection export keeps it.
        self._answer_with(_StoreAtPublishZenodoApi(self.workspace_dir))
        self._deposit(_PRODUCTION_PUBLISH)
        self.assertEqual(self.fake_api.deposit_at_publish,
                         {"environment": "production", "deposition_id": 4242,
                          "draft_url": "https://zenodo.org/api/deposit/4242"})
        self.assertEqual(self.read_deposit_state()["doi"], "10.5281/zenodo.4242")
        self.assertFalse((self.workspace_dir / ".exactory" / "problem-deposit.json").exists())

    def test_the_release_exception_of_the_origin_check_covers_an_unsettled_journal_only(self) -> None:
        # A settled journal leads to an attachment, so the same journal, once settled, meets the check whatever its
        # intent says.
        unsettled = self._record_unclaimed_managed_journal_elsewhere()
        settled = dict(unsettled, settled=True, doi=_EARLIER_DOI)

        self.assertIsNone(_draft._require_current_origin(unsettled))
        sink = io.StringIO()
        with contextlib.redirect_stderr(sink), self.assertRaises(SystemExit) as stopped:
            _draft._require_current_origin(settled)

        self.assertEqual(stopped.exception.code, 1)
        self.assertIn("names the exactory origin https://recorded.test. This run uses the exactory origin"
                      " https://api.test. The recorded origin would receive your API key.", sink.getvalue())
        self.assertEqual(self.exactory.calls, [])
