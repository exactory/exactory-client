"""Exact prospective paragraphs for bar source delivery and completion.

T203 selects these registered paragraphs in the new response contracts only.
The paragraph renderer adds exactly two LF characters. Released constants and
their selectors remain unchanged.
"""

from __future__ import annotations


SESSION_PASSAGE_COMPLETION_PROMPT_V5 = (
    'request_complete:true ends processing of that request. It does not by itself establish delivery. '
    'Check the delivery status and authenticated coverage. A satisfied passage request covers only its requested span. '
    "request_satisfied reports coverage of that request; whole_source_delivered also requires the source's representation and required-display obligations. "
    'Unavailable or explicitly settled requests may be terminal without being satisfied. '
    'Request {id,kind:"unit",unit} or {id,kind:"source",version_id,depth:"fulltext"} when you need the remaining text. '
    'A whole-unit request supplies uncovered ranges. Final work begins only after required delivery and display obligations '
    'are satisfied and no request or request disposition remains pending.'
)

BAR_SOURCE_NEED_PROMPT_V1 = (
    "Request the sources needed to establish this blind bar's field standard. "
    'Use a unit or version_id when the inventory identifies the source. '
    'Otherwise use {id,kind:"source_need",citation,version_id,depth,reason}, with version_id null when no exact listed version '
    'is known and depth "abstract" or "fulltext". Identify the source and explain why it is needed. '
    'The session delivers an eligible held capture or records the unresolved identity or delivery limitation. '
    'A capture acquired after this inventory was frozen enters through a source-completion session.'
)

BAR_DELIVERY_LIMITS_PROMPT_V1 = (
    'bar_delivery records authenticated requests, delivery and remaining limits of this bar. '
    'A concern solely about material this session did not deliver belongs in limitations, with the source and unread range where known. '
    'A material objection states a scientific concern about the field standard, with evidence and a resolution condition. '
    'Reading a preprint establishes which text was delivered; assess its scientific and verification status separately. '
    'Acquisition, request settlement and terminal request status do not resolve a material objection. '
    'Result reviewers receive the authenticated delivery limits beside the recorded bar standard.'
)

BAR_SOURCE_COMPLETION_PROMPT_V1 = (
    'This source-completion session continues your blind bar in the same reviewer slot. '
    'source_completion identifies needs originating in earlier material objections, requests or delivery-limit entries. '
    'Read the newly delivered material and use carried evidence only within its authenticated coverage. '
    'A delivery-only need does not create a material objection. '
    'In the final, assess every required earlier material objection by its exact id as resolved, continuing or contested, with reason and evidence. '
    'If there are no required earlier material objections, objection_findings is empty. '
    'Continuing and contested findings remain binding. Acquisition alone resolves nothing. '
    'Assess the field standard without evaluating a statement, candidate or author value claim.'
)

RESULT_BAR_DELIVERY_LIMITS_PROMPT_V1 = (
    'bar_delivery_limits records what each bar received and what remained undelivered at its recorded review. '
    'A satisfied passage request does not establish that the bar read the whole source. '
    "Use these limits when assessing what the bar's evidence supports. "
    'A delivery limitation is not automatically a material objection, and later source acquisition is not an evidenced resolution of an existing objection. '
    'Retain every continuing or contested material objection until the applicable review rules resolve it.'
)

PARAGRAPHS = {
    'exactory-session-passage-completion-v5': SESSION_PASSAGE_COMPLETION_PROMPT_V5,
    'exactory-bar-source-need-v1': BAR_SOURCE_NEED_PROMPT_V1,
    'exactory-bar-delivery-limits-v1': BAR_DELIVERY_LIMITS_PROMPT_V1,
    'exactory-bar-source-completion-v1': BAR_SOURCE_COMPLETION_PROMPT_V1,
    'exactory-result-bar-delivery-limits-v1': RESULT_BAR_DELIVERY_LIMITS_PROMPT_V1,
}
