"""The reasons why a probe record does not verify its route record, for the operator.

review_protocol._judge_route_probe alone decides the state of a route record. This module names the failed checks
from the same stored facts. A stored fact that cannot be read gives no code of its own.
"""
from __future__ import annotations

import json

from .errors import ResearchError


def is_non_generating_capacity_refusal(artifacts, route, probe):
    """Preserve context only for an authenticated, uncontaminated refusal before generation."""
    from . import review_protocol as protocol, review_codex_invocation as invocation
    from .evidence import digest
    from .review_failure_class import find_capacity_signal
    if ('capacity' not in probe or probe.get('status') != 'failed'
            or probe.get('route_id') != route['id'] or probe.get('route_digest') != digest(route)
            or probe.get('runtime') != route.get('runtime') or not invocation.has_supported_binding(probe)):
        return False
    try:
        request = protocol._read_json(artifacts, probe['request'])
        response = protocol._read_json(artifacts, probe['response'])
        controls = protocol._read_json(artifacts, probe['controls'])
        output = protocol._read_json(artifacts, probe['output']) if probe.get('output') else None
        from .review_answer_recovery import extract_answer_text
        answer = extract_answer_text(response) or ''
        signal = find_capacity_signal(route, probe, response, answer)
        if (signal is None or signal['outcome'] != 'input_over_limit'
                or signal['signal'].get('detail') == 'compacted'
                or probe.get('request_digest') != digest(request)
                or set(controls) != set(protocol.transport.EXCLUDED_SOURCES)
                or any(not isinstance(token, str) or not token for token in controls.values())
                or any(token in json.dumps(value) for value in (request, output, answer)
                       for token in controls.values())
                or output is not None or answer.strip() or response.get('status') != 'incomplete'
                or request.get('tools') != [] or request.get('store') is not False
                or 'previous_response_id' in request):
            return False
        positive = probe['positive_controls']
        from .review_excerpts import read_sent_packet
        if (read_sent_packet(request) != positive
                or any(not isinstance(positive.get(key), str) or not positive[key]
                       for key in ('allowed_control', 'evidence_control'))):
            return False
        context = response.get('context_evidence') or {}
        if context.get('issues') or context.get('compacted'):
            return False
        # Native terminal evidence, rather than absent usage, proves this narrow exception.
        if not invocation.supports_route(route):
            return False
        diagnostic = probe.get('provider_diagnostic') or {}
        if diagnostic and (diagnostic.get('source') != 'codex_rollout'
                           or diagnostic.get('thread_id') != response.get('id')
                           or diagnostic.get('codex_error_info') != 'context_window_exceeded'):
            return False
        capture = response[invocation.KEY]
        events = capture['native_rollout']
        terminals = [row['payload'] for row in events if row.get('type') == 'event_msg'
                     and row.get('payload', {}).get('type') == 'task_complete']
        if (len(terminals) != 1
                or (terminals[0].get('error') or {}).get('codex_error_info') != 'context_window_exceeded'):
            return False
        for row in events:
            payload = row.get('payload') or {}
            if row.get('type') not in ('session_meta', 'turn_context', 'response_item', 'event_msg'):
                return False
            if row.get('type') == 'response_item' and (
                    payload.get('role') == 'assistant' or payload.get('type') == 'reasoning'
                    or 'call' in payload.get('type', '')):
                return False
            if row.get('type') == 'event_msg' and payload.get('type') not in ('task_started', 'task_complete'):
                return False
        execution = response.get('execution') or {}
        types = execution.get('event_types') or []
        if (execution.get('timeout') is not False or execution.get('returncode') != 1
                or execution.get('malformed_line_digests') != [] or types.count('turn.started') != 1
                or any(kind not in ('thread.started', 'turn.started', 'error', 'turn.failed') for kind in types)
                or types.count('turn.failed') != 1 or probe.get('usage', {}).get('sends') != 1):
            return False
        usage = response.get('usage') or {}
        if (any(usage.get(key) not in (None, 0) for key in ('output_tokens', 'reasoning_output_tokens'))
                or (usage.get('output_tokens_details') or {}).get('reasoning_tokens') not in (None, 0)):
            return False
        # Both senders retain this exact placeholder when the native rollout has no assistant output.
        # Project it only after the refusal checks, then authenticate every other retained field unchanged.
        if response.get('output') == [dict(type='message', role='assistant', content=[dict(type='output_text', text='')])]:
            response = dict(response, output=[])
        return protocol.verify_route_context(artifacts, route, request, response, required=True)
    except (ResearchError, KeyError, TypeError, ValueError, AttributeError):
        return False


def _read_stored(artifacts, reference):
    """The stored JSON value of an artifact reference, or None when the reference is absent or cannot be read."""
    from .review_protocol import _read_json
    if reference is None:
        return None
    try:
        return _read_json(artifacts, reference)
    except (ResearchError, ValueError, TypeError, KeyError):
        return None


def list_unverified_reasons(artifacts, route, probe):
    """The codes of the checks that a probe record fails, in a fixed order, or ['unclassified']."""
    from .review_codex_invocation import KEY, read_turn_context
    from .review_codex_transport import read_route_effort
    reasons = []
    completed = probe.get('status') == 'completed'
    if not completed:
        reasons.append('call_incomplete')
    response = _read_stored(artifacts, probe.get('response'))
    response = response if isinstance(response, dict) else {}
    context = response.get('context_evidence')
    issues = context.get('issues') if isinstance(context, dict) else None
    if isinstance(issues, list):
        reasons.extend('context:' + str(issue) for issue in issues)
    capture = response.get(KEY)
    if isinstance(capture, dict):
        if 'error' in capture:
            reasons.append('context:rollout_unavailable')
        events = capture.get('native_rollout')
        turn = (read_turn_context(events) if isinstance(events, list)
                and all(isinstance(event, dict) and isinstance(event.get('payload'), dict)
                        for event in events) else None)
        if isinstance(turn, dict) and turn.get('model') != route['model']:
            reasons.append('context:turn_model')
        if isinstance(turn, dict) and turn.get('effort') != read_route_effort(route):
            reasons.append('context:turn_effort')
    request = _read_stored(artifacts, probe.get('request'))
    output = _read_stored(artifacts, probe.get('output'))
    controls = _read_stored(artifacts, probe.get('controls'))
    raw_output = response.get('output')
    raw_answers = [item for item in raw_output if isinstance(item, dict)] if isinstance(raw_output, list) else []
    if isinstance(controls, dict) and any(str(token) in json.dumps(value) for value in (request, output, raw_answers)
                                          if value is not None for token in controls.values()):
        reasons.append('excluded_control')
    positive = probe.get('positive_controls') or {}
    if completed and (not isinstance(output, dict) or output.get('excluded_controls') != []
                      or any(output.get(key) != positive.get(key) for key in ('allowed_control', 'evidence_control'))):
        reasons.append('control_mismatch')
    return reasons or ['unclassified']
