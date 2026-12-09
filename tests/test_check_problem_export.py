"""Record-backed citation checks use authenticated exports and retained evidence."""

from __future__ import annotations

import contextlib
import copy
import hashlib
import importlib
import io
import json
from unittest.mock import patch

from test_check import _check
from test_research_problem_citation_metadata import CitationMetadataCase
from research_harness import problem_delivery
from research_harness.problem_claims import compute_statement_digest, find_current_statement
from research_harness.evidence import digest
from research_harness.errors import ResearchError


class ProblemExportCitationTests(CitationMetadataCase):
    def setUp(self):
        super().setUp()
        payload = self.payload(fulltext=True)
        payload["evidence"]["authors"] = [self.evidence_span(name, fulltext=True) for name in self.names]
        self.metadata = self.record_metadata(payload)
        records = self.store.snapshot()["records"]
        self.override = dict(id="citation-export", authority="user", gate="post",
                             statement_digest=compute_statement_digest(find_current_statement(records)),
                             recorded_revision=self.store.revision + 1)
        self.put("gate_override", self.override["id"], self.override)
        self.export_revision = self.store.revision
        self.export = self.root / "citation-export"
        self.export.mkdir()
        files, _ = problem_delivery.build_override_projection(
            self.store.snapshot()["records"], self.artifacts, self.override, include_references=True)
        for name, data in files.items():
            (self.export / name).write_bytes(data)
        self.refs = self.export / "citation-refs.json"
        self.out = self.root / "checks" / "report.json"

    def context(self, **options):
        module = importlib.import_module("research_harness.problem_citation_check")
        return module.load_problem_export_context(self.root, self.export, self.refs.read_bytes(), **options)

    def verify(self, context=None, entry=None):
        module = importlib.import_module("research_harness.problem_citation_check")
        if entry is None:
            entry = _check._read_refs_json_entries(self.refs, self.refs.read_text())[0]
        return module.verify_record_citation(self.context() if context is None else context, 1, entry)

    def reexport(self):
        files, _ = problem_delivery.build_override_projection(
            self.store.snapshot()["records"], self.artifacts, self.override, include_references=True)
        for name, data in files.items():
            (self.export / name).write_bytes(data)

    def replace_export_json(self, name, value):
        data = (json.dumps(value, ensure_ascii=False, sort_keys=True, indent=2) + "\n").encode()
        (self.export / name).write_bytes(data)
        manifest_path = self.export / "problem-export.json"
        manifest = json.loads(manifest_path.read_bytes())
        manifest["files"][name] = hashlib.sha256(data).hexdigest()
        manifest_path.write_text(json.dumps(manifest, ensure_ascii=False, sort_keys=True, indent=2) + "\n")

    def lookup(self, *, managed=True, revision=None):
        argv = ["lookup", "--refs-json", str(self.refs), "--out", str(self.out)]
        if managed:
            argv += ["--workspace", str(self.root), "--problem-export", str(self.export)]
        if revision is not None:
            argv += ["--record-revision", str(revision)]
        sink = io.StringIO()
        with patch.object(_check, "_open_url", return_value=(None, None)), \
                contextlib.redirect_stdout(sink), contextlib.redirect_stderr(sink):
            try:
                args = _check._build_parser().parse_args(argv)
                args.handler(args)
                status = 0
            except SystemExit as error:
                status = error.code
        report = json.loads(self.out.read_text()) if self.out.exists() else None
        return status, report, sink.getvalue()

    def test_record_evidence_passes_despite_incomplete_registry_search(self):
        status, report, output = self.lookup()
        self.assertEqual(status, 0, output)
        self.assertEqual(report["entries"][0]["status"], "verified")
        self.assertEqual(report["entries"][0]["verification_basis"], "record")
        self.assertTrue(report["lookup_complete"])
        self.assertTrue(report["ok"])
        self.assertEqual(report["version"], 3)
        self.assertTrue(report["entries"][0]["searches"])
        self.assertTrue(all(not search["complete"] for search in report["entries"][0]["searches"]))

    def test_imported_archive_preserves_its_url_and_unverified_origin(self):
        source_id = self.capture_record["source_id"]
        source = self.store.snapshot()["records"]["source"][source_id]
        archive = "https://web.archive.org/web/20261124010203id_/" + self.version[4:]
        self.put("source", source_id, dict(source, url=archive, capture_method="supplied_file",
                                           imported=True, origin_verified=False))
        payload = self.payload(identifier="archived-metadata", fulltext=True)
        payload["evidence"]["authors"] = [self.evidence_span(name, fulltext=True) for name in self.names]
        self.record_metadata(payload)
        self.reexport()
        status, report, output = self.lookup(revision=self.store.revision)
        self.assertEqual(status, 0, output)
        provenance = report["entries"][0]["record_verification"]["provenance"]
        self.assertEqual(provenance["title"]["source"]["url"], archive)
        self.assertFalse(provenance["title"]["source"]["origin_verified"])
        self.assertIn("The capture was imported or supplied. Its origin remains unverified.", output)

    def test_rehashed_export_edits_are_not_record_authority(self):
        references = json.loads(self.refs.read_bytes())
        references[0]["bibliography"]["title"] += " and an invented result"
        self.replace_export_json("citation-refs.json", references)
        status, report, output = self.lookup()
        self.assertEqual(status, 1, output)
        self.assertFalse(report["ok"])
        self.assertIn("not uniquely bound", report["entries"][0]["detail"])

    def test_exact_title_ordered_authors_and_claimed_year_are_required(self):
        original = _check._read_refs_json_entries(self.refs, self.refs.read_text())[0]
        for field, changed in (("title", self.title + " extra"),
                               ("_authors", ["Ada Lovelace", "Rear Admiral Hopper"]),
                               ("_authors", list(reversed(self.names))), ("year", "2025")):
            with self.subTest(field=field, changed=changed):
                result = self.verify(entry=dict(original, **{field: changed}))
                self.assertNotEqual(result["status"], "verified")
                self.assertIn("differs from the citation metadata selected by this export", result["detail"])

    def test_wrong_locator_and_ambiguous_bindings_fail_closed(self):
        context = self.context()
        context["bindings"][0]["locator"] = "https://example.org/another.pdf"
        self.assertNotEqual(self.verify(context)["status"], "verified")
        context = self.context()
        context["bindings"].append(copy.deepcopy(context["bindings"][0]))
        self.assertNotEqual(self.verify(context)["status"], "verified")

    def test_injected_resolver_cannot_omit_or_duplicate_a_reference(self):
        bindings = self.context()["bindings"]
        for rows in ([], bindings + bindings):
            with self.subTest(rows=len(rows)), self.assertRaises(ResearchError):
                self.context(resolver=lambda records, artifacts, manifest: rows)
        context = self.context(resolver=lambda records, artifacts, manifest: bindings)
        self.assertEqual(self.verify(context)["status"], "verified")

    def test_missing_full_reading_and_stale_metadata_digest_fail(self):
        context = self.context()
        del context["records"]["reading"]["citation-reading"]
        self.assertNotEqual(self.verify(context)["status"], "verified")
        context = self.context()
        context["bindings"][0]["metadata_digest"] = "0" * 64
        self.assertNotEqual(self.verify(context)["status"], "verified")

    def test_missing_or_corrupt_artifact_cannot_reuse_a_cached_success(self):
        status, report, output = self.lookup()
        self.assertEqual(status, 0, output)
        cache = json.loads((self.out.parent / "citation-cache.json").read_bytes())
        self.assertEqual(cache["records"], {})
        entry = _check._read_refs_json_entries(self.refs, self.refs.read_text())[0]
        cache["records"][_check._build_cache_key(entry)] = {
            "title": self.title, "authors": self.names, "year": "", "source": "crossref"}
        cache_path = self.out.parent / "citation-cache.json"
        cache_path.unlink()
        cache_path.write_text(json.dumps(cache))
        artifact = self.root / self.capture_record["text"]["path"]
        for state in ("corrupt", "missing"):
            with self.subTest(state=state):
                if state == "corrupt":
                    artifact.unlink()
                    artifact.write_bytes(b"altered retained evidence")
                else:
                    artifact.unlink()
                status, report, output = self.lookup()
                self.assertEqual(status, 1, output)
                self.assertFalse(report["ok"])
                self.assertIn("missing or invalid", report["entries"][0]["detail"])

    def test_doi_and_arxiv_aliases_receive_no_record_credit(self):
        for alias in ("doi:10.1234/alias", "arxiv:2601.00001v1"):
            with self.subTest(alias=alias):
                context = self.context()
                work = context["records"]["work"][self.version]
                work["aliases"] = [*work.get("aliases", []), alias]
                context["bindings"][0]["work_digest"] = digest(work)
                self.assertIsNone(self.verify(context))

    def test_historical_snapshot_selects_old_metadata_after_append_and_in_place_change(self):
        payload = self.payload(identifier="metadata-later", fulltext=True)
        payload["evidence"]["authors"] = [self.evidence_span(name, fulltext=True) for name in self.names]
        self.record_metadata(payload)
        historical = self.context(revision=self.export_revision)
        self.assertEqual(self.verify(historical)["record_verification"]["metadata_id"], "metadata-1")
        work = self.store.snapshot()["records"]["work"][self.version]
        self.put("work", self.version, dict(work, title="Later in-place work title"))
        historical = self.context(revision=self.export_revision)
        result = self.verify(historical)
        self.assertEqual(result["status"], "verified")
        self.assertEqual(result["record_verification"]["work_digest"], digest(work))
        self.assertEqual(result["record_verification"]["record_revision"], self.export_revision)

    def test_equal_export_bytes_with_different_metadata_require_revision_selection(self):
        payload = self.payload(identifier="metadata-later", fulltext=True)
        payload["evidence"]["authors"] = [self.evidence_span(name, fulltext=True) for name in self.names]
        self.record_metadata(payload)
        with self.assertRaises(ResearchError) as caught:
            self.context()
        self.assertIn("not uniquely bound", caught.exception.message)
        status, report, output = self.lookup(revision=self.export_revision)
        self.assertEqual(status, 0, output)
        self.assertEqual(report["entries"][0]["record_verification"]["metadata_id"], "metadata-1")

    def test_symlinked_export_file_is_not_read_as_authenticated_evidence(self):
        original = self.refs.read_bytes()
        target = self.root / "other-refs.json"
        target.write_bytes(original)
        self.refs.unlink()
        self.refs.symlink_to(target)
        with self.assertRaises(ResearchError):
            self.context()

    def test_unsupported_export_schema_is_an_explicit_association_failure(self):
        manifest_path = self.export / "problem-export.json"
        manifest = json.loads(manifest_path.read_bytes())
        manifest["schema"] = "unsupported-citation-export"
        manifest_path.write_text(json.dumps(manifest))
        with self.assertRaises(ResearchError) as caught:
            self.context()
        self.assertIn("not uniquely bound", caught.exception.message)

    def test_archive_url_requires_recognized_grammar_and_exact_original(self):
        for url in ("https://attacker.invalid/" + self.version[4:],
                    "https://web.archive.org/other/20261124010203/" + self.version[4:],
                    "https://web.archive.org/web/20261124010203/" + self.version[4:] + "?different=1",
                    "https://web.archive.org.evil/web/20261124010203/" + self.version[4:]):
            with self.subTest(url=url):
                context = self.context()
                source = context["records"]["source"][self.capture_record["source_id"]]
                source["url"] = url
                metadata = context["records"]["problem_citation_metadata"]["metadata-1"]
                metadata.pop("provenance")
                context["bindings"][0]["metadata_digest"] = digest(metadata)
                result = self.verify(context)
                self.assertNotEqual(result["status"], "verified")
                self.assertIn("missing or invalid", result["detail"])

    def test_standalone_title_search_and_historical_report_schema_stay_unchanged(self):
        status, report, output = self.lookup(managed=False)
        self.assertEqual(status, 1, output)
        self.assertEqual(report["version"], 2)
        self.assertEqual(report["entries"][0]["status"], "network_error")
        self.assertNotIn("record_verification", report["entries"][0])
        old_bytes = self.out.read_bytes()
        self.context()
        self.assertEqual(self.out.read_bytes(), old_bytes)

    def test_managed_options_require_a_pair_and_the_exact_reference_path(self):
        for options in (["--workspace", str(self.root)], ["--problem-export", str(self.export)],
                        ["--record-revision", "1"]):
            with self.subTest(options=options), contextlib.redirect_stderr(io.StringIO()):
                args = _check._build_parser().parse_args(["lookup", "--refs-json", str(self.refs), *options])
                with self.assertRaises(SystemExit) as caught:
                    args.handler(args)
                self.assertEqual(caught.exception.code, 2)
        elsewhere = self.root / "copied-refs.json"
        elsewhere.write_bytes(self.refs.read_bytes())
        self.refs = elsewhere
        status, _, output = self.lookup()
        self.assertEqual(status, 2, output)
