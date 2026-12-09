"""Describe acquisition failures without retaining rejected URLs or origin claims."""

from __future__ import annotations

import math
import re

from .errors import ResearchError
from .http import _REDIRECT_PARAMETER_NAMES, safe_url


SRC_REDIRECT = (
    "Fulltext acquisition stopped at redirect {number} from {from} to host {target_host}. "
    "The target failed the public-URL policy. The target URL and redirect body were not retained. "
    "Save the source through an authorized method, then use import-fulltext with the original public URL "
    "as origin.obtained_from.")
SUPPLIED_TEXT_NOTE = (
    "The saver named in saved_by reported this text. The harness did not fetch it and did not verify its origin. "
    "A finding states when a decisive judgment rests on this supplied text.")
LEGACY_SUPPLIED_TEXT_NOTE = (
    "A person saved this text. The harness did not fetch it and did not verify its origin. "
    "A finding states when a decisive judgment rests on this supplied text.")
SRC_TIMEOUT = (
    "The transfer timed out after receiving {bytes_received} bytes. Use fulltext-start and fulltext-resume "
    "for a resumable transfer if the server supports byte ranges, or save the complete file and use import-fulltext.")
SRC_HTTP_BODY = (
    "The server returned HTTP {status}, but the response body was not captured completely. "
    "This does not establish source unavailability. Retain the source gap or supply a complete capture.")
SRC_SCREENING_TYPE = (
    "source_evidence must be a list. Omit it or use [] when no captured response is supplied as screening evidence.")


def is_supported_supplied_note(value):
    """Accept the two fixed notes without interpreting the reported saver."""
    return isinstance(value, str) and value in (SUPPLIED_TEXT_NOTE, LEGACY_SUPPLIED_TEXT_NOTE)


def _read_redirect(failure):
    details = failure.details if isinstance(failure.details, dict) else {}
    hop = details.get("redirect")
    if not isinstance(hop, dict) or type(hop.get("number")) is not int or hop["number"] < 1:
        return None
    try:
        public_url = safe_url(hop.get("from"))
    except ResearchError:
        return None
    host = hop.get("target_host")
    if not isinstance(host, str) or len(host) > 253 or not re.fullmatch(r"[A-Za-z0-9.:-]+", host):
        host = "unknown"
    parameters = hop.get("refused_parameters")
    if not isinstance(parameters, list):
        parameters = []
    refused = []
    for name in parameters[:16]:
        safe_name = (name if isinstance(name, str) and name.lower() in _REDIRECT_PARAMETER_NAMES
                     else "credential_parameter")
        if safe_name not in refused:
            refused.append(safe_name)
    return {"number": hop["number"], "from": public_url, "target_host": host, "refused_parameters": refused}


def describe_fulltext_failure(identifier, public_url, failure):
    """Return pending entries with safe guidance and separate observed facts.

    An import step deliberately omits the caller's file and reported origin
    declaration. A transfer step does not assert that byte ranges are supported.
    Unstructured error messages and details never enter these entries.
    """
    pending = [{"code": failure.code}]
    primary = pending[0]
    hop = _read_redirect(failure) if failure.code == "unsafe_url" else None
    if hop is not None:
        primary.update(redirect=hop, message=SRC_REDIRECT.format(**hop), next_steps=[{
            "command": "import-fulltext", "payload": {
                "identifier": identifier, "origin": {"obtained_from": safe_url(public_url)}}}])
        return pending
    if failure.code == "timeout":
        details = failure.details if isinstance(failure.details, dict) else {}
        for key in ("timeout_seconds", "elapsed_seconds", "bytes_received"):
            value = details.get(key)
            if type(value) in (int, float) and math.isfinite(value) and value >= 0:
                primary[key] = value
        primary.update(message=SRC_TIMEOUT.format(bytes_received=primary.get("bytes_received", "an unmeasured number of")),
                       next_steps=[{"command": "fulltext-start"}, {"command": "fulltext-resume"},
                                   {"command": "import-fulltext"}])
    attempts = failure.attempts
    if attempts:
        last = attempts[-1]
        status = last.get("status")
        if type(status) is int and 100 <= status <= 599 and last.get("complete") is False:
            pending.append({"code": "incomplete_http_body", "http_status": status,
                            "message": SRC_HTTP_BODY.format(status=status)})
    return pending
