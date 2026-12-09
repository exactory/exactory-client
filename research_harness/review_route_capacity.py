"""Route size limits and measured task profiles, outside the pinned transport identity.

These are forecasts, never authentication inputs. A stored capacity plan must pin its own snapshot.
The calibrated token ratios are assumptions measured on the source records, not tokenizer guarantees.
"""
import base64
import copy
import heapq
import json
import math
import os
import struct
from typing import TYPE_CHECKING
from pathlib import Path
import tempfile
from . import review_transport as transport
from .review_capacity_evidence import (DEFAULT_PROBE_INPUT_TOKENS as DEFAULT_INPUT_TOKENS,
                                       describe_capacity_key, has_capacity_key, read_capacity_priors)
from .evidence import digest
from .errors import ResearchError
POLICY = 'exactory-route-capacity-policy-v1'
VERIFICATION_CALLS_PER_OVER_LIMIT = 20
VERIFICATION_POSITION_OVER_LIMIT = 1
VERIFICATION_MINIMUM_CALLS = 20
VERIFICATION_RECORDED_OUTPUT_LIMIT = 128000
VERIFICATION_SIZE_STOP_CODES = (
    'review_output_over_cap', 'review_input_too_large', 'review_timeout',
    'review_pending_delivery_over_plan', 'review_route_capacity_below_floor',
    'review_chain_projection_over_limit', 'review_response_too_large',
)
PROFILE_PROTOCOL = 'exactory-route-output-profile-v1'
PROFILE_ATTEMPT_LIMIT = 500
DEFAULT_INPUT_TOKENS = 150000
CLAUDE_CHARACTERS_PER_TOKEN = 1.36
CODEX_CHARACTERS_PER_TOKEN = 2.10
TOKEN_RATIO_MARGIN = 0.05
COUNT_CARRIED_STATE = True
FRAME_PROBE_EVIDENCE = (
    ('max', 'lists', 4, 4, ('Q1', 'Q3'), 0, 'no effect', 395305, 36127, None),
    ('max', 'record', 4, 4, ('Q1', 'Q3'), 0, 'effect', 587724, 36127, None),
    ('xhigh', 'lists', 2, 2, ('Q1', 'Q3'), 0, 'no effect', 395305, 36127, None),
    ('xhigh', 'record', 2, 2, ('Q1', 'Q3'), 0, 'effect', 587724, 36127, None),
)
FRAME_PROBE_SUMMARY_SHA256 = 'fd031720ed0e8becea9ce34045922339fc840b8753af744c421865759f633f9f'
FRAME_PROBE_FIELDS = (
    'effort',
    'part',
    'calls',
    'valid_observations',
    'quarters',
    'calls_left',
    'reading',
    'largest_text_characters',
    'largest_material_characters',
    'frame_limit',
)
CAPACITY_ADAPTERS = (
    'openai_responses_v1',
    'claude_cli_v1',
    'codex_cli_v1',
    'codex_cli_framed_v1',
    'codex_cli_visual_v1',
)
MEASUREMENT_DATE = '2026-11-13'
MEASUREMENT_SOURCE = '20261113110022-every-open-record-and-review-capacity'
CLAUDE_MODELS_URL = 'https://platform.claude.com/docs/en/models/overview'
CLAUDE_WINDOW_URL = 'https://code.claude.com/docs/en/model-config'
CLAUDE_OUTPUT_URL = 'https://code.claude.com/docs/en/env-vars'
OPENAI_MODELS_URL = 'https://developers.openai.com/api/docs/models/'
IMAGE_INPUTS_URL = 'https://developers.openai.com/api/docs/guides/images-vision'
PDF_INPUTS_URL = 'https://developers.openai.com/api/docs/guides/file-inputs'
BINARY_RULE_DATE = '2026-11-14'


def describe_binary_rules(route):
    """Report rules only for the documented adapter, model and input settings."""
    adapter = route['adapter']
    if adapter not in (transport.ADAPTER, 'codex_cli_visual_v1'):
        return 'unsupported'
    image = dict(input_limits={}, request_limits={}, token_rule=None,
                 estimate=dict(kind='estimate', source_record=MEASUREMENT_SOURCE,
                               largest_request_input_tokens=None))
    if adapter == 'codex_cli_visual_v1':
        image['input_limits'] = dict(
            bytes=_describe_limit(33554432, 'transport', file='research_harness/review_codex_visual_transport.py'),
            pixels=_describe_limit(16777216, 'transport', file='research_harness/review_codex_visual_transport.py'))
        # The API's billing rules do not document the Codex subscription backend.
        image['estimate'].update(largest_bytes=474410, largest_pixels=2236350,
                                 largest_request_bytes=6832558, largest_request_images=19,
                                 largest_request_input_tokens=364458,
                                 basis='whole_request_usage_including_text',
                                 tokens_per_image=364458 / 19,
                                 tokens_per_byte=364458 / 6832558,
                                 tokens_per_pixel=364458 / 41138674)
        return dict(image=image)
    if route['endpoint'] != 'https://api.openai.com/v1/responses':
        return dict(image=image, pdf=copy.deepcopy(image))
    image['request_limits'] = dict(bytes=_describe_limit(512000000, 'documented', url=IMAGE_INPUTS_URL, date=BINARY_RULE_DATE),
                                   count=_describe_limit(1500, 'documented', url=IMAGE_INPUTS_URL, date=BINARY_RULE_DATE))
    if route['endpoint'] == 'https://api.openai.com/v1/responses' and route['model'] == 'gpt-6-astra':
        image['input_limits']['processed_patches'] = _describe_limit(30000, 'documented', url=IMAGE_INPUTS_URL, date=BINARY_RULE_DATE)
        image['token_rule'] = dict(source='documented', url=IMAGE_INPUTS_URL, date=BINARY_RULE_DATE,
                                   rule='patch_budget', patch_pixels=32, multiplier=1.2,
                                   detail_budgets=dict(low=256, high=2500, original=30000, auto=30000),
                                   maximum_dimension=65535, rounding_margin_tokens=1)
    pdf = dict(input_limits=dict(bytes=_describe_limit(50000000, 'documented', url=PDF_INPUTS_URL,
                                                      exclusive=True, date=BINARY_RULE_DATE)),
               request_limits=dict(bytes=_describe_limit(50000000, 'documented', url=PDF_INPUTS_URL, date=BINARY_RULE_DATE)),
               token_rule=None, estimate=dict(kind='estimate', source_record=MEASUREMENT_SOURCE,
                                              largest_request_input_tokens=None))
    return dict(image=image, pdf=pdf)


def _read_binary_parts(route, request):
    if route['adapter'] == 'codex_cli_visual_v1':
        return [('image', row['data_url'], 'high') for row in request.get('exactory_image_inputs', [])]
    if route['adapter'] != transport.ADAPTER:
        return []
    return [('pdf' if part['type'] == 'input_file' else 'image',
             part.get('file_data') or part.get('image_url'), part.get('detail', 'auto'))
            for message in request['input'] if isinstance(message['content'], list)
            for part in message['content'] if part['type'] in ('input_file', 'input_image')]


def _measure_binary_parts(route, request, rules):
    measured = []
    for kind, url, detail in _read_binary_parts(route, request):
        rule = rules[kind]
        data = base64.b64decode(url.split(',', 1)[1]) if isinstance(url, str) and url.startswith('data:') else None
        values = dict(bytes=len(data) if data is not None else None)
        if data is not None and data.startswith(b'\x89PNG\r\n\x1a\n') and len(data) >= 24:
            width, height = struct.unpack('>II', data[16:24])
            values.update(width=width, height=height, pixels=width * height)
        token_rule = rule['token_rule']
        tokens = token_rule['tokens_upper'] if token_rule is not None and token_rule['rule'] == 'fixed_budget' else None
        if token_rule is not None and token_rule['rule'] == 'patch_budget' and detail in token_rule['detail_budgets'] and values.get('pixels'):
            # A full budget bounds any documented resizing; one extra token covers billing rounding.
            tokens = math.ceil(token_rule['detail_budgets'][detail] * token_rule['multiplier']) + token_rule['rounding_margin_tokens']
        if token_rule is not None and token_rule['rule'] == 'patch_budget' and detail in ('auto', 'original') and values.get('pixels'):
            scale = min(1, token_rule['maximum_dimension'] / max(width, height))
            patch = token_rule['patch_pixels']
            values['processed_patches'] = math.ceil(math.ceil(width * scale) / patch) * math.ceil(math.ceil(height * scale) / patch)
        over = any(values.get(name) is not None and
                   (values[name] >= limit['value'] if limit.get('exclusive') else values[name] > limit['value'])
                   for name, limit in rule['input_limits'].items())
        measured.append(dict(kind=kind, detail=detail, **values, tokens_upper=tokens,
                             token_rule=copy.deepcopy(token_rule), over_limit=over,
                             estimate=copy.deepcopy(rule['estimate'])))
    return measured
# API limits are documented; local Codex input room is established by verified sends.
MODEL_LIMITS = (
    ('claude-opus-5-5', 1000000, 967000, 128000, CLAUDE_MODELS_URL),
    ('claude-fable-5-2', 1000000, 967000, 128000, CLAUDE_MODELS_URL),
    (
        'claude-fable-5-1',
        1000000,
        967000,
        128000,
        'https://platform.claude.com/docs/en/models/fable-5-1/overview',
    ),
    ('claude-sonnet-5-5', 1000000, 967000, 128000, CLAUDE_MODELS_URL),
    ('gpt-6-astra', 1050000, 922000, 128000, OPENAI_MODELS_URL + 'gpt-6-astra'),
    ('gpt-6.1-sol', 1050000, 922000, 128000, OPENAI_MODELS_URL + 'gpt-6.1-sol'),
    ('gpt-6-luna', 1050000, 922000, 128000, OPENAI_MODELS_URL + 'gpt-6-luna'),
)
# Legacy D1 values remain available for calibration and reports, not as unkeyed admission.
VERIFIED_INPUT_TOKENS = tuple(
    (row['key']['adapter'], row['key']['model'], row['input_tokens'])
    for row in read_capacity_priors()
    if has_capacity_key(row) and row['key']['adapter'].startswith('codex_cli_')
)


def apply_token_ratio_margin(characters, input_tokens, *, margin=None):
    """Apply the pinned raw-measurement margin once, rounded down to hundredths."""
    percent = round((1 - (TOKEN_RATIO_MARGIN if margin is None else margin)) * 100)
    return (characters * percent // input_tokens) / 100


def measure_attempt_ratio(attempt, *, margin=None):
    usage = attempt.get('usage') or {}
    tokens, characters = usage.get('input_tokens'), usage.get('request_characters')
    if (usage.get('sends') == 1 and type(tokens) is int and tokens > 0
            and type(characters) is int and characters > 0):
        return apply_token_ratio_margin(characters, tokens, margin=margin)
    return None


def describe_route_class(route):
    from .review_codex_transport import read_route_effort
    adapter = route['adapter']
    effort = read_route_effort(route) if adapter.startswith('codex_cli_') else route['configuration'].get('effort') if adapter == 'claude_cli_v1' else None
    return dict(adapter=adapter, model=route['model'], effort=effort)


def _describe_limit(value, source, **evidence):
    return dict(value=value, source=source, **evidence)


def select_capacity_probe_size(records, route, request_tokens, *, artifacts=None):
    key = describe_capacity_key(route)
    probes = [row for row in records.get('review_route_probe', {}).values()
              if key is not None and 'capacity' in row and describe_capacity_key(records['review_route'][row['route_id']]) == describe_capacity_key(route)]
    last = max(probes, key=lambda row: row['recorded_revision'], default=None)
    if last is not None:
        reservation = describe_route_capacity(route, records=records, artifacts=artifacts)['input_tokens']['output_reservation_tokens']
        return request_tokens + reservation if last.get('capacity_verified') else max(1, last['capacity']['input_tokens'] // 2)
    return describe_route_capacity(route, records=records, artifacts=artifacts)['capacity_evidence']['probe_input_tokens']


def describe_floor_probe_tokens(records, artifacts, route, floor):
    """The input tokens of a capacity probe of the route after which an admission that stopped at the floor `floor`
    (its room and its minimum) has the request room that it lacked, or None where a probe cannot raise that room: the
    admission stopped at another room than the request text of the route, or the input limit of the route is no
    observation of a probe."""
    limits = describe_route_capacity(route, records=records, artifacts=artifacts)
    text = limits['input_text_characters']
    if floor.get('room') != text['value'] or limits['input_tokens']['source'] not in ('observed', 'default'):
        return None
    tokens = math.ceil(floor['minimum'] / (text['characters_per_token'] or 1))
    return describe_capacity_probe_offer(records, artifacts, route,
        dict(tokens_upper=tokens, characters=floor.get('frame_maximum_characters', 0)))['input_tokens']


def build_capacity_probe_request(route, prompt, packet, tokens):
    """Fill only evidence, keeping both controls in the unchanged three-member packet."""
    from .errors import ResearchError
    if route['adapter'] == 'codex_cli_visual_v1':
        raise ResearchError('invalid_review_capacity_probe', 'A capacity probe cannot run on the visual route. Probe a route with a text adapter.')
    pattern = 'capacity!probe:0123;'
    def build(size, use_utf8=False):
        # Four-byte code points and a one-code-point tail represent each byte size exactly.
        packet['evidence'] = ('🧪' * (size // 4) + ('', '!', 'é', '界')[size % 4] if use_utf8 else
            (pattern * ((size + len(pattern) - 1) // len(pattern)))[:size])
        request = transport.request_body(route, prompt, packet)
        return request, measure_request(route, request)
    _, empty = build(0)
    limit = describe_route_capacity(route)['input_characters']['value']
    room = max(0, limit - empty['characters']) if limit is not None else tokens * 3
    for use_utf8 in (False, True):
        low, high = 0, min(room * (4 if use_utf8 else 1), tokens * (4 if use_utf8 else 3))
        while low <= high:
            middle = (low + high) // 2
            try:
                request, measure = build(middle, use_utf8)
            except ResearchError as error:
                if error.code != 'review_input_too_large':
                    raise
                high = middle - 1
                continue
            if limit is not None and measure['characters'] > limit:
                high = middle - 1
            elif measure['tokens_upper'] == tokens:
                return request
            elif measure['tokens_upper'] < tokens:
                low = middle + 1
            else:
                high = middle - 1
    raise ResearchError('invalid_review_capacity_probe', 'The transport of this route cannot build a probe request of this input size. Request another size.',
                        dict(input_tokens=tokens, character_limit=limit))


def _matching_capacity_probes(records, route):
    key = describe_capacity_key(route)
    return [row for row in records.get('review_route_probe', {}).values()
            if key is not None and row.get('route_id') in records.get('review_route', {})
            and describe_capacity_key(records['review_route'][row['route_id']]) == key
            and (row.get('capacity_evidence') or {}).get('key', key) == key]


def _probe_padding(route, request):
    """Separate the stored padding form and frame measure without rebuilding history."""
    from .review_excerpts import read_sent_packet
    packet = read_sent_packet(request)
    if not isinstance(packet, dict) or not isinstance(packet.get('evidence'), str):
        return None
    form = 'utf8' if any(ord(char) > 127 for char in packet['evidence']) else 'ascii'
    empty = copy.deepcopy(packet)
    empty['evidence'] = ''
    frame = transport.request_body(route, request['instructions'], empty)
    measure = measure_request(route, request)
    empty_measure = measure_request(route, frame)
    measured = measure['tokens_upper']
    frame_measure = empty_measure['tokens_upper']
    # A UTF-8 request uses the byte measure even when its empty frame is ASCII.
    if measure['measure'] == 'bytes':
        frame_measure = empty_measure['utf8_bytes']
    return dict(form=form, measure=measured, frame=frame_measure, basis=measure['measure'])


def _describe_probe_scaling(records, artifacts, route, request, tokens):
    current = _probe_padding(route, request)
    result = dict(measure_tokens=tokens, calibrated=False, padding_form=current['form'],
                  calibration_id=None, frame_probe_id=None, margin_basis='initial_empirical_allowance')
    if artifacts is None:
        return result
    probes = sorted(_matching_capacity_probes(records, route), key=lambda row: row['recorded_revision'], reverse=True)
    frame = None
    from .review_excerpts import read_sent_packet
    for row in probes:
        if ('capacity' in row or not row.get('capacity_evidence') or not row.get('request')
                or type((row.get('usage') or {}).get('input_tokens')) is not int
                or row['usage']['input_tokens'] <= 0):
            continue
        try:
            frame_request = json.loads(artifacts.read(row['request']))
            frame_packet = read_sent_packet(frame_request)
            if (frame_request['instructions'] == request['instructions']
                    and isinstance(frame_packet, dict)
                    and set(frame_packet) == {'allowed_control', 'evidence_control', 'evidence'}
                    and frame_packet['evidence'] == 'Both control strings are permitted primary evidence.'
                    and all(isinstance(frame_packet[key], str) and len(frame_packet[key]) == 32
                            for key in ('allowed_control', 'evidence_control'))):
                frame = row
                break
        except (ResearchError, KeyError, TypeError, ValueError):
            continue
    for previous in probes:
        actual = (previous.get('usage') or {}).get('input_tokens')
        if not previous.get('capacity_verified') or type(actual) is not int or actual <= 0 or not previous.get('request'):
            continue
        try:
            measured = _probe_padding(route, json.loads(artifacts.read(previous['request'])))
        except (KeyError, TypeError, ValueError, ResearchError):
            continue
        if measured is None or any(measured[name] != current[name] for name in ('form', 'basis')):
            continue
        result['calibration_id'] = previous['id']
        if frame is not None and actual > frame['usage']['input_tokens'] and measured['measure'] > measured['frame']:
            estimate = frame['usage']['input_tokens']
            result.update(measure_tokens=current['frame'] + math.ceil(
                max(0, tokens - estimate) * (measured['measure'] - measured['frame']) / (actual - estimate)),
                calibrated=True, frame_probe_id=frame['id'], frame_estimate_tokens=estimate,
                margin_basis='same_key_same_form_with_frame_estimate')
        else:
            # Without a compatible frame observation this is a calibration hint.
            result['measure_tokens'] = math.ceil(tokens * measured['measure'] / actual)
        return result
    return result


def prepare_capacity_probe_request(records, artifacts, route, prompt, packet, target_tokens):
    """Prepare the exact prospective send and report the limits of its calibration."""
    request = build_capacity_probe_request(route, prompt, copy.deepcopy(packet), target_tokens)
    sizing = _describe_probe_scaling(records, artifacts, route, request, target_tokens)
    if sizing['measure_tokens'] != target_tokens:
        scaled = build_capacity_probe_request(route, prompt, copy.deepcopy(packet), sizing['measure_tokens'])
        scaled_padding, initial_padding = _probe_padding(route, scaled), _probe_padding(route, request)
        if all(scaled_padding[name] == initial_padding[name] for name in ('form', 'basis')):
            request = scaled
        else:
            sizing.update(measure_tokens=target_tokens, calibrated=False, calibration_id=None,
                          frame_probe_id=None, margin_basis='padding_form_changed')
    sizing['target_tokens'] = target_tokens
    return request, sizing


def scale_capacity_probe_size(records, artifacts, route, tokens):
    """Use the same form-aware prospective preparation as planning and dispatch."""
    from .review_protocol import build_probe_prompt
    _, sizing = prepare_capacity_probe_request(records, artifacts, route, build_probe_prompt(route),
        dict(allowed_control='a' * 32, evidence_control='b' * 32, evidence=''), tokens)
    return sizing['measure_tokens']


def _describe_probe_margin(probes, artifacts, route, form):
    margin = 32 if route['adapter'] == 'claude_cli_v1' else 0
    basis = dict(initial_tokens=margin, shortfall_probe_id=None, padding_form=form)
    if route['adapter'] != 'claude_cli_v1' or artifacts is None:
        return margin, basis
    from .review_protocol import _read_json
    for row in probes:
        actual = (row.get('usage') or {}).get('input_tokens')
        if not row.get('capacity_verified') or type(actual) is not int or not row.get('request'):
            continue
        previous = _probe_padding(route, _read_json(artifacts, row['request']))
        if previous and previous['form'] == form:
            shortfall = row['capacity']['input_tokens'] - actual
            unit = 3 if form == 'utf8' else 1
            if shortfall + unit > margin:
                margin = shortfall + unit
                basis = dict(initial_tokens=32, shortfall_probe_id=row['id'],
                    observed_shortfall_tokens=shortfall, padding_unit_tokens=unit, padding_form=form)
    return margin, basis


def describe_capacity_probe_offer(records, artifacts, route, measure):
    """Describe one buildable recovery or calibration, with no writes or sends."""
    from .review_protocol import build_probe_prompt
    from .evaluation import Evaluation
    if artifacts is not None:
        artifacts = Evaluation.of(records, artifacts)
    limits = describe_route_capacity(route, records=records, artifacts=artifacts)
    reservation = limits['input_tokens']['output_reservation_tokens']
    documented = limits['input_limits']['documented']
    ceiling = documented['value'] if documented else None
    needed = measure.get('tokens_upper')
    margin = 32 if route['adapter'] == 'claude_cli_v1' else 0
    offer = dict(kind='unavailable', input_tokens=None, required_input_tokens=needed or 0,
                 reservation_tokens=reservation, margin_tokens=margin, documented_limit=ceiling,
                 reason='not_input_capacity', margin_basis=dict(initial_tokens=margin, shortfall_probe_id=None))
    if type(needed) is not int or needed <= 0 or measure.get('binary_inputs'):
        return offer
    if needed <= limits['input_tokens']['value']:
        sources = limits['capacity_evidence']['evidence']
        same_key = bool(sources) and all(row['key'] == limits['capacity_evidence']['key'] for row in sources)
        return dict(offer, reason='matching_measurement' if same_key else 'request_already_admitted',
                    input_limit=limits['input_tokens']['value'])
    if route['adapter'] == 'codex_cli_visual_v1':
        return dict(offer, reason='visual_route')
    character_limit = limits['input_characters']['value']
    if character_limit is not None and measure.get('characters', 0) > character_limit:
        return dict(offer, reason='character_limit')
    if ceiling is not None and needed > ceiling:
        return dict(offer, reason='documented_limit')
    target = select_capacity_probe_size(records, route, needed, artifacts=artifacts)
    probes = _matching_capacity_probes(records, route)
    # Shortfalls are empirical, and only the same padding form can enlarge the allowance.
    packet = dict(allowed_control='a' * 32, evidence_control='b' * 32, evidence='')
    try:
        trial = build_capacity_probe_request(route, build_probe_prompt(route), copy.deepcopy(packet), target)
        form = _probe_padding(route, trial)['form']
        margin, basis = _describe_probe_margin(probes, artifacts, route, form)
        offer = dict(offer, margin_tokens=margin, margin_basis=basis)
        required = needed + reservation + margin
        sized = [row for row in probes if 'capacity' in row]
        latest = max(sized, key=lambda row: row['recorded_revision'], default=None)
        if latest is None or latest.get('capacity_verified'):
            target = required if latest is not None else max(target, required)
        request, sizing = prepare_capacity_probe_request(records, artifacts, route, build_probe_prompt(route), packet, target)
        if sizing['padding_form'] != form:
            form = sizing['padding_form']
            margin, basis = _describe_probe_margin(probes, artifacts, route, form)
            offer = dict(offer, margin_tokens=margin, margin_basis=basis)
            required = needed + reservation + margin
            if latest is None or latest.get('capacity_verified'):
                target = required if latest is not None else max(target, required)
            request, sizing = prepare_capacity_probe_request(records, artifacts, route, build_probe_prompt(route), packet, target)
            if sizing['padding_form'] != form:
                sizing.update(calibrated=False, margin_basis='padding_form_changed')
    except (ResearchError, KeyError, TypeError, ValueError) as error:
        return dict(offer, reason='probe_unavailable', code=getattr(error, 'code', 'retained_evidence_unavailable'),
                    requested_input_tokens=target, message=getattr(error, 'message', str(error)),
                    details=getattr(error, 'details', None))
    if target <= limits['input_tokens']['value'] + reservation:
        return dict(offer, reason='calibration_cannot_raise_bound', margin_tokens=margin)
    from .review_probe_reasons import is_non_generating_capacity_refusal
    refused = [row['capacity']['input_tokens'] for row in probes if 'capacity' in row
               and is_non_generating_capacity_refusal(artifacts, records['review_route'][row['route_id']], row)]
    recovery = sizing['calibrated'] and target >= required and not any(target >= size for size in refused)
    if refused and target >= min(refused):
        return dict(offer, reason='previous_size_refusal', margin_tokens=margin)
    return dict(offer, kind='recovery' if recovery else 'calibration', input_tokens=target,
                required_input_tokens=required, margin_tokens=margin,
                reason='calibrated_recovery' if recovery else 'capacity_calibration', sizing=sizing)


def describe_capacity_probe_message(offer):
    """Use the approved capacity text for the prospective offer."""
    if offer['kind'] == 'recovery':
        return ('This probe targets at least {required_input_tokens} provider input tokens, including '
                '{reservation_tokens} tokens reserved for output and a planning margin of {margin_tokens} '
                'tokens. Only the verified provider count can raise the route limit. After the probe, '
                'run the stopped command again with --check.').format(**offer)
    if offer['kind'] == 'calibration':
        return ('This is a capacity calibration probe. It may not clear this stop. Use its verified provider '
                'count and the reported sizing details to calculate the next step.')
    if offer['reason'] == 'matching_measurement':
        return ('A successful measurement under the same execution key already provides {input_limit} '
                'admitted input tokens. Recheck the stopped operation. This measurement does not establish '
                'independent context for another route.').format(**offer)
    if offer['reason'] == 'request_already_admitted':
        return ('The current admission already covers this request. Recheck the stopped operation. '
                'The capacity evidence records its scope separately from independent route context.')
    if offer['reason'] == 'documented_limit':
        return ('No capacity probe can clear this stop within the known route limits. The request needs '
                '{required_input_tokens} input tokens; the documented admitted limit is {documented_limit}. '
                'Follow one of the other listed steps.').format(**offer)
    return 'No useful capacity probe is available. Follow one of the other listed steps.'


def describe_probe_recovery(records, artifacts, route, probe):
    """Project current capacity and independent context outside an immutable receipt."""
    from . import review_protocol as protocol
    from .evaluation import Evaluation
    artifacts = Evaluation.of(records, artifacts)
    limits = describe_route_capacity(route, records=records, artifacts=artifacts)
    state = protocol.route_state(records, artifacts, route['id'])
    tokens = (probe.get('capacity') or {}).get('input_tokens')
    reservation = limits['input_tokens']['output_reservation_tokens']
    required = max(1, (tokens or reservation + 1) - reservation)
    offer = describe_capacity_probe_offer(records, artifacts, route, dict(tokens_upper=required, characters=0))
    result = dict(route_context=state, route_capacity=limits, offer=offer,
                  failed_probe_capacity_credit=0)
    from .review_probe_reasons import is_non_generating_capacity_refusal
    preserved = is_non_generating_capacity_refusal(artifacts, route, probe)
    result.update(context_preserved=preserved, message=describe_capacity_probe_message(offer),
        context_message=(
            "This authenticated refusal occurred before generation and does not change the route's previous "
            'context verification. It does not verify a route that was previously unverified.' if preserved else
            'This failure does not meet every condition for preserving prior context verification. It adds no '
            'context-verification credit. Follow the reported route status and any required '
            'context-verification step.'))
    if state['context_status'] != 'verified_for_route':
        result['context_step'] = dict(command='review-probe', payload=dict(route_id=route['id']), chooses=['id'])
    if offer['input_tokens'] is not None:
        result['payload'] = dict(route_id=route['id'], capacity=dict(input_tokens=offer['input_tokens']))
        result['chooses'] = ['id']
    return result


def describe_route_capacity(route, profile=None, *, records=None, artifacts=None):
    """Keep input-evidence keys separate from the class of the output profile."""
    from . import review_capacity_evidence
    adapter, config = route['adapter'], route['configuration']
    provider_prefix = 'claude-' if adapter == 'claude_cli_v1' else 'gpt-'
    model = next((row for row in MODEL_LIMITS if row[0] == route['model']
                  and row[0].startswith(provider_prefix)), None)
    output = min(config['max_output_tokens'], model[3] if model else 128000) if adapter == 'claude_cli_v1' else config['max_output_tokens']
    output_limit = _describe_limit(output, 'route_configuration', field='max_output_tokens')
    if adapter == 'claude_cli_v1' and config['max_output_tokens'] >= output:
        output_limit = _describe_limit(output, 'documented', url=model[4] if model else CLAUDE_OUTPUT_URL, date=MEASUREMENT_DATE)
    threshold_models = tuple(row[0] for row in MODEL_LIMITS if row[2] == model[2]) if adapter == 'claude_cli_v1' and model is not None else ()
    evidence = review_capacity_evidence.read_capacity_evidence(route, {} if records is None else records, artifacts=artifacts,
                                                               threshold_models=threshold_models, reservation=output)
    observed = _describe_limit(evidence['input_tokens'], 'observed', key=evidence['key'], evidence=evidence['evidence'],
                               source_record=MEASUREMENT_SOURCE, date=MEASUREMENT_DATE)
    documented = None
    if adapter == 'claude_cli_v1':
        from .review_claude_transport import INPUT_LIMIT_CHARACTERS
        characters = _describe_limit(INPUT_LIMIT_CHARACTERS, 'transport', file='research_harness/review_claude_transport.py', constant='INPUT_LIMIT_CHARACTERS')
        if model is not None:
            documented = _describe_limit(max(0, model[2] - output), 'documented', threshold=model[2], url=CLAUDE_WINDOW_URL, date=MEASUREMENT_DATE)
            tokens = dict(observed if observed['value'] <= documented['value'] else documented)
        else:
            tokens = dict(observed) if evidence.get('verified_capacity_probe') else _describe_limit(
                max(0, 200000 - output), 'default', url=CLAUDE_WINDOW_URL, date=MEASUREMENT_DATE)
    elif adapter in transport.LOCAL_ADAPTERS:
        if adapter == 'codex_cli_visual_v1':
            from .review_codex_visual_transport import MAX_USER_TEXT
            characters = _describe_limit(MAX_USER_TEXT, 'transport', file='research_harness/review_codex_visual_transport.py', constant='MAX_USER_TEXT')
        else:
            characters = _describe_limit(transport.CODEX_INPUT_LIMIT_CHARS, 'transport', file='research_harness/review_transport.py', constant='CODEX_INPUT_LIMIT_CHARS')
        tokens = dict(observed)
    else:
        characters = _describe_limit(None, 'transport', file='research_harness/review_transport.py')
        if model is not None:
            documented = _describe_limit(max(0, min(model[2] or model[1], model[1] - output)), 'documented', url=model[4], date=MEASUREMENT_DATE)
            tokens = dict(documented)
        else:
            tokens = dict(observed)
    reservation_basis = 'compaction_threshold' if adapter == 'claude_cli_v1' and model is not None else 'model_window' if tokens['source'] == 'documented' else 'verified_input' if tokens['source'] == 'observed' else 'adapter_default'
    if evidence.get('verified_capacity_probe'):
        tokens['probe_id'] = evidence['verified_capacity_probe']['id']
    tokens.update(output_reservation_tokens=output, reservation_basis=reservation_basis)
    calibrated = model is not None and (adapter == 'claude_cli_v1' or any((name, name_model) == (adapter, route['model']) for name, name_model, _ in VERIFIED_INPUT_TOKENS))
    if (adapter.startswith('codex_cli_') and not calibrated and tokens['source'] == 'observed'
            and characters['value'] is not None and evidence['key'] is not None):
        # Without a characters-per-token ratio no probe can be built for a number of provider tokens; the largest
        # request of the transport needs no ratio and gives the largest limit that the transport can reach. The rule
        # holds for the Codex adapters, whose route records of earlier releases are stale, so the capacity snapshot of
        # a chain on a current route record of an earlier release keeps its bytes.
        evidence['probe_input_tokens'] = characters['value']
    ratio = CLAUDE_CHARACTERS_PER_TOKEN if adapter == 'claude_cli_v1' else CODEX_CHARACTERS_PER_TOKEN
    return dict(protocol=POLICY, listed=model is not None, route_class=describe_route_class(route),
                input_text_characters=_describe_limit(math.floor(tokens['value'] * ratio) if calibrated else tokens['value'], 'estimated',
                                                      characters_per_token=ratio if calibrated else None, margin=TOKEN_RATIO_MARGIN if calibrated else None),
                input_characters=characters, input_tokens=tokens, input_limits=dict(documented=documented, observed=observed),
                capacity_evidence=evidence, output_tokens=output_limit, effort=describe_route_class(route)['effort'],
                request_measure='calibrated' if calibrated else 'bytes', provider_enforces_output=not adapter.startswith('codex_cli_'),
                binary_inputs=describe_binary_rules(route),
                raises_capacity=['Add documented model limits with their URLs.', 'Record a verified capacity probe under this execution key to raise its observed input limit.'])


def _read_text_parts(content):
    if isinstance(content, str):
        return content
    return ''.join(
        (part['text'] for part in content if part.get('type') in ('input_text', 'output_text', 'text')),
    )


def measure_request(route, request, profile=None, *, records=None, artifacts=None):
    """Bound the exact text and every binary input in the same request."""
    capacity = describe_route_capacity(route, profile, records=records, artifacts=artifacts)
    binaries = _measure_binary_parts(route, request, capacity['binary_inputs'])
    adapter = transport._local_adapter(route)
    representation = 'adapter_packet_text' if adapter is not None else 'serialized_request'
    native_images = None
    if route['adapter'] == 'codex_cli_visual_v1':
        from . import review_codex_transport as codex
        environment = codex.clean_environment(os.environ)
        directory = Path(environment.get('TMPDIR') or tempfile.gettempdir()).resolve() / ('review-visual-' + 'x' * 8)
        native_images = len(binaries)
        packet = adapter.packet_text(request) + ''.join(
            ('<image name=[Image #' + str(index) + '] path="' + str(directory / ('image-' + str(index).zfill(3) + '.png')) + '"></image>' for index in range(1, native_images + 1)),
        )
        representation = 'native_user_text'
    elif adapter is not None:
        packet = adapter.packet_text(request)
    else:
        packet = ''.join((_read_text_parts(item['content']) for item in request['input']))
    characters = len(packet) if adapter is not None else len(json.dumps(request, sort_keys=True, ensure_ascii=False))
    text = request.get('instructions', '') + packet
    non_ascii_share = (len(text) - len(text.encode('ascii', errors='ignore'))) / max(1, len(text))
    calibrated = capacity['request_measure'] == 'calibrated' and non_ascii_share <= 0.05
    utf8_bytes = len(text.encode('utf-8'))
    ratio = CLAUDE_CHARACTERS_PER_TOKEN if route['adapter'] == 'claude_cli_v1' else CODEX_CHARACTERS_PER_TOKEN
    tokens_upper = math.ceil(len(text) / ratio) if calibrated else utf8_bytes
    limit = capacity['input_characters']['value']
    result = dict(
        characters=characters,
        text_characters=len(text),
        utf8_bytes=utf8_bytes,
        non_ascii_share=non_ascii_share,
        tokens_upper=tokens_upper,
        measure='calibrated' if calibrated else 'bytes',
        character_limit=limit,
        token_limit=capacity['input_tokens']['value'],
        representation=representation,
        binary_inputs=binaries,
        text_tokens_upper=tokens_upper,
        binary_tokens_upper=0,
        output_reservation_tokens=capacity['input_tokens']['output_reservation_tokens'],
        token_estimate=True,
        ratio_margin=TOKEN_RATIO_MARGIN if calibrated else None,
        characters_per_token=ratio if calibrated else None,
        fits=(limit is None or characters <= limit) and tokens_upper <= capacity['input_tokens']['value'],
    )
    if native_images is not None:
        result['native_images'] = native_images
    reason = None
    if binaries:
        for kind, rule in capacity['binary_inputs'].items():
            selected = [row for row in binaries if row['kind'] == kind]
            if not selected:
                continue
            totals = dict(count=len(selected), bytes=sum(row['bytes'] or 0 for row in selected))
            if kind == 'image' and route['adapter'] == transport.ADAPTER:
                totals['bytes'] = len(json.dumps(request, ensure_ascii=False).encode('utf-8'))
            if any(totals[name] > limit['value'] for name, limit in rule['request_limits'].items()):
                reason = 'binary_input_over_measure'
        if any(row['over_limit'] for row in binaries):
            reason = 'binary_input_over_measure'
        unknown = any(row['tokens_upper'] is None for row in binaries)
        result['binary_tokens_upper'] = None if unknown else sum(row['tokens_upper'] for row in binaries)
        result['tokens_upper'] = None if unknown else tokens_upper + result['binary_tokens_upper']
        if unknown:
            reason = reason or 'binary_input_without_bound'
        elif result['tokens_upper'] > result['token_limit']:
            reason = reason or 'binary_input_over_measure'
    if reason is not None:
        result.update(fits=False, reason=reason)
    return result


def fits_route(records, artifacts, route, request):
    """Measure the request against its route's input limits.

    Admission also checks bodies without a text form and honors recorded reading protocols.
    """
    return measure_request(route, request, records=records, artifacts=artifacts)['fits']


def can_send_ordinary_packet(records, artifacts, route, packet, request):
    from .review_problem_parts import preserves_ordinary_packet
    return (fits_route(records, artifacts, route, request)
            and preserves_ordinary_packet(artifacts, packet, request))


CAPACITY_STOP_MESSAGE = ('The selected route cannot deliver this review; the details give the reason. '
                         'Take a listed next step when the owner authorizes it.')
UNSERVED_REVIEW_MESSAGE = ('No verified route of this record serves this review. '
                          'It is outside the solved part of the harness on these routes.')
CAPACITY_OWNER_DECISION = 'Whether to authorize a listed recovery step or leave this review outside the solved part.'
UNSOLVED_REVIEW_ITEMS = (
    ('https_parts', 'https-series', 'Delivery in parts on the HTTPS route.'),
    ('binary_inputs', 'visual-series', 'Binary inputs whose tokens have no documented bound, or that exceed the limits of one request.'),
    ('body_without_text_form', 'visual-series', 'An evidence body without a text form that is larger than one read turn.'),
    ('staged_scale', None, 'A staged review above its supported scale; the slot retains its ordinary delivery.'),
)


def describe_unsolved_reviews():
    from .review_protocol import ROLES
    from . import openness_reading as reading
    result = {role: [dict(reason=reason, unit=unit, message=message)
                     for reason, unit, message in UNSOLVED_REVIEW_ITEMS] for role in ROLES}
    for role in ('manuscript', 'standalone'):
        result[role].append(dict(reason='no_parts_delivery', unit='paper-series',
                                 message='This role has no delivery in parts.'))
    if reading.MATH_PROTOCOL_V2 not in reading.NEW_MATH_CHAIN_PROTOCOLS:
        result['native_math'].append(dict(reason='math_reading_v1', unit='reading-math-v2',
                                          message='The math reading protocol v1 can outgrow the input limit of the route on its final turn.'))
    return result


def _can_deliver_parts(assignment, packet, route):
    from .review_parts_roles import find_adapter
    return (route['adapter'] in ('claude_cli_v1', 'codex_cli_v1', 'codex_cli_framed_v1')
            and find_adapter(assignment, packet) is not None)


def _build_serving_parts(records, artifacts, assignment, route, packet, prompt, history=()):
    from . import review_parts, review_prompt_paragraphs, review_protocol
    from .review_staged_protocol import ControllerArtifacts
    staged = ControllerArtifacts(artifacts)
    parameters = prompt.get('parameters', {})
    base = dict(orchestration=parameters.get('orchestration'), repair=bool(parameters.get('context_repair')),
                excerpts='reviewer_excerpts' in parameters,
                common_version=review_protocol.find_common_prompt_version(prompt))
    base.update(review_prompt_paragraphs.read_paragraph_parameters(prompt))
    if assignment['role'] in ('bar', 'slate', 'result'):
        base['excerpts'] = True
    planned = review_parts.prepare_packet(records, staged, dict(assignment, route_id=route['id']),
        route, copy.deepcopy(packet), prompt, history,
        base_prompt_parameters=base, serving_trial=True)
    if review_parts.find_kind(planned) is None:
        return None
    take_capacity_request(planned)
    turn_prompt = review_parts.build_packet_prompt(assignment['role'], base, planned)
    return transport.request_body(route, turn_prompt['text'], planned, [])



def _build_serving_repair(records, artifacts, assignment, parent, route, *, repair_plan=None):
    """Measure the reassessment that the preserved-slot steps will create, with buffered writes."""
    from . import review_context_repair as repair_context, review_protocol, review_parts, review_parts_repair
    from .evaluation import Evaluation
    from .review_staged_protocol import ControllerArtifacts
    from .review_delivery_notice import prepare_notice
    from .review_plan_steps import CAPACITY_ROUTE_RETIRE_REASON
    if parent.get('staged_review'):
        return None
    prospective, event = records, None
    if repair_plan is None or repair_plan['cause'] is None:
        event = dict(id='capacity-retirement', assignment_id=parent['id'], kind='route_retired',
                     source='owner', reason=CAPACITY_ROUTE_RETIRE_REASON, evidence=[],
                     recorded_revision=max((row['recorded_revision']
                         for row in records.get('review_context_event', {}).values()), default=parent['recorded_revision']) + 1)
        prospective = dict(records, review_context_event=dict(records.get('review_context_event', {}),
                            **{event['id']: event}))
    staged = Evaluation.of(prospective, ControllerArtifacts(artifacts))
    chain = (repair_context._exposure_lineage(prospective, parent) if repair_plan is None
             else repair_plan['lineage'])
    roles = repair_context.ROLES + ('adjudicator',)
    scientific = repair_context.collect_scientific_history(prospective, staged, chain, roles)
    state = review_protocol.assignment_state(prospective, staged, parent['id'])
    if repair_plan is None:
        events = repair_context.cause_events(prospective, {row['id'] for row in chain})
    else:
        events = repair_plan['events'] + ([event] if event is not None else [])
    repair = dict(predecessor=parent, slot_id=repair_context.slot_id(prospective, parent),
        packet=next(row['packet'] for row in scientific if row['assignment_id'] == parent['id']),
        predecessor_binding=repair_context.bind_predecessor(prospective, parent, state, scientific),
        historical_reviews=repair_context._reviews(prospective, {row['id'] for row in chain if row['role'] == parent['role']}),
        scientific_history=scientific, event_ids=[row['id'] for row in events], probe_id='capacity-probe',
        cause=[{key: row[key] for key in ('id', 'kind', 'source', 'reason')} for row in events])
    value = dict(parent, id=assignment['id'], route_id=route['id'], context={})
    if 'subject' in assignment:
        value['subject'] = assignment['subject']
    with transport.text_only_delivery(route['adapter'] in transport.TEXT_ONLY_ADAPTERS):
        packet = review_protocol._repair_packet(prospective, staged, value, repair)
    packet = review_protocol.prepare_capacity_notice(prospective, route, parent['role'], packet)
    parameters = review_protocol.assignment_prompt_parameters(value, packet,
        problem=value.get('subject', {}).get('kind') == 'problem')
    prompt = review_protocol.canonical_prompt(parent['role'], **parameters)
    packet = review_parts_repair.prepare_packet(prospective, staged, value, route, packet, prompt, [],
        base_prompt_parameters=parameters, slot_id=repair['slot_id'], repair=repair, head=parent)
    if review_parts.find_kind(packet) is not None:
        prompt = review_parts.build_packet_prompt(parent['role'], parameters, packet)
    packet, prompt = review_protocol.apply_planned_capacity_notice(prospective, route, parent['role'], packet, prompt)
    take_capacity_request(packet)
    packet, prompt, history = prepare_notice(prospective, staged, route,
        dict(value, session_id=value['id'], history_assignment_id=None), packet, prompt, [])
    return transport.request_body(route, prompt['text'], packet, history)


# The id and the reviewer of the trial of a new entry that a capacity answer names; the trial records nothing.
NEW_ENTRY_TRIAL_ID = 'capacity-new-entry-trial'


def find_serving_routes(records, role, packet, *, artifacts, assignment, prompt, history=(),
                        exclude_route=None, repair_plan=None, trial_assignment=None, public_assignment=None):
    """List verified routes for this role and input without sending or changing a record.

    With trial_assignment, a route serves only when the trial prepares the public assignment there, and an
    answer that needs a step that has not happened yet is kept in repair_plan['conditional_routes']."""
    from collections import ChainMap
    from .errors import ResearchError
    from .review_protocol import route_state, retired_routes, canonical_prompt, _require_route_runtime
    from .review_excerpts import read_sent_packet
    from .review_problem_parts import preserves_ordinary_packet
    from .review_plan_steps import (describe_capacity_assignment, describe_capacity_repair, describe_new_entry_steps,
        find_capacity_repair_binding, find_capacity_repair_probe, reconcile_capacity_routes)
    from . import review_parts, review_parts_slate
    result = []
    prompt_record = prompt if isinstance(prompt, dict) else dict(canonical_prompt(role), text=prompt)
    projected = review_parts.find_kind(packet) is not None
    slate = not projected and review_parts_slate.applies(assignment, packet)
    if not slate and _find_body_without_text(records, packet) is not None:
        return result
    if repair_plan is None:
        repair_plan = describe_capacity_repair(records, artifacts, assignment, packet)
    parent, cause = repair_plan['parent'], repair_plan['cause']
    public_assignment = assignment if public_assignment is None else public_assignment
    context = assignment.get('context', {})
    bound_repair = parent is not None and bool(find_capacity_repair_binding(assignment, parent))
    continuation = context.get('prior_assignment_id') is not None
    continued_slate_series = continuation and role == 'slate' and parent is not None and (
        parent.get(review_parts.KEY, {}).get('adapter') == 'problem_slate')
    # A problem review, a first entry and a running slate series try the public payload itself on each route.
    direct_entry = not bound_repair and (parent is None or continued_slate_series
                                         or packet.get('subject', {}).get('kind') == 'problem')
    retired = retired_routes(records)
    visual = bool(packet.get('visual_source_delivery') or packet.get('visual_context_repair'))
    for route in records.get('review_route', {}).values():
        route_id = route['id']
        if route_id in retired:
            continue
        if continued_slate_series and route_id != parent['route_id']:
            continue
        if visual and route['adapter'] != 'codex_cli_visual_v1':
            continue
        state = route_state(records, artifacts, route_id)
        if state['context_status'] != 'verified_for_route':
            continue
        try:
            _require_route_runtime(route)
        except ResearchError:
            continue
        try:
            if trial_assignment is not None:
                if direct_entry and route_id != exclude_route:
                    payload = describe_capacity_assignment(records, artifacts, public_assignment, route_id)['payload']
                    try:
                        result.append(dict(route_id=route_id, **trial_assignment(payload)))
                        continue
                    except ResearchError:
                        pass
                if parent is None or continued_slate_series:
                    continue
                if 1 in repair_plan['numbers']:
                    if cause is None and route_id == parent['route_id']:
                        continue
                    proof = find_capacity_repair_probe(records, state, cause)
                    repair_plan['probes'][route_id] = proof
                    if bound_repair:
                        if route_id == exclude_route:
                            continue
                        prospective = None
                        if proof is None:
                            # Keep the observed capacity and authenticated probe bytes. Only the
                            # ordering is hypothetical and nothing in this overlay is published.
                            proof = state['probe_id']
                            probes = records['review_route_probe']
                            fresh = dict(probes[proof], recorded_revision=cause['after_revision'] + 1)
                            prospective = ChainMap({'review_route_probe': ChainMap({proof: fresh}, probes)}, records)
                        payload = describe_capacity_assignment(records, artifacts, public_assignment, route_id,
                                                               repair_probe=proof)['payload']
                        checked = trial_assignment(payload, prospective=prospective)
                        if prospective is None:
                            result.append(dict(checked, route_id=route_id, delivery='reassessment'))
                            continue
                    else:
                        request = _build_serving_repair(records, artifacts, assignment, parent, route,
                                                        repair_plan=repair_plan)
                        if request is None or not measure_request(route, request, records=records, artifacts=artifacts)['fits']:
                            continue
                    repair_plan.setdefault('conditional_routes', []).append(dict(route_id=route_id, delivery='reassessment'))
                    continue
            if route_id == exclude_route:
                continue
            delivery = 'single'
            candidate_packet = copy.deepcopy(packet)
            profile = read_output_profile(records, route)
            starts_slate_series = (slate and not continuation
                and review_parts_slate.can_start_series(records, artifacts, assignment, route, packet, prompt_record, history))
            if (1 in repair_plan['numbers'] and not starts_slate_series and not continued_slate_series):
                if route_id == parent['route_id'] and cause is None:
                    continue
                proof = find_capacity_repair_probe(records, state, cause)
                repair_plan['probes'][route_id] = proof
                request = _build_serving_repair(records, artifacts, assignment, parent, route, repair_plan=repair_plan)
                if request is not None:
                    measure = measure_request(route, request, profile, records=records, artifacts=artifacts)
                    if measure['fits']:
                        result.append(dict(route_id=route['id'], delivery='reassessment', measure=measure))
                continue
            try:
                request = transport.request_body(route, prompt_record['text'], packet, history)
            except ResearchError as error:
                if error.code != 'review_input_too_large':
                    raise
                request = None
            if request is not None:
                sent = read_sent_packet(request) or packet
                if route['adapter'] in transport.TEXT_ONLY_ADAPTERS:
                    omitted = {row['artifact']['sha256']: row for row in sent.get('evidence', [])
                               if row.get('encoding') == 'omitted'}
                    candidate_packet['evidence'] = [omitted.get(row['artifact']['sha256'], row)
                        if row.get('encoding') == 'base64' else row for row in packet.get('evidence', [])]
                if _find_body_without_text(records, sent) is not None:
                    if not slate:
                        continue
                    request = None
                elif not preserves_ordinary_packet(artifacts, candidate_packet, request):
                    request = None
                elif not measure_request(route, request, profile, records=records, artifacts=artifacts)['fits']:
                    request = None
            if request is None:
                if projected or not _can_deliver_parts(assignment, packet, route):
                    continue
                request = _build_serving_parts(records, artifacts, assignment, route, candidate_packet, prompt_record, history)
                if request is None:
                    continue
                delivery = 'parts'
            measure = measure_request(route, request, profile, records=records, artifacts=artifacts)
            if measure['fits']:
                if trial_assignment is not None:
                    # These role-specific handoffs require a new record or a new packet. The assignment that ends them
                    # is tried on this route record, whose configuration the new record takes: a refusal of the store
                    # leaves the route out.
                    entry = describe_new_entry_steps(records, artifacts, parent, repair_plan['numbers'], route_id)[-1]
                    if entry['command'] == 'review-assignment':
                        trial_assignment(dict(entry['payload'], id=NEW_ENTRY_TRIAL_ID, route_id=route_id,
                                              reviewer_id=NEW_ENTRY_TRIAL_ID))
                    repair_plan.setdefault('conditional_routes', []).append(dict(route_id=route_id, delivery=delivery))
                else:
                    result.append(dict(route_id=route_id, delivery=delivery, measure=measure))
        except ResearchError:
            continue
    return reconcile_capacity_routes(result, repair_plan)


def _find_body_without_text(records, packet):
    from .review_parts import READ_CHARACTERS
    delivered = {row['artifact']['sha256'] for row in packet.get('evidence', []) if row.get('encoding') == 'utf-8'}
    represented = {capture['original']['sha256']
                   for work in records.get('work', {}).values() for capture in work.get('fulltexts', [])
                   if capture.get('original') and capture.get('text') and capture['text']['sha256'] in delivered}
    return next((row['artifact'] for row in packet.get('evidence', [])
                 if (row.get('delivery') == transport.RESULT_BYTES_DELIVERY or row.get('encoding') == 'omitted')
                 and 4 * ((row['artifact']['size'] + 2) // 3) + 2 > READ_CHARACTERS
                 and row['artifact']['sha256'] not in represented), None)


def require_covered_assignment(records, artifacts, assignment, packet, prompt, request=None, history=(), *,
                               series_body=None, serving_input=None, planner_floor=None, preserve=False,
                               trial_assignment=None, public_assignment=None, explain=True):
    """Refuse an uncovered assignment before any review call or assignment is recorded.

    A serving trial passes explain=False: a covered request returns its measure, and a refusal carries no
    serving routes and no steps."""
    from .errors import ResearchError
    from .review_plan_steps import describe_capacity_repair, describe_capacity_steps
    from . import openness_reading
    from .review_problem_parts import preserves_ordinary_packet
    prompt_text = prompt['text'] if isinstance(prompt, dict) else prompt
    body = series_body or _find_body_without_text(records, packet)
    if request is None:
        if body is None and planner_floor is None:
            return None
        request = transport.request_body(records['review_route'][assignment['route_id']], prompt_text, packet, history)
    route = records['review_route'][assignment['route_id']]
    # Running protocols retain their character admission; a zero-capacity runtime still needs its probe.
    earlier_reading = openness_reading.find_protocol(packet) is not None
    capacity = describe_route_capacity(route, records=records, artifacts=artifacts)
    measure = measure_request(route, request, records=records, artifacts=artifacts)
    complete = not preserve or preserves_ordinary_packet(artifacts, packet, request)
    if planner_floor is None and body is None and complete and (measure['fits'] or (earlier_reading and measure['token_limit'] > 0 and not measure['binary_inputs']
                          and (measure['character_limit'] is None or measure['characters'] <= measure['character_limit']))):
        return None if explain else measure
    if not explain:
        raise ResearchError('review_route_capacity_below_floor', CAPACITY_STOP_MESSAGE)
    reason = 'body_without_text_form' if body is not None else measure.get('reason', 'no_parts_delivery')
    trial_packet, trial_prompt, trial_history = serving_input or (packet, prompt, history)
    repair_plan, serving = None, []
    if series_body is None:
        repair_plan = describe_capacity_repair(records, artifacts, assignment, trial_packet)
        serving = find_serving_routes(records, assignment['role'], trial_packet, artifacts=artifacts,
                                      assignment=assignment, prompt=trial_prompt, history=trial_history,
                                      exclude_route=route['id'], repair_plan=repair_plan,
                                      public_assignment=public_assignment, trial_assignment=trial_assignment)
    probe = None
    unavailable_probe = None
    offer = None
    if planner_floor is not None and complete and route['adapter'] != 'codex_cli_visual_v1':
        text = capacity['input_text_characters']
        if planner_floor.get('room') == text['value'] and capacity['input_tokens']['source'] in ('observed', 'default'):
            floor_measure = dict(tokens_upper=math.ceil(planner_floor['minimum'] / (text['characters_per_token'] or 1)),
                                 characters=planner_floor.get('frame_maximum_characters', 0))
            offer = describe_capacity_probe_offer(records, artifacts, route, floor_measure)
    elif (planner_floor is None and reason == 'no_parts_delivery' and complete
            and route['adapter'] != 'codex_cli_visual_v1'
            and (measure['character_limit'] is None or measure['characters'] <= measure['character_limit'])
            and measure['tokens_upper'] is not None and measure['tokens_upper'] > measure['token_limit']
            and capacity['input_tokens']['source'] in ('observed', 'default')):
        offer = describe_capacity_probe_offer(records, artifacts, route, measure)
    if offer is not None:
        probe = offer['input_tokens']
        if offer['reason'] == 'probe_unavailable':
            unavailable_probe = dict(offer, input_tokens=offer.get('requested_input_tokens'))
    details = dict(reason=reason, measure=measure, capacity_source=capacity['input_tokens']['source'],
                   serving_routes=serving, owner_decides=CAPACITY_OWNER_DECISION,
                   then=describe_capacity_steps(records, artifacts, assignment, serving, probe, body=body,
                                                packet=trial_packet, series_body=series_body is not None,
                                                repair_plan=repair_plan, public_assignment=public_assignment,
                                                probe_offer=offer))
    if offer is not None:
        details['probe_offer'] = offer
    if planner_floor is not None:
        for key, value in planner_floor.items():
            details.setdefault(key, value)
        details['planner_floor'] = planner_floor
    if unavailable_probe is not None:
        details['probe_unavailable'] = unavailable_probe
    details['closing_unit'] = ('capacity-probe' if probe is not None else 'visual-series'
        if reason != 'no_parts_delivery' else 'paper-series' if assignment['role'] in ('manuscript', 'standalone')
        else 'https-series' if route['adapter'] == transport.ADAPTER else 'single-request-series')
    if not serving and not any(answer.get('route_id') for answer in details['then']):
        details['coverage'] = UNSERVED_REVIEW_MESSAGE
    raise ResearchError('review_route_capacity_below_floor', CAPACITY_STOP_MESSAGE, details)

TASK_LEVELS = (15000, 30000, 60000, 120000, 240000, 480000, None)
TURN_KINDS = (
    'reading',
    'read',
    'combine',
    'check',
    'final',
    'request',
    'single',
    'staged',
    'probe',
    'correction',
)
PROFILE_ROW_FIELDS = (
    'kind',
    'task_level',
    'attempts',
    'completed_attempts',
    'other_attempts',
    'measurement_attempts',
    'at_or_over_limit',
    'thinking_attempts',
    'largest_thinking_tokens',
    'largest_output_tokens',
    'largest_answer_tokens',
    'cli_versions',
    'source',
    'date',
    'thinking_method',
)
# Frozen numeric measurements only; fields and per-CLI date ranges are named above.
OUTPUT_PROFILE_PRIORS = (
    ('claude_cli_v1', 'claude-fable-5-1', 'high', 'single', 30000, 1, 1, 0, 0, 0, 0, None, 1332, None, (('2.1.306 (Claude Code)', 1, None, None),), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-fable-5-1', 'high', 'single', 60000, 1, 1, 0, 0, 0, 0, None, 11377, None, (('2.1.307 (Claude Code)', 1, None, None),), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-fable-5-1', 'high', 'single', 120000, 1, 1, 0, 0, 0, 0, None, 8192, None, (('2.1.307 (Claude Code)', 1, None, None),), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-fable-5-1', 'high', 'single', 480000, 6, 6, 0, 0, 0, 0, None, 14489, None, (('2.1.306 (Claude Code)', 1, None, None), ('2.1.307 (Claude Code)', 5, None, None)), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-fable-5-1', 'high', 'single', None, 8, 6, 2, 0, 0, 0, None, 23696, None, ((None, 1, None, None), ('2.1.306 (Claude Code)', 4, None, None), ('2.1.307 (Claude Code)', 3, None, None)), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-fable-5-1', 'high', 'probe', 15000, 2, 2, 0, 0, 0, 0, None, 199, None, (('2.1.306 (Claude Code)', 2, None, None),), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-fable-5-1', 'max', 'probe', 15000, 3, 3, 0, 0, 0, 0, None, 408, None, (('2.1.306 (Claude Code)', 3, None, None),), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'high', 'single', 30000, 2, 2, 0, 0, 0, 0, None, 1808, None, (('2.1.306 (Claude Code)', 2, None, None),), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'high', 'single', 120000, 2, 2, 0, 0, 0, 0, None, 11371, None, (('2.1.310 (Claude Code)', 2, None, None),), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'high', 'single', 240000, 5, 5, 0, 0, 0, 0, None, 11705, None, (('2.1.310 (Claude Code)', 5, None, None),), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'high', 'single', 480000, 5, 5, 0, 0, 0, 0, None, 7591, None, (('2.1.306 (Claude Code)', 1, None, None), ('2.1.310 (Claude Code)', 4, None, None)), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'high', 'single', None, 10, 9, 1, 0, 0, 0, None, 25787, None, ((None, 1, None, None), ('2.1.306 (Claude Code)', 7, None, None), ('2.1.307 (Claude Code)', 2, None, None)), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'high', 'probe', 15000, 3, 3, 0, 0, 0, 0, None, 126, None, (('2.1.306 (Claude Code)', 2, None, None), ('2.1.310 (Claude Code)', 1, None, None)), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'max', 'reading', 120000, 10, 7, 2, 0, 1, 7, 96500, 110979, None, (('2.1.314 (Claude Code)', 5, None, None), ('2.1.316 (Claude Code)', 5, None, None)), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'max', 'reading', 240000, 27, 23, 2, 0, 2, 23, 110150, 123372, None, (('2.1.314 (Claude Code)', 8, None, None), ('2.1.316 (Claude Code)', 19, None, None)), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'max', 'read', None, 19, 19, 0, 0, 0, 19, 101150, 123721, None, (('2.1.316 (Claude Code)', 19, None, None),), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'max', 'final', None, 1, 1, 0, 0, 0, 1, 95350, 110191, None, (('2.1.316 (Claude Code)', 1, None, None),), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'max', 'request', 240000, 3, 2, 1, 0, 0, 2, 87100, 98481, None, (('2.1.322 (Claude Code)', 3, '2026-11-12', '2026-11-12'),), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'max', 'request', 480000, 4, 1, 0, 0, 3, 1, 55900, 61747, None, (('2.1.314 (Claude Code)', 1, None, None), ('2.1.322 (Claude Code)', 3, '2026-11-12', '2026-11-12')), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'max', 'request', None, 23, 16, 1, 0, 6, 16, 108800, 121467, None, (('2.1.314 (Claude Code)', 7, None, None), ('2.1.316 (Claude Code)', 16, None, None)), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'max', 'single', 30000, 2, 2, 0, 0, 0, 2, 15850, 18192, None, (('2.1.322 (Claude Code)', 2, '2026-11-12', '2026-11-12'),), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'max', 'single', 60000, 4, 2, 0, 0, 2, 0, None, 93818, None, (('2.1.310 (Claude Code)', 4, None, None),), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'max', 'single', 120000, 6, 5, 0, 0, 1, 0, None, 115766, None, (('2.1.310 (Claude Code)', 6, None, None),), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'max', 'single', 240000, 8, 8, 0, 0, 1, 0, None, 130982, None, (('2.1.310 (Claude Code)', 8, None, None),), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'max', 'single', 480000, 12, 12, 0, 0, 0, 0, None, 117571, None, (('2.1.310 (Claude Code)', 12, None, None),), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'max', 'single', None, 10, 6, 3, 0, 1, 0, None, 103372, None, ((None, 3, None, None), ('2.1.306 (Claude Code)', 1, None, None), ('2.1.310 (Claude Code)', 6, None, None)), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'max', 'probe', 15000, 15, 15, 0, 0, 0, 6, 517, 633, None, (('2.1.306 (Claude Code)', 3, None, None), ('2.1.310 (Claude Code)', 6, None, None), ('2.1.314 (Claude Code)', 2, None, None), ('2.1.316 (Claude Code)', 2, None, None), ('2.1.322 (Claude Code)', 2, '2026-11-12', '2026-11-12')), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'xhigh', 'reading', 60000, 3, 3, 0, 0, 0, 3, 31850, 40406, None, (('2.1.316 (Claude Code)', 2, None, None), ('2.1.317 (Claude Code)', 1, None, None)), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'xhigh', 'reading', 120000, 73, 72, 1, 0, 0, 72, 51000, 62066, None, (('2.1.316 (Claude Code)', 30, None, None), ('2.1.317 (Claude Code)', 38, None, None), ('2.1.318 (Claude Code)', 5, None, None)), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'xhigh', 'reading', 240000, 244, 232, 12, 0, 0, 232, 37850, 50297, None, (('2.1.316 (Claude Code)', 63, None, None), ('2.1.317 (Claude Code)', 108, None, None), ('2.1.318 (Claude Code)', 50, None, None), ('2.1.322 (Claude Code)', 15, '2026-11-12', '2026-11-12'), ('2.1.323 (Claude Code)', 8, '2026-11-12', '2026-11-12')), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'xhigh', 'reading', 480000, 163, 158, 5, 0, 0, 158, 56500, 66578, None, (('2.1.322 (Claude Code)', 99, '2026-11-12', '2026-11-12'), ('2.1.323 (Claude Code)', 64, '2026-11-12', '2026-11-13')), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'xhigh', 'reading', None, 27, 27, 0, 0, 0, 27, 36750, 51314, None, (('2.1.323 (Claude Code)', 27, '2026-11-13', '2026-11-13'),), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'xhigh', 'read', None, 191, 180, 11, 0, 0, 180, 53450, 68664, None, ((None, 1, None, None), ('2.1.316 (Claude Code)', 93, None, None), ('2.1.318 (Claude Code)', 95, None, None), ('2.1.322 (Claude Code)', 2, '2026-11-12', '2026-11-12')), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'xhigh', 'combine', 480000, 1, 1, 0, 0, 0, 1, 17300, 25926, None, (('2.1.322 (Claude Code)', 1, '2026-11-12', '2026-11-12'),), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'xhigh', 'check', None, 1, 1, 0, 0, 0, 1, 62200, 76858, None, (('2.1.322 (Claude Code)', 1, '2026-11-12', '2026-11-12'),), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'xhigh', 'final', None, 13, 13, 0, 0, 0, 13, 47250, 72468, None, (('2.1.316 (Claude Code)', 4, None, None), ('2.1.317 (Claude Code)', 4, None, None), ('2.1.318 (Claude Code)', 1, None, None), ('2.1.322 (Claude Code)', 3, '2026-11-12', '2026-11-12'), ('2.1.323 (Claude Code)', 1, '2026-11-13', '2026-11-13')), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'xhigh', 'request', 120000, 5, 5, 0, 0, 0, 5, 7250, 12309, None, (('2.1.316 (Claude Code)', 3, None, None), ('2.1.322 (Claude Code)', 2, '2026-11-12', '2026-11-12')), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'xhigh', 'request', 240000, 11, 11, 0, 0, 0, 11, 25450, 35221, None, (('2.1.316 (Claude Code)', 1, None, None), ('2.1.317 (Claude Code)', 2, None, None), ('2.1.322 (Claude Code)', 8, '2026-11-12', '2026-11-12')), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'xhigh', 'request', 480000, 21, 21, 0, 0, 0, 21, 46600, 64400, None, (('2.1.316 (Claude Code)', 5, None, None), ('2.1.317 (Claude Code)', 4, None, None), ('2.1.322 (Claude Code)', 12, '2026-11-12', '2026-11-12')), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'xhigh', 'request', None, 91, 91, 0, 0, 0, 91, 62650, 84151, None, (('2.1.316 (Claude Code)', 29, None, None), ('2.1.317 (Claude Code)', 23, None, None), ('2.1.318 (Claude Code)', 4, None, None), ('2.1.322 (Claude Code)', 35, '2026-11-12', '2026-11-12')), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'xhigh', 'single', 30000, 13, 13, 0, 0, 0, 13, 1700, 3697, None, (('2.1.316 (Claude Code)', 2, None, None), ('2.1.317 (Claude Code)', 2, None, None), ('2.1.322 (Claude Code)', 9, '2026-11-12', '2026-11-12')), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'xhigh', 'single', 60000, 11, 11, 0, 0, 0, 11, 28800, 32009, None, (('2.1.316 (Claude Code)', 4, None, None), ('2.1.317 (Claude Code)', 7, None, None)), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'xhigh', 'single', 120000, 19, 19, 0, 0, 0, 19, 23400, 27939, None, (('2.1.316 (Claude Code)', 6, None, None), ('2.1.317 (Claude Code)', 7, None, None), ('2.1.322 (Claude Code)', 6, '2026-11-12', '2026-11-12')), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'xhigh', 'single', 240000, 18, 18, 0, 0, 0, 18, 29250, 33816, None, (('2.1.316 (Claude Code)', 3, None, None), ('2.1.317 (Claude Code)', 5, None, None), ('2.1.322 (Claude Code)', 10, '2026-11-12', '2026-11-12')), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'xhigh', 'single', 480000, 17, 17, 0, 0, 0, 17, 36700, 41658, None, (('2.1.316 (Claude Code)', 5, None, None), ('2.1.317 (Claude Code)', 5, None, None), ('2.1.322 (Claude Code)', 7, '2026-11-12', '2026-11-12')), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'xhigh', 'single', None, 23, 17, 6, 0, 0, 3, 70200, 80732, None, ((None, 6, None, None), ('2.1.307 (Claude Code)', 14, None, None), ('2.1.322 (Claude Code)', 3, '2026-11-12', '2026-11-12')), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'xhigh', 'probe', 15000, 27, 27, 0, 0, 0, 26, 276, 216, None, (('2.1.307 (Claude Code)', 1, None, None), ('2.1.316 (Claude Code)', 7, None, None), ('2.1.317 (Claude Code)', 6, None, None), ('2.1.322 (Claude Code)', 13, '2026-11-12', '2026-11-12')), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-sonnet-5-5', 'high', 'single', None, 12, 11, 1, 0, 0, 0, None, 25660, None, ((None, 1, None, None), ('2.1.306 (Claude Code)', 5, None, None), ('2.1.307 (Claude Code)', 6, None, None)), 'live-records', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-sonnet-5-5', 'high', 'probe', 15000, 2, 2, 0, 0, 0, 0, None, 225, None, (('2.1.306 (Claude Code)', 1, None, None), ('2.1.307 (Claude Code)', 1, None, None)), 'live-records', '2026-11-13', 'cli_estimate'),
    ('codex_cli_framed_v1', 'gpt-6-astra', 'high', 'single', None, 1, 1, 0, 0, 0, 1, 317, 4732, 4415, (('codex-cli 0.163.0', 1, None, None),), 'live-records', '2026-11-13', 'provider_usage'),
    ('codex_cli_framed_v1', 'gpt-6-astra', 'high', 'probe', 15000, 1, 1, 0, 0, 0, 1, 0, 54, 54, (('codex-cli 0.163.0', 1, None, None),), 'live-records', '2026-11-13', 'provider_usage'),
    ('codex_cli_v1', 'gpt-6-astra', 'high', 'reading', 60000, 2, 2, 0, 0, 0, 2, 108, 996, 900, (('codex-cli 0.163.0', 2, None, None),), 'live-records', '2026-11-13', 'provider_usage'),
    ('codex_cli_v1', 'gpt-6-astra', 'high', 'reading', 120000, 36, 31, 5, 0, 0, 31, 853, 11563, 11061, (('codex-cli 0.163.0', 36, None, None),), 'live-records', '2026-11-13', 'provider_usage'),
    ('codex_cli_v1', 'gpt-6-astra', 'high', 'reading', 240000, 90, 87, 3, 0, 0, 87, 1034, 15030, 14514, (('codex-cli 0.163.0', 90, None, None),), 'live-records', '2026-11-13', 'provider_usage'),
    ('codex_cli_v1', 'gpt-6-astra', 'high', 'reading', None, 1, 0, 1, 0, 0, 0, None, None, None, (('codex-cli 0.163.0', 1, None, None),), 'live-records', '2026-11-13', 'provider_usage'),
    ('codex_cli_v1', 'gpt-6-astra', 'high', 'final', None, 2, 2, 0, 0, 0, 2, 1331, 1583, 597, (('codex-cli 0.163.0', 2, None, None),), 'live-records', '2026-11-13', 'provider_usage'),
    ('codex_cli_v1', 'gpt-6-astra', 'high', 'request', 240000, 2, 2, 0, 0, 0, 2, 271, 5344, 5083, (('codex-cli 0.163.0', 2, None, None),), 'live-records', '2026-11-13', 'provider_usage'),
    ('codex_cli_v1', 'gpt-6-astra', 'high', 'request', 480000, 5, 5, 0, 0, 0, 5, 285, 3501, 3216, (('codex-cli 0.163.0', 5, None, None),), 'live-records', '2026-11-13', 'provider_usage'),
    ('codex_cli_v1', 'gpt-6-astra', 'high', 'request', None, 25, 24, 1, 0, 0, 24, 1962, 7613, 5651, (('codex-cli 0.163.0', 25, None, None),), 'live-records', '2026-11-13', 'provider_usage'),
    ('codex_cli_v1', 'gpt-6-astra', 'high', 'single', 15000, 1, 1, 0, 0, 0, 1, 0, 263, 263, (('codex-cli 0.163.0', 1, None, None),), 'live-records', '2026-11-13', 'provider_usage'),
    ('codex_cli_v1', 'gpt-6-astra', 'high', 'single', 30000, 1, 1, 0, 0, 0, 1, 48, 352, 304, (('codex-cli 0.162.1', 1, None, None),), 'live-records', '2026-11-13', 'provider_usage'),
    ('codex_cli_v1', 'gpt-6-astra', 'high', 'single', 60000, 4, 3, 1, 0, 0, 3, 437, 1250, 813, (('codex-cli 0.163.0', 4, None, None),), 'live-records', '2026-11-13', 'provider_usage'),
    ('codex_cli_v1', 'gpt-6-astra', 'high', 'single', 120000, 12, 12, 0, 0, 0, 12, 1395, 2078, 1116, (('codex-cli 0.162.1', 2, None, None), ('codex-cli 0.163.0', 10, None, None)), 'live-records', '2026-11-13', 'provider_usage'),
    ('codex_cli_v1', 'gpt-6-astra', 'high', 'single', 240000, 11, 11, 0, 0, 0, 11, 1016, 2103, 1087, (('codex-cli 0.162.1', 8, None, None), ('codex-cli 0.163.0', 3, None, None)), 'live-records', '2026-11-13', 'provider_usage'),
    ('codex_cli_v1', 'gpt-6-astra', 'high', 'single', 480000, 17, 17, 0, 0, 0, 17, 1829, 3072, 2556, (('codex-cli 0.162.1', 3, None, None), ('codex-cli 0.163.0', 14, None, None)), 'live-records', '2026-11-13', 'provider_usage'),
    ('codex_cli_v1', 'gpt-6-astra', 'high', 'single', None, 40, 31, 9, 0, 0, 31, 937, 5663, 4745, (('codex-cli 0.162.1', 8, None, None), ('codex-cli 0.163.0', 32, None, None)), 'live-records', '2026-11-13', 'provider_usage'),
    ('codex_cli_v1', 'gpt-6-astra', 'high', 'single', 'unmeasured', 1, 0, 1, 0, 0, 0, None, None, None, (('codex-cli 0.162.1', 1, None, None),), 'live-records', '2026-11-13', 'provider_usage'),
    ('codex_cli_v1', 'gpt-6-astra', 'high', 'probe', 15000, 18, 17, 1, 0, 0, 17, 19, 70, 63, (('codex-cli 0.162.1', 3, None, None), ('codex-cli 0.163.0', 15, None, None)), 'live-records', '2026-11-13', 'provider_usage'),
    ('codex_cli_v1', 'gpt-6-astra', 'high', 'correction', 60000, 1, 1, 0, 0, 0, 1, 0, 137, 137, (('codex-cli 0.163.0', 1, None, None),), 'live-records', '2026-11-13', 'provider_usage'),
    ('codex_cli_v1', 'gpt-6-luna', 'high', 'single', 240000, 1, 1, 0, 0, 0, 1, 234, 487, 253, (('codex-cli 0.162.1', 1, None, None),), 'live-records', '2026-11-13', 'provider_usage'),
    ('codex_cli_v1', 'gpt-6-luna', 'high', 'single', 480000, 1, 1, 0, 0, 0, 1, 991, 2822, 1831, (('codex-cli 0.162.1', 1, None, None),), 'live-records', '2026-11-13', 'provider_usage'),
    ('codex_cli_v1', 'gpt-6-luna', 'high', 'single', None, 5, 3, 2, 0, 0, 3, 3097, 5142, 3088, (('codex-cli 0.162.1', 5, None, None),), 'live-records', '2026-11-13', 'provider_usage'),
    ('codex_cli_v1', 'gpt-6-luna', 'high', 'probe', 15000, 1, 1, 0, 0, 0, 1, 95, 152, 57, (('codex-cli 0.162.1', 1, None, None),), 'live-records', '2026-11-13', 'provider_usage'),
    ('codex_cli_v1', 'gpt-6.1-sol', 'high', 'single', 15000, 1, 1, 0, 0, 0, 1, 50, 305, 255, (('codex-cli 0.163.0', 1, None, None),), 'live-records', '2026-11-13', 'provider_usage'),
    ('codex_cli_v1', 'gpt-6.1-sol', 'high', 'single', 30000, 1, 1, 0, 0, 0, 1, 120, 347, 227, (('codex-cli 0.162.1', 1, None, None),), 'live-records', '2026-11-13', 'provider_usage'),
    ('codex_cli_v1', 'gpt-6.1-sol', 'high', 'single', 60000, 1, 1, 0, 0, 0, 1, 283, 833, 550, (('codex-cli 0.162.1', 1, None, None),), 'live-records', '2026-11-13', 'provider_usage'),
    ('codex_cli_v1', 'gpt-6.1-sol', 'high', 'single', 480000, 3, 3, 0, 0, 0, 3, 1420, 3763, 2412, (('codex-cli 0.163.0', 3, None, None),), 'live-records', '2026-11-13', 'provider_usage'),
    ('codex_cli_v1', 'gpt-6.1-sol', 'high', 'single', None, 10, 5, 5, 0, 0, 5, 1552, 4778, 3226, (('codex-cli 0.162.1', 6, None, None), ('codex-cli 0.163.0', 4, None, None)), 'live-records', '2026-11-13', 'provider_usage'),
    ('codex_cli_v1', 'gpt-6.1-sol', 'high', 'probe', 15000, 12, 12, 0, 0, 0, 12, 50, 102, 64, (('codex-cli 0.162.1', 2, None, None), ('codex-cli 0.163.0', 10, None, None)), 'live-records', '2026-11-13', 'provider_usage'),
    ('codex_cli_visual_v1', 'gpt-6-astra', 'high', 'single', None, 3, 2, 1, 0, 0, 2, 403, 4462, 4059, (('codex-cli 0.163.0', 3, None, None),), 'live-records', '2026-11-13', 'provider_usage'),
    ('codex_cli_visual_v1', 'gpt-6-astra', 'high', 'probe', 15000, 2, 2, 0, 0, 0, 2, 58, 119, 61, (('codex-cli 0.163.0', 2, None, None),), 'live-records', '2026-11-13', 'provider_usage'),
    ('codex_cli_visual_v1', 'gpt-6.1-sol', 'high', 'single', None, 1, 1, 0, 0, 0, 1, 792, 3662, 2870, (('codex-cli 0.163.0', 1, None, None),), 'live-records', '2026-11-13', 'provider_usage'),
    ('codex_cli_visual_v1', 'gpt-6.1-sol', 'high', 'probe', 15000, 1, 1, 0, 0, 0, 1, 66, 128, 62, (('codex-cli 0.163.0', 1, None, None),), 'live-records', '2026-11-13', 'provider_usage'),
    ('openai_responses_v1', 'gpt-6-astra', None, 'probe', 15000, 2, 0, 2, 0, 0, 0, None, None, None, ((None, 2, None, None),), 'live-records', '2026-11-13', 'provider_usage'),
    ('openai_responses_v1', 'gpt-6.1-sol', None, 'probe', 15000, 1, 0, 1, 0, 0, 0, None, None, None, ((None, 1, None, None),), 'live-records', '2026-11-13', 'provider_usage'),
    ('claude_cli_v1', 'claude-opus-5-5', 'max', 'reading', 120000, 8, 8, 0, 8, 0, 8, 70550, 78441, None, (('2.1.325 (Claude Code)', 8, '2026-11-13', '2026-11-13'),), 'probe', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'max', 'reading', 240000, 4, 4, 0, 4, 0, 4, 85250, 97134, None, (('2.1.325 (Claude Code)', 4, '2026-11-13', '2026-11-13'),), 'probe', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'xhigh', 'reading', 120000, 4, 4, 0, 4, 0, 4, 15050, 21583, None, (('2.1.325 (Claude Code)', 4, '2026-11-13', '2026-11-13'),), 'probe', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'xhigh', 'reading', 240000, 2, 2, 0, 2, 0, 2, 12550, 19990, None, (('2.1.325 (Claude Code)', 2, '2026-11-13', '2026-11-13'),), 'probe', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'max', 'reading', 120000, 4, 4, 0, 4, 0, 4, 88050, 101855, None, (('2.1.325 (Claude Code)', 4, '2026-11-13', '2026-11-13'),), 'probe-frame', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'max', 'reading', 480000, 4, 4, 0, 4, 0, 4, 62300, 72066, None, (('2.1.325 (Claude Code)', 4, '2026-11-13', '2026-11-13'),), 'probe-frame', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'xhigh', 'reading', 120000, 2, 2, 0, 2, 0, 2, 21050, 31769, None, (('2.1.325 (Claude Code)', 2, '2026-11-13', '2026-11-13'),), 'probe-frame', '2026-11-13', 'cli_estimate'),
    ('claude_cli_v1', 'claude-opus-5-5', 'xhigh', 'reading', 480000, 2, 2, 0, 2, 0, 2, 14900, 19977, None, (('2.1.325 (Claude Code)', 2, '2026-11-13', '2026-11-13'),), 'probe-frame', '2026-11-13', 'cli_estimate'),
)


def render_profile_json(value):
    return json.dumps(
        value,
        ensure_ascii=False,
        sort_keys=True,
        allow_nan=False,
        separators=(',', ':'),
    )


def describe_text_room(route, instructions_characters=0, *, legacy_protocol=False):
    """Room for new plans; an earlier protocol retains its own transport admission."""
    capacity = describe_route_capacity(route)
    transport_limit = capacity['input_characters']['value']
    if legacy_protocol:
        return transport_limit
    room = max(0, capacity['input_text_characters']['value'] - instructions_characters)
    return min(room, transport_limit) if transport_limit is not None else room


def describe_task_kind(role, packet, operation='review.invoke'):
    if operation == 'review.route_probe' or 'visual_probe' in packet or ('allowed_control' in packet and 'evidence_control' in packet):
        return 'probe'
    if operation == 'review.output_correction' or packet.get('protocol') in (
            'exactory-reassessment-disposition-correction-v1', 'exactory-review-reading-size-correction-v1'):
        return 'correction'
    if 'staged_review' in packet:
        return 'staged'
    if 'session_turn' in packet:
        return 'request'
    if 'session_final' in packet:
        return 'final'
    if 'session_combine' in packet:
        return 'combine'
    header = packet.get('review_parts', {})
    if header.get('kind') in ('read', 'combine', 'check', 'final'):
        return header['kind']
    if packet.get('problem_evidence_parts', {}).get('stage') == 'part':
        return 'read'
    if 'reviewer_excerpts' in packet:
        return 'request'
    if 'reading_combine' in packet:
        return 'combine'
    if 'reading_turn' in packet:
        return 'reading'
    if 'reading_record' in packet or 'reading_final' in packet:
        return 'final'
    return 'single'


def _read_encoded_sources(codec, encoded):
    """Read already-validated visible source blocks for a diagnostic projection."""
    if codec.PROTOCOL.endswith('-v2'):
        from .review_exact_text_cost_v1 import _sources
        return _sources(encoded)
    line, remaining = encoded[len(codec.PREFIX):].split('\n', 1)
    selected = set(json.loads(line)['source_sha256'])
    import hashlib
    sources = {}
    while remaining:
        line, remaining = remaining.split('\n', 1)
        length = int(line.split()[3])
        body, remaining = (remaining[:length], remaining[length + 1:])
        checksum = hashlib.sha256(body.encode('utf-8')).hexdigest()
        if checksum in selected:
            sources[checksum] = body
    return sources


def _collect_strings(value):
    if isinstance(value, str):
        yield value
        if value.startswith(transport.PACKET_LABEL):
            yield from _collect_strings(json.loads(value[len(transport.PACKET_LABEL):]))
    elif isinstance(value, dict):
        for item in value.values():
            yield from _collect_strings(item)
    elif isinstance(value, list):
        for item in value:
            yield from _collect_strings(item)


def _project_request(request, packet):
    """Project only the current packet for accounting; never save or dispatch the result."""
    from . import review_exact_text, review_exact_text_v2
    messages = copy.deepcopy(transport.logical_messages(request))
    current = messages[-1]['content']
    text = current if isinstance(current, str) else next((part['text'] for part in current if part['type'] == 'input_text'))
    original = json.loads(text[len(transport.PACKET_LABEL):])
    compact = text[len(transport.PACKET_LABEL):] == render_profile_json(original)
    changed = transport.PACKET_LABEL + (render_profile_json(packet) if compact else json.dumps(packet, sort_keys=True, ensure_ascii=False))
    if isinstance(current, str):
        messages[-1]['content'] = changed
    else:
        next((part for part in current if part['type'] == 'input_text'))['text'] = changed
    result = dict(request, input=messages)
    if len(request['input']) == 1 and isinstance(request['input'][0].get('content'), str):
        encoded = request['input'][0]['content']
        codec = next(
            (codec for codec in (review_exact_text, review_exact_text_v2) if codec.is_encoded(encoded)),
            None,
        )
        if codec is not None:
            sources = _read_encoded_sources(codec, encoded)
            strings = list(_collect_strings(messages))
            sources = {key: body for key, body in sources.items() if any((body in text for text in strings))}
            result['input'] = [dict(role='user', content=codec.encode(messages, sources))]
            if codec is review_exact_text_v2:
                from .review_exact_text_cost_v1 import optimize_request
                baseline = dict(
                    request,
                    input=[dict(
                        role='user',
                        content=codec.encode(transport.logical_messages(request), _read_encoded_sources(codec, encoded)),
                    )],
                )
                if baseline['input'] != request['input'] and optimize_request(baseline)['input'] == request['input']:
                    result = optimize_request(result)
    return result


def _clear_carried_answers(packet, kind):
    from .openness_reading import BOUNDED_CHAIN_PROTOCOLS
    if packet.get('reading_turn', {}).get('protocol') in BOUNDED_CHAIN_PROTOCOLS:
        packet['reading_turn']['notes'] = None
    if 'session_final' in packet:
        for key in ('notes', 'entries', 'sources', 'fill'):
            packet['session_final'][key] = None if key == 'notes' else []
    if 'session_combine' in packet:
        packet['session_combine']['block']['entries'] = []
    if 'session_final' in packet and 'closing' in packet['session_final']:
        packet['session_final']['closing']['rows'] = []
    if 'reading_final' in packet:
        for key in ('notes', 'entries', 'gaps', 'material', 'sources', 'fill'):
            packet['reading_final'][key] = None if key == 'notes' else []
    record = packet.get('reading_turn', {}).get('reading_record') if kind == 'reading' else packet.get('reading_record')
    if record is not None:
        for key in ('turns', 'sources', 'excerpts', 'passages', 'search_receipts'):
            if key in record:
                record[key] = []
        for allowance in record.get('allowances', {}).values():
            allowance['used'] = 0
    state = packet.get('review_parts_state')
    if state is not None:
        for key in state:
            state[key] = []


def _clear_material(packet, kind):
    for row in packet.get('evidence', []) if isinstance(packet.get('evidence'), list) else []:
        if isinstance(row.get('content'), str) and row.get('encoding') != 'base64':
            row['content'] = ''
    if kind in ('final', 'combine', 'check'):
        _clear_carried_answers(packet, kind)


def describe_task(role, packet, *, route, request, operation='review.invoke', count_carried_state=False):
    """Count native request text, separating its serialized material, frame and carried answers."""
    from .review_excerpts import read_sent_packet
    actual = read_sent_packet(request)
    actual = packet if actual is None else actual
    kind = describe_task_kind(role, actual, operation)
    total = measure_request(route, request)['text_characters']
    projected = copy.deepcopy(actual)
    seen = set()
    duplicates = False
    for row in projected.get('evidence', []) if isinstance(projected.get('evidence'), list) else []:
        checksum = row.get('artifact', {}).get('sha256')
        if checksum and row.get('content') and (row.get('encoding') != 'base64'):
            if checksum in seen:
                row['content'] = ''
                duplicates = True
            seen.add(checksum)
    material_sources = copy.deepcopy(projected.get('evidence', []))

    def measure(value):
        from .errors import ResearchError
        try:
            return measure_request(route, _project_request(request, value))['text_characters']
        except ResearchError as error:
            if error.code != 'review_verbatim_evidence_invalid':
                raise
            # Preserve the pinned verbatim wrappers when an empty-body counterfactual is invalid.
            framed = copy.deepcopy(value)
            visible = 0
            for original, destination in zip(material_sources, framed.get('evidence', [])):
                if original.get('encoding') == 'utf-8' and original.get('content') and (original.get('delivery') is None):
                    destination['content'] = original['content']
                    visible += len(original['content'])
            if not visible:
                raise
            return measure_request(route, _project_request(request, framed))['text_characters'] - visible
    unique = min(total, measure(projected)) if duplicates else total
    count_carried = (True if 'session_turn' in actual or 'session_final' in actual
                     else COUNT_CARRIED_STATE if count_carried_state is None else count_carried_state)
    without_carried = unique
    if kind in ('reading', 'read'):
        _clear_carried_answers(projected, kind)
        without_carried = min(unique, measure(projected)) if projected != actual else unique
    carried = unique - without_carried
    characters = unique if count_carried else without_carried
    frame = copy.deepcopy(projected)
    _clear_material(frame, kind)
    frame.pop('output_refusal', None)
    frame_characters = min(without_carried, measure(frame)) if frame != projected else without_carried
    minimum = actual.get('native', {}).get('scientific_context', {}).get('openness_minimum', {})
    targets = len(actual.get('review_parts', {}).get('targets', [])) if kind == 'final' and 'review_parts' in actual else 1 + len(minimum.get('neighbours', [])) if kind in ('single', 'final') else 0
    notice = actual.get('output_refusal')
    notice_fields = ({'notice_characters': len(json.dumps(notice, ensure_ascii=False, sort_keys=True, allow_nan=False))}
                     if notice is not None else {})
    if 'reading_final' in actual:
        targets = len(actual['reading_final'].get('page', {}).get('targets', []))
    if actual.get('review_parts', {}).get('page_plan_digest'):
        targets = len(actual['review_parts'].get('page', {}).get('targets', []))
    session = actual.get('session_turn', actual.get('session_final', actual.get('session_combine')))
    if session is not None:
        notice_fields.update({key: session['capacity'][key] for key in ('material_allowance', 'level_material_allowance')})
        labels = session.get('targets', [])
        targets = (labels.get('count', len(labels)) if isinstance(labels, dict) else len(labels)) if kind == 'final' else 0
    return dict(
        kind=kind,
        characters=characters,
        frame_characters=frame_characters,
        material_characters=without_carried - frame_characters,
        carried_characters=carried,
        duplicate_characters=total - unique,
        targets=targets,
        count_carried_state=count_carried,
        **notice_fields,
    )


def describe_attempt(route, role, packet, request, response, *, operation='review.invoke', observed_at=None, count_carried_state=None, attempt_error=None):
    """Record last-send estimates and generation outcomes, without losing malformed failures."""
    from .review_answer_recovery import extract_answer_text
    response = response if isinstance(response, dict) else {}
    usage = response.get('usage')
    usage = usage if isinstance(usage, dict) else {}
    context = response.get('context_evidence')
    context = context if isinstance(context, dict) else {}
    execution = response.get('execution')
    execution = execution if isinstance(execution, dict) else {}
    thinking, method, sends = (None, None, None)
    completed = response.get('status') == 'completed'
    if route['adapter'] == 'claude_cli_v1':
        retention = execution.get('system_events')
        try:
            if retention is not None:
                total, estimates, retries = (0, 0, 0)
                for entry in retention['events']:
                    event = json.loads(base64.b64decode(entry['raw_base64']))
                    if event.get('subtype') == 'api_retry':
                        total, estimates, retries = (0, 0, retries + 1)
                    elif event.get('subtype') == 'thinking_tokens' and type(event.get('estimated_tokens_delta')) is int:
                        total += event['estimated_tokens_delta']
                        estimates += 1
                if estimates and (not retention.get('truncated')):
                    thinking, method = (total, 'cli_estimate')
                users = execution.get('event_types', []).count('user')
                if users and (not retention.get('truncated')):
                    sends = users + retries
                completed = completed and users == 1
        except (KeyError, ValueError, TypeError, AttributeError):
            thinking, method, sends, completed = (None, None, None, False)
    elif response:
        details = usage.get('output_tokens_details')
        details = details if isinstance(details, dict) else {}
        value = usage.get('reasoning_output_tokens', details.get('reasoning_tokens'))
        if type(value) is int and value >= 0:
            thinking, method = (value, 'provider_usage')
        from .review_capacity_evidence import read_capacity_sends
        sends = read_capacity_sends(route, response)
        completed = completed and (route['adapter'] == transport.ADAPTER or context.get('input_verified') is True)
    answer_text = extract_answer_text(response) if response else None
    output = usage.get('output_tokens')
    answer_tokens = output - thinking if method == 'provider_usage' and type(output) is int and (output >= thinking) else None
    counts = {key: value if type(value) is int and value >= 0 else None for key, value in ((key, usage.get(key)) for key in ('input_tokens', 'output_tokens'))}
    from .review_failure_class import find_capacity_signal
    signal = find_capacity_signal(route, dict(error=attempt_error), response, answer_text or '')
    excluded = signal is not None and (signal['outcome'] == 'response_over_limit'
        or signal['signal'].get('detail') == 'non_streaming_fallback'
        or (attempt_error or {}).get('code') == 'review_response_too_large')
    from .review_capacity_evidence import describe_capacity_observation
    capacity_evidence = describe_capacity_observation(route, response, sends=sends, request=request,
        probe_controls=packet if 'allowed_control' in packet and 'evidence_control' in packet else None)
    result = dict(
        **(dict(output_profile_eligible=False) if excluded else {}),
        **(dict(outcome=signal['outcome']) if signal is not None else {}),
        capacity_evidence=capacity_evidence,
        usage=dict(
            counts,
            thinking_tokens=thinking,
            thinking_method=method,
            sends=sends,
            request_characters=measure_request(route, request)['text_characters'],
        ),
        task=describe_task(
            role,
            packet,
            route=route,
            request=request,
            operation=operation,
            count_carried_state=False,
        ),
        answer=dict(
            characters=len(answer_text) if answer_text is not None else None,
            tokens=answer_tokens,
            bound=packet.get('review_parts', {}).get('output_allowance'),
        ),
        completed_generation=completed,
        cli_version=context.get('cli_version') or (context.get('runtime') or {}).get('version') or execution.get('cli_version'),
        observed_at=observed_at,
        verified_input_tokens=usage.get('input_tokens') if completed
        and (context.get('input_verified') is True or route['adapter'] == transport.ADAPTER
             and transport.context_verified(route, request, response) and 'previous_response_id' not in request)
        and sends == 1 and type(usage.get('input_tokens')) is int and usage['input_tokens'] >= 0 else None,
    )
    binding = packet.get('session_turn', packet.get('session_final', packet.get('session_combine', packet.get('reading_turn',
        packet.get('reading_final', packet.get('reading_combine', {}))))))
    from .openness_reading import BOUNDED_CHAIN_PROTOCOLS
    if binding.get('protocol') in BOUNDED_CHAIN_PROTOCOLS + ('exactory-independent-review-sources-v4',):
        bound = binding['capacity']
        result['task'].update(material_allowance=bound['material_allowance'],
                              level_material_allowance=bound.get('level_material_allowance', bound['material_allowance']),
                              notice_characters=0)
        if packet.get('output_refusal'):
            notice_characters = len(json.dumps(packet['output_refusal'], ensure_ascii=False,
                                               sort_keys=True, allow_nan=False))
            result['task']['notice_characters'] = notice_characters
        result['answer']['bound'] = bound['answer_bound']
    return result


def _find_task_level(characters):
    if characters is None:
        return 'unmeasured'
    return next((level for level in TASK_LEVELS if level is None or characters <= level), None)


def _create_profile_row(kind, level):
    return dict(
        kind=kind,
        task_level=level,
        attempts=0,
        completed_attempts=0,
        other_attempts=0,
        measurement_attempts=0,
        at_or_over_limit=0,
        thinking_attempts=0,
        largest_thinking_tokens=None,
        largest_output_tokens=None,
        largest_answer_tokens=None,
        cli_versions=[],
    )


def _merge_version_dates(versions, version, count, first, last):
    target = next((row for row in versions if row['version'] == version), None)
    if target is None:
        target = dict(version=version, attempts=0, first_date=None, last_date=None)
        versions.append(target)
    target['attempts'] += count
    if first is not None:
        target['first_date'] = min(target['first_date'] or first, first)
    if last is not None:
        target['last_date'] = max(target['last_date'] or last, last)
    versions.sort(key=lambda row: row['version'] or '')


def _sort_profile_row(row):
    level = row['task_level']
    return (
        TURN_KINDS.index(row['kind']),
        level if type(level) is int else float('inf'),
        level == 'unmeasured',
    )


def qualifies_for_output_profile(sample):
    return (sample.get('output_profile_eligible') is not False and
            (sample.get('error') or {}).get('code') != 'review_response_too_large')


def build_profile_rows(samples):
    """Keep every attempt; only completed generations supply the usage maxima."""
    groups = {}
    for sample in samples:
        if not qualifies_for_output_profile(sample):
            continue
        usage = sample['usage']
        output = usage.get('output_tokens')
        over = sample.get('outcome') == 'output_over_cap' or type(output) is int and output >= sample['output_limit']
        complete = sample.get('completed_generation', False)
        task = sample['task']
        key = (task['kind'], _find_task_level(task['characters']))
        row = groups.setdefault(key, _create_profile_row(*key))
        row['attempts'] += 1
        row['completed_attempts'] += int(complete)
        row['at_or_over_limit'] += int(over)
        row['other_attempts'] += int(not complete and (not over))
        row['measurement_attempts'] += int(sample.get('source') in ('probe', 'probe-frame'))
        if complete:
            row['thinking_attempts'] += int(usage.get('thinking_tokens') is not None)
            for name, value in (
                ('thinking', usage.get('thinking_tokens')),
                ('output', output),
                ('answer', sample['answer'].get('tokens')),
            ):
                if value is not None:
                    field = 'largest_' + name + '_tokens'
                    row[field] = max(row[field] or 0, value)
        date = (sample.get('observed_at') or '')[:10] or None
        _merge_version_dates(row['cli_versions'], sample.get('cli_version'), 1, date, date)
    return sorted(groups.values(), key=_sort_profile_row)


def merge_profile_rows(rows):
    groups = {}
    for source in rows:
        key = (source['kind'], source['task_level'])
        row = groups.setdefault(key, _create_profile_row(*key))
        for name in (
            'attempts',
            'completed_attempts',
            'other_attempts',
            'measurement_attempts',
            'at_or_over_limit',
            'thinking_attempts',
        ):
            row[name] += source[name]
        for name in ('largest_thinking_tokens', 'largest_output_tokens', 'largest_answer_tokens'):
            if source[name] is not None:
                row[name] = max(row[name] or 0, source[name])
        for version in source.get('cli_versions', []):
            _merge_version_dates(
                row['cli_versions'],
                version['version'],
                version['attempts'],
                version['first_date'],
                version['last_date'],
            )
    return sorted(groups.values(), key=_sort_profile_row)


def pack_profile_prior(row):
    values = []
    for field in PROFILE_ROW_FIELDS:
        value = row[field]
        if field == 'cli_versions':
            value = tuple(
                ((item['version'], item['attempts'], item['first_date'], item['last_date']) for item in value),
            )
        values.append(value)
    return tuple((row['route_class'][field] for field in ('adapter', 'model', 'effort'))) + tuple(values)


def read_profile_priors(route):
    selected = []
    route_class = describe_route_class(route)
    for values in OUTPUT_PROFILE_PRIORS:
        if dict(zip(('adapter', 'model', 'effort'), values[:3])) != route_class:
            continue
        row = dict(zip(PROFILE_ROW_FIELDS, values[3:]), source_record=MEASUREMENT_SOURCE)
        row['cli_versions'] = [dict(zip(('version', 'attempts', 'first_date', 'last_date'), value)) for value in row['cli_versions']]
        selected.append(row)
    return selected


def describe_frame_policy(route):
    route_class = describe_route_class(route)
    measured_class = route_class['adapter'] == 'claude_cli_v1' and route_class['model'] == 'claude-opus-5-5'
    rows = [dict(zip(FRAME_PROBE_FIELDS, row)) for row in FRAME_PROBE_EVIDENCE if row[0] == route_class['effort']] if measured_class else []
    lists = next((row for row in rows if row['part'] == 'lists'), None)
    return dict(
        count_carried_state=COUNT_CARRIED_STATE,
        borrowing_ready=lists is not None and lists['reading'] == 'no effect',
        largest_text_characters=lists['largest_text_characters'] if lists else 0,
        largest_material_characters=lists['largest_material_characters'] if lists else 0,
        frame_limit=lists['frame_limit'] if lists else None,
        readings=rows,
        summary_sha256=FRAME_PROBE_SUMMARY_SHA256,
        source='probe-frame',
    )




def read_output_profile(records, route, *, priors=None):
    route_class = describe_route_class(route)
    assignments = records.get('review_assignment', {})
    routes = records.get('review_route', {})
    recent_heap = []
    verified = 0
    from .review_capacity_evidence import read_capacity_evidence, read_capacity_records
    probe = read_capacity_evidence(route, records).get('verified_capacity_probe')
    probe_id = probe['id'] if probe is not None else None
    completions = ((kind, attempt) for kind in ('review_attempt', 'review_route_probe', 'review_output_correction') for attempt in read_capacity_records(records, kind).values())
    for completion_kind, attempt in completions:
        if not qualifies_for_output_profile(attempt):
            continue
        assignment = assignments.get(attempt.get('assignment_id'), {})
        candidate = routes.get(attempt.get('route_id') or assignment.get('route_id'))
        if candidate is None:
            continue
        if (describe_route_class(candidate) != route_class or not all(name in attempt for name in ('task', 'answer'))
                or 'characters' not in attempt['task']):
            continue
        if attempt.get('completed_generation'):
            verified = max(verified, attempt.get('verified_input_tokens') or 0)
        entry = (attempt.get('recorded_revision', 0), completion_kind + ':' + attempt['id'], attempt, candidate)
        if len(recent_heap) < PROFILE_ATTEMPT_LIMIT:
            heapq.heappush(recent_heap, entry)
        else:
            heapq.heappushpop(recent_heap, entry)
    samples = [dict(entry[2], output_limit=describe_route_capacity(entry[3])['output_tokens']['value']) for entry in sorted(recent_heap)]
    prior_rows = read_profile_priors(route) if priors is None else copy.deepcopy(list(priors))
    frame_rows = [row for row in prior_rows if row.get('source') == 'probe-frame']
    rows = merge_profile_rows(
        [row for row in prior_rows if row.get('source') != 'probe-frame'] + build_profile_rows(samples),
    )
    return dict(
        protocol=PROFILE_PROTOCOL,
        route_class=route_class,
        rows=rows,
        priors=prior_rows,
        digest=digest(rows),
        store_attempts=len(samples),
        verified_input_tokens=verified,
        capacity_probe_id=probe_id,
        frame_policy=describe_frame_policy(route),
        frame_measurements=frame_rows,
    )




def describe_material_levels(kind, *, block_room=480000):
    if kind in ('reading', 'request'):
        return (120000, 60000, 30000, 15000)
    if kind == 'probe':
        return (15000,)
    if kind == 'staged':
        return (0,)
    floor = 15000 if kind in ('read', 'single', 'correction') else 60000
    value = 600000 if kind in ('read', 'single', 'correction') else max(floor, block_room)
    levels = []
    while value > floor:
        levels.append(value)
        value //= 2
    return tuple(levels + [floor])


def _describe_answer_bounds(kind, targets, card_minimum):
    if kind == 'probe':
        return (5000, 1000)
    if kind in ('reading', 'request', 'correction'):
        return (67000, 18000)
    if kind == 'read':
        return (80000, card_minimum)
    if kind in ('final', 'single'):
        return (min(80000, 20000 + 1500 * targets), 6000 + 1500 * targets)
    return (60000, 15000)


def select_task_limits(route, profile, kind, *, targets=1, card_minimum=4000, calibrated=None, block_room=480000, frame_characters=40000, carried_characters=0, frame_matches_reading=False, text_room=None, minimum_targets=1, page_target_counts=None):
    """Report each material level against its serialized frame plus task, at unchanged effort."""
    if kind == 'staged':
        return dict(
            state='planner_sized',
            sizing='joint_fit',
            material_allowance=None,
            task_characters=None,
            answer_bound=None,
            levels=[],
            sample_size=0,
            largest_output_tokens=None,
        )
    levels = describe_material_levels(kind, block_room=block_room)
    if calibrated is None:
        calibrated = describe_route_capacity(route)['request_measure'] == 'calibrated'
    target_levels = [max(1, targets)] if kind in ('final', 'single') else [0]
    while target_levels[-1] > minimum_targets:
        target_levels.append(max(minimum_targets, target_levels[-1] // 2))
    usable = [row for row in profile['rows'] if row['kind'] == kind and row['task_level'] != 'unmeasured' and (row['attempts'] >= 4) and (row['completed_attempts'] >= 4 or row['at_or_over_limit'] > 0)]
    borrowed = None
    frame_policy = profile.get('frame_policy', {})
    borrowing = frame_policy.get('borrowing_ready', False) and frame_matches_reading
    frame_limit = frame_policy.get('frame_limit')
    if frame_limit is not None and frame_characters > frame_limit:
        borrowing = False
    if not usable and kind not in ('reading', 'single') and borrowing:
        usable = [row for row in profile['rows'] if row['kind'] == 'reading' and row['task_level'] != 'unmeasured' and (row['attempts'] >= 4) and (row['completed_attempts'] >= 4 or row['at_or_over_limit'] > 0)]
        borrowed = 'reading'
    output_limit = describe_route_capacity(route)['output_tokens']['value']
    candidates = []
    for level in levels:
        task_characters = frame_characters + level + (carried_characters if profile.get('frame_policy', {}).get('count_carried_state', COUNT_CARRIED_STATE) else 0)
        row_level = _find_task_level(task_characters)
        scoped = borrowed is None or (task_characters <= frame_policy.get('largest_text_characters', 0) and level <= frame_policy.get('largest_material_characters', 0))
        larger = [row for row in usable if row['task_level'] is None or (row_level is not None and row['task_level'] >= row_level)] if scoped else []
        row = min(larger, key=lambda row: row['task_level'] or float('inf')) if larger else None
        thinking = row['largest_thinking_tokens'] if row is not None else None
        reserve = (thinking * 115 + 99) // 100 if thinking is not None else None
        room = output_limit - reserve if reserve is not None else None
        if room is not None and calibrated:
            room = room * 18 // 10
        for target_count in ([page_target_counts[level]] if page_target_counts is not None else target_levels):
            default, minimum = _describe_answer_bounds(kind, target_count, card_minimum)
            attempts = row['attempts'] if row is not None else 0
            over = row['at_or_over_limit'] if row is not None else 0
            qualifies = (row is not None and over == 0 and (room is not None) and (room >= minimum)
                         and (text_room is None or task_characters <= text_room))
            state = 'fits' if qualifies else 'over_limit_expected' if row is not None else 'unmeasured'
            candidates.append(
                dict(
                    state=state,
                    qualifies=qualifies,
                    material_allowance=level,
                    frame_characters=frame_characters,
                    task_characters=task_characters,
                    task_level=row['task_level'] if row else row_level,
                    target_allowance=target_count,
                    thinking_reserve_tokens=reserve,
                    answer_room_characters=room,
                    default_answer_bound=default,
                    smallest_answer_bound=minimum,
                    sample_size=attempts,
                    measurement_attempts=row['measurement_attempts'] if row else 0,
                    at_or_over_limit=over,
                    at_or_over_limit_share=over / attempts if attempts else None,
                    largest_thinking_tokens=thinking,
                    largest_output_tokens=row['largest_output_tokens'] if row else None,
                    cli_versions=copy.deepcopy(row['cli_versions']) if row else [],
                ),
            )
    selected = next((row for row in candidates if row['qualifies']), None)
    start_rule = 'fit' if selected is not None else 'unmeasured'
    step5 = selected
    if selected is None:
        measured = [row for row in candidates if row['sample_size']]
        viable = [row for row in measured if row['at_or_over_limit_share'] < 1
                  and (text_room is None or row['task_characters'] <= text_room)]
        step5 = min(
            viable,
            key=lambda row: 1 / ((1 - row['at_or_over_limit_share']) * max(1, row['material_allowance'])),
        ) if viable else measured[-1] if measured else candidates[-1]
        risk_rows = [row for row in profile['rows'] if row['kind'] == (borrowed or kind)
                     and row['task_level'] != 'unmeasured' and row['attempts'] >= 4
                     and row['at_or_over_limit'] * 20 > row['attempts']]
        ceilings = [TASK_LEVELS[TASK_LEVELS.index(row['task_level']) - 1] if TASK_LEVELS.index(row['task_level']) else 0 for row in risk_rows]
        ceiling = min(ceilings) if ceilings else None
        below = [row for row in candidates if ceiling is not None and row['task_characters'] <= ceiling]
        selected = below[0] if measured and below else step5
        start_rule = 'below_risky_ranges' if measured and below else 'step5' if measured else 'unmeasured'
    bound = min(selected['default_answer_bound'], selected['answer_room_characters']) if selected['qualifies'] else selected['smallest_answer_bound']
    reported = []
    for level in levels:
        choices = [row for row in candidates if row['material_allowance'] == level]
        reported.append(
            copy.deepcopy(next((row for row in choices if row['qualifies']), choices[0])),
        )
    return dict(
        selected,
        answer_bound=bound,
        borrowed_kind=borrowed if selected['sample_size'] else None,
        policy=POLICY,
        start_rule=start_rule,
        step5_material_allowance=step5['material_allowance'],
        levels=reported,
    )


def derive_material_allowance(kind, start, observations, output_limit):
    levels = describe_material_levels(kind)
    allowance = start['material_allowance']
    ceiling = levels[0] if start['state'] == 'unmeasured' else allowance
    for observation in observations:
        value = observation['material_allowance'] if 'material_allowance' in observation else observation['material_characters']
        current = next((index for index in range(len(levels) - 1, -1, -1) if levels[index] >= value), 0)
        output = observation.get('output_tokens')
        if output is not None and output * 100 >= output_limit * 75:
            current = min(current + 1, len(levels) - 1)
        elif output is not None and output * 100 <= output_limit * 35:
            current = max(0, current - 1)
        allowance = min(ceiling, levels[current])
    return allowance
OUTPUT_WARNING_MESSAGE = 'The measured output profile does not establish a fitting task size for the listed turn kinds. Keep the route effort; use a smaller task after an answer reaches the output limit.'


def describe_output_warning(limits):
    uncertain = {kind: value for kind, value in limits.items() if value['state'] in ('unmeasured', 'over_limit_expected')}
    if not uncertain:
        return None
    state = 'over_limit_expected' if any((row['state'] == 'over_limit_expected' for row in uncertain.values())) else 'unmeasured'
    row = next((value for value in uncertain.values() if value['state'] == state))
    return dict(
        output=dict(
            state=state,
            sample_size=row['sample_size'],
            measurement_attempts=row['measurement_attempts'],
            at_or_over_limit=row['at_or_over_limit'],
            largest_output_tokens=row['largest_output_tokens'],
            at_or_over_limit_share=row['at_or_over_limit_share'],
            kinds=list(uncertain),
            message=OUTPUT_WARNING_MESSAGE,
        ),
    )


def describe_near_limit_attempts(records, route):
    assignments = records.get('review_assignment', {})
    limit = describe_route_capacity(route)['output_tokens']['value']
    return [dict(
        attempt_id=attempt['id'],
        assignment_id=attempt['assignment_id'],
        output_tokens=output,
        output_limit=limit,
        share=output / limit,
    ) for attempt in records.get('review_attempt', {}).values() if assignments.get(attempt.get('assignment_id'), {}).get('route_id') == route['id'] for output in [(attempt.get('usage') or {}).get('output_tokens')] if output is not None and output * 100 >= limit * 75]


def describe_final_projection(final, reading, *, entries=520000, minimums=12400):
    allowance = final.get('task_characters')
    if allowance is None:
        return None
    pool = max(0, allowance - final['frame_characters'] - minimums)
    remaining = max(0, entries - pool)
    reading_room = reading.get('material_allowance') or 15000
    return dict(
        state=final['state'],
        task_characters=allowance,
        frame_characters=final['frame_characters'],
        sample_size=final['sample_size'],
        largest_output_tokens=final['largest_output_tokens'],
        minimums=minimums,
        carried_entries=entries,
        entry_pool=pool,
        carried_reading_characters=remaining,
        reading_turns_lower_bound=math.ceil(remaining / reading_room),
        source_record='20261112235500-openness-chain-final-turn-over-route-limit-after-57-turns',
    )


def read_installed_cli_version(route):
    """Read the version of the installed CLI of a local route, as its sender reads it. An HTTPS route has none.
    The admission of an output correction calls this after its comparison of the route runtime, which on a Codex route
    already starts the program once. The second start is accepted, so that every adapter takes the same code path."""
    adapter = transport._local_adapter(route)
    if adapter is None:
        return None
    if route['adapter'] == 'claude_cli_v1':
        return adapter._cli()[1]
    return adapter.runtime().get('version')


def describe_cli_version_status(profile, installed_version):
    versions = {row['version'] for item in profile['rows'] for row in item['cli_versions']}
    return dict(
        installed=installed_version,
        measured=installed_version in versions if installed_version is not None else None,
        state='unmeasured_version' if installed_version is not None and installed_version not in versions else 'measured' if installed_version is not None else 'unknown',
    )


def describe_route_report(records, route, artifacts=None):
    profile = read_output_profile(records, route)
    limits = {kind: select_task_limits(route, profile, kind) for kind in TURN_KINDS}
    result = dict(
        route_capacity=describe_route_capacity(route, profile, records=records, artifacts=artifacts),
        outside_solved_part=describe_unsolved_reviews(),
        output_profile=profile,
        task_limits=limits,
        final_reference_projection=describe_final_projection(limits['final'], limits['reading']),
        near_limit_attempts=describe_near_limit_attempts(records, route),
    )
    warning = describe_output_warning(limits)
    if warning is not None:
        result['capacity_warning'] = warning
    return result


def describe_assignment_kind(assignment):
    if 'task' in assignment:
        return assignment['task']['kind']
    header = assignment.get('review_parts', {})
    if header.get('kind') in TURN_KINDS:
        return header['kind']
    parameters = assignment.get('prompt', {}).get('parameters', {})
    if parameters.get('session_stage') in ('request', 'final', 'page', 'closing', 'combine'):
        return 'final' if parameters['session_stage'] in ('page', 'closing') else parameters['session_stage']
    if parameters.get('reading_stage') == 'reading':
        return 'reading'
    if parameters.get('reading_stage') in ('final', 'page', 'closing'):
        return 'final'
    if parameters.get('reading_stage') == 'combine':
        return 'combine'
    if str(parameters.get('evidence_parts', '')).endswith('/part'):
        return 'read'
    if assignment.get('staged_review'):
        return 'staged'
    if parameters.get('excerpts'):
        return 'request'
    return 'single'


def describe_assignment_limits(route, profile, assignment):
    task = assignment.get('task', {})
    return select_task_limits(
        route,
        profile,
        describe_assignment_kind(assignment),
        targets=task.get('targets', 1),
        frame_characters=task.get('frame_characters', 40000),
        carried_characters=task.get('carried_characters', 0),
    )


def describe_assignment_task(records, artifacts, assignment):
    """Measure advisory work without changing the assignment that scientific digests bind."""
    if 'task' in assignment:
        return assignment['task']
    kind = describe_assignment_kind(assignment)
    if kind == 'staged':
        return dict(kind=kind, sizing='joint_fit')
    latest = max((attempt for attempt in records.get('review_attempt', {}).values()
                  if attempt.get('assignment_id') == assignment['id']
                  and attempt.get('origin') == 'instrumented' and 'task' in attempt),
                 key=lambda attempt: attempt['recorded_revision'], default=None)
    if latest is not None:
        return latest['task']
    if artifacts is not None and assignment.get('packet'):
        from .errors import ResearchError
        from .review_protocol import build_assignment_request
        from .review_excerpts import read_sent_packet
        try:
            request = build_assignment_request(records, artifacts, assignment)
            return describe_task(assignment['role'], read_sent_packet(request) or {},
                                 route=records['review_route'][assignment['route_id']], request=request)
        except (ResearchError, ValueError):
            # A capacity report must preserve the scientific report's existing refusal, also when the stored
            # packet does not decode (JSONDecodeError and UnicodeDecodeError are ValueErrors).
            pass
    return dict(kind=kind)


def describe_assignment_warning(records, assignment_id, *, artifacts=None):
    assignment = records['review_assignment'][assignment_id]
    assignment = dict(assignment, task=describe_assignment_task(records, artifacts, assignment))
    route = records['review_route'][assignment['route_id']]
    limits = describe_assignment_limits(route, read_output_profile(records, route), assignment)
    return describe_output_warning({describe_assignment_kind(assignment): limits})


def describe_open_route_reports(records, artifacts=None):
    from .errors import ResearchError
    from .review_continuation import list_chain_heads, _list_lineage, _list_recorded_finals
    assignments = records.get('review_assignment', {})
    open_ids = set()
    heads = []
    for head in list_chain_heads(records, None):
        lineage = {row['id'] for row in _list_lineage(records, assignments[head])}
        if not _list_recorded_finals(records, lineage):
            open_ids.update(lineage)
            heads.append(assignments[head])
    routes = {assignments[key]['route_id'] for key in open_ids if assignments[key]['route_id'] in records.get('review_route', {})}
    result = {}
    for route_id in sorted(routes):
        report = describe_route_report(records, records['review_route'][route_id], artifacts)
        report.pop('capacity_warning', None)
        report.pop('outside_solved_part', None)
        selected = {}
        for head in heads:
            if head['route_id'] != route_id:
                continue
            head = dict(head, task=describe_assignment_task(records, artifacts, head))
            kind = describe_assignment_kind(head)
            limits = describe_assignment_limits(
                records['review_route'][route_id],
                report['output_profile'],
                head,
            )
            if kind not in selected or limits['state'] == 'over_limit_expected' or (selected[kind]['state'] == 'fits' and limits['state'] == 'unmeasured'):
                selected[kind] = limits
        report['task_limits'].update(selected)
        if artifacts is not None:
            forecasts = []
            for head in heads:
                if head['route_id'] != route_id:
                    continue
                try:
                    forecast = describe_session_forecast(records, artifacts, head)
                except (ResearchError, json.JSONDecodeError):
                    # An advisory forecast preserves the report's existing diagnostic.
                    continue
                if forecast is not None:
                    forecasts.append(forecast)
            if forecasts:
                report['capacity_forecasts'] = forecasts
        warning = describe_output_warning(selected)
        if warning is not None:
            report['capacity_warning'] = warning
        report['near_limit_attempts'] = [row for row in report['near_limit_attempts'] if row['assignment_id'] in open_ids]
        plans = [head for head in heads if head['route_id'] == route_id and head.get('capacity_plan')]
        if plans and artifacts is not None:
            route = records['review_route'][route_id]
            try:
                installed = read_installed_cli_version(route)
            except (OSError, ValueError, KeyError, ResearchError):
                installed = None
            statuses = []
            forecasts = {}
            for head in plans:
                if 'capacity_plan_kind' in head:
                    plan = read_chain_capacity_plan(artifacts, head)
                    if head.get('reading_chain'):
                        from .openness_reading_v7 import describe_turn_forecast
                        forecasts[head['id']] = describe_turn_forecast(records, artifacts, head)
                    else:
                        forecasts[head['id']] = describe_capacity_forecast(plan, route, report['output_profile'],
                            records=records, turn_kind=head['capacity_plan_kind'])
                else:
                    plan = json.loads(artifacts.read(head['capacity_plan']['artifact']))
                statuses.append(
                    dict(assignment_id=head['id'], **describe_cli_version_status(plan['profile'], installed)),
                )
            if forecasts:
                report['capacity_forecast'] = forecasts
            report['cli_profile_status'] = dict(
                installed=installed,
                plans=statuses,
                state='unmeasured_version' if any((row['state'] == 'unmeasured_version' for row in statuses)) else 'measured' if installed is not None else 'unknown',
            )
        result[route_id] = report
    return result


def describe_work_units(role, packet):
    """Count existing work units without inventing a new partition protocol."""
    from . import openness_reading, review_problem_parts
    if packet.get('protocol') == 'exactory-review-reading-size-correction-v1':
        return {'type': 'correction', 'unit': 'string', 'count': 1}
    if packet.get('protocol') == 'exactory-reassessment-disposition-correction-v1':
        return {'type': 'correction', 'unit': 'finding', 'count': len(packet['diagnostic']['findings'])}
    plan = packet.get(review_problem_parts.KEY, {})
    if plan.get('stage') == 'part':
        count = sum(
            (end - start for key, ranges in plan['delivered_now'].items() if key != 'passages' for start, end in ranges),
        )
        return {'type': 'result_part', 'unit': 'required_note', 'count': count}
    turn = packet.get(openness_reading.TURN_KEY)
    if turn is not None:
        return {
            'type': 'openness_reading',
            'unit': 'reading_unit',
            'count': len(turn['plan']['now'] if turn.get('protocol') in openness_reading.BOUNDED_CHAIN_PROTOCOLS
                         else turn['reading_plan']['delivered_now']),
        }
    kind = 'result_final' if plan else 'openness_final' if openness_reading.RECORD_KEY in packet else 'probe' if role == 'probe' else 'ordinary'
    if kind == 'ordinary' and role == 'native_math':
        kind = 'native_' + str(packet.get('native', {}).get('kind', 'unknown'))
    return {'type': kind, 'unit': 'response', 'count': 1}


# These constants belong to POLICY. Existing chains use the values in their stored plan.
CAPACITY_PLAN_PROTOCOL = 'exactory-route-capacity-plan-v1'
CAPACITY_REQUEST_KEY = 'capacity_request'
EXCERPT_TEXT_CHARACTERS = 6000
EXCERPT_FIELDS_CHARACTERS = 700
CITED_SOURCE_CHARACTERS = 600
GAP_ROW_CHARACTERS = 400
CARD_ENTRY_CHARACTERS = 2200
DECISION_ROW_CHARACTERS = 360
NOTES_MINIMUM_CHARACTERS = 6000
NOTES_MAXIMUM_CHARACTERS = 20000
TARGET_PREFERRED_CHARACTERS = 30000
TARGET_MAXIMUM_CHARACTERS = 60000
FRAME_MAXIMUM_CHARACTERS = 200000
FRAME_UNIT_TAG_MESSAGE = ('A frame unit tag must have size zero and name an existing frame field outside '
                          'the reserved "$" namespace.')
PLAN_VIOLATED_MESSAGE = ('The exact request of this turn is larger than the stored capacity plan of its chain allows. '
                         'The plan is computed so that this cannot occur, so this is a harness defect. Keep the plan and '
                         'the request as its evidence. For an internal step that gate-auto-pass covers, use '
                         'gate-auto-pass with the recorded harness stop.')
BELOW_FLOOR_MESSAGE = ('The smallest allocation at this step of the capacity plan is larger than the room for it: '
                       'details.minimum against details.room. The room can come from the input limit of the route, '
                       'from its output profile or from the share of one target. Inspect those, then record a route '
                       'that can serve the chain with review-route. Where details.target_table is present, the step '
                       'is the admission of a series of the parts protocol v3, whose every turn carries the table of '
                       'the targets: when the characters of that table, with the prompt and the reserves of a turn, '
                       'exceed details.frame_maximum_characters, no route admits the series.')
CAPACITY_PLAN_DESCRIPTION = ('The capacity plan of a chain is fixed at its first assignment: the limits of the route, '
                             'the rule of measurement, the output profile, the frames, the inventory, the targets and '
                             'the allowances. Every later turn of the chain names the plan by its digest.')
CAPACITY_FORECAST_DESCRIPTION = ('The capacity forecast estimates the remaining turns and calls from the current '
                                 'output profile. It can change between turns. The stored plan and its allowances do '
                                 'not change with it.')


def divide_room(room, parts):
    """Give every part its serialized minimum, then share space by preferred size up to its cap."""
    from .errors import ResearchError
    if type(room) is not int or room < 0 or any(
            any(type(part[key]) is not int for key in ('minimum', 'preferred', 'maximum'))
            or not 0 <= part['minimum'] <= part['preferred'] <= part['maximum'] for part in parts):
        raise ResearchError('invalid_input', 'Room and part sizes must be nonnegative integers with minimum <= preferred <= maximum.')
    minimum = sum(part['minimum'] for part in parts)
    if minimum > room:
        raise ResearchError('review_route_capacity_below_floor', BELOW_FLOOR_MESSAGE,
                            dict(room=room, minimum=minimum, command='review-route'))
    result = [dict(copy.deepcopy(part), allowance=part['minimum']) for part in parts]
    remaining = room - minimum
    active = [part for part in result if part['allowance'] < part['maximum']]
    while remaining and active:
        weight = sum(max(1, part['preferred']) for part in active)
        shares = [remaining * max(1, part['preferred']) // weight for part in active]
        # Integer remainders have stable input order; every iteration consumes room or saturates a part.
        residue = remaining - sum(shares)
        for index in range(residue):
            shares[index] += 1
        for part, share in zip(active, shares):
            granted = min(share, part['maximum'] - part['allowance'])
            part['allowance'] += granted
            remaining -= granted
        active = [part for part in active if part['allowance'] < part['maximum']]
    return dict(room=room, minimum=minimum, parts=result, fill=remaining)


def _summarize_capacity_inventory(inventory):
    unique = {}
    for row in inventory:
        unique.setdefault(row.get('sha256', row['handle']), row)
    kinds = {}
    for row in unique.values():
        group = kinds.setdefault(row['kind'], dict(units=0, characters=0))
        group['units'] += 1
        group['characters'] += row['characters']
    return dict(digest=digest(inventory), units=len(unique),
                characters=sum(row['characters'] for row in unique.values()), by_kind=kinds)


def compute_final_target_allowances(limits, selected, targets, admission_room):
    """Decision 26: pin the answer and input counts before selecting the final form."""
    from .errors import ResearchError
    output_room = limits['output_tokens']['value']
    if limits['request_measure'] == 'calibrated':
        output_room = output_room * 18 // 10
    if output_room < _describe_answer_bounds('final', 1, 4000)[1]:
        raise ResearchError('review_route_capacity_below_floor', BELOW_FLOOR_MESSAGE,
                            dict(kind='final', reason='output_floor', room=output_room, minimum=7500, command='review-route'))
    sequence, count = [], max(1, targets)
    while True:
        sequence.append(count)
        if count == 1:
            break
        count = max(1, count // 2)
    counts, answers = {}, {}
    for level in selected['levels']:
        room = level['answer_room_characters'] if level['answer_room_characters'] is not None else output_room
        answer = next((count for count in sequence if _describe_answer_bounds('final', count, 4000)[1] <= room), 1)
        available = min(admission_room, level['material_allowance']) - NOTES_MINIMUM_CHARACTERS
        inputs = available // (EXCERPT_TEXT_CHARACTERS + EXCERPT_FIELDS_CHARACTERS)
        if inputs < 1:
            raise ResearchError('review_route_capacity_below_floor', BELOW_FLOOR_MESSAGE,
                                dict(kind='final', room=available, minimum=EXCERPT_TEXT_CHARACTERS + EXCERPT_FIELDS_CHARACTERS, command='review-route'))
        counts[level['material_allowance']] = max(1, min(answer, inputs))
        answers[level['material_allowance']] = answer
    return counts, answers


def lower_profile_frame(profile, kind, reserve):
    """The bound of a frame of kind that the measured output profile of a route class leaves, or None when the profile
    does not lower it. The frame is lowered at a measured range boundary when even its floor would exceed that range:
    below the smallest task level of kind with at least four attempts and more than 5 percent of them at or over the
    output limit. reserve is what the frame holds besides its fields (its floor, its carried state and the notice);
    when it exceeds the level below that boundary, the chain is refused."""
    from .errors import ResearchError
    unsafe = [row['task_level'] for row in profile['rows'] if row['kind'] == kind and row['attempts'] >= 4
              and row['task_level'] not in (None, 'unmeasured') and row['at_or_over_limit'] / row['attempts'] > 0.05]
    if not unsafe:
        return None
    preceding = max((level for level in TASK_LEVELS if type(level) is int and level < min(unsafe)), default=0)
    if preceding < reserve:
        raise ResearchError('review_route_capacity_below_floor', BELOW_FLOOR_MESSAGE,
                            dict(kind=kind, room=preceding, minimum=reserve, command='review-route'))
    return preceding - reserve


def plan_chain_capacity(route, profile, *, frames, inventory, targets, carried_budget=None,
                        records=None, artifacts=None, measure=None, allowance_rows_bound=None,
                        pending_requests_bound=0, final_pages=False):
    """Pin a chain's budgets; builders supply serialized field sizes and stable target handles.

    Fixture declarations and v7 assignment builders bind the returned artifact
    under their own protocol version.
    """
    from .review_refusal_notice import BOUNDED_NOTICE_CHARACTERS
    from .review_field_classes import FRAME_BINDING_PATH_PREFIX, FRAME_DESCRIPTOR_FIELD, FRAME_UNIT_FIELD_PREFIX
    from .errors import ResearchError
    limits = describe_route_capacity(route, profile, records=records, artifacts=artifacts)
    if measure is not None:
        limits['request_measure'] = measure['rule']
        ratio = measure['characters_per_token']
        room = math.floor(limits['input_tokens']['value'] * ratio)
        if limits['input_characters']['value'] is not None:
            room = min(room, limits['input_characters']['value'])
        limits['input_text_characters'].update(
            value=room, characters_per_token=ratio)
    text_room = limits['input_text_characters']['value']
    handles = [row if isinstance(row, str) else row['handle'] for row in targets]
    inventory_summary = _summarize_capacity_inventory(inventory)
    # A reading or session request carries the latest notes and allowance rows before entries exist.
    maximum_rows = []
    for handle, target in zip(handles, targets):
        counts = target if isinstance(target, dict) else {}
        overhead = counts.get('gap_rows', 0) * GAP_ROW_CHARACTERS + counts.get('source_rows', 0) * CITED_SOURCE_CHARACTERS
        maximum_rows.append(dict(handle=handle, excerpts=TARGET_MAXIMUM_CHARACTERS, rows=overhead,
                                 allowance=TARGET_MAXIMUM_CHARACTERS + overhead))
    carried_bound = NOTES_MAXIMUM_CHARACTERS + (allowance_rows_bound if allowance_rows_bound is not None
                                               else measure_capacity_value(route, maximum_rows))
    frame = {}
    rooms = {}
    for kind, fields in frames.items():
        floor = describe_material_levels(kind)[-1]
        carried_minimum = carried_bound if kind in ('reading', 'read', 'request') else 0
        if kind == 'request':
            carried_minimum += pending_requests_bound
        bound = min(sum(fields.values()), FRAME_MAXIMUM_CHARACTERS,
                    text_room - BOUNDED_NOTICE_CHARACTERS - floor - carried_minimum)
        if bound < 0:
            raise ResearchError('review_route_capacity_below_floor', BELOW_FLOOR_MESSAGE,
                                dict(kind=kind, room=text_room, minimum=sum(fields.values()) + floor +
                                     carried_minimum + BOUNDED_NOTICE_CHARACTERS, command='review-route'))
        lowered = lower_profile_frame(profile, kind, floor + carried_minimum + BOUNDED_NOTICE_CHARACTERS)
        if lowered is not None:
            bound = min(bound, lowered)
        minimums = {name[len(FRAME_UNIT_FIELD_PREFIX):]: fields[name[len(FRAME_UNIT_FIELD_PREFIX):]]
                    for name in fields if name.startswith(FRAME_UNIT_FIELD_PREFIX)}
        minimums.update((name, size) for name, size in fields.items()
                        if name == FRAME_DESCRIPTOR_FIELD
                        or name.startswith(FRAME_BINDING_PATH_PREFIX))
        descriptor_minimum = sum(minimums.values())
        if bound < descriptor_minimum:
            raise ResearchError('review_route_capacity_below_floor', BELOW_FLOOR_MESSAGE,
                dict(kind=kind, room=bound + floor + carried_minimum + BOUNDED_NOTICE_CHARACTERS,
                     minimum=descriptor_minimum + floor + carried_minimum + BOUNDED_NOTICE_CHARACTERS,
                     command='review-route'))
        remaining = bound - descriptor_minimum
        bounded_fields = {}
        unit_fields = []
        for name, size in fields.items():
            minimum = minimums.get(name, 0)
            bounded_fields[name] = min(size, minimum + remaining)
            remaining -= bounded_fields[name] - minimum
            if bounded_fields[name] < size:
                unit_fields.append(name)
        frame[kind] = dict(fields=copy.deepcopy(fields), characters=sum(fields.values()),
                           bound=bound, bounded_fields=bounded_fields, unit_fields=unit_fields)
        rooms[kind] = text_room - bound - BOUNDED_NOTICE_CHARACTERS
    admission_room = rooms.get('final', min(rooms.values()))
    if 'final' in frame:
        final = select_task_limits(route, profile, 'final', targets=len(handles),
            frame_characters=frame['final']['bound'] + BOUNDED_NOTICE_CHARACTERS, text_room=text_room,
            minimum_targets=len(handles) if allowance_rows_bound is not None else 1)
        page_room = min(admission_room, final['material_allowance'])
    else:
        page_room = admission_room
    page_counts = None
    if final_pages and 'final' in frame:
        evidence_limits = select_task_limits(route, profile, 'final', targets=len(handles),
            frame_characters=frame['final']['bound'] + BOUNDED_NOTICE_CHARACTERS, text_room=text_room,
            calibrated=limits['request_measure'] == 'calibrated', minimum_targets=len(handles))
        page_counts, answer_counts = compute_final_target_allowances(limits, evidence_limits, len(handles), admission_room)
        minimums = NOTES_MINIMUM_CHARACTERS + sum(EXCERPT_TEXT_CHARACTERS + EXCERPT_FIELDS_CHARACTERS + row['rows']
                                                  for row in maximum_rows)
        if minimums <= page_room and len(handles) <= answer_counts[final['material_allowance']]:
            page_counts = None
        else:
            final = select_task_limits(route, profile, 'final', targets=len(handles),
                frame_characters=frame['final']['bound'] + BOUNDED_NOTICE_CHARACTERS, text_room=text_room,
                calibrated=limits['request_measure'] == 'calibrated', page_target_counts=page_counts)
            page_room = min(admission_room, final['material_allowance'])
    pool = min(admission_room, carried_budget) if carried_budget is not None else admission_room
    if allowance_rows_bound is not None:
        # A one-request builder grants the room of its starting final, retaining the
        # minimums across pages for admission to report the required page count.
        target_minimums = sum(EXCERPT_TEXT_CHARACTERS + EXCERPT_FIELDS_CHARACTERS + row['rows']
                              for row in maximum_rows)
        pool = min(pool, max(page_room, NOTES_MINIMUM_CHARACTERS + target_minimums))
    parts = [dict(id='notes', minimum=NOTES_MINIMUM_CHARACTERS,
                  preferred=NOTES_MAXIMUM_CHARACTERS, maximum=NOTES_MAXIMUM_CHARACTERS)]
    for handle, target in zip(handles, targets):
        counts = target if isinstance(target, dict) else {}
        overhead = counts.get('gap_rows', 0) * GAP_ROW_CHARACTERS + counts.get('source_rows', 0) * CITED_SOURCE_CHARACTERS
        minimum = EXCERPT_TEXT_CHARACTERS + EXCERPT_FIELDS_CHARACTERS + overhead
        maximum = min(TARGET_MAXIMUM_CHARACTERS + overhead, page_room // 2)
        if minimum > maximum and page_counts is None:
            raise ResearchError('review_route_capacity_below_floor', BELOW_FLOOR_MESSAGE,
                                dict(room=maximum, minimum=minimum, target=handle, command='review-route'))
        parts.append(dict(id=handle, minimum=minimum, preferred=min(TARGET_PREFERRED_CHARACTERS + overhead, maximum),
                          maximum=maximum, overhead=overhead))
    if page_counts is not None:
        from .review_final_pages import allocate_final_targets
        allocated = allocate_final_targets(page_room, page_counts[final['material_allowance']], parts[0], parts[1:])
        notes = allocated['notes']
        # Each target has its own grant; no growing aggregate is divided into one request.
        carried = dict(room=page_room, minimum=parts[0]['minimum'], parts=[dict(parts[0], allowance=notes)] + allocated['targets'])
    else:
        carried = divide_room(pool, parts)
    allocations = [dict(handle=row['id'], excerpts=row['allowance'] - row.get('rows', row['overhead']),
                        rows=row.get('rows', row['overhead']), allowance=row['allowance']) for row in carried['parts'][1:]]
    notes = carried['parts'][0]['allowance']
    allowance_rows = (allowance_rows_bound if allowance_rows_bound is not None
                      else measure_capacity_value(route, allocations))
    # Splitting all units to the floor gives the largest card count, independent of the planned turn count.
    unique_units = {row.get('sha256', row['handle']): row for row in inventory}
    cards = sum(max(1, math.ceil(row['characters'] / describe_material_levels('read')[-1]))
                for row in unique_units.values())
    card_reserve = cards * CARD_ENTRY_CHARACTERS
    late_reserve = pool // 10
    card_budget = max(0, pool - card_reserve - late_reserve)
    tasks = {}
    for kind, value in frame.items():
        carried_characters = notes + allowance_rows if kind in ('reading', 'read', 'request') else 0
        if kind == 'request':
            carried_characters += pending_requests_bound
        selected = select_task_limits(route, profile, kind, targets=len(handles),
            frame_characters=value['bound'] + BOUNDED_NOTICE_CHARACTERS,
            carried_characters=carried_characters, calibrated=limits['request_measure'] == 'calibrated', text_room=text_room)
        if allowance_rows_bound is not None and kind == 'final':
            selected = select_task_limits(route, profile, kind, targets=len(handles),
                frame_characters=value['bound'] + BOUNDED_NOTICE_CHARACTERS,
                calibrated=limits['request_measure'] == 'calibrated', text_room=text_room, minimum_targets=len(handles),
                page_target_counts=page_counts)
        level_limits = select_task_limits(route, profile, kind, targets=selected['target_allowance'],
            frame_characters=value['bound'] + BOUNDED_NOTICE_CHARACTERS,
            carried_characters=carried_characters, calibrated=limits['request_measure'] == 'calibrated', text_room=text_room,
            minimum_targets=len(handles) if allowance_rows_bound is not None and kind == 'final' else 1,
            page_target_counts=page_counts if kind == 'final' else None)
        selected['levels'] = level_limits['levels']
        tasks[kind] = dict(selected, carried_characters=carried_characters,
                           notice_characters=BOUNDED_NOTICE_CHARACTERS)
        if kind == 'request' and pending_requests_bound:
            tasks[kind]['carried_components'] = dict(notes=notes, allowances=allowance_rows,
                                                     pending_requests=pending_requests_bound)
        policy_ceiling = (describe_material_levels(kind)[0] if selected['state'] == 'unmeasured'
                          else selected['material_allowance'])
        input_ceiling = max(row['material_allowance'] for row in selected['levels']
                            if row['task_characters'] <= text_room and row['material_allowance'] <= policy_ceiling)
        tasks[kind]['adaptation'] = dict(lower_at_percent=75, raise_at_percent=35,
                                         policy_ceiling=policy_ceiling, ceiling=input_ceiling)
        tasks[kind]['request_bound'] = dict(text_characters=selected['task_characters'],
            characters=limits['input_characters']['value'], tokens_upper=limits['input_tokens']['value'])
        minimum = value['bound'] + carried_characters + BOUNDED_NOTICE_CHARACTERS + describe_material_levels(kind)[-1]
        if minimum > text_room:
            raise ResearchError('review_route_capacity_below_floor', BELOW_FLOOR_MESSAGE,
                                dict(kind=kind, room=text_room, minimum=minimum, command='review-route'))
    pinned_profile = dict(copy.deepcopy(profile), states={kind: task['state'] for kind, task in tasks.items()})
    measure_rule = dict(rule=limits['request_measure'],
            characters_per_token=(CLAUDE_CHARACTERS_PER_TOKEN if route['adapter'] == 'claude_cli_v1'
                                  else CODEX_CHARACTERS_PER_TOKEN) if limits['request_measure'] == 'calibrated' else None,
            count_carried_state=COUNT_CARRIED_STATE, non_ascii_limit=0.05, ratio_margin=TOKEN_RATIO_MARGIN)
    if measure is not None:
        measure_rule.update(copy.deepcopy(measure))
    result = dict(protocol=CAPACITY_PLAN_PROTOCOL, policy=POLICY, route_class=describe_route_class(route),
        limits=copy.deepcopy(limits), measure=measure_rule,
        profile=pinned_profile, frame=frame, inventory=inventory_summary,
        targets=dict(handles=handles, digest=digest(handles)),
        allocation=dict(rooms=rooms, admission_room=admission_room, page_room=page_room, carried=carried, targets=allocations, notes=notes,
            carried_turn_pool=pool, card_rate=card_budget / max(1, inventory_summary['characters']),
            card_reserve=card_reserve, card_budget=card_budget, late_unit_reserve=late_reserve,
            largest_card_count=cards, entry_sizes=dict(excerpt_text=EXCERPT_TEXT_CHARACTERS,
                excerpt_fields=EXCERPT_FIELDS_CHARACTERS, cited_source=CITED_SOURCE_CHARACTERS,
                gap=GAP_ROW_CHARACTERS, card=CARD_ENTRY_CHARACTERS, decision=DECISION_ROW_CHARACTERS)), task=tasks)

    if page_counts is not None:
        result['allocation']['final_form'] = 'pages'
    return result


def read_chain_capacity_plan(artifacts, assignment):
    """Read the authenticated artifact; never replan a stored chain from current priors."""
    from .errors import ResearchError
    reference = assignment['capacity_plan']
    plan = json.loads(artifacts.read(reference['artifact']))
    if reference['protocol'] != CAPACITY_PLAN_PROTOCOL or digest(plan) != reference['digest']:
        raise ResearchError('artifact_corrupt', 'The stored capacity plan does not match its pinned digest.')
    return plan


def describe_capacity_forecast(plan, route, profile, *, records=None, turn_kind=None,
                               remaining_inventory=None, remaining_targets=None, completed_kinds=(), observations_by_kind=None):
    """Compute advisory calls separately from the pinned budgets, including expected replacements."""
    by_kind = {}
    selected = {}
    inventory = (_summarize_capacity_inventory(remaining_inventory) if remaining_inventory is not None
                 else plan['inventory'])
    handles = plan['targets']['handles'] if remaining_targets is None else remaining_targets
    total_characters = inventory['characters']
    for kind in plan['task']:
        pinned = derive_plan_task_limits(plan, kind, (observations_by_kind or {}).get(kind, ()))
        current = select_task_limits(route, profile, kind, targets=len(handles),
            frame_characters=plan['frame'][kind]['bound'] + pinned['notice_characters'],
            carried_characters=pinned['carried_characters'])
        # Current priors estimate the cost of the pinned task; they do not choose a new allowance.
        sample = next(row for row in current['levels'] if row['material_allowance'] == pinned['material_allowance'])
        current.update(sample)
        current['target_allowance'] = pinned['target_allowance']
        selected[kind] = dict(current, kind=kind)
        allowance = pinned['material_allowance']
        if kind in ('reading', 'read', 'request'):
            turns = math.ceil(total_characters / allowance)
            largest = math.ceil(total_characters / describe_material_levels(kind)[-1])
        elif kind == 'final':
            entries = [row for row in plan['allocation']['targets'] if row['handle'] in handles]
            pages = count_capacity_final_turns(allowance, entries, plan['allocation']['notes'],
                                          max(1, current['target_allowance']))
            turns = sum(pages.values())
            largest = sum(count_capacity_final_turns(describe_material_levels(kind)[-1], entries,
                                                 plan['allocation']['notes'], 1).values())
        else:
            turns = 1
            largest = 1
        if kind in completed_kinds:
            turns = 0
            largest = 0
        share = current['at_or_over_limit_share']
        by_kind[kind] = dict(turns=turns, **(pages if kind == 'final' else {}), material_allowance=allowance, state=current['state'],
            at_or_over_limit_share=share, sample_size=current['sample_size'],
            expected_calls=0 if not turns else turns / (1 - share) if share is not None and share < 1 else None,
            largest_state_turns=largest)
    expected = [row['expected_calls'] for row in by_kind.values()]
    return dict(profile_digest=profile['digest'], by_kind=by_kind, units=copy.deepcopy(inventory['by_kind']),
        basis='remaining_inputs' if remaining_inventory is not None or remaining_targets is not None else 'initial_inventory',
        turns=sum(row['turns'] for row in by_kind.values()),
        largest_state_turns=sum(row['largest_state_turns'] for row in by_kind.values()),
        expected_calls=sum(expected) if all(value is not None for value in expected) else None,
        next_call=describe_next_capacity_call(records or {}, route, selected[turn_kind or next(iter(selected))]),
        capacity_warning=dict(input=not all(row['request_bound']['text_characters'] <=
            plan['limits']['input_text_characters']['value'] for row in plan['task'].values()),
            output=describe_output_warning(selected)))


def compare_plan_request(route, request, plan, kind, *, observations=(), binding=None):
    """Measure the exact wire text under the pinned character and token rules."""
    measured = measure_request(route, request)
    rule = plan['measure']
    calibrated = rule['rule'] == 'calibrated' and measured['non_ascii_share'] <= rule['non_ascii_limit']
    measured['tokens_upper'] = (math.ceil(measured['text_characters'] / rule['characters_per_token'])
                                if calibrated else measured['utf8_bytes'])
    measured['measure'] = 'calibrated' if calibrated else 'bytes'
    measured['characters_per_token'] = rule['characters_per_token'] if calibrated else None
    if binding is None:
        from .review_excerpts import read_sent_packet
        sent = read_sent_packet(request) or {}
        binding = sent.get('session_turn', sent.get('session_final', sent.get('session_combine', sent.get('reading_turn', sent.get('reading_final',
            sent.get('reading_combine', sent.get('review_parts', {})))))))
    from .openness_reading import BOUNDED_CHAIN_PROTOCOLS
    if binding.get('protocol') in BOUNDED_CHAIN_PROTOCOLS + ('exactory-review-parts-v3',
                                                           'exactory-independent-review-sources-v4'):
        bounds = binding['capacity']
        observations = [dict(material_allowance=bounds.get('level_material_allowance', bounds['material_allowance']))]
    bounds = derive_plan_task_limits(plan, ('final' if kind == 'combine' and 'combine' not in plan['task'] else kind),
                                    observations)['request_bound']
    comparisons = {name: dict(value=measured[name], bound=value,
                              fits=value is None or measured[name] <= value)
                   for name, value in bounds.items()}
    measured['fits'] = all(row['fits'] for row in comparisons.values())
    return measured, comparisons, observations, binding


def describe_plan_preflight(records, route, request, plan, kind, *, observations=()):
    """Compare the exact native text with the pinned rule and bound; forecasts remain advisory."""
    from .review_preflight import PLANNED_PROTOCOL
    measured, comparisons, observations, binding = compare_plan_request(
        route, request, plan, kind, observations=observations)
    forecast = describe_capacity_forecast(plan, route, read_output_profile(records, route), records=records,
        turn_kind=kind, observations_by_kind={kind: observations})
    if binding.get('protocol') == 'exactory-review-parts-v3':
        apply_final_page_forecast(forecast, binding.get('final_forecast'))
    return dict(protocol=PLANNED_PROTOCOL, request_measure=measured,
        plan_comparison=dict(digest=digest(plan), kind=kind, fits=measured['fits'], sizes=comparisons),
        capacity_forecast=forecast)


def take_capacity_request(packet):
    """Separate the internal plan declaration from the digested delivery."""
    declaration = packet.pop(CAPACITY_REQUEST_KEY, None)
    if declaration is not None:
        packet.pop('digest', None)
        packet['digest'] = digest(packet)
    return declaration


def prepare_assignment_capacity(records, artifacts, route, declaration):
    """Validate a builder declaration once at assignment admission and publish or reuse its plan."""
    from .operations import fields, text
    from .errors import ResearchError
    from .review_field_classes import FRAME_UNIT_FIELD_PREFIX
    fields(declaration, ('kind',), ('plan', 'frames', 'inventory', 'targets', 'carried_budget',
                                  'measure', 'allowance_rows_bound', 'pending_requests_bound', 'final_pages'))
    if 'plan' in declaration:
        fields(declaration, ('kind', 'plan'))
        reference = declaration['plan']
        fields(reference, ('protocol', 'digest', 'artifact'))
        plan = read_chain_capacity_plan(artifacts, dict(capacity_plan=reference))
        if plan['route_class'] != describe_route_class(route):
            raise ResearchError('invalid_input', 'A continued capacity plan keeps its route class.')
    else:
        fields(declaration, ('kind', 'frames', 'inventory', 'targets'),
               ('carried_budget', 'measure', 'allowance_rows_bound', 'pending_requests_bound', 'final_pages'))
        frames, inventory, targets = (declaration[key] for key in ('frames', 'inventory', 'targets'))
        if not isinstance(frames, dict) or not frames or any(kind not in TURN_KINDS or kind == 'staged' for kind in frames):
            raise ResearchError('invalid_input', 'A capacity declaration needs bounded frames for supported turn kinds.')
        for frame in frames.values():
            if not isinstance(frame, dict) or any(type(size) is not int or size < 0 for size in frame.values()):
                raise ResearchError('invalid_input', 'Frame fields state their serialized nonnegative character sizes.')
            for name, size in frame.items():
                if name.startswith(FRAME_UNIT_FIELD_PREFIX):
                    target = name[len(FRAME_UNIT_FIELD_PREFIX):]
                    if size != 0 or not target or target not in frame or target.startswith('$'):
                        raise ResearchError('invalid_input', FRAME_UNIT_TAG_MESSAGE)
        if not isinstance(inventory, list) or not isinstance(targets, list):
            raise ResearchError('invalid_input', 'A capacity inventory and its targets must be lists.')
        unit_handles = []
        for row in inventory:
            fields(row, ('handle', 'kind', 'characters'), ('sha256',))
            text(row['handle'], 'Unit handle')
            text(row['kind'], 'Unit kind')
            if type(row['characters']) is not int or row['characters'] < 0:
                raise ResearchError('invalid_input', 'An inventory unit states its nonnegative serialized characters.')
            unit_handles.append(row['handle'])
        handles = []
        for target in targets:
            if isinstance(target, dict):
                fields(target, ('handle',), ('source_rows', 'gap_rows'))
                if any(type(count) is not int or count < 0 for key, count in target.items() if key != 'handle'):
                    raise ResearchError('invalid_input', 'Target row counts must be nonnegative integers.')
                handle = target['handle']
            else:
                handle = target
            text(handle, 'Target handle')
            handles.append(handle)
        if len(set(handles)) != len(handles) or len(set(unit_handles)) != len(unit_handles):
            raise ResearchError('invalid_input', 'Capacity target and unit handles must be unique.')
        if declaration['kind'] not in frames:
            raise ResearchError('invalid_input', 'The assignment turn kind must have a frame in its capacity plan.')
        budget = declaration.get('carried_budget')
        if budget is not None and (type(budget) is not int or budget < 0):
            raise ResearchError('invalid_input', 'The carried budget must be a nonnegative integer.')
        pending_bound = declaration.get('pending_requests_bound', 0)
        if (type(pending_bound) is not int or pending_bound < 0
                or pending_bound and 'request' not in frames):
            raise ResearchError('invalid_input',
                'pending_requests_bound must be a nonnegative integer, and a value above zero needs a capacity '
                'plan that holds a request turn.')
        plan = plan_chain_capacity(route, read_output_profile(records, route), frames=frames,
                                   inventory=inventory, targets=targets, carried_budget=budget,
                                   measure=declaration.get('measure'),
                                   allowance_rows_bound=declaration.get('allowance_rows_bound'),
                                   pending_requests_bound=pending_bound, final_pages=declaration.get('final_pages', False),
                                   records=records, artifacts=artifacts)
        from .review_protocol import _put_json
        reference = dict(protocol=CAPACITY_PLAN_PROTOCOL, digest=digest(plan), artifact=_put_json(artifacts, plan))
    if declaration['kind'] not in plan['task']:
        raise ResearchError('invalid_input', 'The assignment turn kind must have a frame in its capacity plan.')
    return dict(capacity_plan=copy.deepcopy(reference), capacity_plan_kind=declaration['kind'])


def describe_assignment_capacity(records, artifacts, assignment):
    """Expose a stored plan and a live forecast outside the immutable assignment."""
    plan = read_chain_capacity_plan(artifacts, assignment)
    route = records['review_route'][assignment['route_id']]
    forecast = describe_capacity_forecast(plan, route, read_output_profile(records, route), records=records,
        turn_kind=assignment['capacity_plan_kind'])
    if assignment.get('review_parts', {}).get('protocol') == 'exactory-review-parts-v3':
        apply_final_page_forecast(forecast, assignment.get('review_parts_plan'))
    return dict(capacity_plan=plan, capacity_forecast=forecast)


def apply_final_page_forecast(forecast, counts):
    """Prefer the fixed final packing to an earlier grant-only estimate."""
    if not counts or 'pages' not in counts:
        return
    final = forecast['by_kind']['final']
    before = final['turns']
    final.update({key: counts[key] for key in ('pages', 'condensing_turns', 'closing_pages', 'repeated_pages', 'forecast')})
    final['turns'] = final['pages'] + final['condensing_turns'] + final['closing_pages']
    share = final['at_or_over_limit_share']
    final['expected_calls'] = final['turns'] / (1 - share) if share is not None and share < 1 else None
    forecast['turns'] += final['turns'] - before
    calls = [row['expected_calls'] for row in forecast['by_kind'].values()]
    forecast['expected_calls'] = sum(calls) if all(value is not None for value in calls) else None
    forecast['basis'] = 'final_page_plan'


def derive_plan_task_limits(plan, kind, observations=(), *, notice_characters=0, fixed_notice_ceiling=False):
    """Derive allowances from pinned levels and authenticated observations supplied by the verifier."""
    task = copy.deepcopy(plan['task'][kind])
    levels = [row['material_allowance'] for row in task['levels']]
    allowance = task['material_allowance']
    adaptation = task['adaptation']
    output_limit = plan['limits']['output_tokens']['value']
    for observation in observations:
        outcome = observation.get('outcome')
        if outcome is not None and outcome not in (
                'output_over_cap', 'input_over_limit', 'response_over_limit', 'timeout', 'provider_refused'):
            continue
        value = observation.get('material_allowance', observation.get('material_characters', allowance))
        index = next((index for index in range(len(levels) - 1, -1, -1) if levels[index] >= value), 0)
        output = observation.get('output_tokens')
        if outcome is not None or output is not None and output * 100 >= output_limit * adaptation['lower_at_percent']:
            index = min(index + 1, len(levels) - 1)
        elif output is not None and output * 100 <= output_limit * adaptation['raise_at_percent']:
            index = max(0, index - 1)
        allowance = min(adaptation['ceiling'], levels[index])
    if allowance != task['material_allowance']:
        selected = next(row for row in task['levels'] if row['material_allowance'] == allowance)
        task.update(copy.deepcopy(selected))
        task['answer_bound'] = (min(selected['default_answer_bound'], selected['answer_room_characters'])
                                if selected['qualifies'] else selected['smallest_answer_bound'])
        task['request_bound']['text_characters'] = selected['task_characters']
    if notice_characters:
        task.update(level_material_allowance=allowance, notice_characters=notice_characters,
                    material_allowance=max(levels[-1], allowance - notice_characters))
        if not fixed_notice_ceiling:
            task['task_characters'] = (plan['frame'][kind]['bound'] + task.get('carried_characters', 0)
                                       + task['material_allowance'] + notice_characters)
            task['request_bound']['text_characters'] = task['task_characters']
    return task


def derive_turn_task_limits(records, artifacts, assignment, *, kind=None, notice_characters=0,
                            response_replacement=None):
    """Read the chain's attempts against its stored plan; later profiles cannot change an allowance."""
    from . import openness_reading, review_failure_class as failures

    if assignment.get('review_parts', {}).get('protocol') == 'exactory-review-parts-v3':
        from .review_parts_v3 import derive_series_task_limits
        return derive_series_task_limits(records, artifacts, assignment, kind=kind, notice_characters=notice_characters)
    plan = read_chain_capacity_plan(artifacts, assignment)
    kind = kind or assignment.get('capacity_plan_kind') or describe_assignment_kind(assignment)
    identifiers = failures.list_capacity_chain_assignments(records, assignment)
    # Older identical retries and refusal replacements did not consume response
    # limits. Only explicit capacity replacements apply the new reduction.
    response_origins = {response_replacement}
    for identifier in identifiers:
        member = records['review_assignment'][identifier]
        if (member.get('capacity_replacement_of')
                and member.get('recorded_revision', 0) <= assignment.get('recorded_revision', 0)):
            response_origins.add(member['capacity_replacement_of'])
    observations = []
    for attempt in sorted(records.get('review_attempt', {}).values(),
                          key=lambda row: (row.get('recorded_revision', 0), row['id'])):
        if attempt['assignment_id'] not in identifiers:
            continue
        member = records['review_assignment'][attempt['assignment_id']]
        task = attempt.get('task') or describe_assignment_task(records, None, member)
        if member.get('capacity_plan_kind', task['kind']) != kind or member['route_id'] != assignment['route_id']:
            continue
        classification = failures.classify_attempt(records, artifacts, attempt)
        if (classification and classification['outcome'] == 'response_over_limit'
                and member['id'] not in response_origins):
            continue
        observation = dict(output_tokens=(attempt.get('usage') or {}).get('output_tokens'),
                           outcome=classification['outcome'] if classification else None)
        if kind == 'final' and (plan['measure'].get('margin_applied') or member.get('session_chain')):
            packet = json.loads(artifacts.read(member['packet']))
            if attempt.get('material') or packet.get('session_final', packet.get('reading_final', {})).get('material_request'):
                # This release retries a material part by halving its text
                # bound. It keeps the final's already granted input material.
                observation.update(output_tokens=None, outcome=None)
        value = task.get('level_material_allowance', task.get('material_allowance', task.get('material_characters')))
        if value is not None:
            observation['material_allowance'] = value
        observations.append(observation)
    selected = derive_plan_task_limits(plan, kind, observations, notice_characters=notice_characters)
    if plan['measure'].get('margin_applied'):
        ratio = plan['measure']['characters_per_token']
        for attempt in records.get('review_attempt', {}).values():
            if attempt['assignment_id'] in identifiers:
                measured = measure_attempt_ratio(attempt, margin=plan['measure']['ratio_margin'])
                if measured is not None:
                    ratio = min(ratio, measured)
        room = math.floor(plan['limits']['input_tokens']['value'] * ratio)
        ceiling = selected.get('level_material_allowance', selected['material_allowance'])
        fitting = [row['material_allowance'] for row in plan['task'][kind]['levels']
                   if row['task_characters'] <= room and row['material_allowance'] <= ceiling]
        if fitting and max(fitting) < ceiling:
            selected = derive_plan_task_limits(plan, kind, [dict(material_allowance=max(fitting))],
                                                notice_characters=notice_characters)
    return selected


CAPACITY_EFFORT_MESSAGE = ('The harness keeps this review on its route and at its effort. Only the owner changes the '
                           'effort: record a route with the other effort with review-route.')
OUTPUT_OVER_CAP_DECISION_MESSAGE = ('No smaller task that the protocol admits is left for this turn within its recovery '
                                    'allowance. at_or_over_limit_share, profile_rows and attempts show what was '
                                    'measured. The owner decides whether the review moves to a route with another '
                                    'effort or another output limit; record that route with review-route.')
# The condition of the answer Move to another route when the floor of the turn comes from the measured output profile
# of the class of its route (an output cap of a chain with a capacity plan), which every route of that class shares.
OUTPUT_CLASS_ROUTE_CONDITION = (
    'The new route must differ from the stopped route in its adapter, its model or its effort: a route of the same '
    'three shares the measured output profile that lowered this turn below its floor, and the store refuses its first '
    'assignment with review_route_capacity_below_floor.')
CAPACITY_DECISION_MESSAGE = ('This protocol has no smaller task for this turn on this route. The steps of the answer '
                             'move the review to another route. required_unit, when present, names the unit of a '
                             'later release that gives this protocol a smaller task.')
# details.message for a turn of a final (a final in one request, a page, a closing turn or a condensing turn) that
# ended at the output limit and has no smaller task, in a chain that takes pages under protocol v7 or the math
# protocol v2. The plan of review-series carries it with the one repeated run and with the decision stop
# review_output_over_cap that follows.
FINAL_FLOOR_DECISION_TEXT = (
    'This turn of a final ended at the output limit of the route, and its chain holds no smaller task for it. '
    'details.range_not_served states the smallest tasks of such a chain, and details.at_or_over_limit_share, '
    'details.profile_rows and details.attempts show what was measured. review-series first plans one more run of '
    'the same turn. When that run also ends at the limit, review-series stops, and the owner decides between the '
    'answers of details.decision. When details.successor is present, the answer that details.export_message names '
    'starts a new chain over a new packet with the same reviewer, and details.successor states the admission of '
    'that chain and what it carries. The answer Move to another route takes the review to a route with another '
    'effort or another output limit; record that route with review-route.')


def list_capacity_recovery_rows():
    """D1 11.2: every installed kind and protocol has a handler or explicitly has none.

    Reading-v7-turns adds its reading/material-level row when that builder ships.
    Parts v3, session rules v4 and final pages likewise add their own rows, never change legacy packets.
    """
    from . import openness_reading, review_excerpts, review_parts, review_problem_parts
    from . import review_protocol, review_staged, review_output_correction, bar_sources

    rows = []
    for version in (openness_reading.PROTOCOL_V1, openness_reading.PROTOCOL_V2, openness_reading.PROTOCOL,
                    openness_reading.PROTOCOL_V4, openness_reading.PROTOCOL_V5, openness_reading.PROTOCOL_V6,
                    openness_reading.MATH_PROTOCOL):
        for kind in ('reading', 'final'):
            row = dict(kind=kind, protocol=version, handler='nothing')
            if version != openness_reading.MATH_PROTOCOL:
                row['required_unit'] = 'reading-v7-turns'
            rows.append(row)
    for version in openness_reading.BOUNDED_CHAIN_PROTOCOLS:
        for kind in ('reading', 'final', 'combine'):
            rows.append(dict(kind=kind, protocol=version,
                             handler='final_v7' if kind == 'combine' else kind + '_v7'))
            if kind == 'final':
                rows[-1]['forms'] = ['request', 'page', 'closing']
    for kind in ('request', 'final', 'combine'):
        rows.append(dict(kind=kind, protocol='exactory-independent-review-sources-v4',
                         handler=('final' if kind == 'combine' else kind) + '_session_v4'))
        if kind == 'final':
            rows[-1]['forms'] = ['request', 'page', 'closing']
    for kind in review_parts.KINDS:
        rows.append(dict(kind=kind, protocol=review_parts.PROTOCOL,
                         handler='parts_v2_read' if kind == 'read' else 'nothing'))
    for kind in review_parts.KINDS:
        rows.append(dict(kind=kind, protocol='exactory-review-parts-v3', handler='parts_v3'))
        if kind == 'final':
            rows[-1]['forms'] = ['request', 'page', 'closing', 'material']
        elif kind == 'combine':
            rows[-1]['forms'] = ['scientific', 'condense']
    # Its frozen final also carries reviewer_excerpts, so its measured kind is request.
    for kind in ('read', 'request'):
        rows.append(dict(kind=kind, protocol=review_problem_parts.PROTOCOL, handler='nothing'))
    for version in (review_excerpts.PROTOCOL_V1, review_excerpts.PROTOCOL, review_excerpts.SESSION_PROTOCOL):
        rows.append(dict(kind='request', protocol=version, handler='nothing'))
    for version in dict.fromkeys((review_protocol.PROTOCOL, review_protocol._VERIFICATION_PROTOCOL,
                                 bar_sources.PROTOCOL, review_protocol._PROBLEM_PROTOCOL_V1,
                                 review_protocol._PROBLEM_PROTOCOL, review_protocol._PROBLEM_RESULT_PROTOCOL_V3,
                                 review_protocol._PROBLEM_RESULT_PROTOCOL_V4, review_protocol.PROBLEM_PROTOCOL)):
        rows.append(dict(kind='single', protocol=version, handler='single_request_series'))
    rows.append(dict(kind='staged', protocol=review_staged.PROTOCOL, handler='staged_controller'))
    rows.append(dict(kind='correction', protocol=review_output_correction.PROTOCOL, handler='nothing',
                     next='refusal_replacement'))
    from .review_size_correction import PROTOCOL as SIZE_PROTOCOL
    rows.append(dict(kind='correction', protocol=SIZE_PROTOCOL, handler='nothing', next='refusal_replacement'))
    for adapter in tuple(transport.LOCAL_ADAPTERS) + (transport.ADAPTER,):
        rows.append(dict(kind='probe', protocol=adapter, handler='nothing', next='route_unverified'))
    return rows


def describe_capacity_recovery_row(assignment, packet, route):
    from . import openness_reading, review_excerpts, review_parts, review_problem_parts, review_staged
    from .review_protocol import PROTOCOL

    kind = describe_task_kind(assignment['role'], packet)
    version = (packet.get('source_rules') if 'session_turn' in packet or 'session_final' in packet or 'session_combine' in packet
               else openness_reading.find_protocol(packet))
    if version is None:
        if kind in review_parts.KINDS and review_parts.KEY in packet:
            version = packet[review_parts.KEY]['protocol']
        elif 'problem_evidence_parts' in packet:
            version = review_problem_parts.PROTOCOL
        elif kind == 'request':
            version = packet[review_excerpts.KEY]['protocol']
        elif kind == 'staged':
            version = review_staged.PROTOCOL
        elif kind == 'probe':
            version = route['adapter']
        else:
            version = packet.get('protocol', PROTOCOL)
    row = next(row for row in list_capacity_recovery_rows()
               if row['kind'] == kind and row['protocol'] == version)
    # A repair is the existing initial-size handler even when its ordinary packet is single.
    from .review_parts_repair import applies
    if applies(assignment, packet) and kind not in ('read', 'combine', 'check', 'final'):
        row = dict(row, handler='context_repair')
    return row


def describe_capacity_decision(records, artifacts, assignment, outcome, details):
    """Use D2's role-specific route steps for the decision member of R52."""
    from .review_failure_class import OUTCOME_CODES, ROUTE_DECISION_QUESTION
    from .review_plan_steps import select_route_steps, describe_step
    from . import openness_reading as reading, openness_reading_v7 as v7, review_protocol as protocol
    packet = (protocol._read_json(artifacts, assignment['packet'])
              if outcome == 'output_over_cap' and assignment.get('reading_chain') else {})
    version = reading.find_protocol(packet)
    final_pages = ('pages' in v7.PROTOCOL_DESCRIPTIONS.get(version, v7.PROTOCOL_DESCRIPTIONS[v7.PROTOCOL])['list_final_forms']()
                   or bool(assignment.get('reading_chain', {}).get('final_page_plan')))

    # Diagnostics without a native packet can name route setup, but cannot fill an attestation.
    numbers = (select_route_steps(records, artifacts, assignment)
               if assignment['role'] != 'native_math' or assignment.get('context', {}).get('native_packet')
               else [7])
    if numbers in ([4], [5]):
        numbers = [7] + numbers
    checked_math_export = False
    if version == reading.MATH_PROTOCOL_V2 and outcome == 'output_over_cap':
        from .errors import ResearchError
        from .native_review import load_packet
        from .review_math_handoff import find_recovery_mode
        native = load_packet(artifacts, assignment['context']['native_packet'], assignment['reviewer_id'])
        # Step 5 names this head as its native predecessor only where the admission of the store takes that link.
        try:
            checked_math_export = find_recovery_mode(records, artifacts, assignment, native) is not None
        except ResearchError:
            checked_math_export = False
    steps = [describe_step(records, artifacts, assignment, number, checked_export=checked_math_export)
             for number in numbers]
    if details.get('required_unit'):
        for step in steps:
            if step['id'] in (4, 5):
                step['prerequisites'].insert(0, dict(condition='The installed release holds ' + details['required_unit'] + '.'))
    details = dict(details, message=(OUTPUT_OVER_CAP_DECISION_MESSAGE if outcome == 'output_over_cap'
                                    else CAPACITY_DECISION_MESSAGE))
    if (final_pages and outcome == 'output_over_cap' and details.get('protocol') in v7.PROTOCOL_DESCRIPTIONS
            and details.get('kind') in ('final', 'combine')):
        details['message'] = FINAL_FLOOR_DECISION_TEXT
    answers = [dict(answer='Move to another route', steps=steps)]
    if outcome == 'output_over_cap' and assignment.get('capacity_plan'):
        # The condition stands where the store refuses a route of this class instead of starting the review in an
        # earlier form. That needs a head that keeps its form: a recorded series of the parts protocol v3, as the
        # admission of its repair reads it (select_series_protocols). A session of the rules v4 and a chain of a
        # reading protocol start a new chain in an earlier form when their admission refuses. It also needs the
        # output profile of the class to refuse the frame of this turn (its kind as derive_turn_task_limits reads
        # it), the rule of plan_chain_capacity; the reserve is the floor of the frame and the notice.
        from .errors import ResearchError
        from .review_parts import select_series_protocols
        from .review_parts_v3 import PROTOCOL as PARTS_V3_PROTOCOL
        from .review_refusal_notice import BOUNDED_NOTICE_CHARACTERS
        protocols, recorded = select_series_protocols(records, artifacts, {}, head=assignment)
        if recorded and protocols == (PARTS_V3_PROTOCOL,):
            kind = assignment.get('capacity_plan_kind') or describe_assignment_kind(assignment)
            profile = read_output_profile(records, records['review_route'][assignment['route_id']])
            try:
                lower_profile_frame(profile, kind, describe_material_levels(kind)[-1] + BOUNDED_NOTICE_CHARACTERS)
            except ResearchError:
                answers[0]['condition'] = OUTPUT_CLASS_ROUTE_CONDITION
    if checked_math_export and 5 in numbers:
        from .review_math_handoff import find_successor
        from .review_continuation import describe_checked_math_export, describe_native_math_stop
        recovered = find_successor(records, assignment)
        if recovered is not None:
            details['successor_assignment_id'] = recovered['id']
            answers = [dict(answer='Go on with the chain that details.successor_assignment_id names', steps=[
                dict(command='review-series', payload=dict(assignment_id=recovered['id']), chooses=[])])]
        else:
            index = numbers.index(5)
            try:
                steps[index] = describe_checked_math_export(records, artifacts, assignment, native, steps[index], 'cap')
            except ResearchError as error:
                blocked = describe_native_math_stop({}, error, native=native)
                details['export_refusal'] = dict(blocked['details']['refusal'], message=error.message)
                answers = blocked['details']['decision']['then']
    if outcome == 'output_over_cap' and assignment.get('reading_chain'):
        from .openness_successor import (describe_successor_handoff, describe_math_successor_answer,
                                         is_math_successor_installed, MATH_PROTOCOLS, MATH_SUCCESSOR_ANSWER,
                                         OUTPUT_CAP_EXPORT_MESSAGE)
        if version == reading.MATH_PROTOCOL:
            # A math v1 turn without a smaller task gains the admitted successor once it is installed.
            if is_math_successor_installed(packet):
                successor, details['successor'] = describe_math_successor_answer(records, artifacts, assignment)
                if successor is not None:
                    answers.insert(0, successor)
        elif version in (reading.PROTOCOL_V5, reading.PROTOCOL_V6) or version in v7.PROTOCOL_DESCRIPTIONS and final_pages:
            handoff = describe_successor_handoff(records, artifacts, assignment, OUTCOME_CODES[outcome])
            if handoff is not None and handoff['state'] == 'handoff':
                details['successor'] = handoff['details']['successor']
                details['export_message'] = MATH_SUCCESSOR_ANSWER if version in MATH_PROTOCOLS else OUTPUT_CAP_EXPORT_MESSAGE
                answers.insert(0, dict(answer=details['export_message'], steps=[handoff['details']['step']]))
    return dict(kind='decision', code=details.get('code', OUTCOME_CODES[outcome]),
                owner_decides=ROUTE_DECISION_QUESTION, then=answers, details=details)


def plan_capacity_recovery(records, artifacts, assignment, outcome) -> 'RecoveryResult':
    """Return a proved smaller request or D2's decision member, preserving route and effort."""
    from . import review_failure_class as failures, review_protocol

    packet = review_protocol._read_json(artifacts, assignment['packet'])
    route = records['review_route'][assignment['route_id']]
    row = describe_capacity_recovery_row(assignment, packet, route)
    plan = read_chain_capacity_plan(artifacts, assignment) if assignment.get('capacity_plan') else None
    profile = plan['profile'] if plan else read_output_profile(records, route)
    profile_rows = [copy.deepcopy(value) for value in profile['rows'] if value['kind'] == row['kind']]
    sample = sum(value['attempts'] for value in profile_rows)
    share = sum(value['at_or_over_limit'] for value in profile_rows) / sample if sample else None
    identifiers = set(failures.list_failure_position_assignments(records, artifacts, assignment))
    attempts = []
    for attempt in sorted(records.get('review_attempt', {}).values(),
                          key=lambda value: (value.get('recorded_revision', 0), value['id'])):
        if attempt['assignment_id'] not in identifiers:
            continue
        member = records['review_assignment'][attempt['assignment_id']]
        task = attempt.get('task') or describe_assignment_task(records, None, member)
        frozen = review_protocol._read_json(artifacts, member['packet'])
        header = frozen.get('review_parts', {})
        material = task.get('level_material_allowance', task.get('material_allowance',
                       header.get('unit_characters', task.get('material_characters'))))
        levels = ([value['material_allowance'] for value in plan['task'][row['kind']]['levels']]
                  if plan and row['kind'] in plan['task'] else describe_material_levels(row['kind']))
        level = (next((index for index in range(len(levels) - 1, -1, -1)
                       if levels[index] >= material), 0) if material is not None else None)
        attempts.append(dict(attempt_id=attempt['id'], assignment_id=member['id'],
            output_tokens=(attempt.get('usage') or {}).get('output_tokens'),
            material_characters=task.get('material_characters'), task_level=task.get('task_level'),
            material_allowance=material, level=level))
    details = dict(row, route_id=assignment['route_id'], effort=describe_route_class(route)['effort'],
                   effort_message=CAPACITY_EFFORT_MESSAGE,
                   at_or_over_limit_share=share, profile_rows=profile_rows, attempts=attempts)
    if row['handler'] in ('request_session_v4', 'final_session_v4'):
        from .review_session_dispatch import plan_turn_recovery
        replacement = plan_turn_recovery(records, artifacts, assignment, outcome)
        if replacement is not None:
            replacement['details'].update(details)
            return replacement
        return describe_capacity_decision(records, artifacts, assignment, outcome, details)
    if row['handler'] == 'parts_v3':
        from .review_parts_v3 import plan_turn_recovery
        replacement = plan_turn_recovery(records, artifacts, assignment, outcome)
        if replacement is not None:
            replacement['details'].update(details)
            return replacement
        return describe_capacity_decision(records, artifacts, assignment, outcome, details)
    if row['handler'] in ('reading_v7', 'final_v7'):
        from .openness_reading_v7 import describe_unserved_range, plan_turn_recovery
        replacement = plan_turn_recovery(records, artifacts, assignment, outcome)
        if replacement is not None and replacement['kind'] == 'replace':
            replacement['details'].update(details)
            return replacement
        if replacement is not None:
            details.update(replacement['details'])
        details['range_not_served'] = describe_unserved_range(packet, assignment)
        return describe_capacity_decision(records, artifacts, assignment, outcome, details)
    replacement = (failures.plan_output_replacement(records, artifacts, assignment,
                    allow_single=outcome == 'output_over_cap', outcome=outcome)
                   if row['handler'] in ('single_request_series', 'parts_v2_read', 'context_repair')
                   and outcome in ('output_over_cap', 'input_over_limit', 'timeout', 'provider_refused') else None)
    if replacement is not None:
        details.update(replacement)
        if outcome != 'output_over_cap':
            details['code'] = failures.OUTCOME_CODES[outcome]
    if replacement is not None and replacement['state'] == 'replace':
        payload = {key: copy.deepcopy(assignment[key]) for key in
                   ('id', 'role', 'route_id', 'dossier_id', 'reviewer_id', 'author_id', 'context')}
        payload['id'] += '-replacement'
        payload['context'] = replacement['context']
        return dict(kind='replace', reason='capacity', payload=payload,
                    preflight=replacement['preflight'], details=details)
    return describe_capacity_decision(records, artifacts, assignment, outcome, details)


def describe_next_capacity_call(records, route, selected):
    """Report medians only from retained, eligible observations in the selected kind and task range."""
    from statistics import median
    assignments = records.get('review_assignment', {})
    observations = []
    attempts = ((group, attempt) for group in ('review_attempt', 'review_route_probe', 'review_output_correction')
                for attempt in records.get(group, {}).values())
    for group, attempt in attempts:
        assignment = assignments.get(attempt.get('assignment_id'), {})
        candidate = records.get('review_route', {}).get(attempt.get('route_id') or assignment.get('route_id'))
        task = attempt.get('task', {})
        if (candidate is not None and describe_route_class(candidate) == describe_route_class(route)
                and (group == 'review_route_probe' or attempt.get('origin') == 'instrumented')
                and qualifies_for_output_profile(attempt)
                and attempt.get('completed_generation') and task.get('kind') == selected.get('kind')
                and _find_task_level(task.get('characters')) == selected['task_level']):
            observations.append(attempt)
    observations.sort(key=lambda row: row['recorded_revision'], reverse=True)
    result = {}
    for name, field in (('output_tokens', 'output_tokens'), ('duration_seconds', 'wall_seconds')):
        values = [(row.get('usage') or {}).get(field) for row in observations[:PROFILE_ATTEMPT_LIMIT]]
        values = [value for value in values if isinstance(value, (int, float))]
        result[name] = median(values) if values else None
    if not any(value is not None for value in result.values()):
        result['reason'] = 'The selected profile row has no retained medians.'
    return result


def count_capacity_final_turns(room, targets, notes, targets_per_page):
    """Count the granted entries through the same entry-aware final planner."""
    if not targets:
        return dict(pages=0, condensing_turns=0, closing_pages=0, forecast=False)
    from .review_final_pages import count_final_turns
    from .review_condensing import plan_condensing
    entries = []
    for row in targets:
        # A grant is divisible across excerpt entries; its forecast uses whole
        # entries at the maximum excerpt size and explicit bounded row entries.
        remaining, parts = row['allowance'], []
        while remaining:
            size = min(remaining, EXCERPT_TEXT_CHARACTERS + EXCERPT_FIELDS_CHARACTERS)
            parts.append(dict(handle='%s:%d' % (row['handle'], len(parts)), characters=size))
            remaining -= size
        entries.append(dict(handle=row['handle'], entries=parts, rows=[]))
    return count_final_turns(room, targets_per_page, EXCERPT_TEXT_CHARACTERS + EXCERPT_FIELDS_CHARACTERS,
        notes, [], entries, room, DECISION_ROW_CHARACTERS, plan_condensing)


def measure_capacity_value(route, value):
    """Measure a serialized value inside native packet framing, including its escaped field quotes."""
    request = transport._build_local_request(route, '', {'carried': value}, [])
    empty = transport._build_local_request(route, '', {'carried': None}, [])
    adapter = transport._local_adapter(route)
    if adapter is None:
        return measure_request(route, request)['text_characters'] - measure_request(route, empty)['text_characters'] + len('null')
    def measure_text_characters(value):
        return len(value.get('instructions', '') + adapter.packet_text(value))
    return measure_text_characters(request) - measure_text_characters(empty) + len('null')
# Allow the recorded 22-part capture and the seven-turn healthy delivery;
# the four padded texts require about 216 parts and need a decision.
SESSION_PENDING_TURN_LIMIT = 32
SESSION_FORECAST_SOURCES = (
    '20261111223126-layout-extraction-inflates-fulltext-delivery',
    '20261111235418-bar-final-refused-for-text-delivered-in-reduced-history',
)
SESSION_FORECAST_PROTOCOL = 'exactory-session-capacity-forecast-v1'
SESSION_FORECAST_STOP_MESSAGE = ('The pending full-text delivery of this session is estimated at more than 32 turns. '
    'Report this stop, and take the steps that the owner selects for the sources with pending parts.')
SESSION_PROJECTION_STOP_MESSAGE = ('With its pending full texts, the request of this session is projected to exceed '
    'the input limit of the route. Select compact captures, or move the preserved slot to a serving route, '
    'as the listed steps state.')
SESSION_FORECAST_DECISION = 'How should the pending full texts be brought within the limits of this session?'
SESSION_CAPTURE_ANSWER = 'Select compact captures and continue this session'
SESSION_CAPTURE_REPAIR_ANSWER = 'Select compact captures and repair the preserved slot'
SESSION_ROUTE_ANSWER = 'Move the preserved slot to another route'
SESSION_ARTIFACT_STOP_MESSAGE = ('The pending artifact delivery exceeds this session plan. Stop this session '
    'before preparing a smaller review input.')
SESSION_ARTIFACT_DECISION = 'Whether to stop this session before preparing a smaller review input.'
SESSION_STOP_ANSWER = 'Stop this session'
SESSION_PROJECTION_NOTE = ('The final input is an estimate that adds the pending text to the fitted request. '
    'Later answers, exact-text sharing and history reductions can change it.')
SESSION_USAGE_UNAVAILABLE = ('The latest completed request attempts of this route class and task level do not supply '
    'the expected output, the expected duration, or both. Use each of the two values that is not null.')


def _measure_added_text(route, request, content, profile, *, records=None, artifacts=None):
    if content:
        from .review_excerpts import read_sent_packet
        packet = read_sent_packet(request)
        packet.setdefault('evidence', []).append(dict(content=content, encoding='utf-8'))
        request = _project_request(request, packet)
    return measure_request(route, request, profile=profile, records=records, artifacts=artifacts)


def _describe_session_usage(records, profile, characters):
    from statistics import median
    level = _find_task_level(characters)
    row = next((row for row in profile['rows'] if row['kind'] == 'request' and row['task_level'] == level), None)
    share = row['at_or_over_limit'] / row['attempts'] if row and row['attempts'] else None
    assignments = records.get('review_assignment', {})
    samples = []
    for attempt in records.get('review_attempt', {}).values():
        task = attempt.get('task', {})
        candidate = assignments.get(attempt['assignment_id'], {})
        candidate_route = records.get('review_route', {}).get(candidate.get('route_id'))
        if (candidate_route is not None and describe_route_class(candidate_route) == profile['route_class']
                and task.get('kind') == 'request' and _find_task_level(task.get('characters')) == level
                and attempt.get('completed_generation')):
            samples.append(attempt)
    samples = sorted(samples, key=lambda attempt: attempt['recorded_revision'])[-PROFILE_ATTEMPT_LIMIT:]
    outputs = [row['usage']['output_tokens'] for row in samples
               if type(row.get('usage', {}).get('output_tokens')) is int]
    durations = [row['usage']['wall_seconds'] for row in samples
                 if isinstance(row.get('usage', {}).get('wall_seconds'), (int, float))]
    return dict(at_or_over_limit_share=share, attempts=row['attempts'] if row else 0,
                expected_output_tokens=median(outputs) if outputs else None,
                expected_duration_seconds=median(durations) if durations else None,
                unavailable_reason=SESSION_USAGE_UNAVAILABLE if not outputs or not durations else None)


def describe_session_forecast(records, artifacts, assignment, *, request=None, output=None):
    """Report existing session delivery without changing its packet or giving reading credit."""
    from . import bar_sources, review_excerpts, review_protocol as protocol
    from .evaluation import Evaluation
    if (assignment['role'] not in bar_sources.ROLES or assignment.get('review_parts')
            or assignment.get('staged_review') or not assignment.get('packet')):
        return None
    artifacts = Evaluation.of(records, artifacts)
    packet = protocol._read_json(artifacts, assignment['packet'])
    if 'source_inventory' not in packet:
        return None
    route = records['review_route'][assignment['route_id']]
    profile = read_output_profile(records, route)
    request = request if request is not None else protocol.build_assignment_request(records, artifacts, assignment)
    sent = review_excerpts.read_sent_packet(request) or packet
    if output is None:
        _, output = protocol.read_assignment_output(records, artifacts, assignment['id'])
    pending = bar_sources.pending(sent, output) if output is not None else list(sent.get('pending_source_requests', []))
    if output is None:
        pending.extend(delivery['request'] for delivery in sent.get('source_deliveries', [])
                       if delivery.get('status') in ('delivered', 'partial', 'deferred_reading_budget', 'deferred_capacity'))
    delivered = protocol._find_session_bodies(records, artifacts, assignment, evaluate_states=False)
    held = review_excerpts.find_complete_bodies(sent)
    sources, additions, seen = [], [], set()
    original_rows = None
    turns, used = 0, 0
    for item in pending:
        version = item.get('version_id')
        artifact_request = item.get('kind') == 'artifact'
        if not artifact_request and (item.get('kind') != 'source' or item.get('depth') != 'fulltext'):
            continue
        identity = dict(sha256=item['sha256']) if artifact_request else dict(version_id=version)
        key = ('artifact', item['sha256']) if artifact_request else ('source', version)
        if key in seen:
            continue
        seen.add(key)
        if artifact_request:
            reference = next(row for row in bar_sources.collect_record_artifacts(sent)
                             if row['sha256'] == item['sha256'])
            capture = dict(text=bar_sources._reference(reference))
        else:
            capture = review_excerpts.find_fulltext_capture(records, version)
        if capture is None:
            sources.append(dict(identity, parts=None, pending_parts=None, pending_characters=None,
                                whitespace_fraction=None, expansion_ratio=None))
            continue
        content = artifacts.read(capture['text']).decode('utf-8')
        spans = review_excerpts.compute_part_spans(content)
        hashes = review_excerpts.compute_part_digests(content)
        keys = ([(capture['text']['sha256'], start, end) for start, end in spans]
                if artifact_request or sent.get('source_rules') == bar_sources.PROTOCOL_V3 else hashes)
        earlier = (delivered.get(capture['text']['sha256']) or delivered.get(keys[0])) if len(spans) == 1 else None
        redeliver = False
        deliver_whole = False
        delivery_characters = len(content)
        if len(spans) == 1 and not artifact_request:
            if original_rows is None:
                inventory = bar_sources.validate_inventory(artifacts, sent['source_inventory'])
                original_rows = {row['id']: row for row in inventory}
            delivery = bar_sources._source(records, artifacts, item, original_rows)
            if earlier is not None and not earlier['is_complete_delivery']:
                redeliver = delivery['status'] == 'delivered'
            whole_characters = bar_sources._count_text_characters(artifacts, delivery.get('evidence', []))
            # Whole HTML deliveries also carry their original text. When that
            # exceeds a turn the existing delivery code sends the extracted part alone.
            if whole_characters <= review_excerpts.TURN_FULLTEXT_CHARACTERS:
                delivery_characters = whole_characters
                deliver_whole = True
        remaining = [(span, sha) for span, sha, key in zip(spans, hashes, keys)
                     if key not in delivered or redeliver]
        if capture['text']['sha256'] in delivered and not redeliver:
            remaining = []
        for (start, end), part_hash in remaining:
            size = delivery_characters if len(spans) == 1 else end - start
            if used == 0 or used + size > review_excerpts.TURN_FULLTEXT_CHARACTERS:
                turns += 1
                used = 0
            used += size
            if deliver_whole:
                for reference in delivery.get('evidence', []):
                    data = artifacts.read(reference)
                    if reference['sha256'] not in held and not transport.is_binary_evidence(data, reference['media_type']):
                        additions.append(data.decode('utf-8'))
                        held.add(reference['sha256'])
            elif part_hash not in held and capture['text']['sha256'] not in held:
                additions.append(content[start:end])
                held.add(part_hash)
        extraction = capture.get('extraction', {})
        sources.append(dict(identity, **({} if artifact_request else dict(source_id=capture['source_id'])),
            parts=len(spans), pending_parts=len(remaining), pending_characters=sum(end - start for (start, end), _ in remaining),
            whitespace_fraction=extraction.get('whitespace_fraction'), expansion_ratio=extraction.get('expansion_ratio')))
    measured = measure_request(route, request, profile=profile, records=records, artifacts=artifacts)
    projected = _measure_added_text(route, request, '\n'.join(additions), profile,
                                    records=records, artifacts=artifacts)
    task = describe_task(assignment['role'], sent, route=route, request=request)
    usage = _describe_session_usage(records, profile, task['characters'])
    reason = ('pending_turns' if turns > SESSION_PENDING_TURN_LIMIT else
              'projected_input' if turns and not projected['fits'] else None)
    return dict(protocol=SESSION_FORECAST_PROTOCOL, assignment_id=assignment['id'], request=measured,
        pending_sources=sources, pending_parts=sum(row['pending_parts'] or 0 for row in sources),
        pending_characters=sum(row['pending_characters'] or 0 for row in sources), pending_turns=turns,
        turns=[dict(kind='request', count=turns)],
        units=[dict(kind='fulltext_part', count=sum(row['pending_parts'] or 0 for row in sources),
                    characters=sum(row['pending_characters'] or 0 for row in sources))],
        pending_turn_limit=SESSION_PENDING_TURN_LIMIT, threshold_sources=list(SESSION_FORECAST_SOURCES),
        projected_final=dict(projected, estimated=True, note=SESSION_PROJECTION_NOTE),
        expected_calls=(turns / (1 - usage['at_or_over_limit_share'])
                        if usage['at_or_over_limit_share'] is not None and usage['at_or_over_limit_share'] < 1 else None),
        capacity_warning=dict(input=dict(reason=reason, characters=projected['characters'],
            character_limit=projected['character_limit'], tokens_upper=projected['tokens_upper'],
            token_limit=projected['token_limit']), output=usage), reason=reason, **usage)


def describe_session_stop(forecast):
    """Use the shared stop vocabulary for a forecast which exceeds the session plan."""
    if forecast is None or forecast['reason'] is None:
        return None
    message = SESSION_FORECAST_STOP_MESSAGE if forecast['reason'] == 'pending_turns' else SESSION_PROJECTION_STOP_MESSAGE
    if forecast['reason'] == 'pending_turns' and any(row.get('sha256') and row.get('pending_parts')
                                                   for row in forecast['pending_sources']):
        message = SESSION_ARTIFACT_STOP_MESSAGE
    return dict(state='stop', code='review_pending_delivery_over_plan', capacity_forecast=forecast,
                details=dict(message=message, capacity_forecast=forecast,
                             pending_sources=forecast['pending_sources']))


SIZE_REPORT_PROTOCOL = 'exactory-review-material-size-v1'
SIZE_REPORT_WARNING_MESSAGE = ('This material needs more than one delivery turn or exceeds a registered route input '
    'limit. Inspect the body counts and route measures before starting the review.')
SIZE_REPORT_IMPORT_LABEL = 'Imported forming records and their artifact bodies.'
SIZE_REPORT_VALUE_LABEL = 'Account records and their artifact bodies.'


def describe_size_report(records, material, *, bodies=0, body_characters=0, artifacts=None):
    """Measure advisory material through the same route measure used for dispatch."""
    from .review_excerpts import TURN_FULLTEXT_CHARACTERS
    content = json.dumps(material, sort_keys=True, ensure_ascii=False)
    request = dict(instructions='', input=[dict(role='user', content=content)])
    # With no registered route the report still gives the conservative UTF-8 bound.
    neutral = dict(adapter=transport.ADAPTER, model='unlisted-size-report', endpoint='https://example.invalid/responses',
                   configuration=dict(max_output_tokens=1, timeout_seconds=1))
    measured = measure_request(neutral, request)
    rows = []
    for identifier, route in sorted(records.get('review_route', {}).items()):
        profile = read_output_profile(records, route)
        capacity = describe_route_capacity(route, profile, records=records, artifacts=artifacts)
        measure = measure_request(route, request, profile=profile, records=records, artifacts=artifacts)
        room = min(TURN_FULLTEXT_CHARACTERS, capacity['input_text_characters']['value'])
        if measure['tokens_upper']:
            room = min(room, len(content) * measure['token_limit'] // measure['tokens_upper'])
        character_limit = capacity['input_characters']['value']
        if character_limit is not None:
            room = min(room, character_limit)
        rows.append(dict(route_id=identifier, capacity=capacity, measure=measure,
                         turns=math.ceil(len(content) / room) if room > 0 else None, estimated=True))
    turns = math.ceil(len(content) / TURN_FULLTEXT_CHARACTERS)
    result = dict(protocol=SIZE_REPORT_PROTOCOL, characters=len(content), tokens_upper=measured['tokens_upper'],
                  bodies=bodies, body_characters=body_characters, routes=rows, turns=turns)
    if turns > 1 or any(not row['measure']['fits'] for row in rows):
        result['warning'] = SIZE_REPORT_WARNING_MESSAGE
    return result


def describe_material_size(records, artifacts, material, *, label, records_field):
    """Count the projected records and the transitive evidence that delivery actually owns."""
    from .review_protocol import _evidence
    evidence = _evidence(artifacts, material, transitive=True, records=records, text_only=True)
    text_bodies = [row for row in evidence if row['encoding'] == 'utf-8']
    report = describe_size_report(records, dict(records=material, evidence=evidence),
        bodies=len(evidence), body_characters=sum(len(row['content']) for row in text_bodies), artifacts=artifacts)
    report.update(description=label, text_bodies=len(text_bodies), binary_bodies=len(evidence) - len(text_bodies),
                  evidence_characters=len(json.dumps(evidence, sort_keys=True, ensure_ascii=False)),
                  representation='text_delivery')
    report[records_field] = len(json.dumps(material, sort_keys=True, ensure_ascii=False))
    return report
