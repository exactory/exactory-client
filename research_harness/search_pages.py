"""Enumerate saved native queries, including request pagination provenance.

Groups retain provider, endpoint, all non-pagination parameters, query and the
declared scientific scope. Offset/page queries start at zero; cursor queries
start with '*'. Exact duplicate receipts are harmless, but conflicting pages,
changed totals, duplicate results and missing chain segments remain pending.
Count equality proves only coverage of this captured query, never field novelty.
"""

from __future__ import annotations

import hashlib
import json
from urllib.parse import parse_qsl, urlsplit, urlunsplit
from xml.parsers import expat

from .errors import ResearchError
from .evidence import digest
from .providers import Arxiv, Crossref, OpenAlex
from .operations import timestamp


# The URL parameters whose value is a native registry's captured query. An OpenAlex
# filter such as cites:W123 is a query, so a citing-works capture binds it directly.
QUERY_PARAMETER_NAMES = {"arxiv": frozenset({"search_query"}),
                         "crossref": frozenset({"query", "query.bibliographic", "query.author"}),
                         "openalex": frozenset({"search", "filter"}),
                         # zbMATH's API names its query parameter search_string.
                         "web": frozenset({"q", "query", "search", "search_query", "search_string"})}
# The URL parameters that page through the results of one native request.
PAGINATION_PARAMETER_NAMES = {"arxiv": frozenset({"start", "max_results"}),
                              "crossref": frozenset({"offset", "rows", "cursor"}),
                              "openalex": frozenset({"page", "per_page", "cursor"})}
# The URL parameters that decide which works a native request matches, as the registries' API references define
# them: arXiv search_query and id_list (https://info.arxiv.org/help/api/user-manual.html); Crossref query, every
# field query query.<field>, and filter (https://api.crossref.org/swagger-docs); OpenAlex search with its variants
# search.exact and search.semantic, filter, and corpus (https://help.openalex.org/api/ and
# https://help.openalex.org/api/searching/). A dotted name belongs to the name before its first dot.
MATCHING_PARAMETER_NAMES = {"arxiv": frozenset({"search_query", "id_list"}),
                            "crossref": frozenset({"query", "filter"}),
                            "openalex": frozenset({"search", "filter", "corpus"})}
# The matching parameters whose value is a comma-separated list that the registry reads as a set: an OpenAlex filter,
# whose clauses are combined with AND (https://help.openalex.org/api/filtering/), a Crossref filter, whose
# name:value pairs are combined with AND, or with OR when they repeat a name
# (https://github.com/CrossRef/rest-api-doc/blob/master/README.md), and an arXiv id_list
# (https://info.arxiv.org/help/api/user-manual.html).
LIST_PARAMETER_NAMES = {"arxiv": frozenset({"id_list"}), "crossref": frozenset({"filter"}),
                        "openalex": frozenset({"filter"})}
# The list parameters whose items are filters, name:values, that the registry reads without regard to the letter case
# of the values and with the | alternatives of the values, after a leading ! that negates them all, as a set: an
# OpenAlex filter (https://help.openalex.org/api/filtering/). The name keeps its letter case, and so does the value of
# a filter whose name ends in .search, because OpenAlex reads the Boolean operators of a search only in uppercase
# (https://help.openalex.org/api/searching/).
CASELESS_FILTER_PARAMETER_NAMES = {"arxiv": frozenset(), "crossref": frozenset(), "openalex": frozenset({"filter"})}
ORDERING_PARAMETER_NAMES = {"arxiv": frozenset({"sortBy", "sortOrder"}),
                            "crossref": frozenset({"sort", "order"}), "openalex": frozenset({"sort"})}
CAPTURE_INTERVAL_SECONDS = 15 * 60
NATIVE_PARSE_VERSION = 2
ROW_EXCERPT_CHARACTERS = 20000


def find_captured_query_values(source):
    """id_list binds an arXiv enumeration only when no search expression filters it."""
    pairs = _parse_parameters(source)
    names = QUERY_PARAMETER_NAMES.get(source["provider"], {"q", "query", "search", "search_query"})
    if source["provider"] == "arxiv" and not any(key == "search_query" and value for key, value in pairs):
        names = names | {"id_list"}
    return [value for key, value in pairs if key in names]


def _parse_parameters(source):
    """The query parameters of a native capture's URL, with OpenAlex's per-page spelled per_page."""
    pairs = parse_qsl(urlsplit(source["url"]).query, keep_blank_values=True)
    if source["provider"] == "openalex":
        pairs = [("per_page" if k == "per-page" else k, v) for k, v in pairs]
    return pairs


def compute_query_identity(source):
    """The query a native registry capture asks: its provider, endpoint and the parameters that decide which works
    match. Captures that differ only in another parameter (ordering, field selection, sampling, facets and
    grouping, paging, a contact address or key, or a parameter the registry does not list) ask the same query, and
    so do captures whose URLs spell one query differently: the endpoint is its host and its path without a trailing
    slash, an empty parameter or list item is no parameter, the items of a list parameter form a set, and an OpenAlex
    filter is compared as OpenAlex reads it, without regard to the letter case of its values (except the value of a
    .search filter) and with its | alternatives as a set. None for a web or MCP capture, whose request the harness
    does not parse."""
    names = MATCHING_PARAMETER_NAMES.get(source["provider"])
    if names is None:
        return None
    list_names = LIST_PARAMETER_NAMES[source["provider"]]
    caseless_names = CASELESS_FILTER_PARAMETER_NAMES[source["provider"]]
    parameters = set()
    for key, value in _parse_parameters(source):
        if key.split(".", 1)[0] not in names:
            continue
        for item in (value.split(",") if key in list_names else [value]):
            if key in caseless_names:
                name, colon, value_text = item.partition(":")
                negation_prefix = "!" if value_text.startswith("!") else ""
                alternatives_text = value_text[len(negation_prefix):]
                if not name.endswith(".search"):
                    alternatives_text = alternatives_text.lower()
                alternatives = set(alternatives_text.split("|"))
                item = name + colon + negation_prefix + "|".join(sorted(alternatives))
            if item:
                parameters.add((key, item))
    url = urlsplit(source["url"])
    endpoint = urlunsplit((url.scheme, url.hostname, url.path.rstrip("/"), "", ""))
    return {"provider": source["provider"], "endpoint": endpoint, "parameters": sorted(parameters)}


def describe_page_size(provider):
    """Describe the supported size of one captured native provider page."""
    parameter, default, minimum, maximum = {
        'arxiv': ('max_results', 10, 1, 2000),
        'crossref': ('rows', 20, 0, 1000),
        'openalex': ('per_page', 25, 1, 100),
    }[provider]
    return {'provider': provider, 'parameter': parameter, 'default': default,
            'minimum': minimum, 'maximum': maximum}


def _number(parameters, key, default, minimum, maximum=None, *, provider=None):
    value = parameters.get(key, str(default))
    valid = value.isascii() and value.isdigit() and len(value) <= 8
    value = int(value) if valid else value
    if not valid or value < minimum or maximum is not None and value > maximum:
        if provider is not None:
            details = {'provider': provider, 'parameter': key, 'value': value,
                       'minimum': minimum, 'maximum': maximum}
            raise ResearchError('invalid_search',
                'The captured {provider} parameter {parameter} is {value}; the supported range is {minimum} to '
                '{maximum}. Capture the query again within this range before binding it to a search.'.format(**details),
                details)
        if not valid:
            raise ResearchError("invalid_search", "Invalid captured pagination parameter", {"parameter": key})
        raise ResearchError("invalid_search", "Captured pagination is outside the supported range", {"parameter": key})
    return value


def describe_page_size_warnings(provider, source_url):
    """Keep usable imported metadata while explaining an inadmissible page size."""
    if provider not in ('arxiv', 'crossref', 'openalex'):
        return []
    description = describe_page_size(provider)
    warnings = []
    for key, value in _parse_parameters({'provider': provider, 'url': source_url}):
        if key != description['parameter']:
            continue
        try:
            _number({key: value}, key, description['default'], description['minimum'],
                    description['maximum'], provider=provider)
        except ResearchError as error:
            warnings.append(dict(error.details, code='search_page_size_unsupported', message=
                'The work metadata can be imported, but this capture cannot bind a search because {parameter} '
                'is {value}. The supported range for {provider} is {minimum} to {maximum}.'.format(**error.details)))
    return warnings


def native_page(source, data, query, scope, *, parse_version=1):
    """Version 1 preserves the parsing of stored searches without an explicit version."""
    provider = source["provider"]
    pairs = _parse_parameters(source)
    parameters = dict(pairs)
    if len(parameters) != len(pairs):
        raise ResearchError("invalid_search", "Captured query parameters cannot have ambiguous repeated values")
    if query not in find_captured_query_values(source):
        raise ResearchError("invalid_search", "The native page must retain its actual captured query parameter")
    description = describe_page_size(provider)
    size = _number(parameters, description['parameter'], description['default'], description['minimum'],
                   description['maximum'], provider=provider)
    cursor = parameters.get("cursor")
    if cursor is not None and (not cursor.strip() or any(k in parameters for k in ("offset", "page"))):
        raise ResearchError("invalid_search", "Cursor paging cannot be mixed with offsets or page numbers")
    mode = "cursor" if cursor is not None else "offset"
    offset = (_number(parameters, "page", 1, 1) - 1) * size if provider == "openalex" else _number(
        parameters, "start" if provider == "arxiv" else "offset", 0, 0)
    adapter = {"arxiv": Arxiv, "crossref": Crossref, "openalex": OpenAlex}[provider]()
    options = {"legacy": parse_version == 1} if provider in ("openalex", "crossref") else {}
    page = adapter.parse(data, page_size=size, **options)
    pending = [dict(failure, source_id=source["id"]) for failure in page.failures]
    if page.total is None or page.returned_count > size or provider == "arxiv" and page.start != offset:
        pending.append({"code": "search_page_metadata_mismatch", "source_id": source["id"]})
    if any(k in parameters for k in ("sample", "group_by", "group-by")):
        pending.append({"code": "search_pagination_unsupported", "source_id": source["id"]})
    # One sort order cannot continue the pages of another, so a page group keeps every parameter except paging.
    # Cursor continuations must retain every parameter, including page size.
    url = urlsplit(source["url"])
    group = {"provider": provider, "endpoint": urlunsplit((url.scheme, url.netloc, url.path, "", "")),
             "parameters": sorted((k, v) for k, v in pairs if k not in PAGINATION_PARAMETER_NAMES[provider]),
             "query": query, "scope": scope, "mode": mode, "cursor_page_size": size if mode == "cursor" else None}
    result = {"group": group, "source_id": source["id"], "sha256": source["response"]["sha256"],
            "position": cursor if mode == "cursor" else offset, "size": size, "total": page.total,
            "count": page.returned_count, "next_cursor": page.next_cursor,
            "found": [w["id"] for w in page.works], "pending": pending}
    imported_indices = []
    for work in page.works:
        locator = work["source_locator"]
        tail = locator.get("pointer", "").rsplit("/", 1)[-1]
        imported_indices.append(locator["index"] if "index" in locator else int(tail) if tail.isdigit() else 0)
    result["imported_indices"] = imported_indices
    if parse_version >= 2:
        result.update(captured_at=source["captured_at"],
                      excluded_items=[dict(item, source_id=source["id"]) for item in page.excluded_items])
    if provider == "arxiv" and parameters.get("id_list") and not parameters.get("search_query"):
        from .providers import _MetadataTreeBuilder
        import xml.etree.ElementTree as ET
        root = ET.fromstring(data, parser=ET.XMLParser(target=_MetadataTreeBuilder()))
        result["listed_ids"] = list(dict.fromkeys(value.strip() for value in parameters["id_list"].split(",")
                                                if value.strip()))
        result["returned_ids"] = [node.findtext("{http://www.w3.org/2005/Atom}id") for node in
                                  root.findall("{http://www.w3.org/2005/Atom}entry")]
    return result


def find_missing_arxiv_identifiers(members):
    from .identities import normalize_identifier, family_id, version_of
    returned = set()
    for page in members:
        for identifier in page.get("returned_ids", []):
            try:
                returned.add(normalize_identifier(identifier))
            except ResearchError:
                continue
    families = {family_id(identifier) for identifier in returned}
    missing = []
    for identifier in members[0].get("listed_ids", []):
        try:
            canonical = normalize_identifier(identifier)
            found = canonical in returned if version_of(canonical) is not None else canonical in families
        except ResearchError:
            found = False
        if not found:
            missing.append({"code": "search_id_list_entry_missing", "identifier": identifier})
    return missing


def enumerate_pages(pages):
    groups = {}
    for page in pages:
        groups.setdefault(digest(page["group"]), []).append(page)
    summaries, pending = [], []
    for key, members in sorted(groups.items()):
        group = members[0]["group"]
        failures, by_position = [], {}
        for page in members:
            failures.extend(page["pending"])
            old = by_position.get(page["position"])
            if old is not None and old["sha256"] != page["sha256"]:
                failures.append({"code": "search_page_conflict", "source_id": page["source_id"]})
            by_position[page["position"]] = page
        totals = {page["total"] for page in members}
        total = next(iter(totals)) if len(totals) == 1 else None
        if total is None:
            failures.append({"code": "search_totals_inconsistent"})
        visited, found, count = set(), set(), 0
        position = "*" if group["mode"] == "cursor" else 0
        while position in by_position and position not in visited:
            page = by_position[position]
            visited.add(position)
            if len(page["found"]) != len(set(page["found"])) or found.intersection(page["found"]):
                failures.append({"code": "search_results_duplicate", "source_id": page["source_id"]})
            found.update(page["found"])
            count += page["count"]
            if total is not None and count > total:
                failures.append({"code": "search_count_mismatch"})
            if group["mode"] == "cursor":
                position = page["next_cursor"]
            else:
                position += page["count"]
            if page["count"] == 0:
                break
        if count != total or len(visited) != len(by_position) or not visited:
            failures.append({"code": "search_response_incomplete", "next_position": position,
                             "returned_count": count, "reported_count": total})
        if members[0].get("listed_ids"):
            failures.extend(find_missing_arxiv_identifiers(members))
        # Parsed failures are retained even if the raw row count reaches total.
        summary = dict(group, id=key, source_ids=[p["source_id"] for p in members],
                       returned_count=count, reported_count=total, complete=not failures)
        if any(page.get("excluded_items") for page in members):
            summary["excluded_items"] = [item for page in by_position.values() for item in page["excluded_items"]]
        summaries.append(summary)
        pending.extend(dict(f, group_id=key) for f in failures)
    return summaries, pending


def find_capture_interval_warnings(pages):
    groups = {}
    for page in pages:
        groups.setdefault(digest(page["group"]), []).append(page)
    warnings = []
    for key, members in sorted(groups.items()):
        if len({page["position"] for page in members}) < 2:
            continue
        times = [timestamp(page["captured_at"]) for page in members]
        if (max(times) - min(times)).total_seconds() <= CAPTURE_INTERVAL_SECONDS:
            continue
        page_numbers = {}
        if members[0]["group"]["mode"] == "cursor":
            by_position = {page["position"]: page for page in members}
            position = "*"
            while position in by_position and position not in page_numbers:
                page_numbers[position] = len(page_numbers) + 1
                position = by_position[position]["next_cursor"]
        else:
            page_numbers = {page["position"]: page["position"] // page["size"] + 1
                            for page in members if page["size"]}
        warnings.append({"code": "search_page_capture_interval", "message":
            "The pages of this query were captured more than 15 minutes apart. A provider can change the order "
            "and the total of its results between two captures. The search can then have "
            "search_results_duplicate or search_totals_inconsistent among its pending items. These are "
            "integrity errors, and a recorded search keeps them. Capture the pages of this query again in one "
            "run. If the search is not recorded yet, bind the new captures in it. If the search is recorded, "
            "record a new search with a new id that binds the new captures.",
            "group_id": key, "query": members[0]["group"]["query"], "provider": members[0]["group"]["provider"],
            "pages": [{"source_id": page["source_id"], "position": page["position"],
                       "page_number": page_numbers.get(page["position"]),
                       "captured_at": page["captured_at"]} for page in members]})
    return warnings


def find_captured_ordering(provider, parameters):
    """Return only ordering stated in a supported provider's captured request.

    Defaults, response row order and author labels supply no ranking evidence.
    A direction alone (for example Crossref's order=desc) names no ordering key.
    """
    names = ORDERING_PARAMETER_NAMES.get(provider, ())
    ordering = {key: value for key, value in parameters if key in names and value}
    key = "sortBy" if provider == "arxiv" else "sort"
    return ordering if key in ordering else None


def build_search_coverage(queries, requested_k, captures, page_groups, pending):
    """Describe the saved results, with first-k credit only for a verified prefix.

    Captures retain every response; identical native page receipts count once.
    Inspected counts are distinct returned works whose dispositions the recorder
    validates. They grant no abstract or full-text reading credit.
    """
    captures_by_query, groups_by_query, failures_by_group = {}, {}, {}
    for capture in captures:
        captures_by_query.setdefault(capture["query"], []).append(capture)
    for group in page_groups:
        groups_by_query.setdefault(group["query"], []).append(group)
    for failure in pending:
        failures_by_group.setdefault(failure.get("group_id"), []).append(failure)
    coverage = []
    for query in queries:
        members = captures_by_query.get(query, [])
        groups = groups_by_query.get(query, [])
        providers = sorted({capture["source"]["provider"] for capture in members})
        provider = providers[0] if len(providers) == 1 else providers or None
        positions, seen_positions, seen, returned = [], set(), set(), 0
        found, disposed, orders = set(), set(), []
        for capture in members:
            source, page = capture["source"], capture["page"]
            found.update(capture["found"])
            disposed.update((row["provider"], row["row_id"], row["row_digest"] if row["row_id"] is None else None)
                            for row in capture.get("row_dispositions", []))
            if page is not None:
                identity = digest([page["group"], page["position"], page["sha256"]])
                if page["position"] not in seen_positions:
                    positions.append(page["position"])
                    seen_positions.add(page["position"])
                ordering = find_captured_ordering(source["provider"], page["group"]["parameters"])
            else:
                identity = digest([source["id"], capture.get("results_pointer")])
                ordering = None
            orders.append(ordering)
            if identity not in seen:
                returned += capture["returned_count"]
                seen.add(identity)
        ordering = orders[0] if orders and all(order == orders[0] for order in orders) else None
        native = bool(members) and all(capture["page"] is not None for capture in members)
        group_ids = {group["id"] for group in groups}
        failures = [failure for group_id in group_ids for failure in failures_by_group.get(group_id, [])]
        intact = not any(failure["code"] != "search_response_incomplete" for failure in failures)
        if native and groups and all(group["complete"] for group in groups):
            kind = "complete"
        elif (native and len(groups) == 1 and ordering is not None and intact
              and groups[0]["returned_count"] >= requested_k):
            kind = "top_k"
        else:
            kind = "bounded_unordered"
        coverage.append({"query": query, "requested_k": requested_k, "returned_count": returned,
                         "inspected_count": len(found) + len(disposed), "page_positions": positions,
                         "provider": provider, "ordering": ordering, "kind": kind})
    return coverage


def read_search_row_ids(records, artifacts, source, response):
    """Read provider row identifiers, including rows that could not become works.

    Keep the provider spelling in notices. None retains an unidentified row;
    it must never disappear merely because the work parser rejected it.
    """
    import xml.etree.ElementTree as ET
    from .providers import _json, _MetadataTreeBuilder
    from .imports import _pointer

    data = artifacts.read(source["response"])
    provider = source["provider"]
    if provider == "arxiv":
        root = ET.fromstring(data, parser=ET.XMLParser(target=_MetadataTreeBuilder()))
        return [node.findtext("{http://www.w3.org/2005/Atom}id") or None
                for node in root.findall("{http://www.w3.org/2005/Atom}entry")]
    document = _json(data, require_object=False)
    if provider in ("openalex", "crossref"):
        rows = document["results"] if provider == "openalex" else document["message"]["items"]
        key = "id" if provider == "openalex" else "DOI"
        return [row.get(key) if isinstance(row, dict) and isinstance(row.get(key), str) and row[key] else None
                for row in rows]
    imported = next(row for row in records["source_import"].values() if row["source_id"] == source["id"])
    mappings = imported["mappings"]
    if isinstance(mappings, dict):
        mappings = mappings["records"]
    prefix = response["results_pointer"].rstrip("/") + "/"
    by_index = {mapping["id"][len(prefix):].partition("/")[0]: _pointer(document, mapping["id"])
                for mapping in mappings if mapping["id"].startswith(prefix)}
    return [by_index.get(str(index)) for index, _ in enumerate(_pointer(document, response["results_pointer"]))]


def read_atom_entry_bytes(data):
    """Retain exact entry bytes, including prefixes and whitespace, without XML reserialization."""
    parser = expat.ParserCreate(namespace_separator="}")
    parser.SetParamEntityParsing(expat.XML_PARAM_ENTITY_PARSING_NEVER)
    stack, entries, starts = [], [], []

    def start_element(name, attributes):
        stack.append(name)
        if len(stack) == 2 and name == "http://www.w3.org/2005/Atom}entry":
            starts.append(parser.CurrentByteIndex)

    def end_element(name):
        if len(stack) == 2 and name == "http://www.w3.org/2005/Atom}entry":
            end = parser.CurrentByteIndex
            if data[end:end + 2] == b"</":
                end = data.index(b">", end) + 1
            entries.append(data[starts.pop():end])
        stack.pop()

    parser.StartElementHandler = start_element
    parser.EndElementHandler = end_element
    parser.Parse(data, True)
    return entries


def read_search_rows(records, artifacts, source, response):
    """Read canonical evidence for every returned row, including rejected and excluded rows."""
    from .providers import _json
    from .imports import _pointer

    data = artifacts.read(source["response"])
    provider = source["provider"]
    identifiers = read_search_row_ids(records, artifacts, source, response)
    if provider == "arxiv":
        bodies = read_atom_entry_bytes(data)
        types = [None] * len(bodies)
    else:
        document = _json(data, require_object=False)
        rows = (document["results"] if provider == "openalex" else document["message"]["items"]
                if provider == "crossref" else _pointer(document, response["results_pointer"]))
        bodies = [json.dumps(row, ensure_ascii=False, sort_keys=True, allow_nan=False,
                             separators=(",", ":")).encode() for row in rows]
        types = [row.get("type") if isinstance(row, dict) and isinstance(row.get("type"), str) else None
                 for row in rows]
    return [dict(source_id=source["id"], index=index, provider=provider, row_id=identifier, record_type=kind,
                 row_digest=hashlib.sha256(body).hexdigest(), row_byte_length=len(body),
                 row_excerpt=body.decode("utf-8")[:ROW_EXCERPT_CHARACTERS])
            for index, (identifier, kind, body) in enumerate(zip(identifiers, types, bodies))]


def check_search_page_prefix(pages):
    """Whether saved registry pages form one verified whole or prefix."""
    if not pages:
        return True
    groups, pending = enumerate_pages(pages)
    if len(groups) != 1 or any(item["code"] not in {"invalid_work", "search_response_incomplete"} for item in pending):
        return False
    position = "*" if groups[0]["mode"] == "cursor" else 0
    positions = {page["position"]: page for page in pages}
    visited = set()
    while position in positions and position not in visited:
        page = positions[position]
        visited.add(position)
        position = page["next_cursor"] if groups[0]["mode"] == "cursor" else position + page["count"]
        if page["count"] == 0:
            break
    return visited == set(positions)
