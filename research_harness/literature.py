"""Evidence-linked bundles, five-purpose searches and foundation projections.

import_bundle accepts {id, version_id, source_id, scope: article|passage,
completeness: complete|partial, units, inventory, bibliography, resolutions}.
Each unit is {id, kind, required, link: Link|null, reason?, url?}. A missing unit
requires a reason and retrieval URL. Inventory is {text, links: [Link]}; it is a
source-anchored human assertion, not automatic verification of completeness.
Bibliography is {complete: bool, unit_id: str|null, entries: [{target, kind,
link, reason}]}. Kinds are paper, nonpaper, unknown. Resolutions use the same
fields plus reference_id and explicitly account for earlier observations.
An entry or resolution of kind paper can add target_family, the canonical id
of an acquired family that an alias assertion names for its target
(identities.select_family; invalid_family_selection otherwise). The choice
needs the same link and reason as any entry, is kept on the recorded occurrence
or resolution, and changes only that occurrence; without it an ambiguous
target stays reference_identity_ambiguous.

record_search accepts {id, profile, purpose, queries, responses, captured_at,
scope, found_work_ids, verdict, cited_work_ids, impact, gaps, dispositions,
resolved?}. Responses contain {source_id, query, query_locator?, results_pointer?}.
Every found work carries one disposition (relevant, contradictory,
potentially_relevant, out_of_scope, duplicate, unresolved) with a reason; cited
works are relevant or contradictory. Each cited work is a critical full-text
requirement while its judgment is the selected one of its profile and purpose;
the requirements of a replaced judgment stop counting
(graph.find_active_requirements). A new search for a purpose carries forward
every contradictory or unresolved work of the selected search, or names it under
resolved with a reason. A judgment stays current while its scope, the content of
the works it rests on (roots, required full texts, found and cited works) and the
citation frontier (graph families and tiers) are unchanged; a new version of an
unrelated reference does not invalidate it. Native registry captures
use their parser; web/MCP JSON requires results_pointer into the actual array
and the original import mappings for every result. Query provenance is a saved
response locator or the exact query in its captured URL. Under the bounded
preparation policies each captured query carries at most its recorded effective
hits_per_query across all responses. A question may be recorded provisionally
before roots; binding {provisional_search_id, reason} on a later scoped search
reuses its exact responses without recapture. Search coverage describes saved
results and does not establish universal novelty.
"""

from __future__ import annotations

import copy
import json
from urllib.parse import urlsplit, urlunsplit

from .artifacts import ArtifactStore, _Workspace
from .cohort_evidence import cohort_report
from .errors import ResearchError
from .components import compute_binding_identity, is_component, validate_binding
from .evaluation import Evaluation
from .native_writes import write_atomic
from .evidence import digest
from .graph import (citation_graph, find_active_requirements, find_bound_requirements, format_search_requirement_id, obligation,
                    selected_bundle, validate_target)
from .http import safe_url
from .identities import select_family
from .imports import _pointer
from .operations import fields, immutable_record, iso_date, prepared_mutation, profile_name, strings, text, timestamp
from .principles import preparation_policy
from .providers import _json
from . import resources
from . import screening
from .reading import bundle_digest, current_readings, fulltext_coverage, registry_abstract_present, required_unit_obligations
from .search_pages import (NATIVE_PARSE_VERSION, build_search_coverage, enumerate_pages,
                           find_capture_interval_warnings, find_captured_ordering, find_captured_query_values, native_page)
from .source_links import admits_capture_class, captured_source, complete_original, contains, covers_text, exact_work, fulltext_capture, original_identity, read_locator, validate_link


SEARCH_PURPOSES = ("direct", "originals", "theory", "adjacent", "recent")
DEVELOPMENT_PURPOSES = ("downstream", "next_step", "exemplars", "changes")
NOVELTY_VERDICTS = ("nothing-new", "scooped", "replicate-extend", "contradicted", "novel-confirmed")
DISPOSITIONS = ("relevant", "contradictory", "potentially_relevant", "out_of_scope", "duplicate", "unresolved")
CARRIED_DISPOSITIONS = ("contradictory", "unresolved")
UNIT_KINDS = ("text", "abstract", "figure", "table", "equation", "supplement", "bibliography")
SEARCH_QUERY_BINDING_MESSAGE = ('query does not equal the value of a search-query parameter of the captured URL '
    'of this response, or the path segment that a web import bound with query_path. Give one of these exact '
    'values. For arXiv, bind search_query, or id_list when search_query is absent or empty. The search row '
    'of the CLI reference names the parameters of each provider. For a web or MCP capture, you can instead '
    'name a saved value of the response with query_locator. A capture from arXiv, OpenAlex or Crossref '
    'needs the value of its URL parameter in every case.')
SEARCH_COMPLETION_GUIDANCE = (
    'For a planned later round, declare completes when recording each search. '
    'If both rounds were already recorded without completes, keep them unchanged. Record new searches using '
    'the retained captures and declare every material predecessor they replace. Bind those new searches in '
    'the minimum.')


def _reference(value, records, artifacts, version_id, bibliography_unit):
    fields(value, ("target", "kind", "link", "reason"), ("reference_id", "target_family"), code="invalid_bibliography")
    if value["kind"] not in ("paper", "nonpaper", "unknown"):
        raise ResearchError("invalid_bibliography", "Classify the reference as paper, nonpaper or unknown")
    text(value["reason"], "Reference classification", code="invalid_bibliography")
    context = validate_link(records, artifacts, value["link"])
    if (context["work"]["id"] != version_id or bibliography_unit is None or bibliography_unit["link"] is None
            or not contains(bibliography_unit["link"], value["link"], records)):
        raise ResearchError("invalid_bibliography", "Each occurrence must be anchored within this version's bibliography unit")
    if value["target"] is not None:
        from .identities import normalize_identifier
        canonical = normalize_identifier(value["target"])
        if canonical != value["target"]:
            raise ResearchError("invalid_bibliography", "Use a canonical reference target identifier",
                                {"target": value["target"], "canonical": canonical})
    if value["kind"] == "paper" and value["target"] is None:
        raise ResearchError("invalid_bibliography", "An identified paper reference needs its exact identifier or family")
    if "target_family" in value:
        if value["kind"] != "paper":
            raise ResearchError("invalid_bibliography", "Only an identified paper reference can select a target family")
        select_family(records, value["target"], value["target_family"])


def import_bundle(store, payload, *, expected_revision, request_id):
    def prepare(records, value):
        fields(value, ("id", "version_id", "source_id", "scope", "completeness", "units", "inventory", "bibliography", "resolutions"), code="invalid_bundle")
        text(value["id"], "Bundle ID", code="invalid_bundle")
        work = exact_work(records, value["version_id"])
        artifacts = Evaluation(records, store.build_artifact_store())
        source = captured_source(records, artifacts, value["source_id"])
        capture = fulltext_capture(work, source["id"])
        if value["scope"] not in ("article", "passage") or value["completeness"] not in ("complete", "partial"):
            raise ResearchError("invalid_bundle", "Declare article/passage scope and complete/partial bundle inventory")
        if is_component(capture):
            raise ResearchError("invalid_bundle", "A supplement component cannot be an article main source")
        if value["scope"] == "article" and (capture is None or capture["availability"] != "available"
                or not admits_capture_class(source, 'article_bundle')):
            raise ResearchError("invalid_bundle", "Article bundles require acquired original full text; tool responses remain passages")
        if value["scope"] == "passage" and value["completeness"] == "complete":
            raise ResearchError("invalid_bundle", "A passage cannot certify a complete article bundle")
        if not isinstance(value["units"], list) or not value["units"]:
            raise ResearchError("invalid_bundle", "Declare the article's actual text, visual and supplement units")
        units, visual_resources = {}, []
        for unit in value["units"]:
            fields(unit, ("id", "kind", "required", "link"), ("reason", "url"), code="invalid_bundle")
            text(unit["id"], "Unit ID", code="invalid_bundle")
            if unit["id"] in units or unit["kind"] not in UNIT_KINDS or type(unit["required"]) is not bool:
                raise ResearchError("invalid_bundle", "Units need unique IDs, supported kinds and an explicit requirement")
            units[unit["id"]] = unit
            if unit["link"] is None:
                text(unit.get("reason"), "Missing unit reason", code="invalid_bundle")
                safe_url(unit.get("url"))
                continue
            context = validate_link(records, artifacts, unit["link"])
            validate_binding(records, artifacts, value["version_id"], context["capture"],
                             main_sha256=capture["original"]["sha256"] if capture else source["response"]["sha256"])
            if context["work"]["id"] != value["version_id"]:
                raise ResearchError("source_mismatch", "A bundle cannot borrow another article or version's units")
            if unit["kind"] in ("figure", "table", "equation") and unit["link"]["locator"]["kind"] not in ("pdf", "html"):
                raise ResearchError("invalid_bundle", "Required visual material needs a locator in the original document")
            if context["visual"] is not None and unit["required"]:
                visual_resources.append({"unit_id": unit["id"], "original_sha256": original_identity(records, unit["link"]),
                                         "resources": context["visual"]["resources"]})
        if value["scope"] == "article" and not any(u["kind"] == "text" and u["required"] and u["link"] is not None
                and u["link"]["source_id"] == source["id"] and u["link"]["artifact"] == capture["text"] for u in units.values()):
            raise ResearchError("invalid_bundle", "An article bundle must delimit its acquired main text")
        inventory = value["inventory"]
        fields(inventory, ("text", "links"), code="invalid_bundle")
        text(inventory["text"], "Article inventory note", code="invalid_bundle")
        if not isinstance(inventory["links"], list) or not inventory["links"]:
            raise ResearchError("invalid_bundle", "Anchor the article-boundary and required-material inventory in saved sources")
        for link in inventory["links"]:
            context = validate_link(records, artifacts, link)
            validate_binding(records, artifacts, value["version_id"], context["capture"],
                             main_sha256=capture["original"]["sha256"] if capture else source["response"]["sha256"])
            if context["work"]["id"] != value["version_id"]:
                raise ResearchError("source_mismatch", "The inventory must describe this exact version")
        bibliography = value["bibliography"]
        fields(bibliography, ("complete", "unit_id", "entries"), code="invalid_bibliography")
        if bibliography["unit_id"] is not None:
            text(bibliography["unit_id"], "Bibliography unit ID", code="invalid_bibliography")
        unit = units.get(bibliography["unit_id"])
        if type(bibliography["complete"]) is not bool or not isinstance(bibliography["entries"], list):
            raise ResearchError("invalid_bibliography", "Bibliography completeness and occurrences must be explicit")
        if bibliography["complete"] and (value["scope"] != "article" or unit is None or unit["kind"] != "bibliography" or unit["link"] is None):
            raise ResearchError("invalid_bibliography", "Only a located article bibliography can establish reference coverage")
        if bibliography["complete"]:
            context = validate_link(records, artifacts, unit["link"])
            if context["visual"] is not None and context["visual"]["pending"]:
                raise ResearchError("invalid_bibliography", "Acquire and link the original visual bibliography bytes before declaring completeness",
                                    {"pending": context["visual"]["pending"]})
            if not complete_original(context) or (context["capture"]["original"]["sha256"] != capture["original"]["sha256"]
                    and not any(u["kind"] == "supplement" and u["required"] and u["link"] is not None
                        and covers_text(artifacts, u["link"]) and contains(u["link"], unit["link"], records) for u in units.values())):
                raise ResearchError("invalid_bibliography", "Complete bibliography requires the main original or an explicitly complete original supplement")
        if not isinstance(value["resolutions"], list):
            raise ResearchError("invalid_bibliography", "Reference resolutions must be an array")
        changes, occurrence_ids = [], []
        for index, entry in enumerate(bibliography["entries"]):
            _reference(entry, records, artifacts, value["version_id"], unit)
            identifier = "bib:" + digest([value["id"], index])
            occurrence = {"id": identifier, "source_id": entry["link"]["source_id"], "source_work_id": work["id"],
                          "work_id": work["work_id"], "ordinal": index, "target": entry["target"], "kind": entry["kind"],
                          "raw": entry["link"]["locator"], "bundle_id": value["id"], "evidence": entry}
            if "target_family" in entry:
                occurrence["target_family"] = entry["target_family"]
            changes.append(immutable_record(records, "reference_occurrence", identifier, occurrence))
            occurrence_ids.append(identifier)
        resolved = set()
        for resolution in value["resolutions"]:
            _reference(resolution, records, artifacts, value["version_id"], unit)
            text(resolution.get("reference_id"), "Reference occurrence ID", code="invalid_bibliography")
            occurrence = records.get("reference_occurrence", {}).get(resolution.get("reference_id"))
            if occurrence is None or occurrence["source_work_id"] != work["id"] or occurrence["id"] in resolved:
                raise ResearchError("invalid_bibliography", "Resolve each existing occurrence once within its exact source version")
            resolved.add(occurrence["id"])
            changes.append(("reference_resolution", occurrence["id"], dict(resolution, bundle_id=value["id"])))
        existing = records.get("source_bundle", {}).get(value["id"])
        bundle = dict(value, original_sha256=capture["original"]["sha256"] if capture else source["response"]["sha256"],
                      includes_abstract=capture["includes_abstract"] if capture else False, occurrence_ids=occurrence_ids,
                      visual_resources=visual_resources,
                      sequence=existing["sequence"] if existing else len(records.get("source_bundle", {})) + 1)
        for earlier in records.get("source_bundle", {}).values():
            if earlier["version_id"] == work["id"] and earlier["original_sha256"] == bundle["original_sha256"]:
                for unit in earlier["units"]:
                    if unit["required"] and (unit["id"] not in units or not units[unit["id"]]["required"] or units[unit["id"]]["kind"] != unit["kind"]):
                        raise ResearchError("invalid_bundle", "A new inventory cannot drop or demote previously required units of the same original body",
                                            {"unit_id": unit["id"], "previous_bundle_id": earlier["id"]})
                    if unit["required"] and unit["link"] is not None and unit["link"]["locator"]["kind"] == "html":
                        previous = validate_link(records, artifacts, unit["link"])["visual"]["resources"]
                        retained = next((v["resources"] for v in visual_resources if v["unit_id"] == unit["id"]), [])
                        if not {r["url"] for r in previous} <= {r["url"] for r in retained}:
                            raise ResearchError("invalid_bundle", "An anchor change cannot discard known resources of a required visual",
                                                {"unit_id": unit["id"], "previous_bundle_id": earlier["id"]})
        changes.append(immutable_record(records, "source_bundle", value["id"], bundle))
        changes.append(("bundle_selection", work["id"], {"bundle_id": value["id"]}))
        updated = copy.deepcopy(work)
        for identifier in occurrence_ids:
            if identifier not in updated["references"]:
                updated["references"].append(identifier)
        reference_set = {"source_id": source["id"], "bundle_id": value["id"], "occurrence_ids": occurrence_ids,
                         "metadata": {"status": "provided", "bibliography_complete": bibliography["complete"], "scope": "article_bibliography"}}
        if reference_set not in updated["reference_sets"]:
            updated["reference_sets"].append(reference_set)
        changes.append(("work", work["id"], updated))
        result = {"id": value["id"], "version_id": work["id"], "digest": bundle_digest(bundle, records), "occurrence_ids": occurrence_ids}
        if "problem" in records.get("workspace", {}):
            from .bundle_citation_diagnostics import describe_bundle_citation_warning
            warning = describe_bundle_citation_warning(records, artifacts, work, value["units"], bundle["original_sha256"])
            if warning is not None:
                result["warnings"] = [warning]
        return changes, result

    return prepared_mutation(store, "literature.bundle", payload, prepare, expected_revision=expected_revision, request_id=request_id)


def _search_response(records, artifacts, response, scope, *, parse_version=1):
    fields(response, ("source_id", "query"), ("query_locator", "results_pointer"), code="invalid_search")
    source = captured_source(records, artifacts, response["source_id"])
    text(response["query"], "Search query", code="invalid_search")
    imports = ([r for r in records.get("source_import", {}).values() if r["source_id"] == source["id"]]
               if source["provider"] in ("web", "mcp") else [])
    path_query = imports[0].get("query_binding") if source["provider"] == "web" and len(imports) == 1 else None
    if response.get("query_locator") is not None:
        if read_locator(artifacts, source["response"], response["query_locator"]) != response["query"]:
            raise ResearchError("invalid_search", "The recorded query must equal its original response value")
    else:
        actual = find_captured_query_values(source)
        if response["query"] not in actual and (path_query is None or response["query"] != path_query["value"]):
            raise ResearchError("invalid_search", SEARCH_QUERY_BINDING_MESSAGE)
    if source["provider"] in ("arxiv", "openalex", "crossref"):
        page = native_page(source, artifacts.read(source["response"]), response["query"], scope, parse_version=parse_version)
        found, pending = page["found"], []
    elif source["provider"] in ("web", "mcp"):
        page = None
        try:
            raw = _pointer(_json(artifacts.read(source["response"]), require_object=False), response.get("results_pointer"))
        except ResearchError as error:
            raise ResearchError("invalid_search", "Tool searches require a locator into the original JSON result array") from error
        if not isinstance(raw, list):
            raise ResearchError("invalid_search", "The original search results must be an array, including an actual empty array")
        if len(imports) != 1:
            raise ResearchError("invalid_search", "Import the original tool response and result mappings first")
        imported = imports[0]
        prefix = response["results_pointer"].rstrip("/") + "/"
        covered = set()
        mappings = imported["mappings"]
        if isinstance(mappings, dict):
            mappings = mappings["records"]
        for mapping in mappings:
            pointer = mapping["id"]
            if pointer.startswith(prefix):
                index, separator, _ = pointer[len(prefix):].partition("/")
                if separator:
                    covered.add(index)
        if len(mappings) != len(raw) or covered != {str(i) for i in range(len(raw))}:
            raise ResearchError("invalid_search", "Preserve an explicit imported work mapping for every returned result")
        found, pending = imported["work_ids"], list(imported["failures"])
    else:
        raise ResearchError("invalid_search", "Use a supported registry or web/MCP search-response capture")
    for identifier in found:
        if identifier not in records.get("work", {}) or source["id"] not in records["work"][identifier]["source_ids"]:
            raise ResearchError("invalid_search", "Found works must retain this search response as provenance")
    return source, found, pending, page


def _graph(evaluation, profile):
    def compute():
        evaluation.counters["graph_builds"] += 1
        return citation_graph(evaluation.records, profile)
    return evaluation.once(("graph", profile), compute)


def frontier(evaluation, profile):
    """The candidate frontier a judgment was made against: graph families with their tiers and the
families of required full texts. The works other purposes found enter a section through the
judgments digest, so recording one purpose does not stale the others."""
    records = evaluation.records
    rows = {(node["work_id"], str(node["tier"])) for node in _graph(evaluation, profile)["nodes"]}
    for requirement in find_active_requirements(records).values():
        work = records.get("work", {}).get(requirement["version_id"])
        if requirement["profile"] == profile and work:
            rows.add((work["work_id"], "requirement"))
    return sorted([family, tier] for family, tier in rows)


def frontier_digest(evaluation, profile):
    return digest(frontier(evaluation, profile))


def _relevant_versions(records, scope, found, cited):
    """Versions whose content a judgment rests on: roots, required full texts, found and cited works."""
    families = set()
    for version in list(scope.get("roots", [])) + list(found) + list(cited):
        work = records.get("work", {}).get(version)
        families.add(work["work_id"] if work else version)
    for requirement in find_active_requirements(records).values():
        work = records.get("work", {}).get(requirement["version_id"])
        if requirement["profile"] == scope["profile"] and work:
            families.add(work["work_id"])
    versions = set(found) | set(cited)
    for family in families:
        versions.update(records.get("work_family", {}).get(family, {}).get("version_ids", []))
    return versions


def _search_evidence_digest(evaluation, scope, found, cited=()):
    """Relevant content changes invalidate judgments; receipt-only repeats and unrelated references do not."""
    records = evaluation.records
    graph = _graph(evaluation, scope["profile"])
    versions = _relevant_versions(records, scope, found, cited)
    works = {}
    for version in sorted(versions):
        work = records.get("work", {}).get(version, {})
        content = {k: work.get(k) for k in ("id", "work_id", "version", "title", "authors", "publication_date", "category", "type")}
        content["known_versions"] = records.get("work_family", {}).get(work.get("work_id"), {}).get("version_ids", [])
        content["abstracts"] = sorted({digest([a["artifact"]["sha256"], a["completeness"]]) for a in work.get("abstracts", [])})
        content["date_assertions"] = sorted({digest(a["values"]) for a in work.get("date_assertions", [])})
        content["fulltexts"] = sorted({digest([c["original"]["sha256"] if c["original"] else None,
            c["text"]["sha256"] if c["text"] else None, c["availability"], c["includes_abstract"]] + ([compute_binding_identity(c)] if is_component(c) else []))
            for c in work.get("fulltexts", [])})
        content["references"] = sorted({digest([r["target"], r["kind"], r["raw"]]) for r in graph["references"] if r["version_id"] == version})
        content["aliases"] = {k: sorted({a["work_id"] for a in record["assertions"]}) for k, record in records.get("alias", {}).items()
                              if k in work.get("aliases", []) or any(a["work_id"] == work.get("work_id") for a in record["assertions"])}
        bundle = selected_bundle(records, version, scope.get("target"))
        content["bundle_digest"] = bundle_digest(bundle, records) if bundle else None
        content["visual_assets"] = sorted({digest([a["html_sha256"], a["url"], a["availability"],
            a["artifact"]["sha256"] if a["artifact"] else None]) for a in records.get("visual_asset", {}).values() if a["version_id"] == version})
        works[version] = content
    return digest([scope, works])


def validate_search_dispositions(value):
    found = set(value["found_work_ids"])
    judged = {}
    for item in _items_list(value["dispositions"], "Dispositions"):
        fields(item, ("work_id", "disposition", "reason"), code="invalid_search")
        text(item["reason"], "Disposition reason", code="invalid_search")
        if (item["disposition"] not in DISPOSITIONS or not isinstance(item["work_id"], str)
                or item["work_id"] not in found or item["work_id"] in judged):
            raise ResearchError("invalid_search", "Judge each found work exactly once with a supported disposition")
        judged[item["work_id"]] = item["disposition"]
    if set(judged) != found:
        raise ResearchError("invalid_search", "Every found work needs a disposition")
    if any(judged[w] not in ("relevant", "contradictory") for w in value["cited_work_ids"]):
        raise ResearchError("invalid_search", "Cited works are the relevant or contradictory found works")
    resolved = {}
    for item in _items_list(value.get("resolved", []), "Resolved findings"):
        fields(item, ("work_id", "reason"), code="invalid_search")
        text(item["work_id"], "Resolved work", code="invalid_search")
        text(item["reason"], "Resolution", code="invalid_search")
        resolved[item["work_id"]] = item["reason"]
    return judged, resolved


def check_carried_search_findings(records, value, judged, resolved):
    selection = records.get("search_selection", {}).get(value["profile"] + ":" + value["purpose"])
    previous = records.get("literature_search", {}).get(selection["search_id"]) if selection else None
    for item in (previous or {}).get("dispositions", []):
        carried = judged.get(item["work_id"]) in CARRIED_DISPOSITIONS + ("relevant",)
        if item["disposition"] in CARRIED_DISPOSITIONS and not carried and item["work_id"] not in resolved:
            raise ResearchError("search_findings_dropped", "Carry forward or explicitly resolve the selected search's contradictory and unresolved findings",
                                {"work_id": item["work_id"], "disposition": item["disposition"], "search_id": previous["id"]})


def _build_judged_records(records, value):
    """The records a new judgment is assessed against. Once it is selected, the requirements of the
    judgment it replaces stop counting, and it creates its own for the works it cites. The graph, the
    frontier and the evidence digest see a requirement only through its work family, so each family the
    new judgment cites keeps in view every requirement record of its profile that covered it, including
    the records of replaced judgments. The judgment is then stale for itself only when it cites a family
    that no requirement record covered before, as when every requirement counted. The view lists the
    requirements that count and names no search selection, so none of them is retired again."""
    selection = records.get("search_selection", {}).get(value["profile"] + ":" + value["purpose"])
    previous = records.get("literature_search", {}).get(selection["search_id"]) if selection else None
    retiring_ids = set()
    if previous is not None and previous["id"] != value["id"]:
        retiring_ids = {format_search_requirement_id(previous["id"], version) for version in previous["cited_work_ids"]}
    works = records.get("work", {})
    cited_families = {works[version]["work_id"] for version in value["cited_work_ids"]}
    counted_requirements = find_active_requirements(records)
    judged_requirements = {key: requirement for key, requirement in records.get("fulltext_requirement", {}).items()
                           if (key in counted_requirements and key not in retiring_ids)
                           or (requirement["profile"] == value["profile"]
                               and works.get(requirement["version_id"], {}).get("work_id") in cited_families)}
    # When the view keeps exactly the requirements that count, the judgment is assessed on the records
    # themselves, with the caller's evaluation.
    if judged_requirements == counted_requirements:
        return records
    return dict(records, fulltext_requirement=judged_requirements, search_selection={})


def _items_list(value, name):
    if not isinstance(value, list):
        raise ResearchError("invalid_search", name + " must be an array")
    return value


def find_search_integrity_errors(search):
    """Keep parser/integrity failures separate from bounded enumeration."""
    if "integrity_errors" in search:
        return search["integrity_errors"]
    return [item for item in search.get("pending", []) if item.get("code") != "search_response_incomplete"]


def build_search_capture(artifacts, response, source, found, page):
    """Keep raw returned row counts, including rows a parser could not import."""
    count = page["count"] if page is not None else len(_pointer(
        _json(artifacts.read(source["response"]), require_object=False), response["results_pointer"]))
    return {"source": source, "query": response["query"], "found": found, "page": page,
            "results_pointer": response.get("results_pointer"), "returned_count": count}


def find_search_coverage(search, records=None, artifacts=None):
    """Read saved coverage or derive legacy coverage without rewriting reports.

    With the snapshot and artifact store, legacy receipts establish the same
    coverage as new calls. Without them, complete page-group evidence remains
    usable; a query whose receipts cannot be located stays unspecified.
    """
    if "coverage" in search:
        return copy.deepcopy(search["coverage"])
    from .lineage import HITS_PER_QUERY
    requested = search.get("hits_per_query", HITS_PER_QUERY)
    if records is not None and artifacts is not None and search.get("responses"):
        evaluation = Evaluation.of(records, artifacts)
        captures, pages, pending = [], [], []
        for response in search["responses"]:
            source, found, gaps, page = _search_response(records, evaluation, response, search["scope"],
                                                       parse_version=search.get("native_parse_version", 1))
            captures.append(build_search_capture(evaluation, response, source, found, page))
            pending.extend(gaps)
            if page is not None:
                pages.append(page)
        groups, gaps = enumerate_pages(pages)
        return build_search_coverage(search["queries"], requested, captures, groups, pending + gaps)
    result = []
    for query in search.get("queries", []):
        groups = [group for group in search.get("page_groups", []) if group["query"] == query]
        providers = sorted({group["provider"] for group in groups})
        orders = [find_captured_ordering(group["provider"], group["parameters"]) for group in groups]
        ordering = orders[0] if orders and all(order == orders[0] for order in orders) else None
        response_ids = {response["source_id"] for response in search.get("responses", []) if response["query"] == query}
        covered_ids = {identifier for group in groups for identifier in group["source_ids"]}
        group_ids = {group["id"] for group in groups}
        query_errors = []
        for error in find_search_integrity_errors(search):
            if error.get("group_id") is not None:
                if error["group_id"] not in group_ids:
                    continue
            elif error.get("source_id") is not None and error["source_id"] not in response_ids | covered_ids:
                continue
            query_errors.append(error)
        established = bool(groups) and (not response_ids or response_ids == covered_ids)
        complete = established and all(group["complete"] for group in groups)
        if complete:
            kind = "complete"
        elif (established and len(groups) == 1 and ordering is not None
              and not query_errors and groups[0]["returned_count"] >= requested):
            kind = "top_k"
        else:
            kind = "bounded_unordered" if established else "unspecified"
        result.append({"query": query, "requested_k": requested,
                       "returned_count": sum(group["returned_count"] for group in groups) if complete else None,
                       "inspected_count": len(search.get("found_work_ids", [])) if len(search["queries"]) == 1 else None,
                       "page_positions": [], "provider": providers[0] if len(providers) == 1 else providers or None,
                       "ordering": ordering, "kind": kind})
    return result


def validate_search_binding(records, value, scope):
    """Bind unchanged provisional response identities to the current scope."""
    binding = value.get("binding")
    if binding is None:
        return None
    fields(binding, ("provisional_search_id", "reason"), code="invalid_search")
    text(binding["provisional_search_id"], "Provisional search ID", code="invalid_search")
    text(binding["reason"], "Search binding reason", code="invalid_search")
    previous = records.get("literature_search", {}).get(binding["provisional_search_id"])
    if (scope is None or previous is None or previous.get("provisional") is not True
            or previous["profile"] != value["profile"] or previous["purpose"] != value["purpose"]
            or previous["queries"] != value["queries"] or previous["responses"] != value["responses"]):
        raise ResearchError("invalid_search", "Bind the unchanged responses and queries of a provisional search with this profile and purpose to an existing scope")
    return {"id": value["id"], "search_id": value["id"], "provisional_search_id": previous["id"],
            "profile": value["profile"], "purpose": value["purpose"], "scope_digest": digest(scope),
            "response_source_ids": [response["source_id"] for response in value["responses"]],
            "reason": binding["reason"]}


def build_search_receipt(value, found, pending, page_groups, pages):
    queries = {group["id"]: group["query"] for group in page_groups}
    invalid = [dict(item, query=queries.get(item.get("group_id"))) for item in pending if item["code"] == "invalid_work"]
    incomplete = [dict(item, query=queries[item["group_id"]]) for item in pending
                  if item["code"] == "search_response_incomplete"]
    excluded = [dict(item, query=group["query"]) for group in page_groups for item in group.get("excluded_items", [])]
    result = {"id": value["id"], "pending": pending, "found_work_ids": sorted(found),
            "invalid_work_count": len(invalid), "invalid_works": invalid,
            "incomplete_response_count": len(incomplete), "incomplete_responses": incomplete,
            "excluded_item_count": len(excluded), "excluded_items": excluded,
            "warnings": find_capture_interval_warnings(pages),
            "completion_guidance": SEARCH_COMPLETION_GUIDANCE}
    if "row_dispositions" in value:
        result.update(row_disposition_count=len(value["row_dispositions"]), row_dispositions=value["row_dispositions"])
    if any("listed_ids" in page for page in pages):
        missing = [dict(item, query=queries[item["group_id"]]) for item in pending
                   if item["code"] == "search_id_list_entry_missing"]
        result.update(missing_identifier_count=len(missing), missing_identifiers=missing)
    if invalid:
        from .source_import_diagnostics import describe_row_dispositions
        by_source = {}
        for item in invalid:
            sid = item.get("source_id")
            key = sid if isinstance(sid, str) and sid else None
            by_source.setdefault(key, []).append(item)
        row_guidance = []
        for sid in sorted(by_source, key=lambda key: (key is None, key or "")):
            entry = describe_row_dispositions(by_source[sid], source_id=sid)
            if entry is not None:
                row_guidance.append(entry)
        if row_guidance:
            result["row_disposition_guidance"] = row_guidance
    return result


ROW_DISPOSITION_MESSAGE = (
    'A row disposition of this search is not valid. Give row_dispositions as a list of {source_id, index, reason}. '
    'source_id names a registry response of this search, index is the zero-based position of a row that the '
    'response returned and that the harness could not import, and reason is a nonempty text. A row that the '
    'harness imported, a row that a recorded import rule leaves out, and a second entry for one row take no '
    'disposition. To account for a row of a search that is already stored, record a new search with completes.')
ROW_DISPOSITION_PIN_MESSAGE = (
    'A stored row disposition does not match its search. It names no response of the search, or the row at its '
    'index in the saved response does not have the stored row_digest. Inspect the stored search record and the '
    'saved response that details.entry names.')


def build_row_dispositions(records, artifacts, entries, responses, captures):
    """Validate author statements at admission and read their evidence from saved responses."""
    from .search_pages import read_search_rows
    if not isinstance(entries, list):
        raise ResearchError("invalid_search", ROW_DISPOSITION_MESSAGE, {"entry": entries})
    captured = {capture["source"]["id"]: capture for capture in captures}
    rows, seen, result = {}, set(), []
    for entry in entries:
        try:
            fields(entry, ("source_id", "index", "reason"), code="invalid_search")
            text(entry["source_id"], "Response source", code="invalid_search")
            text(entry["reason"], "Row disposition reason", code="invalid_search")
            if type(entry["index"]) is not int or entry["index"] < 0:
                raise ResearchError("invalid_search", ROW_DISPOSITION_MESSAGE)
            key = (entry["source_id"], entry["index"])
            capture = captured.get(entry["source_id"])
            if capture is None or key in seen:
                raise ResearchError("invalid_search", ROW_DISPOSITION_MESSAGE)
            page = capture["page"]
            if (page is None or entry["index"] in page["imported_indices"]
                    or not any(item.get("index") == entry["index"] for item in page["pending"])):
                raise ResearchError("invalid_search", ROW_DISPOSITION_MESSAGE)
            if entry["source_id"] not in rows:
                response = next(row for row in responses if row["source_id"] == entry["source_id"])
                rows[entry["source_id"]] = read_search_rows(records, artifacts, capture["source"], response)
            if entry["index"] >= len(rows[entry["source_id"]]):
                raise ResearchError("invalid_search", ROW_DISPOSITION_MESSAGE)
            result.append(dict(rows[entry["source_id"]][entry["index"]], reason=entry["reason"]))
            seen.add(key)
        except ResearchError as error:
            raise ResearchError("invalid_search", ROW_DISPOSITION_MESSAGE, {"entry": entry}) from error
    for capture in captures:
        page = capture["page"]
        capture["row_dispositions"] = [row for row in result if row["source_id"] == capture["source"]["id"]]
        if page is not None:
            page["pending"] = [item for item in page["pending"]
                               if (item["source_id"], item.get("index")) not in seen]
    return result


def check_search_row_dispositions(records, artifacts):
    """Authenticate saved row pins without changing stored records or their digests."""
    from .search_pages import read_search_rows
    checked = []
    for search in records.get("literature_search", {}).values():
        rows = {}
        for entry in search.get("row_dispositions", []):
            response = next((row for row in search["responses"] if row["source_id"] == entry["source_id"]), None)
            source = records.get("source", {}).get(entry["source_id"])
            if response is not None and source is not None:
                if source["id"] not in rows:
                    rows[source["id"]] = read_search_rows(records, artifacts, source, response)
                if (type(entry["index"]) is int and 0 <= entry["index"] < len(rows[source["id"]])
                        and rows[source["id"]][entry["index"]]["row_digest"] == entry["row_digest"]):
                    continue
            raise ResearchError("invalid_search", ROW_DISPOSITION_PIN_MESSAGE, {"search_id": search["id"], "entry": entry})
        if search.get("row_dispositions"):
            checked.append(search["id"])
    return sorted(checked)


SEARCH_COMPLETION_PAYLOAD_MESSAGE = (
    'completes is not valid. Give a list of {search_id, closed_gaps: [{text, how}]}. Each search_id names a '
    'different stored search other than this one. Each closed_gaps entry has a nonempty text, stated once, and a '
    'nonempty how. Correct the payload, or record the search without completes.')
SEARCH_COMPLETION_FORMULATION_MESSAGE = (
    'This search and the search that it completes differ in profile or in question. Record the completing search '
    'with the same profile and the same question, or record it without completes.')
SEARCH_COMPLETION_TIME_MESSAGE = (
    'captured_at of this search is earlier than captured_at of the search that it completes. Give a capture time '
    'that is not earlier, or record the search without completes.')
SEARCH_COMPLETION_QUERIES_MESSAGE = (
    'The query in details.query of the completed search is missing from this search, or the captures of this '
    'search ask it as another request: another provider, another address or other matching parameters. Capture '
    'that query again as the same request, or record the search without completes.')
SEARCH_COMPLETION_CLEAN_MESSAGE = (
    'This search cannot complete another search as it is. It has an integrity error, a nonempty gaps list or a '
    'query without a stated coverage, or its coverage of the query in details.query is weaker than that of the '
    'completed search, in the order complete, top_k, bounded_unordered. Record a search without integrity errors '
    'and with empty gaps that covers each earlier query at least as far, or record this search without completes.')
SEARCH_COMPLETION_PAGES_MESSAGE = (
    'The pages that the completed search captured for the query in details.query form no verified whole or '
    'leading part, so this search must cover that query with the kind complete or top_k. Capture a complete '
    'enumeration or a verified leading part of the query, or record the search without completes.')
SEARCH_COMPLETION_ROWS_MESSAGE = (
    'A row that the completed search returned for the query in details.query is not accounted for. details names '
    'it by row_id, or by row_digest, source_id and index when the row has no identifier. Account for it in one of '
    'four ways. Import it. Leave it out under a recorded import rule. Give a row disposition to a row of the same '
    'provider and the same captured request: for a row with a provider identifier, the row with that identifier, '
    'and for a row without one, a row with the same row digest. Or cover the query with the kind complete. The identifier of '
    'an earlier row must then be absent from the responses of this search for the query; where the search holds '
    'row dispositions for the query, from its responses of the earlier captured request. An earlier row without '
    'an identifier is accepted under a complete coverage without a check of absence. '
    'A disposition of another row does not account for this row. Otherwise record the search without completes.')
SEARCH_COMPLETION_WORKS_MESSAGE = (
    'The work in details.work_id, which the completed search found, is not among found_work_ids of this search. '
    'Capture and import that work in this search, or record the search without completes.')
SEARCH_COMPLETION_JUDGMENTS_MESSAGE = (
    'The completed search judged the work in details.work_id relevant, contradictory, potentially_relevant or '
    'unresolved, and this search judges it otherwise without an entry under resolved. Add {work_id, reason} to '
    'resolved, or record the search without completes.')
SEARCH_COMPLETION_GAPS_MESSAGE = (
    'closed_gaps has no entry for the gap of the completed search in details.text. Add {text, how} with that exact '
    'text and with how this search closes the gap, or record the search without completes.')
SEARCH_COMPLETION_DIGEST_MESSAGE = (
    'The stored completes of a search is not a list, names a search that the store does not hold, or holds a '
    'search_digest that differs from the digest of that search. Inspect the record that '
    'details.completing_search_id names and, where details.search_id names a stored search, that record.')


def refuse_search_completion(condition, message, search_id, **details):
    raise ResearchError("search_completion_invalid", message,
                        dict(search_id=search_id, condition=condition, **details))


def validate_search_completion_payload(records, value):
    entries = value["completes"]
    seen = set()
    if not isinstance(entries, list):
        refuse_search_completion("payload", SEARCH_COMPLETION_PAYLOAD_MESSAGE, None)
    for entry in entries:
        identifier = entry.get("search_id") if isinstance(entry, dict) else None
        try:
            fields(entry, ("search_id", "closed_gaps"))
            text(identifier, "Completed search")
            if identifier == value["id"] or identifier in seen or identifier not in records.get("literature_search", {}):
                raise ResearchError("invalid_search", "Use a distinct stored earlier search")
            seen.add(identifier)
            if not isinstance(entry["closed_gaps"], list):
                raise ResearchError("invalid_search", "Give an array of gap statements")
            texts = set()
            for gap in entry["closed_gaps"]:
                fields(gap, ("text", "how"))
                text(gap["text"], "Earlier gap")
                text(gap["how"], "How the author closed the gap")
                if gap["text"] in texts:
                    raise ResearchError("invalid_search", "State each closed gap once")
                texts.add(gap["text"])
        except ResearchError:
            refuse_search_completion("payload", SEARCH_COMPLETION_PAYLOAD_MESSAGE, identifier)


def read_search_capture_facts(records, artifacts, search):
    """Read each immutable search's completion evidence once per evaluation."""
    evaluation = Evaluation.of(records, artifacts)
    return evaluation.once(("search_completion_capture_facts", digest(search)),
                           lambda: _read_search_capture_facts(records, evaluation, search))


def _read_search_capture_facts(records, artifacts, search):
    """Read the identities and raw rows needed only when a search completes another."""
    from .search_pages import compute_query_identity, read_search_rows
    facts = {}
    for response in search["responses"]:
        source = records["source"][response["source_id"]]
        query = response["query"]
        identity = compute_query_identity(source)
        if identity is None:
            identity = dict(provider=source["provider"], address=urlunsplit(urlsplit(source["url"])._replace(query="")), query=query)
        fact = facts.setdefault(query, dict(identities=set(), rows=[], pages=[]))
        fact["identities"].add(digest(identity))
        fact["rows"].extend(dict(row, query_identity=digest(identity))
                            for row in read_search_rows(records, artifacts, source, response))
        if source["provider"] in {"openalex", "crossref", "arxiv"}:
            fact["pages"].append(native_page(source, artifacts.read(source["response"]), query, search["scope"],
                                           parse_version=search.get("native_parse_version", 1)))
    return facts


def normalize_search_row_id(identifier):
    from .identities import normalize_identifier
    if identifier is None:
        return None
    try:
        return normalize_identifier(identifier)
    except ResearchError:
        if identifier.startswith("https://"):
            try:
                return normalize_identifier("url:" + identifier)
            except ResearchError:
                pass
        return identifier


def build_search_completions(records, artifacts, search):
    """Check R38 in order and compute immutable pins and missing-row notices."""
    from .openness_minimum import check_search_coverage
    from .search_pages import check_search_page_prefix

    result = []
    later_facts = None
    later_coverage = {row["query"]: row["kind"] for row in search["coverage"]}
    strength = {"complete": 3, "top_k": 2, "bounded_unordered": 1, "unspecified": 0}
    imported = {normalize_search_row_id(alias) for work_id in search["found_work_ids"]
                for alias in [work_id] + records["work"][work_id].get("aliases", [])}
    judged = {row["work_id"]: row["disposition"] for row in search["dispositions"]}
    resolved = {row["work_id"] for row in search.get("resolved", []) if row.get("reason", "").strip()}
    for entry in search["completes"]:
        earlier = records["literature_search"][entry["search_id"]]
        def require(condition, name, message, **details):
            if not condition:
                refuse_search_completion(name, message, earlier["id"], **details)
        require(earlier["profile"] == search["profile"] and earlier.get("question") == search.get("question"),
                "formulation", SEARCH_COMPLETION_FORMULATION_MESSAGE)
        require(timestamp(search["captured_at"]) >= timestamp(earlier["captured_at"]),
                "time", SEARCH_COMPLETION_TIME_MESSAGE)
        if later_facts is None:
            later_facts = read_search_capture_facts(records, artifacts, search)
        earlier_facts = read_search_capture_facts(records, artifacts, earlier)
        for query in earlier["queries"]:
            require(query in later_facts and earlier_facts[query]["identities"] == later_facts[query]["identities"],
                    "queries", SEARCH_COMPLETION_QUERIES_MESSAGE, query=query)
        require(check_search_coverage(search), "clean", SEARCH_COMPLETION_CLEAN_MESSAGE)
        for coverage in find_search_coverage(earlier, records, artifacts):
            query = coverage["query"]
            require(strength[later_coverage[query]] >= strength[coverage["kind"]],
                    "clean", SEARCH_COMPLETION_CLEAN_MESSAGE, query=query)
        for query in earlier["queries"]:
            require(check_search_page_prefix(earlier_facts[query]["pages"]) or later_coverage[query] in {"complete", "top_k"},
                    "pages", SEARCH_COMPLETION_PAGES_MESSAGE, query=query)
        not_returned = []
        for query in earlier["queries"]:
            facts = later_facts[query]
            returned = {normalize_search_row_id(row["row_id"]) for row in facts["rows"]}
            disposed_places = {(row["source_id"], row["index"]) for row in search.get("row_dispositions", [])}
            disposed = [row for row in facts["rows"] if (row["source_id"], row["index"]) in disposed_places]
            excluded = {normalize_search_row_id(item["id"]) for page in facts["pages"]
                        for item in page.get("excluded_items", [])}
            for row in earlier_facts[query]["rows"]:
                identity = normalize_search_row_id(row["row_id"])
                if identity is not None and (identity in imported or identity in excluded):
                    continue
                if any(row["query_identity"] == later["query_identity"] and row["provider"] == later["provider"] and (
                        row["row_id"] is not None and row["row_id"] == later["row_id"]
                        or row["row_id"] is None and later["row_id"] is None
                        and row["row_digest"] == later["row_digest"]) for later in disposed):
                    continue
                details = dict(query=query, row_id=row["row_id"])
                if identity is None:
                    details.update(row_digest=row["row_digest"], source_id=row["source_id"], index=row["index"])
                # Searches without row dispositions retain the released query-level absence rule.
                matching_returned = ({normalize_search_row_id(later["row_id"]) for later in facts["rows"]
                                      if later["query_identity"] == row["query_identity"]} if disposed else returned)
                require(later_coverage[query] == "complete" and (identity is None or identity not in matching_returned),
                        "rows", SEARCH_COMPLETION_ROWS_MESSAGE, **details)
                item = dict(query=query, row_id=row["row_id"])
                if item not in not_returned:
                    not_returned.append(item)
        for work_id in earlier["found_work_ids"]:
            require(work_id in search["found_work_ids"], "works", SEARCH_COMPLETION_WORKS_MESSAGE, work_id=work_id)
        for judgment in earlier["dispositions"]:
            work_id = judgment["work_id"]
            require(judgment["disposition"] not in {"relevant", "contradictory", "potentially_relevant", "unresolved"}
                    or judgment["disposition"] == judged.get(work_id) or work_id in resolved,
                    "judgments", SEARCH_COMPLETION_JUDGMENTS_MESSAGE, work_id=work_id)
        closed = {gap["text"] for gap in entry["closed_gaps"]}
        for gap in earlier["gaps"]:
            require(gap in closed, "gaps", SEARCH_COMPLETION_GAPS_MESSAGE, text=gap)
        result.append(dict(search_id=earlier["id"], search_digest=digest(earlier),
                           not_returned=not_returned, closed_gaps=entry["closed_gaps"]))
    return result


def check_search_completion_pins(records):
    """Authenticate every completion edge without reinterpreting stored searches."""
    searches = records.get("literature_search", {})
    checked = []
    for search in searches.values():
        entries = search.get("completes", [])
        if not isinstance(entries, list):
            refuse_search_completion("search_digest", SEARCH_COMPLETION_DIGEST_MESSAGE, None,
                                    completing_search_id=search["id"])
        for entry in entries:
            identifier = entry.get("search_id") if isinstance(entry, dict) else None
            earlier = searches.get(identifier) if isinstance(identifier, str) else None
            if earlier is None or digest(earlier) != entry.get("search_digest"):
                refuse_search_completion("search_digest", SEARCH_COMPLETION_DIGEST_MESSAGE, identifier,
                                        completing_search_id=search["id"])
        if entries:
            checked.append(search["id"])
    return sorted(checked)


def record_search(store, payload, *, expected_revision, request_id):
    def prepare(records, value):
        fields(value, ("id", "profile", "purpose", "queries", "responses", "captured_at", "found_work_ids", "verdict",
                       "cited_work_ids", "impact", "gaps", "dispositions"),
               ("resolved", "scope", "question", "binding", "depth", "hits_per_query", "completes", "row_dispositions"), code="invalid_search")
        if "completes" in value:
            validate_search_completion_payload(records, value)
        profile_name(value["profile"])
        current_scope = records.get("literature_scope", {}).get(value["profile"])
        provisional = current_scope is None
        if "question" in value:
            text(value["question"], "Search question", code="invalid_search")
        if provisional and "question" not in value:
            raise ResearchError("roots_missing", "Define the literature scope or record a provisional search question")
        if "scope" not in value:
            value = dict(value, scope=value.get("question"))
        binding = validate_search_binding(records, value, current_scope)
        if value["purpose"] not in SEARCH_PURPOSES + DEVELOPMENT_PURPOSES or value["verdict"] not in NOVELTY_VERDICTS:
            raise ResearchError("invalid_search", "Use the five search purposes, the four development purposes, and the existing novelty verdict vocabulary")
        strings(value["queries"], "Queries", nonempty=True, code="invalid_search")
        strings(value["found_work_ids"], "Found works", code="invalid_search")
        strings(value["cited_work_ids"], "Cited works", code="invalid_search")
        strings(value["gaps"], "Remaining gaps", code="invalid_search")
        text(value["scope"], "Search scope", code="invalid_search")
        text(value["impact"], "Search impact", code="invalid_search")
        date = timestamp(value["captured_at"])
        if not isinstance(value["responses"], list) or not value["responses"]:
            raise ResearchError("invalid_search", "An empty user list without original captured responses is not a search")
        found, pending, pages, captures, by_query = set(), [], [], [], {}
        evaluation = Evaluation(records, store.build_artifact_store())
        from .depth import find_current_depth_plan, resolve_depth_values
        from .lineage import LINEAGE
        from .sampling import SAMPLED
        raw_depth = value.get("depth")
        overrides = raw_depth
        if "hits_per_query" in value:
            if overrides is not None and not isinstance(overrides, dict):
                raise ResearchError("invalid_input", "Depth overrides must map supported amounts to positive integers")
            overrides = dict(overrides or {}, hits_per_query=value["hits_per_query"])
        effective = resolve_depth_values(records, overrides, keys=("hits_per_query",), profile=value["profile"])
        amount = effective["hits_per_query"]
        if "hits_per_query" in value:
            limit_source = "payload"
        elif isinstance(raw_depth, dict) and "hits_per_query" in raw_depth:
            limit_source = "payload.depth"
        else:
            current_plan = find_current_depth_plan(records, profile=value["profile"])
            if current_plan is not None and "hits_per_query" in (current_plan.get("values") or {}):
                limit_source = "depth_plan"
            else:
                limit_source = "default"
        policy = preparation_policy(records)
        bounded = policy in (LINEAGE, SAMPLED)
        for response in value["responses"]:
            source, identifiers, gaps, page = _search_response(records, evaluation, response, value["scope"],
                                                             parse_version=NATIVE_PARSE_VERSION)
            if timestamp(source["captured_at"]) > date:
                raise ResearchError("invalid_search", "A search cannot precede its captured responses")
            found.update(identifiers)
            by_query.setdefault(response["query"], set()).update(identifiers)
            pending.extend(gaps)
            captures.append(build_search_capture(evaluation, response, source, identifiers, page))
            if page is not None:
                pages.append(page)
        if bounded:
            for query, hits in sorted(by_query.items()):
                if len(hits) > amount:
                    message = (f"Query {query} has {len(hits)} distinct found works. "
                               f"Its hits_per_query limit is {amount}, from {limit_source}, "
                               f"under preparation policy {policy}. Set hits_per_query to at least "
                               f"{len(hits)}, or bind responses with fewer results.")
                    raise ResearchError("invalid_search", message,
                                        {"query": query, "found": len(hits), "limit": amount,
                                         "limit_source": limit_source, "policy": policy})
        if "row_dispositions" in value:
            value = dict(value, row_dispositions=build_row_dispositions(
                records, evaluation, value["row_dispositions"], value["responses"], captures))
        page_groups, enumeration_pending = enumerate_pages(pages)
        pending.extend(enumeration_pending)
        if found != set(value["found_work_ids"]) or set(by_query) != set(value["queries"]):
            raise ResearchError("invalid_search", "Search results and queries must account for every saved response")
        if not set(value["cited_work_ids"]) <= found or value["verdict"] == "replicate-extend" and not value["cited_work_ids"]:
            raise ResearchError("invalid_search", "A replicate-extend verdict must cite acquired work from the search")
        judged, resolved = validate_search_dispositions(value)
        coverage = build_search_coverage(value["queries"], amount, captures, page_groups, pending)
        base = dict(value, hits_per_query=amount, coverage=coverage, pending=pending, page_groups=page_groups,
                    integrity_errors=find_search_integrity_errors({"pending": pending}))
        if pages:
            base["native_parse_version"] = NATIVE_PARSE_VERSION
        if "completes" in value:
            base["completes"] = build_search_completions(records, evaluation, base)
        check_carried_search_findings(dict(records, search_selection={}) if provisional else records, value, judged, resolved)
        result = build_search_receipt(value, found, pending, page_groups, pages)
        if provisional:
            record = dict(base, scope_digest=None, provisional=True)
            return [immutable_record(records, "literature_search", value["id"], record)], result
        judged_evaluation = Evaluation.of(_build_judged_records(records, value), evaluation)
        record = dict(base, scope_digest=digest(current_scope),
                      evidence_digest=_search_evidence_digest(judged_evaluation, current_scope, found,
                                                              value["cited_work_ids"]),
                      frontier_digest=frontier_digest(judged_evaluation, value["profile"]))
        changes = [immutable_record(records, "literature_search", value["id"], record)]
        if binding is not None:
            changes.append(immutable_record(records, "search_binding", value["id"], dict(binding, revision=expected_revision + 1)))
        changes.append(("search_selection", value["profile"] + ":" + value["purpose"], {"search_id": value["id"]}))
        for version in value["cited_work_ids"]:
            identifier = format_search_requirement_id(value["id"], version)
            requirement = {"id": identifier, "profile": value["profile"], "version_id": version, "purpose": "novelty",
                           "reason": "Source cited in search judgment " + value["id"] + ": " + value["impact"], "critical": True}
            if current_scope.get("historical_cutoff") and value["purpose"] != "recent":
                requirement["historical_cutoff"] = current_scope["historical_cutoff"]
            changes.append(immutable_record(records, "fulltext_requirement", identifier, requirement))
        return changes, result

    return prepared_mutation(store, "literature.search", payload, prepare, expected_revision=expected_revision, request_id=request_id)


def collect_version_dates(work):
    """Return arXiv text-version dates without flagged chronology assertions."""
    if not work["id"].startswith("arxiv:"):
        return []
    return [assertion["values"]["updated"] for assertion in work["date_assertions"]
            if assertion["values"].get("updated")
            and not any(item.get("code") == "nonmonotone_version_dates"
                        for item in assertion["values"].get("diagnostics", []))]


def _historical_status(work, cutoff):
    if cutoff is None:
        return "not_requested"
    cutoff = iso_date(cutoff)
    # arXiv explicitly distinguishes original submission from this capture's
    # update date. A first submission inside the cohort does not date later text.
    updates = collect_version_dates(work)
    if updates:
        return "known_before" if all(timestamp(d).date() <= cutoff for d in updates) else "later_capture"
    # Registry publication dates date an event, not the captured article's text.
    # Without an explicit exact content version, preserve the temporal question.
    return "unknown"


def _work_sources(work, records):
    assets = [records["visual_asset"][a] for a in work.get("visual_asset_ids", [])]
    return sorted(set(work["source_ids"]) | {c["source_id"] for c in work["fulltexts"] if c["source_id"]}
                  | {s for a in assets for s in a["source_ids"]})


def _work_paths(work, records, artifacts):
    references = [a["artifact"] for a in work["abstracts"]]
    references.extend(a for c in work["fulltexts"] for a in (c["original"], c["text"]) if a is not None)
    references.extend(records["source"][s]["response"] for s in _work_sources(work, records) if records["source"][s]["response"] is not None)
    for reference in references:
        artifacts.read(reference)
    return sorted({a["path"] for a in references})


def foundation_report(store, profile):
    """Return mechanical readiness, exact dependencies, inventory and next work.

Reports are read-only and do not create exports. The digest excludes revision,
unrelated notes and unselected corpus/works. It includes relevant work/version/
identity/source assertions, active bundles, used readings, selected collections,
reference resolutions, consequential requirements and purpose-specific searches.
"""
    profile_name(profile)
    records = store.snapshot()["records"]
    return foundation_state(records, Evaluation(records, store.build_artifact_store()), profile)


def foundation_state(records, artifacts, profile):
    """The same foundation assessment on a caller-owned consistent snapshot."""
    profile_name(profile)
    evaluation = Evaluation.of(records, artifacts)
    return evaluation.once(("foundation", profile), lambda: _foundation_state(evaluation, profile))


def _foundation_state(evaluation, profile):
    records, artifacts = evaluation.records, evaluation
    scope = records.get("literature_scope", {}).get(profile, {})
    graph = _graph(evaluation, profile)
    obligations = list(graph["obligations"])
    from .lineage import LINEAGE, loop_obligations
    from .sampling import SAMPLED
    policy = preparation_policy(records)
    bounded = policy in (LINEAGE, SAMPLED)
    notices = []
    target = scope.get("target")
    if profile == "verification" and scope:
        try:
            validate_target(records, target, scope["roots"])
            if target["source_id"] is None:
                obligations.append(obligation("target_source_pin_missing", "Acquire and pin the exact original target body before completing verification.", version_id=target["id"]))
            else:
                captured_source(records, artifacts, target["source_id"])
        except ResearchError as error:
            obligations.append(obligation("target_source_pin_invalid", "Repair the original-document target pin.", reason=error.code))
        configured = records.get("configuration", {}).get("research", {})
        if configured.get("profile") == "verification" and configured.get("target") != target:
            obligations.append(obligation("target_mismatch", "Reconcile literature with the configured exact verification target."))
    requirements, tiers, reasons = {}, {}, {}
    for node in graph["nodes"]:
        for version in node["version_ids"]:
            tiers[version] = node["tier"]
            requirements[version] = "fulltext" if node["tier"] <= 2 else "abstract"
            reasons.setdefault(version, []).append("tier_" + str(node["tier"]))
    critical = {target["id"]} if target else set()
    full_requirements = {k: r for k, r in find_active_requirements(records).items() if r["profile"] == profile}
    # The digests hold every record of a required version (graph.find_bound_requirements).
    bound_requirements = find_bound_requirements(records, profile, graph)
    for requirement in full_requirements.values():
        version = requirement["version_id"]
        requirements[version] = "fulltext"
        critical.add(version)
        reasons.setdefault(version, []).append(requirement["purpose"])
    cohort_state = cohort_report(records, artifacts, scope.get("collection_ids", []), target=target)
    collections, cohort, historical = cohort_state["collections"], cohort_state["inventory"], set(requirements)
    obligations.extend(cohort_state["obligations"])
    notices.extend(cohort_state["notices"])
    for item in cohort:
        if bounded:
            historical.add(item["version_id"])
            continue
        requirements.setdefault(item["version_id"], "abstract")
        reasons.setdefault(item["version_id"], []).append("cohort")
        historical.add(item["version_id"])
    from .rounds import active_round, fresh_searches, has_round_exemplar, latest_admission, literature_obligations
    latest = latest_admission(records) if profile == "research" else None
    active = active_round(records) if latest is not None else None
    searches = {k: s for k, s in records.get("literature_search", {}).items()
                if s["profile"] == profile and not s.get("provisional")}
    selections = records.get("search_selection", {})
    selected_searches = {purpose: selections.get(profile + ":" + purpose, {}).get("search_id") for purpose in SEARCH_PURPOSES}
    # The current round's consequence searches are judgments beside the five purposes. A selection the
    # round opened with is what the round refreshes, and before any round there are no consequence judgments.
    if latest is not None:
        selected_searches.update(fresh_searches(records, latest))
    if active is not None:
        obligations.extend(literature_obligations(fresh_searches(records, active), has_round_exemplar(records, active)))
    for purpose in selected_searches:
        matches = [s for s in searches.values() if s["id"] == selected_searches[purpose] and s["purpose"] == purpose]
        current = [s for s in matches if s["scope_digest"] == digest(scope)]
        # Under sampled-v1 the searches are targeted, so a purpose with no recorded search owes
        # nothing; a search that was recorded still owes the current scope.
        if not current and (matches or policy != SAMPLED):
            obligations.append(obligation("search_scope_stale" if matches else "search_purpose_missing",
                "Record this purpose's saved search responses against the current literature scope.", purpose=purpose))
        for search in current:
            for response in search["responses"]:
                _search_response(records, artifacts, response, search["scope"],
                                 parse_version=search.get("native_parse_version", 1))
            pending = search["pending"]
            if profile == "research" and "integrity_errors" in search:
                pending = find_search_integrity_errors(search)
            if pending:
                obligations.append(obligation("search_pending", "Complete the captured search enumeration or parser obligations.",
                                              purpose=purpose, search_id=search["id"], pending=pending))
            if "dispositions" not in search:
                obligations.append(obligation("search_dispositions_missing", "Re-record this search with a disposition for every found work.",
                                              purpose=purpose, search_id=search["id"]))
            if search["evidence_digest"] != _search_evidence_digest(evaluation, scope, search["found_work_ids"], search["cited_work_ids"]):
                (notices if bounded else obligations).append(
                    obligation("search_evidence_stale", "Reassess this search judgment after relevant source, identity or version changes.",
                               purpose=purpose, search_id=search["id"]))
            if search.get("frontier_digest") != frontier_digest(evaluation, profile):
                (notices if bounded else obligations).append(
                    obligation("search_frontier_stale", "Assess the works that entered the citation frontier since this judgment.",
                               purpose=purpose, search_id=search["id"]))
    relevant = set(requirements) | {v for s in searches.values() for v in s["found_work_ids"]}
    inventory, used_readings, bundles, availability = [], dict(cohort_state["readings"]), {}, []
    reference_sample = screening.reference_sample(records, profile)
    reference_round = screening.lowest_excluded_round(screening.screenings(records, None))
    for version in sorted(relevant):
        work = records.get("work", {}).get(version)
        if work is None:
            obligations.append(obligation("work_missing", "Acquire the exact required work.", version_id=version))
            continue
        paths = _work_paths(work, records, artifacts)
        if version.startswith("arxiv:") and work["version"] is None:
            accepted, partial = [], []
        else:
            accepted, partial = current_readings(records, artifacts, version, target=target)
        bundle = selected_bundle(records, version, target)
        if bundle is not None:
            bundles[version] = bundle
            for unit in bundle["units"]:
                if unit["link"]:
                    evaluation.link(unit["link"])
        coverage = fulltext_coverage(records, artifacts, version, target=target) if depth_is_exact_fulltext(requirements, work) else None
        if coverage is not None:
            full = next(iter(coverage["readings"].values()), None) if coverage["complete"] else None
        else:
            full = next((r for r in accepted if r["depth"] == "fulltext"), None)
        abstract = next((r for r in accepted if r["assessment"]["includes_abstract"]), None)
        depth = requirements.get(version)
        qualified = [a for a in records.get("availability", {}).values() if a["profile"] == profile
                     and a["version_id"] == version and a["depth"] == depth]
        available = (any(c["availability"] == "available" for c in work["fulltexts"]) if depth == "fulltext" else
                     any(a["completeness"] == "complete" for a in work["abstracts"]))
        if available:
            qualified = []
        if depth == "abstract":
            qualified = [q for q in qualified if not any(registry_abstract_present(records, records["source"][s]) for s in q["source_ids"])]
        for item in qualified:
            for source_id in item["source_ids"]:
                artifacts.read(records["source"][source_id]["response"])
            availability.append(dict(item, qualification="noncritical_only", reading_complete=False))
        if depth == "fulltext" and full is None:
            if version in critical and qualified:
                obligations.append(obligation("critical_source_unavailable", "The critical dependency still needs exact full text; availability qualification is insufficient.", version_id=version, paths=paths))
            if not qualified or version in critical:
                for missing in coverage["missing"] if coverage else [{"paths": paths, "source_id": None, "bundle_id": None, "pending": []}]:
                    obligations.append(obligation("fulltext_reading_missing", "Acquire/import and inspect every required unit of this exact source bundle.",
                        version_id=version, paths=missing["paths"] or paths, source_id=missing["source_id"]))
                    if missing["bundle_id"] is None:
                        obligations.append(obligation("source_bundle_missing", "Import the boundaries and required units for this distinct original body.",
                            version_id=version, source_id=missing["source_id"], paths=missing["paths"] or paths))
                    obligations.extend(missing["pending"])
                if bundle is None:
                    obligations.append(obligation("source_bundle_missing", "Import the exact article boundaries and required source units.", version_id=version, paths=paths))
                else:
                    obligations.extend(required_unit_obligations(records, artifacts, bundle))
                for reading in partial:
                    obligations.extend(reading["assessment"]["pending"])
        if depth == "abstract" and "cohort" not in reasons.get(version, []) and not bounded:
            obligations.extend(screening.reference_obligations(records, profile, version, work, abstract, accepted, qualified,
                                                               reference_sample, reference_round, paths))
        cutoff = scope.get("historical_cutoff") if version in historical else None
        cutoffs = [r["historical_cutoff"] for r in full_requirements.values() if r["version_id"] == version and r.get("historical_cutoff")]
        if cutoffs:
            cutoff = min(cutoffs + ([cutoff] if cutoff else []))
        temporal = _historical_status(work, cutoff)
        if cutoff and temporal != "known_before":
            obligations.append(obligation("historical_version_unresolved", "Acquire the version that existed by the historical cutoff; current text is not proof of earlier content.",
                                          version_id=version, cutoff=cutoff, status=temporal))
        for reading in (full if depth == "fulltext" else abstract, abstract if "cohort" in reasons.get(version, []) else None):
            if reading:
                used_readings[reading["id"]] = reading
        if coverage:
            used_readings.update(coverage["readings"])
        inventory.append({"version_id": version, "work_id": work["work_id"], "title": work["title"], "tier": tiers.get(version),
                          "required_depth": depth, "reasons": sorted(set(reasons.get(version, []))), "source_paths": paths,
                          "date_assertions": work["date_assertions"], "historical_status": temporal,
                          "fulltext_read": full is not None, "abstract_read": abstract is not None,
                          "body_coverage": coverage,
                          "bundle_id": bundle["id"] if bundle else None, "required_units": bundle["units"] if bundle else [],
                          "visual_assets": [records["visual_asset"][a] for a in work.get("visual_asset_ids", [])],
                          "retrievals": [{"source_id": c["source_id"], "availability": c["availability"],
                                          "extraction_status": c["extraction_status"], "url": c["url"],
                                          "next_eligible_at": records.get("source", {}).get(c["source_id"], {}).get("next_eligible_at")}
                                         for c in work["fulltexts"]]})
    # An exhausted development budget is the round gate's obligation, never a foundation or readiness one.
    obligations.extend(o for o in resources.obligations(records, profile) if o["purpose"] != "development")
    if policy == LINEAGE:
        obligations.extend(loop_obligations(records, profile))
    # Deduplicate repeated unit obligations while retaining each occurrence and
    # each independent cohort/version obligation.
    obligations = sorted({digest(o): o for o in obligations}.values(), key=lambda o: (o["code"], o.get("version_id", ""), digest(o)))
    from .source_deferrals import is_source_access_obligation, assess_deferrals
    deferrals = assess_deferrals(records, evaluation, profile)
    active_deferrals = {d["version_id"] for d in deferrals if d["status"] == "active"}
    deferred_obligations = [o for o in obligations if o.get("version_id") in active_deferrals and is_source_access_obligation(o)]
    obligations = [o for o in obligations if o not in deferred_obligations]
    families = {records["work"][v]["work_id"] for v in relevant if v in records.get("work", {})}
    aliases = {k: a for k, a in records.get("alias", {}).items() if any(x["work_id"] in families for x in a["assertions"])
               or any(r["target"] == k for r in graph["references"])}
    source_ids = {s for v in relevant if v in records.get("work", {}) for s in _work_sources(records["work"][v], records)}
    source_ids.update(r["source_id"] for s in searches.values() for r in s["responses"])
    source_ids.update(s for a in availability for s in a["source_ids"])
    dependencies = {"scope": scope, "target": records.get("configuration", {}).get("research", {}).get("target") if profile == "verification" else None,
                    "works": {v: records["work"][v] for v in sorted(relevant) if v in records.get("work", {})}, "aliases": aliases,
                    "sources": {s: records["source"][s] for s in sorted(source_ids)}, "graph": graph, "bundles": bundles,
                    "readings": used_readings, "collections": collections, "cohort_digest": cohort_state["digest"], "requirements": bound_requirements,
                    "searches": searches, "availability": availability}
    dependencies["search_selection"] = selected_searches
    # Without deferral records the report keeps its earlier keys and digests,
    # so a readiness digest pinned before source deferral stays current.
    deferral_dependency = {"source_deferrals": deferrals} if deferrals else {}
    dependencies.update(deferral_dependency)
    dependencies["visual_assets"] = {k: a for k, a in records.get("visual_asset", {}).items() if a["version_id"] in relevant}
    dependencies["visual_asset_selection"] = {k: s for k, s in records.get("visual_asset_selection", {}).items()
                                                if s["asset_id"] in dependencies["visual_assets"]}
    population = [{"definition": records["collection"][c]["definition"],
                   "members": sorted(m["work_id"] for m in records.get("cohort_member", {}).values() if m["collection_id"] == c)}
                  for c in scope.get("collection_ids", []) if c in records.get("collection", {})]
    judgments = [{k: s.get(k) for k in ("id", "purpose", "verdict", "found_work_ids", "cited_work_ids", "dispositions", "gaps", "impact")}
                 for s in sorted((searches[i] for i in selected_searches.values() if i in searches), key=lambda s: s["purpose"])]
    counts = {"works": len(families), "versions": len(inventory), "cohort_families": len({x["work_id"] for x in cohort}),
              "reference_occurrences": len(graph["references"]), "obligations": len(obligations),
              "fulltext_read": sum(x["fulltext_read"] for x in inventory), "abstract_read": sum(x["abstract_read"] for x in inventory)}
    counts.update({"tier_" + str(t): sum(n["tier"] == t for n in graph["nodes"]) for t in (1, 2, 3)})
    return {"ready": not obligations, "digest": digest(dependencies), "obligations": obligations, "notices": notices, "counts": counts,
            **(dict(deferral_dependency, deferred_obligations=deferred_obligations) if deferrals else {}),
            "population_digest": digest(population), "frontier_digest": frontier_digest(evaluation, profile),
            "judgments_digest": digest(judgments),
            "requirements_digest": digest({"requirements": bound_requirements, **deferral_dependency}) if deferrals else digest(bound_requirements),
            "stable_digest": digest({"scope": scope, "requirements": sorted(bound_requirements),
                                     "closure": (records.get("loop_closure_selection", {}).get("current") or {}).get("id"),
                                     "sample": (records.get("cohort_sample_selection", {}).get("current") or {}).get("id"),
                                     **deferral_dependency}),
            "passed": {"graph": not graph["obligations"],
                       "cohort": bool(collections) and not any(o["code"] in ("collection_pending", "cohort_abstract_reading_missing", "sample_missing",
                                                                             "sample_stale", "sample_reading_missing", "placement_missing") for o in obligations),
                       "searches": not any(o["code"].startswith("search_") for o in obligations)},
            "invalid_references": [r for r in graph["references"] if r["status"] not in ("resolved", "nonpaper")],
            "inventory": inventory, "collections": collections, "cohort": cohort_state, "availability_qualified": availability,
            "searches": [searches[s] for s in selected_searches.values() if s in searches], "search_history": list(searches.values()),
            "next": next((o for o in obligations if o.get("paths")), obligations[0] if obligations else None),
            "limits": "Mechanical source and inspection validation does not establish comprehension, source entailment, scientific truth, or universal novelty."}


def depth_is_exact_fulltext(requirements, work):
    return requirements.get(work["id"]) == "fulltext" and not (work["id"].startswith("arxiv:") and work["version"] is None)


def export_foundation(store, profile):
    """Publish the two read-only exports, inventory and coverage, under intermediate/literature/exports/ of the
    workspace root. Return their paths from that root and the report digest. Never read them as authoritative
    state."""
    report = foundation_report(store, profile)
    inventory = ["# Literature inventory", "", "Profile: " + profile, "", "| Exact version | Tier | Required depth | Saved sources |", "| --- | --- | --- | --- |"]
    for item in report["inventory"]:
        inventory.append("| " + " | ".join((item["version_id"], str(item["tier"]), str(item["required_depth"]), ", ".join(item["source_paths"]))) + " |")
    coverage = ["# Literature coverage", "", "Ready: " + str(report["ready"]), "Digest: " + report["digest"], "", report["limits"], ""]
    coverage.extend("- " + item["code"] + ": " + item["explanation"] + " " + item.get("version_id", "") for item in report["obligations"])
    coverage.extend(["", "## Detailed coverage", "", "```json", json.dumps(report, indent=2, ensure_ascii=False), "```", ""])
    paths = {}
    from .output_views import LITERATURE_EXPORTS_FOLDER, find_workspace_root
    workspace = _Workspace(find_workspace_root(store.root))
    with workspace.directory(LITERATURE_EXPORTS_FOLDER, create=True) as directory:
        for kind, lines in (("inventory", inventory), ("coverage", coverage)):
            name = profile + "-" + kind + ".md"
            write_atomic(name, ("\n".join(lines) + "\n").encode("utf-8"), directory_fd=directory)
            paths[kind] = LITERATURE_EXPORTS_FOLDER + "/" + name
    return dict(paths, digest=report["digest"])
