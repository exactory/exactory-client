"""Authenticate problem-export citations against read-only research snapshots."""

from __future__ import annotations

import copy
import hashlib
from importlib import import_module
import re
from pathlib import Path
from urllib.parse import urlsplit

from .errors import ResearchError
from .evidence import digest
from .problem_citation_metadata import (
    find_citation_metadata, require_citation_metadata_work, validate_citation_metadata,
)
from .problem_delivery import compute_export_digest
from .problem_evidence import collect_readings, compose_citations, select_citation_readings, validate_reading
from .problem_export_history import build_current_export
from .storage import Store
from .workspace import checked_parent, read_file, strict_json


CIT_HELP = ("Verify eligible HTTPS references against the exact problem export and its research record. "
            "Supply --workspace and --problem-export together with --refs-json.")
CIT_VERIFIED = ("Verified against citation metadata and a full reading bound to this exact export. "
                "This verifies the recorded citation fields. It does not independently verify the document's network origin.")
CIT_SEARCH_INCOMPLETE = ("Registry search coverage remains incomplete. This entry passes because its recorded "
                         "citation evidence was verified separately.")
CIT_ASSOCIATION = ("Record verification failed: the reference is not uniquely bound to the exported locator, work "
                   "version and metadata record. Check the selected export and record revision.")
CIT_FIELD_MISMATCH = ("Record verification failed: {field} differs from the citation metadata selected by this export.")
CIT_EVIDENCE_MISSING = ("Record verification failed: the required capture, metadata evidence or full reading is missing or invalid.")
CIT_ORIGIN = "The capture was imported or supplied. Its origin remains unverified."

_BINDING_KEYS = ("reference_index", "version_id", "work_digest", "reading_id", "reading_digest",
                 "locator", "metadata_id", "metadata_digest", "metadata_revision")
_ARCHIVE_URL = re.compile(r"https://web\.archive\.org/web/[0-9]{14}(?:id_|if_)?/(https://\S+)")
_ASSOCIATION_CODE = "record_association_failed"
_EVIDENCE_CODE = "record_evidence_missing"


def _association():
    return ResearchError(_ASSOCIATION_CODE, CIT_ASSOCIATION)


def _evidence(error):
    code = getattr(error, "code", "")
    if code in {"artifact_missing", "artifact_corrupt", "source_pending", "unknown_source"} or code.startswith(
            ("problem_citation_evidence", "problem_citation_span", "problem_value_reading")):
        return ResearchError(_EVIDENCE_CODE, CIT_EVIDENCE_MISSING)
    return _association()


def _read_export(directory, refs_bytes):
    """Read each exported file once through the checked regular-file boundary."""
    manifest_bytes = read_file(directory, "problem-export.json")
    manifest = strict_json(manifest_bytes)
    if not isinstance(manifest, dict) or not isinstance(manifest.get("files"), dict):
        raise _association()
    files = {"problem-export.json": manifest_bytes}
    for name, expected in manifest["files"].items():
        if (not isinstance(name, str) or not name or name.startswith(".") or "/" in name or "\\" in name
                or name == "problem-export.json" or not isinstance(expected, str)
                or re.fullmatch(r"[0-9a-f]{64}", expected) is None):
            raise _association()
        data = read_file(directory, name)
        if hashlib.sha256(data).hexdigest() != expected:
            raise _association()
        files[name] = data
    if files.get("citation-refs.json") != refs_bytes:
        raise _association()
    # List through the same checked directory boundary, without following a link.
    import os
    with checked_parent(directory, "problem-export.json") as (descriptor, _):
        if {name for name in os.listdir(descriptor) if not name.startswith(".")} != set(files):
            raise _association()
    return manifest, files


def _authenticated_records(store):
    snapshot = store.snapshot()
    records = snapshot["records"]
    if hasattr(records, "read_snapshot"):
        return records, snapshot["revision"]
    # Problem-only stores can omit retained history in an ordinary snapshot.
    # Replay the authenticated event log through the store's read-only connection.
    from .storage import _RecordHistory, _RecordedSnapshot, _validate
    history = _RecordHistory()
    with store._connection() as connection:
        revision = _validate(connection, history=history)
    return _RecordedSnapshot(history=history, revision=revision), revision


def _recompose(records, artifacts, manifest):
    from .problem_delivery import (
        _REFERENCE_EXPORT_SCHEMA, _OVERRIDE_CITATIONS_EXPORT_SCHEMA, _REGISTRY_CITATIONS_EXPORT_SCHEMA,
    )
    schema = manifest.get("schema")
    options = dict(include_references=True, citation_spec=manifest.get("citation_spec"),
                   authority=manifest.get("authority"), use_registry=schema == _REGISTRY_CITATIONS_EXPORT_SCHEMA)
    if schema not in (_REFERENCE_EXPORT_SCHEMA, _OVERRIDE_CITATIONS_EXPORT_SCHEMA, _REGISTRY_CITATIONS_EXPORT_SCHEMA):
        editions = _edition_module()
        if editions is None:
            raise _association()
        options.update(editions.export_citation_options(manifest))
    source_kind = "gate_override" if manifest.get("gate") == "bypassed" else "problem_decision"
    source_id = manifest.get("override_id") if source_kind == "gate_override" else manifest.get("decision_id")
    if source_id not in records.get(source_kind, {}):
        raise _association()
    rebuilt = build_current_export(records, artifacts, manifest.get("gate") == "bypassed", **options)
    if rebuilt is None:
        raise _association()
    return rebuilt


def _legacy_export_bindings(records, artifacts, manifest):
    """Conservative pre-T603 adapter. Ambiguous candidates fail without omission."""
    from .problem_delivery import _REGISTRY_CITATIONS_EXPORT_SCHEMA
    from .problem_evidence import collect_override_readings
    use_registry = manifest.get("schema") == _REGISTRY_CITATIONS_EXPORT_SCHEMA
    files = _recompose(records, artifacts, manifest)
    references, citations = (strict_json(files[name]) for name in ("citation-refs.json", "citations.json"))
    spec = manifest.get("citation_spec")
    if spec is None:
        selected = select_citation_readings(records, collect_readings(records))
        projected = compose_citations(records, artifacts, selected, use_registry=use_registry)
        if projected["references"] != references or projected["citations"] != citations:
            raise _association()
    else:
        # Until T603 exposes selected_readings, require one exact candidate per row.
        candidates = collect_override_readings(records, artifacts)[1]
        named_versions = {row["version_id"] for row in spec.get("versions", [])}
        selected = []
        if len(references) != len(citations):
            raise _association()
        for reference, citation in zip(references, citations):
            matches = []
            for reading in candidates:
                projected = compose_citations(records, artifacts, [reading], use_registry=use_registry,
                                              named_versions=named_versions)
                if projected["references"] == [reference] and projected["citations"] == [citation]:
                    matches.append(reading)
            if len(matches) != 1:
                raise _association()
            selected.append(matches[0])
    if len(selected) != len(references) or len(selected) != len(citations):
        raise _association()
    bindings = []
    for index, (reading, citation) in enumerate(zip(selected, citations), 1):
        metadata = find_citation_metadata(records, reading["version_id"])
        bindings.append(dict(reference_index=index, version_id=reading["version_id"],
                             work_digest=digest(records["work"][reading["version_id"]]),
                             reading_id=reading["id"], reading_digest=digest(reading), locator=citation["locator"],
                             metadata_id=None if metadata is None else metadata["id"],
                             metadata_digest=None if metadata is None else digest(metadata),
                             metadata_revision=None if metadata is None else metadata["recorded_revision"]))
    return bindings


def _edition_module():
    name = __package__ + ".problem_citation_editions"
    try:
        return import_module(name)
    except ModuleNotFoundError as error:
        if error.name != name:
            raise
        return None


def _export_resolver():
    # T603 integration is this one-line resolver choice; injection has the same interface.
    editions = _edition_module()
    return editions.resolve_export_citation_bindings if editions is not None else _legacy_export_bindings


def load_problem_export_context(workspace, export_directory, refs_bytes, *, revision=None, resolver=None):
    """Authenticate all export bytes and their ordered bindings in one snapshot."""
    try:
        directory = Path(export_directory).absolute()
        manifest, files = _read_export(directory, refs_bytes)
        references = strict_json(refs_bytes)
        citations = strict_json(files["citations.json"])
        if (not isinstance(references, list) or not isinstance(citations, list)
                or len(references) != len(citations)):
            raise _association()
        store = Store(Path(workspace))
        records, latest = _authenticated_records(store)
        artifacts = store.build_artifact_store()
        if resolver is None:
            resolver = _export_resolver()
        pinned = manifest.get("citation_snapshot_revision")
        if pinned is not None:
            if revision is not None and revision != pinned:
                raise _association()
            revision = pinned
        if revision is not None and (type(revision) is not int or not 0 <= revision <= latest):
            raise _association()
        # Equal legacy export bytes can select different metadata at different revisions.
        # Compare authenticated history instead of treating today's metadata as authority.
        if revision is not None:
            candidates = [revision]
        else:
            candidates = sorted({latest, *(row[0] for versions in records._history._versions.values()
                                          for rows in versions.values() for row in rows)}, reverse=True)
        matched, signature, failure = None, None, _association()
        for selected_revision in candidates:
            selected = records.read_snapshot(selected_revision)
            try:
                if _recompose(selected, artifacts, manifest) != files:
                    continue
                bindings = resolver(selected, artifacts, manifest)
                if (not isinstance(bindings, list) or len(bindings) != len(references)
                        or any(not isinstance(row, dict) or not set(_BINDING_KEYS) <= set(row)
                               or type(row["reference_index"]) is not int or row["reference_index"] != index
                               for index, row in enumerate(bindings, 1))):
                    raise _association()
            except ResearchError as error:
                mapped = _evidence(error)
                if mapped.code == _EVIDENCE_CODE or failure.code != _EVIDENCE_CODE:
                    failure = mapped
                continue
            identity = digest([{key: row[key] for key in _BINDING_KEYS} for row in bindings])
            if signature is not None and signature != identity:
                raise _association()
            signature = identity
            if matched is None:
                matched = dict(records=copy.deepcopy({kind: dict(rows) for kind, rows in selected.items()}),
                               artifacts=artifacts, manifest=manifest, bindings=copy.deepcopy(bindings),
                               references=references, citations=citations,
                               export_digest=compute_export_digest(files), record_revision=selected_revision)
        if matched is None:
            raise failure
        return matched
    except ResearchError as error:
        if error.code in {_ASSOCIATION_CODE, _EVIDENCE_CODE}:
            raise
        raise _evidence(error) from error
    except (OSError, ValueError, KeyError, TypeError) as error:
        raise _association() from error


def _source_matches(source, locator):
    url = source.get("url")
    if url == locator:
        return True
    match = _ARCHIVE_URL.fullmatch(url) if isinstance(url, str) else None
    return match is not None and match.group(1) == locator


def verify_record_citation(context, reference_index, entry):
    """Return a record outcome, or None for an ineligible registry-identified work."""
    failure = dict(status=_ASSOCIATION_CODE, detail=CIT_ASSOCIATION)
    try:
        if entry.get("doi") or entry.get("eprint") or entry.get("arxivId"):
            return None
        matches = [row for row in context["bindings"] if row["reference_index"] == reference_index]
        if len(matches) != 1 or type(reference_index) is not int or not 1 <= reference_index <= len(context["references"]):
            return failure
        binding = matches[0]
        records, artifacts = context["records"], context["artifacts"]
        work = records.get("work", {}).get(binding["version_id"])
        if work is None or digest(work) != binding["work_digest"]:
            return failure
        try:
            require_citation_metadata_work(records, binding["version_id"])
        except ResearchError as error:
            if error.code == "problem_citation_work_ineligible":
                return None
            raise
        locator = binding["locator"]
        parsed = urlsplit(locator)
        if (parsed.scheme != "https" or not parsed.hostname or parsed.username is not None
                or any(char.isspace() for char in locator)
                or context["citations"][reference_index - 1]["locator"] != locator):
            return failure
        reading = records.get("reading", {}).get(binding["reading_id"])
        metadata = records.get("problem_citation_metadata", {}).get(binding["metadata_id"])
        if reading is None or metadata is None:
            return dict(status=_EVIDENCE_CODE, detail=CIT_EVIDENCE_MISSING)
        if (digest(reading) != binding["reading_digest"] or reading["version_id"] != binding["version_id"]
                or digest(metadata) != binding["metadata_digest"] or metadata["version_id"] != binding["version_id"]
                or metadata["recorded_revision"] != binding["metadata_revision"]
                or find_citation_metadata(records, binding["version_id"]) != metadata):
            return failure
        provenance, _ = validate_citation_metadata(records, artifacts, metadata)
        validate_reading(records, artifacts, dict(kind="reading", version_id=binding["version_id"], reading_id=reading["id"]))
        bundle = records["source_bundle"][reading["bundle_id"]]
        reading_source = records["source"][bundle["source_id"]]
        sources = [provenance["title"]["source"], *[row["source"] for row in provenance["authors"]], reading_source]
        if "year" in provenance:
            sources.append(provenance["year"]["source"])
        if not all(_source_matches(source, locator) for source in sources):
            return dict(status=_EVIDENCE_CODE, detail=CIT_EVIDENCE_MISSING)
        expected_authors = entry.get("_authors", (entry.get("author") or "").split(" and "))
        for field, actual, expected in (("title", entry.get("title"), metadata["title"]),
                                        ("authors", expected_authors, metadata["authors"]),
                                        ("year", str(entry.get("year") or ""), metadata.get("year", ""))):
            if (field != "year" or actual) and actual != expected:
                return dict(status="record_field_mismatch", detail=CIT_FIELD_MISMATCH.format(field=field))
        provenance = copy.deepcopy(provenance)
        reported_sources = [provenance["title"]["source"], *[row["source"] for row in provenance["authors"]]]
        if "year" in provenance:
            reported_sources.append(provenance["year"]["source"])
        for source in reported_sources:
            if _ARCHIVE_URL.fullmatch(source.get("url", "")):
                source["origin_verified"] = False
        notices = [CIT_ORIGIN] if any(source.get("imported") or source.get("origin_verified") is not True
                                           or _ARCHIVE_URL.fullmatch(source.get("url", "")) for source in sources) else []
        return dict(status="verified", verification_basis="record", detail=CIT_VERIFIED, notices=notices,
                    record_verification=dict(export_digest=context["export_digest"], record_revision=context["record_revision"],
                        **{key: binding[key] for key in _BINDING_KEYS if key != "reference_index"}, provenance=provenance))
    except (ResearchError, OSError, KeyError, TypeError, ValueError):
        return dict(status=_EVIDENCE_CODE, detail=CIT_EVIDENCE_MISSING)
