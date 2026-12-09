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
    def test_an_authorship_record_without_the_key_claims_only_the_deposit(self) -> None:
        _write_authorship_record(self.workspace_dir, json.dumps({"version": 1}))
        self._deposit(["--creator", "Shiroshita, Ryosuke"])
        self._assert_claims_only_the_deposit(self._read_sent_metadata())

    def test_an_unreadable_authorship_record_claims_only_the_deposit(self) -> None:
        # A directory on the record's path makes the read raise, and a read
        # that raises answers the same way every other doubtful input does.
        (self.workspace_dir / ".exactory" / "authorship.json").mkdir()
        self._deposit(["--creator", "Shiroshita, Ryosuke"])
        self._assert_claims_only_the_deposit(self._read_sent_metadata())

    def test_deposit_stays_a_draft_by_default_and_prints_the_deposition_url(self) -> None:
        stdout_text = self._deposit(["--creator", "Shiroshita, Ryosuke"])
        publish_urls = [
            request.full_url for request in self.fake_api.requests
            if request.full_url.endswith("/actions/publish")
        ]
        self.assertEqual(publish_urls, [])
        self.assertIn("deposit/4242", stdout_text)
        # DOIs do not exist yet: the output says they arrive on publish.
        self.assertIn("publish", stdout_text)
        self.assertNotIn("10.5281/zenodo.4242", stdout_text)

    def test_deposit_targets_the_sandbox_by_default(self) -> None:
        self._deposit(["--creator", "Shiroshita, Ryosuke"])
        first_request = self.fake_api.requests[0]
        self.assertTrue(first_request.full_url.startswith("https://sandbox.zenodo.org/api/"))
        self.assertEqual(first_request.get_header("Authorization"), "Bearer sandbox-token")

    def test_deposit_uploads_the_newest_pdf(self) -> None:
        older_pdf = self.workspace_dir / "draft" / "old.pdf"
        older_pdf.write_bytes(b"%PDF-1.4 stale")
        stale_time = time.time() - 1000
        os.utime(older_pdf, (stale_time, stale_time))
        self._deposit(["--creator", "Shiroshita, Ryosuke"])
        upload_urls = [
            request.full_url for request in self.fake_api.requests
            if request.get_method() == "PUT" and "/files/bucket-1/" in request.full_url
        ]
        self.assertEqual(upload_urls, ["https://sandbox.zenodo.org/api/files/bucket-1/paper.pdf"])

    def test_description_opens_with_the_abstract_and_ends_with_the_disclosure(self) -> None:
        self._deposit(["--creator", "Shiroshita, Ryosuke"])
        description = self._read_sent_metadata()["description"]
        self.assertTrue(description.startswith("<p>"))
        self.assertIn("cohort percentiles &amp; bound their error", description)
        self.assertIn("second paragraph", description)
        self.assertLess(
            description.find("second paragraph"),
            description.find(_DEPOSITED_THROUGH_EXACTORY_SENTENCE),
        )
        self.assertTrue(description.endswith("responsible for its content.</p>"))

    def test_every_deposit_marks_the_paper_as_the_default_preview(self) -> None:
        self._deposit(["--creator", "Shiroshita, Ryosuke"])
        read_request = _read_request(self.fake_api.requests, "GET", "/records/4242/draft")
        self.assertEqual(read_request.get_header("Accept"),
                         "application/vnd.inveniordm.v1+json")
        write_request = _read_request(self.fake_api.requests, "PUT", "/records/4242/draft")
        document = json.loads(write_request.data.decode())
        self.assertEqual(document["files"]["default_preview"], "paper.pdf")
        # The whole draft document goes back, so the PUT replaces nothing else.
        self.assertEqual(document["metadata"], {"title": "Cohort Percentiles"})

    def test_metadata_carries_the_contract_fields_and_the_disclosure(self) -> None:
        self._deposit(["--creator", "Shiroshita, Ryosuke", "--creator", "Example, Alice"])
        metadata = self._read_sent_metadata()
        self.assertEqual(metadata["upload_type"], "publication")
        self.assertEqual(metadata["publication_type"], "preprint")
        self.assertEqual(metadata["title"], "Cohort Percentiles")
        self.assertEqual(
            metadata["creators"],
            [{"name": "Shiroshita, Ryosuke"}, {"name": "Example, Alice"}],
        )
        # This workspace holds no authorship record, so the disclosure states
        # only that the deposit went through exactory.ai.
        self.assertIn(_DEPOSITED_THROUGH_EXACTORY_SENTENCE, metadata["description"])

    def test_missing_token_error_names_the_variable(self) -> None:
        del os.environ["ZENODO_SANDBOX_TOKEN"]
        stderr_text = self._deposit(["--creator", "Shiroshita, Ryosuke"], expected_exit_code=2)
        self.assertIn("ZENODO_SANDBOX_TOKEN", stderr_text)
        self.assertEqual(self.fake_api.requests, [])

    def test_production_flag_targets_zenodo_org_with_the_production_token(self) -> None:
        self._deposit(["--production", "--creator", "Shiroshita, Ryosuke"])
        first_request = self.fake_api.requests[0]
        self.assertTrue(first_request.full_url.startswith("https://zenodo.org/api/"))
        self.assertEqual(first_request.get_header("Authorization"), "Bearer production-token")

    def test_sources_archive_uploads_under_the_supplementary_name(self) -> None:
        sources_path = self.workspace_dir / "sources.zip"
        sources_path.write_bytes(b"PK fake zip")
        prepare_manuscript(self.research, sources="sources.zip", stop=True)
        self._deposit(["--creator", "Shiroshita, Ryosuke", "--sources", str(sources_path)])
        upload_urls = [
            request.full_url for request in self.fake_api.requests
            if request.get_method() == "PUT" and "/files/bucket-1/" in request.full_url
        ]
        # 'supplementary' sorts after 'paper', so the paper stays first in the
        # record's alphabetical file list.
        self.assertIn(
            "https://sandbox.zenodo.org/api/files/bucket-1/supplementary-sources.zip",
            upload_urls,
        )

    def test_the_pdf_uploads_under_the_fixed_name_paper_pdf(self) -> None:
        (self.workspace_dir / "draft" / "paper.pdf").rename(
            self.workspace_dir / "draft" / "main.pdf"
        )
        prepare_manuscript(self.research, pdf="draft/main.pdf", stop=True)
        self._deposit(["--creator", "Shiroshita, Ryosuke"])
        upload_urls = [
            request.full_url for request in self.fake_api.requests
            if request.get_method() == "PUT" and "/files/bucket-1/" in request.full_url
        ]
        self.assertEqual(upload_urls, ["https://sandbox.zenodo.org/api/files/bucket-1/paper.pdf"])

    def test_the_readonly_record_the_hook_writes_is_the_record_deposit_reads(self) -> None:
        """Run the real hook on a paper source, then deposit. The hook and this
        command name the same file and the same key from two files, so a rename
        on one side alone lands here instead of in a Zenodo record."""
        paper_source_path = self.workspace_dir / "draft" / "paper.tex"
        paper_source_path.write_text("\\section{Results}\n")
        subprocess.run(
            [sys.executable, str(_AUTHORSHIP_RECORDER_SCRIPT_PATH)],
            input=json.dumps({
                "tool_name": "Write",
                "tool_input": {"file_path": str(paper_source_path)},
                "cwd": str(self.workspace_dir),
            }),
            text=True, capture_output=True, check=True,
        )
        from test_native_writers import assert_rejects_direct_writes
        assert_rejects_direct_writes(self, self.workspace_dir / ".exactory/authorship.json")
        self._deposit(["--creator", "Shiroshita, Ryosuke"])
        metadata = self._read_sent_metadata()
        self.assertIn(_WRITTEN_BY_EXACTORY_SENTENCE, metadata["description"])
        self.assertEqual(metadata["keywords"], [_WRITTEN_BY_EXACTORY_KEYWORD])
