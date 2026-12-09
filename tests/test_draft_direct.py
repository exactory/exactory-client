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


class TestCorruptStoreDeposit(fixtures.TestCorruptStoreDeposit):
    def test_a_published_deposit_prints_the_doi_before_the_corrupt_store_stops_it(self) -> None:
        output = self._deposit(["--publish", "--creator", "Shiroshita, Ryosuke"],
                               expected_exit_code=1)
        self.assertIn("The record is published: ", output)
        self.assertIn('"doi": "10.5281/zenodo.4242"', output)
        self.assertIn(".exactory/deposit.json holds the only local copy of it", output)
        self.assertEqual(self.read_deposit_state()["doi"], "10.5281/zenodo.4242")

    def test_the_corrupt_store_is_noted_once_and_the_deposit_is_direct(self) -> None:
        # A store that exists and does not open can open again later, and the
        # projection export then rewrites the file from a store that never saw
        # this deposit. The command says so on stderr, where it names the file
        # that holds the state instead of a line on the other stream, and exits
        # nonzero.
        stdout_text, stderr_text = self._deposit_on_split_streams(
            ["--creator", "Shiroshita, Ryosuke"], expected_exit_code=1)
        self.assertIn("Managed record skipped (corrupt_state): ", stderr_text)
        # One decision point, so one note: nothing re-opens the store to say it again.
        self.assertEqual(stderr_text.count("Managed record skipped"), 1)
        self.assertEqual(self.requested()[0], ("POST", "https://sandbox.zenodo.org/api/deposit/depositions"))
        self.assertEqual(self.read_deposit_state()["deposition_id"], 4242)
        self.assertIn('"deposition_id": 4242', stdout_text)
        self.assertIn(".exactory/deposit.json holds the only local copy of it", stderr_text)
        self.assertIn("a projection export can replace that file", stderr_text)
        self.assertIn("Copy the state out of that file", stderr_text)
        self.assertNotIn("printed above", stderr_text)


class TestDirectDeposit(fixtures.TestDirectDeposit):
    pass


class TestLegacyWorkspaceDeposit(fixtures.TestLegacyWorkspaceDeposit):
    def test_a_legacy_workspace_replaces_a_deposit_state_symlink_instead_of_following_it(self) -> None:
        elsewhere_path = _link_deposit_state_elsewhere(self.workspace_dir)
        self._deposit(["--creator", "Shiroshita, Ryosuke"])
        self.assertFalse((self.workspace_dir / ".exactory" / "deposit.json").is_symlink())
        self.assertEqual(elsewhere_path.read_text(encoding="utf-8"), "untouched\n")
        self.assertEqual(self.read_deposit_state()["deposition_id"], 4242)

    def test_a_legacy_workspace_uploads_without_a_note(self) -> None:
        # No store means no projection export, so the file this command writes
        # is the record. The command says nothing and succeeds.
        output = self._deposit(["--creator", "Shiroshita, Ryosuke"])
        self.assertNotIn("Managed record skipped", output)
        self.assertNotIn("only local copy", output)
        self.assertEqual(self.requested()[0], ("POST", "https://sandbox.zenodo.org/api/deposit/depositions"))
        self.assertEqual(self.read_deposit_state()["deposition_id"], 4242)
