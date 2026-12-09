"""Exact reading identities and authenticated export citation association."""
from __future__ import annotations

from .errors import ResearchError
from .evaluation import Evaluation
from .evidence import digest

LEGACY_CITATION_POLICY = "legacy"
EDITION_CITATION_POLICY = "edition-bound-v1"
EDITION_EXPORT_SCHEMA = "exactory-problem-export-v5"
MATERIAL_IDENTITY_KEYS = (
    "version_id", "work_digest", "reading_id", "reading_digest", "bundle_id", "bundle_record_digest",
    "source_id", "source_digest", "capture_digest", "original_sha256", "extraction_sha256")
SRC_EDITION_TEXT = (
    "This citation uses {version_id}, the edition that supplied the bound reading. "
    "A related DOI alone does not establish that another edition contains the cited material.")
SRC_EDITION_FALLBACK_TEXT = (
    "Publication correspondence is not established for {candidate_locator}. "
    "The citation uses the exact read version {version_id}.")


def require_citation_policy(policy):
    if policy not in (LEGACY_CITATION_POLICY, EDITION_CITATION_POLICY):
        raise ResearchError("problem_citation_policy_invalid", "Use a supported explicit citation policy")
    return policy


def read_citation_snapshot(records, artifacts, revision):
    """Replay authenticated history when the ordinary snapshot did not retain it."""
    if type(revision) is not int or revision < 0:
        raise ResearchError("problem_citation_snapshot_unavailable", "Name an authenticated citation snapshot revision")
    evaluation = Evaluation.of(records, artifacts)
    if hasattr(records, "read_snapshot"):
        try:
            selected = evaluation.read_snapshot(revision)
        except ResearchError as error:
            if error.code != "claim_reassessment_required":
                raise
            raise ResearchError("problem_citation_snapshot_unavailable", "The citation snapshot is unavailable") from error
        return selected.records, selected
    if evaluation.root is None:
        raise ResearchError("problem_citation_snapshot_unavailable", "Retain the authenticated citation history")
    authenticated = _authenticated_citation_history(evaluation)
    if revision > authenticated.read_revision():
        raise ResearchError("problem_citation_snapshot_unavailable", "The citation snapshot revision does not exist")
    selected = Evaluation.of(authenticated, evaluation).read_snapshot(revision)
    return selected.records, selected


def _authenticated_citation_history(evaluation):
    from .storage import Store, _RecordHistory, _RecordedSnapshot, _validate

    def replay():
        store = Store(evaluation.root)
        history = _RecordHistory()
        with store._connection() as connection:
            latest = _validate(connection, history=history)
        return _RecordedSnapshot(history=history, revision=latest)

    return evaluation.once(("citation_history",), replay)


def reading_identity(records, artifacts, reading):
    """Bind an exact, complete reading to its single main-body capture."""
    from .components import is_component
    from .problem_evidence import validate_reading
    from .source_links import exact_work
    validate_reading(records, artifacts, dict(kind="reading", version_id=reading["version_id"], reading_id=reading["id"]))
    stored = records.get("reading", {}).get(reading["id"])
    if stored != reading:
        raise ResearchError("problem_publication_correspondence_unbound", "Use the exact stored reading")
    work = exact_work(records, reading["version_id"])
    bundle = records["source_bundle"][reading["bundle_id"]]
    source = records.get("source", {}).get(bundle["source_id"])
    captures = [row for row in work.get("fulltexts", []) if row.get("source_id") == bundle["source_id"]
                and (row.get("original") or {}).get("sha256") == bundle["original_sha256"]
                and row.get("availability") == "available" and row.get("extraction_status") == "extracted"
                and not is_component(row)]
    if len(captures) != 1 or source is None or bundle["version_id"] != reading["version_id"]:
        raise ResearchError("problem_publication_correspondence_unbound", "Bind one exact available main-body capture")
    capture = captures[0]
    artifacts.read(capture["original"])
    artifacts.read(capture["text"])
    return dict(version_id=work["id"], work_digest=digest(work), reading_id=reading["id"], reading_digest=digest(reading),
                bundle_id=bundle["id"], bundle_record_digest=digest(bundle), source_id=source["id"],
                source_digest=digest(source), capture_digest=digest(capture),
                original_sha256=capture["original"]["sha256"], extraction_sha256=capture["text"]["sha256"])


def selected_witness_references(records):
    from .problem_claims import find_assessment, find_current_statement
    assessment, statement = find_assessment(records), find_current_statement(records)
    if assessment is None or statement is None or assessment["statement_id"] != statement["id"]:
        return []
    references = {}
    for item in assessment.get("items", {}).values():
        for reference in item["evidence"]:
            if (reference.get("kind") == "record" and reference.get("record_kind") == "local_artifact"
                    and isinstance(reference.get("id"), str) and reference["id"].startswith("publication-correspondence:")):
                references[digest(reference)] = reference
    return [references[key] for key in sorted(references)]


def resolve_citation_identity(records, artifacts, reading, *, named_version=None):
    from .problem_citation_metadata import resolve_citation_metadata, validate_publication_correspondence
    from .problem_evidence import find_citation_locator, find_reading_locator
    artifacts = Evaluation.of(records, artifacts)
    acquired = reading_identity(records, artifacts, reading)
    version = reading["version_id"]
    if named_version is not None and named_version != version:
        raise ResearchError("invalid_input", "Select the eligible exact reading before naming its citation version")
    selected, correspondence, witnesses, pin = acquired, None, [], None
    if named_version is None and version.startswith("arxiv:"):
        targets = {}
        for reference in selected_witness_references(records):
            try:
                validation = validate_publication_correspondence(records, artifacts, reference, reading=reading)
            except ResearchError as error:
                if error.code != "problem_publication_correspondence_unsupported":
                    raise
                continue
            if validation is None:
                continue
            journal = validation["journal"]
            target = digest([journal["reading_id"], journal["reading_digest"], digest(journal["material"]),
                             validation["journal_metadata"]])
            targets.setdefault(target, []).append(validation)
        if len(targets) == 1:
            validations = sorted(next(iter(targets.values())), key=lambda row: digest(row["witness"]))
            validation = validations[0]
            selected = {key: validation["journal"][key] for key in MATERIAL_IDENTITY_KEYS}
            correspondence = dict(evidence=validation, digest=digest(validation))
            witnesses = [row["witness"] for row in validations]
            pin = validation["journal_metadata"]["assertion_id"]
    work = records["work"][selected["version_id"]]
    bundle = records["source_bundle"][selected["bundle_id"]]
    locator = find_citation_locator(work, bundle["units"], citation_policy=EDITION_CITATION_POLICY)
    if locator is None:
        location = find_reading_locator(records, artifacts, records["reading"][selected["reading_id"]])
        locator = None if location is None else location["url"]
    if locator is None:
        raise ResearchError("problem_citation_locator_missing", "Record a DOI, arXiv id or HTTPS locator for the read source",
                            {"version_id": selected["version_id"], "reading_id": selected["reading_id"]})
    metadata = resolve_citation_metadata(records, artifacts, selected["version_id"], registry_assertion_id=pin)
    return dict(acquired=acquired, selected=selected, locator=locator, metadata=metadata,
                correspondence=correspondence, correspondence_witnesses=witnesses)


def describe_citation_diagnostics(records, identities):
    rows = []
    from .identities import normalize_identifier
    for identity in identities:
        version = identity["selected"]["version_id"]
        rows.append(dict(code="SRC-EDITION", version_id=version, candidate_locator=None,
                         message=SRC_EDITION_TEXT.format(version_id=version)))
        acquired = identity["acquired"]["version_id"]
        if acquired.startswith("arxiv:") and identity["correspondence"] is None:
            candidates = {normalize_identifier(alias)[4:] for alias in records["work"][acquired].get("aliases", [])
                          if alias.startswith("doi:")}
            for candidate in sorted(candidates):
                rows.append(dict(code="SRC-EDITION-FALLBACK", version_id=version, candidate_locator=candidate,
                                 message=SRC_EDITION_FALLBACK_TEXT.format(version_id=version, candidate_locator=candidate)))
    return rows


def citation_manifest_fields(projected, revision, *, override=False):
    if type(revision) is not int or revision < 0:
        raise ResearchError("problem_citation_snapshot_unavailable", "Supply the authenticated composition revision")
    value = dict(schema=EDITION_EXPORT_SCHEMA, citation_policy=EDITION_CITATION_POLICY,
                 citation_snapshot_revision=revision, citation_bindings=projected["citation_bindings"],
                 citation_diagnostics=projected["citation_diagnostics"],
                 missing_registry_citations=projected["missing_registry_citations"])
    if override:
        value["omitted_citation_bindings"] = projected["omitted_citation_bindings"]
    return value


def export_citation_options(manifest):
    """Select stored rendering semantics independently of registry capture presence."""
    from .problem_delivery import (_REFERENCE_EXPORT_SCHEMA, _OVERRIDE_CITATIONS_EXPORT_SCHEMA,
                                   _REGISTRY_CITATIONS_EXPORT_SCHEMA)
    if not isinstance(manifest, dict):
        raise ResearchError("problem_citation_binding_ambiguous", "Supply a supported export manifest object")
    schema = manifest.get("schema")
    if schema not in (None, _REFERENCE_EXPORT_SCHEMA, _OVERRIDE_CITATIONS_EXPORT_SCHEMA,
                      _REGISTRY_CITATIONS_EXPORT_SCHEMA, EDITION_EXPORT_SCHEMA):
        raise ResearchError("problem_citation_binding_ambiguous", "The export schema is unsupported")
    current = schema == EDITION_EXPORT_SCHEMA
    if current and manifest.get("citation_policy") != EDITION_CITATION_POLICY:
        raise ResearchError("problem_citation_policy_invalid", "The v5 export must use edition-bound-v1")
    return dict(include_references=schema is not None,
                use_registry=schema == _REGISTRY_CITATIONS_EXPORT_SCHEMA,
                citation_policy=EDITION_CITATION_POLICY if current else LEGACY_CITATION_POLICY,
                citation_snapshot_revision=manifest.get("citation_snapshot_revision") if current else None)


def resolve_export_citation_bindings(records, artifacts, manifest):
    """Recompose the complete manifest before returning the nine T606 association keys."""
    from .problem_delivery import build_override_projection, build_projection
    options = export_citation_options(manifest)
    current = options["citation_policy"] == EDITION_CITATION_POLICY
    if current:
        records, artifacts = read_citation_snapshot(records, artifacts, options["citation_snapshot_revision"])
        validate_edition_manifest_shape(manifest)
    else:
        # Legacy callers must establish their historical association before entry.
        if not hasattr(records, "read_snapshot"):
            raise ResearchError("problem_citation_binding_ambiguous", "Select an authenticated historical citation snapshot")
        artifacts = Evaluation.of(records, artifacts)
    if manifest.get("gate") == "bypassed":
        if not current:
            _validate_override_manifest_envelope(manifest)
        override = records.get("gate_override", {}).get(manifest.get("override_id"))
        if override is None:
            raise ResearchError("problem_citation_binding_ambiguous", "The selected export authority is unavailable")
        files, rebuilt = build_override_projection(records, artifacts, override,
            citation_spec=manifest.get("citation_spec"), authority=manifest.get("authority"), **options)
    else:
        files, rebuilt = build_projection(records, artifacts, **options)
    if rebuilt != manifest:
        raise ResearchError("problem_citation_binding_ambiguous", "The export does not equal its authenticated citation composition")
    if current:
        bindings = rebuilt["citation_bindings"]
        return [dict(reference_index=row["reference_index"], version_id=row["selected"]["version_id"],
                     work_digest=row["selected"]["work_digest"], reading_id=row["selected"]["reading_id"],
                     reading_digest=row["selected"]["reading_digest"], locator=row["locator"],
                     **{key: row["metadata"][key] for key in ("metadata_id", "metadata_digest", "metadata_revision")})
                for row in bindings]
    from .problem_evidence import collect_readings, select_citation_readings, project_override_citations
    from .problem_citation_metadata import find_citation_metadata
    import json
    if manifest.get("citation_spec") is not None:
        selected = project_override_citations(records, artifacts, manifest["citation_spec"],
                                              use_registry=options["use_registry"], _include_readings=True)["selected_readings"][:50]
    else:
        selected = select_citation_readings(records, collect_readings(records))
    citations = json.loads(files["citations.json"])
    result = []
    for index, (reading, citation) in enumerate(zip(selected, citations), 1):
        metadata = find_citation_metadata(records, reading["version_id"])
        result.append(dict(reference_index=index, version_id=reading["version_id"],
            work_digest=digest(records["work"][reading["version_id"]]), reading_id=reading["id"], reading_digest=digest(reading),
            locator=citation["locator"], metadata_id=None if metadata is None else metadata["id"],
            metadata_digest=None if metadata is None else digest(metadata),
            metadata_revision=None if metadata is None else metadata["recorded_revision"]))
    return result


def _validate_override_manifest_envelope(manifest):
    from .operations import text
    from .problem_evidence import validate_override_citation_spec
    from .problem_export_history import has_export_authority
    code = "problem_citation_binding_ambiguous"
    text(manifest.get("override_id"), "Override ID", code=code)
    if "authority" in manifest and not has_export_authority(manifest["authority"]):
        raise ResearchError(code, "Use complete evaluated export authority")
    if "citation_spec" in manifest:
        try:
            normalized = validate_override_citation_spec({"citations": manifest["citation_spec"]})
        except ResearchError as error:
            raise ResearchError(code, "Use a valid normalized override citation specification") from error
        if normalized != manifest["citation_spec"]:
            raise ResearchError(code, "Use the normalized override citation specification")


def validate_edition_manifest_shape(manifest):
    """Recognize v5 structure without claiming authenticated citation provenance."""
    from .operations import fields, text
    from .problem_citation_metadata import (_correspondence_hash, _correspondence_schema,
                                             _correspondence_identifier)
    code = "problem_citation_binding_ambiguous"
    fields(manifest, (), optional=None, code=code)
    required = ("schema", "citation_policy", "citation_snapshot_revision", "citation_bindings", "citation_diagnostics",
        "missing_registry_citations", "statement_id", "statement_digest", "problem_evidence_digest", "decision_id",
        "area", "formal_statement_language", "files")
    if manifest.get("gate") == "bypassed":
        required += ("override_id", "gate", "authority", "citation_spec", "citation_counts", "uncited_relevant_works",
                     "omitted_citation_bindings")
    fields(manifest, required, ("supplied_texts",), code=code)
    if manifest.get("gate") == "bypassed":
        _validate_override_manifest_envelope(manifest)
    if manifest["schema"] != EDITION_EXPORT_SCHEMA:
        raise ResearchError(code, "Use the exact v5 export schema")
    if (manifest.get("citation_policy") != EDITION_CITATION_POLICY
            or type(manifest.get("citation_snapshot_revision")) is not int or manifest["citation_snapshot_revision"] < 0):
        raise ResearchError(code, "Use an explicit v5 citation policy and revision")
    metadata_keys = ("kind", "version_id", "title", "authors", "metadata_id", "metadata_digest", "metadata_revision",
        "registry_assertion_id", "registry_assertion_digest", "registry_source_id", "registry_source_digest",
        "registry_response_sha256", "registry_revision", "work_digest")

    def record_reference(reference):
        fields(reference, ("kind", "record_kind", "id", "digest"), code=code)
        if reference["kind"] != "record" or reference["record_kind"] != "local_artifact":
            raise ResearchError(code, "Select typed correspondence witnesses")
        text(reference["id"], "Witness ID", code=code)
        _correspondence_hash(reference["digest"])

    def reading_identity_shape(value):
        fields(value, MATERIAL_IDENTITY_KEYS, code=code)
        _correspondence_identifier(value["version_id"])
        for key in MATERIAL_IDENTITY_KEYS:
            if key.endswith(("digest", "sha256")):
                _correspondence_hash(value[key])
            else:
                text(value[key], key, code=code)

    for key, start in (("citation_bindings", 1), ("omitted_citation_bindings", 51)):
        if key == "omitted_citation_bindings" and manifest.get("gate") != "bypassed":
            continue
        rows = manifest.get(key)
        if not isinstance(rows, list):
            raise ResearchError(code, "Supply ordered citation bindings")
        for index, row in enumerate(rows, start):
            fields(row, ("acquired", "selected", "locator", "metadata", "correspondence", "correspondence_witnesses", "reference_index"), code=code)
            if type(row["reference_index"]) is not int or row["reference_index"] != index:
                raise ResearchError(code, "Bind citation references in order")
            reading_identity_shape(row["acquired"])
            reading_identity_shape(row["selected"])
            text(row["locator"], "Citation locator", code=code)
            metadata = row["metadata"]
            fields(metadata, metadata_keys, ("year",), code=code)
            if (metadata["kind"] not in ("registry", "citation_metadata", "work")
                    or not isinstance(metadata["authors"], list)
                    or not all(isinstance(name, str) for name in metadata["authors"])):
                raise ResearchError(code, "Bind display values to one metadata identity")
            for name in ("title", "version_id"):
                text(metadata[name], name, code=code)
            _correspondence_hash(metadata["work_digest"])
            for name in metadata_keys:
                if name.endswith(("digest", "sha256")) and metadata[name] is not None:
                    _correspondence_hash(metadata[name])
                if name.endswith("revision") and metadata[name] is not None and (type(metadata[name]) is not int or metadata[name] < 0):
                    raise ResearchError(code, "Bind authenticated metadata revisions")
            if "year" in metadata:
                import re
                if not isinstance(metadata["year"], str) or not re.fullmatch("[0-9]{4}", metadata["year"]):
                    raise ResearchError(code, "Use a four-digit selected year")
            if not isinstance(row["correspondence_witnesses"], list):
                raise ResearchError(code, "List selected correspondence witnesses")
            for reference in row["correspondence_witnesses"]:
                record_reference(reference)
            correspondence = row["correspondence"]
            if correspondence is None:
                continue
            fields(correspondence, ("evidence", "digest"), code=code)
            validation = correspondence["evidence"]
            extra = ("witness", "assessment_id", "assessment_digest", "checked_records", "checked_artifacts")
            witness_keys = ("schema", "statement_id", "statement_digest", "relationship_kind", "acquired", "journal",
                "journal_identifier", "journal_identifier_link", "journal_metadata", "cited_text_sha256")
            fields(validation, (*witness_keys, *extra), code=code)
            if validation["schema"] != "exactory-publication-correspondence-validation-v1":
                raise ResearchError(code, "Use a supported correspondence validation")
            _correspondence_schema(dict({name: validation[name] for name in witness_keys},
                                        schema="exactory-publication-correspondence-v1"))
            record_reference(validation["witness"])
            text(validation["assessment_id"], "Assessment ID", code=code)
            _correspondence_hash(validation["assessment_digest"])
            if not isinstance(validation["checked_records"], list) or not isinstance(validation["checked_artifacts"], list):
                raise ResearchError(code, "List checked correspondence records and artifacts")
            from .problem_citation_metadata import _correspondence_artifact
            for artifact in validation["checked_artifacts"]:
                _correspondence_artifact(artifact)
            for checked in validation["checked_records"]:
                fields(checked, ("record_kind", "id", "digest"), code=code)
                text(checked["record_kind"], "Record kind", code=code)
                text(checked["id"], "Record ID", code=code)
                _correspondence_hash(checked["digest"])
            _correspondence_hash(correspondence["digest"])
            if digest(validation) != correspondence["digest"]:
                raise ResearchError(code, "Recompute correspondence validation digests")
    diagnostics = manifest.get("citation_diagnostics")
    if not isinstance(diagnostics, list):
        raise ResearchError(code, "Supply citation diagnostics")
    for row in diagnostics:
        fields(row, ("code", "version_id", "candidate_locator", "message"), code=code)
        if row["code"] not in ("SRC-EDITION", "SRC-EDITION-FALLBACK"):
            raise ResearchError(code, "Use supported citation diagnostics")
        for name in ("version_id", "message"):
            text(row[name], name, code=code)
        if row["candidate_locator"] is not None:
            text(row["candidate_locator"], "Candidate locator", code=code)
