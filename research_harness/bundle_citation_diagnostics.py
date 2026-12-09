"""Read-only citation prerequisites for a proposed source bundle."""
from __future__ import annotations

from urllib.parse import urlsplit

from .evidence import digest

SRC_BUNDLE_LOCATOR_TEXT = (
    "This bundle has no citation locator. Before recording it, put the HTTPS address of the read original "
    "in a unit's url field. A fulltext reading binds the bundle digest.")
SRC_BUNDLE_LOCATOR_REPAIR_TEXT = (
    "The listed verified capture can support problem-citation-locator after the reading is recorded. "
    "This adds the locator without replacing the bundle or reading.")


def is_https_locator(value):
    if not isinstance(value, str):
        return False
    try:
        location = urlsplit(value)
        return bool(location.scheme == "https" and location.hostname and location.port != 0
                    and not location.username and not location.password and not location.fragment
                    and not any(character.isspace() for character in value))
    except ValueError:
        return False


def describe_bundle_citation_warning(records, artifacts, work, units, original_sha256):
    """Describe capture prerequisites only, without prospective reading credit."""
    from .problem_evidence import find_citation_locator, find_required_locator_url
    if find_citation_locator(work, units) is not None:
        return None
    required = find_required_locator_url(work)
    captures = []
    for source_id in sorted({row.get("source_id") for row in work.get("fulltexts", [])
                             if row.get("source_id") and (row.get("original") or {}).get("sha256") == original_sha256}):
        source = records.get("source", {}).get(source_id)
        if (source is None or source.get("status") != "captured" or source.get("response_complete") is not True
                or source.get("origin_verified") is not True or not is_https_locator(source.get("url"))
                or (source.get("response") or {}).get("sha256") != original_sha256
                or required not in (None, source["url"])):
            continue
        artifacts.read(source["response"])
        captures.append(dict(source_id=source_id, source_digest=digest(source), url=source["url"],
                             original_sha256=original_sha256))
    captures.sort(key=lambda row: (row["url"], row["source_id"]))
    return dict(code="problem_citation_locator_missing", message=SRC_BUNDLE_LOCATOR_TEXT,
                suggested_unit_url=required if is_https_locator(required) else None,
                verified_captures=captures,
                after_reading_message=SRC_BUNDLE_LOCATOR_REPAIR_TEXT if captures else None)
