"""Locate immutable accepted pages that own a composed refusal's entire path."""

from __future__ import annotations

from .errors import ResearchError


def find_refusal_page(records, artifacts, assignment, closing_attempt, diagnosis):
    """Return an authenticated owner, leaving aggregate and closing-owned failures replaceable."""
    from . import review_composite as composite, review_protocol as protocol, review_refusal as refusal

    details = diagnosis.get('details', {}) if diagnosis else {}
    path = details.get('path')
    if not isinstance(path, str) or not path.startswith('/') or not any(details.get(key) is True for key in (
            'composed_finding', 'composed_review', 'composed_output')):
        return None
    family, turns = composite._find_family(records, artifacts, assignment)
    if family is None or turns['closing']['assignment_id'] != assignment['id']:
        return None
    if not protocol.authenticate_attempt(records, artifacts, assignment, closing_attempt):
        return None
    candidates, grounds, coverage = [], [], []
    for turn in turns['pages']:
        page = records['review_assignment'][turn['assignment_id']]
        attempt, output = protocol.read_assignment_output(records, artifacts, page['id'])
        if attempt is None or not isinstance(output, dict):
            return None
        for item in output.get('targets', []):
            for field in item.get('fields', {}):
                if path == field or path.startswith(field + '/'):
                    candidates.append((page, attempt))
            if 'coverage' in item:
                coverage.append((page, attempt))
            grounds.extend((page, attempt) for _ in item.get('grounds', []))
    # The finding composer concatenates page grounds before the closing grounds. A numbered coverage value is
    # page-owned only for the array form; the text form depends on every page.
    closing_output = protocol._read_json(artifacts, closing_attempt['output'])
    components = path.split('/')
    if len(components) >= 5 and components[1:3] == ['findings', 'openness']:
        owners = (grounds if components[3] == 'grounds' else coverage
                  if components[3] == 'coverage' and (closing_output or {}).get('coverage_format') != 'text' else [])
        candidates.extend(owner for index, owner in enumerate(owners) if components[4] == str(index))
    if len(candidates) != 1:
        return None
    page, attempt = candidates[0]
    try:
        if (not protocol.authenticate_attempt(records, artifacts, page, attempt)
                or refusal.classify_observed_output(records, artifacts, attempt['id']) is not None):
            return None
        family['read_currency'](records, artifacts, page)
    except ResearchError:
        return None
    return dict(page_assignment_id=page['id'], path=path)
