"""Edition-bound citation controls use synthetic local evidence only."""
from __future__ import annotations

import unittest

from research_harness.problem_evidence import find_citation_locator


class Principle4Tests(unittest.TestCase):
    def test_exact_arxiv_locator_is_not_displaced_by_unrelated_doi(self):
        work = {"id": "arxiv:2412.17679v3",
                "aliases": ["doi:10.1007/s40590-025-00844-3"]}
        self.assertEqual(find_citation_locator(work, []), "2412.17679v3")

import copy
import hashlib
from pathlib import Path
import json

from research_harness import acquisition, problem_claims, problem_delivery
from research_harness.evidence import digest
from research_harness.errors import ResearchError
from research_harness.integration import pin_artifact
from research_harness.literature import import_bundle
from research_harness.reading import record_reading
from research_fixtures import atom, client, crossref, entry, json_response
from test_research_problem_claims import ProblemCase
from test_research_problem_assessment import build_assessment
import test_gate_override as override_fixtures

POLICY = "edition-bound-v1"
DOI = "doi:10.1234/synthetic-journal"
PASSAGE = "The exact cited material includes a Unicode bound: n ≤ 7."


class EditionCase(override_fixtures.OverrideCommandMixin, ProblemCase):
    """All source and registry bytes in this fixture are explicitly synthetic."""

    def setUp(self):
        super().setUp()
        self.initialize_problem()
        self.statement = self.select_statement()
        self.write_instruction()
        self.version = self.metadata(1, version=3)
        records = self.store.snapshot()["records"]
        self.put("work", self.version, dict(records["work"][self.version],
            aliases=["doi:10.1234/unrelated"], title="Synthetic preprint title",
            authors=["Preprint A", "Preprint B", "Preprint C", "Preprint D"], year="2024"))
        self.capture_record = self.capture(self.version, body=PASSAGE + " References: none.")
        bundle = self.bundle(self.version, self.capture_record, bundle_id="preprint-bundle")
        self.mutate(import_bundle, bundle)
        self.mutate(record_reading, self.full_note(bundle, "preprint-reading"))
        self.item = dict(kind="reading", version_id=self.version, reading_id="preprint-reading")
        self.mutate(problem_claims.record_value, self.build_value([self.item]))
        self.record_override(self.build_override(gate="post"))

    def records(self):
        return self.store.snapshot()["records"]

    def reading(self, records=None):
        return (self.records() if records is None else records)["reading"]["preprint-reading"]

    def projection(self, records=None, **options):
        records = self.records() if records is None else records
        return problem_delivery.build_override_projection(records, self.artifacts,
            problem_delivery.find_post_override(records), citation_spec={"first": [], "versions": []},
            authority={"override_ids": [], "conditions": [], "evaluated_at_revision": self.store.revision},
            citation_policy=POLICY, citation_snapshot_revision=self.store.revision, **options)

    def registry(self, identifier=DOI, *, title="Synthetic corrected journal title", year=None):
        message = dict(crossref()["message"], DOI=identifier[4:], title=[title],
                       author=[{"name": "Journal Z"}, {"name": "Journal Y"}])
        for key in ("published", "published-print", "published-online", "issued", "created"):
            message.pop(key, None)
        if year is not None:
            message["published"] = {"date-parts": [[year]]}
        raw = json.dumps({"message": message}).encode()
        http, _, _ = client([json_response(json.loads(raw))])
        self.sequence += 1
        acquisition.acquire_work(self.store, identifier, provider="crossref", http=http,
            expected_revision=self.store.revision, request_id="synthetic-registry-" + str(self.sequence))
        return raw

    def add_journal(self, identifier=DOI, passage=PASSAGE, *, year=None):
        self.registry(identifier, year=year)
        text = passage + "\n" + identifier + "\nReferences: none."
        http, _, _ = client([(200, {"Content-Type": "text/html"},
            ("<article><section class=\"article-body\"><p>" + text + "</p></section></article>").encode())])
        self.sequence += 1
        capture = acquisition.acquire_fulltext(self.store, identifier, "https://example.org/synthetic/" + identifier[4:],
            http=http, expected_revision=self.store.revision, request_id="synthetic-journal-" + str(self.sequence))["capture"]
        bundle = self.bundle(identifier, capture, bundle_id="synthetic-journal-" + str(self.sequence))
        self.mutate(import_bundle, bundle)
        note_id = "journal-reading-" + str(self.sequence)
        self.mutate(record_reading, self.full_note(bundle, note_id))
        return note_id

    def material(self, records, reading_id, quote):
        reading = records["reading"][reading_id]
        work = records["work"][reading["version_id"]]
        bundle = records["source_bundle"][reading["bundle_id"]]
        source = records["source"][bundle["source_id"]]
        capture = next(row for row in work["fulltexts"] if row["source_id"] == source["id"])
        link = self.link(work["id"], source["id"], capture["text"], quote, kind="span")
        link["locator"].pop("excerpt", None)
        return dict(version_id=work["id"], work_digest=digest(work), reading_id=reading_id,
            reading_digest=digest(reading), bundle_id=bundle["id"], bundle_record_digest=digest(bundle),
            source_id=source["id"], source_digest=digest(source), capture_digest=digest(capture),
            original_sha256=capture["original"]["sha256"], extraction_sha256=capture["text"]["sha256"],
            material=link)

    def witness(self, journal_id, *, journal_quote=PASSAGE):
        records = self.records()
        journal = self.material(records, journal_id, journal_quote)
        assertion = next(row for row in records["work_assertion"].values() if row["id"] == journal["version_id"])
        source = records["source"][assertion["source_id"]]
        identifier_link = self.link(journal["version_id"], journal["source_id"], journal["material"]["artifact"],
                                    journal["version_id"], kind="span")
        identifier_link["locator"].pop("excerpt", None)
        return dict(schema="exactory-publication-correspondence-v1", statement_id=self.statement["id"],
            statement_digest=problem_claims.compute_statement_digest(self.statement),
            relationship_kind="journal_supports_identical_cited_material",
            acquired=self.material(records, "preprint-reading", PASSAGE), journal=journal,
            journal_identifier=journal["version_id"], journal_identifier_link=identifier_link,
            journal_metadata=dict(assertion_id=assertion["assertion_id"], assertion_digest=digest(assertion),
                source_id=source["id"], source_digest=digest(source), response_sha256=source["response"]["sha256"]),
            cited_text_sha256=hashlib.sha256(PASSAGE.encode()).hexdigest())

    def select_witnesses(self, witnesses):
        references = []
        for index, witness in enumerate(witnesses):
            slug = "synthetic-" + str(index)
            path = "context/publication-correspondence/" + slug + ".json"
            (self.root / path).parent.mkdir(parents=True, exist_ok=True)
            (self.root / path).write_text(json.dumps(witness, ensure_ascii=False))
            result = self.mutate(pin_artifact, dict(id="publication-correspondence:" + slug,
                path=path, media_type="application/json"))["result"]
            references.append(dict(kind="record", record_kind="local_artifact", id=result["id"], digest=digest(result)))
        assessment = build_assessment(self.statement)
        assessment["items"]["A1"]["evidence"] = references
        self.mutate(problem_claims.record_assessment, assessment)
        return references


class EditionSelectionTests(EditionCase):
    def test_unrelated_doi_with_and_without_registry_never_selects_another_edition(self):
        for captured in (False, True):
            with self.subTest(captured=captured):
                if captured:
                    self.registry("doi:10.1234/unrelated", title="Synthetic unrelated title")
                for use_registry in (False, True):
                    files, manifest = self.projection(use_registry=use_registry)
                    self.assertEqual(json.loads(files["citations.json"]), [{"citation":
                        "A. Researcher. An authored example. 2026", "locator": "2601.00001v3"}])
                    self.assertEqual(manifest["citation_bindings"][0]["selected"]["version_id"], self.version)
                    self.assertIsNone(manifest["citation_bindings"][0]["correspondence"])

    def test_ordinary_and_override_v5_share_identity_independent_of_registry_flag(self):
        records = self.records()
        records["problem_decision"] = {"post": dict(id="post", action="post", recorded_revision=1)}
        ordinary, manifest = problem_delivery.build_projection(records, self.artifacts,
            citation_policy=POLICY, citation_snapshot_revision=self.store.revision)
        override, other = self.projection(records)
        self.assertEqual(manifest["schema"], "exactory-problem-export-v5")
        for name in ("citations.json", "citation-refs.json"):
            self.assertEqual(ordinary[name], override[name])
        self.assertEqual(manifest["citation_bindings"], other["citation_bindings"])

    def test_synthetic_authenticated_journal_accepts_changed_title_and_byline_without_borrowing_year(self):
        journal_id = self.add_journal()
        refs = self.select_witnesses([self.witness(journal_id)])
        files, manifest = self.projection()
        self.assertEqual(json.loads(files["citations.json"]), [{"citation":
            "Journal Z, Journal Y. Synthetic corrected journal title", "locator": DOI[4:]}])
        binding = manifest["citation_bindings"][0]
        self.assertEqual(binding["selected"]["reading_id"], journal_id)
        self.assertNotIn("year", binding["metadata"])
        self.assertEqual(binding["correspondence_witnesses"], refs)
        validation = binding["correspondence"]["evidence"]
        self.assertEqual(binding["correspondence"]["digest"], digest(validation))
        self.assertEqual(len(validation["checked_artifacts"]), 6)
        self.assertEqual(len(validation["checked_records"]), 13)
        self.assertIsNone(binding["metadata"]["metadata_id"])
        self.assertIsInstance(binding["metadata"]["registry_revision"], int)

    def test_explicit_exact_version_suppresses_journal_substitution(self):
        journal_id = self.add_journal(year=2025)
        self.select_witnesses([self.witness(journal_id)])
        from research_harness.problem_evidence import project_override_citations
        projected = project_override_citations(self.records(), self.artifacts,
            {"first": [], "versions": [{"work_id": "arxiv:2601.00001", "version_id": self.version}]},
            citation_policy=POLICY)
        self.assertEqual(projected["citations"][0]["locator"], "2601.00001v3")

    def test_v2_without_claim_role_cannot_replace_v3(self):
        version = self.metadata(1, version=2)
        capture = self.capture(version, body="An earlier version without the cited material. References: none.")
        bundle = self.bundle(version, capture, bundle_id="v2-bundle")
        self.mutate(import_bundle, bundle)
        self.mutate(record_reading, self.full_note(bundle, "v2-reading"))
        from research_harness.problem_evidence import project_override_citations
        spec = {"first": [], "versions": [{"work_id": "arxiv:2601.00001", "version_id": version}]}
        self.assert_error("invalid_input", lambda: project_override_citations(
            self.records(), self.artifacts, spec, citation_policy=POLICY))
        self.mutate(problem_claims.record_value, self.build_value(
            [dict(kind="reading", version_id=version, reading_id="v2-reading")], identifier="v2-value"))
        projected = project_override_citations(self.records(), self.artifacts, spec, citation_policy=POLICY)
        self.assertEqual(projected["citations"][0]["locator"], "2601.00001v2")

    def test_missing_exact_registry_uses_exact_work_and_capture_advice(self):
        records = self.records()
        records["work_assertion"] = {}
        files, manifest = self.projection(records)
        self.assertEqual(json.loads(files["citations.json"])[0], {"citation":
            "Preprint A, Preprint B, Preprint C, Preprint D. Synthetic preprint title. 2024", "locator": "2601.00001v3"})
        self.assertIn('arxiv:2601.00001v3', manifest["missing_registry_citations"][0]["capture_command"])

    def test_native_doi_uses_its_own_identity(self):
        journal_id = self.add_journal(year=2025)
        from research_harness.problem_citation_editions import resolve_citation_identity
        records = self.records()
        identity = resolve_citation_identity(records, self.artifacts, records["reading"][journal_id])
        self.assertEqual(identity["locator"], DOI[4:])
        self.assertEqual(identity["metadata"]["year"], "2025")


class CorrespondenceIntegrityTests(EditionCase):
    def test_inapplicable_and_unsupported_candidates_fall_back(self):
        journal_id = self.add_journal(passage="A different synthetic cited passage.")
        witness = self.witness(journal_id, journal_quote="A different synthetic cited passage.")
        self.select_witnesses([witness])
        files, _ = self.projection()
        self.assertEqual(json.loads(files["citations.json"])[0]["locator"], "2601.00001v3")

    def test_claimed_record_and_capture_hashes_fail_closed(self):
        journal_id = self.add_journal()
        base = self.witness(journal_id)
        from research_harness.problem_citation_metadata import validate_publication_correspondence
        for key in ("work_digest", "reading_digest", "bundle_record_digest", "source_digest", "capture_digest",
                    "original_sha256", "extraction_sha256"):
            with self.subTest(key=key):
                witness = copy.deepcopy(base)
                witness["journal"][key] = "0" * 64
                artifact = self.artifacts.put(json.dumps(witness).encode(), "application/json")
                records = self.records()
                local = dict(id="publication-correspondence:damaged", path="context/publication-correspondence/damaged.json",
                    media_type="application/json", artifact=artifact, scientific_validation=False)
                records.setdefault("local_artifact", {})[local["id"]] = local
                reference = dict(kind="record", record_kind="local_artifact", id=local["id"], digest=digest(local))
                assessment = dict(build_assessment(self.statement), recorded_revision=self.store.revision)
                assessment["items"]["A1"]["evidence"] = [reference]
                records["problem_assessment"] = {assessment["id"]: assessment}
                self.assert_error("problem_publication_correspondence_unbound", lambda:
                    validate_publication_correspondence(records, self.artifacts, reference, reading=self.reading(records)))

    def test_duplicate_witnesses_do_not_create_ambiguity(self):
        journal_id = self.add_journal()
        witness = self.witness(journal_id)
        self.select_witnesses([witness, witness])
        files, manifest = self.projection()
        self.assertEqual(json.loads(files["citations.json"])[0]["locator"], DOI[4:])
        self.assertEqual(len(manifest["citation_bindings"][0]["correspondence_witnesses"]), 2)

    def test_distinct_eligible_journals_are_ambiguous(self):
        first = self.add_journal()
        second = self.add_journal("doi:10.1234/synthetic-second")
        self.select_witnesses([self.witness(first), self.witness(second)])
        files, _ = self.projection()
        self.assertEqual(json.loads(files["citations.json"])[0]["locator"], "2601.00001v3")

    def test_unsigned_or_incomplete_journal_is_unsupported(self):
        journal_id = self.add_journal()
        witness = self.witness(journal_id)
        self.select_witnesses([witness])
        records = self.records()
        source = records["source"][witness["journal"]["source_id"]]
        source["origin_verified"] = False
        witness["journal"]["source_digest"] = digest(source)
        local = next(iter(records["local_artifact"].values()))
        local["artifact"] = self.artifacts.put(json.dumps(witness).encode(), "application/json")
        assessment = problem_claims.find_assessment(records)
        assessment["items"]["A1"]["evidence"][0]["digest"] = digest(local)
        files, _ = self.projection(records)
        self.assertEqual(json.loads(files["citations.json"])[0]["locator"], "2601.00001v3")


class SnapshotBindingTests(EditionCase):
    def test_direct_resolver_refuses_malformed_override_envelopes(self):
        from research_harness.problem_citation_editions import resolve_export_citation_bindings
        _, manifest = self.projection()
        variants = [
            ("authority", {"fabricated": True}),
            ("authority", None),
            ("authority", dict(manifest["authority"], conditions=[{}])),
            ("citation_spec", {"first": [], "versions": [{}]}),
            ("citation_spec", {"first": [], "versions": [None]}),
            ("citation_spec", {"first": [], "versions": {}}),
            ("citation_spec", {"first": "arxiv:2601.00001", "versions": []}),
            ("citation_spec", {"first": [], "versions": [{"work_id": [], "version_id": self.version}]}),
            ("citation_spec", {"first": [], "versions": [{"work_id": "2601.00001", "version_id": self.version}]}),
            ("citation_spec", {}),
            ("citation_spec", None),
            ("override_id", []),
        ]
        for key, value in variants:
            with self.subTest(key=key, value=value):
                self.assert_error("problem_citation_binding_ambiguous", lambda:
                    resolve_export_citation_bindings(self.records(), self.artifacts, dict(manifest, **{key: value})))

    def test_direct_legacy_resolver_refuses_malformed_override_envelopes(self):
        from research_harness.problem_citation_editions import read_citation_snapshot, resolve_export_citation_bindings
        _, manifest = problem_delivery.build_override_projection(self.records(), self.artifacts,
            problem_delivery.find_post_override(self.records()), citation_spec={"first": [], "versions": []},
            authority={"override_ids": [], "conditions": [], "evaluated_at_revision": self.store.revision})
        records, artifacts = read_citation_snapshot(self.records(), self.artifacts, self.store.revision)
        for key, value in (("authority", {"fabricated": True}),
                           ("citation_spec", {"first": [], "versions": [{}]}), ("override_id", [])):
            with self.subTest(key=key):
                self.assert_error("problem_citation_binding_ambiguous", lambda:
                    resolve_export_citation_bindings(records, artifacts, dict(manifest, **{key: value})))

    def test_v5_authenticates_original_snapshot_and_rejects_binding_tampering(self):
        from research_harness.problem_citation_editions import resolve_export_citation_bindings
        result = problem_delivery.export_problem_override(self.store)
        manifest = json.loads((Path(result["destination"]) / "problem-export.json").read_text())
        bindings = resolve_export_citation_bindings(self.records(), self.artifacts, manifest)
        self.assertEqual(set(bindings[0]), {"reference_index", "version_id", "work_digest", "reading_id",
            "reading_digest", "locator", "metadata_id", "metadata_digest", "metadata_revision"})
        self.assertEqual(bindings[0]["version_id"], self.version)
        self.put("configuration", "unrelated", {"an_unrelated_revision": True})
        self.assertEqual(resolve_export_citation_bindings(self.records(), self.artifacts, manifest), bindings)
        bad = copy.deepcopy(manifest)
        bad["citation_bindings"][0]["selected"]["work_digest"] = "0" * 64
        self.assert_error("problem_citation_binding_ambiguous", lambda:
            resolve_export_citation_bindings(self.records(), self.artifacts, bad))
        bad = dict(manifest, citation_snapshot_revision=True)
        self.assert_error("problem_citation_snapshot_unavailable", lambda:
            resolve_export_citation_bindings(self.records(), self.artifacts, bad))

    def test_unknown_policy_and_schema_are_refused(self):
        from research_harness.problem_citation_editions import resolve_export_citation_bindings
        from research_harness.problem_evidence import compose_citations
        self.assert_error("problem_citation_policy_invalid", lambda:
            compose_citations(self.records(), self.artifacts, [], citation_policy="future"))
        self.assert_error("problem_citation_binding_ambiguous", lambda:
            resolve_export_citation_bindings(self.records(), self.artifacts, {"schema": "future"}))

    def test_archive_refuses_an_unavailable_original_snapshot(self):
        from research_harness.problem_export_history import archive_problem_exports
        result = problem_delivery.export_problem_override(self.store)
        original = Path(result["destination"])
        files = {path.name: path.read_bytes() for path in original.iterdir()}
        manifest = json.loads(files["problem-export.json"])
        manifest["citation_snapshot_revision"] = self.store.revision + 1000
        files["problem-export.json"] = (json.dumps(manifest, ensure_ascii=False, sort_keys=True, indent=2) + "\n").encode()
        directory = original.parent / "synthetic-unavailable-snapshot"
        directory.mkdir()
        for name, data in files.items():
            (directory / name).write_bytes(data)
        errors = archive_problem_exports(self.store.root, self.root, self.records(), self.artifacts)
        self.assertEqual(errors.get(directory.relative_to(self.store.root).as_posix()), "problem_citation_snapshot_unavailable")
        self.assertEqual({path.name: path.read_bytes() for path in directory.iterdir()}, files)


class AdditionalCorrespondenceControls(EditionCase):
    def bind_in_memory(self, witness, *, records=None, raw=None):
        records = self.records() if records is None else records
        local = dict(id="publication-correspondence:synthetic-local",
            path="context/publication-correspondence/synthetic-local.json", media_type="application/json",
            scientific_validation=False, artifact=self.artifacts.put(
                json.dumps(witness, ensure_ascii=False).encode() if raw is None else raw, "application/json"))
        records.setdefault("local_artifact", {})[local["id"]] = local
        reference = dict(kind="record", record_kind="local_artifact", id=local["id"], digest=digest(local))
        assessment = dict(build_assessment(self.statement), recorded_revision=self.store.revision)
        assessment["items"]["A1"]["evidence"] = [reference]
        records["problem_assessment"] = {assessment["id"]: assessment}
        return records, reference

    def test_unsupported_candidates_do_not_hide_later_integrity_failures_during_export(self):
        journal_id = self.add_journal(passage="A different synthetic cited passage.")
        base = self.witness(journal_id, journal_quote="A different synthetic cited passage.")
        for unsupported in ("material_mismatch", "journal_origin_unverified", "reading_incomplete"):
            for broken, code in (("assertion_digest", "problem_publication_correspondence_unbound"),
                                 ("identifier_locator", "invalid_locator"),
                                 ("identifier_artifact", "source_mismatch"),
                                 ("cited_text_sha256", "problem_publication_correspondence_unbound"),
                                 ("registry_response", "problem_publication_correspondence_unbound"),
                                 ("registry_artifact", "artifact_corrupt")):
                with self.subTest(unsupported=unsupported, broken=broken):
                    witness, records = copy.deepcopy(base), self.records()
                    if unsupported == "journal_origin_unverified":
                        source = records["source"][witness["journal"]["source_id"]]
                        source["origin_verified"] = False
                        witness["journal"]["source_digest"] = digest(source)
                    elif unsupported == "reading_incomplete":
                        records["reading"][journal_id]["depth"] = "passage"
                        witness["journal"]["reading_digest"] = digest(records["reading"][journal_id])
                    if broken == "assertion_digest":
                        witness["journal_metadata"]["assertion_digest"] = "0" * 64
                    elif broken == "identifier_locator":
                        witness["journal_identifier_link"]["locator"]["sha256"] = "0" * 64
                    elif broken == "identifier_artifact":
                        witness["journal_identifier_link"]["artifact"] = self.artifacts.put(
                            b"A different synthetic extraction.", "text/plain")
                    elif broken == "cited_text_sha256":
                        witness["cited_text_sha256"] = "0" * 64
                    elif broken == "registry_response":
                        witness["journal_metadata"]["response_sha256"] = "0" * 64
                    records, _ = self.bind_in_memory(witness, records=records)
                    if broken == "registry_artifact":
                        source = records["source"][witness["journal_metadata"]["source_id"]]
                        path = self.root / source["response"]["path"]
                        original = path.read_bytes()
                        path.chmod(0o600)
                        path.write_bytes(b"Corrupt synthetic registry response")
                        try:
                            self.assert_error(code, lambda: self.projection(records))
                        finally:
                            path.write_bytes(original)
                    else:
                        self.assert_error(code, lambda: self.projection(records))

    def test_malformed_witness_and_nested_unknown_members_are_refused(self):
        from research_harness.problem_citation_metadata import validate_publication_correspondence
        journal_id = self.add_journal()
        witness = self.witness(journal_id)
        variants = [dict(witness, unknown=True), dict(witness, journal=dict(witness["journal"], unknown=True))]
        for value in variants:
            records, reference = self.bind_in_memory(value)
            self.assert_error("problem_publication_correspondence_invalid", lambda:
                validate_publication_correspondence(records, self.artifacts, reference, reading=self.reading(records)))
        for raw in (b'{"schema": 1, "schema": 2}', b'{"schema": NaN}'):
            records, reference = self.bind_in_memory(witness, raw=raw)
            self.assert_error("problem_publication_correspondence_invalid", lambda:
                validate_publication_correspondence(records, self.artifacts, reference, reading=self.reading(records)))

    def test_another_reading_or_statement_is_inapplicable(self):
        journal_id = self.add_journal()
        witness = self.witness(journal_id)
        for value in (dict(witness, statement_id="another-statement"),
                      dict(witness, acquired=dict(witness["acquired"], reading_id="another-reading"))):
            records, _ = self.bind_in_memory(value)
            files, _ = self.projection(records)
            self.assertEqual(json.loads(files["citations.json"])[0]["locator"], "2601.00001v3")

    def test_source_and_locator_integrity_errors_are_preserved(self):
        from research_harness.problem_citation_metadata import validate_publication_correspondence
        journal_id = self.add_journal()
        witness = self.witness(journal_id)
        for change, code in (({"source_id": "another-source"}, "source_mismatch"),
                              ({"locator": dict(witness["journal"]["material"]["locator"], sha256="0" * 64)}, "invalid_locator")):
            value = copy.deepcopy(witness)
            value["journal"]["material"].update(change)
            records, reference = self.bind_in_memory(value)
            self.assert_error(code, lambda: validate_publication_correspondence(
                records, self.artifacts, reference, reading=self.reading(records)))

    def test_missing_retained_artifact_is_not_converted_to_fallback(self):
        journal_id = self.add_journal()
        witness = self.witness(journal_id)
        self.select_witnesses([witness])
        path = self.root / witness["journal"]["material"]["artifact"]["path"]
        path.unlink()
        self.assert_error("artifact_missing", self.projection)

    def test_incomplete_journal_reading_falls_back_after_pins_are_checked(self):
        journal_id = self.add_journal()
        witness = self.witness(journal_id)
        records = self.records()
        records["reading"][journal_id]["depth"] = "passage"
        witness["journal"]["reading_digest"] = digest(records["reading"][journal_id])
        records, _ = self.bind_in_memory(witness, records=records)
        files, _ = self.projection(records)
        self.assertEqual(json.loads(files["citations.json"])[0]["locator"], "2601.00001v3")

    def test_unrelated_pinned_registry_identity_is_an_integrity_refusal(self):
        from research_harness.problem_citation_metadata import validate_publication_correspondence
        journal_id = self.add_journal()
        self.registry("doi:10.1234/unrelated")
        witness = self.witness(journal_id)
        records = self.records()
        assertion = next(row for row in records["work_assertion"].values() if row["id"] == "doi:10.1234/unrelated")
        source = records["source"][assertion["source_id"]]
        witness["journal_metadata"] = dict(assertion_id=assertion["assertion_id"], assertion_digest=digest(assertion),
            source_id=source["id"], source_digest=digest(source), response_sha256=source["response"]["sha256"])
        records, reference = self.bind_in_memory(witness, records=records)
        self.assert_error("problem_publication_correspondence_unbound", lambda:
            validate_publication_correspondence(records, self.artifacts, reference, reading=self.reading(records)))

    def test_registration_without_assessment_selection_grants_no_credit(self):
        journal_id = self.add_journal()
        witness = self.witness(journal_id)
        records, _ = self.bind_in_memory(witness)
        records.pop("problem_assessment")
        files, _ = self.projection(records)
        self.assertEqual(json.loads(files["citations.json"])[0]["locator"], "2601.00001v3")

    def test_v5_groups_exact_versions_without_alias_collapse(self):
        from research_harness.problem_evidence import group_citation_readings
        readings = [dict(id="v3", version_id=self.version), dict(id="v2", version_id="arxiv:2601.00001v2"),
                    dict(id="duplicate", version_id=self.version)]
        groups = group_citation_readings(self.records(), readings, citation_policy=POLICY)
        self.assertEqual([[row["id"] for row in group] for group in groups], [["v3", "duplicate"], ["v2"]])

    def test_legacy_export_reconstruction_uses_authenticated_selected_snapshot(self):
        from research_harness.problem_citation_editions import read_citation_snapshot, resolve_export_citation_bindings
        files, manifest = problem_delivery.build_override_projection(self.records(), self.artifacts,
            problem_delivery.find_post_override(self.records()), include_references=True, citation_policy="legacy")
        records, artifacts = read_citation_snapshot(self.records(), self.artifacts, self.store.revision)
        bindings = resolve_export_citation_bindings(records, artifacts, manifest)
        self.assertEqual(bindings[0]["locator"], "10.1234/unrelated")
        self.assertEqual(manifest["schema"], "exactory-problem-export-v2")

    def test_unsupported_origin_does_not_hide_corrupt_journal_bytes(self):
        journal_id = self.add_journal()
        witness = self.witness(journal_id)
        records = self.records()
        source = records["source"][witness["journal"]["source_id"]]
        source["origin_verified"] = False
        witness["journal"]["source_digest"] = digest(source)
        records, _ = self.bind_in_memory(witness, records=records)
        original = next(row["original"] for row in records["work"][DOI]["fulltexts"]
                        if row["source_id"] == source["id"])
        path = self.root / original["path"]
        path.chmod(0o600)
        path.write_bytes(b"Corrupt synthetic journal original")
        self.assert_error("artifact_corrupt", lambda: self.projection(records))


import test_research_problem_citation_metadata as url_metadata_fixtures


class UrlMetadataEditionControls(url_metadata_fixtures.CitationMetadataCase):
    def test_v5_url_metadata_is_bound_and_src8_stays_strict(self):
        from research_harness.problem_citation_editions import resolve_citation_identity
        self.record_metadata(self.payload(year=True))
        records = self.store.snapshot()["records"]
        identity = resolve_citation_identity(records, self.artifacts, records["reading"][self.item["reading_id"]])
        self.assertEqual(identity["metadata"]["kind"], "citation_metadata")
        self.assertEqual(identity["metadata"]["metadata_id"], "metadata-1")
        self.assertEqual(identity["metadata"]["year"], "2026")
        self.assert_error("invalid_input", lambda: self.record_metadata(dict(self.payload("empty"), authors=[])))
        payload = self.payload("decoded-escape")
        payload["title"] = "A title\nwith a newline"
        raw = self.artifacts.read(self.response_source["response"])
        start = raw.index(b'A title\\nwith a newline')
        payload["evidence"]["title"] = dict(kind="response", source_id=self.response_source["id"],
            sha256=self.response_source["response"]["sha256"], start=start, end=start + len(b'A title\\nwith a newline'))
        self.assert_error("problem_citation_span_mismatch", lambda: self.record_metadata(payload))
