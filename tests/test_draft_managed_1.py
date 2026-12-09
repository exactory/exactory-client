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
    def test_a_blank_abstract_file_is_refused_before_any_request(self) -> None:
        (self.workspace_dir / "draft" / "abstract.txt").write_text(" \n\n")
        stderr_text = self._deposit(
            ["--creator", "Shiroshita, Ryosuke"], expected_exit_code=2
        )
        self.assertIn("abstract", stderr_text)
        self.assertEqual(self.fake_api.requests, [])

    def test_a_malformed_authorship_record_claims_only_the_deposit(self) -> None:
        _write_authorship_record(self.workspace_dir, "this file is not JSON at all")
        self._deposit(["--creator", "Shiroshita, Ryosuke"])
        self._assert_claims_only_the_deposit(self._read_sent_metadata())

    def test_a_missing_abstract_file_is_refused_before_any_request(self) -> None:
        stderr_text = _run_draft_command(
            ["deposit", "--abstract-file", "draft/nothing-here.txt",
             "--creator", "Shiroshita, Ryosuke"],
            2, self,
        )
        self.assertIn("nothing-here.txt", stderr_text)
        self.assertEqual(self.fake_api.requests, [])

    def test_a_pdf_from_outside_the_draft_tree_moves_the_deposit_to_the_direct_path(self) -> None:
        _write_authorship_record(self.workspace_dir, _AGENT_WROTE_THE_PAPER_RECORD_TEXT)
        outside = self._write_pdf_outside_the_workspace()
        self.assertFalse(_draft._has_exactory_authorship_evidence(outside))
        output = self._deposit(["--creator", "Shiroshita, Ryosuke", "--pdf", str(outside)])
        self.assertIn("Managed record skipped (publication_artifact_mismatch): ", output)
        self.assertEqual(self.fake_api.requests[0].get_method(), "POST")
        self.assertNotIn("publication_receipt", Store(self.workspace_dir).snapshot()["records"])

    def test_a_pdf_symlinked_out_of_the_draft_tree_moves_the_deposit_to_the_direct_path(self) -> None:
        _write_authorship_record(self.workspace_dir, _AGENT_WROTE_THE_PAPER_RECORD_TEXT)
        paper_path = self.workspace_dir / "draft" / "paper.pdf"
        paper_path.unlink()
        paper_path.symlink_to(self._write_pdf_outside_the_workspace())
        self.assertFalse(_draft._has_exactory_authorship_evidence(paper_path))
        output = self._deposit(["--creator", "Shiroshita, Ryosuke"])
        self.assertIn("Managed record skipped (", output)
        self.assertEqual(self.fake_api.requests[0].get_method(), "POST")
        self.assertNotIn("publication_receipt", Store(self.workspace_dir).snapshot()["records"])

    def test_a_ready_study_writes_the_publication_receipt(self) -> None:
        output = self._deposit(["--publish", "--creator", "Shiroshita, Ryosuke"])
        self.assertNotIn("Managed record skipped", output)
        receipts = Store(self.workspace_dir).snapshot()["records"]["publication_receipt"]
        self.assertEqual(len(receipts), 1)
        self.assertEqual(next(iter(receipts.values()))["doi"], "10.5281/zenodo.4242")

    def test_a_recorded_agent_write_names_exactory_as_the_writer(self) -> None:
        _write_authorship_record(self.workspace_dir, _AGENT_WROTE_THE_PAPER_RECORD_TEXT)
        self._deposit(["--creator", "Shiroshita, Ryosuke"])
        metadata = self._read_sent_metadata()
        description = metadata["description"]
        self.assertIn(_WRITTEN_BY_EXACTORY_SENTENCE, description)
        self.assertNotIn("AI assistance", description)
        # assertEqual rather than assertIn, so a second keyword added to the
        # record fails this test.
        self.assertEqual(metadata["keywords"], [_WRITTEN_BY_EXACTORY_KEYWORD])
        # The disclosure still closes the description, after the abstract.
        self.assertLess(
            description.find("second paragraph"),
            description.find(_WRITTEN_BY_EXACTORY_SENTENCE),
        )
        self.assertTrue(description.endswith("responsible for its content.</p>"))

    def test_a_tarball_keeps_its_archive_suffix_in_the_supplementary_name(self) -> None:
        sources_path = self.workspace_dir / "code.tar.gz"
        sources_path.write_bytes(b"fake tarball")
        prepare_manuscript(self.research, sources="code.tar.gz", stop=True)
        self._deposit(["--creator", "Shiroshita, Ryosuke", "--sources", str(sources_path)])
        upload_urls = [
            request.full_url for request in self.fake_api.requests
            if request.get_method() == "PUT" and "/files/bucket-1/" in request.full_url
        ]
        self.assertIn(
            "https://sandbox.zenodo.org/api/files/bucket-1/supplementary-sources.tar.gz",
            upload_urls,
        )

    def test_a_truthy_non_boolean_authorship_value_claims_only_the_deposit(self) -> None:
        # 1 is truthy and it also equals True, so this value fails both a
        # truthiness read and an == True read. Only "is True" answers False.
        _write_authorship_record(self.workspace_dir, json.dumps({"written_by_exactory": 1}))
        self._deposit(["--creator", "Shiroshita, Ryosuke"])
        self._assert_claims_only_the_deposit(self._read_sent_metadata())

    def test_a_workspace_without_an_authorship_record_claims_only_the_deposit(self) -> None:
        self.assertFalse((self.workspace_dir / ".exactory" / "authorship.json").exists())
        self._deposit(["--creator", "Shiroshita, Ryosuke"])
        self._assert_claims_only_the_deposit(self._read_sent_metadata())

    def test_an_abstract_with_crlf_line_endings_describes_the_record_as_the_pinned_bytes_do(self) -> None:
        """A Windows abstract reaches Zenodo with the description the pinned
        bytes produce, the one 0.39.x sent. The description is part of the
        deposit intent's fingerprint, so a description that differs by the line
        endings alone stops an interrupted 0.39.x deposit from resuming and
        creates a second record."""
        abstract_path = self.workspace_dir / "draft" / "abstract.txt"
        abstract_path.write_bytes(b"We predict cohort percentiles & bound their error.\r\n\r\n"
                                  b"A second paragraph states the limits.\r\n")
        prepare_manuscript(self.research, stop=True)
        self._deposit(["--creator", "Shiroshita, Ryosuke"])
        description = self._read_sent_metadata()["description"]
        pinned_text = _read_pinned_abstract_bytes(self.workspace_dir).decode("utf-8").strip()
        self.assertEqual(description,
                         _draft._build_deposit_metadata("Cohort Percentiles", ["Shiroshita, Ryosuke"],
                                                        pinned_text, False)["description"])
        # Both paragraphs reach the record. A CRLF file holds no "\n\n", which
        # is the paragraph separator, so they arrive as one paragraph, exactly
        # as they did when the bundle's bytes fed the description.
        self.assertIn("<p>We predict cohort percentiles &amp; bound their error."
                      " A second paragraph states the limits.</p>", description)

    def test_an_authorship_record_of_the_wrong_type_claims_only_the_deposit(self) -> None:
        _write_authorship_record(self.workspace_dir, json.dumps(["written_by_exactory"]))
        self._deposit(["--creator", "Shiroshita, Ryosuke"])
        self._assert_claims_only_the_deposit(self._read_sent_metadata())

    def test_an_authorship_record_turned_off_claims_only_the_deposit(self) -> None:
        # The value decides, not the file's presence, so a person who sets the
        # record to false turns the claim off.
        _write_authorship_record(self.workspace_dir,
                                 json.dumps({"written_by_exactory": False}))
        self._deposit(["--creator", "Shiroshita, Ryosuke"])
        self._assert_claims_only_the_deposit(self._read_sent_metadata())
