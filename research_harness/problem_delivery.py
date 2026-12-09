"""Post gate, decisions and deterministic record-authoritative delivery."""

from __future__ import annotations

import copy
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path

from .artifacts import ArtifactStore
from .errors import ResearchError
from .evaluation import Evaluation
from .evidence import digest
from .graph import obligation
from .operations import fields, immutable_record, strings, text
from .problem_attempt import assess_attempt
from .problem_candidates import assess_slate, find_current_slate
from .problem_claims import find_current_statement, find_latest, find_value, compute_problem_evidence_digest, require_problem, compute_statement_digest, assess_assessment
from .problem_evidence import assess_formal_checks, project_citations, validate_value
from .problem_openness import assess_openness

_RECORD_RESULT_NOTE = ('Record the observed complete final of the current series with value-review from its '
                       'exact output. No further reviewer call is needed.')
_REFERENCE_EXPORT_SCHEMA = "exactory-problem-export-v2"
_OVERRIDE_CITATIONS_EXPORT_SCHEMA = "exactory-problem-export-v3"
_REGISTRY_CITATIONS_EXPORT_SCHEMA = "exactory-problem-export-v4"
_EDITION_CITATIONS_EXPORT_SCHEMA = "exactory-problem-export-v5"


def assess_minimum(records, artifacts):
    return _assess_minimum(records, Evaluation.of(records, artifacts))[0]


def _assess_minimum(records, artifacts):
    pending = assess_slate(records, artifacts)
    statement, value = find_current_statement(records), find_value(records)
    if statement is None:
        pending.append(obligation("problem_statement_missing", "Record the exact statement and resolution criteria."))
    attempt = assess_attempt(records, artifacts)
    pending.extend(attempt)
    openness = assess_openness(records, artifacts)
    pending.extend(openness)
    if value is None or statement is None or value["statement_id"] != statement["id"]:
        pending.append(obligation("problem_value_missing", "Bind motivation and current-state paragraphs to this statement's evidence.",
                                  statement_id=None if statement is None else statement["id"]))
    else:
        from .problem_account_derivations import assess_account_currency
        currency = assess_account_currency(records, value)
        pending.extend(currency)
        try:
            if not currency:
                validate_value(records, artifacts, value)
        except ResearchError as error:
            pending.append(obligation(error.code, error.message, **(error.details or {})))
    pending.extend(assess_formal_checks(records))
    pending.extend(assess_assessment(records, artifacts))
    try:
        project_citations(records, artifacts, use_registry=False)
    except ResearchError as error:
        pending.append(obligation(error.code, error.message, **(error.details or {})))
    return pending, attempt, openness


def collect_review_outcomes(records, artifacts, *, context_failures=None):
    """Read current assignment science, keeping staged slots separate from raw outputs."""
    from .review_protocol import assignment_state
    from .research_decisions import select_problem_slot_assignments
    if context_failures is not None:
        rows = []
        posted = _project_authoritative_post(records, find_current_statement(records))
        for identifier in _select_review_chain_heads(records, artifacts, context_failures=context_failures):
            assignment = records['review_assignment'][identifier]
            try:
                _read_scoped_review_closure(records, assignment, artifacts)
                state = assignment_state(records, artifacts, identifier)
                binding = _read_review_binding(assignment, 'staged_review')
                epoch_id = binding.get('epoch_id') or state.get('epoch_id') or assignment.get('epoch_id')
                epochs = [epoch for epoch in records.get('review_epoch', {}).values()
                          if epoch.get('controller_assignment_id') == identifier]
                epoch = records.get('review_epoch', {}).get(epoch_id)
                if epoch is None and len(epochs) == 1:
                    epoch = epochs[0]
                effective = state.get('effective')
                if effective is None and epoch is not None:
                    from .review_composition import effective_review_output
                    effective = effective_review_output(identifier)
                rows.append(dict(assignment=assignment, state=state, epoch=epoch, effective=effective))
            except (ResearchError, json.JSONDecodeError) as error:
                _record_review_context_failure(context_failures, error, identifier,
                                               component='reviews.outcomes', post=posted)
        return rows
    result_heads = {assignment['id'] for subject in {
        digest(row.get('subject')): row.get('subject') for row in records.get('review_assignment', {}).values()
        if row['role'] == 'result' and row.get('subject', {}).get('kind') == 'problem'}.values()
        for assignment in select_problem_slot_assignments(records, 'result', subject).values()}
    parents = {parent for row in records.get("review_assignment", {}).values()
               for parent in (row.get("history_assignment_id"), row.get("context", {}).get("prior_assignment_id"),
                              (row.get("context", {}).get("context_repair") or {}).get("assignment_id"))
               if parent is not None}
    rows = {}
    for identifier, assignment in records.get("review_assignment", {}).items():
        binding = assignment.get("staged_review", {})
        if identifier in parents or binding.get("kind") == "task":
            continue
        if (assignment['role'] == 'result' and assignment.get('subject', {}).get('kind') == 'problem'
                and identifier not in result_heads):
            continue
        state = assignment_state(records, artifacts, identifier)
        epoch_id = binding.get("epoch_id") or state.get("epoch_id") or assignment.get("epoch_id")
        epochs = [epoch for epoch in records.get("review_epoch", {}).values()
                  if epoch.get("controller_assignment_id") == identifier]
        epoch = records.get("review_epoch", {}).get(epoch_id)
        if epoch is None and len(epochs) == 1:
            epoch = epochs[0]
        effective = state.get("effective")
        if effective is None and epoch is not None:
            from .review_composition import effective_review_output
            effective = effective_review_output(identifier)
        outcome = (effective or {}).get("incomplete_outcome")
        slot = (epoch or outcome or {}).get("slot_id") or assignment.get("slot_id") or identifier
        key = (assignment["role"], slot)
        row = dict(assignment=assignment, state=state, epoch=epoch, effective=effective)
        if key not in rows or assignment.get("recorded_revision", 0) > rows[key]["assignment"].get("recorded_revision", 0):
            rows[key] = row
    return list(rows.values())


def collect_staged_slots(rows, *, role="result"):
    """Use the shared slot contract, including ordinary peers of staged result slots."""
    from .review_staged import collect_slot_outcomes
    heads = []
    for row in rows:
        assignment, epoch, effective = row["assignment"], row["epoch"], row["effective"] or {}
        if assignment["role"] != role:
            continue
        outcome = effective.get("incomplete_outcome")
        output = effective.get("effective_output") if effective else row["state"].get("output")
        head = dict(slot_id=(epoch or outcome or {}).get("slot_id") or assignment.get("slot_id") or assignment["id"],
                    epoch_id=(epoch or {}).get("id") or (outcome or {}).get("epoch_id") or assignment["id"],
                    role=assignment["role"], state="incomplete" if outcome else "complete" if output is not None else "pending",
                    outcome=outcome or output, current=effective.get("currency_state") not in ("stale", "historical") and
                        not any(item["code"] == "review_epoch_stale" for item in row["state"].get("obligations", [])),
                    inherited_adverse_findings=(epoch or {}).get("manifest", {}).get("inherited_findings", []))
        heads.append(head)
    return collect_slot_outcomes(heads)


def describe_incomplete_work(outcome):
    """Project recovery advice without reoffering an exhausted invocation through a workflow alias."""
    exhausted = {task for entry in outcome["unresolved_scope"] for task in entry["exhausted_tasks"]}
    actions = [action for action in outcome["recovery_work"]
               if not ((action.get("command") == "review-run" or action.get("workflow") == "review-run")
                       and action.get("payload", {}).get("task_id") in exhausted)]
    if actions:
        return actions
    return [dict(kind="research", workflow="review-assignment", scope=entry["scope"], text=entry["cause"],
                 prerequisite="new_evidence_or_eligible_recovery") for entry in outcome["unresolved_scope"]]


def describe_review_tasks(records, epoch, state):
    """Project the execution frontier through the shared finite task-state policy."""
    from .review_staged import task_state
    from .review_staged_protocol import list_epoch_tasks, describe_planning_command
    tasks = list_epoch_tasks(records, epoch)
    executions = records.get("review_task_execution", {})
    accepted = {identifier for identifier, execution in executions.items() if execution["state"] == "accepted"}
    total = sum(executions.get(task["id"], {}).get("attempts", 0) for task in tasks)
    effective = state.get("effective") or {}
    incomplete = effective.get("incomplete_outcome")
    result = []
    for task in tasks:
        execution = executions.get(task["id"], {})
        reservation_id = execution.get("reservation_id")
        reservation = records.get("review_reservation", {}).get(reservation_id)
        captured = (records.get("review_observation", {}).get(reservation_id, {}).get("observation", {}).get("status") == "completed"
                    and execution.get("state") != "refused")
        attempts = execution.get("attempts", 0)
        failures = attempts if execution.get("state") in ("known_failure", "unknown") else max(0, attempts - 1)
        plan = records.get("review_execution_plan", {}).get(execution.get("plan_id"), {})
        if attempts >= plan.get("max_attempts", epoch["budgets"]["max_retries"] + 1) and not captured:
            failures = epoch["budgets"]["max_retries"] + 1
        ledger = dict((incomplete or {}).get("resource_ledger") or state.get("resource_ledger") or {})
        ledger["attempts"] = max(total, ledger.get("attempts", 0))
        progress = task_state(epoch, task, ledger=ledger, failures=failures,
            captured=captured, accepted=task["id"] in accepted,
            worker_unreconciled=reservation is not None and not reservation.get("released", False),
            dependencies_ready=all(identifier in accepted for identifier in task.get("dependencies", [])),
            current=effective.get("currency_state") not in ("stale", "historical") and
                not any(item["code"] == "review_epoch_stale" for item in state.get("obligations", [])),
            incomplete=incomplete)
        if progress["state"] == "exhausted":
            progress["next"] = [describe_planning_command(epoch["controller_assignment_id"])]
        if progress["state"] == "incomplete":
            progress["next"] = describe_incomplete_work(incomplete)
        child = next((assignment for assignment in records.get("review_assignment", {}).values()
                      if assignment.get("staged_review", {}).get("task_id") == task["id"]), None)
        if progress["state"] == "ready" and child is None:
            controller = records["review_assignment"][epoch["controller_assignment_id"]]
            payload = {key: controller.get(key) for key in ("dossier_id", "role", "reviewer_id", "author_id", "route_id")}
            payload.update(id="task-assignment:" + digest([epoch["id"], task["id"]]),
                           context={"controller_assignment_id": controller["id"], "task_id": task["id"]})
            progress["next"] = [dict(kind="command", command="review-assignment", payload=payload)]
        elif progress["state"] == "ready":
            policy = records.get("review_capacity_policy", {}).get("store", {})
            active = [reservation for reservation in records.get("review_reservation", {}).values()
                      if not reservation.get("released", False)]
            route_active = [reservation for reservation in active if reservation["route_id"] == epoch["route_id"]]
            if (len(active) >= policy.get("store_limit", 1) or
                    len(route_active) >= policy.get("route_limits", {}).get(epoch["route_id"], policy.get("store_limit", 1))):
                progress.update(state="waiting", code="review_capacity_wait", next=[])
                for reservation in active:
                    owner = records.get("review_epoch", {}).get(reservation["epoch_id"])
                    from .review_stop import has_live_call_processes
                    if owner is not None and not has_live_call_processes(reservation):
                        progress["next"].append(dict(kind="command", command="review-run", payload=dict(
                            assignment_id=owner["controller_assignment_id"], epoch_id=owner["id"],
                            task_id=reservation["task_id"], action="reconcile")))
                if not progress['next']:
                    progress['next'] = [dict(kind='command', command='review-run', payload=dict(
                        assignment_id=epoch['controller_assignment_id'], epoch_id=epoch['id'], task_id=task['id']))]
                progress['calls_before'] = len(active)
                progress["reservations"] = [reservation["id"] for reservation in active]
        result.append(progress)
    return result


def assess_source_requests(records, artifacts, *, outcomes=None):
    from . import review_problem_parts
    rows = collect_review_outcomes(records, artifacts) if outcomes is None else outcomes
    staged = [row for row in rows if row["epoch"] is not None or (row["effective"] or {}).get("kind") in ("paged", "incomplete")
              or (row["effective"] or {}).get("completion_root")]
    pending = []
    if staged:
        # Validate occupancy through the common contract. An incomplete result is
        # never supplied to the scientific review-pair collector as a review.
        collect_staged_slots(rows)
        collect_staged_slots(rows, role="adjudicator")
    for row in rows:
        assignment, state = row["assignment"], row["state"]
        identifier = assignment["id"]
        if row in staged:
            effective, epoch = row["effective"] or {}, row["epoch"] or {}
            outcome = effective.get("incomplete_outcome")
            identity = dict(assignment_id=identifier, epoch_id=epoch.get("id") or (outcome or {}).get("epoch_id"),
                            slot_id=epoch.get("slot_id") or (outcome or {}).get("slot_id") or assignment.get("slot_id"),
                            role=assignment["role"])
            if outcome is not None:
                pending.append(obligation("assessment_incomplete", "Complete the named scientific or recovery work in this occupied slot.",
                    **identity, outcome_id=outcome["id"], origin=outcome["origin"],
                    unresolved_scope=outcome["unresolved_scope"], resource_ledger=outcome["resource_ledger"],
                    next=describe_incomplete_work(outcome)))
            elif effective.get("kind", "pending") == "pending":
                tasks = describe_review_tasks(records, epoch, state) if epoch else []
                work = [task for task in tasks if task["state"] != "accepted"]
                for task in work:
                    pending.append(obligation(task["code"], "Complete the named next step of the current review task.",
                        **identity, task_id=task["task_id"], state=task["state"], resource_ledger=task["resource_ledger"], next=task["next"]))
                if not work:
                    pending.append(obligation("review_task_pending", "Plan the remaining required work of the current epoch.",
                        **identity, next=state.get("next") or [dict(kind="recovery", workflow="review-assignment",
                            scope={"epoch_id": identity["epoch_id"]}, prerequisite="remaining_required_tasks")]))
            # Qualification is deliberately fail closed. This release has no
            # authenticated passing C-study issuer; an author flag is no study.
            pending.append(obligation("review_quality_measurement_pending", "Qualify this staged protocol and reviewer configuration with the approved passing C study.",
                **identity, route_id=assignment["route_id"], protocol=epoch.get("protocol"),
                calibration_profile_version=epoch.get("calibration_profile_version")))
            pending.extend(item for item in state.get("obligations", []) if item["code"] != "review_task_pending")
            continue
        from . import review_parts
        if review_parts.KEY in assignment:
            verified = review_parts.verify_series(records, artifacts, identifier)
            if not verified['complete']:
                from .review_protocol import has_ended_without_output
                scope = dict(role=assignment['role'], route_id=assignment['route_id'],
                             reviewer_id=assignment['reviewer_id'], author_id=assignment['author_id'],
                             dossier_id=assignment['dossier_id'])
                if state['ready']:
                    scope['prior_assignment_id'] = identifier
                    next_step = dict(kind='review', workflow='review-assignment', scope=scope)
                elif has_ended_without_output(records, identifier):
                    prior = assignment.get('context', {}).get('prior_assignment_id')
                    if prior is not None:
                        scope['prior_assignment_id'] = prior
                    next_step = dict(kind='review', workflow='review-assignment', scope=scope)
                else:
                    next_step = dict(kind='review', workflow='review-run', scope=dict(assignment_id=identifier))
                pending.append(obligation('review_parts_pending', 'Complete the current parts review series.',
                    assignment_id=identifier, **state.get(review_parts.KEY, {}), next=[next_step]))
            elif assignment['role'] == 'result' and not any(
                    review['assignment_id'] == identifier for review in records.get('value_review', {}).values()):
                from .research_decisions import read_effective_result
                output, _ = read_effective_result(state)
                pending.append(obligation('review_result_pending', _RECORD_RESULT_NOTE,
                    assignment_id=identifier, next=[dict(kind='review', workflow='value-review',
                        scope=dict(output, dossier_id=assignment['dossier_id'], assignment_id=identifier))]))
        if state.get('output') is not None and state.get(review_problem_parts.KEY, {}).get('stage') == 'part':
            if not state['ready']:
                pending.extend(state['obligations'])
                continue
            assignment = records['review_assignment'][identifier]
            packet = json.loads(artifacts.read(assignment['packet']))
            plan = packet[review_problem_parts.KEY]
            pending.append(obligation('problem_evidence_part_pending', 'Continue the observed problem evidence part.',
                assignment_id=identifier, turn=plan['turn'], remaining=plan['remaining'],
                next=[dict(kind='review', workflow='review-assignment', scope=dict(
                    {key: assignment[key] for key in ('role', 'route_id', 'reviewer_id', 'author_id', 'dossier_id')},
                    prior_assignment_id=identifier))]))
        if state.get("pending_source_requests"):
            pending.append(obligation("review_sources_pending", "Deliver the sources requested by the observed reviewer.",
                                      assignment_id=identifier, requests=state["pending_source_requests"]))
    return pending


def find_post(records, statement):
    if statement is None:
        return None
    return next((row for row in records.get("problem_post", {}).values()
                 if row["statement_digest"] == compute_statement_digest(statement)), None)


def _read_review_binding(assignment, name):
    value = assignment.get(name, {})
    if value is None and name in ('subject', 'staged_review'):
        return {}
    if not isinstance(value, dict):
        raise ResearchError('invalid_review_context', 'The review binding must be an object',
                            dict(assignment_id=assignment.get('id'), binding=name))
    return value


def _closure_error(assignment, rule, message, edge=None):
    details = dict(offending_assignment_id=assignment.get('id'), rule=rule)
    if edge is not None:
        details.update(predecessor_id=edge['parent_id'], edge_kind=edge['kind'], binding=edge['binding'])
    return ResearchError('invalid_review_context', message, details)


def _read_closure_assignment(records, identifier):
    text(identifier, 'Closure assignment', code='invalid_review_context')
    row = records.get('review_assignment', {}).get(identifier)
    if not isinstance(row, dict) or row.get('id') != identifier:
        raise ResearchError('invalid_review_context', 'The closure predecessor is missing.',
                            dict(predecessor_id=identifier, rule='missing_predecessor'))
    return row


def _read_legacy_closure_creation_revisions(records, artifacts):
    """Recover chronology from checked events when a legacy snapshot retains only post dates."""
    from .storage import (_PostCreationSnapshot, _PreparationRecords, _ScopedRecords,
                          _RecordHistory, Store, _validate)
    source = records._records if isinstance(records, _PreparationRecords) else (
        records._scope._source if isinstance(records, _ScopedRecords) else records)
    if type(source) is not _PostCreationSnapshot or artifacts is None:
        return {}
    evaluation = Evaluation.of(records, artifacts)
    if evaluation.root is None:
        return {}
    # An incomplete assignment index is not the legacy post-only representation.
    if any(kind == 'review_assignment' for kind, _ in source._creation_revisions):
        return {}
    scope = evaluation.find_root()._runtime_scope[0]
    cache = None if scope is None else scope.get('review_closure_creation_revisions')
    key = ('creation_revisions', id(records), id(evaluation.store))
    if cache is not None and key in cache:
        return cache[key]['creation_revisions']
    history = _RecordHistory({})
    store = Store(evaluation.root)
    with store._connection() as connection:
        _validate(connection, history=history)
    revisions = {identifier: versions[0][0]
                 for identifier, versions in history._versions.get('review_assignment', {}).items()
                 if versions[0][0] <= source._revision}
    if cache is not None:
        cache[key] = dict(records=records, artifact_store=evaluation.store, creation_revisions=revisions)
    return revisions


def _read_closure_revision(records, assignment, artifacts=None):
    revision = assignment.get('recorded_revision')
    read = getattr(records, 'read_creation_revision', None)
    retained = assignment['id'] in records.get('review_assignment', {})
    created = read('review_assignment', assignment['id']) if callable(read) else None
    if callable(read) and retained and created is None:
        created = _read_legacy_closure_creation_revisions(records, artifacts).get(assignment['id'])
    if (type(revision) is not int or revision < 1
            or callable(read) and retained and revision != created):
        raise _closure_error(assignment, 'creation_revision',
                             'The closure assignment needs its authenticated creation revision.')
    return revision


def _read_native_closure_binding(records, artifacts, assignment):
    if assignment.get('role') != 'native_math':
        subject = _read_review_binding(assignment, 'subject')
        identifier = subject.get('statement_id')
        if identifier is None:
            return None
        text(identifier, 'Closure statement', code='invalid_review_context')
        statement = records.get('problem_statement', {}).get(identifier)
        if (not isinstance(statement, dict) or not isinstance(statement.get('statement'), str)
                or not isinstance(statement.get('resolution_criteria'), str)):
            raise ResearchError('problem_statement_missing', 'The exact bound statement is missing or invalid',
                                dict(statement_id=identifier))
        return dict(statement_digest=compute_statement_digest(statement))
    from . import native_review, openness_reading
    for key in ('id', 'reviewer_id', 'author_id', 'route_id', 'dossier_id'):
        if key not in assignment or (key != 'dossier_id' and
                (not isinstance(assignment[key], str) or not assignment[key].strip())):
            raise _closure_error(assignment, 'binding_shape', 'The native assignment identity is incomplete.')
    context = _read_review_binding(assignment, 'context')
    reference = context.get('native_packet')
    if reference is None or artifacts is None:
        raise ResearchError('invalid_native_review_packet', 'The native closure binding must be verified',
                            dict(offending_assignment_id=assignment.get('id'), rule='native_packet'))
    chain = _read_review_binding(assignment, 'reading_chain')
    if chain:
        text(chain.get('first_assignment_id'), 'Native chain root', code='invalid_review_context')
        if type(chain.get('turn')) is not int or chain['turn'] < 1:
            raise _closure_error(assignment, 'turn_number', 'The native scientific turn needs a positive integer.')
    parts = _read_review_binding(assignment, 'review_parts')
    for name in ('series_assignment_id', 'replaces_assignment_id'):
        if name in parts:
            text(parts[name], 'Native parts identity', code='invalid_review_context')
    try:
        packet = native_review.load_packet(Evaluation.of(records, artifacts), reference, assignment['reviewer_id'])
        native_review.require_assignment_identity(packet, assignment)
        if digest(packet['subject']) != packet['subject_digest']:
            raise ResearchError('invalid_native_review_packet', 'Native subject bytes differ from their digest')
        claim = None
        if openness_reading.is_openness_packet(packet):
            subject = packet['subject']
            if (packet['kind'] != 'result' or not isinstance(subject.get('statement'), str)
                    or not isinstance(subject.get('resolution_criteria'), str)
                    or compute_statement_digest(subject) != packet['claim_digest']):
                raise ResearchError('invalid_native_review_packet', 'The openness claim digest must bind its statement')
            claim = packet['claim_digest']
        chain = _read_review_binding(assignment, 'reading_chain')
        if not isinstance(assignment.get('packet'), dict):
            if (assignment['id'] not in records.get('review_assignment', {}) and not chain
                    and not assignment.get('capacity_plan') and not context.get('prior_assignment_id')):
                return dict(statement_digest=claim, packet=packet, frozen=None, bound=None)
            raise ResearchError('invalid_native_review_packet', 'The retained native assignment packet is missing.')
        frozen = json.loads(artifacts.read(assignment['packet']))
        if not isinstance(frozen, dict):
            raise ResearchError('invalid_native_review_packet', 'The retained turn packet must be an object.')
        bound = None
        from . import openness_reading_v7 as v7
        turn_binding = next((frozen[key] for key in ('reading_turn', 'reading_final', 'reading_combine')
                             if key in frozen), None)
        v7_packet = isinstance(turn_binding, dict) and turn_binding.get('protocol') == v7.PROTOCOL
        if v7_packet and (not chain or not assignment.get('capacity_plan')):
            raise ResearchError('invalid_native_review_packet', 'The retained native reading chain binding is missing.')
        if chain:
            if assignment.get('capacity_plan') or v7_packet:
                binding = turn_binding
                if not isinstance(binding, dict):
                    raise ResearchError('invalid_native_review_packet', 'The retained turn binding is missing.')
                required = ('protocol', 'chain', 'turn', 'plan_digest', 'inventory_digest', 'state_digest',
                            'subject_digest', 'claim_digest', 'reviewer')
                if (not all(key in binding for key in required)
                        or not all(isinstance(binding[key], str) for key in required
                                   if key not in ('turn', 'reviewer'))
                        or type(binding['turn']) is not int or binding['turn'] < 1
                        or not isinstance(binding['reviewer'], dict)
                        or not all(isinstance(chain.get(key), dict) for key in ('inventory', 'state'))
                        or not isinstance(assignment.get('capacity_plan'), dict)):
                    raise ResearchError('invalid_native_review_packet', 'The retained turn binding is incomplete or malformed.')
                bound = v7.read_bound_state(artifacts, assignment, frozen)
                expected = dict(protocol=v7.PROTOCOL, chain=chain.get('first_assignment_id'),
                    turn=chain.get('turn'), plan_digest=digest(bound[0]), inventory_digest=digest(bound[1]),
                    state_digest=digest(bound[2]), subject_digest=packet['subject_digest'],
                    claim_digest=packet['claim_digest'], reviewer=packet['reviewer'])
                if any(binding.get(key) != value for key, value in expected.items()):
                    raise ResearchError('invalid_native_review_packet',
                                        'The retained native turn packet changes its scientific binding.')
        return dict(statement_digest=claim, packet=packet, frozen=frozen, bound=bound)
    except ResearchError as error:
        details = dict(error.details or {})
        details.setdefault('offending_assignment_id', assignment.get('id'))
        raise ResearchError(error.code, error.message, details) from error


def _closure_edge(assignment, parent, kind, binding, *, closure=True, supersedes=True):
    text(parent, 'Closure predecessor', code='invalid_review_context')
    return dict(child_id=assignment['id'], parent_id=parent, kind=kind, binding=binding,
                closure=closure, supersedes=supersedes)


def _read_closure_recovery(records, artifacts, assignment):
    from . import review_refusal_replacement as replacement
    context = _read_review_binding(assignment, 'context')
    refusal = context.get('output_refusal')
    # Only this exact field set belongs to an ordinary refusal. Every other
    # object requires the strict historical recovery reader, even without a protocol.
    present = isinstance(refusal, dict) and set(refusal) != {'assignment_id'}
    validator = getattr(replacement, 'validate_administrative_recovery_edge', None)
    if not callable(validator) or present and artifacts is None:
        if present:
            raise ResearchError('review_recovery_validator_unavailable',
                'The retained administrative recovery needs its historical origin validator.',
                dict(offending_assignment_id=assignment.get('id'), rule='recovery_origin',
                     binding='context.output_refusal'))
        return None
    recovery = validator(records, artifacts, assignment)
    if recovery is None:
        if present:
            # Capacity descendants inherit the binding, but only the direct recovery owns its proof.
            current, seen = assignment, set()
            while 'capacity_replacement_of' in current:
                if current['id'] in seen:
                    raise _closure_error(assignment, 'recovery_origin', 'The capacity recovery ancestry cycles.')
                seen.add(current['id'])
                parent = _read_closure_assignment(records, current['capacity_replacement_of'])
                if (parent.get('recorded_revision', 0) >= current.get('recorded_revision', 0)
                        or not replacement._keeps_capacity_position(current, parent)
                        or replacement.read_recovery_binding(current) != replacement.read_recovery_binding(parent)):
                    raise _closure_error(assignment, 'recovery_origin', 'The inherited recovery changes its capacity position.')
                current = parent
            if current is assignment or _read_closure_recovery(records, artifacts, current) is None:
                raise _closure_error(assignment, 'recovery_origin', 'The administrative recovery binding is invalid.')
        return None
    keys = {'protocol', 'recovery_assignment_id', 'replaced_assignment_id', 'refusal_assignment_id',
            'scientific_predecessor_id', 'slot_id', 'replacement_ordinal', 'recovery_assignment_digest',
            'replaced_assignment_digest', 'refusal_assignment_digest', 'stop_id', 'stop_digest'}
    if (not isinstance(recovery, dict) or set(recovery) != keys
            or recovery['protocol'] != 'exactory-review-refusal-recovery-v1'
            or recovery['recovery_assignment_id'] != assignment['id']):
        raise _closure_error(assignment, 'recovery_origin', 'The administrative recovery proof is invalid.')
    for prefix in ('recovery', 'replaced', 'refusal'):
        row = _read_closure_assignment(records, recovery[prefix + '_assignment_id'])
        if digest(row) != recovery[prefix + '_assignment_digest']:
            raise _closure_error(assignment, 'recovery_origin', 'The administrative recovery record digest differs.')
    stop = records.get('review_series_stop', {}).get(recovery['stop_id'])
    if stop is None or digest(stop) != recovery['stop_digest']:
        raise _closure_error(assignment, 'recovery_origin', 'The administrative recovery stop digest differs.')
    if (assignment.get('slot_id') != recovery['slot_id']
            or context.get('prior_assignment_id') != recovery['scientific_predecessor_id']):
        raise _closure_error(assignment, 'recovery_origin', 'The administrative recovery changes its position.')
    return recovery


def _list_closure_edges(records, artifacts, assignment):
    from .review_refusal_replacement import read_replacement_link
    context = _read_review_binding(assignment, 'context')
    staged = _read_review_binding(assignment, 'staged_review')
    result = []
    native = assignment.get('role') == 'native_math'
    parts_protocol = _read_review_binding(assignment, 'review_parts').get('protocol')
    native_reading = native and (bool(assignment.get('reading_chain'))
        or parts_protocol not in ('exactory-review-parts-v2', 'exactory-review-parts-v3'))
    if native_reading and ('reading_replacement' in context or 'capacity_replacement_of' in assignment):
        if ('reading_replacement' not in context or 'capacity_replacement_of' not in assignment
                or context['reading_replacement'] != assignment['capacity_replacement_of']):
            raise _closure_error(assignment, 'binding_shape',
                                 'The native capacity replacement markers must name the same predecessor.')
        _read_closure_assignment(records, assignment['capacity_replacement_of'])
    recovery = _read_closure_recovery(records, artifacts, assignment)
    if recovery is not None:
        result.append(_closure_edge(assignment, recovery['replaced_assignment_id'], 'refusal_replacement',
                                    'context.output_refusal.replaced_assignment_id'))
        result.append(_closure_edge(assignment, recovery['refusal_assignment_id'], 'refusal_replacement',
                                    'context.output_refusal.assignment_id', supersedes=False))
    else:
        for key in ('output_refusal', 'reading_replacement'):
            if key in context and not isinstance(context[key], (dict, str)):
                raise _closure_error(assignment, 'binding_shape', 'The replacement binding is invalid.')
        refusal = context.get('output_refusal')
        if refusal is not None and not isinstance(refusal, dict):
            raise _closure_error(assignment, 'binding_shape', 'The refusal binding must be an object.')
        link, parent = read_replacement_link(assignment)
        if parent is not None or 'capacity_replacement_of' in assignment or refusal is not None:
            kind = 'capacity_replacement' if link == 'capacity' else 'refusal_replacement'
            binding = 'capacity_replacement_of' if kind == 'capacity_replacement' else 'context.output_refusal.assignment_id'
            result.append(_closure_edge(assignment, parent, kind, binding))
    if context.get('prior_assignment_id') is not None:
        kind = 'native_turn' if assignment.get('role') == 'native_math' else 'protocol_repair'
        result.append(_closure_edge(assignment, context['prior_assignment_id'], kind, 'context.prior_assignment_id'))
    for key in ('context_repair', 'staged_upgrade', 'session_refresh'):
        if key in context:
            binding = context[key]
            if not isinstance(binding, dict):
                raise _closure_error(assignment, 'binding_shape', 'The closure predecessor binding is invalid.')
            result.append(_closure_edge(assignment, binding.get('assignment_id'), 'protocol_repair',
                                        'context.' + key + '.assignment_id'))
    if staged.get('kind') == 'task':
        result.append(_closure_edge(assignment, staged.get('controller_assignment_id'), 'protocol_repair',
                                    'staged_review.controller_assignment_id', supersedes=False))
    if assignment.get('history_assignment_id') is not None:
        parent = _read_closure_assignment(records, assignment['history_assignment_id'])
        same = all(parent.get(key) == assignment.get(key) for key in ('role', 'dossier_id'))
        result.append(_closure_edge(assignment, parent['id'], 'scientific_history', 'history_assignment_id',
                                    closure=same, supersedes=same))
    if _is_legacy_closure_position(assignment) and assignment.get('slot_id') is not None:
        revision = _read_closure_revision(records, assignment, artifacts)
        for parent in records.get('review_assignment', {}).values():
            if (parent.get('id') == assignment['id'] or parent.get('slot_id') != assignment['slot_id']
                    or any(parent.get(key) != assignment.get(key) for key in ('role', 'dossier_id'))
                    or type(parent.get('recorded_revision')) is not int
                    or not 0 < parent['recorded_revision'] < revision):
                continue
            try:
                eligible = (_read_closure_revision(records, parent, artifacts) < revision
                            and _is_legacy_closure_position(parent)
                            and _read_review_binding(parent, 'subject') == _read_review_binding(assignment, 'subject'))
            except ResearchError:
                # An invalid peer is classified on its own. It grants no ownership edge here.
                continue
            if eligible:
                result.append(_closure_edge(assignment, parent['id'], 'legacy_slot', 'slot_id'))
    return result


def _is_legacy_closure_position(assignment):
    context = _read_review_binding(assignment, 'context')
    return (assignment.get('role') != 'native_math' and not assignment.get('reading_chain')
            and not assignment.get('capacity_replacement_of') and not assignment.get('review_parts')
            and not assignment.get('session_chain') and not any(key in context for key in
                ('native_packet', 'output_refusal', 'reading_replacement', 'session_refresh'))
            and not _read_review_binding(assignment, 'subject').get('statement_id'))


def _validate_closure_edge(records, artifacts, assignment, predecessor, edge, *, read_history_slot):
    from . import review_context_repair as repair, review_refusal_replacement as replacement
    kind = edge['kind']
    recovery = _read_closure_recovery(records, artifacts, assignment)
    if recovery is not None and kind == 'refusal_replacement':
        expected = (recovery['replaced_assignment_id'] if edge['supersedes']
                    else recovery['refusal_assignment_id'])
        if predecessor['id'] != expected:
            raise _closure_error(assignment, 'recovery_origin', 'The recovery edge changes its authenticated origin.', edge)
        # The historical hook authenticates the entire operational and evidence boundary.
        return
    def require(condition, rule, message=None):
        if not condition:
            raise _closure_error(assignment, rule, message or
                'The next scientific turn does not retain its required predecessor or scientific binding.', edge)
    if not edge['closure']:
        return
    for key, rule in (('role', 'role'), ('dossier_id', 'dossier')):
        require(assignment.get(key) == predecessor.get(key), rule)
    membership = edge['binding'] == 'staged_review.controller_assignment_id'
    if membership:
        require(_read_review_binding(predecessor, 'staged_review').get('kind') == 'controller', 'controller',
                'The staged closure controller is invalid.')
        return
    if kind == 'legacy_slot':
        require(_is_legacy_closure_position(assignment) and _is_legacy_closure_position(predecessor), 'position_slot')
        require(assignment.get('slot_id') == predecessor.get('slot_id'), 'position_slot')
        require(_read_review_binding(assignment, 'subject') == _read_review_binding(predecessor, 'subject'), 'native_subject')
        return
    if kind == 'scientific_history':
        require(_read_closure_revision(records, predecessor, artifacts) < _read_closure_revision(records, assignment, artifacts),
                'chronology')
        require(repair.is_same_subject(assignment, predecessor), 'native_subject')
        # History can omit a retained slot, but cannot contradict its predecessor's slot.
        require(assignment.get('slot_id') is None
                or assignment['slot_id'] == read_history_slot(predecessor), 'position_slot')
        return
    if edge['binding'] == 'context.context_repair.assignment_id':
        from .operations import normalized_text
        require(normalized_text(assignment.get('author_id')) == normalized_text(predecessor.get('author_id')), 'author')
        require(repair.is_same_subject(assignment, predecessor), 'native_subject')
        require(assignment.get('slot_id') == repair.slot_id(records, predecessor), 'position_slot')
        repair.validate_repair_origin(records, artifacts, assignment)
        return
    if edge['binding'] == 'context.session_refresh.assignment_id':
        from . import review_protocol as protocol
        from .operations import normalized_text
        for key, rule in (('reviewer_id', 'reviewer'), ('author_id', 'author')):
            require(normalized_text(assignment.get(key)) == normalized_text(predecessor.get(key)), rule)
        require(assignment.get('role') in ('bar', 'slate', 'result')
                and _read_review_binding(assignment, 'subject').get('kind') == 'problem', 'role')
        ordinary_slate = (predecessor.get('role') == 'slate' and not predecessor.get('review_parts')
                          and not predecessor.get('staged_review'))
        require(bool(predecessor.get('session_chain')) or ordinary_slate, 'scientific_predecessor')
        require(assignment.get('slot_id') == repair.slot_id(records, predecessor), 'position_slot')
        session = _read_review_binding(assignment, 'session_chain')
        reference = session.get('logical') if session else assignment.get('packet')
        require(artifacts is not None and isinstance(reference, dict), 'binding_shape')
        retained = json.loads(artifacts.read(reference))
        require(isinstance(retained, dict) and isinstance(retained.get('problem_refresh'), dict), 'binding_shape')
        require(retained['problem_refresh'].get('assignment_id') == predecessor['id'], 'scientific_predecessor')
        reviews = [row for row in records.get('value_review', {}).values()
                   if row.get('assignment_id') == predecessor['id']
                   and type(row.get('recorded_revision')) is int
                   and row['recorded_revision'] < assignment['recorded_revision']]
        require(bool(reviews), 'scientific_predecessor')
        context_state = _read_review_binding(assignment, 'context_state')
        probe_id = context_state.get('probe_id')
        require(isinstance(probe_id, str), 'route')
        probe = records.get('review_route_probe', {}).get(probe_id)
        require(isinstance(probe, dict) and probe.get('route_id') == assignment.get('route_id')
                and type(probe.get('recorded_revision')) is int
                and probe['recorded_revision'] < assignment['recorded_revision'], 'route')
        proof = protocol.route_state(dict(records, review_route_probe={probe_id: probe}), artifacts, assignment['route_id'])
        require(proof.get('context_status') == 'verified_for_route' and proof.get('probe_id') == probe_id, 'route')
        return
    native = assignment.get('role') == 'native_math'
    replacement_edge = kind in ('refusal_replacement', 'capacity_replacement')
    if native or replacement_edge:
        require(_read_closure_revision(records, predecessor, artifacts) < _read_closure_revision(records, assignment, artifacts), 'chronology')
    for key, rule in (('reviewer_id', 'reviewer'), ('author_id', 'author')):
        require(assignment.get(key) == predecessor.get(key), rule)
    require(assignment.get('subject') == predecessor.get('subject'), 'native_subject')
    if assignment.get('route_id') != predecessor.get('route_id'):
        routes = records.get('review_route', {})
        old, new = routes.get(predecessor.get('route_id')), routes.get(assignment.get('route_id'))
        require(kind == 'refusal_replacement' and old is not None and new is not None
                and repair.is_same_route(old, new) and old.get('runtime') != new.get('runtime')
                and replacement.is_session_turn(artifacts, predecessor), 'route')
    context = _read_review_binding(assignment, 'context')
    parent_context = _read_review_binding(predecessor, 'context')
    if native:
        own = _read_native_closure_binding(records, artifacts, assignment)
        prior = _read_native_closure_binding(records, artifacts, predecessor)
        for key, rule in (('subject_digest', 'native_subject'), ('claim_digest', 'native_claim')):
            require(own['packet'][key] == prior['packet'][key], rule)
        require(context.get('native_packet') == parent_context.get('native_packet'), 'native_packet')
        chain, parent_chain = assignment.get('reading_chain', {}), predecessor.get('reading_chain', {})
        require(chain.get('first_assignment_id') == parent_chain.get('first_assignment_id'), 'chain_root')
        if chain:
            require(chain.get('turn') == parent_chain.get('turn', 0) + (0 if replacement_edge else 1), 'turn_number')
            require(chain.get('inventory') == parent_chain.get('inventory'), 'inventory')
            require(assignment.get('capacity_plan') == predecessor.get('capacity_plan'), 'capacity_plan')
        if kind == 'capacity_replacement' and own.get('bound') is not None:
            require(own['bound'] == prior['bound'], 'state')
    if replacement_edge:
        require(context.get('prior_assignment_id') == parent_context.get('prior_assignment_id'), 'scientific_predecessor')
        if kind == 'capacity_replacement':
            parts_protocol = _read_review_binding(assignment, 'review_parts').get('protocol')
            native_reading = native and (bool(assignment.get('reading_chain'))
                or parts_protocol not in ('exactory-review-parts-v2', 'exactory-review-parts-v3'))
            require(context.get('reading_replacement') == predecessor['id'] if native_reading else True,
                    'scientific_predecessor')
        from .review_refusal_notice import PROTOCOL_V2
        notice = None
        if kind == 'refusal_replacement' and assignment.get('packet') and artifacts is not None:
            notice = json.loads(artifacts.read(assignment['packet'])).get('output_refusal')
        if (assignment.get('capacity_plan') and assignment.get('reading_chain')
                and not (isinstance(notice, dict) and notice.get('protocol') == PROTOCOL_V2)):
            slot = predecessor.get('slot_id', predecessor['id'])
        else:
            slot = repair.slot_id(records, predecessor)
        require(assignment.get('slot_id') == slot, 'position_slot',
                'The replacement changes the slot of its scientific position.')
        if context.get('output_refusal') is not None:
            replacement.validate_replacement_origin(records, artifacts, assignment)
    elif kind == 'protocol_repair':
        if edge['binding'] == 'context.context_repair.assignment_id':
            repair.validate_repair_origin(records, artifacts, assignment)
        elif edge['binding'] == 'context.session_refresh.assignment_id':
            require(assignment.get('slot_id') == repair.slot_id(records, predecessor), 'position_slot')
        elif edge['binding'] == 'context.staged_upgrade.assignment_id':
            from . import review_staged as staged
            binding = _read_review_binding(assignment, 'staged_review')
            require(assignment.get('role') in ('result', 'adjudicator') and binding.get('kind') == 'controller', 'controller')
            epoch_id = binding.get('epoch_id')
            require(isinstance(epoch_id, str), 'controller')
            epoch = records.get('review_epoch', {}).get(epoch_id)
            require(isinstance(epoch, dict) and epoch.get('id') == epoch_id, 'controller')
            require(isinstance(epoch.get('manifest'), dict) and epoch.get('protocol') == staged.PROTOCOL, 'controller')
            staged._validate_epoch(epoch)
            require(epoch.get('controller_assignment_id') == assignment['id'], 'controller')
            require(all(epoch.get(key) == assignment.get(key) for key in
                        ('role', 'subject', 'reviewer_id', 'author_id', 'route_id')), 'controller')
            require(epoch.get('slot_id') == assignment.get('slot_id') == repair.slot_id(records, predecessor), 'position_slot')
            origin = epoch.get('predecessor')
            require(isinstance(origin, dict) and origin.get('assignment_id') == predecessor['id']
                    and origin.get('assignment_digest') == digest(predecessor), 'controller')


def _read_review_closure(records, assignment, artifacts):
    visited, active, edges, bindings, positions, recoveries = {}, set(), [], {}, {}, {}
    history_parents, history_slots = {}, {}
    def read_history_slot(row):
        identifier = row['id']
        if identifier not in history_slots:
            if row.get('slot_id') is not None:
                slot = row['slot_id']
            elif identifier in history_parents:
                slot = read_history_slot(history_parents[identifier])
            else:
                from .review_context_repair import slot_id
                slot = slot_id(records, row)
            history_slots[identifier] = slot
        return history_slots[identifier]
    def visit(row):
        identifier = row.get('id')
        text(identifier, 'Closure assignment', code='invalid_review_context')
        if identifier in active:
            raise _closure_error(row, 'cycle', 'The closure ancestry contains a cycle.')
        if identifier in visited:
            return
        active.add(identifier)
        for name in ('context', 'subject', 'staged_review', 'reading_chain'):
            _read_review_binding(row, name)
        if row.get('slot_id') is not None:
            text(row['slot_id'], 'Closure slot', code='invalid_review_context')
        recovery = _read_closure_recovery(records, artifacts, row)
        if recovery is not None:
            recoveries[recovery['replaced_assignment_id']] = recovery
        try:
            declared = _list_closure_edges(records, artifacts, row)
        except ResearchError as error:
            details = dict(error.details or {})
            details.setdefault('offending_assignment_id', identifier)
            raise ResearchError(error.code, error.message, details) from error
        parents = []
        for edge in declared:
            try:
                parent = _read_closure_assignment(records, edge['parent_id'])
            except ResearchError as error:
                details = dict(error.details or {}, offending_assignment_id=identifier,
                               edge_kind=edge['kind'], binding=edge['binding'])
                raise ResearchError(error.code, error.message, details) from error
            parents.append((edge, parent))
            if edge['kind'] == 'scientific_history' and edge['closure']:
                history_parents[identifier] = parent
        for edge, parent in parents:
            visit(parent)
        bindings[identifier] = _read_native_closure_binding(records, artifacts, row)
        _read_closure_revision(records, row, artifacts)
        for edge, parent in parents:
            try:
                _validate_closure_edge(records, artifacts, row, parent, edge, read_history_slot=read_history_slot)
            except ResearchError as error:
                recovered = recoveries.get(identifier)
                if not (recovered is not None and (error.details or {}).get('rule') == 'position_slot'
                        and 'slot_id' not in row and edge['kind'] == 'refusal_replacement'
                        and edge['parent_id'] == recovered['refusal_assignment_id']):
                    details = dict(error.details or {})
                    details.setdefault('offending_assignment_id', identifier)
                    details.setdefault('predecessor_id', edge['parent_id'])
                    details.setdefault('edge_kind', edge['kind'])
                    details.setdefault('binding', edge['binding'])
                    raise ResearchError(error.code, error.message, details) from error
                # The historical hook has authenticated every other binding of this retained member.
        ownership = [edge['parent_id'] for edge in declared if
            edge['kind'] in ('refusal_replacement', 'capacity_replacement', 'legacy_slot') and edge['supersedes']
            or edge['binding'] in ('context.context_repair.assignment_id', 'context.staged_upgrade.assignment_id',
                                  'context.session_refresh.assignment_id', 'staged_review.controller_assignment_id')]
        positions[identifier] = positions[ownership[0]] if ownership else identifier
        if (row.get('capacity_plan') and row.get('reading_chain') and not ownership
                and row.get('slot_id') not in (None, identifier)):
            raise _closure_error(row, 'position_slot', 'A fresh native position cannot claim another position slot.')
        edges.extend(declared)
        visited[identifier] = row
        active.remove(identifier)
    visit(assignment)
    adjacency = {}
    for edge in edges:
        if edge['closure']:
            adjacency.setdefault(edge['child_id'], []).append(edge['parent_id'])
    members = set()
    def include(identifier):
        if identifier in members:
            return
        members.add(identifier)
        for parent in adjacency.get(identifier, ()):
            include(parent)
    include(assignment['id'])
    staged = _read_review_binding(assignment, 'staged_review')
    chain = _read_review_binding(assignment, 'reading_chain')
    if staged.get('kind') == 'task':
        controller = visited[staged['controller_assignment_id']]
        root = _read_scoped_review_closure(records, controller, artifacts)['root_id']
    elif chain:
        root = chain.get('first_assignment_id')
        if root not in members:
            raise _closure_error(assignment, 'chain_root', 'The native chain root is outside its validated closure.')
    else:
        root = min(members, key=lambda identifier: (_read_closure_revision(records, visited[identifier], artifacts), identifier))
    claims = {bindings[identifier]['statement_digest'] for identifier in members
              if bindings[identifier] is not None and bindings[identifier]['statement_digest'] is not None}
    own_claim = (bindings[assignment['id']] or {}).get('statement_digest')
    refreshed = any(edge['binding'] == 'context.session_refresh.assignment_id' and edge['child_id'] in members
                    for edge in edges)
    if len(claims) > 1 and not (refreshed and own_claim is not None):
        raise _closure_error(assignment, 'native_claim',
                             'The next scientific turn does not retain its required predecessor or scientific binding.')
    return dict(root_id=root, member_ids=sorted(members),
        edges=sorted((edge for edge in edges if edge['child_id'] in members),
                     key=lambda edge: (edge['child_id'], edge['kind'], edge['parent_id'], edge['binding'])),
        position_ids={identifier: positions[identifier] for identifier in sorted(members)},
        statement_digest=own_claim if own_claim is not None else next(iter(claims), None),
        recovered_assignment_ids=sorted(set(recoveries) & members))


def _read_scoped_review_closure(records, assignment, artifacts):
    if artifacts is None:
        return _read_review_closure(records, assignment, artifacts)
    from .storage import _PostCreationSnapshot, _HistoricalSnapshot
    evaluation = Evaluation.of(records, artifacts)
    scope = evaluation.find_root()._runtime_scope[0]
    cache = None if scope is None else scope.get('review_closure_roots')
    if cache is None or not isinstance(records, (_PostCreationSnapshot, _HistoricalSnapshot)):
        return _read_review_closure(records, assignment, artifacts)
    assignment_digest = digest(assignment)
    key = (id(records), id(evaluation.store), assignment_digest)
    if key not in cache:
        closure = _read_review_closure(records, assignment, artifacts)
        cache[key] = dict(records=records, artifact_store=evaluation.store,
                          assignment_digest=assignment_digest, closure=closure)
    return cache[key]['closure']


def find_review_closure_root(records, assignment, artifacts=None):
    closure = _read_review_closure(records, assignment, artifacts)
    return records.get('review_assignment', {}).get(closure['root_id'], assignment)


def _find_scoped_review_closure_root(records, assignment, artifacts):
    closure = _read_scoped_review_closure(records, assignment, artifacts)
    return records.get('review_assignment', {}).get(closure['root_id'], assignment)


def find_review_post(records, assignment, artifacts=None, *, check_unbound=True):
    posts = records.get('problem_post', {})
    if not posts:
        return None
    from .strategy import find_orchestration
    if find_orchestration(records) != 'problem_creation':
        return None
    if assignment.get('role') not in ('bar', 'slate', 'result', 'adjudicator', 'native_math'):
        return None
    staged = _read_review_binding(assignment, 'staged_review')
    subject = _read_review_binding(assignment, 'subject')
    if subject.get('kind') not in (None, 'problem'):
        return None
    if not check_unbound:
        if assignment.get('role') == 'native_math':
            from .native_review import load_packet
            from .openness_reading import is_openness_packet
            reference = _read_review_binding(assignment, 'context').get('native_packet')
            if reference is None or artifacts is None:
                raise ResearchError('invalid_native_review_packet', 'The native closure binding must be verified')
            packet = load_packet(Evaluation.of(records, artifacts), reference, assignment['reviewer_id'])
            if not is_openness_packet(packet):
                return None
            if (packet['kind'] != 'result' or not isinstance(packet['subject'].get('statement'), str)
                    or not isinstance(packet['subject'].get('resolution_criteria'), str)
                    or compute_statement_digest(packet['subject']) != packet['claim_digest']):
                raise ResearchError('invalid_native_review_packet', 'The openness claim digest must bind its statement')
            claim = packet['claim_digest']
        else:
            binding = _read_native_closure_binding(records, artifacts, assignment)
            claim = None if binding is None else binding['statement_digest']
        return next((post for post in posts.values() if claim is not None and post['statement_digest'] == claim), None)
    closure = _read_scoped_review_closure(records, assignment, artifacts)
    claim = closure['statement_digest']
    if claim is not None:
        return next((post for post in posts.values() if post['statement_digest'] == claim), None)
    if assignment.get('role') == 'native_math':
        return None
    root = assignment if closure['root_id'] == assignment['id'] else _read_closure_assignment(records, closure['root_id'])
    for post in posts.values():
        read = getattr(records, 'read_creation_revision', None)
        created = read('problem_post', post['id']) if callable(read) else None
        revision = post.get('recorded_revision', created)
        if (type(revision) is not int or revision < 1 or created is not None and revision != created):
            raise ResearchError('problem_post_revision_missing',
                'The post needs its authenticated local creation revision', dict(post_id=post['id']))
        if revision > root['recorded_revision']:
            return post
    return None


def require_unposted_review(records, assignment, artifacts=None, *, check_unbound=True):
    """Refuse prospective review work while leaving historical readers usable."""
    post = find_review_post(records, assignment, artifacts, check_unbound=check_unbound)
    if post is not None:
        details = dict(post_id=post['id'])
        subject = _read_review_binding(assignment, 'subject')
        if subject.get('statement_id') is not None:
            details['statement_id'] = subject['statement_id']
        elif check_unbound:
            details['closure_root_id'] = _find_scoped_review_closure_root(
                records, assignment, artifacts)['id']
        raise ResearchError("problem_already_posted", "This exact statement already has a recorded post.",
                            details)


def describe_problem_work(records, pending):
    """Attach research steps to completed scientific defects without resampling the review."""
    from .research_decisions import list_stated_objections
    workflows = {"problem_statement": "problem-statement", "problem_openness": "problem-openness",
                 "problem_value": "problem-value", "problem_citations": "read", "stop": "problem-decision"}
    result = []
    for item in pending:
        row = dict(item)
        if row["code"] == "problem_assurance_pending":
            review = records.get("value_review", {}).get(row.get("review_id"), {})
            checks = review.get("payload", {}).get("value", {}).get("assurances", [])
            row["next"] = [dict(kind="research", workflow=workflows[check["kind"]],
                scope=dict(review_id=row["review_id"], assurance=check["kind"]), text=check["reason"],
                prerequisite="scientific_evidence_addressing_the_recorded_finding") for check in checks
                if check["kind"] in row.get("assurances", []) and check["kind"] in workflows]
        elif row["code"] == "research_objection_unresolved":
            identifier = row["objection_id"]
            stated = next((objection for review in records.get("value_review", {}).values()
                           if review.get("payload", {}).get("objections")
                           for objection in list_stated_objections(review) if objection["id"] == identifier), {})
            row["next"] = [dict(kind="research", workflow="review-assignment", scope=dict(objection_id=identifier),
                prerequisite=stated.get("resolution_condition") or "evidence_resolving_the_exact_recorded_objection",
                text="Address the scientific resolution condition of " + identifier + " before its successor assessment.")]
        result.append(row)
    return result


def assess_post(records, artifacts, *, source_guards=None, check_source_freshness=True, context_failures=None):
    artifacts = Evaluation.of(records, artifacts)
    require_problem(records)
    from .research_decisions import assess_problem_reviews
    statement = find_current_statement(records)
    posted = _project_authoritative_post(records, statement)
    if posted is not None:
        return _assess_recorded_post(records, artifacts, posted, source_guards=source_guards,
                                    check_source_freshness=check_source_freshness,
                                    context_failures=context_failures)
    minimum, attempt, openness = _assess_minimum(records, artifacts)
    # A packet is judged only when its own evidence is available. Missing claim
    # evidence is already reported with the more useful minimum obligations.
    reviews = assess_problem_reviews(records, artifacts, check_evidence=not minimum)
    pending = list(minimum)
    if check_source_freshness and records.get('problem_forming_import'):
        from .problem_forming_import import require_fresh_sources as require_fresh_forming
        try:
            require_fresh_forming(records, artifacts, guards=source_guards)
        except ResearchError as error:
            pending.append(obligation(error.code, error.message, **(error.details or {})))
    if check_source_freshness and records.get('problem_objection_carry'):
        from .problem_objection_carry import require_fresh_sources
        try:
            require_fresh_sources(records, artifacts, guards=source_guards)
        except ResearchError as error:
            pending.append(obligation(error.code, error.message, **(error.details or {})))
    pending.extend(reviews["obligations"])
    outcomes = collect_review_outcomes(records, artifacts)
    pending.extend(assess_source_requests(records, artifacts, outcomes=outcomes))
    decision = find_latest(records, "problem_decision")
    evidence_digest = None
    # Currency is a digest of explicitly named immutable records. Do not run
    # historical execution assessment under today's preparation snapshot.
    try:
        evidence_digest = compute_problem_evidence_digest(records, artifacts)
    except ResearchError as error:
        if not minimum:
            pending.append(obligation(error.code, error.message, **(error.details or {})))
    if decision is None or decision["action"] != "post":
        pending.append(obligation("problem_decision_missing", "Record a post decision after both observed result reviews."))
    elif decision["problem_evidence_digest"] != evidence_digest:
        pending.append(obligation("problem_decision_stale", "Reassess the changed evidence and record a current post decision.", decision_id=decision["id"]))
    elif not minimum:
        selected = assess_problem_reviews(records, artifacts, decision["review_ids"], decision["bar_review_ids"])
        pending.extend(selected["obligations"])
    posted = find_post(records, statement)
    if posted is not None:
        pending.append(obligation("problem_already_posted", "This exact statement already has a recorded post.", post_id=posted["id"], problem_id=posted["problem_id"]))
    # The collected pair and the decision's pair can each require a regrade.
    regrades = [row for row in pending if row["code"] == "problem_rubric_regrade_required"]
    if regrades:
        pending = [row for row in pending if row["code"] != "problem_rubric_regrade_required"]
        pending.append(dict(regrades[0], review_ids=sorted({identifier for row in regrades
                                                          for identifier in row["review_ids"]})))
    if records.get("review_epoch"):
        pending = describe_problem_work(records, pending)
    unique = list({digest(row): row for row in pending}.values())
    continuation_codes = ('problem_evidence_part_pending', 'review_parts_pending', 'review_result_pending')
    unique.sort(key=lambda row: row['code'] not in continuation_codes)
    slate = find_current_slate(records)
    milestone = "exploration"
    if slate is not None:
        milestone = "slate"
        if slate["selected"] and statement is not None:
            milestone = "formulation"
            if not attempt:
                milestone = "attempt"
                if not openness:
                    milestone = "openness"
    if not minimum and reviews is not None and reviews["ready"] and decision is not None and decision["action"] == "post" and decision["problem_evidence_digest"] == evidence_digest:
        milestone = "value"
    if posted is not None:
        milestone = "post"
    posted_state = {}
    if posted is not None:
        after_post = describe_after_post_obligations(unique)
        from .problem_reports import describe_post_condition_findings
        after_post.extend(describe_post_condition_findings(posted))
        after_post.extend(describe_posted_calls(records, artifacts))
        after_post.extend(dict(row, code="problem_post_fact", explanation=row["fact"], reason=row["fact"])
                          for row in sorted(records.get("problem_post_fact", {}).values(),
                                            key=lambda row: (row["recorded_revision"], row["id"]))
                          if row["post_id"] == posted["id"])
        unique = [row for row in unique if row["code"] == "problem_already_posted"]
        shown_post = dict(posted, gate=posted.get("gate", "passed"))
        if posted.get("gate") == "bypassed" and "recorded_at" not in posted:
            shown_post.update(recorded_at=posted["posted_at"], posted_at=None)
            time_statement = records.get("problem_post_time", {}).get(posted["id"])
            if time_statement is not None:
                shown_post.update(posted_at=time_statement["posted_at"], time_statement=time_statement)
        posted_state = dict(after_post=after_post, post=shown_post)
    slots = ({"slot_outcomes": reviews['slot_outcomes']} if 'slot_outcomes' in reviews else
             {"slot_outcomes": collect_staged_slots(outcomes)} if records.get('review_epoch') else {})
    return dict({"ready": not unique, "obligations": unique, "counts": {"obligations": len(unique)},
            "digest": digest({"problem_evidence_digest": evidence_digest, "decision": decision, "obligations": unique}),
            "orchestration": "problem_creation", "milestone": milestone,
            "problem_evidence_digest": evidence_digest, "statement_id": None if statement is None else statement["id"],
            "decision_id": None if decision is None else decision["id"]}, **slots, **posted_state)


def _record_review_context_failure(failures, error, assignment_id=None, *, component='closure', post=None):
    cause = error.message if isinstance(error, ResearchError) else (
        'A retained input of this review does not parse as JSON. Check the record with record-check.')
    original = dict(error.details or {}) if isinstance(error, ResearchError) else dict(kind=type(error).__name__)
    message = cause
    if post is not None:
        cleaned = cause.rstrip('.!?。')
        if component == 'closure' and assignment_id is not None:
            message = ("The post remains recorded. Review chain {0} could not be classified because {1}. "
                       "Check that chain's retained record.").format(assignment_id, cleaned)
        else:
            message = 'The post remains recorded. Component {0} could not be evaluated because {1}.'.format(component, cleaned)
    details = dict(component=component,
        offending_assignment_id=original.get('offending_assignment_id', original.get('assignment_id')),
        predecessor_id=original.get('predecessor_id'), edge_kind=original.get('edge_kind'),
        binding=original.get('binding'), rule=original.get('rule'), cause_message=cause, cause_details=original)
    row = dict(assignment_id=assignment_id,
        code=error.code if isinstance(error, ResearchError) else 'review_input_unreadable', message=message, details=details)
    if failures is None:
        raise error
    if digest(row) not in {digest(item) for item in failures}:
        failures.append(row)
    failures.sort(key=lambda item: (item.get('assignment_id') is None, item.get('assignment_id') or '',
        (item.get('details') or {}).get('component', ''), item['code'], digest(item)))
    return row


def _select_review_chain_heads(records, artifacts, *, context_failures=None):
    assignments = records.get('review_assignment', {})
    suppressed, candidates = set(), []
    posted = _project_authoritative_post(records, find_current_statement(records))
    for identifier in sorted(assignments):
        assignment = assignments[identifier]
        try:
            if _read_review_binding(assignment, 'staged_review').get('kind') == 'task':
                continue
            candidates.append(identifier)
            closure = _read_scoped_review_closure(records, assignment, artifacts)
            suppressed.update(edge['parent_id'] for edge in closure['edges'] if edge['supersedes'])
        except (ResearchError, json.JSONDecodeError) as error:
            if identifier not in candidates:
                candidates.append(identifier)
            _record_review_context_failure(context_failures, error, identifier, post=posted)
    return sorted(set(candidates) - suppressed)


def describe_review_chains(records, artifacts, *, context_failures=None):
    rows = []
    posted = _project_authoritative_post(records, find_current_statement(records))
    for identifier in _select_review_chain_heads(records, artifacts, context_failures=context_failures):
        row = dict(assignment_id=identifier, classification='invalid', closure_root_id=None,
            statement_digest=None, post_id=None, problem_id=None, export_digest=None, recovered_assignment_ids=[])
        try:
            assignment = records['review_assignment'][identifier]
            closure = _read_scoped_review_closure(records, assignment, artifacts)
            post = find_review_post(records, assignment, artifacts)
            row.update(classification='closed' if post is not None else 'independent',
                closure_root_id=closure['root_id'], statement_digest=closure['statement_digest'],
                recovered_assignment_ids=closure['recovered_assignment_ids'])
            if post is not None:
                row.update(post_id=post['id'], problem_id=post.get('problem_id'), export_digest=post.get('export_digest'))
        except (ResearchError, json.JSONDecodeError) as error:
            _record_review_context_failure(context_failures, error, identifier, post=posted)
        rows.append(row)
    return rows


def describe_posted_calls(records, artifacts, *, context_failures=None, review_chains=None):
    """Keep historical lineage closure separate from actual call settlement."""
    from .review_stop import describe_closed_calls
    if not records.get('problem_post'):
        return []
    chains = (describe_review_chains(records, artifacts, context_failures=context_failures)
              if review_chains is None else review_chains)
    result, seen = [], set()
    posted = _project_authoritative_post(records, find_current_statement(records))
    for row in chains:
        if row['classification'] != 'closed':
            continue
        identifier = row['assignment_id']
        try:
            for call in describe_closed_calls(records, artifacts, records['review_assignment'][identifier]):
                identity = (call.get('operation'), call.get('invocation_id'), call.get('reservation_id'))
                if identity in seen:
                    continue
                seen.add(identity)
                if call['closed']:
                    reason = 'The post closed this reviewer call.'
                else:
                    kind = 'invocation' if call.get('invocation_id') is not None else 'reservation'
                    reason = ('The post closed this review chain, but {0} {1} is not settled. '
                        'Follow the reported settlement step. It makes no new reviewer call.').format(kind, call[kind + '_id'])
                result.append(dict(call, code='review_call_closed' if call['closed'] else 'review_invocation_pending',
                                   explanation=reason, reason=reason))
        except (ResearchError, json.JSONDecodeError) as error:
            _record_review_context_failure(context_failures, error, identifier, component='post.calls', post=posted)
    return result


def _project_authoritative_post(records, statement):
    posted = find_post(records, statement)
    if posted is None:
        return None
    shown = copy.deepcopy(posted)
    shown.setdefault('gate', 'passed')
    if posted.get('gate') == 'bypassed' and 'recorded_at' not in posted:
        shown.update(recorded_at=posted['posted_at'], posted_at=None)
        time_statement = records.get('problem_post_time', {}).get(posted['id'])
        if time_statement is not None:
            shown.update(posted_at=time_statement['posted_at'], time_statement=copy.deepcopy(time_statement))
    return shown


def _apply_authoritative_post(report, posted):
    if posted is None:
        return report
    terminal = dict(code='problem_already_posted', explanation=(
        'This exact statement already has a recorded post. Verify or read back public problem {0}. '
        'Do not submit it again.').format(posted['problem_id']), post_id=posted['id'], problem_id=posted['problem_id'])
    pending = [row for row in report.get('obligations', []) if row['code'] != 'problem_already_posted']
    report.update(post=copy.deepcopy(posted), orchestration='problem_creation', milestone='post', ready=False,
                  obligations=[terminal] + pending, next=terminal)
    report['counts'] = dict(report.get('counts', {}), obligations=len(report['obligations']))
    return report


def _read_posted_component(component, reader, *, assignment_id=None, context_failures, assessment_components):
    state, value = 'complete', None
    try:
        value = reader()
    except (ResearchError, json.JSONDecodeError) as error:
        state = 'failed'
        _record_review_context_failure(context_failures, error, assignment_id, component=component)
    entry = dict(component=component, assignment_id=assignment_id, state=state)
    assessment_components[:] = [row for row in assessment_components
                               if (row['component'], row['assignment_id']) != (component, assignment_id)]
    assessment_components.append(entry)
    assessment_components.sort(key=lambda row: (row['component'], row['assignment_id'] is None, row['assignment_id'] or ''))
    return dict(state=state, value=value)


def _describe_retained_review_findings(records):
    return [dict(code='problem_retained_review_findings', explanation='Retained scientific findings remain recorded.',
        reason='Retained scientific findings remain recorded.', record_kind=kind, record_id=identifier,
        record_digest=digest(row), record=copy.deepcopy(row), assessment_state='retained')
        for kind in ('problem_report', 'value_review') for identifier, row in sorted(records.get(kind, {}).items())]


def _assess_recorded_post(records, artifacts, posted, *, source_guards, check_source_freshness, context_failures):
    from .research_decisions import assess_problem_reviews
    failures = [] if context_failures is None else context_failures
    components, values, after_post = [], {}, []
    report = _apply_authoritative_post(dict(after_post=after_post, assessment_components=components), posted)
    def read(name, reader, *, applies=True, dependencies=()):
        if not applies:
            components.append(dict(component=name, assignment_id=None, state='not_applicable'))
            values[name] = dict(state='not_applicable', value=None)
            return None
        def evaluate():
            failed = [key for key in dependencies if values[key]['state'] == 'failed']
            if failed:
                raise ResearchError('review_component_dependency_failed',
                    'The component depends on unavailable assessment: ' + ', '.join(failed) + '.', dict(dependencies=failed))
            return reader()
        added = []
        value = _read_posted_component(name, evaluate, context_failures=added, assessment_components=components)
        # Normalize against the authoritative post without concealing the original cause.
        if added:
            for failure in added:
                detail = failure['details']
                _record_review_context_failure(failures, ResearchError(failure['code'], detail['cause_message'],
                    detail['cause_details']), failure['assignment_id'], component=name, post=posted)
        values[name] = value
        return value['value']
    def findings(name, reader, **kwargs):
        result = read(name, reader, **kwargs)
        if result:
            after_post.extend(describe_after_post_obligations(result))
        return result
    statement = find_current_statement(records)
    findings('minimum.slate', lambda: assess_slate(records, artifacts))
    findings('minimum.statement', lambda: [] if statement is not None else [obligation(
        'problem_statement_missing', 'Record the exact statement and resolution criteria.')])
    attempt = findings('minimum.attempt', lambda: assess_attempt(records, artifacts))
    openness = findings('minimum.openness', lambda: assess_openness(records, artifacts))
    def value_findings():
        from .problem_account_derivations import assess_account_currency
        value = find_value(records)
        if value is None or statement is None or value['statement_id'] != statement['id']:
            return [obligation('problem_value_missing', "Bind motivation and current-state paragraphs to this statement's evidence.",
                               statement_id=None if statement is None else statement['id'])]
        currency = assess_account_currency(records, value)
        if not currency:
            validate_value(records, artifacts, value)
        return currency
    findings('minimum.value', value_findings)
    findings('minimum.formal_checks', lambda: assess_formal_checks(records))
    findings('minimum.assessment', lambda: assess_assessment(records, artifacts))
    read('minimum.citations', lambda: project_citations(records, artifacts, use_registry=False))
    for name, kind, module in (('sources.forming', 'problem_forming_import', 'problem_forming_import'),
                              ('sources.objection_carry', 'problem_objection_carry', 'problem_objection_carry')):
        def freshness(module=module):
            import importlib
            try:
                importlib.import_module('.' + module, __package__).require_fresh_sources(records, artifacts, guards=source_guards)
            except ResearchError as error:
                after_post.extend(describe_after_post_obligations([
                    obligation(error.code, error.message, **(error.details or {}))]))
                raise
        read(name, freshness, applies=check_source_freshness and bool(records.get(kind)))
    minimum_keys = tuple(key for key in values if key.startswith('minimum.'))
    minimum_known = all(values[key]['state'] == 'complete' for key in minimum_keys)
    minimum = [row for key in minimum_keys if key != 'minimum.citations' for row in values[key]['value'] or []]
    reviews = read('reviews.current', lambda: assess_problem_reviews(records, artifacts,
                   check_evidence=minimum_known and not minimum), dependencies=minimum_keys)
    if reviews:
        after_post.extend(describe_after_post_obligations(reviews['obligations']))
    outcome_failures = []
    outcomes = read('reviews.outcomes', lambda: collect_review_outcomes(records, artifacts, context_failures=outcome_failures))
    outcomes_failed = bool(outcome_failures)
    for failure in outcome_failures:
        detail = failure['details']
        _record_review_context_failure(failures, ResearchError(failure['code'], detail['cause_message'],
            detail['cause_details']), failure['assignment_id'], component=detail['component'], post=posted)
    if outcomes_failed:
        values['reviews.outcomes']['state'] = 'failed'
        for entry in components:
            if entry['component'] == 'reviews.outcomes':
                entry['state'] = 'failed'
    findings('sources.requests', lambda: assess_source_requests(records, artifacts, outcomes=outcomes),
             dependencies=('reviews.outcomes',))
    evidence = read('evidence.digest', lambda: compute_problem_evidence_digest(records, artifacts))
    decision = find_latest(records, 'problem_decision')
    selected = read('reviews.selected', lambda: assess_problem_reviews(records, artifacts,
        decision['review_ids'], decision['bar_review_ids']), applies=decision is not None and decision.get('action') == 'post',
        dependencies=minimum_keys + ('evidence.digest', 'reviews.current'))
    if selected:
        after_post.extend(describe_after_post_obligations(selected['obligations']))
    def decision_findings():
        if decision is None or decision['action'] != 'post':
            return [obligation('problem_decision_missing', 'Record a post decision after both observed result reviews.')]
        if decision['problem_evidence_digest'] != evidence:
            return [obligation('problem_decision_stale', 'Reassess the changed evidence and record a current post decision.',
                               decision_id=decision['id'])]
        return []
    findings('decision', decision_findings, dependencies=('evidence.digest',))
    from .problem_reports import describe_post_condition_findings
    findings('post.conditions', lambda: describe_post_condition_findings(posted))
    chains = describe_review_chains(records, artifacts, context_failures=failures)
    calls = read('post.calls', lambda: describe_posted_calls(records, artifacts, context_failures=failures, review_chains=chains))
    after_post.extend(calls or [])
    # Keep independent current work separate from findings of the posted statement.
    classifications = {row['assignment_id']: row['classification'] for row in chains}
    for row in outcomes or []:
        identifier = row['assignment']['id']
        pending = [dict(item, assignment_id=identifier) for item in row['state'].get('obligations', [])]
        if classifications.get(identifier) == 'closed':
            after_post.extend(describe_after_post_obligations(pending))
        elif classifications.get(identifier) == 'independent':
            report['obligations'].extend(pending)
    read_facts = read('post.facts', lambda: [dict(row, code='problem_post_fact', explanation=row['fact'], reason=row['fact'])
        for row in sorted(records.get('problem_post_fact', {}).values(), key=lambda row: (row['recorded_revision'], row['id']))
        if row['post_id'] == posted['id']])
    after_post.extend(read_facts or [])
    retained = read('post.retained_findings', lambda: _describe_retained_review_findings(records))
    after_post.extend(retained or [])
    report.update(after_post=list({digest(row): row for row in after_post}.values()), review_chains=chains,
        review_context_failures=failures, problem_evidence_digest=evidence,
        statement_id=None if statement is None else statement['id'], decision_id=None if decision is None else decision['id'],
        digest=digest(dict(problem_evidence_digest=evidence, decision=decision)))
    if reviews and 'slot_outcomes' in reviews:
        report['slot_outcomes'] = reviews['slot_outcomes']
    components.sort(key=lambda row: (row['component'], row['assignment_id'] is None, row['assignment_id'] or ''))
    return _apply_authoritative_post(report, posted)


def describe_after_post_obligations(rows):
    """Retain posted-statement findings without prospective review actions."""
    return [dict({key: value for key, value in row.items() if key != "next"},
                 reason=row.get("reason", row["explanation"])) for row in rows
            if row["code"] != "problem_already_posted"]


def prepare_decision(records, artifacts, value, revision, *, source_guards=None):
    artifacts = Evaluation.of(records, artifacts)
    require_problem(records)
    fields(value, ("id", "action", "review_ids", "bar_review_ids", "reason"))
    text(value["id"], "Problem decision ID")
    text(value["reason"], "Problem decision reason")
    if not isinstance(value["action"], str) or value["action"] not in {"post", "revise", "withdraw"}:
        raise ResearchError("invalid_input", "Problem decision action must be post, revise or withdraw")
    strings(value["review_ids"], "Problem result review IDs")
    strings(value["bar_review_ids"], "Problem bar review IDs")
    evidence_digest = None
    if value["action"] == "post":
        if records.get('problem_forming_import'):
            from .problem_forming_import import require_fresh_sources as require_fresh_forming
            require_fresh_forming(records, artifacts, guards=source_guards)
        if records.get('problem_objection_carry'):
            from .problem_objection_carry import require_fresh_sources
            require_fresh_sources(records, artifacts, guards=source_guards)
        pending = assess_minimum(records, artifacts)
        if pending:
            raise ResearchError("problem_minimum_unmet", "Complete the current statement, openness and value evidence first", {"obligations": pending})
        from .research_decisions import assess_problem_reviews
        review = assess_problem_reviews(records, artifacts, value["review_ids"], value["bar_review_ids"])
        pending = review["obligations"] + assess_source_requests(records, artifacts)
        if records.get("review_epoch"):
            from .report_views import order_obligations
            pending = order_obligations(pending)
            pending = describe_problem_work(records, pending)
        if pending:
            raise ResearchError(pending[0]["code"], pending[0]["explanation"], {"obligations": pending})
        evidence_digest = compute_problem_evidence_digest(records, artifacts)
    record = dict(value, problem_evidence_digest=evidence_digest, recorded_revision=revision)
    if value["action"] == "withdraw":
        statement = find_current_statement(records)
        slate = find_current_slate(records)
        record["statement_id"] = None if statement is None else statement["id"]
        record["candidate_ids"] = ([statement["candidate_id"]] if statement is not None and statement.get("candidate_id")
                                   else slate["selected"] if statement is None and slate is not None else [])
    return [immutable_record(records, "problem_decision", value["id"], record)], record


def build_post_files(records, artifacts, *, include_references=False, citation_projection=None):
    """Compose the statement, value paragraphs and citations without claiming any decision or review."""
    statement, value = find_current_statement(records), find_value(records)
    citations = (project_citations(records, artifacts, use_registry=False) if citation_projection is None
                 else citation_projection["citations"])
    files = {"title.txt": statement["title"], "statement.md": statement["statement"],
             "criteria.md": statement["resolution_criteria"],
             "motivation.md": "\n\n".join(row["text"] for row in value["motivation"]),
             "state.md": "\n\n".join(row["text"] for row in value["current_state"]),
             "citations.json": json.dumps(citations, ensure_ascii=False, sort_keys=True, indent=2)}
    # Only a value record with the section yields this file, so the export of an earlier value record keeps its file set and its digest.
    if "changes_if_resolved" in value:
        files["changes-if-resolved.md"] = "\n\n".join(row["text"] for row in value["changes_if_resolved"])
    if include_references:
        references = (project_citations(records, artifacts, for_lookup=True, use_registry=False) if citation_projection is None
                      else citation_projection["references"])
        files["citation-refs.json"] = json.dumps(references, ensure_ascii=False, sort_keys=True, indent=2)
    formal = statement["formal_statement"]
    if formal is not None:
        files["formal-statement.txt"] = formal["text"]
    return files


def describe_cited_supplied_texts(records):
    """Label the supplied originals behind the ordinary public citations."""
    from .problem_evidence import collect_readings
    from .source_links import describe_supplied_readings
    return describe_supplied_readings(records, collect_readings(records))


def build_projection(records, artifacts, *, include_references=False, use_registry=False,
                     citation_policy="legacy", citation_snapshot_revision=None):
    statement = find_current_statement(records)
    decision = find_latest(records, "problem_decision")
    from .problem_citation_editions import EDITION_CITATION_POLICY, require_citation_policy, citation_manifest_fields
    require_citation_policy(citation_policy)
    edition_bound = citation_policy == EDITION_CITATION_POLICY
    projected = None
    if use_registry or edition_bound:
        from .problem_evidence import collect_readings, compose_citations, select_citation_readings
        projected = compose_citations(records, artifacts,
            select_citation_readings(records, collect_readings(records), citation_policy=citation_policy),
            use_registry=use_registry, citation_policy=citation_policy)
        include_references = True
    files = build_post_files(records, artifacts, include_references=include_references, citation_projection=projected)
    formal = statement["formal_statement"]
    from .review_protocol import assignment_state
    from .research_decisions import _response
    reviews = []
    staged = False
    for identifier in decision.get("review_ids", []):
        review = records.get("value_review", {}).get(identifier)
        if review is None:
            continue
        state = assignment_state(records, artifacts, review["assignment_id"])
        effective = state.get("effective") or {}
        staged = staged or bool(effective.get("composition_root") or effective.get("completion_root"))
        if effective:
            if effective.get("kind") not in ("ordinary", "paged") or "effective_output" not in effective:
                raise ResearchError("assessment_incomplete", "Export requires a completed effective review.",
                                    {"assignment_id": review["assignment_id"]})
            if _response(review["payload"]) != effective["effective_output"]:
                raise ResearchError("review_output_mismatch", "The recorded review must equal its completed effective result.")
            reviews.append(dict(id=identifier, assignment_id=review["assignment_id"], output=effective["effective_output"],
                                binding={key: value for key, value in effective.items() if key != "effective_output"}))
        else:
            reviews.append(dict(id=identifier, assignment_id=review["assignment_id"], output=_response(review["payload"]),
                                binding=dict(kind="ordinary", effective_output_digest=review.get("output_digest"))))
    if staged:
        files["reviews.json"] = json.dumps(reviews, ensure_ascii=False, sort_keys=True, indent=2)
    files = {name: (content + "\n").encode("utf-8") for name, content in files.items()}
    manifest = {"statement_id": statement["id"], "statement_digest": compute_statement_digest(statement),
                "problem_evidence_digest": compute_problem_evidence_digest(records, artifacts), "decision_id": decision["id"],
                "area": statement["area"], "formal_statement_language": None if formal is None else formal["language"],
                "files": {name: hashlib.sha256(content).hexdigest() for name, content in sorted(files.items())}}
    if include_references:
        manifest["schema"] = _REFERENCE_EXPORT_SCHEMA
    supplied = describe_cited_supplied_texts(records)
    if supplied:
        manifest['supplied_texts'] = supplied
    if use_registry:
        manifest.update(schema=_REGISTRY_CITATIONS_EXPORT_SCHEMA,
                        missing_registry_citations=projected["missing_registry_citations"])
    if edition_bound:
        manifest.update(citation_manifest_fields(projected, citation_snapshot_revision))
    files["problem-export.json"] = (json.dumps(manifest, ensure_ascii=False, sort_keys=True, indent=2) + "\n").encode()
    return files, manifest


def compute_export_digest(files):
    """The digest of an export's files: the name of its default folder and the export_digest of its post."""
    return digest({name: hashlib.sha256(data).hexdigest() for name, data in sorted(files.items())})


def has_exported_files(directory, files):
    """Whether directory holds exactly these files with these bytes. A name that starts with a dot, such as the
    .DS_Store that a file browser adds, is not part of an export."""
    return (directory.is_dir() and not directory.is_symlink()
            and {path.name for path in directory.iterdir() if not path.name.startswith(".")} == set(files)
            and all(not (directory / name).is_symlink() and (directory / name).is_file()
                    and (directory / name).read_bytes() == content for name, content in files.items()))


def export_problem(store, destination=None):
    """Write the reviewed parts into destination, by default final/problem/exports/<export digest>/ of the workspace
    root. A destination that already holds exactly these files is returned as it is."""
    from .exactory_api import validate_post_citation_field
    from .gates import require_ready
    snapshot = store.snapshot()
    records = snapshot["records"]
    artifacts = Evaluation.of(records, ArtifactStore(store.root))
    require_ready(assess_post(records, artifacts), "post")
    files, manifest = build_projection(records, artifacts, use_registry=True,
        citation_policy="edition-bound-v1", citation_snapshot_revision=snapshot["revision"])
    for index, citation in enumerate(json.loads(files["citations.json"]), start=1):
        try:
            validate_post_citation_field("citation", citation["citation"], index=index)
            validate_post_citation_field("locator", citation["locator"], index=index)
        except ResearchError as error:
            # The refusal names the cited version. problem-citation-metadata corrects the text of a citation only for
            # a work that it admits; for another work the stop is that of the command's own refusal.
            # problem-citation-locator corrects the locator only where its record is the locator of the citation;
            # for another work the stop is the decision of a refusal that names its cause, whose steps read the record.
            from .problem_citation_metadata import require_citation_metadata_work
            from .problem_evidence import collect_readings, has_correctable_locator, select_citation_readings
            from .stop_classes import STOP_GROUPS, describe_terminal
            selected = manifest["citation_bindings"][index - 1]["selected"]
            reading = records["reading"][selected["reading_id"]]
            error.details["version_id"] = reading["version_id"]
            if error.details["field"] == "citation":
                try:
                    require_citation_metadata_work(records, reading["version_id"])
                except ResearchError as refusal:
                    error.details.update(refusal=refusal.as_dict(),
                                         decision=describe_terminal(refusal.code)["details"]["decision"])
            elif not has_correctable_locator(records, reading):
                decision = {key: value for key, value in STOP_GROUPS["named_cause"]["next"].items() if key != "kind"}
                error.details["decision"] = copy.deepcopy(decision)
            raise
    return write_problem_export(store, records, files, manifest, destination)


def export_problem_override(store, destination=None, *, spec=None):
    """Compose the exact post material on a recorded instruction, with no reviewed decision claim."""
    snapshot = store.snapshot()
    records = snapshot["records"]
    require_problem(records)
    from .overrides import assess_write_authority, read_unrecorded_overrides, require_met_override_conditions
    artifacts = Evaluation.of(records, ArtifactStore(store.root))
    authority = assess_write_authority(records, read_unrecorded_overrides(store.root) or [],
                                       dict(kind="problem-override"), artifacts=artifacts)
    override = find_post_override(records)
    if not authority["covered"]:
        raise ResearchError("gate_override_required", "This export needs a recorded post override whose statement digest "
                            "matches the current statement text and resolution criteria. If the user has instructed you to "
                            "pass this stop, record their words with gate-override, gate post; otherwise report the stop")
    require_met_override_conditions(authority)
    if find_value(records) is None:
        raise ResearchError("problem_value_missing", "Record the problem's motivation and current state with problem-value "
                            "before this export")
    from .problem_evidence import validate_override_citation_spec
    citation_spec = validate_override_citation_spec({} if spec is None else spec)
    manifest_authority = {key: authority[key] for key in ("override_ids", "conditions")}
    manifest_authority["evaluated_at_revision"] = snapshot["revision"]
    files, manifest = build_override_projection(records, artifacts, override, include_references=True,
                                                citation_spec=citation_spec, authority=manifest_authority, use_registry=True,
                                                citation_policy="edition-bound-v1", citation_snapshot_revision=snapshot["revision"])
    return write_problem_export(store, records, files, manifest, destination)


def find_post_override(records):
    statement = find_current_statement(records)
    statement_digest = None if statement is None else compute_statement_digest(statement)
    return max((row for row in records.get("gate_override", {}).values()
                if row.get("authority") == "user" and row["gate"] == "post"
                and row.get("statement_digest") == statement_digest),
               key=lambda row: row["recorded_revision"], default=None)


def build_override_projection(records, artifacts, override, *, include_references=False, citation_spec=None,
                              authority=None, use_registry=False, citation_policy="legacy", citation_snapshot_revision=None):
    """Reproduce a stored format, or compose current citations from their registries."""
    from .problem_citation_editions import EDITION_CITATION_POLICY, require_citation_policy, citation_manifest_fields
    require_citation_policy(citation_policy)
    edition_bound = citation_policy == EDITION_CITATION_POLICY
    if (use_registry or edition_bound) and citation_spec is None:
        citation_spec = {"first": [], "versions": []}
    include_references = include_references or citation_spec is not None
    statement = find_current_statement(records)
    citation_metadata, projected = {}, None
    if citation_spec is not None:
        from .problem_evidence import POST_CITATION_LIMIT, project_override_citations
        projected = project_override_citations(records, artifacts, citation_spec, use_registry=use_registry, citation_policy=citation_policy)
        citation_metadata = {key: projected[key] for key in (
            "citation_counts", "uncited_relevant_works")}
        citation_metadata["citation_spec"] = citation_spec
    files = build_post_files(records, artifacts, include_references=include_references, citation_projection=projected)
    if projected is not None:
        omitted = projected["citations"][POST_CITATION_LIMIT:]
        files["citations.json"] = json.dumps(projected["citations"][:POST_CITATION_LIMIT], ensure_ascii=False, sort_keys=True, indent=2)
        if omitted:
            files["citations-omitted.json"] = json.dumps(omitted, ensure_ascii=False, sort_keys=True, indent=2)
    files = {name: (content + "\n").encode("utf-8") for name, content in files.items()}
    formal = statement["formal_statement"]
    manifest = dict(statement_id=statement["id"],
                    statement_digest=compute_statement_digest(statement), area=statement["area"],
                    formal_statement_language=None if formal is None else formal["language"],
                    files={name: hashlib.sha256(content).hexdigest() for name, content in sorted(files.items())},
                    decision_id=None, problem_evidence_digest=None, override_id=override["id"], gate="bypassed")
    if include_references:
        manifest["schema"] = _REFERENCE_EXPORT_SCHEMA
    if citation_spec is not None:
        manifest.update(citation_metadata, schema=_OVERRIDE_CITATIONS_EXPORT_SCHEMA)
    if authority is not None:
        manifest["authority"] = authority
    supplied = projected.get('supplied_texts', []) if projected is not None else describe_cited_supplied_texts(records)
    if supplied:
        manifest['supplied_texts'] = supplied
    if use_registry:
        manifest.update(schema=_REGISTRY_CITATIONS_EXPORT_SCHEMA,
                        missing_registry_citations=projected["missing_registry_citations"])
    if edition_bound:
        if authority is None:
            raise ResearchError("problem_citation_binding_ambiguous", "A v5 override requires its evaluated authority")
        manifest.update(citation_manifest_fields(projected, citation_snapshot_revision, override=True))
    files["problem-export.json"] = (json.dumps(manifest, ensure_ascii=False, sort_keys=True, indent=2) + "\n").encode()
    return files, manifest


def write_problem_export(store, records, files, manifest, destination):
    """Write or reuse the exact file set under the export's digest."""
    use_default_destination = destination is None
    if destination is None:
        from .output_views import PROBLEM_EXPORTS_FOLDER, find_workspace_root
        destination = find_workspace_root(store.root) / PROBLEM_EXPORTS_FOLDER / compute_export_digest(files)
    directory = Path(destination).absolute()
    result = dict(manifest, destination=str(directory))
    from .problem_export_history import archive_problem_exports, record_export_sources
    from .output_views import PROBLEM_EXPORT_HISTORY_FOLDER, _hold_lock, find_workspace_root, render_workspace_views
    artifacts = Evaluation.of(records, ArtifactStore(store.root))
    workspace_root = find_workspace_root(store.root)
    # The receipt and its file set share the renderer's ownership lock. A renderer
    # holding an older snapshot cannot retire a newly published export.
    with _hold_lock(store.root):
        current = store.snapshot()['records']
        archive_problem_exports(store.root, workspace_root, current, ArtifactStore(store.root))
        if 'authority' in manifest:
            from .problem_export_history import find_reusable_override_export
            reused = find_reusable_override_export(store.root, records, manifest)
            if reused is not None:
                files, manifest = reused
                if use_default_destination:
                    directory = workspace_root / PROBLEM_EXPORTS_FOLDER / compute_export_digest(files)
                result = dict(manifest, destination=str(directory))
        if use_default_destination:
            from .workspace import checked_parent
            relative = directory.relative_to(workspace_root).as_posix()
            with checked_parent(workspace_root, relative, create=True) as (parent, name):
                try:
                    os.mkdir(name, mode=0o700, dir_fd=parent)
                except FileExistsError:
                    existing = True
                else:
                    existing = False
        else:
            existing = directory.exists() or directory.is_symlink()
            if not existing:
                directory.mkdir(mode=0o700, parents=True)
        if existing:
            if not has_exported_files(directory, files):
                raise ResearchError("review_destination_exists",
                                    "The destination already holds files that differ from this export. Export into a new directory",
                                    {"destination": str(directory)})
            # Equal bytes may have been exported from a newer source snapshot.
            # Keep that export's binding instead of replacing it with this one.
        else:
            from .workspace import write_projection
            for name, content in files.items():
                if use_default_destination:
                    write_projection(workspace_root, relative + '/' + name, content)
                else:
                    write_projection(directory, name, content)
            if manifest.get('citation_spec') is not None:
                from .problem_evidence import compute_override_source_digest
                source_digest = compute_override_source_digest(records)
            else:
                source_digest = manifest.get('problem_evidence_digest') or compute_problem_evidence_digest(records, artifacts)
            record_export_sources(store.root, workspace_root, directory, files, source_digest)
    render_workspace_views(store.root, full=True)
    if not directory.exists():
        # A concurrent source mutation can retire this consistent snapshot while
        # its views render. Return the retained bytes at their actual location.
        for path in sorted((workspace_root / PROBLEM_EXPORT_HISTORY_FOLDER).rglob('problem-export.json')):
            if has_exported_files(path.parent, files):
                result['destination'] = str(path.parent)
                break
    return result


def prepare_posted(records, artifacts, value, recorded_revision=None, *, source_guards=None):
    artifacts = Evaluation.of(records, artifacts)
    require_problem(records)
    fields(value, ("problem_id", "export_directory"))
    text(value["problem_id"], "Posted problem ID")
    text(value["export_directory"], "Problem export directory")
    statement = find_current_statement(records)
    earlier = find_post(records, statement)
    if earlier is not None:
        raise ResearchError("problem_already_posted", "This exact statement already has a recorded post", {"post_id": earlier["id"]})
    from .gates import require_ready
    # Record the already sent, approved projection. Live source changes are
    # prospective findings, reported by the existing posted-terminal after_post
    # view; they cannot erase the external delivery from the local record.
    require_ready(assess_post(records, artifacts, source_guards=source_guards,
                              check_source_freshness=False), "post")
    directory = Path(value["export_directory"])
    if not directory.is_absolute():
        directory = artifacts.root / directory
    try:
        from .problem_export_history import read_problem_export
        exported = read_problem_export(directory, records)
        valid = False
        if exported is not None:
            stored_manifest, _ = exported
            from .problem_citation_editions import export_citation_options, resolve_export_citation_bindings
            options = export_citation_options(stored_manifest)
            if stored_manifest.get("schema") == _EDITION_CITATIONS_EXPORT_SCHEMA:
                resolve_export_citation_bindings(records, artifacts, stored_manifest)
            files, manifest = build_projection(records, artifacts, **options)
            valid = has_exported_files(directory, files)
    except OSError as error:
        raise ResearchError("problem_export_mismatch", "Read the complete approved problem projection", {"export_directory": str(directory)}) from error
    if not valid:
        raise ResearchError("problem_export_mismatch", "The exported files must equal the current reviewed records byte for byte", {"export_directory": str(directory)})
    export_digest = compute_export_digest(files)
    identifier = digest({"problem_id": value["problem_id"], "export_digest": export_digest})
    record = {"id": identifier, "problem_id": value["problem_id"], "statement_id": statement["id"],
              "statement_digest": manifest["statement_digest"], "problem_evidence_digest": manifest["problem_evidence_digest"],
              "export_digest": export_digest, "posted_at": datetime.now(timezone.utc).isoformat()}
    if type(recorded_revision) is not int or recorded_revision < 1:
        raise ResearchError('invalid_input', 'A new post needs its local recording revision')
    record['recorded_revision'] = recorded_revision
    if 'supplied_texts' in manifest:
        record['supplied_texts'] = manifest['supplied_texts']
    return [immutable_record(records, "problem_post", identifier, record)], record
