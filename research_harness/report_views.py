"""Bounded advisory views of fully evaluated research reports.

These functions consume an already evaluated report. They never read the store,
never evaluate a gate, and never authorize a mutation: a hint that omits a field
is a pointer to the detailed command, not an executable instruction.
"""

from collections import Counter
import copy
import json

from .errors import ResearchError
from .evidence import digest


PRIORITY = ("migration_required", "profile_mismatch", "configuration_missing", "constitution_revalidation_required",
            "constitution_archive_missing", "collection_pending", "cohort_missing", "screening_missing",
            "cohort_abstract_reading_missing", "sample_missing", "sample_stale", "sample_reading_missing", "placement_missing",
            "screening_audit_reading_missing", "screening_audit_failed", "doctrine_coverage_missing",
            "roots_missing", "root_missing",
            "target_source_pin_missing", "target_source_pin_invalid", "target_mismatch", "critical_source_unavailable",
            "fulltext_reading_missing",
            "source_bundle_missing", "source_bundle_incomplete", "required_unit_missing", "required_unit_incomplete",
            "required_unit_uninspected", "reading_bundle_stale", "bibliography_incomplete", "reference_identity_ambiguous",
            "reference_unresolved", "search_purpose_missing", "search_scope_stale", "search_frontier_stale",
            "search_evidence_stale", "search_dispositions_missing", "search_pending", "loop_closure_missing",
            "loop_closure_stale", "abstract_reading_missing",
            "historical_version_unresolved", "research_intent_missing",
            "direction_search_missing", "direction_search_incomplete", "direction_root_reading_missing",
            "direction_reading_missing", "direction_standards_missing", "direction_standards_unresolved",
            "grand_challenge_missing", "objective_missing", "objective_mismatch",
            "standards_missing", "rationale_missing", "innovation_missing",
            "innovation_candidates_missing", "innovation_case_not_candidate", "context_missing",
            "review_worker_reconciliation_required", "review_observation_acceptance_pending", "review_capacity_wait",
            "review_task_dependency_changed", "review_epoch_stale", "review_task_pending", "review_parts_pending",
            "problem_evidence_part_pending", "review_result_pending",
            "review_composition_conflict", "review_composition_pending", "review_assurance_dependency_pending",
            "assessment_incomplete", "problem_assurance_pending",
            "problem_rubric_below_threshold", "research_objection_unresolved",
            "review_quality_measurement_pending", "problem_review_pair_required",
            "synthesis_dependencies_stale", "resource_budget_exhausted",
            "publication_bundle_missing", "publication_readiness_stale", "publication_artifact_changed",
            "manuscript_reviews_required", "lineage_citation_missing",
            "round_assessment_missing", "round_search_missing", "round_exemplar_missing", "round_cycle_missing", "round_claims_dropped",
            "round_claim_missing", "manuscript_measurement_missing", "contribution_analysis_missing", "round_decision_missing",
            "round_review_missing", "round_review_pending", "round_admission_missing")
_HINT_LIMITS = {"code": 48, "version_id": 64, "work_id": 64, "collection_id": 64, "unit_id": 64, "explanation": 120}
_MAX_PAGE = 500
# The status summary names this many criterion ids of the Grand Challenge record, cut at this length, and counts
# the rest. A control character costs six bytes in JSON, so seven ids of 32 characters stay inside the room the
# 16 KiB bound leaves; `status` reports the whole record.
_SUMMARY_CRITERION_IDS = 6
_SUMMARY_ID_LENGTH = 32


def describe_parts_turn(assignment, state, series, *, ended_without_output=False, is_posted=False):
    """Describe one evaluated parts turn without copying its inventory or output."""
    from . import review_parts

    header = assignment[review_parts.KEY]
    plan = review_parts.describe_plan(assignment)
    result = {key: header[key] for key in
              ('protocol', 'adapter', 'series_assignment_id', 'kind', 'turn')}
    result['recorded_revision'] = assignment['recorded_revision']
    packets = series['packets']
    inventory = (series.get('delivery') or {}).get('inventory')
    planned = header['protocol'] == 'exactory-review-parts-v3'
    if planned:
        cursor = (series.get('state') or {}).get('cursor')
        carded = cursor['unit_index'] if cursor else 0
        total = sum(row['required'] for row in inventory['units']) if inventory else None
        result.update(unit_allowance=plan['material_allowance'],
            card_allowance=header.get('card_allowance', {}).get('characters', 0),
            remaining_turns=None, unit_allowance_floor=None, units_carded=carded,
            units_remaining=None if total is None else total - carded)
    else:
        result.update({key: copy.deepcopy(plan[key]) for key in
                       ('unit_allowance', 'card_allowance', 'remaining_turns')})
        result['unit_allowance_floor'] = plan.get('unit_allowance_floor')
        total = plan['units_carded'] + plan['units_remaining']
        result.update(units_carded=0, units_remaining=total)
    if inventory is not None and not planned:
        reads = [packet for packet in packets if review_parts.find_kind(packet) == 'read']
        originals = [original for packet in reads
                     for original in packet[review_parts.KEY]['originals']]
        carded = 0
        for row in inventory['units'][:total]:
            item = dict(unit=row['handle'], item=True, start=0, end=row['item_characters'])
            if (review_parts.covers_original(originals, item, inventory)
                    and all(review_parts.has_series_attachment(None, reads, body['artifact'])
                            for body in row['bodies'])):
                carded += 1
        result.update(units_carded=carded, units_remaining=total - carded)
    result['complete'] = series['complete']
    result['issues'] = copy.deepcopy(series['issues'])
    result['next'] = []
    observed = any(packet[review_parts.KEY]['turn'] == header['turn'] for packet in packets)
    blocking_code = next((item['code'] for item in state.get('obligations', [])
                          if item['code'] not in ('review_output_pending', 'review_output_refused')), None)
    invalid_code = next((item['reason'] for item in series['issues']['examples']
                         if item['code'] == 'series_invalid'), None)
    if not series['complete']:
        if invalid_code is not None:
            result['blocked'] = invalid_code
        elif not state['ready'] and blocking_code is not None:
            result['blocked'] = blocking_code
        elif not state['ready'] and state.get('refused_attempts'):
            # Only the continuation planner knows whether a replacement or
            # correction remains. Standalone views cannot offer another call.
            result['blocked'] = 'review_output_refused'
        elif not state['ready'] and state.get('output') is not None:
            result['blocked'] = next((item['code'] for item in state.get('obligations', [])),
                                     'review_invocation_unverified')
        elif (state['ready'] and observed) or ended_without_output:
            scope = {key: assignment[key] for key in
                     ('role', 'route_id', 'reviewer_id', 'author_id', 'dossier_id')}
            prior = (assignment['id'] if state['ready'] and observed
                     else assignment.get('context', {}).get('prior_assignment_id'))
            if prior is not None:
                scope['prior_assignment_id'] = prior
            result['next'] = [dict(kind='review', workflow='review-assignment', scope=scope)]
        else:
            result['next'] = [dict(kind='review', workflow='review-run',
                                   scope=dict(assignment_id=assignment['id']))]
    if is_posted:
        result['next'] = []
    return result


def annotate_parts_obligations(report, review):
    """Keep pending-series actions consistent with the evaluated progress view."""
    assignments = review.get('assignments', {})
    obligations = []
    for item in report.get('obligations', []):
        progress = assignments.get(item.get('assignment_id'), {}).get('review_parts')
        if item.get('code') == 'review_parts_pending' and progress is not None:
            details = {key: progress[key] for key in
                       ('adapter', 'series_assignment_id', 'kind', 'turn',
                        'units_carded', 'units_remaining', 'next')}
            if 'blocked' in progress:
                details['blocked'] = progress['blocked']
            if any(action.get('command') for action in item.get('next', [])):
                details['next'] = item['next']
            item = dict(item, **copy.deepcopy(details))
        obligations.append(item)
    return dict(report, obligations=obligations)


def priority(item):
    code = item.get("code")
    if code == "review_task_pending" and not item.get("next"):
        return PRIORITY.index("assessment_incomplete") + 0.5
    return PRIORITY.index(code) if code in PRIORITY else len(PRIORITY)


def order_obligations(obligations):
    """Preparation order first, then exact version, then a stable digest."""
    return sorted(obligations, key=lambda o: (priority(o), o.get("version_id") or "", digest(o)))


def _short(value, limit):
    return value[:limit] if isinstance(value, str) else None


def _hint(value):
    if not isinstance(value, dict):
        return None
    result = {key: _short(value.get(key), limit) for key, limit in _HINT_LIMITS.items()}
    result["truncated_fields"] = [key for key, limit in _HINT_LIMITS.items()
                                  if isinstance(value.get(key), str) and len(value[key]) > limit]
    result["details_required"] = True
    if value.get('code') == 'review_parts_pending':
        result['review_parts'] = {key: value.get(key) for key in
                                  ('kind', 'turn', 'units_carded', 'units_remaining')}
        result['review_parts'].update({key: _short(value.get(key), 64)
                                       for key in ('adapter', 'series_assignment_id', 'blocked')})
    if "next" in value:
        actions = value["next"] or []
        # An executable payload is exact or absent. A clipped id could target
        # different work, so large actions stay on the detailed obligation page.
        first = actions[0] if actions else None
        result["next_step"] = (copy.deepcopy(first) if first is not None and
            len(json.dumps(first, ensure_ascii=False, indent=2).encode("utf-8")) <= 1024 else None)
        result["omitted_next_steps"] = len(actions) - (result["next_step"] is not None)
    return result


def _obligations(values):
    counts = Counter(value["code"] for value in values)
    selected = sorted(counts.items(), key=lambda pair: (-pair[1], pair[0]))[:6]
    shown = sum(count for _, count in selected)
    return {"total": len(values), "shown_obligations": shown, "omitted_obligations": len(values) - shown,
            "omitted_codes": len(counts) - len(selected),
            "by_code": [{"code": _short(code, 48), "count": count, "code_truncated": len(code) > 48} for code, count in selected]}


def summarize_authority(authority):
    """Keep authority states visible within the navigation view's existing bounds."""
    result = {key: authority[key] for key in ("source", "covered", "authorized", "export_digest") if key in authority}
    result["override_ids"] = [_short(item, 96) for item in authority["override_ids"][:3]]
    result["omitted_override_ids"] = max(0, len(authority["override_ids"]) - 3)
    result["conditions"] = [dict(
        **{key: _short(row[key], 120) for key in ("override_id", "text", "check", "state")},
        lifted_by=[_short(item, 96) for item in row["lifted_by"][:3]],
        evidence=[dict(id=_short(item["id"], 96), digest=_short(item["digest"], 64),
                       id_truncated=len(item["id"]) > 96) for item in row["evidence"][:1]],
        obligations=[_short(item["code"], 64) for item in row.get("obligations", [])[:3]],
        omitted_lifted_by=max(0, len(row["lifted_by"]) - 3), omitted_evidence=max(0, len(row["evidence"]) - 1),
        omitted_obligations=max(0, len(row.get("obligations", [])) - 3))
        for row in authority["conditions"][:2]]
    result["omitted_conditions"] = max(0, len(authority["conditions"]) - 2)
    return result


def summarize_overrides(report):
    """Keep bounded instruction quotes and obligation codes in both navigation summaries."""
    result = {}
    for key in ("overrides", "unrecorded_overrides"):
        if key not in report:
            continue
        rows = report[key]
        examples = []
        for row in rows[:3]:
            instruction = row.get("instruction")
            if isinstance(instruction, dict):
                instruction = instruction["text"]
            strings = dict(id=row["id"], gate=row["gate"], stop_code=row.get("stop_code"))
            if row.get("authority") == "harness":
                strings.update(stop_id=row["stop_id"], authority="harness")
            else:
                strings["instruction"] = instruction
            if "public_action" in row:
                strings["public_action"] = row["public_action"]
            limits = dict(id=64, gate=48, stop_code=48, instruction=120, stop_id=96, authority=16, public_action=120)
            example = {name: _short(value, limits[name]) for name, value in strings.items()}
            example["truncated_fields"] = [name for name, value in strings.items()
                                            if isinstance(value, str) and len(value) > limits[name]]
            example["transition"] = row.get("transition")
            if "condition" in row:
                example["condition"] = summarize_authority(dict(override_ids=[], conditions=[row["condition"]]))["conditions"][0]
                example["lifted_by"] = list(example["condition"]["lifted_by"])
                example["omitted_lifted_by"] = example["condition"]["omitted_lifted_by"]
            if "lifts" in row:
                example["lifts"] = [dict(part=lift["part"], **{key: _short(lift[key], 120)
                                    for key in ("override_id", "basis", "quote")})
                                    for lift in row["lifts"][:2]]
                example["omitted_lifts"] = max(0, len(row["lifts"]) - 2)
            if "user_words" in row:
                example["user_words"] = [dict(at=part["at"], text=_short(part["text"], 120))
                                         for part in row["user_words"][:3]]
                example["omitted_user_words"] = max(0, len(row["user_words"]) - 3)
                example["selections"] = [dict(
                    author=part["author"], asked_at=part["asked_at"], answered_at=part["answered_at"],
                    question=_short(part["question"], 120),
                    **{name: [{key: _short(option[key], 120) for key in ("label", "text")} for option in part[name][:3]]
                       for name in ("selected", "unselected")},
                    omitted_selected=max(0, len(part["selected"]) - 3),
                    omitted_unselected=max(0, len(part["unselected"]) - 3)) for part in row["selections"][:3]]
                example["omitted_selections"] = max(0, len(row["selections"]) - 3)
            if "obligations" in row:
                codes = row["obligations"]
                example["obligations"] = [_short(code, 48) for code in codes[:6]]
                example["omitted_obligations"] = max(0, len(codes) - 6)
            examples.append(example)
        result[key] = examples
        result["omitted_" + key] = max(0, len(rows) - len(examples))
    return result


def bound_override_summaries(result, limit):
    """Trim optional previews until they fit the view's existing byte bound."""
    while len(json.dumps(result, ensure_ascii=False, indent=2).encode("utf-8")) > limit:
        removable = [key for key in ("overrides", "unrecorded_overrides") if len(result.get(key, [])) > 1]
        if not removable:
            rows = [row for group in ("overrides", "unrecorded_overrides") for row in result.get(group, [])]
            previews = [(row, key) for row in rows
                        for key in ("user_words", "selections", "lifts", "lifted_by") if row.get(key)]
            previews.extend((row["condition"], key) for row in rows if "condition" in row
                            for key in ("evidence", "obligations", "lifted_by") if row["condition"].get(key))
            authorities = [result.get("override_export_authority"), result.get("post", {}).get("authority")]
            previews.extend((authority, key) for authority in authorities if authority
                            for key in ("conditions", "override_ids") if authority.get(key))
            if not previews:
                strings = [(row, key) for row in rows for key in ("id", "instruction", "public_action", "stop_code")
                           if isinstance(row.get(key), str) and len(row[key]) > 16]
                strings.extend((row["condition"], key) for row in rows if "condition" in row
                               for key in ("override_id", "text") if len(row["condition"][key]) > 16)
                if not strings:
                    break
                row, key = max(strings, key=lambda pair: len(pair[0][pair[1]].encode("utf-8")))
                row[key] = row[key][:max(16, len(row[key]) // 2)]
                truncated = row.setdefault("truncated_fields", [])
                if key not in truncated:
                    truncated.append(key)
                continue
            row, key = max(previews, key=lambda pair: len(json.dumps(pair[0][pair[1]], ensure_ascii=False)))
            row[key].pop()
            row["omitted_" + key] = row.get("omitted_" + key, 0) + 1
            continue
        key = max(removable, key=lambda key: len(result[key]))
        result[key].pop()
        result["omitted_" + key] += 1


def _summary_size(value):
    return len(json.dumps(value, ensure_ascii=False, indent=2).encode('utf-8'))


def _summary_text(value, limit):
    if value is None:
        return None
    low, high = 0, len(value)
    while low < high:
        middle = (low + high + 1) // 2
        if len(json.dumps(value[:middle], ensure_ascii=False).encode('utf-8')) <= limit:
            low = middle
        else:
            high = middle - 1
    return value[:low]


def _summary_fields(values, limits):
    result = {key: _summary_text(value, limits[key]) for key, value in values.items()}
    result['truncated_fields'] = sorted(key for key, value in values.items() if result[key] != value)
    return result


def _summarize_post(post):
    result = _summary_fields({key: post[key] for key in ('id', 'problem_id', 'export_digest') if key in post},
                             dict(id=128, problem_id=256, export_digest=128))
    if 'authority' in post:
        result['authority'] = summarize_authority(post['authority'])
    return result


def _summarize_review_context(report, *, limit):
    chains = report.get('review_chains', [])
    failures = report.get('review_context_failures', [])
    order = dict(invalid=0, independent=1, closed=2)
    chain_examples = []
    for row in sorted(chains, key=lambda row: (order[row['classification']], row['assignment_id']))[:limit]:
        example = _summary_fields({key: row.get(key) for key in
            ('assignment_id', 'post_id', 'problem_id')}, dict(assignment_id=96, post_id=96, problem_id=128))
        example['classification'] = row['classification']
        chain_examples.append(example)
    failure_examples = []
    for row in sorted(failures, key=lambda row: (row.get('assignment_id') is None, row.get('assignment_id') or '',
            (row.get('details') or {}).get('component', ''), row['code'], digest(row)))[:limit]:
        details = row.get('details') or {}
        values = {key: row.get(key) for key in ('assignment_id', 'code', 'message')}
        values.update({key: details.get(key) for key in ('component', 'offending_assignment_id', 'binding')})
        failure_examples.append(_summary_fields(values, dict(assignment_id=96, code=96, message=192,
            component=64, offending_assignment_id=96, binding=96)))
    return dict(review_chains=dict(count=len(chains),
        by_classification={key: sum(row['classification'] == key for row in chains)
                           for key in ('closed', 'independent', 'invalid')},
        examples=chain_examples, omitted=len(chains) - len(chain_examples)),
        review_context_failures=dict(count=len(failures), examples=failure_examples,
                                     omitted=len(failures) - len(failure_examples)),
        review_context_details=dict(command='exactory-research status', summary=False, revision=report['revision'],
            fields=['review_chains', 'review_context_failures', 'assessment_components', 'after_post']))


def _bound_navigation_summary(result, *, limit):
    result = copy.deepcopy(result)
    def oversized():
        return _summary_size(result) > limit
    preview_names = ('review_chains', 'review_context_failures')
    while oversized() and any((result.get(name) or {}).get('examples') for name in preview_names):
        for name in preview_names:
            preview = result.get(name)
            if oversized() and preview and preview['examples']:
                preview['examples'].pop()
                preview['omitted'] = preview['count'] - len(preview['examples'])
    hint = result.get('next_hint') or {}
    if oversized() and hint.get('next_step') is not None:
        hint['next_step'] = None
        hint['omitted_next_steps'] = hint.get('omitted_next_steps', 0) + 1
    bound_override_summaries(result, limit)
    for name, field, omitted in (('review_parts', 'examples', 'omitted'),
                                  ('grand_challenge', 'criterion_ids', 'omitted_criterion_ids')):
        section = result.get(name)
        while oversized() and section and section.get(field):
            section[field].pop()
            section[omitted] += 1
    drift = result.get('bundle_drift')
    if drift:
        for row in sorted(drift['files'], key=lambda row: (-_summary_size(row['path']), row['path'])):
            if not oversized():
                break
            shown = _summary_text(row['path'], 64)
            row['path_truncated'] = row.get('path_truncated', False) or shown != row['path']
            row['path'] = shown
    protected = {'schema', 'revision', 'ready', 'advisory_only', 'detail_available', 'orchestration', 'milestone',
        'post', 'next_hint', 'post_obligations', 'obligations', 'preparation_obligations', 'counts', 'after_post',
        'review_chains', 'review_context_failures', 'review_context_details', 'omitted_summary_fields'}
    def reduce_strings(value, budget, path=()):
        if isinstance(value, dict):
            for key in list(value):
                item = value[key]
                if isinstance(item, str) and key != 'code':
                    shown = _summary_text(item, budget)
                    if shown != item:
                        value[key] = shown
                        if 'truncated_fields' in value:
                            value['truncated_fields'] = sorted(set(value['truncated_fields']) | {key})
                elif key != 'truncated_fields':
                    reduce_strings(item, budget, path + (key,))
        elif isinstance(value, list):
            for item in value:
                reduce_strings(item, budget, path)
    if oversized():
        for key in sorted(set(result) - protected):
            reduce_strings(result[key], 128)
            if isinstance(result[key], str):
                result[key] = _summary_text(result[key], 128)
        reduce_strings(hint, 64)
        post = result.get('post')
        if post:
            for key, budget in (('id', 64), ('export_digest', 64), ('problem_id', 128)):
                if key in post:
                    shown = _summary_text(post[key], budget)
                    if shown != post[key]:
                        post[key] = shown
                        post['truncated_fields'] = sorted(set(post['truncated_fields']) | {key})
            if 'authority' in post:
                reduce_strings(post['authority'], 64)
    while oversized():
        optional = sorted(set(result) - protected, key=lambda key: (-_summary_size(result[key]), key))
        if not optional:
            break
        key = optional[0]
        del result[key]
        result['omitted_summary_fields'] = sorted(result.get('omitted_summary_fields', []) + [key])
    return result


def next_summary(report, *, counters=False):
    """Return a navigation hint, never a stage-transition authorization."""
    preparation = report.get("preparation") or {}
    result = {"schema": "research-next-summary-v1", "revision": report["revision"], "ready": report["ready"],
            "preparation_ready": preparation.get("ready"), "advisory_only": True, "detail_available": True,
            "next_hint": _hint(report.get("next")),
            "details": "exactory-research obligations --code CODE [--limit N] [--cursor CURSOR]"}
    sessions = report.get('review', {}).get('result_sessions', {})
    if sessions:
        result['result_sessions'] = {key: dict(phase=row['phase'], message=row['message'],
            count=len(row['interim_objections']), ids=[finding['id'] for finding in row['interim_objections']],
            reasons=[_short(finding['reason'], 160) for finding in row['interim_objections']],
            pointer='review.result_sessions.' + key + '.interim_objections') for key, row in sessions.items()}
    result.update(summarize_overrides(report))
    if "external_deposit" in report:
        deposit = report["external_deposit"]
        result["external_deposit"] = {key: deposit[key] for key in
            ("status", "bundle_digest", "current_bundle", "managed_credit")}
        result["external_deposit"].update({key: _short(deposit.get(key), 128) for key in
                                          ("environment", "doi", "record_url")})
        result["external_deposit"]["deposition_id"] = deposit["deposition_id"]
    if "managed_wait" in report:
        result["managed_wait"] = _hint(report["managed_wait"])
        result["managed_wait"]["workflow"] = "manuscript-review"
    if report.get("orchestration") == "problem_creation":
        result.update(orchestration=report["orchestration"], milestone=report["milestone"],
                      post_obligations=_obligations(report["obligations"]))
        if "after_post" in report:
            result["after_post"] = len(report["after_post"])
        if "override_export_authority" in report:
            result["override_export_authority"] = summarize_authority(report["override_export_authority"])
        if report.get('post') is not None:
            result['post'] = _summarize_post(report['post'])
    if report.get("advisories"):
        # Stale output views are advisory and never replace the next hint.
        result["advisories"] = [{"code": item["code"], "reason": item["reason"]} for item in report["advisories"]]
    if "manuscript_ready" in report:
        result.update({"manuscript_ready": report["manuscript_ready"], "objective_complete": report["objective_complete"],
                       "manuscript_obligations": _obligations(report["manuscript_obligations"]),
                       "objective_obligations": _obligations(report["objective_obligations"]),
                       "scope_contract_id": _short(report.get("scope_contract_id"), 64),
                       "scientific_target_digest": report["scientific_target_digest"]})
    if counters:
        result['evaluation'] = report.get('evaluation')
    result.update(_summarize_review_context(report, limit=2))
    return _bound_navigation_summary(result, limit=4096)


def _summarize_grand_challenge(challenge):
    """The record id, how many challenges each horizon has, and the first criterion ids, with a count of the rest."""
    if challenge is None:
        return None
    horizons = Counter(item["horizon"] for item in challenge["challenges"])
    criterion_ids = [criterion["id"] for item in challenge["challenges"] for criterion in item["criteria"]]
    return {"id": _short(challenge["id"], _SUMMARY_ID_LENGTH), "ultimate": horizons["ultimate"], "near_term": horizons["near_term"],
            "criterion_ids": [_short(identifier, _SUMMARY_ID_LENGTH) for identifier in criterion_ids[:_SUMMARY_CRITERION_IDS]],
            "omitted_criterion_ids": max(0, len(criterion_ids) - _SUMMARY_CRITERION_IDS)}


def _summarize_bundle_drift(drift):
    if drift is None:
        return None
    return {"bundle_id": _short(drift["bundle_id"], 64), "bundle_digest": drift["bundle_digest"],
            "bundle_id_truncated": len(drift["bundle_id"]) > 64,
            "files": [{"path": _short(item["path"], 128), "path_truncated": len(item["path"]) > 128,
                       "code": item["code"]} for item in drift["files"]]}


def status_summary(report):
    """Summarize obligations without embedding evidence or author notes."""
    result = next_summary(report)
    if report.get('post') is not None:
        result['post'] = _summarize_post(report['post'])
    preparation = report.get("preparation") or {}
    study = report.get("study") or {}
    limits = report.get("limits")
    if limits is not None and limits.get("depth") is not None:
        limits = dict(limits, depth=dict(limits["depth"], plan_id=_short(limits["depth"].get("plan_id"), 64)))
    result.update({"schema": "research-status-summary-v1", "runtime": report.get("runtime"),
                   "profile": _short(report.get("profile"), 24), "stage": _short(study.get("stage"), 32),
                   "status": _short(study.get("status"), 32), "waiting": _short(study.get("waiting"), 160),
                   "display_strings_may_be_truncated": True,
                   "obligations": _obligations(report.get("obligations", [])),
                   "preparation_obligations": _obligations(preparation.get("obligations", [])),
                   "counts": report.get("counts"), "resources": report.get("resources", {}),
                   "limits": limits,
                   "round": report.get("round"), "evaluation": report.get("evaluation"),
                   "bundle_drift": _summarize_bundle_drift(report.get("bundle_drift")),
                   "grand_challenge": _summarize_grand_challenge(report.get("grand_challenge"))})
    if report.get("orchestration") == "problem_creation":
        result.update(candidates=report["candidates"], slate_id=_short(report["slate_id"], 64))
        if "forming" in report:
            result["forming"] = report["forming"]
        if "search" in report:
            steps = report["search"]["steps"]
            result["search"] = dict(steps=len(steps), latest_way=steps[-1]["way"] if steps else None,
                                    has_origin=report["search"]["origin"] is not None)
    slots = report.get("slot_outcomes") or report.get("review", {}).get("slot_outcomes")
    if slots:
        result["review_slots"] = dict(occupied=slots["occupied"],
            **{key: len(slots[key]) for key in ("complete", "incomplete", "pending")})
    assignments = report.get('review', {}).get('assignments', {})
    if 'new_problem_chain_protocols' in report.get('review', {}):
        result['new_problem_chain_protocols'] = report['review']['new_problem_chain_protocols']
    series = {}
    for identifier, assignment in assignments.items():
        progress = assignment.get('review_parts')
        if progress is not None:
            series_id = progress['series_assignment_id']
            previous = series.get(series_id)
            if previous is None or progress['recorded_revision'] > previous['recorded_revision']:
                series[series_id] = dict(progress, assignment_id=identifier)
    if series:
        examples = []
        for progress in list(series.values())[:20]:
            example = {key: progress[key] for key in
                       ('kind', 'turn', 'units_carded', 'units_remaining', 'complete')}
            example.update({key: _short(progress[key], 64) for key in
                            ('assignment_id', 'series_assignment_id', 'adapter')})
            if 'blocked' in progress:
                example['blocked'] = _short(progress['blocked'], 64)
            examples.append(example)
        result['review_parts'] = dict(count=len(series), examples=examples,
                                      omitted=max(0, len(series) - len(examples)))
    result["source_deferrals"] = dict(Counter(item["status"] for item in report.get("source_deferrals", [])))
    result["deferred_obligations"] = _obligations(report.get("deferred_obligations", []))
    if "probes" in report:
        result["probes"] = report["probes"]
    if "provisional_searches" in report:
        result["provisional_searches"] = {"count": len(report["provisional_searches"])}
    result.update(_summarize_review_context(report, limit=8))
    return _bound_navigation_summary(result, limit=16384)


def current_obligations(report):
    """The obligations `next` follows: the preparation stage's while it has any, else readiness."""
    preparation = report.get("preparation", {})
    if preparation.get("advisory"):
        return report["obligations"]
    return preparation.get("obligations") or report["obligations"]


def obligations_page(report, code, *, limit, cursor):
    """One revision-bound page of the current obligations that carry this code."""
    if type(limit) is not int or not 1 <= limit <= _MAX_PAGE:
        raise ResearchError("invalid_input", "Page limit must be between 1 and " + str(_MAX_PAGE))
    offset = 0
    if cursor is not None:
        try:
            revision, offset = (int(part) for part in cursor.split(":"))
        except (AttributeError, ValueError) as error:
            raise ResearchError("invalid_input", "Cursor must be REVISION:OFFSET") from error
        if revision != report["revision"] or offset < 0:
            raise ResearchError("stale_cursor", "The store changed; restart the listing", {"revision": report["revision"]})
    items = [o for o in order_obligations(current_obligations(report)) if o.get("code") == code]
    page = items[offset:offset + limit]
    end = offset + len(page)
    return {"schema": "research-obligations-page-v1", "revision": report["revision"], "code": code, "total": len(items),
            "offset": offset, "returned": len(page),
            "next_cursor": None if end >= len(items) else str(report["revision"]) + ":" + str(end),
            "obligations": page, "advisory_only": True}
