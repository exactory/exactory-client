"""US04 forms retain exact ground references and deliver verified material."""

from __future__ import annotations

import copy
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from research_harness import cli, problem_accounts, problem_claims, problem_evidence, problem_forming
from research_harness import output_views, problem_forming_import, review_protocol, strategy
from research_harness.artifacts import ArtifactStore
from research_harness.errors import ResearchError
from research_harness.evidence import digest
from test_research_output_views import ViewCase


LOCATIONS = (
    "/question/places/0/evidence/0",
    "/inputs/0/evidence/0",
    "/forms/0/grounds/0/evidence/0",
)


def minimal_state(reference, location=LOCATIONS[0]):
    call = {"id": "call", "question": {"places": []}, "inputs": [],
            "forms": [{"id": "form", "grounds": []}], "probes": [], "comparison_count": None}
    ground = {"description": "The exact proof material.", "evidence": [copy.deepcopy(reference)]}
    if location == LOCATIONS[0]:
        call["question"]["places"] = [ground]
    elif location == LOCATIONS[1]:
        call["inputs"] = [ground]
    else:
        call["forms"][0]["grounds"] = [ground]
    accounts = {"answer": {"id": "answer"}, "relations": [], "refuted_conjectures": [],
                "alternatives": [{"id": "alternative", "form_id": "form"}]}
    return {"forming_call": {"call": call}}, accounts, ground


def install_value(records, accounts, *, version=2):
    value = {"id": "value", "statement_id": "statement", "recorded_revision": 1,
             "accounts": accounts, "accounts_version": 2, "motivation": [], "current_state": []}
    if version is not None:
        value["account_delivery_version"] = version
    records["problem_value"] = {"value": value}
    return value


class FormingGroundDeliveryTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.artifacts = ArtifactStore(self.root)
        self.proof = self.artifacts.put(b"x", "text/plain")

    def test_four_field_descriptor_at_every_ground_location_has_no_probe_ancestry(self):
        # Treating a descriptor as a probe reference must fail this regression.
        for location in LOCATIONS:
            with self.subTest(location=location):
                records, accounts, ground = minimal_state(self.proof, location)
                before = copy.deepcopy(records)
                problem_forming.validate_grounds(records, self.artifacts, [ground], required=True)
                rows = problem_accounts.describe_account_records(records, accounts, accounts_version=2)
                self.assertEqual(rows, [{"record": records["forming_call"]["call"],
                    "cite": problem_evidence.cite_record("forming_call", "call", records["forming_call"]["call"])}])
                self.assertEqual(records, before)

    def test_formation_only_typed_local_artifact_delivers_exact_original_byte(self):
        # Losing the typed record's descriptor must remove the sole proof body.
        saved = {"id": "proof", "artifact": self.proof, "scientific_validation": False}
        reference = problem_evidence.cite_record("local_artifact", "proof", saved)
        records, accounts, ground = minimal_state(reference)
        records["local_artifact"] = {"proof": saved}
        install_value(records, accounts)
        problem_forming.validate_grounds(records, self.artifacts, [ground], required=True)
        delivered = problem_evidence.describe_evidence(records, self.artifacts)
        evidence = review_protocol._evidence(self.artifacts, {"problem_evidence": delivered})
        self.assertEqual(evidence, [{"artifact": self.proof, "encoding": "utf-8", "content": "x"}])
        row = delivered["account_records"][0]
        self.assertEqual(row["ground_material"], [{"ground_path": LOCATIONS[0], "reference": reference,
            "resolution_origin": None, "record": saved, "record_digest": digest(saved)}])
        self.assertFalse(row["ground_material"][0]["record"]["scientific_validation"])
        self.assertEqual(delivered["value"]["account_delivery_version"], 2)
        self.assertEqual(problem_evidence.describe_binding(records, self.artifacts)["account_records"],
                         delivered["account_records"])

    def assert_error(self, code, operation):
        with self.assertRaises(ResearchError) as caught:
            operation()
        self.assertEqual(caught.exception.code, code, caught.exception.as_dict())

    def typed_state(self):
        saved = {"id": "proof", "artifact": self.proof, "scientific_validation": False}
        reference = problem_evidence.cite_record("local_artifact", "proof", saved)
        records, accounts, ground = minimal_state(reference)
        records["local_artifact"] = {"proof": saved}
        return records, accounts, ground, reference

    def collect(self, records, accounts):
        return problem_accounts.describe_account_records(records, accounts, accounts_version=2,
            account_delivery_version=2, artifacts=self.artifacts)

    def test_material_preserves_pointer_order_reference_and_exact_row_shape(self):
        records, accounts, _ = minimal_state(self.proof)
        call = records["forming_call"]["call"]
        ground = copy.deepcopy(call["question"]["places"][0])
        call["inputs"] = [copy.deepcopy(ground)]
        call["forms"][0]["grounds"] = [copy.deepcopy(ground)]
        before = copy.deepcopy(call)
        material = problem_forming.describe_ground_material(records, self.artifacts, call)
        self.assertEqual(material, [{"ground_path": path, "reference": self.proof,
            "resolution_origin": None, "record": None, "record_digest": None} for path in LOCATIONS])
        material[0]["reference"]["size"] += 1
        self.assertEqual(call, before)
        row = self.collect(records, accounts)[0]
        self.assertEqual(row["record"], before)
        self.assertEqual(row["cite"], problem_evidence.cite_record("forming_call", "call", before))
        call["question"]["places"] = call["inputs"] = call["forms"][0]["grounds"] = []
        self.assertEqual(self.collect(records, accounts)[0]["ground_material"], [])

    def test_braid_and_sorting_pairs_keep_both_distinct_proof_bytes(self):
        for subject, bodies in (("braid", (b"b", b"B")), ("sorting", (b"s", b"S"))):
            descriptors = [self.artifacts.put(body, "text/plain") for body in bodies]
            for location in LOCATIONS:
                with self.subTest(subject=subject, location=location):
                    records, accounts, ground = minimal_state(descriptors[0], location)
                    ground["evidence"] = descriptors
                    problem_forming.validate_grounds(records, self.artifacts, [ground], required=True)
                    rows = self.collect(records, accounts)
                    entries = review_protocol._evidence(self.artifacts, rows)
                    self.assertEqual({entry["content"].encode() for entry in entries}, set(bodies))
                    self.assertEqual([row["reference"] for row in rows[0]["ground_material"]], descriptors)
                    self.assertEqual(problem_forming.collect_ground_probe_ids(records["forming_call"]["call"]), set())

    def test_probe_routes_deduplicate_and_project_sealed_material_without_upgrading_standing(self):
        sealed = self.artifacts.put_sealed(b"private", "text/plain")
        probe = {"id": "p", "question": "An older probe?", "stdout": sealed, "standing": "exploratory"}
        reference = problem_evidence.cite_record("probe", "p", probe)
        records, accounts, _ = minimal_state(reference)
        records["probe"] = {"p": probe}
        records["probe_intent"] = {"p": {"id": "p", "question": "A finite question?"}}
        call = records["forming_call"]["call"]
        ground = call["question"]["places"][0]
        call["inputs"] = [copy.deepcopy(ground)]
        call["forms"][0]["grounds"] = [copy.deepcopy(ground)]
        call["probes"] = [{"probe_id": "p", "form_id": "form", "role": "observation"}]
        accounts["answer"]["evidence"] = [{"kind": "probe", "id": "p"}]
        records["form_outcome"] = {"outcome": {"id": "outcome", "form_id": "form",
            "evidence": [{"reference": {"kind": "probe", "id": "p"}}]}}
        self.assertEqual(problem_forming.collect_ground_probe_ids(call), {"p"})
        rows = self.collect(records, accounts)
        self.assertEqual([(row["cite"]["record_kind"], row["cite"]["id"]) for row in rows],
            [("form_outcome", "outcome"), ("forming_call", "call"), ("probe", "p"), ("probe_intent", "p")])
        material = rows[1]["ground_material"]
        self.assertEqual(len(material), 3)
        self.assertEqual(review_protocol._evidence(self.artifacts, rows), [])
        for row in material:
            self.assertEqual(row["record_digest"], digest(probe))
            self.assertEqual(row["record"]["standing"], "exploratory")
            self.assertNotIn("path", row["record"]["stdout"])
        self.assertNotIn("path", rows[2]["record"]["stdout"])
        del records["probe_intent"]
        self.assertEqual([row["cite"]["record_kind"] for row in self.collect(records, accounts)],
                         ["form_outcome", "forming_call", "probe"])

    def test_unknown_shapes_and_malformed_descriptors_retain_structured_refusals(self):
        missing = dict(self.proof)
        del missing["size"]
        for reference in (missing, dict(self.proof, kind="record"), {"unknown": "reference"}, None):
            records, accounts, _ = minimal_state(reference)
            call = records["forming_call"]["call"]
            with self.subTest(reference=reference):
                self.assert_error("invalid_strategy", lambda: problem_forming.collect_ground_probe_ids(call))
                self.assert_error("invalid_strategy", lambda: self.collect(records, accounts))

    def test_stale_missing_and_corrupt_native_material_is_refused(self):
        records, accounts, ground, reference = self.typed_state()
        ground["evidence"][0]["digest"] = "0" * 64
        self.assert_error("strategy_evidence_stale", lambda: self.collect(records, accounts))
        ground["evidence"] = [reference]
        del records["local_artifact"]["proof"]
        self.assert_error("strategy_reference_missing", lambda: self.collect(records, accounts))
        records, accounts, _ = minimal_state(dict(self.proof, size=2))
        self.assert_error("artifact_corrupt", lambda: self.collect(records, accounts))
        records, accounts, _, _ = self.typed_state()
        path = self.root / self.proof["path"]
        path.chmod(0o600)
        path.write_bytes(b"y")
        self.assert_error("artifact_corrupt", lambda: self.collect(records, accounts))
        path.unlink()
        self.assert_error("artifact_missing", lambda: self.collect(records, accounts))

    def test_missing_native_probe_kind_has_structured_refusal(self):
        reference = {"kind": "record", "record_kind": "probe", "id": "missing", "digest": "1" * 64}
        records, accounts, _ = minimal_state(reference)
        self.assert_error("strategy_reference_missing", lambda: self.collect(records, accounts))

    def test_missing_native_probe_id_has_structured_refusal(self):
        reference = {"kind": "record", "record_kind": "probe", "id": "missing", "digest": "1" * 64}
        records, accounts, _ = minimal_state(reference)
        records["probe"] = {"other": {"id": "other"}}
        self.assert_error("strategy_reference_missing", lambda: self.collect(records, accounts))

    def test_delivery_version_is_strict_and_artifact_interface_is_required(self):
        records, accounts, _, _ = self.typed_state()
        for version in (True, False, None, "2", 0, 3, 2.0):
            value = install_value(records, accounts)
            value["account_delivery_version"] = version
            with self.subTest(version=version):
                self.assert_error("problem_account_delivery_version_invalid",
                    lambda: problem_accounts.read_account_delivery_version(value))
                self.assert_error("problem_account_delivery_version_invalid",
                    lambda: problem_evidence.describe_binding(records, self.artifacts))
                self.assert_error("problem_account_delivery_version_invalid",
                    lambda: problem_evidence.describe_evidence(records, self.artifacts))
        for changes in ({"accounts_version": 1}, {"accounts": None}):
            value = install_value(records, accounts)
            if "accounts" in changes:
                del value["accounts"]
            else:
                value.update(changes)
            self.assert_error("problem_account_delivery_version_invalid",
                lambda: problem_accounts.read_account_delivery_version(value))
        value = install_value(records, accounts, version=None)
        before = copy.deepcopy(value)
        self.assertEqual(problem_accounts.read_account_delivery_version(value), 1)
        self.assertEqual(value, before)
        self.assert_error("problem_account_delivery_artifacts_required",
            lambda: problem_accounts.describe_account_records(records, accounts, accounts_version=2,
                                                               account_delivery_version=2))

    def test_historical_v2_projection_binding_and_size_keep_baseline_bytes(self):
        # Digests captured on unpatched 41f07f68 before any production edit.
        records, accounts, _, _ = self.typed_state()
        value = install_value(records, accounts, version=None)
        before = copy.deepcopy(records)
        outputs = {"binding": problem_evidence.describe_binding(records, self.artifacts),
                   "evidence": problem_evidence.describe_evidence(records, self.artifacts),
                   "size": problem_claims.describe_value_size(records, self.artifacts, value)}
        self.assertEqual({key: digest(row) for key, row in outputs.items()}, {
            "binding": "42e1af3f9b181d991d44b0131b3ce20eafc0267fd768dff2c19a6f09d895881a",
            "evidence": "ef8138d1483dfc0075aa359597886ca86160b9e3e7959333670cde974c1e6356",
            "size": "32c2006d1a47d6b305c171c69367c6d15bca1f96f17ea3d512f7aedb1fd6a40a"})
        self.assertEqual(records, before)
        self.assertNotIn("account_delivery_version", outputs["evidence"]["value"])
        self.assertEqual(review_protocol._evidence(self.artifacts, outputs["evidence"]), [])
        rows = outputs["binding"]["account_records"]
        self.assertNotIn("ground_material", rows[0])
        value["account_delivery_version"] = 1
        explicit = problem_evidence.describe_binding(records, self.artifacts)
        self.assertEqual(explicit["account_records"], rows)
        self.assertEqual(problem_claims.describe_value_size(records, self.artifacts, value), outputs["size"])

    def test_binding_kinds_use_selected_native_grounds_without_foreign_dependencies(self):
        reference = {"kind": "record", "record_kind": "native_ground", "id": "shared", "digest": "1" * 64}
        records, accounts, ground = minimal_state(reference)
        ground["evidence"].append(dict(reference, record_kind="foreign_ground", origin="foreign"))
        unrelated = copy.deepcopy(records["forming_call"]["call"])
        unrelated["forms"][0]["id"] = "unselected"
        unrelated["question"]["places"][0]["evidence"] = [{"unknown": "unrelated"}]
        records["forming_call"]["unrelated"] = unrelated
        install_value(records, accounts)
        for kind in ("cycle_plan", "form_outcome", "problem_candidate", "probe_intent"):
            records[kind] = {}
        kinds = problem_evidence.collect_binding_record_kinds(records)
        self.assertIn("native_ground", kinds)
        self.assertNotIn("foreign_ground", kinds)

    def test_native_material_uses_exact_historical_configuration_bytes(self):
        from research_harness.claim_dependencies import uses_claim_dependencies

        saved = {"profile": "research", "orchestration": "ai_science", "constitution": "old"}
        current = dict(saved, constitution="new")

        class HistoricalRecords(dict):
            def read_record(self, kind, identifier, expected):
                if (kind, identifier, expected) == ("configuration", "research", digest(saved)):
                    return saved
                return None

        reference = {"kind": "record", "record_kind": "configuration", "id": "research", "digest": digest(saved)}
        records, _, _ = minimal_state(reference)
        records = HistoricalRecords(records, configuration={"research": current}, workspace={"study": {}})
        self.assertTrue(uses_claim_dependencies(records))
        material = problem_forming.describe_ground_material(records, self.artifacts, records["forming_call"]["call"])
        self.assertEqual(material[0]["record"], saved)
        self.assertEqual(material[0]["record_digest"], digest(saved))


class BindingDependencyTests(ViewCase):
    def setUp(self):
        super().setUp()
        self.proof = self.artifacts.put(b"x", "text/plain")
        records, self.accounts, _ = minimal_state(self.proof)
        records["forming_call"]["call"]["recorded_revision"] = 1
        install_value(records, self.accounts)
        records["problem_statement"] = {"statement": {"id": "statement", "statement": "S",
            "title": "A bound", "area": "math.CO", "formal_statement": None,
            "resolution_criteria": "C", "recorded_revision": 1}}
        records["problem_selection"] = {"current": {"statement_id": "statement"}}
        self.records = records

    def seed_dependency(self, kind):
        if kind == "cycle_plan":
            self.records["execution"] = {"run": {"id": "run", "recorded_revision": 1,
                "payload": {"cycle_id": "cycle"}}}
            self.records["cycle_plan"] = {"cycle": {"payload": {"id": "cycle",
                "objective": {"id": "statement"}, "question": "A finite check?", "failure_signals": []}}}
        else:
            source = {"id": "refutation", "text": "A finite counterexample."}
            self.records[kind] = {source["id"]: source}
            self.accounts["refuted_conjectures"] = [{"id": "refuted", "sources": [
                problem_evidence.cite_record(kind, source["id"], source)]}]
        self.put(*[(record_kind, identifier, record) for record_kind, rows in self.records.items()
                   for identifier, record in rows.items()])

    def assert_dependency_discovered(self, kind):
        _, _, partial = self.store.read_kinds(sorted(output_views._VIEW_KINDS))
        self.assertNotIn(kind, partial)
        kinds = problem_evidence.collect_binding_record_kinds(partial)
        self.assertIn(kind, kinds)
        _, _, reloaded = self.store.read_kinds(sorted(set(output_views._VIEW_KINDS) | kinds))
        self.assertIn(kind, problem_evidence.collect_binding_record_kinds(reloaded))
        return reloaded

    def test_discovery_defers_execution_selection_until_cycle_plans_are_loaded(self):
        self.seed_dependency("cycle_plan")
        reloaded = self.assert_dependency_discovered("cycle_plan")
        delivered = problem_evidence.describe_evidence(reloaded, self.artifacts)
        self.assertIn(("cycle_plan", "cycle"),
                      [(row["cite"]["record_kind"], row["cite"]["id"]) for row in delivered["account_records"]])

    def test_discovery_defers_refutation_selection_until_source_kind_is_loaded(self):
        self.seed_dependency("refutation_source")
        reloaded = self.assert_dependency_discovered("refutation_source")
        delivered = problem_evidence.describe_evidence(reloaded, self.artifacts)
        row = next(row for row in delivered["account_records"] if row["cite"]["record_kind"] == "refutation_source")
        self.assertEqual(row["record"], {"id": "refutation", "text": "A finite counterexample."})

    def test_rendering_reloads_cycle_plans_before_account_selection(self):
        self.seed_dependency("cycle_plan")
        result = self.render()
        self.assertEqual(result["errors"], 0)
        self.assertEqual(self.read_json("final/problem/values/value.json")["account_delivery_version"], 2)
        marker = self.read_json(output_views.MARKER_PATH)
        self.assertIn("cycle_plan", marker["evidence_kinds"])

    def test_rendering_reloads_dynamically_cited_refutation_sources(self):
        self.seed_dependency("refutation_source")
        result = self.render()
        self.assertEqual(result["errors"], 0)
        self.assertEqual(self.read_json("final/problem/values/value.json")["account_delivery_version"], 2)
        marker = self.read_json(output_views.MARKER_PATH)
        self.assertIn("refutation_source", marker["evidence_kinds"])

    def test_discovery_does_not_defer_missing_refutation_id_after_kind_is_loaded(self):
        self.seed_dependency("refutation_source")
        _, _, records = self.store.read_kinds(sorted(set(output_views._VIEW_KINDS) | {
            "cycle_plan", "forming_call", "form_outcome", "problem_candidate", "probe_intent", "refutation_source"}))
        records["refutation_source"] = {}
        with self.assertRaises(KeyError) as caught:
            problem_evidence.collect_binding_record_kinds(records)
        self.assertEqual(caught.exception.args, ("refutation",))


class ImportedGroundDeliveryTests(unittest.TestCase):
    def setUp(self):
        from test_problem_forming_import import FormingImportTests
        from test_research_problem_forming import build_form, build_forming

        self.fixture = FormingImportTests()
        self.fixture.setUp()
        self.addCleanup(self.fixture.doCleanups)
        self.calls = []
        self.descriptors = []
        for case, body in ((self.fixture.source, b"f"), (self.fixture.destination, b"n")):
            descriptor = case.artifacts.put(body, "text/plain")
            saved = {"id": "same-proof", "artifact": descriptor, "scientific_validation": False}
            case.put("local_artifact", saved["id"], saved)
            reference = problem_evidence.cite_record("local_artifact", saved["id"], saved)
            call = case.mutate(problem_forming.record_forming, build_forming("proof-call", forms=[
                build_form("proof-form", grounds=[{"description": "The proof.", "evidence": [reference]}])]))["result"]
            self.calls.append(call)
            self.descriptors.append(descriptor)
        self.imported = self.fixture.import_history()
        self.case = self.fixture.destination
        self.records = self.case.store.snapshot()["records"]

    def describe(self, records=None, version=2):
        return problem_forming_import.describe_imports(self.records if records is None else records,
            self.case.artifacts, account_delivery_version=version)

    def test_foreign_only_nested_artifact_resolves_in_snapshot_with_same_native_ids(self):
        before = copy.deepcopy(self.records)
        imported = self.describe()[0]
        foreign = next(row for row in imported["records"] if row["cite"]["id"] == "proof-call")
        self.assertEqual(foreign["record"], self.calls[0])
        self.assertEqual(foreign["ground_material"][0]["record"]["artifact"], self.descriptors[0])
        self.assertEqual(foreign["ground_material"][0]["resolution_origin"], self.imported["source_origin"])
        self.assertNotIn("origin", foreign["ground_material"][0]["reference"])
        self.assertFalse(any(member["record_kind"] == "local_artifact" for member in self.imported["members"]))
        accounts = {"answer": {"id": "answer"}, "relations": [], "refuted_conjectures": [],
                    "alternatives": [{"id": "alternative", "form_id": "proof-form"}]}
        install_value(self.records, accounts)
        binding = problem_evidence.describe_binding(self.records, self.case.artifacts)
        delivered = problem_evidence.describe_evidence(self.records, self.case.artifacts)
        self.assertEqual(binding["forming_imports"], [imported])
        native = next(row for row in delivered["account_records"] if "origin" not in row["cite"])
        self.assertEqual(native["ground_material"][0]["record"]["artifact"], self.descriptors[1])
        evidence = review_protocol._evidence(self.case.artifacts, delivered)
        self.assertEqual({entry["content"].encode() for entry in evidence}, {b"f", b"n"})
        self.assertIn("problem_forming_import", problem_evidence.collect_binding_record_kinds(self.records))
        size = problem_claims.describe_value_size(self.records, self.case.artifacts, self.records["problem_value"]["value"])
        self.assertEqual(size["account_records_characters"],
                         len(json.dumps(delivered["account_records"], sort_keys=True, ensure_ascii=False)))
        del self.records["problem_value"]
        self.assertEqual(self.records, before)
        self.assertTrue(all("ground_material" not in row for row in self.describe(version=1)[0]["records"]))
        # The nested path does not invent a standalone member citation.
        reference = dict(foreign["ground_material"][0]["reference"], origin=self.imported["source_origin"])
        self.case.assert_error("problem_forming_reference_missing", lambda: strategy.evidence(
            self.records, self.case.artifacts, [reference]))

    def test_forged_origin_member_digest_and_missing_snapshot_are_refused(self):
        for changes in ({"source_origin": "forged"}, {"members": []}):
            records = copy.deepcopy(self.records)
            records["problem_forming_import"]["import-1"].update(changes)
            self.case.assert_error("problem_forming_provenance_invalid", lambda: self.describe(records))
        reference = self.fixture.reference("forming_call", self.calls[0], self.imported["source_origin"])
        for changes, code in (({"origin": "forged"}, "problem_forming_reference_missing"),
                              ({"id": "missing"}, "problem_forming_reference_missing"),
                              ({"digest": "0" * 64}, "strategy_evidence_stale")):
            records, _, _ = minimal_state(dict(reference, **changes))
            records["problem_forming_import"] = self.records["problem_forming_import"]
            self.case.assert_error(code, lambda: problem_forming.describe_ground_material(
                records, self.case.artifacts, records["forming_call"]["call"]))
        descriptor = next(review_protocol.collect_references(self.imported["proof"]))
        path = self.case.root / descriptor["path"]
        original = path.read_bytes()
        path.chmod(0o600)
        path.write_bytes(b"corrupt")
        self.case.assert_error("artifact_corrupt", self.describe)
        path.unlink()
        self.case.assert_error("artifact_missing", self.describe)
        path.write_bytes(original)

    def test_recursive_import_propagates_version_and_keeps_explicit_origin(self):
        from test_research_problem_candidates import build_candidate
        from test_research_problem_forming import build_form, build_forming

        reference = self.fixture.reference("forming_call", self.calls[0], self.imported["source_origin"])
        self.case.mutate(problem_forming.record_forming, build_forming("linked-call", forms=[
            build_form("linked-form", grounds=[{"description": "The foreign call.", "evidence": [reference]}])]))
        from test_research_problem_candidates import prospective_candidate
        self.case.mutate(cli.OPERATIONS["problem-candidate"], prospective_candidate(self.case, build_candidate()))
        third = self.fixture.fixture()
        outer = self.fixture.import_history(destination=third, source=self.case)
        imports = problem_forming_import.describe_imports(third.store.snapshot()["records"], third.artifacts,
                                                         account_delivery_version=2)
        by_origin = {row["source_origin"]: row for row in imports}
        self.assertEqual(set(by_origin), {outer["source_origin"], self.imported["source_origin"]})
        linked = next(row for row in by_origin[outer["source_origin"]]["records"] if row["cite"]["id"] == "linked-call")
        material = linked["ground_material"][0]
        self.assertEqual(material["reference"], reference)
        self.assertEqual(material["resolution_origin"], self.imported["source_origin"])
        self.assertEqual(material["record"], self.calls[0])
        proof = next(row for row in by_origin[self.imported["source_origin"]]["records"] if row["cite"]["id"] == "proof-call")
        self.assertEqual(proof["ground_material"][0]["record"]["artifact"], self.descriptors[0])

    def test_imported_probe_with_native_id_keeps_sealed_outputs_and_foreign_standing(self):
        from test_research_problem_claims import ProblemCase
        from test_research_problem_candidates import build_candidate
        from test_research_problem_forming import build_form, build_forming
        from test_research_program_probes import ProgramProbeCase
        from test_research_probe_lifecycle import build_probe_intent, build_probe_outcome

        class Source(ProgramProbeCase, ProblemCase):
            pass

        source = self.fixture.fixture(Source)
        _, _, receipt = source.record_program_probe()
        outcome = receipt["result"]
        native_reference = self.fixture.reference("probe", outcome)
        source.mutate(problem_forming.record_forming, build_forming(forms=[build_form(
            grounds=[{"description": "An exploratory probe.", "evidence": [native_reference]}])]))
        from test_research_problem_candidates import prospective_candidate
        source.mutate(cli.OPERATIONS["problem-candidate"], prospective_candidate(source, build_candidate()))
        imported = self.fixture.import_history(source=source, identifier="program-import")
        identifier = outcome["id"]
        self.case.mutate(cli.OPERATIONS["probe-intent"], build_probe_intent(self.case.artifacts, identifier))
        native = self.case.mutate(cli.OPERATIONS["probe"], build_probe_outcome(self.case.artifacts, identifier))["result"]
        self.assertNotEqual(digest(native), digest(outcome))
        reference = dict(native_reference, origin=imported["source_origin"])
        call = self.case.mutate(problem_forming.record_forming, build_forming("foreign-probe-call", forms=[
            build_form("foreign-probe-form", grounds=[{"description": "The foreign probe.", "evidence": [reference]}])]))["result"]
        records = self.case.store.snapshot()["records"]
        accounts = {"answer": {"id": "answer"}, "relations": [], "refuted_conjectures": [],
                    "alternatives": [{"id": "alternative", "form_id": "foreign-probe-form"}]}
        self.assertEqual(problem_forming.collect_ground_probe_ids(call), set())
        rows = problem_accounts.describe_account_records(records, accounts, accounts_version=2,
            account_delivery_version=2, artifacts=self.case.artifacts)
        self.assertEqual([row["cite"]["record_kind"] for row in rows], ["forming_call"])
        material = rows[0]["ground_material"][0]
        self.assertEqual(material["resolution_origin"], imported["source_origin"])
        self.assertEqual(material["record_digest"], digest(outcome))
        self.assertTrue(material["record"]["program_run"]["outputs_unread"])
        for sealed in outcome["outputs"] + [outcome["stdout"], outcome["stderr"]]:
            self.assertNotIn(sealed, list(review_protocol.collect_references(rows)))
        projected = problem_forming_import.describe_imports(records, self.case.artifacts, account_delivery_version=2)
        foreign_probe = next(row for origin in projected if origin["source_origin"] == imported["source_origin"]
                             for row in origin["records"] if row["cite"]["record_kind"] == "probe")
        self.assertEqual(foreign_probe["standing"], {"kind": "exploratory"})
        self.assertEqual(foreign_probe["record"], material["record"])


class ValueGroundDeliveryTests(unittest.TestCase):
    def setUp(self):
        from research_harness import bar_sources
        from test_problem_accounts import ProblemAccountsTests
        from test_research_problem_delivery import ProblemDeliveryCase
        from test_research_problem_forming import build_forming

        class GroundValueCase(ProblemAccountsTests, ProblemDeliveryCase):
            pass

        # The existing emulated review fixture records supported v3 sessions.
        protocol = patch.object(review_protocol, "NEW_SESSION_RULES", (bar_sources.PROTOCOL_V3,))
        protocol.start()
        self.addCleanup(protocol.stop)
        self.case = GroundValueCase()
        self.case.setUp()
        self.addCleanup(self.case.doCleanups)
        self.proof = self.case.artifacts.put(b"x", "text/plain")
        saved = {"id": "proof", "artifact": self.proof, "scientific_validation": False}
        self.case.put("local_artifact", "proof", saved)
        reference = problem_evidence.cite_record("local_artifact", "proof", saved)
        payload = build_forming()
        payload["forms"][0]["grounds"][0]["evidence"] = [reference]
        self.case.mutate(problem_forming.record_forming, payload)
        self.case.value["accounts"]["alternatives"][0]["form_id"] = "form-1"

    def test_check_commit_replay_binding_and_result_packet_deliver_sole_proof(self):
        case = self.case
        case.observe_bars()
        spec = case.root / "value.json"
        spec.write_text(json.dumps(case.value))
        revision = case.store.revision
        before = case.store.snapshot()
        checked = cli.run(cli.build_parser().parse_args(["problem-value", "--workspace", str(case.root),
            "--file", str(spec), "--expected-revision", str(revision), "--request-id", "proof-value", "--check"]))
        self.assertEqual(checked["check"], "accepted")
        self.assertEqual(case.store.snapshot(), before)
        receipt = problem_claims.record_value(case.store, case.value, expected_revision=revision, request_id="proof-value")
        replay = problem_claims.record_value(case.store, case.value, expected_revision=revision, request_id="proof-value")
        self.assertEqual(replay["result"], receipt["result"])
        self.assertEqual(receipt["result"]["accounts_version"], 2)
        self.assertEqual(receipt["result"]["account_delivery_version"], 2)
        records = case.store.snapshot()["records"]
        packet = review_protocol.build_packet(records, case.artifacts, None, "result", "first")
        proof = next(entry for entry in packet["evidence"] if entry["artifact"] == self.proof)
        self.assertEqual(proof["encoding"], "utf-8")
        self.assertEqual(proof["content"].encode(), b"x")
        retained = case.artifacts.put(json.dumps(packet, sort_keys=True).encode(), "application/json")
        self.assertEqual(json.loads(case.artifacts.read(retained))["evidence"], packet["evidence"])
        binding = problem_evidence.describe_binding(records, case.artifacts)
        self.assertEqual(binding["account_records"], packet["problem_evidence"]["account_records"])
        self.assertEqual(receipt["size_report"]["account_records_characters"],
                         len(json.dumps(binding["account_records"], sort_keys=True, ensure_ascii=False)))
        case.assert_error("record_conflict", lambda: case.mutate(problem_claims.record_value,
            dict(case.value, motivation=[dict(case.value["motivation"][0], text="A different " + "reason. " * 30)])))

    def test_writer_retains_date_revision_and_version_payload_refusals(self):
        from problem_accounts_fixtures import build_relation

        case = self.case
        for key in ("accounts_version", "account_delivery_version"):
            case.assert_error("invalid_input", lambda: case.mutate(problem_claims.record_value, dict(case.value, **{key: 2})))
        value = copy.deepcopy(case.value)
        relation = build_relation()
        del relation["date"]
        value["accounts"]["relations"] = [relation]
        case.assert_error("problem_account_date_missing", lambda: case.mutate(problem_claims.record_value, value))
        case.assert_error("stale_revision", lambda: problem_claims.record_value(case.store, case.value,
            expected_revision=case.store.revision - 1, request_id="stale-value"))

    def test_committed_historical_request_replays_without_version_migration(self):
        from research_harness.operations import immutable_record, prepared_mutation

        case = self.case
        revision = case.store.revision

        def prepare_historical(records, payload):
            _, value = problem_claims.prepare_value(records, case.artifacts, payload, revision + 1)
            del value["account_delivery_version"]
            return [immutable_record(records, "problem_value", value["id"], value)], value

        committed = prepared_mutation(case.store, "problem.value", case.value, prepare_historical,
                                     expected_revision=revision, request_id="historical-value")
        before = case.store.snapshot()
        replay = problem_claims.record_value(case.store, case.value, expected_revision=revision,
                                            request_id="historical-value")
        self.assertEqual(replay["result"], committed["result"])
        self.assertNotIn("account_delivery_version", replay["result"])
        self.assertEqual(case.store.snapshot(), before)

    def test_read_source_links_are_validated_without_inventing_probe_ids(self):
        records = self.case.store.snapshot()["records"]
        reading = records["reading"][self.case.reading["reading_id"]]
        reference = {"kind": "source", "link": reading["inspections"][0]["link"]}
        for location in LOCATIONS:
            minimal, _, ground = minimal_state(reference, location)
            call = minimal["forming_call"]["call"]
            problem_forming.validate_grounds(records, self.case.artifacts, [ground], required=True)
            self.assertEqual(problem_forming.collect_ground_probe_ids(call), set())
            rows = problem_forming.describe_ground_material(records, self.case.artifacts, call)
            self.assertEqual(rows, [{"ground_path": location, "reference": reference,
                "resolution_origin": None, "record": None, "record_digest": None}])
        bad = copy.deepcopy(reference)
        bad["link"]["version_id"] = "missing"
        minimal, _, _ = minimal_state(bad)
        with self.assertRaises(ResearchError):
            problem_forming.describe_ground_material(records, self.case.artifacts, minimal["forming_call"]["call"])


if __name__ == "__main__":
    unittest.main()
