"""Versioned v5 task text, copied exactly from the approved A12 paragraphs."""

from __future__ import annotations

from types import MappingProxyType

RESULT_SEARCH_DELIVERY_PROMPT_V1 = 'The search delivery manifest identifies each bound original search, its formulations, shared fields and residual fields. A shared body is delivered once for the owners named by the manifest. The differing fields remain in each search\'s residual. Complete authenticated delivery of all required components reconstructs the exact original search. Stored bytes and a reference alone do not establish delivery. An assessment reference with delivered_under:"openness_searches" names that original search. Cite a retained excerpt or an exact delivered record reference. A shared quotation supports only the originals, fields and ranges identified by its mapping. Raw search-response captures remain available by artifact request.'

RESULT_REQUEST_PHASES_PROMPT_V1 = 'This result review delivers its core before the remaining evidence. The core contains the statement and resolution criteria, value record, attempt, assessment, openness finding, citations, bar standards, material objections and bar delivery limits. Read plan.now, retain the excerpts you may need and keep your current notes. After all required core material is covered, a separate objection turn asks for your material concerns. Remaining required evidence follows that answer. Source requests made during the core remain queued until after the objection turn.'

RESULT_OBJECTION_TURN_PROMPT_V1 = 'This is the objection turn. Return exactly {schema_version:1,stage:"objections",notes,objections,requests,settled_requests}. notes is a nonblank string within allowances.notes. objections is a list of {id,claim,reason,evidence,resolution_condition}, with distinct ids. Each evidence list uses authenticated retained evidence handles or exact delivered record references under the evidence rules. objections may be empty. This turn accepts no new excerpts and no final rubric assessment. State the material concerns supported by the core already delivered. Request additional evidence needed to assess a further concern. requests and settled_requests follow the request rules. The final assessment follows the remaining required reading.'

RESULT_INTERIM_FINDINGS_PROMPT_V1 = "interim_objections contains concerns recorded earlier in your result chain, including concerns inherited through a refresh. Each entry has a qualified id and material_version. In value.objection_findings, assess every required ordinary objection and every qualified interim objection exactly once as resolved, continuing or contested, with your reason and evidence. Include each continuing or contested interim concern in final objections under the same qualified id, claim and resolution_condition. Use current evidence to explain its status. Historical evidence marked unavailable for current citation remains provenance only. The other result reviewer's unfinished assessment is not part of this packet."

RESULT_REFRESH_CARRY_PROMPT_V1 = 'This result review refreshes an earlier review after its recorded currency changed. refresh_delta identifies added, changed, removed and unchanged evidence. carried_delivery identifies authenticated earlier coverage and maps eligible excerpts to this chain. Read plan.now, including unchanged material that was not previously delivered. Equality of content alone does not establish reading. carried_notes contains your earlier notes and identifies their currency. Outstanding requests retain their identities and dispositions. Settle a request that can no longer be answered as stated, and issue a new request when needed. Reassess conclusions affected by the changes. Historical notes and objections remain visible without granting coverage of changed or unread material.'

from .review_bar_delivery_texts_v1 import (
    SESSION_PASSAGE_COMPLETION_PROMPT_V5, BAR_SOURCE_NEED_PROMPT_V1,
    BAR_DELIVERY_LIMITS_PROMPT_V1, BAR_SOURCE_COMPLETION_PROMPT_V1,
    RESULT_BAR_DELIVERY_LIMITS_PROMPT_V1,
)

PARAGRAPHS = MappingProxyType({
    'exactory-result-search-delivery-v1': RESULT_SEARCH_DELIVERY_PROMPT_V1,
    'exactory-result-request-phases-v1': RESULT_REQUEST_PHASES_PROMPT_V1,
    'exactory-result-objection-turn-v1': RESULT_OBJECTION_TURN_PROMPT_V1,
    'exactory-result-interim-findings-v1': RESULT_INTERIM_FINDINGS_PROMPT_V1,
    'exactory-result-refresh-carry-v1': RESULT_REFRESH_CARRY_PROMPT_V1,
    'exactory-session-passage-completion-v5': SESSION_PASSAGE_COMPLETION_PROMPT_V5,
    'exactory-bar-source-need-v1': BAR_SOURCE_NEED_PROMPT_V1,
    'exactory-bar-delivery-limits-v1': BAR_DELIVERY_LIMITS_PROMPT_V1,
    'exactory-bar-source-completion-v1': BAR_SOURCE_COMPLETION_PROMPT_V1,
    'exactory-result-bar-delivery-limits-v1': RESULT_BAR_DELIVERY_LIMITS_PROMPT_V1,
})

OBJECTION_TASK = 'Return the objection response for the core already delivered. This turn accepts no final assessment.'


def select_texts(role, kind, *, refresh=False, source_completion=False):
    if kind == 'combine':
        return []
    chosen = []
    if role == 'result':
        chosen.append('exactory-result-search-delivery-v1')
        if kind == 'request':
            chosen.append('exactory-result-request-phases-v1')
        if kind == 'objection':
            chosen.append('exactory-result-objection-turn-v1')
        if kind in ('final', 'page', 'closing'):
            chosen.append('exactory-result-interim-findings-v1')
        if refresh:
            chosen.append('exactory-result-refresh-carry-v1')
    if kind in ('request', 'objection', 'page', 'closing'):
        chosen.append('exactory-session-passage-completion-v5')
    if role == 'bar':
        if kind in ('request', 'page', 'closing'):
            chosen.append('exactory-bar-source-need-v1')
        chosen.append('exactory-bar-delivery-limits-v1')
        if source_completion:
            chosen.append('exactory-bar-source-completion-v1')
    if role == 'result':
        chosen.append('exactory-result-bar-delivery-limits-v1')
    return chosen


def baseline_response_head(role):
    from . import review_protocol as protocol
    if role == 'result':
        return protocol._PROBLEM_RESULT_RESPONSE_HEAD
    old = protocol._PROBLEM_BAR_RESPONSE_V5
    return old[:old.index(protocol._REVIEW_GRAMMAR_V5)]


def response_head(role):
    """The v6 scientific definition, separate from the selected task paragraphs."""
    old = baseline_response_head(role)
    if role == 'bar':
        start = old.index('objection_findings is empty for a first bar.')
        return old[:start] + (
            'In the final, assess every required earlier material objection by its exact id as resolved, continuing or contested, with reason and evidence. '
            'If there are no required earlier material objections, objection_findings is empty. '
            'Continuing and contested findings remain binding. Acquisition alone resolves nothing. ')
    start = old.index('Every prior material objection requires')
    return old[:start] + (
        'In value.objection_findings, assess every required ordinary objection and every qualified interim objection exactly once as resolved, continuing or contested, with your reason and evidence. '
        'Include each continuing or contested interim concern in final objections under the same qualified id, claim and resolution_condition. ')


def response_text(role):
    """Compose the full v6 response without modifying a released response dictionary."""
    from . import review_protocol as protocol
    return protocol._PROBLEM_RESPONSES_V5[role].replace(baseline_response_head(role), response_head(role), 1)


RESULT_STATUS_TEXT_V1 = ('This result review has recorded {count} interim material objections at currency {currency}. '
    'Read review.result_sessions.{chain_id}.interim_objections for their evidence and resolution conditions. '
    'The current phase is {phase}.')
RESULT_STALE_STATUS_TEXT_V1 = ('The result evidence has changed since these objections were recorded. '
    'The listed refresh preserves authenticated eligible coverage and schedules changed evidence, '
    'unchanged unread evidence and outstanding requests.')
