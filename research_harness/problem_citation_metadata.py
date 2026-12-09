"""Immutable citation text supported by exact byte spans of retained captures."""

from __future__ import annotations

import re
import json
import shlex

from .errors import ResearchError
from .evidence import digest
from .operations import fields, immutable_record, prepared_mutation, text
from .problem_claims import require_problem


REGISTRY_CAPTURE_COMMAND = (
    "printf '%s\\n' {payload} > registry-citation.json && "
    "exactory-research acquire --workspace . --file registry-citation.json "
    "--expected-revision REVISION --request-id NEW_REQUEST_ID")


def read_registry_assertion(records, artifacts, identifier):
    """Read the latest captured assertion of this registry identity, never an alias."""
    from .identities import family_id, version_of
    from .operations import timestamp
    from .providers import Arxiv, Crossref, DataCite
    providers = {"arxiv": Arxiv, "crossref": Crossref, "datacite": DataCite}
    candidates = []
    for assertion in records.get("work_assertion", {}).values():
        source = records.get("source", {}).get(assertion["source_id"])
        if (source is None or source.get("status") != "captured" or not source.get("response_complete")
                or source["provider"] not in providers):
            continue
        if (identifier.startswith("doi:") and source["provider"] == "arxiv"
                or identifier.startswith("arxiv:") and source["provider"] != "arxiv"):
            continue
        exact = assertion["id"] == identifier
        if not exact and not (identifier.startswith("arxiv:") and version_of(identifier) is None
                              and source.get("requested_identifier") == identifier
                              and family_id(assertion["id"]) == identifier):
            continue
        if source["provider"] == "arxiv" and assertion["source_locator"]["type"] != "atom_entry":
            continue
        revision = records.get("acquisition_operation", {}).get(source["operation_id"], {}).get("admission_revision", 0)
        candidates.append((timestamp(source["captured_at"]), revision, assertion["assertion_id"], assertion, source))
    if not candidates:
        return None
    _, _, _, assertion, source = max(candidates, key=lambda row: row[:3])
    page = providers[source["provider"]]().parse(artifacts.read(source["response"]))
    return next(row for row in page.works if row["id"] == assertion["id"]
                and row["source_locator"] == assertion["source_locator"])


def compose_citation(records, artifacts, work, locator, *, use_registry=True, citation_policy="legacy", identity=None):
    """Compose both citation files from the same locator and metadata values."""
    from .problem_citation_editions import EDITION_CITATION_POLICY, require_citation_policy
    require_citation_policy(citation_policy)
    if citation_policy == EDITION_CITATION_POLICY:
        if identity is None or identity["locator"] != locator:
            raise ResearchError("problem_citation_binding_ambiguous", "Compose from a resolved citation identity")
        values = identity["metadata"]
        citation = ". ".join(part for part in (", ".join(values["authors"]), values["title"], values.get("year", "")) if part)
        bibliography = {"title": values["title"], "authors": values["authors"]}
        version = identity["selected"]["version_id"]
        if version.startswith(("doi:", "arxiv:")):
            kind, value = version.split(":", 1)
            bibliography["doi" if kind == "doi" else "arxivId"] = value
        fallback = None
        if version.startswith(("doi:", "arxiv:")) and values["kind"] != "registry":
            payload = {"identifier": version}
            if version.startswith("arxiv:"):
                payload["provider"] = "arxiv"
            fallback = dict(work_id=work.get("work_id", work["id"]), version_id=version, locator=locator,
                capture_command=REGISTRY_CAPTURE_COMMAND.format(payload=shlex.quote(json.dumps(payload, sort_keys=True))))
        return dict(citation=dict(citation=citation, locator=locator),
                    reference=dict(referenceString=citation, bibliography=bibliography), fallback=fallback)
    from .identities import normalize_identifier
    identifier = normalize_identifier("url:" + locator if locator.startswith("https://") else locator)
    registry_identifier = identifier if identifier.startswith(("doi:", "arxiv:")) else None
    metadata = find_citation_metadata(records, work["id"])
    if metadata is not None:
        validate_citation_metadata(records, artifacts, metadata)
    registry = (read_registry_assertion(records, artifacts, registry_identifier)
                if use_registry and registry_identifier is not None else None)
    values = registry if registry is not None else metadata if metadata is not None else work
    authors = [row if isinstance(row, str) else row.get("name", "") for row in values.get("authors", [])]
    citation = ". ".join(part for part in (", ".join(authors), values["title"],
                        str((metadata if metadata is not None else work).get("year") or "")) if part)
    bibliography = {"title": values["title"], "authors": authors}
    if registry_identifier is not None:
        kind, value = registry_identifier.split(":", 1)
        bibliography["doi" if kind == "doi" else "arxivId"] = value
    fallback = None
    if use_registry and registry_identifier is not None and registry is None:
        provider = "arxiv" if identifier.startswith("arxiv:") else None
        payload = {"identifier": identifier}
        if provider is not None:
            payload["provider"] = provider
        fallback = {"work_id": work.get("work_id", work["id"]), "version_id": work["id"],
                    "locator": locator, "capture_command": REGISTRY_CAPTURE_COMMAND.format(
                        payload=shlex.quote(json.dumps(payload, sort_keys=True)))}
    return {"citation": {"citation": citation, "locator": locator},
            "reference": {"referenceString": citation, "bibliography": bibliography},
            "fallback": fallback}


def find_citation_metadata(records, version_id):
    return max((row for row in records.get("problem_citation_metadata", {}).values()
                if row["version_id"] == version_id),
               key=lambda row: (row["recorded_revision"], row["id"]), default=None)


def _validate_schema(value, *, stored=False):
    fields(value, ("id", "version_id", "title", "authors", "evidence"),
           ("year", "provenance", "recorded_revision") if stored else ("year",))
    for key in ("id", "version_id", "title"):
        text(value[key], "Citation " + key)
    if not isinstance(value["authors"], list) or not value["authors"]:
        raise ResearchError("invalid_input", "Citation authors must be a nonempty ordered array")
    for author in value["authors"]:
        text(author, "Citation author")
    if "year" in value and (not isinstance(value["year"], str) or not re.fullmatch(r"[0-9]{4}", value["year"])):
        raise ResearchError("invalid_input", "Citation year must be four ASCII digits")
    fields(value["evidence"], ("title", "authors", "year") if "year" in value else ("title", "authors"))
    authors = value["evidence"]["authors"]
    if not isinstance(authors, list) or len(authors) != len(value["authors"]):
        raise ResearchError("invalid_input", "Give one evidence span for each author, in order")
    for _, span in _field_spans(value):
        fields(span, ("kind", "source_id", "sha256", "start", "end"))
        text(span["source_id"], "Citation source ID")
        if (span["kind"] not in ("fulltext", "response") or not isinstance(span["sha256"], str)
                or not re.fullmatch(r"[0-9a-f]{64}", span["sha256"])
                or type(span["start"]) is not int or type(span["end"]) is not int
                or not 0 <= span["start"] < span["end"]):
            raise ResearchError("invalid_input", "Use a retained fulltext or response and valid UTF-8 byte offsets")


def _field_spans(value):
    yield value["title"], value["evidence"]["title"]
    yield from zip(value["authors"], value["evidence"]["authors"])
    if "year" in value:
        yield value["year"], value["evidence"]["year"]


def _field_map(value, rows):
    rows = iter(rows)
    result = {"title": next(rows), "authors": [next(rows) for _ in value["authors"]]}
    if "year" in value:
        result["year"] = next(rows)
    return result


def _resolve_span(records, artifacts, work, field_value, span):
    affected = {"source_id": span["source_id"], "sha256": span["sha256"]}
    source = records.get("source", {}).get(span["source_id"])
    if source is None:
        raise ResearchError("unknown_source", "Import or capture the original response first", affected)
    if source.get("status") != "captured" or source.get("response_complete") is not True or source.get("response") is None:
        raise ResearchError("source_pending", "Citation evidence requires a complete captured response", affected)
    capture = None
    artifact = source["response"]
    if span["kind"] == "fulltext":
        captures = [row for row in work.get("fulltexts", []) if row.get("source_id") == span["source_id"]
                    and (row.get("text") or {}).get("sha256") == span["sha256"]]
        if not captures:
            raise ResearchError("problem_citation_evidence_unbound", "Bind an extracted text of this exact version", affected)
        capture = next((row for row in captures if row.get("availability") == "available"
                        and row.get("extraction_status") == "extracted"), None)
        if capture is None:
            raise ResearchError("source_pending", "Citation evidence requires an available full-text capture", affected)
        artifact = capture["text"]
    if artifact["sha256"] != span["sha256"]:
        raise ResearchError("problem_citation_evidence_unbound", "Use the retained object's exact hash", affected)
    try:
        # Verify the original response as well as any derived text through the store.
        original = artifacts.read(source["response"])
        data = original if span["kind"] == "response" else artifacts.read(artifact)
    except ResearchError as error:
        if error.code == "artifact_missing":
            raise ResearchError("problem_citation_evidence_unbound", "Retain the captured evidence object", affected) from error
        raise
    try:
        content = data.decode("utf-8")
        if span["end"] > len(data):
            raise ValueError()
        before = data[:span["start"]].decode("utf-8")
        selected = data[span["start"]:span["end"]].decode("utf-8")
    except (UnicodeError, ValueError) as error:
        raise ResearchError("invalid_input", "Citation offsets must be UTF-8 byte boundaries within valid UTF-8", affected) from error
    if data[span["start"]:span["end"]] != field_value.encode("utf-8"):
        raise ResearchError("problem_citation_span_mismatch", "Citation text must equal the selected bytes exactly", affected)
    # Provenance identifies originals without delivering their full bodies as attachments.
    provenance = {"source": {key: source[key] for key in (
        "id", "provider", "url", "captured_at", "capture_method", "content_scope", "origin_verified", "imported") if key in source},
        "source_digest": digest(source), "response_sha256": source["response"]["sha256"]}
    if capture is not None:
        provenance.update(capture_digest=digest(capture), text_sha256=artifact["sha256"],
                          original_sha256=(capture.get("original") or {}).get("sha256"))
    start = max(0, len(before) - 256)
    end = min(len(content), len(before) + len(selected) + 256)
    excerpt = {"text": content[start:end], "start": len(content[:start].encode("utf-8")),
               "end": len(content[:end].encode("utf-8"))}
    return provenance, excerpt


def require_citation_metadata_work(records, version_id):
    """Return the work of version_id when a citation metadata record may name it: an existing URL work with no DOI
    and no arXiv identity."""
    work = records.get("work", {}).get(version_id)
    if (work is None or not version_id.startswith("url:")
            or any(identifier.startswith(("doi:", "arxiv:")) for identifier in [work["id"], *work.get("aliases", [])])
            or work.get("doi") or work.get("arxiv_id")):
        raise ResearchError("problem_citation_work_ineligible", "Use an existing URL work without a DOI or arXiv identity",
                            {"version_id": version_id})
    return work


def validate_citation_metadata(records, artifacts, value):
    """Revalidate a payload or stored record; return field provenance and byte-bound excerpts."""
    from .problem_evidence import validate_reading
    require_problem(records)
    _validate_schema(value, stored=True)
    work = require_citation_metadata_work(records, value["version_id"])
    resolved = [_resolve_span(records, artifacts, work, field_value, span) for field_value, span in _field_spans(value)]
    provenance = _field_map(value, [row[0] for row in resolved])
    if "provenance" in value and value["provenance"] != provenance:
        raise ResearchError("problem_citation_evidence_unbound", "The retained capture provenance has changed")
    for reading in records.get("reading", {}).values():
        if reading["version_id"] != value["version_id"] or reading["depth"] != "fulltext":
            continue
        try:
            validate_reading(records, artifacts, {"kind": "reading", "version_id": value["version_id"], "reading_id": reading["id"]})
            break
        except ResearchError as error:
            if error.code == "artifact_corrupt":
                raise
    else:
        raise ResearchError("problem_value_reading_missing", "Complete a valid full reading of this exact URL work",
                            {"version_id": value["version_id"]})
    return provenance, _field_map(value, [row[1] for row in resolved])


def record_citation_metadata(store, payload, *, expected_revision, request_id):
    from .problem_evidence import validate_citation_write_field
    artifacts = store.build_artifact_store()

    def prepare(records, value):
        require_problem(records)
        title, authors, year = value.get("title"), value.get("authors"), value.get("year", "")
        components = [title, *authors] if isinstance(authors, list) and authors else []
        if components and all(isinstance(part, str) and part.strip() for part in components) and isinstance(year, str):
            citation = ". ".join(part for part in (", ".join(authors), title, year) if part)
            validate_citation_write_field("citation", citation, value)
        _validate_schema(value)
        provenance, _ = validate_citation_metadata(records, artifacts, value)
        saved = records.get("problem_citation_metadata", {}).get(value["id"])
        record = dict(value, provenance=provenance,
                      recorded_revision=saved["recorded_revision"] if saved else expected_revision + 1)
        return [immutable_record(records, "problem_citation_metadata", value["id"], record)], record

    return prepared_mutation(store, "problem.citation_metadata", payload, prepare,
                             expected_revision=expected_revision, request_id=request_id)


def describe_citation_metadata(records, artifacts, record):
    provenance, excerpts = validate_citation_metadata(records, artifacts, record)
    return dict({key: record[key] for key in ("id", "version_id", "title", "authors", "evidence", "year") if key in record},
                digest=digest(record), provenance=provenance, excerpts=excerpts,
                cite={"kind": "record", "record_kind": "problem_citation_metadata", "id": record["id"]})


def _read_exact_registry(records, artifacts, identifier, *, assertion_id=None):
    """Return parsed values and the exact retained assertion and source."""
    from .operations import timestamp
    from .providers import Arxiv, Crossref, DataCite
    providers = {"arxiv": Arxiv, "crossref": Crossref, "datacite": DataCite}
    candidates = []
    for key, assertion in records.get("work_assertion", {}).items():
        source = records.get("source", {}).get(assertion["source_id"])
        if (assertion["id"] != identifier or assertion_id is not None and key != assertion_id
                or source is None or source.get("status") != "captured" or source.get("response_complete") is not True
                or source.get("provider") not in providers):
            continue
        if ((identifier.startswith("doi:") and source["provider"] == "arxiv")
                or (identifier.startswith("arxiv:") and (source["provider"] != "arxiv"
                    or assertion["source_locator"]["type"] != "atom_entry"))):
            continue
        revision = records.get("acquisition_operation", {}).get(source["operation_id"], {}).get("admission_revision", 0)
        candidates.append((timestamp(source["captured_at"]), revision, assertion["assertion_id"], assertion, source))
    if not candidates:
        return None
    _, _, _, assertion, source = max(candidates, key=lambda row: row[:3])
    page = providers[source["provider"]]().parse(artifacts.read(source["response"]))
    matches = [row for row in page.works if row["id"] == identifier and row["source_locator"] == assertion["source_locator"]]
    if len(matches) != 1:
        raise ResearchError("problem_publication_correspondence_unbound", "Reparse the exact retained registry identity and locator")
    return matches[0], assertion, source


def _citation_year(values):
    from datetime import date, datetime
    year = values.get("year")
    if type(year) in (str, int) and re.fullmatch(r"[0-9]{4}", str(year)) and int(year) > 0:
        return str(year)
    value = values.get("publication_date")
    if not isinstance(value, str):
        return None
    if re.fullmatch(r"[0-9]{4}-[0-9]{2}-[0-9]{2}T.+", value):
        try:
            datetime.fromisoformat(value.replace("Z", "+00:00"))
        except ValueError:
            return None
        return value[:4]
    if not re.fullmatch(r"[0-9]{4}(?:-[0-9]{2}(?:-[0-9]{2})?)?", value):
        return None
    try:
        parts = list(map(int, value.split("-")))
        date(*(parts + [1] * (3 - len(parts))))
    except ValueError:
        return None
    return value[:4]


def resolve_citation_metadata(records, artifacts, version_id, *, registry_assertion_id=None):
    """Resolve all display values and their provenance from one exact identity."""
    from .evaluation import Evaluation
    from .source_links import exact_work
    artifacts = Evaluation.of(records, artifacts)
    work = exact_work(records, version_id)
    registry = (_read_exact_registry(records, artifacts, version_id, assertion_id=registry_assertion_id)
                if version_id.startswith(("doi:", "arxiv:")) else None)
    if registry_assertion_id is not None and registry is None:
        raise ResearchError("problem_publication_correspondence_unbound", "Retain the pinned journal registry assertion")
    metadata = None
    if registry is None and version_id.startswith("url:"):
        metadata = find_citation_metadata(records, version_id)
        if metadata is not None:
            validate_citation_metadata(records, artifacts, metadata)
    values = registry[0] if registry is not None else metadata if metadata is not None else work
    result = dict(kind="registry" if registry else "citation_metadata" if metadata else "work", version_id=version_id,
        title=values["title"], authors=[row if isinstance(row, str) else row.get("name", "") for row in values.get("authors", [])],
        metadata_id=None if metadata is None else metadata["id"], metadata_digest=None if metadata is None else digest(metadata),
        metadata_revision=None if metadata is None else metadata["recorded_revision"],
        registry_assertion_id=None, registry_assertion_digest=None, registry_source_id=None, registry_source_digest=None,
        registry_response_sha256=None, registry_revision=None, work_digest=digest(work))
    if registry is not None:
        _, assertion, source = registry
        authenticated = records
        if not hasattr(authenticated, "_history"):
            from .problem_citation_editions import _authenticated_citation_history
            if artifacts.root is None:
                raise ResearchError("problem_citation_snapshot_unavailable", "Retain the registry creation history")
            authenticated = _authenticated_citation_history(artifacts)
        history = authenticated._history
        versions = history._versions.get("work_assertion", {}).get(assertion["assertion_id"], [])
        if (not versions or versions[0][0] > authenticated.read_revision()
                or history.read_record("work_assertion", assertion["assertion_id"], authenticated.read_revision()) != assertion):
            raise ResearchError("problem_publication_correspondence_unbound", "Authenticate the registry assertion")
        revision = versions[0][0]
        result.update(registry_assertion_id=assertion["assertion_id"], registry_assertion_digest=digest(assertion),
            registry_source_id=source["id"], registry_source_digest=digest(source),
            registry_response_sha256=source["response"]["sha256"], registry_revision=revision)
    year = _citation_year(values)
    if year is not None:
        result["year"] = year
    return result


_CORRESPONDENCE_INVALID = "problem_publication_correspondence_invalid"
_CORRESPONDENCE_UNBOUND = "problem_publication_correspondence_unbound"


def _correspondence_hash(value):
    if not isinstance(value, str) or not re.fullmatch(r"[0-9a-f]{64}", value):
        raise ResearchError(_CORRESPONDENCE_INVALID, "Use a lowercase SHA-256 digest")


def _correspondence_identifier(value, *, doi=False):
    from .identities import normalize_identifier, version_of
    try:
        if (not isinstance(value, str) or normalize_identifier(value) != value
                or value.startswith("arxiv:") and version_of(value) is None or doi and not value.startswith("doi:")):
            raise ValueError()
    except (ResearchError, ValueError) as error:
        raise ResearchError(_CORRESPONDENCE_INVALID, "Use a canonical exact edition identifier") from error


def _correspondence_artifact(value):
    from .artifacts import validate_reference
    fields(value, ("path", "sha256", "size", "media_type"), code=_CORRESPONDENCE_INVALID)
    try:
        validate_reference(value)
    except ResearchError as error:
        raise ResearchError(_CORRESPONDENCE_INVALID, "Use a complete content-addressed artifact descriptor") from error


def _correspondence_link(value):
    fields(value, ("version_id", "source_id", "artifact", "locator"), code=_CORRESPONDENCE_INVALID)
    _correspondence_identifier(value["version_id"])
    text(value["source_id"], "Source ID", code=_CORRESPONDENCE_INVALID)
    _correspondence_artifact(value["artifact"])
    locator = value["locator"]
    fields(locator, ("kind", "start", "end", "sha256"), code=_CORRESPONDENCE_INVALID)
    _correspondence_hash(locator["sha256"])
    if (locator["kind"] != "span" or type(locator["start"]) is not int or type(locator["end"]) is not int
            or not 0 <= locator["start"] < locator["end"]):
        raise ResearchError(_CORRESPONDENCE_INVALID, "Use a nonempty Unicode span in the exact extraction")


def _correspondence_schema(value):
    from .problem_citation_editions import MATERIAL_IDENTITY_KEYS
    fields(value, ("schema", "statement_id", "statement_digest", "relationship_kind", "acquired", "journal",
        "journal_identifier", "journal_identifier_link", "journal_metadata", "cited_text_sha256"), code=_CORRESPONDENCE_INVALID)
    if (value["schema"] != "exactory-publication-correspondence-v1"
            or value["relationship_kind"] != "journal_supports_identical_cited_material"):
        raise ResearchError(_CORRESPONDENCE_INVALID, "Use the supported material-specific correspondence schema")
    text(value["statement_id"], "Statement ID", code=_CORRESPONDENCE_INVALID)
    for key in ("statement_digest", "cited_text_sha256"):
        _correspondence_hash(value[key])
    _correspondence_identifier(value["journal_identifier"], doi=True)
    _correspondence_link(value["journal_identifier_link"])
    for name in ("acquired", "journal"):
        block = value[name]
        fields(block, (*MATERIAL_IDENTITY_KEYS, "material"), code=_CORRESPONDENCE_INVALID)
        _correspondence_identifier(block["version_id"])
        for key in MATERIAL_IDENTITY_KEYS:
            if key.endswith(("digest", "sha256")):
                _correspondence_hash(block[key])
            else:
                text(block[key], key, code=_CORRESPONDENCE_INVALID)
        _correspondence_link(block["material"])
    pin = value["journal_metadata"]
    fields(pin, ("assertion_id", "assertion_digest", "source_id", "source_digest", "response_sha256"), code=_CORRESPONDENCE_INVALID)
    for key in pin:
        if key.endswith(("digest", "sha256")):
            _correspondence_hash(pin[key])
        else:
            text(pin[key], key, code=_CORRESPONDENCE_INVALID)


def _unsupported_correspondence(reason):
    raise ResearchError("problem_publication_correspondence_unsupported", "The retained correspondence does not support substitution",
                        {"reason": reason})


def validate_publication_correspondence(records, artifacts, reference, *, reading):
    """Authenticate identical inspected material, never equivalence of complete papers."""
    import hashlib
    from .components import is_component
    from .evaluation import Evaluation
    from .problem_claims import find_assessment, find_current_statement, compute_statement_digest
    from .problem_evidence import resolve_assessment_record, validate_reading
    from .reading import validate_read_evidence
    from .source_links import admits_capture_class, complete_original, read_locator
    from .strategy import evidence
    from .providers import _json
    artifacts = Evaluation.of(records, artifacts)
    fields(reference, ("kind", "record_kind", "id", "digest"), code=_CORRESPONDENCE_INVALID)
    if reference["kind"] != "record" or reference["record_kind"] != "local_artifact":
        raise ResearchError(_CORRESPONDENCE_INVALID, "Select a typed local-artifact witness reference")
    _correspondence_hash(reference["digest"])
    assessment, statement = find_assessment(records), find_current_statement(records)
    if assessment is None or statement is None or assessment["statement_id"] != statement["id"]:
        return None
    item = next((key for key, row in assessment["items"].items() if reference in row["evidence"]), None)
    if item is None:
        raise ResearchError(_CORRESPONDENCE_INVALID, "The current assessment must explicitly select the witness")
    try:
        local = resolve_assessment_record(records, item, reference)
    except ResearchError as error:
        if error.code != "problem_assessment_evidence_missing":
            raise
        raise ResearchError(_CORRESPONDENCE_UNBOUND, "The selected witness record changed") from error
    evidence(records, artifacts, [reference])
    match = re.fullmatch(r"publication-correspondence:([a-z0-9]+(?:-[a-z0-9]+)*)", local.get("id", ""))
    if (match is None or local.get("path") != "context/publication-correspondence/" + match.group(1) + ".json"
            or local.get("media_type") != "application/json" or local.get("scientific_validation") is not False):
        raise ResearchError(_CORRESPONDENCE_INVALID, "Use a registered correspondence JSON artifact in context/publication-correspondence/")
    _correspondence_artifact(local["artifact"])
    if local["artifact"]["media_type"] != "application/json":
        raise ResearchError(_CORRESPONDENCE_INVALID, "Retain the witness as application/json")
    try:
        value = _json(artifacts.read(local["artifact"]))
    except ResearchError as error:
        if error.code != "invalid_response":
            raise
        raise ResearchError(_CORRESPONDENCE_INVALID, "Parse strict correspondence JSON without duplicate keys or non-finite values") from error
    _correspondence_schema(value)
    if value["statement_id"] != statement["id"]:
        return None
    if value["statement_digest"] != compute_statement_digest(statement):
        raise ResearchError(_CORRESPONDENCE_UNBOUND, "Bind the exact current statement digest")
    if value["acquired"]["reading_id"] != reading["id"]:
        return None
    if value["acquired"]["reading_digest"] != digest(reading):
        raise ResearchError(_CORRESPONDENCE_UNBOUND, "Bind the exact acquired reading digest")
    checked_records, checked_artifacts = {}, {}
    unsupported_reason = None

    def note_unsupported(reason):
        nonlocal unsupported_reason
        if unsupported_reason is None:
            unsupported_reason = reason

    def check_record(kind, identifier, expected=None):
        record = records.get(kind, {}).get(identifier)
        if record is None or expected is not None and digest(record) != expected:
            raise ResearchError(_CORRESPONDENCE_UNBOUND, "The correspondence record pin changed", {"record_kind": kind, "id": identifier})
        checked_records[(kind, identifier)] = dict(record_kind=kind, id=identifier, digest=digest(record))
        return record

    def check_artifact(artifact):
        data = artifacts.read(artifact)
        checked_artifacts[digest(artifact)] = artifact
        return data

    for kind, identifier in (("problem_statement", statement["id"]), ("problem_assessment", assessment["id"]),
                             ("local_artifact", local["id"])):
        check_record(kind, identifier)
    check_artifact(local["artifact"])
    blocks = {}
    for name in ("acquired", "journal"):
        block = value[name]
        work = check_record("work", block["version_id"], block["work_digest"])
        note = check_record("reading", block["reading_id"], block["reading_digest"])
        bundle = check_record("source_bundle", block["bundle_id"], block["bundle_record_digest"])
        source = check_record("source", block["source_id"], block["source_digest"])
        if (note["version_id"] != block["version_id"] or note.get("bundle_id") != block["bundle_id"]
                or bundle["version_id"] != block["version_id"] or bundle["source_id"] != block["source_id"]
                or bundle["original_sha256"] != block["original_sha256"]):
            raise ResearchError(_CORRESPONDENCE_UNBOUND, "The exact reading and bundle identities do not agree")
        captures = [row for row in work.get("fulltexts", []) if row.get("source_id") == block["source_id"]
                    and (row.get("original") or {}).get("sha256") == block["original_sha256"]
                    and (row.get("text") or {}).get("sha256") == block["extraction_sha256"]]
        if len(captures) != 1 or digest(captures[0]) != block["capture_digest"]:
            raise ResearchError(_CORRESPONDENCE_UNBOUND, "Bind exactly one matching fulltext capture")
        capture = captures[0]
        if capture["original"] != source.get("response"):
            raise ResearchError(_CORRESPONDENCE_UNBOUND, "Bind the fulltext capture's exact original response")
        # Integrity failures must remain visible even when origin or reading credit is unavailable.
        check_artifact(capture["original"])
        check_artifact(capture["text"])
        if source.get("status") != "captured" or source.get("response_complete") is not True:
            raise ResearchError("source_pending", "Correspondence requires a complete captured original")
        if (name == "journal" and (source.get("origin_verified") is not True
                or not admits_capture_class(source, "complete_source_route"))):
            note_unsupported("journal_origin_unverified")
        if (capture.get("availability") != "available" or capture.get("extraction_status") != "extracted"
                or is_component(capture) or not complete_original(dict(source=source, capture=capture))):
            note_unsupported("reading_incomplete")
        try:
            validate_reading(records, artifacts, dict(kind="reading", version_id=block["version_id"], reading_id=block["reading_id"]))
        except ResearchError as error:
            if error.code != "problem_value_reading_missing":
                raise
            note_unsupported("reading_incomplete")
        blocks[name] = (block, capture)

    def material_text(block, capture, link):
        if (link["version_id"] != block["version_id"] or link["source_id"] != block["source_id"]
                or link["artifact"] != capture["text"]):
            raise ResearchError("source_mismatch", "Use the exact block's version, source and extraction")
        try:
            validate_read_evidence(records, artifacts, link, depth="fulltext",
                target={"id": block["version_id"], "sha256": block["original_sha256"]},
                eligible_reading_ids={block["reading_id"]})
        except ResearchError as error:
            if error.code != "reading_missing":
                raise
            note_unsupported("reading_incomplete")
        return read_locator(artifacts, capture["text"], link["locator"], capture=capture).encode("utf-8")

    acquired_text = material_text(*blocks["acquired"], value["acquired"]["material"])
    journal_text = material_text(*blocks["journal"], value["journal"]["material"])
    if acquired_text != journal_text:
        note_unsupported("material_mismatch")
    if hashlib.sha256(acquired_text).hexdigest() != value["cited_text_sha256"]:
        raise ResearchError(_CORRESPONDENCE_UNBOUND, "The cited-text hash changed")
    if value["journal_identifier"] != value["journal"]["version_id"]:
        raise ResearchError(_CORRESPONDENCE_UNBOUND, "The journal identifier must name the independently read DOI edition")
    identifier_text = material_text(*blocks["journal"], value["journal_identifier_link"]).decode("utf-8")
    from .identities import normalize_identifier
    try:
        identifier = normalize_identifier(identifier_text)
    except ResearchError as error:
        raise ResearchError(_CORRESPONDENCE_UNBOUND, "The selected journal identifier text is not its DOI") from error
    if identifier != value["journal_identifier"]:
        raise ResearchError(_CORRESPONDENCE_UNBOUND, "The exact selected DOI text identifies another article")
    pin = value["journal_metadata"]
    assertion = check_record("work_assertion", pin["assertion_id"], pin["assertion_digest"])
    source = check_record("source", pin["source_id"], pin["source_digest"])
    if (assertion["id"] != identifier or assertion["source_id"] != source["id"]
            or source.get("provider") not in ("crossref", "datacite") or source.get("status") != "captured"
            or source.get("response_complete") is not True or source.get("origin_verified") is not True
            or (source.get("response") or {}).get("sha256") != pin["response_sha256"]):
        raise ResearchError(_CORRESPONDENCE_UNBOUND, "Retain authenticated complete journal registry provenance")
    check_artifact(source["response"])
    registry = _read_exact_registry(records, artifacts, identifier, assertion_id=pin["assertion_id"])
    if (registry is None or not registry[0].get("title", "").strip() or not registry[0].get("authors")
            or not all(isinstance(name, str) and name.strip() for name in registry[0]["authors"])):
        raise ResearchError(_CORRESPONDENCE_UNBOUND, "Retain a nonempty journal title and ordered byline")
    if unsupported_reason is not None:
        _unsupported_correspondence(unsupported_reason)
    return dict(value, schema="exactory-publication-correspondence-validation-v1", witness=reference,
        assessment_id=assessment["id"], assessment_digest=digest(assessment),
        checked_records=[checked_records[key] for key in sorted(checked_records)],
        checked_artifacts=[checked_artifacts[key] for key in sorted(checked_artifacts)])
