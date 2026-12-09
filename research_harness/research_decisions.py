"""One phase-specific scientific decision state for managed research boundaries.

Support, consequence, context isolation and publication authority are distinct.
The records bind actual independent outputs and exact evidence; no numerical
rating or a nonempty author justification establishes scientific approval.
"""

import copy
import json
from functools import partial

from .artifacts import ArtifactStore
from .claim_dependencies import verify_record_dependency
from .errors import ResearchError, describe_error_at
from .review_bodies import read_history
from .evidence import digest
from .graph import obligation
from .operations import fields, immutable_record, normalized_text, prepared_mutation, strings, text
from . import strategy
from . import problem_rubric
from .problem_rubric import PROBLEM_CHECKS
from .review_refusal import contract_check, evidence_arrays, record_refusal_on_error, validate_evidence_contract


CONTINUE_CHECKS_V1 = ("impact", "demand", "novelty_risk", "feasibility", "distinctness", "continuity", "grand_challenge")
CONTINUE_CHECKS = CONTINUE_CHECKS_V1 + ("q1_venue",)
STOP_CHECKS = ("stop", "demand")
ALL_CHECKS = CONTINUE_CHECKS + ("stop",)
BOUNDARIES = ("target", "cycle", "write", "publication", "round")
ARTIFACT_DISPOSITIONS = ("none", "result_report", "prepare_manuscript", "deliver_under_instruction")
_SUPERSEDED_RESULT_NOTE = ('The result names a superseded series. A new result must belong to the current '
                           'assignment of its slot. The details name the superseded assignment and the '
                           'current assignment.')
_PARTS_RESULT_PENDING_NOTE = ('A result must bind the authenticated complete final of the current parts v2 series. '
                              'Intermediate or incomplete work records no result.')
_CURRENT_RESULTS_NOTE = 'Select only the recorded finals of the current result slots. Older finals stay as history.'
_LIMITS = ("These are mechanical evidence, attribution and transition checks. Scientific truth, importance, "
           "semantic materiality and the meaning of a user instruction require substantive review. "
           "No ordinal score establishes sufficient contribution or native mathematical proof acceptance.")


def _scientific_evidence_arrays(output, *, with_paths=False):
    from .problem_first_question import first_question_evidence_arrays
    rows = evidence_arrays(output, with_paths=True) + first_question_evidence_arrays(output)
    return rows if with_paths else [values for _, values in rows]


def _obligations(values):
    return sorted({digest(value): value for value in values}.values(), key=lambda value: (value["code"], digest(value)))


def _state(required, obligations, decision=None, *, legacy_status=None):
    obligations = _obligations(obligations)
    content = {"required": required, "ready": not obligations, "obligations": obligations, "decision": decision,
               "legacy_status": legacy_status, "mechanical_only": True, "scientific_truth_certified": False,
               "limits": _LIMITS}
    return dict(content, digest=digest(content))


def _response(payload):
    return {key: value for key, value in payload.items() if key not in ("id", "dossier_id", "assignment_id")}


def bind_effective_result(effective):
    """Keep scientific identity and its observation provenance in one record sidecar."""
    return {key: effective.get(key) for key in (
        'kind', 'effective_output_digest', 'composition_version', 'composition_root',
        'selected_observations_root', 'completion_root', 'terminal_attempt_id', 'terminal_raw_output_digest')}


def read_effective_result(state):
    """Read the named scientific interface; legacy states remain identity cases."""
    effective = state.get('effective')
    if effective is not None:
        return effective.get('effective_output'), effective.get('effective_output_digest')
    return state.get('output'), state.get('output_digest')


def _validate_checks(records, artifacts, values, expected, *, evidence_validator=validate_evidence_contract, review_binding=False,
                     path='/value/assurances'):
    with describe_error_at(path):
        checks = strategy.items(values, "Independent decision assurances")
    seen = set()
    for index, check in enumerate(checks):
        item_path = path + '/' + str(index)
        fields(check, ("kind", "status", "reason", "evidence"), code="invalid_value_review", path=item_path)
        problem = set(expected) == set(PROBLEM_CHECKS)
        with describe_error_at(item_path + '/kind'):
            strategy.choice(check["kind"], PROBLEM_CHECKS if problem else ALL_CHECKS, "Independent assurance", "invalid_value_review")
        with describe_error_at(item_path + '/status'):
            strategy.choice(check["status"], ("passed", "failed", "not_assessed") if problem else ("passed", "failed", "unresolved"), "Assurance status", "invalid_value_review")
        with describe_error_at(item_path + '/reason'):
            text(check["reason"], "Independent assurance reasoning")
        with describe_error_at(item_path + '/evidence'):
            evidence_validator(records, artifacts, check["evidence"], review_binding=review_binding)
        if check["kind"] in seen:
            raise ResearchError("invalid_value_review", "Assess each independent assurance once", {"path": item_path + '/kind'})
        seen.add(check["kind"])
    if seen != set(expected):
        raise ResearchError("invalid_value_review", "Address all phase-required independent assurances",
                            {"required": list(expected), "path": path})


def _validate_slate_potential(value, packet):
    """A problem slate review assesses no statement and grades the potential of exactly the packet's candidates."""
    if set(value["bar_ids"]) != set(packet["bar_ids"]):
        raise ResearchError("invalid_value_review", "Assess both bars of the slate packet",
                            {"bar_ids": packet["bar_ids"], "path": '/value/bar_ids'})
    for index, check in enumerate(value["assurances"]):
        if check["status"] != "not_assessed":
            raise ResearchError("invalid_value_review", "This role grades candidate potential; leave every realized-problem assurance not_assessed.",
                                {"path": '/value/assurances/' + str(index) + '/status'})
    candidate_ids = sorted(candidate["id"] for candidate in packet["candidates"])
    potential = value["rubric_potential"]
    if not isinstance(potential, dict) or sorted(potential) != candidate_ids:
        raise ResearchError("invalid_value_review", "Grade the potential of exactly the packet's candidates",
                            {"candidate_ids": candidate_ids, "path": '/value/rubric_potential'})
    for candidate_id, grades in sorted(potential.items()):
        path = '/value/rubric_potential/' + candidate_id.replace('~', '~0').replace('/', '~1')
        fields(grades, ("significance", "priority"), code="invalid_value_review", path=path)
        try:
            problem_rubric.validate_grades(grades, potential=True)
        except ResearchError as error:
            raise ResearchError("invalid_value_review", error.message, {"candidate_id": candidate_id, "path": path}) from error


def list_required_value_objection_ids(stage, dossier_payload, *, problem=False, historical=(), delivered=()):
    """List prior objection IDs owed by this role, in dossier and delivery order."""
    material = dossier_payload.get('material_change') if not problem else None
    prior = material['prior_objections'] if material is not None and stage != 'bar' else ()
    inherited = [row['id'] for review in historical for row in review['payload']['objections']]
    return [row['id'] for row in prior] + inherited + [row['id'] for row in delivered]


def _validate_first_question_value_shape(value):
    fields(value, ('status', 'consequence', 'bar_ids', 'objective_adequacy', 'method_adequacy', 'reason', 'evidence',
                   'work_items', 'assurances', 'objection_findings', 'rubric_potential', 'first_question'),
           code='invalid_value_review', path='/value')


def _validate_value(records, artifacts, value, stage, dossier, historical=(), *, expected_checks=ALL_CHECKS, problem=None,
                    problem_objections=(), problem_rubric_required=True, slate_packet=None,
                    evidence_validator=validate_evidence_contract, require_two_bars=True, allow_previous_rubric=False,
                    rubric_path=None):
    rubric_required = problem is not None and stage == "result" and problem_rubric_required
    potential_required = problem is not None and stage == "slate"
    if potential_required and 'first_question_contract' in (slate_packet or {}):
        _validate_first_question_value_shape(value)
    else:
        fields(value, ("status", "consequence", "bar_ids", "objective_adequacy", "method_adequacy", "reason", "evidence",
                       "work_items", "assurances", "objection_findings") +
               (("rubric", "rubric_evidence") if rubric_required else ()) +
               (("rubric_potential",) if potential_required else ()), code="invalid_value_review", path='/value')
    if rubric_required:
        with describe_error_at('/value/rubric'):
            problem_rubric.validate_grades(value["rubric"], allow_previous=allow_previous_rubric, path=rubric_path)
        items = tuple(value["rubric"]["admission"]) + problem_rubric.NON_ADMISSION_ITEMS
        fields(value["rubric_evidence"], items, code="invalid_value_review", path='/value/rubric_evidence')
        for item in items:
            with describe_error_at('/value/rubric_evidence/' + item):
                text(value["rubric_evidence"][item], "Rubric item evidence", code="invalid_value_review")
    with describe_error_at('/value/status'):
        strategy.choice(value["status"], ("sufficient", "insufficient", "unresolved"), "Scientific consequence", "invalid_value_review")
    for key in ("consequence", "reason"):
        with describe_error_at('/value/' + key):
            text(value[key], "Independent " + key)
    for key in ("objective_adequacy", "method_adequacy"):
        with describe_error_at('/value/' + key):
            strategy.choice(value[key], ("adequate", "inadequate", "unresolved", "not_assessed"), key, "invalid_value_review")
    with describe_error_at('/value/bar_ids'):
        strings(value["bar_ids"], "Independently recorded bar reviews")
    with describe_error_at('/value/evidence'):
        evidence_validator(records, artifacts, value["evidence"], review_binding=problem is not None)
    if stage == "bar":
        for key in ('bar_ids', 'objective_adequacy', 'method_adequacy'):
            if value[key] != ([] if key == 'bar_ids' else 'not_assessed'):
                raise ResearchError("invalid_value_review", "The initial bar cannot assess the withheld author proposal",
                                    {"path": '/value/' + key})
        expected = ()
    else:
        expected = expected_checks
        if require_two_bars and len(value["bar_ids"]) < 2:
            raise ResearchError("review_bar_pending", "Assess the recorded independent bars before accepting the slate or result",
                                {"path": '/value/bar_ids', "items": len(value["bar_ids"]), "minimum_items": 2})
    _validate_checks(records, artifacts, value["assurances"], expected, evidence_validator=evidence_validator,
                     review_binding=problem is not None)
    if potential_required:
        _validate_slate_potential(value, slate_packet)
    work_ids = set()
    with describe_error_at('/value/work_items'):
        findings = strategy.items(value["work_items"], "Independent work-item classifications")
    for index, finding in enumerate(findings):
        item_path = '/value/work_items/' + str(index)
        with describe_error_at(item_path):
            fields(finding, ("id", "classification", "status", "reason", "evidence"), code="invalid_value_review", path=item_path)
            with describe_error_at(item_path + '/id'):
                text(finding["id"], "Independent work-item ID", code="invalid_value_review")
            with describe_error_at(item_path + '/classification'):
                strategy.choice(finding["classification"], strategy.CLASSIFICATIONS, "Independent obligation class", "invalid_value_review")
            with describe_error_at(item_path + '/status'):
                strategy.choice(finding["status"], ("accepted", "rejected", "unresolved"), "Work finding", "invalid_value_review")
            with describe_error_at(item_path + '/reason'):
                text(finding["reason"], "Work-item reasoning")
            with describe_error_at(item_path + '/evidence'):
                evidence_validator(records, artifacts, finding["evidence"], review_binding=problem is not None)
            if finding["id"] in work_ids:
                raise ResearchError("invalid_value_review", "Assess each work item once", {"path": item_path + "/id"})
            work_ids.add(finding["id"])
    expected_work_ids = set() if stage == "bar" or problem is not None else set(dossier["payload"]["work_items"])
    if work_ids != expected_work_ids:
        # A final turn of a session can show the set only by its size: the refusal names what the answer left out.
        raise ResearchError("review_work_items_incomplete", "Independently assess every dossier work item",
                            {"path": "/value/work_items", "missing_ids": sorted(expected_work_ids - work_ids)})
    prior_ids = set()
    with describe_error_at('/value/objection_findings'):
        findings = strategy.items(value["objection_findings"], "Independent prior-objection findings")
    for index, finding in enumerate(findings):
        item_path = '/value/objection_findings/' + str(index)
        with describe_error_at(item_path):
            fields(finding, ("id", "status", "reason", "evidence"), code="invalid_value_review", path=item_path)
            with describe_error_at(item_path + '/id'):
                text(finding["id"], "Prior objection ID")
            with describe_error_at(item_path + '/status'):
                strategy.choice(finding["status"], ("resolved", "continuing", "contested"), "Prior objection status", "invalid_value_review")
            with describe_error_at(item_path + '/reason'):
                text(finding["reason"], "Prior objection reasoning")
            with describe_error_at(item_path + '/evidence'):
                evidence_validator(records, artifacts, finding["evidence"], review_binding=problem is not None)
            if finding["id"] in prior_ids:
                raise ResearchError("invalid_value_review", "Assess each prior objection once", {"path": item_path + "/id"})
            prior_ids.add(finding["id"])
    expected_ids = set(list_required_value_objection_ids(stage, dossier["payload"] if problem is None else {},
        problem=problem is not None, historical=historical, delivered=problem_objections))
    if prior_ids != expected_ids:
        raise ResearchError("review_objection_history_incomplete", "Assess each recorded predecessor objection",
                            {"path": "/value/objection_findings", "missing_ids": sorted(expected_ids - prior_ids)})


def _validate_review_bar_records(records, artifacts, output, dossier, problem):
    """Current stored bar identities and their current qualification are state checks."""
    if output["stage"] == "bar":
        return
    if len(output["value"]["bar_ids"]) < 2:
        raise ResearchError("review_bar_pending", "Assess the recorded independent bars before accepting the slate or result")
    for identifier in output["value"]["bar_ids"]:
        bar = strategy.get_record(records, "value_review", identifier)
        if problem is not None:
            from .review_protocol import validate_problem_bars
            if bar.get("subject", {}).get("kind") != "problem" or bar["payload"]["stage"] != "bar":
                raise ResearchError("review_bar_mismatch", "Use independent bars for this problem field")
            validate_problem_bars(records, artifacts, [bar])
        else:
            bar_dossier = strategy.get_record(records, "strategy_dossier", bar["dossier_id"])
            if bar["payload"]["stage"] != "bar" or bar_dossier["payload"]["intent_id"] != dossier["payload"]["intent_id"]:
                raise ResearchError("review_bar_mismatch", "Use bar findings for the current actual intent")


def _visual_supplied_context(records, artifacts, packets):
    """Credit exact delivered bytes and scoped mappings on the native visual route."""
    from .direction_sources import has_attachment
    from .evaluation import Evaluation
    from .review_supplied_evidence import list_delivered_objections, list_delivered_parts, register_supplied_artifact
    from .review_objection_evidence import resolved_objection_entries
    evaluation = Evaluation.of(records, artifacts)
    references, mappings = {}, []
    for packet in packets:
        for entry in packet.get('evidence', []):
            reference = entry['artifact']
            if has_attachment(evaluation, packet, reference):
                register_supplied_artifact(references, reference)
        delivered = (packet.get('prior_context', []) + packet.get('version_source_mappings', [])
                     + packet.get('supplied_source_mappings', []))
        delivered += [mapping for objection in list_delivered_objections(packet)
                      for mapping in resolved_objection_entries(packet, objection, 'version_source_mappings')]
        delivered += list_delivered_parts(packet)
        for mapping in delivered:
            if ('origin' in mapping and 'excerpt' in mapping and mapping not in mappings
                    and has_attachment(evaluation, packet, mapping['excerpt'])):
                mappings.append(mapping)
    return references, mappings


def collect_delivery_packets(records, artifacts, assignment, packets, series):
    """The packets whose content a review may cite: its own, and for a part series those of earlier series of its slot."""
    from . import review_problem_parts
    return packets + (review_problem_parts.collect_earlier_series_packets(records, artifacts, assignment) if series else [])


def read_review_citation_delivery(records, artifacts, assignment, *, attempt=None):
    """Read authenticated citation history independently of current scientific readiness."""
    from .review_delivered_evidence import read_chain_delivery
    return read_chain_delivery(records, artifacts, assignment, attempt=attempt)


def find_review_undelivered_references(records, artifacts, evidence, delivery, *, require_complete_artifacts=False):
    """Keep ordinary raw descriptors scoped to delivered passages, while checking source locators against actual input."""
    from .review_supplied_evidence import undelivered_references
    missing = []
    for reference in evidence:
        if reference.get('kind') == 'source' and delivery.get('segments'):
            from .review_parts import has_series_reference
            if has_series_reference(artifacts, delivery['actual_packets'], reference):
                continue
        from .review_parts_v3 import is_span_reference
        packets = delivery['packets'] if require_complete_artifacts or reference.get('kind') == 'source' or is_span_reference(reference) else ()
        missing.extend(undelivered_references(records, artifacts, [reference], delivery['carried_records'],
            delivery['artifacts'], delivery['source_mappings'], frozen=True, packets=packets))
    return missing


def validate_review_contract(records, artifacts, assignment, output, *, attempt=None, composed=False, expanded=False):
    """Check the frozen scientific contract and the exact attempt's permitted delivery."""
    from .review_handles import expand_handles, is_material_output, validate_material
    packet = read_assignment_packet(records, artifacts, assignment['id'])
    if not expanded:
        output = expand_handles(packet, output, artifacts=artifacts, assignment=assignment)
    if is_material_output(packet, output):
        validate_material(packet, output, artifacts=artifacts, assignment=assignment)
        return
    from . import review_session_dispatch as review_session_v4
    if (assignment.get('prompt', {}).get('parameters', {}).get('source_rules') == 'exactory-independent-review-sources-v5'
            and isinstance(output, dict) and output.get('stage') in ('bar', 'result') and 'session_combine' not in packet):
        from .review_session_v5_runtime import require_final_evidence
        require_final_evidence(records, artifacts, assignment)
    if not composed and (packet.get('session_combine') or packet.get('session_final', {}).get('page_plan_digest')):
        review_session_v4.validate_final_turn_output(records, artifacts, assignment, packet, output, expanded=True,
                                                     attempt=attempt)
        return
    if review_session_v4.find_session_kind(packet) == 'request':
        review_session_v4.validate_request_output(artifacts, assignment, packet, output)
        return
    from . import bar_sources, review_context_repair, review_excerpts, review_supplied_evidence
    from .review_protocol import has_problem_result_rubric, is_previous_prompt
    from . import review_problem_parts
    from . import review_parts
    parts_packet = read_assignment_packet(records, artifacts, assignment['id']) if review_parts.KEY in assignment else {}
    parts_kind = review_parts.find_kind(parts_packet)
    readiness_parts = (parts_kind is not None
                       and parts_packet[review_parts.KEY]['adapter'] == 'study_readiness')
    if parts_kind is not None and not (parts_packet[review_parts.KEY].get('page_plan_digest')
                                       and output.get('stage') == assignment['role']):
        with contract_check('review.shape'):
            review_parts.validate_turn_output(records, artifacts, assignment, parts_packet, output, attempt=attempt)
        if parts_kind != 'final' or output.get('kind') == 'requests':
            return
    staged_binding = assignment.get('staged_review')
    if staged_binding is not None and staged_binding.get('kind') == 'task':
        from .review_staged import validate_task_output
        epoch = records['review_epoch'][staged_binding['epoch_id']]
        with contract_check('review.staged_task'):
            validate_task_output(assignment['staged_task'], output, manifest=epoch['manifest'])
        return
    if 'evidence_parts' in assignment.get('prompt', {}).get('parameters', {}):
        frozen = read_assignment_packet(records, artifacts, assignment['id'])
        if review_problem_parts.find_stage(frozen) == 'part':
            with contract_check("review.shape"):
                review_problem_parts.validate_part_output(frozen, output)
            return
    with contract_check("review.shape"):
        fields(output, ("stage", "support", "value", "objections", "limitations"),
               ("source_requests", "settled_requests", "reassessment", "excerpts"), code="invalid_value_review", path='')
        with describe_error_at('/stage'):
            strategy.choice(output["stage"], ("bar", "slate", "result"), "Review phase", "invalid_value_review")
    frozen = read_assignment_packet(records, artifacts, assignment['id'])
    series = review_problem_parts.find_stage(frozen) is not None or parts_kind is not None
    packets, graph = _read_contract_packets(records, artifacts, assignment, frozen, series=series, parts_kind=parts_kind)
    # Frozen frame fields supply the ordinary scientific contract of a staged review; actual task inputs remain the
    # sole evidence-delivery authority.
    packet = frozen if staged_binding is not None else packets[0]
    if "excerpts" in output:
        with contract_check("review.shape"), describe_error_at('/excerpts'):
            if review_excerpts.KEY not in frozen:
                raise ResearchError("invalid_value_review", "Only a turn under the excerpt rules returns excerpts")
            review_excerpts.validate_excerpts(output["excerpts"], "invalid_value_review")
    contract_evidence = partial(validate_evidence_contract, packets=packets)
    with contract_check("review.source_requests"), describe_error_at('/source_requests'):
        pending = bar_sources.pending(packet, output,
            manifest=graph.get('epoch', {}).get('manifest') if staged_binding is not None else None)
        if packet.get('source_rules') == bar_sources.PROTOCOL_V3:
            bar_sources.validate_requested_artifacts(artifacts, packet, output)
    if pending and "source_inventory" in packet:
        inventory = packet["source_inventory"]
        rows = bar_sources.validate_inventory(artifacts, inventory)
        paths = {item['id']: '/source_requests/' + str(index) + '/page'
                 for index, item in enumerate(output.get('source_requests', []))}
        with contract_check("review.source_requests"):
            for request in pending:
                if request["kind"] in ("inventory_page", "inventory_query"):
                    with describe_error_at(paths.get(request['id'], '/source_requests'), request_id=request['id']):
                        bar_sources._page(rows, inventory["digest"], request["page"], request.get("query"),
                                          page_size=inventory["page_size"])
    # Valid pending requests are retained turns, not intrinsically unrecordable final assessments.
    if pending or output.get('settled_requests'):
        return
    bar_sources.validate_settlement_limitations(packet, output)
    problem = assignment.get("subject", {}).get("kind") == "problem"
    stage = output["stage"]
    dossier_payload = next((item["dossier"] for item in packets if "dossier" in item), {})
    frozen_dossier = {"payload": dict(dossier_payload, work_items=dossier_payload.get("work_items", []),
                                     material_change=dossier_payload.get("material_change"))}
    phase_packets = [item for item in packets if item.get("role") == assignment["role"]]
    if staged_binding is not None:
        phase_packets.append(frozen)
    delivered_objections = list(packet.get("material_objections", []))
    for item in phase_packets:
        delivered_objections.extend(review_supplied_evidence.list_historical_review_objections(item))
    expected_checks = (PROBLEM_CHECKS if problem else
                       CONTINUE_CHECKS_V1 + ("stop",) if is_previous_prompt(assignment) else ALL_CHECKS)
    delivered_bars = {bar["id"] for item in packets for bar in item.get("bars", [])}
    with contract_check("review.value"), describe_error_at('/value'):
        _validate_value(records, artifacts, output["value"], stage, frozen_dossier,
                        expected_checks=expected_checks, problem={} if problem else None,
                        problem_rubric_required=(has_problem_result_rubric(assignment) if problem else not is_previous_prompt(assignment)),
                        problem_objections=delivered_objections, slate_packet=packet,
                        evidence_validator=contract_evidence, require_two_bars=len(delivered_bars) >= 2,
                        allow_previous_rubric=bool(problem and is_previous_prompt(assignment)))
        if stage != "bar":
            undelivered = find_undelivered_bar_ids(records, artifacts, assignment["id"], output["value"]["bar_ids"], packets=packets)
            if undelivered:
                raise ResearchError("review_bar_mismatch", "Assess only bars delivered to this reviewer",
                                    {"bar_ids": undelivered, "path": '/value/bar_ids'})
        with describe_error_at('/limitations'):
            strings(output["limitations"], "Independent assessment limitations", nonempty=True)
    with contract_check("review.objections"), describe_error_at('/objections'):
        candidate_ids = ({candidate["id"] for candidate in packet["candidates"]} if problem and stage == "slate" else None)
        seen = set()
        for index, objection in enumerate(strategy.items(output["objections"], "Material objections")):
            path = '/objections/' + str(index)
            fields(objection, ("id", "claim", "reason", "evidence", "resolution_condition") +
                   (("candidate_ids",) if candidate_ids is not None else ()), code="invalid_value_review", path=path)
            for key in ("id", "claim", "reason", "resolution_condition"):
                with describe_error_at(path + '/' + key):
                    text(objection[key], "Material objection " + key)
            with describe_error_at(path + '/evidence'):
                contract_evidence(records, artifacts, objection["evidence"], review_binding=problem)
            if candidate_ids is not None:
                with describe_error_at(path + '/candidate_ids'):
                    strings(objection["candidate_ids"], "Candidates of a slate objection", code="invalid_value_review")
                if not set(objection["candidate_ids"]) <= candidate_ids:
                    raise ResearchError("invalid_value_review", "Name only candidates of the slate packet",
                                        {"objection_id": objection["id"], "candidate_ids": sorted(candidate_ids),
                                         "path": path + '/candidate_ids'})
            if ('first_question_contract' in assignment.get('prompt', {}).get('parameters', {})
                    and objection['id'].startswith('first_question:')):
                from .problem_first_question import RESPONSE_MESSAGE
                raise ResearchError('invalid_value_review', RESPONSE_MESSAGE,
                    dict(rule='reserved_first_question_namespace', path=path + '/id'))
            if objection["id"] in seen:
                raise ResearchError("invalid_value_review", "Material objection identities must be unique", {"path": path + '/id'})
            seen.add(objection["id"])
        if problem:
            # A stated id that names another claim than the delivered objection it restates is an output failure, so its
            # refusal is recorded and the assignment can run again. Recording names a qualified identity after the
            # review id; this check uses the assignment id, so an identity already taken under the review id is found
            # only at recording.
            _assign_objection_identities(records, artifacts, dict(output, assignment_id=assignment["id"], id=assignment["id"]), True)
    if packet.get('source_completion'):
        from .review_bar_delivery_v1 import reassess_bar_objections
        reassess_bar_objections(packet['source_completion']['material_objections'], output,
            validate_evidence=lambda references: contract_evidence(records, artifacts, references))
    if packet.get('interim_objections'):
        from .review_result_objections_v1 import validate_final_findings
        validate_final_findings(packet['interim_objections'], output)
    if problem and stage == 'slate' and 'first_question_contract' in packet:
        from .problem_first_question import validate_first_question_answer, delivered_source_units
        scientific = dict(packet, _first_question_delivery=packets,
                          _first_question_units=delivered_source_units(records, artifacts, assignment, frozen))
        with contract_check('review.value'):
            validate_first_question_answer(records, artifacts, scientific, output, assignment)
    repair_packet = review_context_repair.frozen_reassessment_packet(records, artifacts, assignment)
    with contract_check("review.reassessment"), describe_error_at('/reassessment'):
        review_context_repair.validate_reassessment(records, artifacts, assignment, output, reading_checks=False, packet=repair_packet,
                                                    evidence_validator=contract_evidence)
    support = output['support'] if stage == 'result' else None
    support_rows = [('/support/checks/' + str(index) + '/evidence', check['evidence'])
                    for index, check in enumerate(support['checks'])
                    if isinstance(check, dict) and isinstance(check.get('evidence'), list)
                    ] if isinstance(support, dict) and isinstance(support.get('checks'), list) else []
    delivery = _validate_cited_evidence(records, artifacts, assignment, frozen, packets,
        list(_scientific_evidence_arrays(output, with_paths=True)), support_rows,
        readiness_parts=readiness_parts, series=series, attempt=attempt)
    with contract_check("review.support"), describe_error_at('/support'):
        if problem and output["support"] is not None:
            raise ResearchError("invalid_value_review", "A problem review supplies problem assurances, not native proof acceptance")
        if not problem and stage != "result" and output["support"] is not None:
            raise ResearchError("invalid_value_review", "The bar and proposed slate cannot fabricate a completed result review")
        if not problem and stage == "result" and not isinstance(output["support"], dict):
            raise ResearchError("value_review_support_missing", "A result assessment contains the existing native support checks first")
        if readiness_parts:
            from .review_parts_study import validate_study_references
            checks = strategy.items(output['support'].get('checks'), 'Readiness checks', nonempty=True)
            for index, check in enumerate(checks):
                path = '/support/checks/' + str(index)
                fields(check, ('kind', 'status', 'reason', 'evidence'), code='invalid_value_review', path=path)
                with describe_error_at(path + '/evidence'):
                    validate_study_references(records, artifacts, check['evidence'], delivery)


def _read_contract_packets(records, artifacts, assignment, frozen, *, series, parts_kind):
    """The packets whose content an answer of the assignment can cite, and the selected task graph of a staged review
    (None for any other review)."""
    from . import review_parts, review_problem_parts, review_supplied_evidence
    route = records['review_route'][assignment['route_id']]
    graph = None
    if assignment.get('staged_review') is not None:
        from .direction_reviews import collect_selected_task_graph
        graph = collect_selected_task_graph(records, artifacts, assignment['id'])
        if not graph['completion']['complete']:
            raise ResearchError('review_task_pending', 'Complete every required staged assessment before recording its scientific result.',
                                {'issues': graph['completion']['issues']})
        packets = [packet for _, packet in graph['packets']]
        if graph.get('frame_packet') is not None:
            packets.append(graph['frame_packet'])
    elif series:
        packets = (review_parts.collect_contract_packets(records, artifacts, assignment) if parts_kind is not None
                   else review_problem_parts.collect_contract_packets(records, artifacts, assignment))
        if not packets:
            raise ResearchError('review_invocation_unverified', 'A series review requires its authenticated actual input')
    elif route['adapter'] == 'codex_cli_visual_v1':
        from . import review_transport
        from .review_input_projection import packets_from_visual_request
        request = review_transport.request_body(route, assignment['prompt']['text'], frozen, read_history(artifacts, assignment))
        # Attempt authentication independently requires these exact request bytes.
        # Avoid assignment_state here: its refusal classifier invokes this validator.
        packets = list(reversed(packets_from_visual_request(request)))
    else:
        packets = review_supplied_evidence.lineage_packets(records, artifacts, [assignment["id"]])
    if assignment.get('session_chain'):
        logical = json.loads(artifacts.read(assignment['session_chain']['logical']))
        logical['evidence'] = []
        from .review_session_dispatch import implementation_for_assignment
        implementation = implementation_for_assignment(assignment)
        if implementation.PROTOCOL == 'exactory-independent-review-sources-v5':
            _, _, session_state = implementation.read_bound_session(artifacts, assignment)
            logical['interim_objections'] = session_state['interim_objections']
            logical['material_objections'] = logical.get('material_objections', []) + session_state['interim_objections']
        packets = [logical] + packets
    return packets, graph


def _validate_cited_evidence(records, artifacts, assignment, frozen, packets, evidence_rows, support_rows, *,
                             readiness_parts, series, attempt):
    """Check the citations of an answer against the records: each cited item reached this review, and each source
    link cites a full text. evidence_rows and support_rows hold (path, evidence) for the evidence arrays of the
    scientific fields and of the support checks. Return the delivery that the check read, or None."""
    from . import bar_sources, review_session_dispatch as review_session_v4
    from .review_refusal import validate_source_link_rows
    staged = assignment.get('staged_review') is not None
    visual = records['review_route'][assignment['route_id']]['adapter'] == 'codex_cli_visual_v1'
    problem = assignment.get("subject", {}).get("kind") == "problem"
    source_only = not (problem or readiness_parts) and frozen.get('source_rules') == bar_sources.PROTOCOL_V3
    cited = list(evidence_rows)
    if source_only:
        cited = [(path, [reference for reference in evidence if reference.get('kind') == 'source'])
                 for path, evidence in cited]
    if source_only or assignment.get('session_chain'):
        for path, evidence in support_rows:
            positions = [position for position, reference in enumerate(evidence)
                         if isinstance(reference, dict) and reference.get('kind') == 'source']
            sources = [evidence[position] for position in positions]
            if sources:
                with describe_error_at(path):
                    validate_evidence_contract(records, artifacts, sources, packets=packets, positions=positions,
                                               forms_notice=False)
                cited.append((path, sources))
    delivery = None
    if assignment.get('session_chain') or problem or readiness_parts or source_only and any(evidence for _, evidence in cited):
        from .review_delivered_evidence import project_delivery_view
        if staged:
            delivery = project_delivery_view(records, artifacts, packets)
        else:
            delivery = read_review_citation_delivery(records, artifacts, assignment, attempt=attempt)
        for path, evidence in cited:
            missing = find_review_undelivered_references(records, artifacts, evidence, delivery,
                require_complete_artifacts=bool(visual or series or staged))
            if missing:
                details = missing[0]
                description = (details["record_kind"] + " " + details["id"] + " at the cited digest"
                               if "record_kind" in details else "artifact " + details["sha256"]
                               + (" within the cited locator" if "locator" in details else ""))
                hint = (review_session_v4.describe_partial_abstract_citation(
                            delivery, details, review_session_v4.find_session_form(packets[0]))
                        if assignment.get('session_chain') else '')
                with contract_check("review.evidence_delivery"), describe_error_at(path):
                    raise ResearchError("review_evidence_undelivered",
                        "Cite only content that this review received: no packet of the review delivered " + description + hint,
                        details)
    validate_source_link_rows(records, evidence_rows, packets)
    return delivery


def validate_page_citations(records, artifacts, assignment, output, *, attempt):
    """Run on the evidence fields of a page answer the checks of its citations that the composed answer runs with the
    records, so that a page that cites an item this review did not receive, or a source link without a full text,
    is refused at its own place. output is the expanded page answer of an accepted page check. The checks that need
    the answers of several pages stay with the composed answer. A verification and an adjudicator page run the checks
    of their own composed check."""
    from . import review_parts, review_problem_parts
    from .review_composition import list_page_evidence
    # The delivery is read from the exact attempt. Without one it would be selected through assignment_state, whose
    # refusal classifier runs this check with the attempt.
    if attempt is None or assignment['role'] not in ('bar', 'slate', 'result', 'verification', 'adjudicator'):
        return
    try:
        if assignment['role'] == 'verification':
            from .review_parts_study import validate_verification_page
            return validate_verification_page(records, artifacts, assignment, output, attempt=attempt)
        if assignment['role'] == 'adjudicator':
            from .review_protocol import validate_adjudication_page
            return validate_adjudication_page(records, artifacts, assignment, output, attempt=attempt)
        frozen = read_assignment_packet(records, artifacts, assignment['id'])
        parts_kind = review_parts.find_kind(frozen) if review_parts.KEY in assignment else None
        readiness_parts = parts_kind is not None and frozen[review_parts.KEY]['adapter'] == 'study_readiness'
        series = review_problem_parts.find_stage(frozen) is not None or parts_kind is not None
        packets, _ = _read_contract_packets(records, artifacts, assignment, frozen, series=series, parts_kind=parts_kind)
        if assignment['role'] == 'slate':
            from .review_protocol import read_slate_scientific_packet
            from .problem_first_question import validate_first_question_entry, delivered_source_units
            from . import review_session_v4
            # A page is not a completed parts review yet, so use the existing logical binding.
            logical = (json.loads(artifacts.read(assignment['session_chain']['logical'])) if assignment.get('session_chain') else
                       review_parts.read_logical_packet(artifacts, frozen[review_parts.KEY]) if parts_kind is not None else frozen)
            if 'first_question_contract' in logical:
                for row in output['targets']:
                    for pointer, member in row.get('fields', {}).items():
                        prefix = '/value/first_question/'
                        if pointer.startswith(prefix):
                            candidate_id = pointer[len(prefix):].replace('~1', '/').replace('~0', '~')
                            with contract_check('review.value'):
                                validate_first_question_entry(records, artifacts, dict(logical, _first_question_delivery=packets,
                                    _first_question_units=delivered_source_units(records, artifacts, assignment, frozen)),
                                                              member, candidate_id)
        rows = list_page_evidence(output)
        from .problem_first_question import first_question_evidence_arrays
        for target in output['targets']:
            for pointer, member in target.get('fields', {}).items():
                if pointer.startswith('/value/first_question/'):
                    candidate_id = pointer[len('/value/first_question/'):].replace('~1', '/').replace('~0', '~')
                    rows.extend((pointer, path, refs) for path, refs in first_question_evidence_arrays(
                        dict(value=dict(first_question={candidate_id: member}))))
        for pointer, path, evidence in rows:
            if pointer.startswith('/support/'):
                continue
            with describe_error_at(path):
                validate_evidence_contract(records, artifacts, evidence, required=False, packets=packets)
        support_rows = [(path, evidence) for pointer, path, evidence in rows if pointer.startswith('/support/')]
        delivery = _validate_cited_evidence(records, artifacts, assignment, frozen, packets,
            [(path, evidence) for pointer, path, evidence in rows if not pointer.startswith('/support/')], support_rows,
            readiness_parts=readiness_parts, series=series, attempt=attempt)
        if readiness_parts:
            from .review_parts_study import validate_study_references
            with contract_check('review.support'):
                for path, evidence in support_rows:
                    with describe_error_at(path):
                        validate_study_references(records, artifacts, evidence, delivery)
    except ResearchError as error:
        # A failure of a read of the records is no finding about the page, also inside the shape check of a series.
        if not hasattr(error, 'contract_check'):
            error.contract_external = True
        raise


@record_refusal_on_error
def record_value_review(store, payload, *, expected_revision, request_id):
    artifact_store = store.build_artifact_store()

    def prepare(records, value):
        from .evaluation import Evaluation
        artifacts = Evaluation.of(records, artifact_store)
        from . import review_problem_parts
        if isinstance(value, dict) and 'assignment_id' in value:
            text(value['assignment_id'], 'Value review assignment ID', code='invalid_value_review')
        saved = records.get('review_assignment', {}).get(value.get('assignment_id')) if isinstance(value, dict) else None
        if saved is not None and 'evidence_parts' in saved['prompt'].get('parameters', {}):
            packet = read_assignment_packet(records, artifacts, saved['id'])
            if review_problem_parts.find_stage(packet) == 'part':
                raise ResearchError('problem_evidence_part_pending', 'Continue the evidence part before recording a result review',
                                    {'assignment_id': saved['id'], 'turn': packet[review_problem_parts.KEY]['turn']})
        fields(value, ("id", "dossier_id", "assignment_id", "stage", "support", "value", "objections", "limitations"),
               ("source_requests", "settled_requests", "reassessment", "excerpts"), code="invalid_value_review")
        old = strategy.existing_record(records, "value_review", value)
        if old is not None:
            return [], old
        if saved is not None:
            from .review_refusal_replacement import require_selected_output
            require_selected_output(records, saved)
        problem = records["workspace"]["problem"] if strategy.find_orchestration(records) == "problem_creation" else None
        dossier = None if problem is not None else strategy.get_record(records, "strategy_dossier", value["dossier_id"])
        intent = None if problem is not None else strategy.get_record(records, "research_intent", dossier["payload"]["intent_id"])
        strategy.choice(value["stage"], ("bar", "slate", "result"), "Review phase", "invalid_value_review")
        from .review_protocol import assignment_state, validate_assignment_inventories
        validate_assignment_inventories(records, artifacts, value["assignment_id"])
        assignment = assignment_state(records, artifacts, value["assignment_id"])
        effective_output, effective_digest = read_effective_result(assignment)
        from .review_composite import read_final_output
        final_output, composite = read_final_output(records, artifacts, records['review_assignment'][value['assignment_id']])
        if composite is not None:
            effective_output, effective_digest = final_output, digest(final_output)
        if saved is not None and saved.get('session_chain') and assignment.get('attempt_id'):
            from .review_session_dispatch import require_final_capacity
            require_final_capacity(records, artifacts, saved, records['review_attempt'][assignment['attempt_id']])
        if assignment.get('effective', {}).get('kind') == 'incomplete':
            raise ResearchError('assessment_incomplete', 'An incomplete assessment occupies its slot without a scientific review.')
        if effective_output is None:
            raise ResearchError("review_output_pending", "Preserve failed attempts; a missing output is neither approval nor a negative scientific result")
        if assignment.get("dossier_id") != value["dossier_id"] or assignment.get("stage") != value["stage"]:
            raise ResearchError("value_review_assignment_mismatch", "The review must concern the assigned dossier and role")
        if effective_output != _response(value):
            raise ResearchError("value_review_output_mismatch", "Record the exact observed independent output without author substitutions")
        saved_assignment = records["review_assignment"][value["assignment_id"]]
        if problem is not None and value['stage'] == 'result':
            from .review_context_repair import slot_id
            current = select_problem_slot_assignments(records, 'result', saved_assignment.get('subject'))
            head = current.get(slot_id(records, saved_assignment))
            if head is not None and head['id'] != saved_assignment['id']:
                raise ResearchError('review_series_superseded', _SUPERSEDED_RESULT_NOTE,
                                    dict(assignment_id=saved_assignment['id'], current_assignment_id=head['id']))
            from . import review_parts
            if review_parts.KEY in saved_assignment:
                verified = review_parts.verify_series(records, artifacts, saved_assignment['id'])
                if not assignment['ready'] or not verified['complete']:
                    raise ResearchError('review_parts_pending', _PARTS_RESULT_PENDING_NOTE,
                                        dict(assignment_id=saved_assignment['id'], issues=verified['issues']))
        if composite is None or not saved_assignment.get('session_chain'):
            # read_final_output already ran the v4 composite through this contract.
            validate_review_contract(records, artifacts, saved_assignment, effective_output, composed=composite is not None)
        if value["stage"] in ("bar", "slate", "result"):
            if assignment.get("pending_source_requests") or value.get('settled_requests'):
                raise ResearchError("review_sources_pending", "Retain the observed request turn; resolve its source deliveries before recording a final phase assessment")
        from . import review_context_repair
        saved_assignment = records["review_assignment"][value["assignment_id"]]
        if problem is not None:
            from .review_protocol import build_problem_subject
            if (value["dossier_id"] is not None or saved_assignment.get("subject", {}).get("kind") != "problem"
                    or (value["stage"] != "bar" and saved_assignment["subject"] != build_problem_subject(records, value["stage"]))):
                raise ResearchError("value_review_assignment_mismatch", "Record the exact assigned problem statement and role")
            if normalized_text(saved_assignment["author_id"]) not in {normalized_text(author) for author in problem["authors"]}:
                raise ResearchError("problem_author_unknown", "Use an assignment by one of the immutable problem authors")
        review_context_repair.validate_repair_origin(records, artifacts, saved_assignment)
        # Reassessment shape and predecessor findings were checked against the frozen packet above.
        from .review_delivered_evidence import validate_review_readings
        references = [reference for values in _scientific_evidence_arrays(effective_output) for reference in values]
        validate_review_readings(records, artifacts, saved_assignment,
            records['review_attempt'][assignment['attempt_id']], references, review_binding=problem is not None)
        for finding in value["value"]["work_items"]:
            strategy.get_record(records, "research_work_item", finding["id"])
        _validate_review_bar_records(records, artifacts, value, dossier, problem)
        if problem is not None and value["stage"] == "result":
            undelivered = find_undelivered_bar_ids(records, artifacts, value["assignment_id"], value["value"]["bar_ids"])
            if undelivered:
                raise ResearchError("review_bar_mismatch", "Assess only bars delivered to this reviewer", {"bar_ids": undelivered})
        inherited = review_context_repair.reassessment_reviews(records, saved_assignment)
        refreshed = (review_context_repair.collect_problem_review_history(records, saved_assignment)
                     if problem is not None else [])
        # A refreshed bar, slate or result review supersedes its earlier review, so it inherits that review's material
        # objections and gives a finding on each; until it is recorded, the earlier objections stay current.
        inherited_ids = {review["id"] for review in inherited + refreshed}
        reviewer = normalized_text(assignment["reviewer_id"])
        authors = problem["authors"] if problem is not None else intent["payload"]["authors"]
        if reviewer in {normalized_text(author) for author in authors}:
            raise ResearchError("review_not_independent", "The author cannot supply the independent assessment")
        if any(saved["assignment_id"] == value["assignment_id"] for saved in records.get("value_review", {}).values()):
            raise ResearchError("value_review_duplicate", "One observed output supplies one immutable review record")
        if any(saved["dossier_id"] == value["dossier_id"] and saved["payload"]["stage"] == value["stage"]
               and normalized_text(saved["reviewer_id"]) == reviewer and saved["id"] not in inherited_ids
               and (problem is None or value["stage"] == "bar" or saved.get("subject") == saved_assignment["subject"])
               for saved in records.get("value_review", {}).values()):
            raise ResearchError("value_review_duplicate", "A reviewer cannot replace its initial finding by another sample")
        identities = _assign_objection_identities(records, artifacts, value, problem is not None)
        changes, support = [], None
        if problem is None and value["stage"] == "result":
            if dossier["payload"]["phase"] not in ("result", "post_measurement"):
                raise ResearchError("value_review_phase_mismatch", "A result review requires a result dossier")
            recorded_assignment = records["review_assignment"][value["assignment_id"]]
            packet = read_assignment_packet(records, artifacts, recorded_assignment["id"])
            if recorded_assignment.get("session_chain"):
                packet = json.loads(artifacts.read(recorded_assignment["session_chain"]["logical"]))
            if value["support"].get("assessor") != packet.get("assessor") or normalized_text(value["support"]["assessor"]["id"]) != reviewer:
                raise ResearchError("value_review_support_identity", "Use the assigned native assessor and its actual provenance")
            from .publication_scope import has_publication_scope, prepare_combined_scoped_support
            scoped = has_publication_scope(records)
            supplied_target = value["support"].get("target")
            if scoped != isinstance(supplied_target, dict) or (scoped and supplied_target.get("kind") != "source_limited_manuscript"):
                raise ResearchError("research_support_scope_mismatch", "Review the currently selected exact manuscript scope without replacing the full scientific objective")
            if scoped:
                changes, support = prepare_combined_scoped_support(records, artifacts, value["support"],
                    revision=expected_revision + 1, request_id=request_id, assignment_id=value["assignment_id"])
            else:
                from .development import prepare_combined_support
                changes, support = prepare_combined_support(records, artifacts, value["support"],
                    revision=expected_revision + 1, request_id=request_id, assignment_id=value["assignment_id"])
        record = {"id": value["id"], "payload": value, "digest": digest(value), "recorded_revision": expected_revision + 1,
                  "dossier_id": value["dossier_id"], "dossier_digest": None if dossier is None else dossier["digest"], "assignment_id": value["assignment_id"],
                  "reviewer_id": assignment["reviewer_id"], "packet_digest": assignment["packet_digest"], "prompt_hash": assignment["prompt_hash"],
                  "output_digest": effective_digest, "support": support, "independence_at_recording": assignment["context_status"]}
        if saved_assignment.get('prompt', {}).get('parameters', {}).get('source_rules') == 'exactory-independent-review-sources-v5' and value['stage'] == 'bar':
            from .review_session_v5_runtime import bar_ledger
            from .problem_openness import serialize_record
            ledger = bar_ledger(records, artifacts, saved_assignment)
            record['bar_delivery'] = dict(protocol=ledger['protocol'], digest=digest(ledger),
                artifact=artifacts.put(serialize_record(ledger), 'application/json'))
        if composite is not None:
            record['composite'] = dict(id=composite['id'], digest=digest(composite))
        if saved_assignment.get('staged_review') is not None and assignment.get('effective') is not None:
            record['effective_binding'] = bind_effective_result(assignment['effective'])
        if problem is not None:
            record["subject"] = saved_assignment["subject"]
        if value['stage'] == 'slate':
            from .problem_first_question import derive_first_question_objections, uses_first_question
            from .review_protocol import read_slate_scientific_packet
            scientific = read_slate_scientific_packet(records, artifacts, saved_assignment)
            if uses_first_question(scientific):
                record['first_question_objections'] = derive_first_question_objections(record, scientific)
        if identities:
            record["objection_identities"] = identities
        if assignment.get("output_correction_id") is not None:
            record["output_correction_id"] = assignment["output_correction_id"]
        if records.get('problem_objection_carry'):
            from .problem_objection_provenance import validate_native_changes
            validate_native_changes(records['problem_objection_carry'], [('value_review', value['id'], record)])
        changes.append(immutable_record(records, "value_review", value["id"], record))
        if saved_assignment.get('staged_review') is not None:
            from .review_staged import transition_outcome
            epoch = records['review_epoch'][saved_assignment['staged_review']['epoch_id']]
            head = records['review_slot_head'][epoch['slot_id']]
            changes.append(('review_slot_head', epoch['slot_id'], transition_outcome(head, 'complete',
                outcome=dict(kind='value_review', id=record['id'], output_digest=effective_digest))))
        if support is not None:
            changes.append(immutable_record(records, "research_support", value["id"], {
                "review_id": value["id"], "readiness_review_id": value["support"]["id"], "candidate_digest": value["support"]["candidate_digest"],
                "assessment": support, "assignment_id": value["assignment_id"],
                "scientific_target_digest": support.get("scientific_target_digest")}))
        return changes, record

    return prepared_mutation(store, "research.value_review", payload, prepare, expected_revision=expected_revision, request_id=request_id)


def _pair(records, identifiers, dossier, stage):
    strings(identifiers, "Independent review pair", code="research_review_pair_required")
    if len(identifiers) != 2 or len(set(identifiers)) != 2:
        raise ResearchError("research_review_pair_required", "A major scientific decision requires two distinct independent assessments")
    reviews = [strategy.get_record(records, "value_review", identifier) for identifier in identifiers]
    if len({normalized_text(review["reviewer_id"]) for review in reviews}) != 2:
        raise ResearchError("research_review_pair_required", "A single reviewer cannot supply both independent findings")
    from .review_context_repair import slot_id
    assignments = [strategy.get_record(records, "review_assignment", review["assignment_id"]) for review in reviews]
    if len({slot_id(records, assignment) for assignment in assignments}) != 2:
        raise ResearchError("research_review_pair_required", "The two independent findings must occupy different original review slots")
    for review in reviews:
        reviewed_dossier = (None if dossier.get("kind") == "problem" else
                            strategy.get_record(records, "strategy_dossier", review["dossier_id"]))
        if review["payload"]["stage"] != stage:
            raise ResearchError("research_review_phase_mismatch", "Use the assessment for the current decision phase")
        if dossier.get("kind") == "problem":
            if (review.get("subject", {}).get("kind") != "problem"
                    or (stage != "bar" and review.get("subject") != dossier)):
                raise ResearchError("research_review_stale", "Use reviews of the exact current problem statement")
            continue
        if ((stage == "bar" and reviewed_dossier["payload"]["intent_id"] != dossier["payload"]["intent_id"])
                or (stage != "bar" and review["dossier_id"] != dossier["id"])):
            raise ResearchError("research_review_stale", "Use exact current dossier findings and bars for the actual intent")
    return reviews


def validate_source_impact(records, artifacts, dossier, impact):
    fields(impact, ("sources", "aspects"), code="invalid_source_impact")
    fields(impact["aspects"], ("nearest_work", "scope", "transfer", "bar"), code="invalid_source_impact")
    for key, value in impact["aspects"].items():
        strategy.choice(value, ("unchanged", "material", "unresolved"), "Source impact on " + key, "invalid_source_impact")
    seen, material = set(), []
    for source in strategy.items(impact["sources"], "New or changed sources"):
        fields(source, ("source_id", "impact", "reason", "evidence"), code="invalid_source_impact")
        text(source["source_id"], "Changed source ID")
        strategy.choice(source["impact"], ("unrelated", "material", "unresolved"), "Scientific source impact", "invalid_source_impact")
        text(source["reason"], "Source impact reason")
        strategy.evidence(records, artifacts, source["evidence"])
        if source["source_id"] in seen:
            raise ResearchError("invalid_source_impact", "Declare each source change once")
        seen.add(source["source_id"])
        if source["impact"] != "unrelated":
            material.append(source["source_id"])
    delta = set(strategy.source_delta(records, dossier))
    if seen != delta:
        raise ResearchError("research_source_impact_required", "Declare the relevance of every source change since prospective assessment",
                            {"required": sorted(delta), "declared": sorted(seen)})
    if material or any(value != "unchanged" for value in impact["aspects"].values()):
        raise ResearchError("research_source_reassessment_required", "Refresh affected comparisons, scope, transfer or bar before using the old approval",
                            {"sources": material})


def record_source_impact(store, payload, *, expected_revision, request_id):
    artifacts = store.build_artifact_store()

    def prepare(records, value):
        fields(value, ("id", "decision_id", "source_impact"), code="invalid_source_impact")
        old = strategy.existing_record(records, "research_source_impact", value)
        if old is not None:
            return [], old
        decision = strategy.get_record(records, "research_decision", value["decision_id"])
        dossier = strategy.get_record(records, "strategy_dossier", decision["payload"]["dossier_id"])
        validate_source_impact(records, artifacts, dossier, value["source_impact"])
        saved = {"id": value["id"], "payload": value, "digest": digest(value), "recorded_revision": expected_revision + 1,
                 "source_snapshot": strategy.source_snapshot(records)}
        return [immutable_record(records, "research_source_impact", value["id"], saved)], saved

    return prepared_mutation(store, "research.source_impact", payload, prepare, expected_revision=expected_revision, request_id=request_id)


def _current_impact(records, decision):
    snapshot = strategy.source_snapshot(records)
    matching = [(saved["recorded_revision"], saved["payload"]["source_impact"])
                for saved in records.get("research_source_impact", {}).values()
                if saved["payload"]["decision_id"] == decision["id"] and saved["source_snapshot"] == snapshot]
    matching.extend((saved["committed_revision"], saved["source_impact"])
                    for saved in records.get("research_commitment", {}).values()
                    if saved["decision_id"] == decision["id"] and saved["source_snapshot"] == snapshot)
    return max(matching, key=lambda item: item[0])[1] if matching else decision["payload"]["source_impact"]


def _all_objections(records, dossier, reviews):
    found = {}
    for review in reviews:
        for objection in review["payload"]["objections"]:
            found[objection["id"]] = objection
    prior = dossier["payload"]["material_change"]
    if prior is not None:
        ids = {entry["id"] for entry in prior["prior_objections"]}
        for review in records.get("value_review", {}).values():
            for objection in review["payload"]["objections"]:
                if objection["id"] in ids:
                    found[objection["id"]] = objection
    return found


def _accept_support_digests(records, artifacts, values):
    """Recognize old and projected names for the same current support subject."""
    from .claim_dependencies import uses_claim_dependencies
    if not uses_claim_dependencies(records):
        return False
    from .development import _Context
    from .publication_scope import has_publication_scope, _load_scope_snapshot
    if has_publication_scope(records):
        context, candidate, _, current, _, _ = _load_scope_snapshot(records, artifacts)
        return candidate is not None and all(context.verify_candidate_digest(value, current, scoped=True) for value in values)
    context = _Context(records, artifacts)
    candidate, _ = context.build_candidate()
    return candidate is not None and all(context.verify_candidate_digest(value, candidate) for value in values)


def _decision_structure(records, artifacts, value):
    fields(value, ("id", "dossier_id", "phase", "action", "artifact_disposition", "goal_status", "review_ids", "bar_review_ids",
                   "objections", "work_items", "source_impact", "reason", "remaining_objective", "next_action", "goal_evidence",
                   "support_candidate_digest"), code="invalid_research_decision")
    text(value["id"], "Decision ID")
    dossier = strategy.get_record(records, "strategy_dossier", value["dossier_id"])
    intent = strategy.get_record(records, "research_intent", dossier["payload"]["intent_id"])
    strategy.choice(value["phase"], strategy.PHASES, "Decision phase", "invalid_research_decision")
    if value["phase"] != dossier["payload"]["phase"]:
        raise ResearchError("research_decision_phase_mismatch", "The decision must use its dossier's exact phase")
    strategy.choice(value["action"], strategy.ACTIONS, "Scientific action", "invalid_research_decision")
    strategy.choice(value["artifact_disposition"], ARTIFACT_DISPOSITIONS, "Artifact disposition", "invalid_research_decision")
    strategy.choice(value["goal_status"], ("open", "achieved", "resource_limited"), "Full-objective status", "invalid_research_decision")
    text(value["reason"], "Scientific decision reason")
    strings(value["remaining_objective"], "Remaining full objective")
    if value["next_action"] is not None:
        text(value["next_action"], "Next action under the continuing objective")
    if value["goal_status"] != "achieved" and (not value["remaining_objective"] or value["next_action"] is None):
        raise ResearchError("research_goal_status_missing", "An unfinished objective keeps its obligations and next action explicit")
    if value["goal_status"] == "achieved":
        if value["action"] == "close_branch" or value["remaining_objective"] or intent["payload"]["branch"]["relation"] != "full":
            raise ResearchError("research_goal_not_achieved", "Closing a branch or completing a special case does not complete the full objective")
        strategy.evidence(records, artifacts, value["goal_evidence"])
    else:
        strategy.evidence(records, artifacts, value["goal_evidence"], required=False)
    reviews = _pair(records, value["review_ids"], dossier, "slate" if value["phase"] == "prospective" else "result")
    bars = _pair(records, value["bar_review_ids"], dossier, "bar")
    for review in reviews:
        if not set(value["bar_review_ids"]) <= set(review["payload"]["value"]["bar_ids"]):
            raise ResearchError("research_bar_unassessed", "Both reviewers must assess the independently established bar")
    objections, dispositions = _all_objections(records, dossier, reviews + bars), set()
    for item in strategy.items(value["objections"], "Material objection dispositions"):
        fields(item, ("id", "disposition", "reason", "evidence", "adjudication_id"), code="invalid_research_decision")
        text(item["id"], "Objection ID")
        strategy.choice(item["disposition"], ("accepted", "resolved", "unresolved"), "Objection disposition", "invalid_research_decision")
        text(item["reason"], "Objection disposition reason")
        strategy.evidence(records, artifacts, item["evidence"], required=item["disposition"] == "resolved")
        if item["id"] in dispositions:
            raise ResearchError("invalid_research_decision", "Dispose of every objection exactly once")
        dispositions.add(item["id"])
        if item["adjudication_id"] is not None:
            adjudication = strategy.get_record(records, "review_adjudication", item["adjudication_id"])
            if adjudication["objection_id"] != item["id"]:
                raise ResearchError("research_adjudication_mismatch", "Adjudication is bound to the specific objection")
    if set(objections) != dispositions:
        raise ResearchError("research_objection_disposition_missing", "Retain a disposition for every material objection", {"required": sorted(objections)})
    work_ids = set()
    for item in strategy.items(value["work_items"], "Critical-work dispositions"):
        fields(item, ("id", "disposition", "reason", "evidence"), code="invalid_research_decision")
        strategy.get_record(records, "research_work_item", item["id"])
        strategy.choice(item["disposition"], ("test", "obstruction", "alternative", "resolved", "withdrawn", "optional"), "Work disposition", "invalid_research_decision")
        text(item["reason"], "Work disposition reason")
        strategy.evidence(records, artifacts, item["evidence"], required=item["disposition"] not in ("test", "optional"))
        if item["id"] in work_ids:
            raise ResearchError("invalid_research_decision", "Dispose of each persistent work item once")
        work_ids.add(item["id"])
    if work_ids != set(dossier["payload"]["work_items"]):
        raise ResearchError("research_work_disposition_missing", "The decision must carry every dossier work item")
    fields(value["source_impact"], ("sources", "aspects"), code="invalid_source_impact")
    if value["phase"] == "prospective" and value["support_candidate_digest"] is not None:
        raise ResearchError("invalid_research_decision", "A prospective decision cannot fabricate a completed result candidate")
    if value["phase"] != "prospective":
        text(value["support_candidate_digest"], "Exact result candidate digest")
        subjects = [value["support_candidate_digest"]] + [review["payload"]["support"]["candidate_digest"] for review in reviews]
        if len(set(subjects)) != 1 and not _accept_support_digests(records, artifacts, subjects):
            raise ResearchError("research_support_mismatch", "Both support sections must assess the exact same result candidate")
    return dossier, intent, reviews, bars


def _independence(records, artifacts, reviews):
    from .review_protocol import assignment_state
    obligations = []
    for review in reviews:
        state = assignment_state(records, artifacts, review["assignment_id"])
        obligations.extend(state["obligations"])
        saved_assignment = records.get('review_assignment', {}).get(review['assignment_id'], {})
        if saved_assignment.get('staged_review') is not None:
            epoch_id = saved_assignment['staged_review']['epoch_id']
            exposed = {assignment['id'] for assignment in records.get('review_assignment', {}).values()
                       if assignment.get('staged_review', {}).get('epoch_id') == epoch_id}
            if any(event['kind'] == 'contamination' and event['assignment_id'] in exposed
                   for event in records.get('review_context_event', {}).values()):
                obligations.append(obligation('review_context_contaminated',
                    'Reassess the selected task context after recorded contamination.', review_id=review['id']))
        output, output_digest = read_effective_result(state)
        composite_stale = False
        if review.get('composite') is not None:
            from .review_composite import read_final_output
            try:
                output, composite = read_final_output(records, artifacts, saved_assignment)
                output_digest = digest(output)
                composite_stale = (composite is None or review['composite'] !=
                                   dict(id=composite['id'], digest=digest(composite)))
            except ResearchError as error:
                obligations.append(obligation(error.code, error.message, **(error.details or {})))
                composite_stale = True
        effective = state.get('effective')
        binding = review.get('effective_binding')
        stale_binding = ((binding is not None and (effective is None or binding != bind_effective_result(effective)))
                         or (effective is not None and binding is None
                             and (effective.get('kind') == 'paged' or saved_assignment.get('staged_review') is not None)))
        if (output != _response(review["payload"]) or output_digest != review["output_digest"]
                or stale_binding or composite_stale):
            obligations.append(obligation("research_review_binding_stale", "Reassess the exact recorded independent output.", review_id=review["id"]))
    return obligations


def select_problem_slot_assignments(records, stage, subject):
    """Select each current problem slot, including a successor without a result."""
    from .review_context_repair import slot_id
    heads = {}
    for assignment in sorted(records.get('review_assignment', {}).values(),
                             key=lambda row: (row.get('recorded_revision', 0), row['id'])):
        if (assignment['role'] != stage or assignment.get('subject', {}).get('kind') != 'problem'
                or (stage != 'bar' and assignment.get('subject') != subject)
                or assignment.get('staged_review', {}).get('kind') == 'task'):
            continue
        heads[slot_id(records, assignment)] = assignment
    return heads


def _collect_problem_reviews(records, stage, subject, *, evaluation=None):
    from .review_context_repair import historical_reviews, slot_id
    historical = {review['id'] for review in historical_reviews(records, None, stage, evaluation=evaluation)}
    if stage == 'result':
        current = {assignment['id'] for assignment in select_problem_slot_assignments(records, stage, subject).values()}
        return [review['id'] for review in sorted(records.get('value_review', {}).values(),
                key=lambda row: (row.get('recorded_revision', 0), row['id']))
                if review['id'] not in historical and review['assignment_id'] in current
                and review['payload']['stage'] == stage]
    slots = {}
    for review in sorted(records.get('value_review', {}).values(),
                         key=lambda saved: (saved.get('recorded_revision', 0), saved['id'])):
        if (review['payload']['stage'] != stage or review['id'] in historical
                or review.get('subject', {}).get('kind') != 'problem'
                or (stage != 'bar' and review['subject'] != subject)):
            continue
        assignment = records.get('review_assignment', {}).get(review['assignment_id'])
        if assignment is not None:
            slots[slot_id(records, assignment)] = review['id']
    controllers = {}
    for assignment in sorted(records.get('review_assignment', {}).values(),
                             key=lambda row: (row.get('recorded_revision', 0), row['id'])):
        binding = assignment.get('staged_review', {})
        if (binding.get('kind') == 'controller' and assignment['role'] == stage
                and (stage == 'bar' or assignment.get('subject') == subject)):
            controllers[slot_id(records, assignment)] = assignment
    for key, assignment in controllers.items():
        review = records.get('value_review', {}).get(slots.get(key), {})
        if review.get('assignment_id') != assignment['id']:
            slots.pop(key, None)
    return list(slots.values())


def collect_problem_slot_outcomes(records, artifacts, subject, *, stage='result', qualified=False, scientific_ready=False):
    """Collect current logical heads, including pending successors and incomplete slots."""
    from .review_context_repair import slot_id
    from .review_protocol import assignment_state
    from .review_staged import collect_slot_outcomes
    heads = {}
    kind = 'review_adjudication' if stage == 'adjudicator' else 'value_review'
    reviews = {row['assignment_id']: row for row in records.get(kind, {}).values()}
    assignments = (select_problem_slot_assignments(records, stage, subject).values() if stage == 'result'
                   else sorted(records.get('review_assignment', {}).values(),
                               key=lambda row: (row.get('recorded_revision', 0), row['id'])))
    for assignment in assignments:
        if (assignment['role'] != stage or assignment.get('subject', {}).get('kind') != 'problem'
                or (stage != 'bar' and assignment.get('subject') != subject)
                or assignment.get('staged_review', {}).get('kind') == 'task'):
            continue
        key = slot_id(records, assignment)
        staged = assignment.get('staged_review')
        if stage != 'result' and staged is None and assignment['id'] not in reviews and key not in heads:
            continue
        outcome = reviews.get(assignment['id'])
        kind = 'complete' if outcome is not None else 'pending'
        # Legacy records already identify their occupied slots. Their current
        # authentication is checked by _independence, once for the chosen pair.
        state = assignment_state(records, artifacts, assignment['id']) if staged is not None else {'obligations': []}
        effective = state.get('effective') or {}
        if effective.get('kind') == 'incomplete':
            kind, outcome = 'incomplete', effective['incomplete_outcome']
        elif effective.get('kind') == 'pending':
            kind, outcome = 'pending', None
        heads[key] = dict(slot_id=key, epoch_id=(staged or {}).get('epoch_id', assignment['id']),
                          state=kind, outcome=outcome, role=stage,
                          current=not any(item['code'] in ('review_epoch_stale', 'research_review_binding_stale')
                                          for item in state.get('obligations', [])))
    return collect_slot_outcomes(list(heads.values()), qualified=qualified, scientific_ready=scientific_ready)


def _assess_problem_coverage(records, artifacts, reviews, expected, evidence_digest):
    from .review_delivered_evidence import read_selected_delivery
    from .direction_sources import find_delivered_readings, has_attachment
    from .evaluation import Evaluation
    from .review_protocol import collect_references
    from . import review_problem_parts
    evaluation = Evaluation.of(records, artifacts)
    account_keys = ('value', 'account_records') if 'accounts' in (expected.get('value') or {}) else ()
    if expected.get('forming_imports') and not account_keys:
        account_keys = ('account_records',)
    deliveries = []
    for review in reviews:
        try:
            deliveries.append(read_selected_delivery(records, evaluation, review['assignment_id']))
        except ResearchError as error:
            deliveries.append(error)

    def assess():
        readings = [records['reading'][item['id']] for item in expected['readings']]
        obligations = list(expected.get('obligations', []))
        for review, delivery in zip(reviews, deliveries):
            if isinstance(delivery, ResearchError):
                obligations.append(obligation('problem_evidence_unassessed',
                    'Obtain authenticated actual input before crediting problem coverage.',
                    review_id=review['id'], issues=[dict(code=delivery.code, **(delivery.details or {}))]))
                continue
            packets = delivery['coverage_witnesses']['packets']
            assignment = records.get('review_assignment', {}).get(review['assignment_id'], {})
            if assignment.get('staged_review') is not None:
                graph = delivery['task_graph']
                frozen = read_assignment_packet(records, evaluation, assignment['id'])
                frame = graph['epoch']['manifest']['frame'].get('problem_evidence', {})
                missing = [key for key in account_keys if frame.get(key) != expected[key]]
                if (not graph['completion']['complete'] or frozen.get('problem_evidence_digest') != evidence_digest or missing):
                    obligations.append(obligation('problem_evidence_unassessed',
                        'Complete the selected task graph against the current problem evidence.',
                        review_id=review['id'], issues=graph['completion']['issues'],
                        **({'missing': missing} if account_keys else {})))
                continue
            from . import review_parts
            if review_parts.KEY in assignment:
                verified = review_parts.verify_series(records, evaluation, assignment['id'])
                witnesses = verified['delivery'] or dict(packets=[], inventory=None)
                current = [packet for packet in witnesses['packets']
                           if packet.get('problem_evidence_digest') == evidence_digest]
                split = review_problem_parts.SPLIT_KEYS
                missing = [key for key in split
                           if not review_parts.covers_items(current, expected, key, witnesses['inventory'])]
                references = collect_references([expected.get(key, [])
                    for key in ('assessment_evidence', 'computations', 'formal_checks')])
                missing_bodies = [reference['sha256'] for reference in references
                                 if not review_parts.has_series_attachment(evaluation, current, reference)]
                frame_keys = ('claim', 'openness', 'value', 'assessment', 'attempt', 'results', 'citations')
                if account_keys:
                    frame_keys += ('account_records',)
                if 'delivery' in expected:
                    frame_keys += ('delivery',)
                missing += [key for key in frame_keys if not any(
                    packet.get('problem_evidence', {}).get(key) == expected.get(key) for packet in current)]
                if not verified['complete'] or missing or missing_bodies:
                    obligations.append(obligation('problem_evidence_unassessed',
                        'Complete the parts review against all current evidence.',
                        review_id=review['id'], missing=missing, artifact_digests=missing_bodies, issues=verified['issues']))
                continue
            series_review = ('evidence_parts' in assignment.get('prompt', {}).get('parameters', {})
                             and review_problem_parts.find_stage(read_assignment_packet(
                                 records, evaluation, review['assignment_id'])) is not None)
            series = []
            if series_review:
                selected = review_problem_parts.collect_series_packets(records, evaluation, review['assignment_id'])
                selected = review_problem_parts.verified_coverage_packets(records, evaluation, review['assignment_id'], selected)
                packets = [packet for packet in packets if packet in selected]
                series = [packet for packet in packets if review_problem_parts.KEY in packet]
            current = [packet for packet in packets if packet.get('problem_evidence_digest') == evidence_digest]
            current_evidence = [packet.get('problem_evidence', {}) for packet in current]
            keys = ('claim', 'openness', 'openness_searches', 'value', 'assessment', 'assessment_evidence', 'attempt', 'results', 'citations', 'readings', 'computations', 'formal_checks')
            if account_keys:
                keys += ('account_records',)
            if series_review:
                keys += ('passages',) + (('delivery',) if 'delivery' in expected else ())
            current_series = [packet for packet in series if packet.get('problem_evidence_digest') == evidence_digest]
            missing = [key for key in keys if not (
                bool(current_series) and review_problem_parts.covers_items(current_series, expected, key)
                if series_review and key in review_problem_parts.SPLIT_KEYS else
                any(key in packet_evidence and packet_evidence[key] == expected[key] for packet_evidence in current_evidence))]
            delivered = find_delivered_readings(records, evaluation, readings,
                [dict(packet, direction_evidence=packet_evidence) for packet, packet_evidence in zip(current, current_evidence)],
                whole_text=False)
            missing_readings = sorted(reading['id'] for reading in readings if reading['id'] not in delivered)
            assessment_artifacts = [reference for reference in expected['assessment_evidence'] if 'kind' not in reference]
            assessment_artifacts.extend(reference['record']['artifact'] for reference in expected['assessment_evidence']
                                        if reference.get('kind') == 'record' and reference['record_kind'] == 'local_artifact')
            # Reviewers assess the openness_searches records; captured response bytes are provenance a text route may withhold at its limit.
            missing_artifacts = sorted({reference['sha256'] for reference in collect_references(
                [assessment_artifacts, expected['computations'], expected['formal_checks']])
                if not any(has_attachment(evaluation, packet, reference) for packet in current)})
            if missing or missing_readings or missing_artifacts:
                obligations.append(obligation('problem_evidence_unassessed',
                    'Obtain both observed results from actual requests that carry the current problem evidence, deliver every reading of it and attach the exact bytes of the artifacts of its assessment evidence, computations and formal checks.',
                    review_id=review['id'], missing=missing, reading_ids=missing_readings, artifact_digests=missing_artifacts))
        return obligations

    # Reuse only inside a verified command boundary, after selecting deliveries.
    scope = evaluation.find_root()._runtime_scope[0]
    if (scope is None or scope['fingerprint'] is None
            or any(isinstance(delivery, ResearchError) for delivery in deliveries)
            or any(records.get('review_assignment', {}).get(review['assignment_id'], {}).get('staged_review')
                   for review in reviews)):
        return assess()
    selected = tuple((delivery['attempt_id'], delivery['request_digest']) for delivery in deliveries)
    key = ('problem_coverage', tuple((review['id'], review['assignment_id']) for review in reviews),
           digest(expected), evidence_digest, scope['fingerprint'], selected)
    return evaluation.reuse_value(key, assess)


def apply_objection_identities(identities, objections):
    """Return the objections under their record-wide identities: an objection whose stated id the map names carries the
    mapped identity as its id and its stated id as stated_id; every other objection, including one that already
    carries stated_id, is returned unchanged."""
    return [dict(objection, id=identities[objection['id']], stated_id=objection['id'])
            if objection['id'] in identities and 'stated_id' not in objection else objection for objection in objections]


def list_stated_objections(review):
    """Return the objections that a stored review states, under the identities recorded with the review."""
    return (apply_objection_identities(review.get('objection_identities', {}), review['payload']['objections'])
            + list(review.get('first_question_objections', ())))


def _list_delivered_objection_ids(records, artifacts, assignment_id):
    """Return the identity of every objection in the objection lists of the packets of the assignment's lineage (the
    material objections, the historical reviews, the bars and the own bars), and the stated id of each qualified one."""
    from . import review_supplied_evidence
    delivered = set()
    for packet in review_supplied_evidence.lineage_packets(records, artifacts, [assignment_id]):
        objections = review_supplied_evidence.list_delivered_objections(packet) + [
            objection for key in ('bars', 'own_bars') for review in packet.get(key, []) for objection in review.get('objections', [])]
        delivered.update(objection['id'] for objection in objections)
        delivered.update(objection['stated_id'] for objection in objections if 'stated_id' in objection)
        for objection in review_supplied_evidence.collect_qualified_objections(packet):
            delivered.update((objection['id'], objection['stated_id']))
    return delivered


def _assign_objection_identities(records, artifacts, value, problem):
    """Return the identities of the new review's objections that differ from their stated ids, keyed by stated id.

    A stated id and claim that an earlier review stated keep that objection's identity. An identity that already names
    another claim conflicts, except in a problem record when no packet of this review's lineage delivered that
    objection: reviewers who cannot see each other's objections cannot avoid each other's ids, so the new objection
    gets the identity <id>@<review id>."""
    earlier, claims = {}, {}
    for saved in records.get('value_review', {}).values():
        for stated, held in zip(saved['payload']['objections'], list_stated_objections(saved)):
            earlier.setdefault((stated['id'], stated['claim']), held['id'])
            claims.setdefault(held['id'], held['claim'])
    if records.get('problem_objection_carry'):
        from .problem_objection_carry import seed_versions
        for held in seed_versions(records):
            claims.setdefault(held['id'], held.get('claim'))
            earlier.setdefault((held['id'], held.get('claim')), held['id'])
    delivered = None
    identities, assigned = {}, set()
    for objection in value['objections']:
        identity = earlier.get((objection['id'], objection['claim']), objection['id'])
        names_another_claim = claims.get(identity, objection['claim']) != objection['claim']
        if names_another_claim:
            if delivered is None:
                delivered = _list_delivered_objection_ids(records, artifacts, value['assignment_id']) if problem else set()
            identity = objection['id'] + '@' + value['id']
            if not problem or objection['id'] in delivered or identity in claims:
                raise ResearchError("research_objection_identity_conflict", "A stable objection ID cannot name a different contested claim")
        if identity in assigned:
            raise ResearchError("invalid_value_review", "Material objection identities must be unique")
        assigned.add(identity)
        if identity != objection['id']:
            identities[objection['id']] = identity
    return identities


def state_objection(review, objection):
    """One material version of an objection: its finding content bound to the review and revision that stated it."""
    finding = {key: objection[key] for key in ('claim', 'reason', 'evidence', 'resolution_condition', 'candidate_ids', 'first_question')
               if key in objection}
    return dict(objection, review_id=review['id'], recorded_revision=review['recorded_revision'],
                material_version=digest({'finding': finding, 'review_id': review['id'],
                                         'recorded_revision': review['recorded_revision']}))


def _collect_superseded_review_ids(records, artifacts):
    """The problem reviews that a later review of the same stage, reviewer, session and slot superseded; a result is
    superseded by a later result given on the same problem evidence. Only the latest review of a lineage holds its
    objection versions current; the statements and findings of a superseded review are history."""
    from .review_context_repair import slot_id
    lineages, superseded = {}, set()
    for review in records.get('value_review', {}).values():
        if review.get('subject', {}).get('kind') != 'problem':
            continue
        assignment = records['review_assignment'][review['assignment_id']]
        if assignment.get('staged_review') is not None:
            # An authorized effective reassessment retires only the findings it
            # actually addresses. Pending/incomplete successors have no review.
            if _independence(records, artifacts, [review]):
                continue
            from .review_context_repair import collect_problem_review_history
            inherited = {row['id']: row for row in collect_problem_review_history(records, assignment)
                         if row['id'] != review['id']}
            retained = {row['id'] for row in list_stated_objections(review)}
            retained.update(row['id'] for row in review['payload']['value']['objection_findings']
                            if row['status'] in ('continuing', 'contested'))
            for finding in review['payload'].get('reassessment', {}).get('findings', []):
                prior = inherited.get(finding['review_id'])
                adverse = ({row['id'] for row in list_stated_objections(prior)}
                           | {row['id'] for row in prior['payload']['value']['objection_findings']
                              if row['status'] in ('continuing', 'contested')}) if prior is not None else set()
                if (prior is not None and finding['disposition'] in ('confirmed', 'revised')
                        and prior['payload']['stage'] == review['payload']['stage']
                        and prior.get('subject') == review.get('subject') and adverse <= retained):
                    # A unilateral resolved label cannot erase the version that
                    # the ordinary two-review/focused-objection procedure needs.
                    superseded.add(prior['id'])
            continue
        # A refresh chain is a session of its own whose first assignment names the refreshed assignment in
        # session_refresh. Its review takes the session of the review that it refreshes, through each such link.
        session = assignment
        while True:
            first = records['review_assignment'].get(session['session_id'], {})
            link = first.get('context', {}).get('session_refresh') if first.get('role') == assignment['role'] else None
            if not isinstance(link, dict):
                break
            session = records['review_assignment'][link['assignment_id']]
        key = (review['payload']['stage'], normalized_text(assignment['reviewer_id']), session['session_id'],
               slot_id(records, assignment))
        if review['payload']['stage'] == 'result':
            key += (read_assignment_packet(records, artifacts, assignment['id']).get('problem_evidence_digest'),)
        lineages.setdefault(key, []).append(review)
    superseded.update(review['id'] for members in lineages.values()
                      for review in sorted(members, key=lambda row: row['recorded_revision'])[:-1])
    return superseded


def _fold_objection_versions(reviews, superseded, *, seeds=()):
    """Fold the reviews' stated objections and continuing or contested findings, in recorded order, into the versions
    of each objection id, and name the versions that a review not superseded holds.

    A stated objection is a new version. A finding compares with the version it continues: the latest held version,
    or the latest version when none is held. A finding with another reason or evidence is a new version that keeps
    the claim, the resolution condition, the candidates and the stated id of that version; a finding about an
    objection that no review states is a version without a claim. A review holds the versions it states and the
    versions its findings continue, unless a later review of its lineage superseded it."""
    versions, latest, current, held = {}, {}, {}, set()
    for seed in seeds:
        versions.setdefault(seed['id'], []).append(seed)
        latest[seed['id']] = current[seed['id']] = seed
        held.add(seed['material_version'])
    for review in sorted(reviews, key=lambda row: (row['recorded_revision'], row['id'])):
        holds = review['id'] not in superseded
        stated = set()
        for objection in list_stated_objections(review):
            version = latest[objection['id']] = state_objection(review, objection)
            versions.setdefault(objection['id'], []).append(version)
            stated.add(objection['id'])
            if holds:
                current[objection['id']] = version
                held.add(version['material_version'])
        for finding in review['payload']['value']['objection_findings']:
            identifier = finding['id']
            if finding['status'] not in ('continuing', 'contested') or identifier in stated:
                continue
            version = current.get(identifier, latest.get(identifier))
            if version is None or (finding['reason'], finding['evidence']) != (version['reason'], version['evidence']):
                kept = {key: version[key] for key in ('claim', 'resolution_condition', 'candidate_ids', 'stated_id', 'first_question')
                        if version is not None and key in version}
                version = latest[identifier] = state_objection(review, dict(kept, **{key: finding[key] for key in ('id', 'reason', 'evidence')}))
                versions.setdefault(identifier, []).append(version)
            if holds:
                current[identifier] = version
                held.add(version['material_version'])
    return versions, held


def collect_problem_post_objections(records, artifacts, reviews, *, subject=None):
    """The material objections that bind the current statement: the findings of the given bar and result reviews'
    observed ancestries and of the slate reviews bound to candidates. Per objection id, the latest held version that
    concerns the statement, with the other versions in recorded order as its history."""
    from .direction_reviews import collect_observed_packets
    from .problem_candidates import collect_bound_slate_reviews, project_slate_objection
    identifiers = {assignment['id'] for review in reviews
                   for assignment, _ in collect_observed_packets(records, artifacts, review['assignment_id'])}
    sources = {saved['id']: saved for saved in records.get('value_review', {}).values()
               if saved['assignment_id'] in identifiers and saved.get('subject', {}).get('kind') == 'problem'}
    sources.update((review['id'], review) for review in reviews)
    from .review_context_repair import collect_problem_review_history
    roots = [records['review_assignment'][review['assignment_id']] for review in reviews]
    if subject is not None:
        roots.extend(assignment for assignment in records.get('review_assignment', {}).values()
                     if assignment['role'] == 'result' and assignment.get('subject') == subject
                     and assignment.get('staged_review', {}).get('kind') != 'task')
    for assignment in roots:
        sources.update((review['id'], review) for review in collect_problem_review_history(records, assignment))
    sources.update((review['id'], review) for review in collect_bound_slate_reviews(records, artifacts))
    seeds = ()
    if records.get('problem_objection_carry'):
        from .problem_objection_carry import seed_versions
        seeds = seed_versions(records)
    versions, held = _fold_objection_versions(sources.values(), _collect_superseded_review_ids(records, artifacts), seeds=seeds)
    imported = set()
    if seeds:
        from .problem_objection_carry import merge_versions
        imported = merge_versions(records, artifacts, versions)
    selected = []
    for identifier, rows in sorted(versions.items()):
        if identifier in imported:
            selected.extend(rows)
            continue
        # A slate version binds the statement only through the candidates it names.
        projected = (project_slate_objection(records, row) if 'candidate_ids' in row else row for row in rows)
        bound = [row for row in projected if row is not None]
        current = [row for row in bound if row['material_version'] in held]
        if current:
            selected.append(dict(current[-1], history=[row for row in bound
                                                       if row['material_version'] != current[-1]['material_version']]))
    return selected


def read_assignment_packet(records, artifacts, assignment_id):
    from .review_protocol import _read_json
    return _read_json(artifacts, records['review_assignment'][assignment_id]['packet'])


def find_undelivered_adjudication_keys(records, artifacts, assignment_id, *, rubric=False, version_evidence=None):
    """The required deliveries that the observed adjudicator packet lacks: the original bar calibrations of its
    adjudicated pair, for a rubric shortfall the item's definition and threshold, and for a material objection the
    given stating review and evidence of the version. A cited reference that the packet lacks, or that cannot be
    delivered, is named as version_evidence:<record_kind>:<id> or version_evidence:<sha256>."""
    from .review_protocol import describe_calibration, resolve_original_calibrations
    assignment = records['review_assignment'][assignment_id]
    packet = read_assignment_packet(records, artifacts, assignment_id)
    from . import review_parts
    series = None
    if review_parts.KEY in assignment:
        series_header = packet[review_parts.KEY]
        series = review_parts.verify_series(records, artifacts, assignment_id)
        packet = review_parts.read_logical_packet(artifacts, series_header)
    expected = dict(version_evidence or {})
    entries = expected.pop('version_evidence', None)
    undelivered = [key for key, value in expected.items() if packet.get(key) != value]
    if series is not None and not series['complete']:
        undelivered.append('review_parts')
    # The standards compare as an adjudicator weighs them, so a packet that delivered them raw still covers them.
    if ([describe_calibration(bar) for bar in packet.get('bar_calibrations') or []]
            != resolve_original_calibrations(records, artifacts, assignment['context']['review_ids'])):
        undelivered.append('bar_calibrations')
    if entries is not None:
        delivered = packet.get('version_evidence') or []
        if series is not None:
            inventory = review_parts.read_inventory(artifacts, series_header['inventory'],
                                                     series_header['inventory_digest'])
            if not review_parts.covers_items(series['packets'], packet, 'version_evidence', inventory,
                                             path=['version_evidence']):
                delivered = []
        # An undelivered entry names its reference; a record entry its kind and id; an artifact its sha256.
        missing = ['version_evidence:' + (entry['identity'] if entry.get('kind') == 'undelivered' else
                                          entry['record_kind'] + ':' + entry['id'] if entry.get('kind') == 'record' else
                                          entry['sha256'])
                   for entry in entries if entry.get('kind') == 'undelivered' or entry not in delivered]
        undelivered.extend(missing or (['version_evidence'] if delivered != entries else []))
    if rubric and not packet.get('rubric_definition'):
        undelivered.append('rubric_definition')
    return sorted(undelivered)


def find_undelivered_bar_ids(records, artifacts, assignment_id, bar_ids, *, packets=None):
    """The named bars whose content no observed packet of the reviewer's lineage delivered."""
    if packets is None:
        packets = read_review_citation_delivery(records, artifacts, records['review_assignment'][assignment_id])['packets']
    delivered = {bar['id'] for packet in packets for bar in packet.get('bars', [])}
    return sorted(set(bar_ids) - delivered)


def find_undelivered_review_references(records, artifacts, review):
    """Audit a recorded problem review against its selected scientific delivery."""
    if review.get('subject', {}).get('kind') != 'problem':
        return []
    assignment = records['review_assignment'][review['assignment_id']]
    delivery = read_review_citation_delivery(records, artifacts, assignment)
    from . import review_problem_parts as parts
    complete = (records['review_route'][assignment['route_id']]['adapter'] == 'codex_cli_visual_v1'
                or assignment.get('staged_review') is not None
                or parts.find_stage(read_assignment_packet(records, artifacts, assignment['id'])) is not None)
    evidence = [reference for array in evidence_arrays(review['payload']) for reference in array]
    return find_review_undelivered_references(records, artifacts, evidence, delivery, require_complete_artifacts=complete)


def assess_problem_objections(records, artifacts, subject, bars, reviews, evidence_digest):
    """Apply the common evidenced-resolution rule without a strategic dossier. A result finding or a focused
    adjudication resolves only the material version that its observed packet delivered."""
    from .review_protocol import describe_version_evidence
    delivered = {review['id']: {row['id']: row.get('material_version') for row in
                                read_assignment_packet(records, artifacts, review['assignment_id']).get('material_objections', [])}
                 for review in reviews}
    dispositions = []
    for objection in collect_problem_post_objections(records, artifacts, bars + reviews, subject=subject):
        version = objection['material_version']
        adjudication = max((saved for saved in records.get('review_adjudication', {}).values()
            if saved['objection_id'] == objection['id'] and saved.get('subject') == subject
            and saved.get('problem_evidence_digest') == evidence_digest
            and read_assignment_packet(records, artifacts, saved['assignment_id'])['objection'].get('material_version') == version
            and not find_undelivered_adjudication_keys(records, artifacts, saved['assignment_id'],
                                                       version_evidence=describe_version_evidence(records, artifacts, objection))),
            key=lambda saved: saved['recorded_revision'], default=None)
        given = len(reviews) == 2 and all(delivered[review['id']].get(objection['id']) == version for review in reviews)
        dispositions.append({'id': objection['id'], 'disposition': 'resolved' if given else 'continuing',
                             'adjudication_id': None if adjudication is None else adjudication['id']})
    return _objection_obligations(records, artifacts, subject, {'payload': {'objections': dispositions}}, reviews,
                                 problem_evidence_digest=evidence_digest)


def assess_problem_reviews(records, artifacts, review_ids=None, bar_review_ids=None, *, check_evidence=True):
    """Assess fixed independent pairs and their observed delivered problem evidence."""
    from .problem_claims import describe_problem_evidence, compute_problem_evidence_digest
    from .review_protocol import build_problem_subject, is_version_2_problem_result, validate_problem_bars
    from .evaluation import Evaluation
    evaluation = Evaluation.of(records, artifacts) if isinstance(artifacts, (ArtifactStore, Evaluation)) else None
    subject = build_problem_subject(records)
    staged_results = any((assignment.get('staged_review') or assignment.get('review_parts'))
                         and assignment.get('staged_review', {}).get('kind') != 'task'
                         and assignment['role'] == 'result' and assignment.get('subject') == subject
                         for assignment in records.get('review_assignment', {}).values())
    slot_outcomes = collect_problem_slot_outcomes(records, artifacts, subject)
    has_unfinished_results = bool(slot_outcomes['incomplete'] or slot_outcomes['pending'])
    review_ids = _collect_problem_reviews(records, 'result', subject, evaluation=evaluation) if review_ids is None else review_ids
    bar_review_ids = _collect_problem_reviews(records, 'bar', subject, evaluation=evaluation) if bar_review_ids is None else bar_review_ids
    obligations, pairs = [], {}
    for stage, identifiers, code in (('bar', bar_review_ids, 'problem_bar_pending'),
                                      ('result', review_ids, 'problem_review_pair_required')):
        if stage == 'result':
            current_ids = set(_collect_problem_reviews(records, stage, subject, evaluation=evaluation))
            superseded = [identifier for identifier in identifiers
                          if identifier in records.get('value_review', {}) and identifier not in current_ids]
            if superseded:
                obligations.append(obligation('review_series_superseded', _CURRENT_RESULTS_NOTE,
                                              review_ids=superseded))
                identifiers = [identifier for identifier in identifiers if identifier not in superseded]
        if stage == 'result' and has_unfinished_results:
            # A required assessment is occupied, so it is not a request for an
            # unrelated second reviewer. Its scientific work must be completed.
            obligations.append(obligation('assessment_incomplete' if slot_outcomes['incomplete'] else 'review_task_pending',
                'Complete the current assessment in its existing logical slot.',
                occupied=slot_outcomes['occupied'], incomplete=slot_outcomes['incomplete'], pending=slot_outcomes['pending']))
            pairs[stage] = [records['value_review'][identifier] for identifier in identifiers
                            if identifier in records.get('value_review', {})
                            and any(row['id'] == identifier for row in slot_outcomes['complete'])]
            if slot_outcomes['occupied'] < 2:
                try:
                    _pair(records, identifiers, subject, stage)
                except ResearchError as error:
                    obligations.append(obligation(code, str(error), review_ids=identifiers))
            obligations.extend(_independence(records, artifacts, pairs[stage]))
            continue
        try:
            pairs[stage] = _pair(records, identifiers, subject, stage)
        except ResearchError as error:
            obligations.append(obligation(code, str(error), review_ids=identifiers))
            pairs[stage] = []
        obligations.extend(_independence(records, artifacts, pairs[stage]))
    bars, reviews = pairs['bar'], pairs['result']
    slate_ids = _collect_problem_reviews(records, 'slate', build_problem_subject(records, 'slate'), evaluation=evaluation)
    for identifier in dict.fromkeys(bar_review_ids + review_ids + slate_ids):
        review = records.get('value_review', {}).get(identifier)
        if review is None:
            continue
        try:
            missing = find_undelivered_review_references(records, artifacts, review)
        except ResearchError as error:
            obligations.append(obligation(error.code, str(error), review_id=identifier, **(error.details or {})))
            continue
        if missing:
            obligations.append(obligation('review_evidence_undelivered',
                'The review cites content that its packets did not deliver. Assign the same reviewer and role again with an empty context to refresh it.',
                review_id=identifier, undelivered_references=missing))
    if bars:
        try:
            validate_problem_bars(records, artifacts, bars)
        except ResearchError as error:
            obligations.append(obligation(error.code, str(error), **error.details))
    authors = {normalized_text(author) for author in records['workspace']['problem']['authors']}
    for review in bars + reviews:
        assignment = records['review_assignment'][review['assignment_id']]
        if normalized_text(review['reviewer_id']) in authors:
            obligations.append(obligation('review_not_independent', 'A problem author cannot supply its independent review.', review_id=review['id']))
        if normalized_text(assignment['author_id']) not in authors:
            obligations.append(obligation('problem_author_unknown', 'The assignment author is not an immutable problem author.', assignment_id=assignment['id']))
    for review in reviews:
        findings = review['payload']['value']
        checks = findings.get('assurances', [])
        # The version 2 result prompt's example writes the stop assurance as not_assessed with the reason "Nothing in
        # the record requires a stop", so under that prompt both statuses count. Later prompts define not_assessed as an
        # incomplete assessment and their example writes passed. Every other assurance passes only as passed.
        stop = (('passed', 'not_assessed') if is_version_2_problem_result(records['review_assignment'][review['assignment_id']])
                else ('passed',))
        pending = [kind for kind in PROBLEM_CHECKS
                   if len([check for check in checks if check.get('kind') == kind
                           and check.get('status') in (stop if kind == 'stop' else ('passed',))]) != 1]
        if (pending or len(checks) != len(PROBLEM_CHECKS) or findings.get('status') != 'sufficient'):
            obligations.append(obligation('problem_assurance_pending', 'Every problem assurance must pass against the recorded evidence.',
                review_id=review['id'], assurances=pending))
        if set(findings['bar_ids']) != set(bar_review_ids):
            obligations.append(obligation('review_bar_mismatch', 'Both problem results must assess the selected independent bars.', review_id=review['id']))
        try:
            undelivered = find_undelivered_bar_ids(records, artifacts, review['assignment_id'], findings['bar_ids'])
        except ResearchError as error:
            obligations.append(obligation(error.code, str(error), review_id=review['id'], **(error.details or {})))
            continue
        if undelivered:
            obligations.append(obligation('review_bar_mismatch', 'Each problem result must receive the bars it assesses.',
                                          review_id=review['id'], bar_ids=undelivered))
    expected, evidence_digest = None, None
    if check_evidence:
        if reviews:
            expected = describe_problem_evidence(records, artifacts)
        try:
            evidence_digest = compute_problem_evidence_digest(records, artifacts)
        except ResearchError:
            if reviews:
                raise
        if reviews:
            obligations.extend(_assess_problem_coverage(records, artifacts, reviews, expected, evidence_digest))
    obligations.extend(assess_rubric_reviews(records, artifacts, reviews, evidence_digest))
    obligations.extend(assess_problem_objections(records, artifacts, subject, bars, reviews, evidence_digest))
    return {'ready': not obligations, 'obligations': _obligations(obligations),
            'review_ids': review_ids, 'bar_review_ids': bar_review_ids, 'problem_evidence_digest': evidence_digest,
            **({'slot_outcomes': slot_outcomes} if staged_results or has_unfinished_results else {})}


def assess_rubric_reviews(records, artifacts, reviews, evidence_digest):
    """Require current rubric results and independently adjudicate named shortfalls."""
    from .review_protocol import has_problem_result_rubric, adjudication_state
    from .problem_claims import find_assessment, find_current_statement
    from .problem_delivery import find_post
    obligations = []
    assessment = find_assessment(records)
    statement = find_current_statement(records)
    posted = find_post(records, statement) is not None
    assessment_id, review_ids = None, []
    if assessment is not None:
        problem_rubric.validate_grades(assessment['grades'], allow_previous=True)
        if problem_rubric.was_graded_before_a7(assessment['grades']):
            assessment_id = assessment['id']
    for review in reviews:
        assignment = records['review_assignment'][review['assignment_id']]
        findings = review['payload']['value']
        if not has_problem_result_rubric(assignment):
            obligations.append(obligation('problem_rubric_review_required', 'Obtain a problem result with the required rubric grades.',
                                          review_id=review['id']))
            continue
        problem_rubric.validate_grades(findings['rubric'], allow_previous=True)
        if problem_rubric.was_graded_before_a7(findings['rubric']) and not posted:
            review_ids.append(review['id'])
            continue
        pending = []
        for shortfall in problem_rubric.assess_grades(findings['rubric']):
            identifier = problem_rubric.rubric_objection_id(review['id'], shortfall['item'])
            try:
                saved = max((row for row in records.get('review_adjudication', {}).values()
                             if row['objection_id'] == identifier and row.get('subject') == review['subject']
                             and evidence_digest is not None and row.get('problem_evidence_digest') == evidence_digest
                             and not find_undelivered_adjudication_keys(records, artifacts, row['assignment_id'], rubric=True)),
                            key=lambda row: row['recorded_revision'], default=None)
            except ResearchError as error:
                obligations.append(obligation(error.code, str(error), review_id=review['id'], objection_id=identifier))
                pending.append(shortfall)
                continue
            resolved = False
            if saved is not None:
                try:
                    state = adjudication_state(records, artifacts, saved['id'])
                    obligations.extend(item for item in state['obligations']
                                       if item['code'] == 'review_adjudication_evidence_undelivered')
                    resolved = state['ready'] and state['disposition'] == 'not_upheld'
                    if resolved:
                        from .review_delivered_evidence import validate_review_readings
                        validate_review_readings(records, artifacts,
                            records['review_assignment'][saved['assignment_id']], None, saved['evidence'])
                except ResearchError as error:
                    resolved = False
                    obligations.append(obligation(error.code, str(error), review_id=review['id'],
                                                  objection_id=identifier, adjudication_id=saved['id']))
            if not resolved:
                pending.append(shortfall)
        if pending:
            obligations.append(obligation('problem_rubric_below_threshold', 'Repair or independently adjudicate each rubric shortfall.',
                                          source='review', review_id=review['id'], shortfalls=pending))
    if (assessment_id is not None or review_ids) and not posted:
        obligations.append(obligation('problem_rubric_regrade_required',
            'Before the post, record a new self-assessment that grades A7 when assessment_id names one, and '
            'assign the result role again to the reviewer of each review in review_ids; that assignment '
            'continues the review on the current result template.',
            assessment_id=assessment_id, review_ids=sorted(review_ids)))
    return obligations


def _objection_obligations(records, artifacts, dossier, decision, reviews, *, problem_evidence_digest=None):
    from .review_protocol import adjudication_state
    obligations = []
    for item in decision["payload"]["objections"]:
        resolved = False
        adjudication_obligations = []
        if item["adjudication_id"] is not None:
            adjudication = adjudication_state(records, artifacts, item["adjudication_id"])
            if dossier.get("kind") == "problem":
                adjudication_obligations.extend(adjudication["obligations"])
            else:
                obligations.extend(adjudication["obligations"])
            saved = adjudication["adjudication"]
            if saved is None:
                scope_matches = False
            elif dossier.get("kind") == "problem":
                scope_matches = (saved.get("subject") == dossier
                                 and saved.get("problem_evidence_digest") == problem_evidence_digest)
            else:
                scope_matches = saved["dossier_id"] == dossier["id"]
            # A problem objection that holds but does not bind the problem is resolved for it like one that does not hold.
            resolved = (adjudication["ready"] and scope_matches and (adjudication["disposition"] == "not_upheld"
                        or (dossier.get("kind") == "problem" and adjudication["disposition"] == "not_binding")))
            if resolved and dossier.get("kind") == "problem":
                try:
                    from .review_delivered_evidence import validate_review_readings
                    validate_review_readings(records, artifacts,
                        records['review_assignment'][saved['assignment_id']], None, saved['evidence'])
                except ResearchError as error:
                    resolved = False
                    adjudication_obligations.append(obligation(error.code, str(error), objection_id=item["id"]))
        if not resolved and item["disposition"] == "resolved":
            findings = [{finding["id"]: finding for finding in review["payload"]["value"]["objection_findings"]} for review in reviews]
            resolved = all(item["id"] in finding and finding[item["id"]]["status"] == "resolved" for finding in findings)
            if any(item["id"] in {objection["id"] for objection in list_stated_objections(review)} for review in reviews):
                resolved = False
            if resolved and dossier.get("kind") == "problem":
                for review, finding in zip(reviews, findings):
                    try:
                        from .review_delivered_evidence import validate_review_readings
                        validate_review_readings(records, artifacts,
                            records['review_assignment'][review['assignment_id']], None,
                            finding[item['id']]['evidence'], review_binding=True)
                    except ResearchError as error:
                        resolved = False
                        obligations.append(obligation(error.code, str(error), objection_id=item["id"]))
        if not resolved:
            obligations.extend(adjudication_obligations)
            obligations.append(obligation("research_objection_unresolved", "Resolve the specific material objection with evidence; another positive opinion cannot waive it.", objection_id=item["id"]))
    return obligations


def _intent_lineage(records, intent_id):
    lineage = set()
    while intent_id is not None and intent_id not in lineage:
        lineage.add(intent_id)
        intent = records.get("research_intent", {}).get(intent_id)
        intent_id = intent["payload"]["previous"] if intent is not None else None
    return lineage


def _work_obligations(records, dossier, intent, action, reviews):
    obligations = []
    current = [records["research_work_item"][selection["id"]] for selection in records.get("work_item_selection", {}).values()]
    current = [item for item in current if item["payload"]["intent_id"] in _intent_lineage(records, intent["id"])]
    dossier_ids = set(dossier["payload"]["work_items"])
    for item in current:
        value = item["payload"]
        if item["id"] not in dossier_ids:
            obligations.append(obligation("research_work_item_stale", "Assess the current revision of every retained work item.", work_item_id=item["id"]))
            continue
        findings = [next((finding for finding in review["payload"]["value"]["work_items"] if finding["id"] == item["id"]), None) for review in reviews]
        if any(finding is None or finding["status"] != "accepted" for finding in findings) or len({finding["classification"] for finding in findings if finding}) != 1:
            obligations.append(obligation("research_work_classification_unresolved", "Resolve the independent classification and treatment of this work item.", work_item_id=item["id"]))
            continue
        classification = findings[0]["classification"]
        unresolved = value["execution_state"] != "validated" or value["disposition"] != "resolved"
        retained = set(value["claim_ids"]) & {claim["id"] for claim in dossier["payload"]["claims"]}
        withdrawn = value["disposition"] == "withdrawn" and not retained
        if classification == "validity" and unresolved and not withdrawn and action in ("develop_manuscript", "deliver_requested"):
            obligations.append(obligation("research_validity_work_unresolved", "Resolve the validity obligation or withdraw the claim and downstream uses.", work_item_id=item["id"]))
        if classification == "consequence_critical" and unresolved and action == "develop_manuscript" and dossier["payload"]["reconsideration"] is None:
            obligations.append(obligation("research_consequence_work_unresolved", "Planned or deferred work does not establish the promised consequence.", work_item_id=item["id"]))
    return obligations


def _support_obligations(records, artifacts, value, reviews):
    obligations = []
    if value["phase"] == "prospective":
        return obligations
    from .development import _Context, _review
    try:
        from .publication_scope import has_publication_scope, assess_manuscript_readiness, _load_scope_snapshot, _validate_scoped_review
        if has_publication_scope(records):
            report = assess_manuscript_readiness(records, artifacts)
            obligations.extend(report["obligations"])
            context, candidate, contract, exact, _, _ = _load_scope_snapshot(records, artifacts)
            if not context.verify_candidate_digest(value["support_candidate_digest"], exact, scoped=True, record_id=value["id"]):
                obligations.append(obligation("research_support_stale", "The exact supported manuscript scope changed after its combined assessment."))
            for review in reviews:
                _validate_scoped_review(context, review["payload"]["support"], candidate, contract, exact,
                                        assignment_id=review['assignment_id'])
            if value["goal_status"] == "achieved" and not report["objective_complete"]:
                obligations.append(obligation("research_goal_not_achieved", "A supported scoped delivery retains the incomplete full scientific objective."))
            return obligations
        context = _Context(records, artifacts)
        candidate, pending = context.build_candidate()
        obligations.extend(pending)
        if candidate is None:
            return obligations
        if not context.verify_candidate_digest(value["support_candidate_digest"], candidate, record_id=value["id"]):
            obligations.append(obligation("research_support_stale", "The result changed after its combined independent support/value assessment."))
        for review in reviews:
            report = _review(context, review["payload"]["support"], candidate,
                             assignment_id=review['assignment_id'])
            obligations.extend(report["obligations"])
    except ResearchError as error:
        obligations.append(obligation(error.code, error.message, **(error.details or {})))
    return obligations


def _decision_obligations(records, artifacts, decision, boundary, *, source_impact=None):
    value = decision["payload"]
    dossier, intent, reviews, bars = _decision_structure(records, artifacts, value)
    obligations = []
    if strategy.current_intent(records) is None or strategy.current_intent(records)["id"] != intent["id"]:
        obligations.append(obligation("research_intent_stale", "Assess the user's current actual instruction."))
    current = strategy.current_dossier(records)
    if (decision["dossier_digest"] != dossier["digest"]
            or current is None or current["id"] != dossier["id"]):
        obligations.append(obligation("research_dossier_stale", "Assess the current strategy dossier before a new commitment; earlier findings remain historical evidence."))
    for dependency in dossier["payload"]["dependencies"]:
        if dependency["kind"] == "source":
            changed = strategy.source_snapshot(records).get(dependency["id"]) != dossier["source_snapshot"].get(dependency["id"])
        else:
            try:
                changed = not verify_record_dependency(records, dependency["kind"], dependency["id"], dependency["digest"])
            except ResearchError as error:
                obligations.append(obligation(error.code, error.message, **(error.details or {})))
                continue
        if changed:
            obligations.append(obligation("research_dependency_stale", "A decisive bound source, comparison or result changed.", dependency=dependency))
    try:
        validate_source_impact(records, artifacts, dossier, _current_impact(records, decision) if source_impact is None else source_impact)
    except ResearchError as error:
        obligations.append(obligation(error.code, error.message, **(error.details or {})))
    obligations.extend(_independence(records, artifacts, reviews + bars))
    action = value["action"]
    permitted = {"target": ("investigate", "pivot"), "cycle": ("investigate", "pivot"),
                 "write": ("develop_manuscript", "deliver_requested"), "publication": ("develop_manuscript", "deliver_requested"),
                 "round": strategy.ACTIONS}
    if action not in permitted[boundary]:
        obligations.append(obligation("research_action_incompatible", "The recorded scientific action does not authorize this boundary.", action=action, boundary=boundary))
    if boundary == "publication" and value["phase"] != "post_measurement":
        obligations.append(obligation("research_post_measurement_decision_required", "Assess the measured current manuscript and its reviewer demands before publication planning."))
    values = [review["payload"]["value"] for review in reviews]
    sufficient = all(finding["status"] == "sufficient" for finding in values)
    if action in ("investigate", "pivot", "develop_manuscript"):
        if not sufficient:
            obligations.append(obligation("research_consequence_insufficient", "Both independent assessments must support a worthwhile consequence for this intent."))
        if any(finding["objective_adequacy"] != "adequate" for finding in values):
            obligations.append(obligation("research_objective_unresolved", "Independently assess whether the objective addresses the user's aim."))
        if any(finding["method_adequacy"] != "adequate" for finding in values):
            obligations.append(obligation("research_method_unresolved", "Establish the method's ability to resolve the stated question or bounded adequacy probe."))
    version_two = decision.get("gate_version") == 2
    if version_two and action in ("investigate", "pivot"):
        from .claim_minimums import describe_direction
        direction = describe_direction(records, artifacts)
        obligations.extend(direction["obligations"])
        if direction["obligations"] or decision.get("direction_evidence_digest") != direction["digest"]:
            obligations.append(obligation("direction_evidence_unassessed", "Reassess the changed decisive evidence before authorizing this direction.",
                decision_id=decision["id"], assessed_digest=decision.get("direction_evidence_digest"), current_digest=direction["digest"]))
        else:
            from .direction_reviews import assess_direction_reviews
            obligations.extend(assess_direction_reviews(records, artifacts, dossier, reviews, direction))
    continuing = action in ("investigate", "pivot", "develop_manuscript")
    checks = (CONTINUE_CHECKS if version_two else CONTINUE_CHECKS_V1) if continuing else STOP_CHECKS
    for review in reviews:
        assurances = review["payload"]["value"]["assurances"]
        if version_two and continuing and not any(check["kind"] == "q1_venue" for check in assurances):
            obligations.append(obligation("q1_venue_missing", "Assess Q1 venue standards in both independent reviews.", review_id=review["id"]))
        for check in assurances:
            if check["kind"] in checks and check["status"] != "passed":
                obligations.append(obligation("research_assurance_pending", "Resolve the independent scientific assurance.", review_id=review["id"], check=check["kind"], status=check["status"]))
    objection_pending = _objection_obligations(records, artifacts, dossier, decision, reviews)
    # Investigation and closure can retain a material scientific dispute. An
    # author-only claim of resolving that dispute cannot authorize a test either.
    if action in ("develop_manuscript",) or any(item["disposition"] == "resolved" for item in value["objections"]):
        obligations.extend(objection_pending)
    obligations.extend(_work_obligations(records, dossier, intent, action, reviews))
    candidate = next(candidate for candidate in dossier["payload"]["candidates"] if candidate["id"] == dossier["payload"]["selected_candidate"])
    if action in ("investigate", "pivot"):
        if dossier["payload"]["tranche"] is None:
            obligations.append(obligation("research_tranche_missing", "Bound the deciding question, resources and stopping signals before further work."))
        if candidate["transfer"]["kind"] != "direct" and candidate["transfer"]["plan"] is None:
            obligations.append(obligation("research_transfer_plan_missing", "A target-level commitment needs a transfer plan or an explicit adequacy probe."))
    if action in ("develop_manuscript", "deliver_requested"):
        if value["phase"] == "prospective":
            obligations.append(obligation("research_result_required", "A proposed consequence does not establish a supported result."))
        else:
            obligations.extend(_support_obligations(records, artifacts, value, reviews))
        if action == "develop_manuscript" and value["artifact_disposition"] != "prepare_manuscript":
            obligations.append(obligation("research_artifact_disposition_mismatch", "Manuscript development must identify its exact artifact disposition."))
        if action == "deliver_requested":
            publication = intent["payload"]["publication"]
            covered = intent["payload"]["task_kind"] == "specified_delivery" or (publication["required"] and publication["endpoint"] != "none")
            if not covered:
                obligations.append(obligation("research_delivery_authority_missing", "Identify an existing instruction covering this supported delivery; mere permission is not a requirement."))
            if publication["quality_condition"] is not None and not sufficient:
                obligations.append(obligation("research_publication_condition_unmet", "Continue authorized work toward the explicit quality condition."))
            if value["artifact_disposition"] != "deliver_under_instruction":
                obligations.append(obligation("research_artifact_disposition_mismatch", "Requested delivery retains its actual instruction and limited scientific standing."))
    if value["goal_status"] == "achieved" and (not sufficient or any(review["support"] is None or not review["support"]["ready"] for review in reviews)):
        obligations.append(obligation("research_goal_not_achieved", "Full-objective success requires supported results and the independently assessed consequence."))
    if value["phase"] == "post_measurement":
        from .publication import find_selected_bundle
        from .predictions import measurement_state
        bundle = find_selected_bundle(records)
        if boundary == "write":
            # Revising the manuscript can reuse the assessed scientific result.
            # Recheck its original measurement; publication still binds the new bundle.
            bundle = next((saved for saved in records.get("publication_bundle", {}).values()
                           if saved["digest"] == dossier["payload"]["bundle_digest"]), None)
        if bundle is None or bundle["digest"] != dossier["payload"]["bundle_digest"]:
            obligations.append(obligation("research_bundle_stale", "The post-measurement decision binds the exact current bundle."))
        else:
            measurement = measurement_state(records, artifacts, bundle)
            obligations.extend(measurement["independence_obligations"])
            if not measurement.get("complete"):
                obligations.append(obligation("manuscript_measurement_missing", "Complete the current bundle measurement before its research decision."))
            from .contribution import find_analysis
            if find_analysis(records, bundle["digest"]) is None:
                obligations.append(obligation("contribution_analysis_missing", "Retain all current reviewer-demand dispositions before the post-measurement decision."))
    return obligations


def record_research_decision(store, payload, *, expected_revision, request_id):
    artifacts = store.build_artifact_store()

    def prepare(records, value):
        old = strategy.existing_record(records, "research_decision", value)
        if old is not None:
            return [], old
        dossier, intent, reviews, bars = _decision_structure(records, artifacts, value)
        fingerprint = digest({key: val for key, val in value.items() if key not in ("id", "reason")})
        if any(saved["fingerprint"] == fingerprint for saved in records.get("research_decision", {}).values()):
            raise ResearchError("research_decision_duplicate", "Reuse the existing decision findings for unchanged evidence and intent")
        record = {"id": value["id"], "payload": value, "digest": digest(value), "fingerprint": fingerprint,
                  "recorded_revision": expected_revision + 1, "dossier_digest": dossier["digest"], "intent_digest": intent["digest"], "gate_version": 2}
        if value["action"] in ("investigate", "pivot"):
            from .claim_minimums import describe_direction
            from .direction_reviews import assess_direction_reviews
            direction = describe_direction(records, artifacts)
            if direction["obligations"]:
                raise ResearchError("direction_minimum_unmet", "The direction evidence must exist before the reviews that judge it", {"obligations": direction["obligations"]})
            coverage = assess_direction_reviews(records, artifacts, dossier, reviews, direction)
            if coverage:
                raise ResearchError("direction_evidence_unassessed", "Both observed reviews must cover the decisive evidence and claim before accepting the direction", {"obligations": coverage})
            record["direction_evidence_digest"] = direction["digest"]
        # Other rejected and unresolved findings remain inspectable. Only the
        # current derived state, never this historical report, permits work.
        record["assessment"] = _state(True, _decision_obligations(records, artifacts, record, "round"))
        return [immutable_record(records, "research_decision", value["id"], record),
                ("strategy_selection", "decision", {"id": value["id"]})], record

    return prepared_mutation(store, "research.decision", payload, prepare, expected_revision=expected_revision, request_id=request_id)


def decision_state(records, artifacts, boundary, *, decision_id=None):
    strategy.choice(boundary, BOUNDARIES, "Research decision boundary", "invalid_research_decision")
    if not strategy.managed_research(records):
        return _state(False, [])
    intent = strategy.current_intent(records)
    legacy = "legacy_unassessed" if not records.get("research_intent") else None
    if intent is None:
        return _state(True, [obligation("research_intent_missing", "Record the actual full instruction and its delivery, quality and resource authority.")], legacy_status=legacy)
    dossier = strategy.current_dossier(records)
    if dossier is None:
        return _state(True, [obligation("strategy_dossier_missing", "Compare the objective, candidate consequences and deciding methods before commitment.")])
    decision = strategy.selected(records, "decision", "research_decision") if decision_id is None else records.get("research_decision", {}).get(decision_id)
    if decision is None:
        return _state(True, [obligation("research_decision_missing", "Record the canonical phase-specific decision after both independent assessments.")])
    try:
        obligations = _decision_obligations(records, artifacts, decision, boundary)
    except ResearchError as error:
        obligations = [obligation(error.code, error.message, **(error.details or {}))]
    return _state(True, obligations, decision)


def prepare_objective_commitment(records, artifacts, target, *, decision_id, source_impact, revision):
    """Return commitment changes to append to the native target transaction."""
    if not strategy.managed_research(records):
        return [], None
    decision = (strategy.selected(records, "decision", "research_decision") if decision_id is None
                else records.get("research_decision", {}).get(decision_id))
    if decision is None:
        raise ResearchError("research_decision_required", "Assess the exact proposed objective before committing it",
                            {"obligations": decision_state(records, artifacts, "target")["obligations"]})
    dossier = strategy.get_record(records, "strategy_dossier", decision["payload"]["dossier_id"])
    proposal = dossier["objective_binding"]
    if (not isinstance(target, dict) or proposal["kind"] != "proposed" or target.get("statement") != proposal["statement"]):
        raise ResearchError("research_objective_commitment_mismatch", "Commit exactly the approved proposed statement and scope; a new native ID alone is harmless")
    from .claim_minimums import assess_direction
    minimum = assess_direction(records, artifacts)
    if minimum:
        raise ResearchError("direction_minimum_unmet", "Complete the direction evidence before objective commitment", {"obligations": minimum})
    impact = _current_impact(records, decision) if source_impact is None else source_impact
    validate_source_impact(records, artifacts, dossier, impact)
    if decision.get("gate_version") != 2:
        # Historical tranche authority is unchanged. A new target commitment
        # still needs observed coverage of its current decisive evidence.
        from .claim_minimums import describe_direction
        from .direction_reviews import assess_direction_reviews
        reviews = [strategy.get_record(records, "value_review", identifier) for identifier in decision["payload"]["review_ids"]]
        coverage = assess_direction_reviews(records, artifacts, dossier, reviews, describe_direction(records, artifacts))
        if coverage:
            raise ResearchError("direction_evidence_unassessed", "Both observed reviews must cover the decisive evidence and claim before objective commitment", {"obligations": coverage})
    obligations = _decision_obligations(records, artifacts, decision, "target", source_impact=impact)
    if obligations:
        code = "direction_evidence_unassessed" if any(item["code"] == "direction_evidence_unassessed" for item in obligations) else "research_decision_required"
        raise ResearchError(code, "Resolve the current prospective decision findings before objective commitment", {"obligations": obligations})
    earlier = [saved for saved in records.get("research_commitment", {}).values() if saved["proposal"]["id"] == proposal["id"]]
    if earlier:
        if earlier[0]["objective"] != target:
            raise ResearchError("research_objective_commitment_mismatch", "A proposal is consumed by one exact native objective")
        return [], earlier[0]
    commitment = {"id": target["id"], "objective": target, "proposal": proposal, "decision_id": decision["id"],
                  "decision_digest": decision["digest"], "dossier_id": dossier["id"], "source_snapshot": strategy.source_snapshot(records),
                  "prospective_source_snapshot": dossier["source_snapshot"], "source_impact": impact, "committed_revision": revision}
    return [immutable_record(records, "research_commitment", target["id"], commitment)], commitment


def _intent_budget(records, dossier, unit, requested):
    intent = strategy.get_record(records, "research_intent", dossier["payload"]["intent_id"])
    constraints = [resource for resource in intent["payload"]["resources"] if resource["unit"] == unit and resource["limit"] is not None]
    if not constraints:
        return None
    lineage, consumed = _intent_lineage(records, intent["id"]), 0
    for admission in records.get("execution_admission", {}).values():
        link = admission.get("research_decision") or {}
        prior_decision = records.get("research_decision", {}).get(link.get("id"))
        if prior_decision is None:
            continue
        prior_dossier = records["strategy_dossier"][prior_decision["payload"]["dossier_id"]]
        tranche = prior_dossier["payload"]["tranche"]
        if prior_dossier["payload"]["intent_id"] in lineage and tranche is not None and tranche["limit"]["unit"] == unit:
            consumed += admission["reserved_units"]
    limit = min(resource["limit"] for resource in constraints)
    if consumed + requested > limit:
        raise ResearchError("research_intent_budget_exceeded", "The planned work exceeds the actual authorized resource contract in this same unit",
                            {"unit": unit, "limit": limit, "reserved": consumed, "requested": requested})
    return {"unit": unit, "limit": limit, "reserved": consumed, "requested": requested}


def validate_cycle_decision(records, artifacts, plan_payload, decision_record, *, reserved_units=None,
                            format_only=False):
    """Bind each cycle and resource reservation to the reviewed bounded question."""
    if decision_record is None:
        if strategy.managed_research(records):
            raise ResearchError("research_decision_required", "A managed cycle requires its reviewed decision")
        return None
    dossier = strategy.get_record(records, "strategy_dossier", decision_record["payload"]["dossier_id"])
    candidate = next(candidate for candidate in dossier["payload"]["candidates"] if candidate["id"] == dossier["payload"]["selected_candidate"])
    tranche = dossier["payload"]["tranche"]
    if (decision_record["payload"]["action"] not in ("investigate", "pivot") or tranche is None
            or plan_payload.get("candidate_id") != candidate["id"] or plan_payload.get("decision_id") != decision_record["id"]):
        raise ResearchError("research_cycle_mismatch", "The cycle must identify the actual reviewed candidate and investigation decision")
    question = normalized_text(plan_payload.get("question", ""))
    methods = {normalized_text(plan_payload.get("distinguishing_test", "")), normalized_text(plan_payload.get("strategy", {}).get("mechanism", ""))}
    test = candidate["next_test"]
    direct = question == normalized_text(test["question"]) and normalized_text(test["method"]) in methods
    prerequisite = any(question == normalized_text(item["description"]) and normalized_text(item["exit_condition"]) in methods
                       for item in test["prerequisites"])
    if not direct and not prerequisite:
        raise ResearchError("research_cycle_mismatch", "Execute the deciding test or its explicitly bounded prerequisite, not an unrelated convenient cycle")
    limits = plan_payload.get("resource_limits", {})
    if limits.get("unit") != tranche["limit"]["unit"] or limits.get("max_units", 0) > tranche["limit"]["amount"]:
        raise ResearchError("research_cycle_resource_mismatch", "The cycle must fit the reviewed tranche in the same resource unit")
    tranche_decisions = set()
    for prior in records.get("research_decision", {}).values():
        prior_dossier = records.get("strategy_dossier", {}).get(prior["payload"]["dossier_id"])
        prior_tranche = prior_dossier["payload"]["tranche"] if prior_dossier else None
        if prior_tranche is not None and prior_tranche["id"] == tranche["id"]:
            tranche_decisions.add(prior["id"])
    units = sum(admission["reserved_units"] for admission in records.get("execution_admission", {}).values()
                if (admission.get("research_decision") or {}).get("id") in tranche_decisions)
    if reserved_units is not None:
        strategy.number(reserved_units, "Reserved tranche units", positive=True)
    budget = _intent_budget(records, dossier, limits["unit"], limits.get("max_units", 0) if reserved_units is None else reserved_units)
    if units >= tranche["limit"]["amount"] or (reserved_units is not None and units + reserved_units > tranche["limit"]["amount"]):
        raise ResearchError("research_tranche_exhausted", "The same authorized tranche cannot be reset by a new cycle or plan ID")
    for plan in records.get("cycle_plan", {}).values():
        if (plan.get("research_decision") or {}).get("id") not in tranche_decisions:
            continue
        cycle = records.get("cycle", {}).get(plan["id"], {})
        if cycle.get("status") in ("complete", "failed", "budget_paused"):
            if format_only and plan["id"] == plan_payload["id"]:
                continue
            prior_payload = plan.get("payload", {})
            prior_question = normalized_text(prior_payload.get("question", ""))
            prior_methods = {normalized_text(prior_payload.get("distinguishing_test", "")),
                             normalized_text(prior_payload.get("strategy", {}).get("mechanism", ""))}
            bounded_prerequisite = any(prior_question == normalized_text(item["description"])
                                       and normalized_text(item["exit_condition"]) in prior_methods
                                       for item in test["prerequisites"])
            assessment = records.get("cycle_assessment", {}).get(cycle.get("assessment_id"), {})
            completed_prerequisite = (cycle.get("status") == "complete" and bounded_prerequisite
                                      and assessment.get("assessment", {}).get("complete") is True
                                      and assessment.get("payload", {}).get("cycle_id") == plan["id"]
                                      and all(finding.get("status") == "not_observed"
                                              for finding in assessment.get("payload", {}).get("failures", [])))
            if completed_prerequisite and question != prior_question:
                continue
            raise ResearchError("research_tranche_reassessment_required", "Compare the preceding result or failure with the tranche purpose before another commitment",
                                {"cycle_id": plan["id"], "status": cycle["status"]})
    return {"decision_id": decision_record["id"], "decision_digest": decision_record["digest"], "dossier_id": dossier["id"],
            "candidate_id": candidate["id"], "tranche_id": tranche["id"], "reserved_units": units,
            "limit": tranche["limit"], "prerequisite": prerequisite, "intent_budget": budget}
