"""Source-specific reading evidence and explicit depth/availability obligations.

record_reading accepts {id, version_id, depth, bundle_id?, inspections, notes}.
Depth is abstract, fulltext or passage. An inspection is {unit_id: str|null,
link: Link, note: str}. Each of problem/claims/assumptions/methods/evidence/
limitations/relevance is {text, status: present|absent|not_applicable,
inspections: [zero-based indices]}. Absence notes need source anchors, not invented
methods or word-count padding. Partial inspections remain recorded as partial.

record_reading_batch accepts {id, depth: abstract, items, usage?}. Each item is
{version_id, note, notes: {seven fields: {text, status}}, screening?, audit?,
consequential?, placement?, loop?, innovation_candidate?, search_hit?}. The
preparation policy decides which extras apply: placement and search_hit belong
to sampled-v1, loop and innovation_candidate to lineage-v1. A batch that carries
the study past the loop or search-hit limit, or an active development round past
its own loop limit, is rejected whole. The harness derives the inspection as the
whole complete abstract artifact with a span locator, then applies the
single-reading rules to every item. One failing item rejects the whole batch with
its index; one event records every reading. Reading ids are
reading:<sha256 of [batch id, version]>.

require_fulltext accepts {id, profile, version_id, purpose, reason,
historical_cutoff?, depends_on?}; the purposes are FULLTEXT_PURPOSES, that is
major_claim, novelty, innovation, validity, exemplar, lineage, classic, core and
contradiction. lineage, classic and core name the claim, lineage entry or finding
they serve in depends_on. These are critical exact-version dependencies,
independent of citation tier.

record_availability accepts {id, profile, version_id, depth, source_ids, reason,
policy: {id, minimum_attempts, allowed_statuses, rationale}}. Only explicit
terminal HTTP 403/404/410/451 attempts can qualify under this policy. Qualification
is not reading and cannot satisfy critical dependencies or bibliography coverage.
"""

from .artifacts import ArtifactStore
from .errors import ResearchError
from .components import find_component_page_obligations, is_component
from .evaluation import Evaluation
from .evidence import digest
from .graph import index_bundles, main_captures, obligation, selected_bundle
from .operations import (fields, immutable_record, is_finite_number, iso_date, prepared_mutation, profile_name, strings,
                         text)
from .principles import preparation_policy
from . import resources
from .source_links import (TEXT_KINDS, complete_original, contains, covers_text, exact_work, link_identity,
                           original_identity, span_locator, uncovered_text_intervals, validate_link)
from .visual_assets import asset_dependencies


NOTE_FIELDS = ("problem", "claims", "assumptions", "methods", "evidence", "limitations", "relevance")
FULLTEXT_PURPOSES = ("major_claim", "novelty", "innovation", "validity", "exemplar", "lineage", "classic", "core", "contradiction")
DEPENDENT_PURPOSES = ("lineage", "classic", "core")
SOURCE_LINK_NOT_FULLTEXT_MESSAGE = (
    'The cited artifact is neither the original nor the extracted text of a full-text capture of this version.'
)
BATCH_LIMIT = 100
RELEVANCE = ("none", "weak", "strong")


def unit_digest(bundle, records):
    """Reading dependency: original bytes and the exact required-unit inventory.

Capture receipt IDs and bundle labels do not require rereading identical bytes.
Adding or changing a unit, its link identity, abstract inclusion or a visual
dependency changes this digest. Parsed bibliography entries do not: they are
reference evidence with their own obligations, not inspected reading units.
"""
    return digest({"version_id": bundle["version_id"], "original_sha256": bundle.get("original_sha256"),
                   "scope": bundle["scope"], "completeness": bundle["completeness"],
                   "includes_abstract": bundle.get("includes_abstract"),
                   "visual_dependencies": [{"unit_id": u["unit_id"], "resources": asset_dependencies(
                       records, bundle["version_id"], u["original_sha256"], u["resources"])} for u in bundle.get("visual_resources", [])],
                   "units": [{"id": u["id"], "kind": u["kind"], "required": u["required"],
                              "link": link_identity(u["link"], records) if u["link"] else None,
                              "reason": u.get("reason"), "url": u.get("url")} for u in bundle["units"]]})


def bibliography_digest(bundle, records):
    """Reference evidence identity: completeness, its unit, and every located entry."""
    return digest({"complete": bundle["bibliography"]["complete"], "unit_id": bundle["bibliography"]["unit_id"],
                   "entries": [{"target": e["target"], "kind": e["kind"], "link": link_identity(e["link"], records),
                                **({"target_family": e["target_family"]} if "target_family" in e else {})}
                               for e in bundle["bibliography"]["entries"]]})


bundle_digest = unit_digest


def covers_embedded_supplement(evaluation, bundle, context):
    """Require complete main-original text coverage for an embedded SI unit.

    A section or PDF-page locator need not cover the whole document itself.
    Its original must be the bundle's main original, and required text units
    must collectively cover that original's complete extraction. Standalone
    supplements retain their separate whole-document completeness boundary.
    """
    capture = context["capture"]
    if (capture is None or is_component(capture) or capture.get("original", {}).get("sha256") != bundle["original_sha256"]
            or capture.get("text") is None):
        return False

    def compute():
        extractions = {}
        for unit in bundle["units"]:
            link = unit["link"]
            if (not unit["required"] or unit["kind"] != "text" or link is None
                    or link["locator"]["kind"] not in TEXT_KINDS):
                continue
            linked = evaluation.link(link)
            if (complete_original(linked)
                    and linked["capture"]["original"]["sha256"] == bundle["original_sha256"]
                    and link["artifact"] == linked["capture"]["text"]):
                group = extractions.setdefault(link["artifact"]["sha256"], {"artifact": link["artifact"], "spans": []})
                group["spans"].append((link["locator"]["start"], link["locator"]["end"]))
        for group in extractions.values():
            content, end = evaluation.text(group["artifact"]), 0
            for start, stop in sorted(group["spans"]):
                if content[end:start].strip():
                    break
                end = max(end, stop)
            else:
                if not content[end:].strip():
                    return True
        return False

    return evaluation.once(("embedded_supplement_coverage", bundle["id"],
                            bundle["original_sha256"]), compute)


def required_unit_obligations(records, artifacts, bundle):
    """Shared completeness boundary, actionable before any reading is written."""
    evaluation = Evaluation.of(records, artifacts)
    pending = find_component_page_obligations(records, evaluation, bundle)
    for unit in bundle["units"]:
        if not unit["required"]:
            continue
        affected = {"version_id": bundle["version_id"], "unit_id": unit["id"]}
        if unit["link"] is None:
            pending.append(obligation("required_unit_missing", "Acquire the required source unit and import the extended bundle.",
                                      url=unit.get("url"), **affected))
            continue
        context = evaluation.link(unit["link"])
        if context["visual"] is not None:
            pending.extend(obligation(p["code"], "Acquire, link and inspect the complete static visual bytes.",
                **dict(affected, **{k: v for k, v in p.items() if k != "code"})) for p in context["visual"]["pending"])
        if not complete_original(context) or (unit["kind"] == "supplement"
                and not covers_text(evaluation, unit["link"])
                and not covers_embedded_supplement(evaluation, bundle, context)):
            pending.append(obligation("required_unit_incomplete", "Acquire the complete original required unit; a scoped passage remains partial.",
                                      paths=[unit["link"]["artifact"]["path"]], **affected))
    return pending


def _assess(records, artifacts, value):
    evaluation = Evaluation.of(records, artifacts)
    evaluation.counters["readings_assessed"] += 1
    fields(value, ("id", "version_id", "depth", "inspections", "notes"), ("bundle_id", "assessment", "batch"), code="invalid_reading")
    text(value["id"], "Reading ID", code="invalid_reading")
    exact_work(records, value["version_id"])
    if value["depth"] not in ("abstract", "fulltext", "passage"):
        raise ResearchError("invalid_reading", "Reading depth must be abstract, fulltext or passage")
    inspections = value["inspections"]
    if not isinstance(inspections, list) or not inspections:
        raise ResearchError("invalid_reading", "A reading needs actual source inspections")
    contexts = []
    for inspection in inspections:
        fields(inspection, ("unit_id", "link", "note"), code="invalid_reading")
        if inspection["unit_id"] is not None:
            text(inspection["unit_id"], "Inspection unit ID", code="invalid_reading")
        text(inspection["note"], "Inspection note", code="invalid_reading")
        context = evaluation.link(inspection["link"])
        if context["work"]["id"] != value["version_id"]:
            raise ResearchError("source_mismatch", "Each inspection must bind the reading's exact version")
        contexts.append(context)
    fields(value["notes"], NOTE_FIELDS, code="invalid_reading")
    for name, note in value["notes"].items():
        fields(note, ("text", "status", "inspections"), code="invalid_reading")
        text(note["text"], name, code="invalid_reading")
        if (note["status"] not in ("present", "absent", "not_applicable") or not isinstance(note["inspections"], list)
                or not note["inspections"] or any(type(i) is not int or not 0 <= i < len(inspections) for i in note["inspections"])):
            raise ResearchError("invalid_reading", "Every source-specific note must cite actual inspection indices")
    pending, included_abstract, dependency = [], False, None
    if value["depth"] == "fulltext":
        text(value.get("bundle_id"), "Bundle ID", code="invalid_reading")
        bundle = records.get("source_bundle", {}).get(value.get("bundle_id"))
        if bundle is None or bundle["version_id"] != value["version_id"]:
            raise ResearchError("invalid_reading", "Full reading requires an imported exact-version source bundle")
        units = {u["id"]: u for u in bundle["units"]}
        for inspection in inspections:
            unit = units.get(inspection["unit_id"])
            if unit is None or unit["link"] is None or not contains(unit["link"], inspection["link"], records):
                raise ResearchError("outside_reading_unit", "An inspection must stay within its declared article unit")
        if bundle["scope"] != "article" or bundle["completeness"] != "complete":
            pending.append(obligation("source_bundle_incomplete", "Complete the article's source bundle before claiming full depth.", version_id=value["version_id"]))
        pending.extend(required_unit_obligations(records, evaluation, bundle))
        for unit in units.values():
            if unit["required"] and unit["link"] is not None and not any(
                    i["unit_id"] == unit["id"] and contains(i["link"], unit["link"], records) for i in inspections):
                pending.append(obligation("required_unit_uninspected", "Inspect the complete required text or visual unit.",
                                          version_id=value["version_id"], unit_id=unit["id"], paths=[unit["link"]["artifact"]["path"]]))
        included_abstract = bundle.get("includes_abstract") is not False and any(
            u["kind"] == "abstract" and u["link"] is not None and u["link"]["locator"]["kind"] in TEXT_KINDS
            and original_identity(records, u["link"]) == bundle["original_sha256"]
            and complete_original(evaluation.link(u["link"])) and any(
                i["unit_id"] == u["id"] and contains(i["link"], u["link"], records) for i in inspections) for u in units.values())
        dependency = unit_digest(bundle, records)
    elif value["depth"] == "abstract":
        if value.get("bundle_id") is not None:
            raise ResearchError("invalid_reading", "Abstract reading links the original abstract directly")
        complete = [c["abstract"] is not None and c["abstract"]["completeness"] == "complete"
                    and covers_text(evaluation, i["link"]) for c, i in zip(contexts, inspections)]
        if not any(complete):
            pending.append(obligation("abstract_reading_incomplete", "Read the complete acquired original abstract; excerpts remain partial.", version_id=value["version_id"]))
        included_abstract = any(complete)
    return {"status": "partial" if pending else "complete", "pending": pending,
            "includes_abstract": included_abstract, "bundle_digest": dependency,
            "bibliography_digest": bibliography_digest(bundle, records) if value["depth"] == "fulltext" else None}


def record_reading(store, payload, *, expected_revision, request_id):
    def prepare(records, value):
        fields(value, ("id", "version_id", "depth", "inspections", "notes"), ("bundle_id",), code="invalid_reading")
        evaluation = Evaluation.of(records, store.build_artifact_store())
        assessment = _assess(records, evaluation, value)
        value = dict(value, assessment=assessment)
        result = dict(id=value["id"], **assessment)
        warnings = describe_ocr_inspections(evaluation, value['inspections'])
        if warnings:
            result['warnings'] = warnings
        return [immutable_record(records, "reading", value["id"], value)], result

    return prepared_mutation(store, "literature.reading", payload, prepare,
                             expected_revision=expected_revision, request_id=request_id)


def describe_ocr_inspections(evaluation, inspections):
    """Advise on newly recorded OCR text without changing reading assessment."""
    warnings = []
    for index, inspection in enumerate(inspections):
        link = inspection['link']
        if link['locator']['kind'] not in TEXT_KINDS:
            continue
        capture = evaluation.link(link)['capture']
        extraction = capture.get('extraction', {}) if capture else {}
        if (not extraction.get('options', {}).get('ocr')
                and extraction.get('extractor') != 'pdftoppm+tesseract'):
            continue
        warnings.append(dict(code='ocr_text_inspection', inspection_index=index, source_id=link['source_id'],
            artifact=link['artifact'], message='This passage was extracted with OCR. Check each formula, exponent '
            'and sign used in your notes against the original page image. Record a pdf inspection beside the '
            'text span for each passage you use.'))
    return warnings


def _usage(value):
    if value is None:
        return {"model": None, "input_tokens": None, "output_tokens": None, "wall_seconds": None}
    fields(value, ("model", "input_tokens", "output_tokens", "wall_seconds"), code="invalid_batch")
    if value["model"] is not None:
        text(value["model"], "Usage model", code="invalid_batch")
    for key in ("input_tokens", "output_tokens"):
        if value[key] is not None and (type(value[key]) is not int or value[key] < 0):
            raise ResearchError("invalid_batch", "Token usage is a nonnegative integer or null when unknown")
    seconds = value["wall_seconds"]
    if seconds is not None and not (is_finite_number(seconds) and seconds >= 0):
        raise ResearchError("invalid_batch", "Wall seconds are a nonnegative number or null when unknown")
    return dict(value)


def _batch_extras(item):
    extras = {}
    if "screening" in item:
        screening = item["screening"]
        fields(screening, ("relevance", "reason", "conventions"), code="invalid_batch")
        if screening["relevance"] not in RELEVANCE:
            raise ResearchError("invalid_batch", "Screening relevance is none, weak or strong")
        text(screening["reason"], "Screening reason", code="invalid_batch")
        strings(screening["conventions"], "Observed conventions", code="invalid_batch")
        extras["screening"] = screening
    if "audit" in item:
        audit = item["audit"]
        fields(audit, ("relevance", "reason"), code="invalid_batch")
        if audit["relevance"] not in RELEVANCE:
            raise ResearchError("invalid_batch", "Audit relevance is none, weak or strong")
        text(audit["reason"], "Audit reason", code="invalid_batch")
        extras["audit"] = audit
    if "consequential" in item:
        if type(item["consequential"]) is not bool:
            raise ResearchError("invalid_batch", "consequential is a boolean")
        extras["consequential"] = item["consequential"]
    if "placement" in item:
        from .sampling import POSITIONS
        placement = item["placement"]
        fields(placement, ("position", "reason"), code="invalid_batch")
        if placement["position"] not in POSITIONS:
            raise ResearchError("invalid_batch", "Placement is above, below or unplaced")
        text(placement["reason"], "Placement reason", code="invalid_batch")
        extras["placement"] = placement
    if "loop" in item:
        from .lineage import LOOP_SOURCES
        from .literature import DEVELOPMENT_PURPOSES, DISPOSITIONS, SEARCH_PURPOSES
        loop = item["loop"]
        fields(loop, ("purposes", "disposition", "source"), code="invalid_batch")
        strings(loop["purposes"], "Loop purposes", nonempty=True, code="invalid_batch")
        if any(p not in SEARCH_PURPOSES + DEVELOPMENT_PURPOSES for p in loop["purposes"]) or loop["disposition"] not in DISPOSITIONS \
                or loop["source"] not in LOOP_SOURCES:
            raise ResearchError("invalid_batch", "A loop entry names known purposes, a search disposition and a source")
        extras["loop"] = loop
    for flag in ("innovation_candidate", "search_hit"):
        if flag in item:
            if item[flag] is not True:
                raise ResearchError("invalid_batch", flag + " is true when present")
            extras[flag] = True
    return extras


def selected_abstract(work):
    """The complete saved abstract a cohort item or batch reads: the version's selected one, else the first complete one."""
    complete = [a for a in work["abstracts"] if a["completeness"] == "complete"]
    return next((a for a in complete if a["artifact"] == work.get("abstract")), complete[0] if complete else None)


def _audit_round(records, work):
    """An audit judges a current exclusion; the reading stores the round it was made against."""
    from .screening import current_screening
    screening = current_screening(records, work["work_id"])
    if screening is None or screening["disposition"] != "exclude":
        raise ResearchError("invalid_batch", "An audit judgment belongs to the reading of a currently excluded member")
    return screening["round"]


def _batch_item(records, evaluation, batch_id, item, *, sampled_tool=False):
    fields(item, ("version_id", "note", "notes"),
           ("screening", "audit", "consequential", "placement", "loop", "innovation_candidate", "search_hit"), code="invalid_batch")
    work = exact_work(records, text(item["version_id"], "Version", code="invalid_batch"))
    text(item["note"], "Inspection note", code="invalid_batch")
    fields(item["notes"], NOTE_FIELDS, code="invalid_batch")
    for name, note in item["notes"].items():
        fields(note, ("text", "status"), code="invalid_batch")
    extras = _batch_extras(item)
    from .lineage import LINEAGE
    from .sampling import SAMPLED, current_sample
    policy = preparation_policy(records)
    if ("loop" in extras or "innovation_candidate" in extras) and policy != LINEAGE:
        raise ResearchError("invalid_batch", "Loop and candidate readings belong to the lineage-v1 policy", {"policy": policy})
    if ("placement" in extras or "search_hit" in extras) and policy != SAMPLED and not sampled_tool:
        raise ResearchError("invalid_batch", "Placement and search-hit readings belong to the sampled-v1 policy", {"policy": policy})
    if "placement" in extras:
        sample = current_sample(records)
        if sample is None or work["id"] not in {m["version_id"] for m in sample["members"]}:
            raise ResearchError("invalid_batch", "A placement judges a member of the current sample", {"version_id": work["id"]})
    if "audit" in extras:
        extras["audit"] = dict(extras["audit"], round=_audit_round(records, work))
    abstract = selected_abstract(work)
    if abstract is None:
        raise ResearchError("abstract_missing", "The version has no complete saved abstract to read", {"version_id": work["id"]})
    content = evaluation.text(abstract["artifact"])
    link = {"version_id": work["id"], "source_id": abstract["source_id"], "artifact": abstract["artifact"],
            "locator": span_locator(content, 0, len(content))}
    payload = {"id": "reading:" + digest([batch_id, work["id"]]), "version_id": work["id"], "depth": "abstract",
               "inspections": [{"unit_id": None, "link": link, "note": item["note"]}],
               "notes": {name: dict(note, inspections=[0]) for name, note in item["notes"].items()}}
    assessment = _assess(records, evaluation, payload)
    record = dict(payload, assessment=assessment)
    if extras:
        record["batch"] = dict(extras, batch_id=batch_id)
    return record


def _batch_members(records, results, items):
    from .screening import screenings
    members = []
    by_collection = {}
    for result, item in zip(results, items):
        work_id = records["work"][result["version_id"]]["work_id"]
        collection_id = next((m["collection_id"] for m in records.get("cohort_member", {}).values() if m["work_id"] == work_id), None)
        if collection_id not in by_collection:
            by_collection[collection_id] = screenings(records, collection_id)
        screening = by_collection[collection_id].get(work_id)
        members.append({"version_id": result["version_id"], "work_id": work_id,
                        "disposition": screening["disposition"] if screening else None})
    return members


def record_reading_batch(store, payload, *, expected_revision, request_id):
    """Record up to BATCH_LIMIT abstract readings in one event, all or none."""
    def prepare(records, value):
        fields(value, ("id", "depth", "items"), ("usage", "depth_values"), code="invalid_batch")
        text(value["id"], "Batch ID", code="invalid_batch")
        overrides = value["depth"] if isinstance(value["depth"], dict) else value.get("depth_values")
        if not isinstance(value["depth"], dict) and value["depth"] != "abstract":
            raise ResearchError("invalid_batch", "Batches record abstract readings; a full reading uses read")
        items = value["items"]
        if not isinstance(items, list) or not 1 <= len(items) <= BATCH_LIMIT:
            raise ResearchError("invalid_batch", "A batch holds 1 to " + str(BATCH_LIMIT) + " items")
        usage = _usage(value.get("usage"))
        from .depth import find_current_depth_plan, resolve_depth_values
        keys = []
        if any(isinstance(item, dict) and "loop" in item for item in items):
            keys.extend(("loop_abstracts", "round_loop_abstracts"))
        if any(isinstance(item, dict) and "search_hit" in item for item in items):
            keys.append("search_readings")
        depth = resolve_depth_values(records, overrides, keys=keys)
        sampled_tool = ((records.get("configuration", {}).get("research") or {}).get("profile") == "research"
                        and (overrides is not None or find_current_depth_plan(records) is not None))
        evaluation = Evaluation(records, store.build_artifact_store())
        seen, changes, results, failures = set(), [], [], []
        for index, item in enumerate(items):
            try:
                version = item.get("version_id") if isinstance(item, dict) else None
                # A version of another JSON type is refused by the item check of _batch_item.
                if isinstance(version, str):
                    if version in seen:
                        raise ResearchError("invalid_batch", "Each version appears once per batch")
                    seen.add(version)
                record = _batch_item(records, evaluation, value["id"], item, sampled_tool=sampled_tool)
                changes.append(immutable_record(records, "reading", record["id"], record))
                results.append({"version_id": record["version_id"], "reading_id": record["id"],
                                "status": record["assessment"]["status"], "includes_abstract": record["assessment"]["includes_abstract"]})
            except ResearchError as error:
                failures.append({"index": index, "code": error.code, "message": error.message})
        if failures:
            raise ResearchError("invalid_batch", "Correct the failing items and resubmit the whole batch", {"items": failures})
        from .lineage import loop_readings, round_loop_readings
        from .sampling import search_readings
        new_loop = sum(1 for item in items if "loop" in item)
        if new_loop:
            limit = depth["loop_abstracts"]
            if len(loop_readings(records)) + new_loop > limit:
                raise ResearchError("loop_limit_reached", "The loop reads at most " + str(limit) + " abstracts per study; close the loop with the gaps recorded",
                                    {"limit": limit, "registered": len(loop_readings(records)), "requested": new_loop})
            from .rounds import active_round
            active = active_round(records)
            if active is not None:
                registered = len(round_loop_readings(records, active))
                limit = depth["round_loop_abstracts"]
                if registered + new_loop > limit:
                    raise ResearchError("round_loop_limit_reached", "A development round adds at most " + str(limit) + " loop readings",
                                        {"limit": limit, "registered": registered, "requested": new_loop})
        new_hits = sum(1 for item in items if "search_hit" in item)
        if new_hits and len(search_readings(records)) + new_hits > depth["search_readings"]:
            raise ResearchError("search_reading_limit_reached", "A verification reads at most " + str(depth["search_readings"]) + " search hits",
                                {"limit": depth["search_readings"], "registered": len(search_readings(records)), "requested": new_hits})
        charge = resources.charge(records, "literature", {"readings": len(results), "model_input_tokens": usage["input_tokens"],
                                                          "model_output_tokens": usage["output_tokens"], "wall_seconds": usage["wall_seconds"]})
        if charge is not None:
            changes.append(charge)
        batch = {"id": value["id"], "depth": "abstract", "count": len(results), "revision": expected_revision + 1,
                 "consequential": any(item.get("consequential") is True for item in items),
                 "judged": all("consequential" in item for item in items),
                 "members": _batch_members(records, results, items)}
        if depth:
            batch["effective_depth"] = depth
        changes.append(immutable_record(records, "reading_batch", value["id"], batch))
        result = {"id": value["id"], "count": len(results), "items": results, "usage": usage}
        if depth:
            result["effective_depth"] = depth
        return changes, result

    return prepared_mutation(store, "literature.read_batch", payload, prepare,
                             expected_revision=expected_revision, request_id=request_id)


def current_readings(records, artifacts, version_id, *, target=None, eligible_reading_ids=None):
    """Recheck current source bytes and return complete readings of this version."""
    evaluation = Evaluation.of(records, artifacts)
    eligible = None if eligible_reading_ids is None else frozenset(eligible_reading_ids)

    def compute():
        bundle_index = None
        if target is not None and target.get("id") == version_id and target.get("sha256") is not None:
            bundle_index = evaluation.compute_once_in_root(("bundle_index",), lambda: index_bundles(records))
        selected = selected_bundle(records, version_id, target, bundle_index=bundle_index)
        accepted, partial = [], []
        for value in evaluation.readings_for(version_id):
            if eligible is not None and value["id"] not in eligible:
                continue
            assessment = evaluation.once(("assessed", value["id"]), lambda value=value: _assess(records, evaluation, value))
            if value["depth"] == "fulltext":
                # Both digests are recomputed with the current identity function, so
                # a reading recorded under an earlier representation stays current
                # while its inspected units are the units required today.
                own = records.get("source_bundle", {}).get(value.get("bundle_id"))
                if selected is None or own is None or unit_digest(own, records) != unit_digest(selected, records):
                    partial.append(dict(value, assessment=dict(assessment, status="partial", pending=[obligation(
                        "reading_bundle_stale", "Inspect the currently required source bundle; historical readings are preserved.", version_id=version_id)])))
                    continue
                if target and target.get("id") == version_id and (target.get("sha256") is None or selected["original_sha256"] != target["sha256"]):
                    continue
            (accepted if assessment["status"] == "complete" else partial).append(dict(value, assessment=assessment))
        return sorted(accepted, key=lambda r: r["id"]), partial

    return evaluation.compute_once_in_root(("current_readings", version_id, digest(target), eligible), compute)


def validate_fulltext_link(records, link):
    """Separate a citation that cannot be read at full depth from a missing reading."""
    from .source_links import fulltext_capture
    capture = fulltext_capture(exact_work(records, link['version_id']), link['source_id'])
    if capture is None or link['artifact'] not in (capture['original'], capture['text']):
        raise ResearchError('source_link_not_fulltext', SOURCE_LINK_NOT_FULLTEXT_MESSAGE,
                            dict(version_id=link['version_id'], artifact=link['artifact']))
    return capture


def list_reading_targets(records, link, capture, *, target=None):
    """Include main bundles that explicitly inspect the cited supplement."""
    if target is not None or capture is None:
        return [target]
    original = capture['original']['sha256']
    originals = {original}
    for bundle in records.get('source_bundle', {}).values():
        if bundle['version_id'] == link['version_id'] and any(
                unit['kind'] == 'supplement' and unit['link'] is not None
                and original_identity(records, unit['link']) == original for unit in bundle['units']):
            originals.add(bundle['original_sha256'])
    return [dict(id=link['version_id'], sha256=sha) for sha in sorted(originals)]


def validate_read_evidence(records, artifacts, link, *, depth="fulltext", target=None, eligible_reading_ids=None):
    """Task 4 claim boundary. Verify an anchored link and an applicable reading.

Returns {reading_id, digest, depth, mechanical_only}. This validates documented
source inspection, not comprehension, entailment, or the truth of a claim.
"""
    evaluation = Evaluation.of(records, artifacts)
    context = evaluation.link(link)
    if depth not in ("fulltext", "abstract", "passage"):
        raise ResearchError("invalid_reading", "Unsupported required evidence depth")
    if depth == 'fulltext':
        validate_fulltext_link(records, link)
    targets = list_reading_targets(records, link, context['capture'], target=target)
    eligible_ids = None if eligible_reading_ids is None else frozenset(eligible_reading_ids)
    coverage, assessed = [], set()
    for pin in targets:
        readings, _ = current_readings(records, evaluation, link["version_id"], target=pin,
                                       eligible_reading_ids=eligible_ids)
        for reading in readings:
            eligible = (reading["depth"] == "fulltext" and complete_original(context) if depth == "fulltext" else
                        reading["assessment"]["includes_abstract"] if depth == "abstract" else True)
            if not eligible or reading['id'] in assessed:
                continue
            assessed.add(reading['id'])
            inspections = [i['link'] for i in reading['inspections']]
            gaps = uncovered_text_intervals(inspections, link, records)
            if gaps == [] or gaps is None and any(contains(i, link, records) for i in inspections):
                return {"reading_id": reading["id"], "digest": digest(reading), "depth": depth, "mechanical_only": True}
            if gaps is not None:
                identity = link_identity(link, records)
                identity.pop('locator')
                coverage.append(dict(reading_id=reading['id'], source_id=link['source_id'], artifact=link['artifact'],
                    **identity, uncovered_intervals=gaps, coordinate_unit='unicode_code_points', interval_semantics='half_open'))
    raise ResearchError("reading_missing", "Read the linked exact source at the required depth before relying on it",
                        {"version_id": link["version_id"], "depth": depth, "path": link["artifact"]["path"],
                         "coverage": coverage, "coverage_status": 'uncovered' if assessed else 'no_eligible_complete_reading'})


def fulltext_coverage(records, artifacts, version_id, *, target=None, eligible_reading_ids=None):
    """Every distinct available main body needs its current required-unit bundle."""
    evaluation = Evaluation.of(records, artifacts)
    eligible = None if eligible_reading_ids is None else frozenset(eligible_reading_ids)

    def compute():
        work = exact_work(records, version_id)
        accepted, missing = {}, []
        has_main_candidate = any(
            not is_component(capture) and capture["availability"] == "available"
            and (not target or target.get("id") != work["id"]
                 or capture["original"]["sha256"] == target.get("sha256"))
            for capture in work["fulltexts"])
        bundle_index = {}
        if has_main_candidate:
            bundle_index = evaluation.compute_once_in_root(("bundle_index",), lambda: index_bundles(records))
        captures = main_captures(records, work, target, bundle_index=bundle_index)
        for capture in captures:
            pin = {"id": version_id, "sha256": capture["original"]["sha256"]}
            bundle = selected_bundle(records, version_id, pin, bundle_index=bundle_index)
            readings, partial = current_readings(records, evaluation, version_id, target=pin, eligible_reading_ids=eligible)
            full = next((r for r in readings if r["depth"] == "fulltext"), None)
            if full is not None:
                accepted[full["id"]] = full
            else:
                missing.append({"source_id": capture["source_id"], "original_sha256": capture["original"]["sha256"],
                                "paths": [capture["original"]["path"], capture["text"]["path"]],
                                "bundle_id": bundle["id"] if bundle else None,
                                "pending": [o for r in partial if r.get("bundle_id") == (bundle["id"] if bundle else None)
                                            for o in r["assessment"]["pending"]]})
        if not captures:
            missing.append({"source_id": None, "original_sha256": None, "paths": [], "bundle_id": None, "pending": []})
        return {"complete": not missing, "readings": accepted, "missing": missing}

    return evaluation.compute_once_in_root(("fulltext_coverage", version_id, digest(target), eligible), compute)


def require_fulltext(store, payload, *, expected_revision, request_id):
    def prepare(records, value):
        fields(value, ("id", "profile", "version_id", "purpose", "reason"), ("historical_cutoff", "depends_on", "depth"))
        profile_name(value["profile"])
        exact_work(records, value["version_id"])
        text(value["reason"], "Full-depth reason")
        if value["purpose"] not in FULLTEXT_PURPOSES:
            raise ResearchError("invalid_input", "A full-depth dependency needs a supported consequential purpose")
        if value["purpose"] in DEPENDENT_PURPOSES:
            text(value.get("depends_on"), "The claim, lineage entry or finding that depends on this source")
        if value.get("historical_cutoff") is not None:
            iso_date(value["historical_cutoff"])
        if value["purpose"] == "core":
            from .depth import resolve_depth_values
            from .sampling import core_requirements
            depth = resolve_depth_values(records, value.get("depth"), keys=("core_fulltexts",), profile=value["profile"])
            limit = depth["core_fulltexts"]
            if len(core_requirements(records, value["profile"])) >= limit:
                raise ResearchError("core_limit_reached", "A verification reads at most " + str(limit) + " core papers in full",
                                    {"limit": limit})
            value = dict(value, depth=depth)
        elif "depth" in value:
            raise ResearchError("invalid_input", "Fulltext depth amounts apply to core requirements")
        value = dict(value, critical=True)
        return [immutable_record(records, "fulltext_requirement", value["id"], value)], value

    return prepared_mutation(store, "literature.require_fulltext", payload, prepare,
                             expected_revision=expected_revision, request_id=request_id)


TERMINAL_ORIGIN_STATUSES = (403, 404, 410, 451)
REGISTRY_PROVIDERS = ("crossref", "openalex")


def _terminal_origin_capture(records, source, version_id, depth, policy):
    return (source.get("capture_method") == "http" and source.get("requested_identifier") == version_id
            and source.get("http_status") in policy["allowed_statuses"] and source.get("response_complete") is True
            and source.get("response") is not None and source.get("status") == "failed"
            and source.get("provider") == ("fulltext" if depth == "fulltext" else "arxiv"))


def registry_abstract_present(records, source):
    """Whether the work a registry capture observed carries a complete abstract."""
    observed = records.get("work", {}).get(source.get("observed_identifier"))
    return observed is not None and any(a["completeness"] == "complete" for a in observed["abstracts"])


def registries_addressing(work):
    """Registries the harness can query for the work's own identifiers: Crossref for a DOI, OpenAlex for a DOI or OpenAlex id."""
    identifiers = [work["id"], *work["aliases"]]
    registries = set()
    if any(i.startswith("doi:") for i in identifiers):
        registries.update(REGISTRY_PROVIDERS)
    if any(i.startswith("openalex:") for i in identifiers):
        registries.add("openalex")
    return registries


def _registry_capture_without_abstract(records, source, work):
    imported = source.get("provider") in ("web", "mcp") and source.get("imported") is True and source.get("id") in work["source_ids"]
    registry = (source.get("capture_method") == "http" and source.get("provider") in REGISTRY_PROVIDERS
                and source.get("requested_identifier") in [work["id"], *work["aliases"]] and source.get("http_status") == 200
                and source.get("observed_identifier") in [work["id"], *work["aliases"]]
                and source.get("observed_identifier") in records.get("work", {}))
    return ((imported or registry) and source.get("status") == "captured" and source.get("response_complete") is True
            and source.get("response") is not None and not registry_abstract_present(records, source))


def qualify_availability(records, artifacts, value):
    """Validate a policy against current source bindings and bytes without changing records."""
    try:
        fields(value, ("id", "profile", "version_id", "depth", "source_ids", "reason", "policy"), code="invalid_availability")
        text(value["id"], "Availability ID", code="invalid_availability")
        profile_name(value["profile"])
        work = exact_work(records, value["version_id"])
        text(value["reason"], "Unavailability reason", code="invalid_availability")
        if value["depth"] not in ("abstract", "fulltext"):
            raise ResearchError("invalid_availability", "Availability policy covers abstract or fulltext retrieval")
        strings(value["source_ids"], "Retrieval attempts", nonempty=True, code="invalid_availability")
        policy = value["policy"]
        fields(policy, ("id", "minimum_attempts", "allowed_statuses", "rationale"), code="invalid_availability")
        text(policy["id"], "Policy ID", code="invalid_availability")
        text(policy["rationale"], "Policy rationale", code="invalid_availability")
        statuses = policy["allowed_statuses"]
        if (type(policy["minimum_attempts"]) is not int or not 1 <= policy["minimum_attempts"] <= len(value["source_ids"])
                or not isinstance(statuses, list) or not statuses or any(type(status) is not int for status in statuses)):
            raise ResearchError("invalid_availability", "The policy must state a minimum attempt count and the captured HTTP statuses it accepts")
        sources = [records.get("source", {}).get(source_id, {}) for source_id in value["source_ids"]]
        if all(status in TERMINAL_ORIGIN_STATUSES for status in statuses):
            if not all(_terminal_origin_capture(records, s, value["version_id"], value["depth"], policy) for s in sources):
                raise ResearchError("invalid_availability", "Rate limits, resource pauses, timeouts, partial captures and unrelated failures are not source unavailability")
        elif statuses == [200] and value["depth"] == "abstract" and not value["version_id"].startswith("arxiv:"):
            if (not all(_registry_capture_without_abstract(records, s, work) for s in sources)
                    or not registries_addressing(work) <= {s["provider"] for s in sources}):
                raise ResearchError("invalid_availability", "Registry abstract absence needs a complete capture of this work from every registry that addresses its identifiers, none carrying an abstract")
        else:
            raise ResearchError("invalid_availability", "The policy must require captured terminal origin failures, or registry abstract absence at abstract depth for a non-arXiv work")
        for source in sources:
            artifacts.read(source["response"])
    except ResearchError as error:
        if error.code in ("artifact_missing", "artifact_corrupt"):
            raise
        details = {key: value[key] for key in ("id", "version_id", "depth", "source_ids")
                   if isinstance(value, dict) and key in value}
        details.update(error.details or {})
        raise ResearchError("invalid_availability", error.message, details) from error


def record_availability(store, payload, *, expected_revision, request_id):
    def prepare(records, value):
        qualify_availability(records, store.build_artifact_store(), value)
        return [immutable_record(records, "availability", value["id"], value)], dict(value, qualification="noncritical_only")

    return prepared_mutation(store, "literature.availability", payload, prepare,
                             expected_revision=expected_revision, request_id=request_id)
