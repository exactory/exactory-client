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
    def test_a_published_direct_deposit_writes_the_dois(self) -> None:
        output = self._deposit(["--publish", "--creator", "Shiroshita, Ryosuke"])
        state = self.read_deposit_state()
        self.assertEqual(state["doi"], "10.5281/zenodo.4242")
        self.assertEqual(state["concept_doi"], "10.5281/zenodo.4241")
        self.assertIn("records/4242", state["record_url"])
        # The combined stream holds the skip note, the publish line, then the state JSON.
        self.assertIn("The record is published: ", output)
        self.assertIn('"doi": "10.5281/zenodo.4242"', output)

    def test_a_refused_creation_states_the_status_without_advice(self) -> None:
        # A 4xx is the server's decision on the request it read: it created nothing.
        self.fake_api = _StatusErrorZenodoApi("/deposit/depositions", 400)
        _draft._open_url = self.fake_api
        output = self._deposit(["--publish", "--creator", "Shiroshita, Ryosuke"], expected_exit_code=1)
        self.assertIn("The Zenodo API returned HTTP 400.\nthe gateway answered\n", output)
        self.assertNotIn("may have created a draft deposition", output)
        self.assertNotIn("Then run the command again", output)

    def test_a_refused_publish_of_a_new_version_says_that_a_second_run_reads_back_its_draft(self) -> None:
        self._deposit(["--publish", "--creator", "Shiroshita, Ryosuke"])
        self.fake_api = _FailingRequestZenodoApi("POST", "/deposit/depositions/4343/actions/publish", lambda request:
                                                 urllib.error.HTTPError(request.full_url, 400, "Bad Request", {},
                                                                        io.BytesIO(b"the API refused it")))
        _draft._open_url = self.fake_api

        _, stderr_text = self._deposit_on_split_streams(
            ["--new-version", "--publish", "--creator", "Shiroshita, Ryosuke"], expected_exit_code=1)

        self.assertTrue(stderr_text.endswith(
            "Deposition 4343 of this run stays a draft on Zenodo: https://sandbox.zenodo.org/api/deposit/4343. Run the"
            " same command again with --new-version. It reads deposition 4343 back first. It continues a draft only"
            " when its record carries a concept DOI, and never publishes a second record.\n"), stderr_text)
        # What the advice says a second run does is what it does.
        self.fake_api = _FakeZenodoApi()
        _draft._open_url = self.fake_api
        self._deposit(["--new-version", "--publish", "--creator", "Shiroshita, Ryosuke"])
        self.assertEqual(self.requested()[0], ("GET", "https://sandbox.zenodo.org/api/deposit/depositions/4343"))
        self.assertFalse(any(url.endswith("/actions/newversion") for _, url in self.requested()))

    def test_a_refused_record_replaces_a_deposit_state_symlink_instead_of_following_it(self) -> None:
        elsewhere_path = _link_deposit_state_elsewhere(self.workspace_dir)
        with _refuse_the_direct_deposit_record_through_the_wait():
            self._deposit(["--publish", "--creator", "Shiroshita, Ryosuke"], expected_exit_code=1)
        self.assertFalse((self.workspace_dir / ".exactory" / "deposit.json").is_symlink())
        self.assertEqual(elsewhere_path.read_text(encoding="utf-8"), "untouched\n")
        self.assertEqual(self.read_deposit_state()["doi"], "10.5281/zenodo.4242")

    def test_a_second_run_after_a_failure_after_the_creation_creates_another_draft(self) -> None:
        # What the advice says a second run does is what it does.
        self.fake_api = _FailingRequestZenodoApi("PUT", "/files/bucket-1/paper.pdf", lambda request: OSError("reset"))
        _draft._open_url = self.fake_api
        self._deposit(["--publish", "--creator", "Shiroshita, Ryosuke"], expected_exit_code=1)
        self.fake_api = _FakeZenodoApi()
        _draft._open_url = self.fake_api
        self._deposit(["--publish", "--creator", "Shiroshita, Ryosuke"])
        self.assertEqual(self.requested()[0], ("POST", "https://sandbox.zenodo.org/api/deposit/depositions"))

    def test_a_server_error_on_the_publish_names_the_record_instead_of_a_second_run(self) -> None:
        # A 5xx settles the publish no more than a lost response does: Zenodo
        # can have published the record behind the gateway that answered.
        self.fake_api = _StatusErrorZenodoApi("/actions/publish", 502)
        _draft._open_url = self.fake_api
        output = self._deposit(["--publish", "--creator", "Shiroshita, Ryosuke"],
                               expected_exit_code=1)
        self.assertIn("Deposition 4242 is open on Zenodo:", output)
        self.assertIn("The Zenodo API returned HTTP 502.", output)
        self.assertIn("The server states no outcome for this request.", output)
        self.assertIn("Deposition 4242 may be published already.", output)
        self.assertNotIn("Then run the command again", output)

    def test_a_sources_path_that_is_a_directory_is_refused_before_any_request(self) -> None:
        directory_path = self.workspace_dir / "draft" / "sources-directory"
        directory_path.mkdir()
        stderr_text = self._deposit(["--sources", str(directory_path), "--creator", "Shiroshita, Ryosuke"],
                                    expected_exit_code=2)
        self.assertIn("cannot read the file", stderr_text)
        self.assertEqual(self.fake_api.requests, [])

    def test_a_store_that_refuses_the_record_names_the_only_local_copy_and_stops(self) -> None:
        with _refuse_the_direct_deposit_record_through_the_wait():
            output = self._deposit(["--publish", "--creator", "Shiroshita, Ryosuke"],
                                   expected_exit_code=1)
        # The DOI reaches the user before the command reports the refused record.
        self.assertIn("The record is published: ", output)
        self.assertIn('"doi": "10.5281/zenodo.4242"', output)
        self.assertIn("Managed record skipped (store_busy): ", output)
        self.assertIn(".exactory/deposit.json holds the only local copy of it", output)
        self.assertEqual(self.read_deposit_state()["doi"], "10.5281/zenodo.4242")
        # The store kept no deposit, which is why the file is not durable.
        self.assertNotIn("deposit", Store(self.workspace_dir).snapshot()["records"].get("workspace", {}))

    def test_a_tarball_keeps_its_archive_suffix_in_the_supplementary_name(self) -> None:
        sources_path = self.workspace_dir / "code.tar.gz"
        sources_path.write_bytes(b"\x1f\x8b\x08\x00fake tarball")
        self._deposit(["--creator", "Shiroshita, Ryosuke", "--sources", str(sources_path)])
        self.assertEqual(self._read_upload_body("supplementary-sources.tar.gz"),
                         sources_path.read_bytes())

    def test_an_abstract_file_that_is_not_utf8_is_refused_before_any_request(self) -> None:
        (self.workspace_dir / "draft" / "abstract.txt").write_bytes(b"R\xe9sum\xe9 of the paper\n")
        stderr_text = self._deposit(["--creator", "Shiroshita, Ryosuke"], expected_exit_code=2)
        self.assertIn("as UTF-8 text", stderr_text)
        self.assertEqual(self.fake_api.requests, [])

    def test_an_abstract_path_that_is_a_directory_is_refused_before_any_request(self) -> None:
        (self.workspace_dir / "draft" / "abstract-directory").mkdir()
        stderr_text = _run_draft_command(
            ["deposit", "--abstract-file", "draft/abstract-directory",
             "--creator", "Shiroshita, Ryosuke"],
            2, self,
        )
        self.assertIn("as UTF-8 text", stderr_text)
        self.assertEqual(self.fake_api.requests, [])

    def test_an_unready_workspace_notes_the_skip_and_uploads(self) -> None:
        output = self._deposit(["--creator", "Shiroshita, Ryosuke"])
        self.assertIn("Managed record skipped (readiness_required): ", output)
        self.assertEqual(self.requested()[0], ("POST", "https://sandbox.zenodo.org/api/deposit/depositions"))
        self.assertIn(("PUT", "https://sandbox.zenodo.org/api/files/bucket-1/paper.pdf"), self.requested())
        self.assertIn(("PUT", "https://sandbox.zenodo.org/api/deposit/depositions/4242"), self.requested())
        self.assertIn(("PUT", "https://sandbox.zenodo.org/api/records/4242/draft"), self.requested())
        state = self.read_deposit_state()
        self.assertEqual(state["environment"], "sandbox")
        self.assertEqual(state["deposition_id"], 4242)
        self.assertIn("deposit/4242", state["draft_url"])
        self.assertNotIn("doi", state)

    def test_every_failure_after_the_creation_names_the_draft_of_this_run(self) -> None:
        # The draft exists from the creation on, whatever the later failure is, and a second run creates another one.
        # The message goes to stderr, which is the stream that some callers read alone.
        advice = _build_fresh_draft_advice(4242, "https://sandbox.zenodo.org/api/deposit/4242")
        for method, url_suffix in (("PUT", "/files/bucket-1/paper.pdf"), ("PUT", "/deposit/depositions/4242"),
                                   ("GET", "/records/4242/draft"), ("PUT", "/records/4242/draft")):
            for label, build_error, lead in _REQUEST_FAILURES:
                with self.subTest(step=f"{method} {url_suffix}", failure=label):
                    self.fake_api = _FailingRequestZenodoApi(method, url_suffix, build_error)
                    _draft._open_url = self.fake_api

                    stdout_text, stderr_text = self._deposit_on_split_streams(
                        ["--publish", "--creator", "Shiroshita, Ryosuke"], expected_exit_code=1)

                    self.assertIn("Deposition 4242 is open on Zenodo:", stdout_text)
                    self.assertTrue(stderr_text.endswith(f"{lead}{advice}\n"), stderr_text)
                    self.assertNotIn("Then run the command again", stderr_text)

    def test_the_deposition_id_and_its_draft_url_reach_the_user_before_the_publish(self) -> None:
        # The publish response can be lost, and a second run publishes a second
        # permanent record. The user reads the record's id first, so the
        # created record stays findable.
        self.fake_api = _StdoutRecordingZenodoApi()
        _draft._open_url = self.fake_api
        self._deposit(["--publish", "--creator", "Shiroshita, Ryosuke"])
        self.assertIn("Deposition 4242 is open on Zenodo:"
                      " https://sandbox.zenodo.org/api/deposit/4242",
                      self.fake_api.printed_before_publish)

    def test_the_direct_metadata_carries_the_disclosure(self) -> None:
        self._deposit(["--creator", "Shiroshita, Ryosuke"])
        metadata_request = _read_request(self.fake_api.requests, "PUT",
                                         "/deposit/depositions/4242")
        metadata = json.loads(metadata_request.data.decode())["metadata"]
        self.assertEqual(metadata["title"], "Cohort Percentiles")
        self.assertEqual(metadata["creators"], [{"name": "Shiroshita, Ryosuke"}])
        self.assertIn(_DEPOSITED_THROUGH_EXACTORY_SENTENCE, metadata["description"])
        self.assertNotIn("keywords", metadata)

    def test_the_paper_upload_carries_the_bytes_of_the_pdf(self) -> None:
        """The upload body is the file on disk. A PUT that names paper.pdf and
        sends nothing leaves an empty paper on a permanent record."""
        self._deposit(["--creator", "Shiroshita, Ryosuke"])
        self.assertEqual(self._read_upload_body("paper.pdf"),
                         (self.workspace_dir / "draft" / "paper.pdf").read_bytes())

    def test_the_sources_upload_carries_the_bytes_of_the_archive(self) -> None:
        sources_path = self.workspace_dir / "sources.zip"
        with zipfile.ZipFile(sources_path, "w") as archive:
            archive.writestr("main.tex", "\\documentclass{article}\n")
        self._deposit(["--creator", "Shiroshita, Ryosuke", "--sources", str(sources_path)])
        self.assertEqual(self._read_upload_body("supplementary-sources.zip"),
                         sources_path.read_bytes())

    def test_the_store_records_the_direct_deposit_so_an_export_keeps_it(self) -> None:
        from research_harness.integration import export_workspace
        self._deposit(["--publish", "--creator", "Shiroshita, Ryosuke"])
        written = self.read_deposit_state()
        store = Store(self.workspace_dir)
        self.assertEqual(store.snapshot()["records"]["workspace"]["deposit"], written)
        self.assertNotIn("publication_receipt", store.snapshot()["records"])
        export_workspace(store)
        self.assertEqual(self.read_deposit_state(), written)
