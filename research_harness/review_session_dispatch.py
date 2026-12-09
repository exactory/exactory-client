"""Recorded session dispatch. Historical v4 callers retain their exact reader.

Integration contracts for other lanes are explicit. T202 applies
plan_result_evidence before check_v5_admission and verifies its authenticated
coverage before scientific recording. T204 supplies the refresh wrapper and
common carry authenticator. T205 supplies its source-completion wrapper and
bar ledger projection. Those helpers are not replaced by local fallback stubs.
"""

from __future__ import annotations

from functools import wraps

from . import review_session_v4 as v4, review_session_v5 as v5
from .errors import ResearchError

PROTOCOLS = (v4.PROTOCOL, v5.PROTOCOL)


def implementation_for_assignment(assignment):
    rules = assignment.get('prompt', {}).get('parameters', {}).get('source_rules')
    if rules == v5.PROTOCOL:
        if assignment['prompt']['parameters'].get('response_contract') != v5.RESPONSE_CONTRACT:
            raise ResearchError('review_invocation_unverified', 'The session response contract is inconsistent.')
        return v5
    if rules == v4.PROTOCOL or rules is None and not assignment.get('session_chain'):
        return v4
    raise ResearchError('review_invocation_unverified', 'The recorded session source rules are unknown.')


def implementation_for_packet(packet):
    rules = packet.get('source_rules')
    if rules == v5.PROTOCOL:
        if packet.get('response_contract') != v5.RESPONSE_CONTRACT:
            raise ResearchError('review_invocation_unverified', 'The packet response contract is inconsistent.')
        return v5
    if rules == v4.PROTOCOL or not any(key in packet for key in ('session_turn', 'session_final', 'session_combine')):
        return v4
    raise ResearchError('review_invocation_unverified', 'The packet session rules are unknown.')


def new_session_rules(role, subject):
    return (v5.PROTOCOL,) if role in ('bar', 'result') and subject.get('kind') == 'problem' else (v4.PROTOCOL,)


def validate_transition(records, artifacts, assignment, binding, *, inventory=None, plan=None, logical=None):
    """Use only the named transition, never infer it from available fields."""
    protocol = binding.get('protocol')
    if protocol == 'result-review-restart-v1':
        from .review_result_legacy_restart_v1 import validate_legacy_result_restart
        return validate_legacy_result_restart(records, artifacts, assignment)
    if protocol in ('result-review-refresh-v1', 'bar-source-completion-v1'):
        from .review_session_v5_runtime import transition_initial_state
        from .review_protocol import _read_json
        recorded = _read_json(artifacts, assignment['session_chain']['transition'])
        if binding != recorded or recorded.get('protocol') != protocol:
            raise ResearchError('review_invocation_unverified', 'The transition protocol and recorded binding disagree.')
        if inventory is None or plan is None:
            plan, inventory, _ = v5.read_bound_session(artifacts, assignment)
        if logical is None:
            logical = _read_json(artifacts, assignment['session_chain']['logical'])
        return transition_initial_state(records, artifacts, assignment, inventory, plan, logical)
    raise ResearchError('review_invocation_unverified', 'The session transition protocol is missing or unknown.')


def _implementation(args, kwargs):
    selected = None
    for value in tuple(args) + tuple(kwargs.values()):
        if not isinstance(value, dict):
            continue
        implementation = None
        if 'session_chain' in value and 'prompt' in value:
            implementation = implementation_for_assignment(value)
        elif any(key in value for key in ('session_turn', 'session_final', 'session_combine')):
            implementation = implementation_for_packet(value)
        if implementation is not None:
            if selected is not None and selected is not implementation:
                raise ResearchError('review_invocation_unverified', 'Mixed session bindings are not permitted.')
            selected = implementation
    return selected or v4


def _dispatch(name):
    @wraps(getattr(v4, name))
    def call(*args, **kwargs):
        return getattr(_implementation(args, kwargs), name)(*args, **kwargs)
    return call


# These are the shared runtime edges. Constants and pure legacy utilities keep
# their released meanings rather than selecting a current default.
for _name in ('prepare_session_assignment', 'prepare_capacity_assignment', 'matches_turn_prompt',
              'authenticate_session_binding', 'prepare_closing_composite', 'require_final_capacity',
              'find_session_kind', 'find_session_form', 'describe_history_status',
              'validate_final_turn_output', 'validate_request_output', 'build_handle_packet',
              'require_single_final_members', 'project_scientific_delivery', 'list_composite_turns',
              'read_composite_currency', 'validate_composite_output', 'describe_composed_refusal',
              'prepare_refusal_assignment', 'require_writable_session_continuation', 'plan_turn_recovery',
              'read_session_binding', 'describe_partial_abstract_citation', 'collect_size_failures'):
    globals()[_name] = _dispatch(_name)

ASSIGNMENT_ID_CHARACTERS = v4.ASSIGNMENT_ID_CHARACTERS
PINNED_CAPACITY_CODES = v4.PINNED_CAPACITY_CODES
