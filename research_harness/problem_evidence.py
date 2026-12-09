"""Validate and deliver the exact readings and empirical support a post cites."""

from __future__ import annotations

import copy
from urllib.parse import urlsplit

from .errors import ResearchError
from .evaluation import Evaluation
from .evidence import digest
from .graph import obligation
from .operations import fields, immutable_record, prepared_mutation, strings, text
from .problem_claims import find_current_statement, find_latest, find_value, find_assessment, compute_statement_digest
from .reading import fulltext_coverage, validate_read_evidence

# Records read by describe_binding, including citation validation, current full
# readings and deferrals, admitted computations and delivered native results.
# Full-text captures are embedded in work, with their provenance in source.
BINDING_RECORD_KINDS = (
    "problem_selection", "problem_statement", "problem_openness", "problem_value", "problem_assessment",
    "problem_attempt", "native_attempt", "native_attempt_current", "literature_search", "reading", "work",
    "source", "source_bundle", "bundle_selection", "work_assertion", "alias", "work_family",
    "problem_citation_metadata", "citation_locator", "visual_asset", "visual_asset_selection", "source_deferral",
    "source_deferral_selection", "configuration", "literature_scope", "fulltext_requirement", "search_selection",
    "reference_occurrence", "reference_resolution", "workspace", "execution_admission", "execution_outcome",
    "execution", "cycle_assessment", "problem_formal_check", "native_closure", "native_import_identity",
    "probe", "probe_artifact", "probe_launch", "local_artifact",
)

POST_CITATION_LIMIT = 50

DISPOSITIONS_NOTE = (
    "Each entry holds text submitted as a user instruction and its submitted provenance. reported_by_agent means "
    "that the agent reports the text as the user's words. host or operator records a claim of authentication by "
    "the named actor. The controller checks the form only; it does not verify authorship or whether "
    "authentication occurred. An entry is not a review, and it grants no proof credit. A result_set_aside entry "
    "removes its checkpoint from mandatory acceptance while the disposition is active; a later acceptance ends "
    "that effect and records ended_by_acceptance_id. An objective_ended entry records the end of further "
    "research, not a mathematical resolution. Neither entry determines the current mathematical status: read the "
    "attempt's proof status, obligations and acceptance evidence."
)

# The reviewer reads this note with the problem evidence of a result packet.
INLINE_DELIVERY_NOTE = (
    "Each passage is the exact text of one inspected span of a reading, with the reading id, the inspection index and "
    "the offsets of the span in the source text. An inspection that covers the complete text is listed in its reading "
    "with whole_text true and is not repeated as a passage. Full texts, including those that a material objection "
    "names by reference, are not attached in this turn; request a held full text with source_requests by its "
    "version_id. Cite a delivered record by copying its cite object, which names the record by kind and id. "
    "A source link is citable only for a full text that a source request delivered to you. "
    "This review is verified only when it calls no tool, so a held text is obtained only through a source request.")


def collect_binding_record_kinds(records):
    """Include the unrestricted record kinds cited by the current self-assessment."""
    assessment = find_assessment(records)
    account_kinds = set()
    value = find_value(records)
    from .problem_accounts import read_account_delivery_version
    delivery_version = read_account_delivery_version(value or {})
    if value is not None and "accounts" in value:
        account_kinds.update(("cycle_plan", "forming_call", "form_outcome", "problem_candidate"))
        if value.get("accounts_version") == 2:
            account_kinds.add("probe_intent")
        account_kinds.update(reference["record_kind"] for entry in value["accounts"]["refuted_conjectures"]
                             for reference in entry["sources"] if reference.get("kind") == "record"
                             and (delivery_version == 1 or "origin" not in reference))
        if delivery_version == 2 and records.get("problem_forming_import"):
            account_kinds.add("problem_forming_import")
        # The renderer must load these kinds before account selection can read them.
        # A loaded kind may be empty; missing referenced IDs still fail selection.
        if delivery_version == 2 and account_kinds <= records.keys():
            from .problem_accounts import describe_account_records
            from .problem_account_derivations import describe_account_derivations
            from .strategy import evidence_fields
            selected = describe_account_records(records, value["accounts"], describe_account_derivations(records, value),
                                                accounts_version=value.get("accounts_version", 1))
            for row in selected:
                if row["cite"]["record_kind"] != "forming_call":
                    continue
                call = row["record"]
                grounds = call["question"]["places"] + call["inputs"]
                grounds += [ground for form in call["forms"] for ground in form["grounds"]]
                for ground in grounds:
                    for reference in ground["evidence"]:
                        evidence_fields(reference)
                        if reference.get("kind") == "record" and "origin" not in reference:
                            account_kinds.add(reference["record_kind"])
    return set(BINDING_RECORD_KINDS) | account_kinds | {
        reference["record_kind"] for item in (assessment or {}).get("items", {}).values()
        for reference in item["evidence"] if reference.get("kind") == "record"}


def list_value_sections(value):
    # motivation and current_state, and changes_if_resolved when the value record holds it.
    if "changes_if_resolved" in value:
        return ("motivation", "changes_if_resolved", "current_state")
    return ("motivation", "current_state")


def collect_value_items(value):
    if value is None:
        return []
    if "accounts" in value:
        from .problem_accounts import collect_account_evidence
        evidence = collect_account_evidence(value["accounts"])
        evidence.extend(item for section in list_value_sections(value) for paragraph in value[section]
                        for item in paragraph["evidence"] if item["kind"] == "reading")
        return list({digest(item): item for item in evidence}.values())
    return [item for section in list_value_sections(value) for paragraph in value.get(section, [])
            for item in paragraph["evidence"]]


def validate_reading(records, artifacts, item):
    artifacts = Evaluation.of(records, artifacts)
    fields(item, ("kind", "version_id", "reading_id"))
    reading = records.get("reading", {}).get(item["reading_id"])
    from .source_deferrals import assess_deferrals
    deferred = any(row["version_id"] == item["version_id"] and row["status"] in {"active", "stale"}
                   for row in assess_deferrals(records, artifacts))
    if (reading is None or reading["version_id"] != item["version_id"] or reading["depth"] != "fulltext" or deferred):
        raise ResearchError("problem_value_reading_missing", "Read the exact cited work in full; a deferral gives no evidence credit", item)
    bundle = records.get("source_bundle", {}).get(reading.get("bundle_id"))
    if bundle is None or not fulltext_coverage(records, artifacts, item["version_id"])["complete"]:
        raise ResearchError("problem_value_reading_missing", "Complete the current work's required source units", item)
    target = {"id": item["version_id"], "sha256": bundle["original_sha256"]}
    eligible = frozenset((reading["id"],))
    if not fulltext_coverage(records, artifacts, item["version_id"], target=target, eligible_reading_ids=eligible)["complete"]:
        raise ResearchError("problem_value_reading_missing", "Complete the cited reading's required source units", item)
    for inspection in reading["inspections"]:
        validate_read_evidence(records, artifacts, inspection["link"], target=target, eligible_reading_ids=eligible)
    return reading


def validate_formal_request(value):
    if value is None:
        return
    fields(value, ("claim", "required_deliverables"))
    claim = value["claim"]
    fields(claim, ("statement", "quantifiers", "assumption_ids", "proof_policy", "scope"))
    for key in ("statement", "quantifiers"):
        text(claim[key], "Native claim " + key)
    strings(claim["assumption_ids"], "Native assumption IDs")
    if claim["proof_policy"] not in {"certificate", "lean-kernel"}:
        raise ResearchError("invalid_input", "Requested formal support requires certificate or lean-kernel policy")
    scope = claim["scope"]
    if not isinstance(scope, dict):
        raise ResearchError("invalid_input", "Native scope must be an object")
    if scope.get("kind") == "named":
        fields(scope, ("kind", "name"))
        text(scope["name"], "Native scope name")
    elif scope.get("kind") == "case_ids":
        fields(scope, ("kind", "case_ids"))
        strings(scope["case_ids"], "Native cases", nonempty=True)
    elif scope.get("kind") == "integer_interval":
        fields(scope, ("kind", "lower", "upper", "lower_inclusive", "upper_inclusive"))
        if (type(scope["lower"]) is not int or type(scope["upper"]) is not int
                or type(scope["lower_inclusive"]) is not bool or type(scope["upper_inclusive"]) is not bool
                or scope["lower"] + (not scope["lower_inclusive"]) > scope["upper"] - (not scope["upper_inclusive"])):
            raise ResearchError("invalid_input", "Native integer scope must be nonempty with explicit endpoint flags")
    else:
        raise ResearchError("invalid_input", "Use a valid native claim scope")
    strings(value["required_deliverables"], "Requested native deliverables")


def validate_computation(records, artifacts, item, *, recorded_revision=None):
    fields(item, ("kind", "execution_id", "output_id", "formal_check"))
    validate_formal_request(item["formal_check"])
    affected = {"execution_id": item["execution_id"], "output_id": item["output_id"]}

    def raise_missing_computation(part):
        raise ResearchError("problem_value_computation_missing", "Cited empirical support requires its " + part, affected)

    execution = records.get("execution", {}).get(item["execution_id"])
    if execution is None:
        raise_missing_computation("execution")
    payload = execution["payload"]
    origin = payload["origin"]
    admission = records.get("execution_admission", {}).get(origin.get("admission_id"))
    outcome = records.get("execution_outcome", {}).get(origin.get("admission_id"))
    if admission is None or outcome is None or outcome["execution_id"] != item["execution_id"]:
        raise_missing_computation("admission and reconciled outcome")
    output = next((row for row in payload["outputs"] if row["id"] == item["output_id"]), None)
    if output is None or payload["status"] != "completed":
        raise_missing_computation("completed output")
    from .probe_provenance import find_probe_artifact_origins
    if find_probe_artifact_origins(records, [output["artifact"]], artifacts=artifacts):
        raise ResearchError("exploratory_evidence", "Probe-origin bytes cannot support a problem claim", affected)
    artifacts.read(output["artifact"])
    assessments = sorted((row for row in records.get("cycle_assessment", {}).values()
                          if recorded_revision is None or row["assessed_revision"] <= recorded_revision),
                         key=lambda row: row["assessed_revision"], reverse=True)
    for assessment in assessments:
        report = assessment["assessment"]
        result_references = {digest(reference) for reference in assessment["payload"]["result"]["evidence"]}
        own = [row for row in report["evidence"] if row.get("cycle_id") == payload["cycle_id"]
               and row.get("requirement_kind") == "result" and row.get("reference", {}).get("execution_id") == item["execution_id"]
               and row["reference"].get("output_id") == item["output_id"] and digest(row["reference"]) in result_references]
        if not own or item["execution_id"] not in assessment["payload"]["execution_ids"]:
            continue
        # A stored assessment can contain several results. Its aggregate
        # unbound-validation finding does not identify the affected output.
        # Recover that binding from the assessment's own delivered references
        # and immutable execution inputs, without reassessing current science.
        evidence = {digest(row["reference"]): row for row in report["evidence"]}
        validated_requirements = set()
        validated = False
        for check in assessment["payload"]["validity_checks"]:
            if check["status"] != "passed":
                continue
            for reference in check["evidence"]:
                validation = evidence.get(digest(reference), {})
                if validation.get("requirement_kind") != "validation" or validation.get("status") != "completed":
                    continue
                checked_run = records["execution"][reference["execution_id"]]["payload"]
                inputs = (checked_run["command"] or {}).get("inputs", [])
                if reference["execution_id"] == item["execution_id"] or output["artifact"] in inputs:
                    validated = True
                    if validation["cycle_id"] == payload["cycle_id"]:
                        validated_requirements.add(validation["requirement_id"])
        blocked = []
        validity_codes = {row["code"] for row in report.get("prerequisites", {}).get("validity", [])}
        validity_codes.update({"validity_evidence_unbound", "required_validation_unverified", "validity_unresolved"})
        for pending in report["obligations"]:
            code = pending["code"]
            relevant_result = (pending.get("execution_id", item["execution_id"]) == item["execution_id"]
                               and pending.get("output_id", item["output_id"]) == item["output_id"])
            if code == "validity_evidence_unbound" and "execution_id" not in pending and "output_id" not in pending:
                relevant_result = not validated
            if code == "required_validation_unverified" and relevant_result:
                relevant_result = not set(pending.get("requirement_ids", [])) <= validated_requirements
            if code in {"required_result_unverified", "required_evidence_missing"} and relevant_result:
                relevant_result = bool(set(pending.get("requirement_ids", [])) & {row["requirement_id"] for row in own})
            if code == "result_execution_incomplete" and relevant_result:
                relevant_result = any(row["status"] != "completed" for row in own)
            if code == "execution_coverage_missing" and relevant_result:
                relevant_result = item["execution_id"] not in assessment["payload"]["execution_ids"]
            if code == "validity_unresolved" and relevant_result:
                check = next((row for row in assessment["payload"]["validity_checks"]
                              if row["id"] == pending.get("check_id")), None)
                result_references = [] if check is None else [reference for reference in check["evidence"]
                                                              if reference.get("kind") == "result"]
                relevant_result = not result_references
                for reference in result_references:
                    checked_run = records["execution"][reference["execution_id"]]["payload"]
                    inputs = (checked_run["command"] or {}).get("inputs", [])
                    if reference["execution_id"] == item["execution_id"] or output["artifact"] in inputs:
                        relevant_result = True
            if ((code in validity_codes and relevant_result)
                    or (code in {"resource_limit_exceeded", "execution_pending"}
                        and pending.get("admission_id", admission["id"]) == admission["id"])):
                blocked.append(pending)
        if blocked:
            raise ResearchError("problem_value_computation_missing", "Resolve this execution's recorded validity or resource obligations",
                                dict(affected, assessment_id=assessment["id"], obligations=blocked))
        for row in payload["outputs"]:
            artifacts.read(row["artifact"])
        return {"execution_id": item["execution_id"], "output_id": item["output_id"], "admission": admission,
                "execution": execution, "assessment": assessment, "outputs": payload["outputs"],
                "validations": assessment["payload"]["validity_checks"]}
    raise_missing_computation("assessment listing this result")


def validate_result(records, item):
    """Validate either result reference and return only its recorded acceptance.

    A delivered objective supports its accepted conclusion; its purpose does not
    establish any relation to the current problem statement.
    """
    from .problem_attempt import find_attempt, find_latest_native_attempt, validate_attempt_extension, validate_extension_reason
    if isinstance(item, dict) and "native_attempt_digest" in item:
        fields(item, ("kind", "native_attempt_digest", "acceptance_id", "purpose", "extension_reason"))
        text(item["native_attempt_digest"], "Native attempt digest")
        text(item["acceptance_id"], "Result acceptance ID")
        text(item["purpose"], "The purpose of the cited objective (the form or the relation that it is for)")
        reason = validate_extension_reason(item["extension_reason"])
        identifier = item["native_attempt_digest"]
        native = records.get("native_attempt", {}).get(identifier)
        latest_digest = None if native is None else find_latest_native_attempt(records, native)[0]
        if latest_digest is None:
            raise ResearchError("problem_result_unbound",
                                "Deliver the objective into this problem store before you cite its result: its "
                                "math-solver proposal sets review_workspace to this workspace, and search "
                                "deliver-attempt returns the native_attempt_digest to cite",
                                {"native_attempt_digest": identifier})
        if identifier != latest_digest:
            raise ResearchError("problem_result_superseded",
                                "Cite latest_native_attempt_digest, the latest delivered snapshot of this objective; a "
                                "recorded value that cites the earlier snapshot needs a new problem-value record",
                                {"native_attempt_digest": identifier, "latest_native_attempt_digest": latest_digest})
        acceptance = next((row for row in native["acceptances"] if row["id"] == item["acceptance_id"]), None)
        if (acceptance is None or acceptance["status"] != "accepted"
                or acceptance["outcome"] not in ("proof", "reduction", "obstruction", "counterexample")):
            raise ResearchError("problem_result_missing",
                                "Cite an acceptance of this snapshot with status accepted and outcome proof, "
                                "reduction, obstruction or counterexample; acceptance_id names none",
                                {"native_attempt_digest": identifier, "acceptance_id": item["acceptance_id"]})
        validate_attempt_extension(native["totals"], reason, code="problem_result_extension_unexplained")
        return acceptance
    fields(item, ("kind", "attempt_id", "acceptance_id"))
    text(item["attempt_id"], "Result attempt ID")
    text(item["acceptance_id"], "Result acceptance ID")
    attempt, statement = find_attempt(records), find_current_statement(records)
    affected = {key: item[key] for key in ("attempt_id", "acceptance_id")}
    if (attempt is not None and statement is not None and attempt["id"] == item["attempt_id"]
            and attempt["statement_id"] == statement["id"] and attempt["kind"] == "solver"):
        native = records.get("native_attempt", {}).get(attempt["solver"]["native_attempt_digest"])
        if native is not None:
            acceptance = next((row for row in native["acceptances"] if row["id"] == item["acceptance_id"]), None)
            if (acceptance is not None and acceptance["status"] == "accepted"
                    and acceptance["outcome"] in ("proof", "reduction", "obstruction")):
                return acceptance
    raise ResearchError("problem_value_result_missing", "Cite an accepted mathematical result of the current solver attempt", affected)


def collect_results(records):
    from .problem_attempt import find_current_attempt
    attempt = find_current_attempt(records)
    value = find_value(records)
    references = {}
    for item in collect_value_items(value):
        if item["kind"] != "result":
            continue
        if "native_attempt_digest" in item:
            key = ("objective", digest(item))
        elif attempt is not None:
            key = ("attempt", item["attempt_id"], item["acceptance_id"])
        else:
            # Historical attempt results disappear with their current attempt.
            continue
        references[key] = item
    results, pending = [], {}
    for _, item in sorted(references.items()):
        try:
            acceptance = validate_result(records, item)
        except ResearchError as error:
            if error.code != "problem_result_superseded":
                raise
            if "accounts" not in value:
                # Stored values keep the A5 repair; accounts use their currency below.
                finding = obligation(error.code, error.message, **error.details)
                pending[digest(finding)] = finding
        else:
            results.append((item, acceptance))
    if value is not None and "accounts" in value:
        from .problem_account_derivations import assess_account_currency
        return results, assess_account_currency(records, value)
    return results, list(pending.values())


def describe_result(records, item, acceptance, *, binding=False):
    if "native_attempt_digest" in item:
        result = {key: item[key] for key in ("native_attempt_digest", "acceptance_id", "purpose", "extension_reason")}
        native = records["native_attempt"][item["native_attempt_digest"]]
        result["objective_claim"] = native["contract"]["original_claim"]
    else:
        result = {key: item[key] for key in ("attempt_id", "acceptance_id")}
        if binding:
            return dict(result, digest=digest(acceptance))
        native = records["native_attempt"][records["problem_attempt"][item["attempt_id"]]["solver"]["native_attempt_digest"]]
    checkpoint = next(row for row in native["checkpoints"] if row["id"] == acceptance["checkpoint_id"])
    result["claim"] = checkpoint["claim"]
    return (dict(result, digest=digest(acceptance)) if binding else
            dict(result, outcome=acceptance["outcome"], standard=acceptance["standard"]))


def validate_value(records, artifacts, value):
    if "accounts" in value:
        from .problem_accounts import collect_entries, validate_accounts, validate_paragraph
        from .strategy import items
        accounts = validate_accounts(records, artifacts, value)
        # A value record that holds changes_if_resolved is one of 0.91.6 or later, which also holds places.
        if "changes_if_resolved" in value and not accounts.get("places"):
            raise ResearchError("problem_places_required",
                                "The accounts of a new value record hold places, with at least one entry. Add "
                                "accounts.places with one entry for each work in which the statement arises. If no work "
                                "read states the statement, needs it or stops at it, enter one place with the role "
                                "continues")
        entries = {entry["id"]: entry for entry in collect_entries(accounts)}
        for section in list_value_sections(value):
            for paragraph in items(value[section], "Value paragraphs", nonempty=True, code="invalid_input"):
                validate_paragraph(records, artifacts, paragraph, entries)
        if "changes_if_resolved" in value:
            places = {entry["id"] for entry in accounts["places"]}
            for section in ("motivation", "changes_if_resolved"):
                if not any(reference["kind"] == "account" and reference["id"] in places
                           for paragraph in value[section] for reference in paragraph["evidence"]):
                    raise ResearchError("problem_value_place_uncited",
                                        "No paragraph of this section cites a place. At least one paragraph of "
                                        "motivation and at least one of changes_if_resolved cite an entry of "
                                        "accounts.places, as {kind: account, id}. In motivation, add the citation to the "
                                        "paragraph that states the line of results that leads to the statement. In "
                                        "changes_if_resolved, add it to the paragraph that says what an answer decides or "
                                        "supplies for that work", {"section": section})
        return dict(value, accounts=accounts)
    for section in list_value_sections(value):
        paragraphs = value[section]
        if not isinstance(paragraphs, list) or not paragraphs:
            raise ResearchError("invalid_input", "Record nonempty paragraphs for " + section)
        for paragraph in paragraphs:
            fields(paragraph, ("text", "evidence"))
            text(paragraph["text"], "Problem value paragraph")
            if not isinstance(paragraph["evidence"], list) or not paragraph["evidence"]:
                raise ResearchError("invalid_input", "Every value paragraph requires evidence")
            for item in paragraph["evidence"]:
                if not isinstance(item, dict) or item.get("kind") not in {"reading", "computation", "result"}:
                    raise ResearchError("invalid_input", "Use a full reading, admitted assessed computation or accepted mathematical result")
                if item["kind"] == "reading":
                    validate_reading(records, artifacts, item)
                elif item["kind"] == "computation":
                    validate_computation(records, artifacts, item, recorded_revision=value.get("recorded_revision"))
                else:
                    validate_result(records, item)


def bind_formal_check(records, artifacts, payload):
    fields(payload["evidence"], ("execution_id", "output_id"), code="problem_formal_check_unbound")
    evidence = payload["evidence"]
    native = records.get("native_closure", {}).get(payload["native_closure_digest"])
    if native is None:
        raise ResearchError("problem_formal_check_unbound", "Bind the current requested support to a closure delivered in this store", evidence)
    closure, contract = native["closure"], native["contract"]
    subject, audit = closure["subject"], closure["audit"]
    delivered = {row["requirement"] for row in subject["deliverables"]}
    candidates = [item for item in collect_value_items(find_value(records))
                  if item["kind"] == "computation" and all(item[key] == evidence[key] for key in evidence)
                  and item["formal_check"] is not None and item["formal_check"]["claim"] == contract["original_claim"]
                  and set(item["formal_check"]["required_deliverables"]) <= set(contract["required_deliverables"]) & delivered]
    if not candidates:
        raise ResearchError("problem_formal_check_unbound", "The native completion must establish a current requested support claim", evidence)
    unbound = [item for item in candidates if not any(record["evidence"] == evidence and record["formal_check"] == item["formal_check"]
               for record in records.get("problem_formal_check", {}).values())]
    item = (unbound or candidates)[0]
    request = item["formal_check"]
    if (digest(closure) != payload["native_closure_digest"] or subject["contract_digest"] != digest(contract)
            or contract["original_claim"] != request["claim"] or contract["proof_policy"] != request["claim"]["proof_policy"]
            or not set(request["required_deliverables"]) <= set(contract["required_deliverables"]) & delivered
            or subject["outcome"] != "proof" or audit["subject_digest"] != digest(subject)
            or audit["acceptance_ids"] != subject["acceptance_ids"] or audit["evidence_digests"] != subject["evidence_digests"]):
        raise ResearchError("problem_formal_check_unbound", "The native completion must establish the exact requested claim, policy and deliverables", evidence)
    return {"evidence": evidence, "formal_check": request, "native_closure_digest": payload["native_closure_digest"],
            "contract_digest": digest(contract)}


def find_formal_checks(records):
    items = collect_value_items(find_value(records))
    return [record for record in records.get("problem_formal_check", {}).values()
            if any(item["kind"] == "computation" and item["formal_check"] == record["formal_check"]
                   and all(item[key] == record["evidence"][key] for key in record["evidence"]) for item in items)]


def assess_formal_checks(records):
    current = find_formal_checks(records)
    pending = []
    for item in collect_value_items(find_value(records)):
        if item["kind"] != "computation" or item["formal_check"] is None:
            continue
        evidence = {key: item[key] for key in ("execution_id", "output_id")}
        if not any(record["evidence"] == evidence and record["formal_check"] == item["formal_check"] for record in current):
            earlier = [r for r in records.get("problem_formal_check", {}).values() if r["evidence"] == evidence and r not in current]
            pending.append(obligation("problem_formal_check_stale" if earlier else "problem_formal_check_missing",
                "Bind and deliver native completion of this exact requested support.", formal_check_digest=digest(item["formal_check"]), **evidence))
    # A changed request on current cited support needs rebinding. Historical
    # support that the current value no longer cites creates no post obligation.
    for record in records.get("problem_formal_check", {}).values():
        cited = any(item["kind"] == "computation" and all(item[key] == record["evidence"][key] for key in record["evidence"])
                    for item in collect_value_items(find_value(records)))
        if (cited and record not in current and not any(row["evidence"] == record["evidence"] for row in current)
                and not any(p.get("execution_id") == record["evidence"]["execution_id"]
                                             and p.get("output_id") == record["evidence"]["output_id"] for p in pending)):
            pending.append(obligation("problem_formal_check_stale", "Reassess the removed or changed formal support.",
                                      formal_check_id=record["id"], **record["evidence"]))
    return pending


def resolve_assessment_record(records, item, reference):
    fields(reference, ("kind", "record_kind", "id", "digest"), code="invalid_strategy")
    text(reference["record_kind"], "Evidence record kind", code="invalid_strategy")
    text(reference["id"], reference["record_kind"] + " ID", code="strategy_reference_missing")
    affected = {key: reference[key] for key in ("record_kind", "id")}
    record = records.get(reference["record_kind"], {}).get(reference["id"])
    if record is None or digest(record) != reference["digest"]:
        raise ResearchError("problem_assessment_evidence_missing",
                            "Deliver the exact record cited by this assessment", dict(item=item, **affected))
    return record


def resolve_assessment_evidence(records):
    from .problem_rubric import (ADMISSION_ITEMS_BEFORE_A7, ITEMS, NON_ADMISSION_ITEMS,
                                validate_grades, was_graded_before_a7)
    assessment, statement = find_assessment(records), find_current_statement(records)
    if assessment is None or statement is None or assessment["statement_id"] != statement["id"]:
        return []
    validate_grades(assessment["grades"], allow_previous=True)
    seen, resolved = set(), []
    items = (ADMISSION_ITEMS_BEFORE_A7 + NON_ADMISSION_ITEMS
             if was_graded_before_a7(assessment["grades"]) else ITEMS)
    for item in items:
        for reference in assessment["items"][item]["evidence"]:
            identity = digest(reference)
            if identity in seen:
                continue
            seen.add(identity)
            if reference.get("kind") == "record":
                record = resolve_assessment_record(records, item, reference)
                resolved.append(dict(reference, record=record))
            elif reference.get("kind") == "source":
                link = reference["link"]
                readings = [identifier for identifier, reading in sorted(records.get("reading", {}).items())
                            if reading["depth"] == "fulltext" and (reading["version_id"] == link["version_id"]
                                or any(inspection["link"] == link for inspection in reading["inspections"]))]
                if not readings:
                    raise ResearchError("problem_assessment_evidence_missing",
                                        "Deliver full readings of the source cited by this assessment", {"item": item, "link": link})
                resolved.append(dict(reference, reading_ids=readings))
            else:
                resolved.append(reference)
    return resolved


def collect_readings(records):
    from .problem_attempt import find_attempt
    openness = find_latest(records, "problem_openness")
    minimum = (openness or {}).get("minimum") or {}
    digests = set(minimum.get("reading_digests", []))
    identifiers = {item["reading_id"] for item in collect_value_items(find_value(records)) if item["kind"] == "reading"}
    for reference in resolve_assessment_evidence(records):
        if reference.get("kind") == "source":
            identifiers.update(reference["reading_ids"])
    attempt, statement = find_attempt(records), find_current_statement(records)
    if (attempt is not None and statement is not None and attempt["statement_id"] == statement["id"]
            and attempt["kind"] == "literature"):
        identifiers.update(row["reading_id"] for row in attempt["literature"]["readings"])
    return [row for identifier, row in sorted(records.get("reading", {}).items())
            if identifier in identifiers or digest(row) in digests]


def find_required_locator_url(work):
    """The only URL that problem-citation-locator takes for work: the URL of a URL work, None for another work."""
    return work["id"][4:] if work["id"].startswith("url:") else None


def has_correctable_locator(records, reading):
    """Whether a locator that problem-citation-locator takes for this reading, and that passes the post field rule,
    is the locator of its citation: the work has no DOI, no arXiv id and no HTTPS unit URL, which come first."""
    from .exactory_api import validate_post_citation_field
    work = records["work"][reading["version_id"]]
    bundle = records.get("source_bundle", {}).get(reading.get("bundle_id"))
    if find_citation_locator(work, (bundle or {}).get("units", []), citation_policy="legacy") is not None:
        return False
    required = find_required_locator_url(work)
    try:
        if required is not None:
            validate_post_citation_field("locator", required)
    except ResearchError:
        return False
    return True


def validate_citation_locator(records, artifacts, value):
    """Authenticate a location against its exact reading and retained HTTP original."""
    code = "problem_citation_locator_unbound"
    fields(value, ("id", "version_id", "reading_id", "original_sha256", "url", "source_id"),
           ("reading_digest", "source_digest", "recorded_revision"), code=code)
    for key in ("id", "version_id", "reading_id", "original_sha256", "url", "source_id"):
        text(value[key], "Citation locator " + key, code=code)
    try:
        location = urlsplit(value["url"])
        valid_url = (location.scheme == "https" and location.hostname and location.port != 0
                     and not location.username and not location.password and not location.fragment
                     and not any(character.isspace() for character in value["url"]))
    except ValueError:
        valid_url = False
    reading = records.get("reading", {}).get(value["reading_id"])
    work = records.get("work", {}).get(value["version_id"])
    source = records.get("source", {}).get(value["source_id"])
    bundle = records.get("source_bundle", {}).get((reading or {}).get("bundle_id"))
    if (not valid_url or reading is None or work is None
            or reading["version_id"] != value["version_id"] or bundle is None
            or bundle["original_sha256"] != value["original_sha256"]
            or source is None or source.get("url") != value["url"]
            or source.get("status") != "captured" or source.get("response_complete") is not True
            or source.get("origin_verified") is not True
            or (source.get("response") or {}).get("sha256") != value["original_sha256"]
            or find_required_locator_url(work) not in (None, value["url"])
            or not any(capture.get("source_id") == value["source_id"]
                       and (capture.get("original") or {}).get("sha256") == value["original_sha256"]
                       for capture in work.get("fulltexts", []))):
        raise ResearchError(code, "Bind an HTTPS capture of the exact original, version and reading")
    artifacts.read(source["response"])
    validate_reading(records, artifacts, {"kind": "reading", "version_id": value["version_id"],
                                         "reading_id": reading["id"]})
    provenance = {"reading_digest": digest(reading), "source_digest": digest(source)}
    if any(key in value and value[key] != expected for key, expected in provenance.items()):
        raise ResearchError(code, "The reading or location provenance changed")
    return provenance


def validate_citation_write_field(field, value, scope):
    """Apply the post field rule and identify the command that corrects it."""
    from .exactory_api import validate_post_citation_field
    try:
        validate_post_citation_field(field, value)
    except ResearchError as error:
        if field == "locator":
            command = "problem-citation-locator"
            keys = ("version_id", "reading_id")
            chooses = ["id", "original_sha256", "url", "source_id"]
        else:
            command = "problem-citation-metadata"
            keys = ("version_id",)
            chooses = ["id", "title", "authors", "evidence"]
        payload = {key: scope[key] for key in keys if isinstance(scope.get(key), str)}
        error.details["step"] = dict(command=command, payload=payload, chooses=chooses, prerequisites=[])
        raise


def record_citation_locator(store, payload, *, expected_revision, request_id):
    """Append location metadata without replacing a reading or its bundle."""
    artifacts = store.build_artifact_store()

    def prepare(records, value):
        url = value.get("url")
        if isinstance(url, str) and url.strip():
            validate_citation_write_field("locator", url, value)
        provenance = validate_citation_locator(records, artifacts, value)
        saved = records.get("citation_locator", {}).get(value["id"])
        record = dict(value, **provenance,
                      recorded_revision=saved["recorded_revision"] if saved else expected_revision + 1)
        return [immutable_record(records, "citation_locator", value["id"], record)], record

    return prepared_mutation(store, "literature.citation_locator", payload, prepare,
                             expected_revision=expected_revision, request_id=request_id)


def find_reading_locator(records, artifacts, reading):
    record = max((row for row in records.get("citation_locator", {}).values()
                  if row["reading_id"] == reading["id"]),
                 key=lambda row: (row["recorded_revision"], row["id"]), default=None)
    if record is not None:
        validate_citation_locator(records, artifacts, record)
    return record


def find_citation_locator(work, units, *, named_version=None, citation_policy="edition-bound-v1"):
    """Select the exact edition's locator, or preserve historical DOI priority under legacy."""
    from .problem_citation_editions import EDITION_CITATION_POLICY, require_citation_policy
    require_citation_policy(citation_policy)
    if citation_policy == EDITION_CITATION_POLICY:
        from .bundle_citation_diagnostics import is_https_locator
        if work["id"].startswith(("doi:", "arxiv:")):
            return work["id"].split(":", 1)[1]
        return next((unit["url"] for unit in units if is_https_locator(unit.get("url"))), None)
    if named_version is not None and named_version.startswith(("doi:", "arxiv:")):
        return named_version.split(":", 1)[1]
    identifiers = [work["id"], *work.get("aliases", [])]
    locator = next((item[4:] for item in identifiers if item.startswith("doi:")), None)
    locator = locator or next((item[6:] for item in identifiers if item.startswith("arxiv:")), None)
    return locator or next((unit["url"] for unit in units
                            if isinstance(unit.get("url"), str) and unit["url"].startswith("https://")), None)


def group_citation_readings(records, readings, *, citation_policy="legacy"):
    from .problem_citation_editions import EDITION_CITATION_POLICY, require_citation_policy
    require_citation_policy(citation_policy)
    if citation_policy == EDITION_CITATION_POLICY:
        exact = {}
        for reading in readings:
            exact.setdefault(reading["version_id"], []).append(reading)
        return list(exact.values())
    from .identities import family_id, resolve_arxiv_family
    families, arxiv_works, groups = {}, {}, []
    for reading in readings:
        version = reading["version_id"]
        work = records["work"][version]
        family = family_id(version)
        if family in families:
            families[family].append(reading)
            continue
        author_names = [a if isinstance(a, str) else a.get("name", "") for a in work.get("authors", [])]
        normalized_authors = tuple(" ".join(name.split()).casefold() for name in author_names)
        identifiers = [work["id"], *work.get("aliases", [])]
        arxiv_families = set(map(resolve_arxiv_family, identifiers)) - {None}
        linkable_families = {resolve_arxiv_family(identifier) for identifier in identifiers
                             if identifier == work["id"] or identifier.startswith("doi:")} - {None}
        # Every alias exposes conflicts, but only the work id or a DOI alias can establish the link.
        # A work known by its arXiv id and one known by its DataCite DOI are cited once when their authors agree.
        arxiv_work_key = (next(iter(arxiv_families)), normalized_authors) if (
            len(arxiv_families) == 1 and linkable_families and normalized_authors and all(normalized_authors)) else None
        group = arxiv_works.get(arxiv_work_key) if arxiv_work_key is not None else None
        if group is None:
            group = []
            groups.append(group)
            if arxiv_work_key is not None:
                arxiv_works[arxiv_work_key] = group
        families[family] = group
        group.append(reading)
    return groups


def select_citation_readings(records, readings, *, citation_policy="legacy"):
    return [group[0] for group in group_citation_readings(records, readings, citation_policy=citation_policy)]


def compose_citations(records, artifacts, readings, *, use_registry=True, named_versions=(), citation_policy="legacy"):
    from .problem_citation_editions import (EDITION_CITATION_POLICY, require_citation_policy,
        resolve_citation_identity, describe_citation_diagnostics)
    require_citation_policy(citation_policy)
    if citation_policy == EDITION_CITATION_POLICY:
        from .problem_citation_metadata import compose_citation
        artifacts = Evaluation.of(records, artifacts)
        identities = [resolve_citation_identity(records, artifacts, reading,
            named_version=reading["version_id"] if reading["version_id"] in named_versions else None) for reading in readings]
        composed = [compose_citation(records, artifacts, records["work"][identity["selected"]["version_id"]], identity["locator"],
            use_registry=use_registry, citation_policy=citation_policy, identity=identity) for identity in identities]
        return dict(citations=[row["citation"] for row in composed], references=[row["reference"] for row in composed],
            missing_registry_citations=[row["fallback"] for row in composed if row["fallback"] is not None],
            citation_bindings=[dict(identity, reference_index=index) for index, identity in enumerate(identities, 1)],
            citation_diagnostics=describe_citation_diagnostics(records, identities))
    from .problem_citation_metadata import compose_citation
    composed = []
    for reading in readings:
        version = reading["version_id"]
        work = records["work"][version]
        bundle = records.get("source_bundle", {}).get(reading.get("bundle_id"))
        location = find_reading_locator(records, artifacts, reading)
        locator = find_citation_locator(work, (bundle or {}).get("units", []),
                                       named_version=version if use_registry and version in named_versions else None,
                                       citation_policy="legacy")
        if locator is None and location is not None:
            locator = location["url"]
        if locator is None:
            raise ResearchError("problem_citation_locator_missing", "Record a DOI, arXiv id or HTTPS locator for the read source",
                                {"version_id": version, "reading_id": reading["id"]})
        composed.append(compose_citation(records, artifacts, work, locator, use_registry=use_registry))
    return {"citations": [row["citation"] for row in composed],
            "references": [row["reference"] for row in composed],
            "missing_registry_citations": [row["fallback"] for row in composed if row["fallback"] is not None]}


def project_citations(records, artifacts, *, for_lookup=False, readings=None, use_registry=True, citation_policy="legacy"):
    selected = select_citation_readings(records, collect_readings(records) if readings is None else readings,
                                        citation_policy=citation_policy)
    projected = compose_citations(records, artifacts, selected, use_registry=use_registry, citation_policy=citation_policy)
    return projected["references" if for_lookup else "citations"]


def validate_override_citation_spec(spec):
    """Validate the optional export payload once, before composing any files."""
    from .identities import normalize_identifier
    fields(spec, (), ("citations",))
    options = spec.get("citations", {})
    fields(options, (), ("versions", "first"))
    first = strings(options.get("first", []), "Works to cite first")
    versions = options.get("versions", [])
    if not isinstance(versions, list):
        raise ResearchError("invalid_input", "Citation versions must be an array of work_id and version_id objects")
    for entry in versions:
        fields(entry, ("work_id", "version_id"))
    try:
        return {"first": [normalize_identifier(identifier) for identifier in first],
                "versions": [{key: normalize_identifier(entry[key]) for key in ("work_id", "version_id")}
                             for entry in versions]}
    except ResearchError as error:
        raise ResearchError("invalid_input", "Name citation works and versions by their registry identifiers", error.details)


def collect_override_readings(records, artifacts, *, citation_policy="legacy"):
    """Extend the ordinary citation readings only for searches of today's formulations."""
    from .identities import find_work_family_link
    from .openness_minimum import find_material_searches
    from .operations import timestamp
    from .problem_attempt import find_attempt
    artifacts = Evaluation.of(records, artifacts)
    from .problem_citation_editions import EDITION_CITATION_POLICY, require_citation_policy
    from .identities import family_id, version_of
    require_citation_policy(citation_policy)
    eligible = {}

    def has_complete_reading(reading):
        identifier = reading["id"]
        if identifier not in eligible:
            try:
                validate_reading(records, artifacts, dict(kind="reading", version_id=reading["version_id"],
                                                          reading_id=identifier))
            except ResearchError as error:
                if error.code != "problem_value_reading_missing":
                    raise
                eligible[identifier] = False
            else:
                eligible[identifier] = True
        return eligible[identifier]

    ordinary = [row for row in collect_readings(records) if has_complete_reading(row)]
    readings = {row["id"]: row for row in ordinary}
    origins = {"value": {item["reading_id"] for item in collect_value_items(find_value(records))
                         if item["kind"] == "reading"}, "attempt": set(), "self_assessment": set(),
               "openness": set(), "searches": set()}
    for reference in resolve_assessment_evidence(records):
        if reference.get("kind") == "source":
            origins["self_assessment"].update(reference["reading_ids"])
    minimum = (find_latest(records, "problem_openness") or {}).get("minimum") or {}
    origins["openness"].update(row["id"] for row in ordinary if digest(row) in minimum.get("reading_digests", []))
    statement, attempt = find_current_statement(records), find_attempt(records)
    if attempt is not None and attempt["statement_id"] == statement["id"] and attempt["kind"] == "literature":
        origins["attempt"].update(row["reading_id"] for row in attempt["literature"]["readings"])
    searches = find_material_searches(records, {statement["statement"], *statement["neighbours"]})
    judgments = {}
    for search in searches:
        exact = search.get("question") == statement["statement"] or statement["statement"] in search["queries"]
        for row in search["dispositions"]:
            if row["disposition"] not in {"contradictory", "relevant"}:
                continue
            work_id = row["work_id"]
            rank = (0 if row["disposition"] == "contradictory" else 1,
                    0 if row["disposition"] == "contradictory" or exact else 1,
                    timestamp(search["captured_at"]), work_id)
            judgment = judgments.setdefault(work_id, {"search_ids": set(), "rank": rank, "reading_ids": set()})
            judgment["search_ids"].add(search["id"])
            judgment["rank"] = min(judgment["rank"], rank)

    def find_complete_readings(work_id, *, own):
        found = []
        for identifier, reading in sorted(records.get("reading", {}).items()):
            version = reading["version_id"]
            if reading["depth"] != "fulltext" or (version == work_id) != own:
                continue
            if not own:
                if citation_policy == EDITION_CITATION_POLICY:
                    if not (work_id.startswith("arxiv:") and version_of(work_id) is None and family_id(version) == work_id):
                        continue
                elif find_work_family_link(records, work_id, version) is None:
                    continue
            if has_complete_reading(reading):
                found.append(reading)
        return found

    for work_id, judgment in sorted(judgments.items()):
        complete = find_complete_readings(work_id, own=True) or find_complete_readings(work_id, own=False)
        for reading in complete:
            readings[reading["id"]] = reading
            judgment["reading_ids"].add(reading["id"])
            origins["searches"].add(reading["id"])
    return ordinary, [readings[key] for key in sorted(readings)], origins, judgments


def project_override_citations(records, artifacts, spec, *, use_registry=False, citation_policy="legacy", _include_readings=False):
    """Select one read version per citation, with stable ordering and explicit overflow."""
    from .identities import family_id, find_work_family_link
    artifacts = Evaluation.of(records, artifacts)
    from .problem_citation_editions import EDITION_CITATION_POLICY
    from .identities import version_of
    ordinary, readings, origins, judgments = collect_override_readings(records, artifacts, citation_policy=citation_policy)
    groups = [{"readings": group} for group in group_citation_readings(records, readings, citation_policy=citation_policy)]
    ordinary_order = {row["id"]: index for index, group in enumerate(group_citation_readings(records, ordinary, citation_policy=citation_policy))
                      for row in group}
    for group in groups:
        identifiers = {row["id"] for row in group["readings"]}
        ranks = [(0, ordinary_order[key]) for key in identifiers if key in ordinary_order]
        ranks.extend((1, *judgment["rank"]) for judgment in judgments.values()
                     if identifiers.intersection(judgment["reading_ids"]))
        group["rank"] = min(ranks)
        group["selected"] = group["readings"][0]
    groups.sort(key=lambda group: group["rank"])

    def find_group(work_id):
        if citation_policy == EDITION_CITATION_POLICY:
            matches = [group for group in groups if any(work_id == row["version_id"] or
                work_id.startswith("arxiv:") and version_of(work_id) is None and family_id(row["version_id"]) == work_id
                for row in group["readings"])]
            if len(matches) != 1:
                raise ResearchError("invalid_input", "Name one eligible exact citation version; an ambiguous family needs a version",
                                    {"work_id": work_id})
            return matches[0]
        matches = [group for group in groups if any(
            family_id(work_id) == family_id(row["version_id"]) for row in group["readings"])]
        if not matches and work_id in records["work"]:
            matches = [group for group in groups if any(
                find_work_family_link(records, work_id, row["version_id"]) is not None
                for row in group["readings"])]
        if len(matches) != 1:
            raise ResearchError("invalid_input", "Name one work with an eligible full reading in this override export",
                                {"work_id": work_id})
        return matches[0]

    selected_groups = []
    for entry in spec.get("versions", []):
        group = find_group(entry["version_id"] if citation_policy == EDITION_CITATION_POLICY else entry["work_id"])
        selected = next((row for row in group["readings"] if row["version_id"] == entry["version_id"]), None)
        if selected is None and citation_policy != EDITION_CITATION_POLICY:
            for _, reading in sorted(records.get("reading", {}).items()):
                if (reading["version_id"] != entry["version_id"] or reading["depth"] != "fulltext"
                        or not any(len(select_citation_readings(records, [member, reading])) == 1
                                   for member in group["readings"])):
                    continue
                try:
                    validate_reading(records, artifacts, dict(kind="reading", version_id=reading["version_id"],
                                                              reading_id=reading["id"]))
                except ResearchError as error:
                    if error.code != "problem_value_reading_missing":
                        raise
                else:
                    selected = reading
                    break
        invalid_selection = selected is None or any(group is prior for prior in selected_groups)
        if selected is not None:
            if citation_policy == EDITION_CITATION_POLICY:
                valid_work = entry["work_id"] == selected["version_id"] or (
                    entry["work_id"].startswith("arxiv:") and version_of(entry["work_id"]) is None
                    and family_id(selected["version_id"]) == entry["work_id"])
            else:
                valid_work = (family_id(entry["work_id"]) == family_id(selected["version_id"])
                              or find_work_family_link(records, entry["work_id"], selected["version_id"]) is not None)
            invalid_selection = invalid_selection or not valid_work
        if invalid_selection:
            raise ResearchError("invalid_input", "Choose one eligible read version per cited work", entry)
        group["selected"] = selected
        selected_groups.append(group)
    first = []
    for work_id in spec.get("first", []):
        group = find_group(work_id)
        if any(group is prior for prior in first):
            raise ResearchError("invalid_input", "Name each work only once in citations.first", {"work_id": work_id})
        first.append(group)
    groups = first + [group for group in groups if not any(group is prior for prior in first)]
    selected = [group["selected"] for group in groups]
    if len({row["version_id"] for row in selected}) != len(selected):
        raise ResearchError("invalid_input", "Choose distinct read versions for the cited works")
    counts = {origin: sum(bool(identifiers.intersection(row["id"] for row in group["readings"])) for group in groups)
              for origin, identifiers in origins.items()}
    counts.update(total=len(groups), included=min(len(groups), POST_CITATION_LIMIT),
                  omitted=max(0, len(groups) - POST_CITATION_LIMIT))
    uncited = [{"work_id": work_id, "search_ids": sorted(judgment["search_ids"])}
               for work_id, judgment in sorted(judgments.items()) if not judgment["reading_ids"]]
    projected = compose_citations(records, artifacts, selected, use_registry=use_registry,
                                  named_versions={entry["version_id"] for entry in spec.get("versions", [])}, citation_policy=citation_policy)
    if citation_policy == EDITION_CITATION_POLICY:
        from .problem_citation_editions import describe_citation_diagnostics
        projected["omitted_citation_bindings"] = projected["citation_bindings"][POST_CITATION_LIMIT:]
        projected["citation_bindings"] = projected["citation_bindings"][:POST_CITATION_LIMIT]
        projected["citation_diagnostics"] = describe_citation_diagnostics(records, projected["citation_bindings"])
    if _include_readings:
        projected["selected_readings"] = selected
    projected["references"] = projected["references"][:POST_CITATION_LIMIT]
    from .source_links import describe_supplied_readings
    supplied = describe_supplied_readings(records, selected[:POST_CITATION_LIMIT])
    return dict(projected, citation_counts=counts, uncited_relevant_works=uncited,
                **({'supplied_texts': supplied} if supplied else {}))


def compute_override_source_digest(records):
    """Pin v3 source identities in its external receipt without rendering omitted citations."""
    return digest({kind: records.get(kind, {}) for kind in sorted(collect_binding_record_kinds(records))})


def describe_openness_searches(records, openness):
    """Each search that the openness minimum binds, with its formulation and its captured source records. An
    unresolved finding is recorded without an audit, so a search it names can be absent from the store."""
    if openness is None or not openness.get("minimum"):
        return []
    searches = {digest(row): row for row in records.get("literature_search", {}).values()}
    bound = []
    for item in openness["minimum"]["searches"]:
        search = searches.get(item["search_digest"])
        if search is None:
            continue
        bound.append({"formulation": item["formulation"], "search_digest": item["search_digest"], "search": search,
                      "sources": [records["source"][response["source_id"]] for response in search["responses"]]})
    return bound


def describe_binding(records, artifacts):
    from .problem_attempt import find_current_attempt
    from .problem_citation_metadata import find_citation_metadata, validate_citation_metadata
    statement = find_current_statement(records)
    attempt = find_current_attempt(records)
    openness, value = find_latest(records, "problem_openness"), find_value(records)
    from .problem_accounts import read_account_delivery_version
    delivery_version = read_account_delivery_version(value or {})
    computations = [validate_computation(records, artifacts, item, recorded_revision=value.get("recorded_revision")) for item in collect_value_items(value)
                    if item["kind"] == "computation"]
    results, pending = collect_results(records)
    binding = {"claim": statement, "openness": openness,
            "openness_searches": [{"formulation": row["formulation"], "search_digest": row["search_digest"],
                                   "source_digests": [digest(source) for source in row["sources"]]}
                                  for row in describe_openness_searches(records, openness)],
            "value": value, "assessment": find_assessment(records),
            "assessment_evidence": [{key: value for key, value in row.items() if key != "record"}
                                    for row in resolve_assessment_evidence(records)],
            "attempt": None if attempt is None else {"id": attempt["id"], "digest": digest(attempt),
                "native_attempt_digest": None if attempt["solver"] is None else attempt["solver"]["native_attempt_digest"]},
            "results": [describe_result(records, item, acceptance, binding=True)
                        for item, acceptance in results],
            "readings": [{"id": row["id"], "digest": digest(row)} for row in collect_readings(records)],
            "computations": [{"execution_id": row["execution_id"], "output_id": row["output_id"],
                              **{key: digest(row[key]) for key in ("admission", "execution", "assessment")}} for row in computations],
            "formal_checks": [{"id": row["id"], "digest": digest(row),
                               "native_closure": digest(records["native_closure"][row["native_closure_digest"]])}
                              for row in find_formal_checks(records)],
            "citations": project_citations(records, artifacts, use_registry=False)}
    metadata = []
    for version in sorted({row["version_id"] for row in collect_readings(records)}):
        record = find_citation_metadata(records, version)
        if record is not None:
            validate_citation_metadata(records, artifacts, record)
            metadata.append({"version_id": version, "id": record["id"], "digest": digest(record)})
    if metadata:
        binding["citation_metadata"] = metadata
    locators = [record for row in collect_readings(records)
                for record in [find_reading_locator(records, artifacts, row)] if record is not None]
    if locators:
        binding["citation_locators"] = [{"id": row["id"], "digest": digest(row)} for row in locators]
    if value is not None and "accounts" in value:
        from .problem_accounts import describe_account_records
        from .problem_account_derivations import describe_account_derivations
        binding["derived_accounts"] = describe_account_derivations(records, value)
        binding["account_records"] = describe_account_records(records, value["accounts"], binding["derived_accounts"],
                                                             accounts_version=value.get("accounts_version", 1),
                                                             account_delivery_version=delivery_version, artifacts=artifacts)
    if pending:
        binding["obligations"] = pending
    if records.get('problem_forming_import'):
        from .problem_forming_import import describe_imports
        binding['forming_imports'] = describe_imports(records, artifacts, account_delivery_version=delivery_version)
    return binding


def describe_evidence(records, artifacts):
    from .direction_sources import build_inline_passages
    from .evaluation import Evaluation
    from .problem_attempt import find_current_attempt
    from .problem_citation_metadata import describe_citation_metadata, find_citation_metadata
    from .review_protocol import _reference_templates
    from .source_links import TEXT_KINDS, covers_text
    statement, value = find_current_statement(records), find_value(records)
    from .problem_accounts import read_account_delivery_version
    delivery_version = read_account_delivery_version(value or {})
    openness = find_latest(records, "problem_openness")
    assessment = find_assessment(records)
    attempt = find_current_attempt(records)
    attempt_evidence = None
    if attempt is not None:
        attempt_evidence = dict({key: attempt[key] for key in ("id", "kind", "outcomes", "proportion")},
                                digest=digest(attempt), literature=attempt["literature"], acceptances=[])
        if attempt["kind"] == "solver":
            native = records["native_attempt"][attempt["solver"]["native_attempt_digest"]]
            attempt_evidence["record_references"] = [
                cite_record("native_attempt", attempt["solver"]["native_attempt_digest"], native)]
            attempt_evidence["applicability"] = attempt["solver"]["applicability"]
            attempt_evidence.update({key: native[key] for key in (
                "state", "totals", "contract", "obligations", "failed_strategies", "retreats", "nodes")})
            if "dispositions" in native:
                attempt_evidence["dispositions"] = native["dispositions"]
                attempt_evidence["dispositions_note"] = DISPOSITIONS_NOTE
            cited = [row["evidence"]["acceptance_id"] for section in ("footholds", "obstructions")
                     for row in attempt["outcomes"][section]]
            for identifier in dict.fromkeys(cited):
                acceptance = next(row for row in native["acceptances"] if row["id"] == identifier)
                checkpoint = next(row for row in native["checkpoints"] if row["id"] == acceptance["checkpoint_id"])
                attempt_evidence["acceptances"].append({"acceptance_id": identifier, "claim": checkpoint["claim"],
                    "outcome": acceptance["outcome"], "standard": acceptance["standard"]})
    readings = collect_readings(records)
    evaluation = Evaluation.of(records, artifacts)
    prepared = build_inline_passages(records, evaluation, readings)
    # A reading arrives with its notes and, for each inspection, its unit, note and offsets; the text of its inspected
    # spans arrives once, as inline passages, so its source links are not attached again.
    delivered_readings = []
    for row in readings:
        inspections = []
        for index, inspection in enumerate(row["inspections"]):
            link = inspection["link"]
            entry = dict({key: value for key, value in inspection.items() if key != "link"},
                         index=index, version_id=link["version_id"])
            if link["locator"]["kind"] in TEXT_KINDS:
                entry.update(start=link["locator"]["start"], end=link["locator"]["end"],
                             whole_text=covers_text(evaluation, link))
            else:
                entry["link"] = _reference_templates(link)
            inspections.append(entry)
        delivered_readings.append({"id": row["id"], "version_id": row["version_id"], "digest": digest(row),
                                   "depth": row["depth"], "reading": dict(
                                       {key: value for key, value in row.items() if key != "inspections"},
                                       inspections=inspections)})
        location = find_reading_locator(records, artifacts, row)
        if location is not None:
            delivered_readings[-1]["citation_locator"] = dict(location, digest=digest(location))
        metadata = find_citation_metadata(records, row["version_id"])
        if metadata is not None:
            delivered_readings[-1]["citation_metadata"] = describe_citation_metadata(records, artifacts, metadata)
    held = {(row["id"], row["digest"]) for row in delivered_readings}
    computations = [validate_computation(records, artifacts, item, recorded_revision=value.get("recorded_revision")) for item in collect_value_items(value)
                    if item["kind"] == "computation"]
    results, pending = collect_results(records)
    # Each projected record carries the stored record's id and digest, so that a reviewer can cite it exactly.
    delivered = {"claim": None if statement is None else dict(
                {key: statement[key] for key in ("title", "area", "statement", "resolution_criteria", "formal_statement")},
                id=statement["id"], digest=digest(statement),
                statement_id=statement["id"], statement_digest=compute_statement_digest(statement)),
            "openness": None if openness is None else dict({key: openness.get(key) for key in (
                "id", "outcome", "statement_digest", "reason", "coverage", "searched_at", "evidence", "minimum")},
                digest=digest(openness)),
            "openness_searches": describe_openness_searches(records, openness),
            "value": None if value is None else dict({key: value[key] for key in ("id",) + list_value_sections(value)},
                                                     digest=digest(value)),
            "assessment": None if assessment is None else dict(
                {key: assessment[key] for key in ("id", "grades", "items", "primary")}, digest=digest(assessment)),
            "assessment_evidence": [
                dict({key: value for key, value in reference.items() if key != "record"}, delivered_under="readings")
                if reference.get("kind") == "record" and reference.get("record_kind") == "reading"
                and (reference["id"], reference["digest"]) in held else reference
                for reference in resolve_assessment_evidence(records)],
            "attempt": attempt_evidence,
            "results": [describe_result(records, item, acceptance) for item, acceptance in results],
            "citations": project_citations(records, artifacts, use_registry=False),
            "readings": delivered_readings,
            "passages": [passage for passage, _ in prepared],
            "delivery": {"protocol": "inline-passages-v1", "note": INLINE_DELIVERY_NOTE},
            "computations": [dict(row, record_references=[cite_record(kind, row[key]["id"], row[key]) for key, kind in (
                ("admission", "execution_admission"), ("execution", "execution"), ("assessment", "cycle_assessment"))])
                for row in computations],
            "formal_checks": [dict(row, digest=digest(row), native_closure=records["native_closure"][row["native_closure_digest"]],
                                   record_references=[cite_record("native_closure", row["native_closure_digest"],
                                                                  records["native_closure"][row["native_closure_digest"]])])
                              for row in find_formal_checks(records)]}
    if openness is not None and 'refused_answers' in openness:
        refused = [
            {key: copy.deepcopy(item) for key, item in row.items() if key != 'output'}
            for row in openness['refused_answers'] if row.get('grounds')]
        if refused:
            delivered['openness']['refused_answers'] = refused
    if value is not None and "accounts" in value:
        from .problem_accounts import collect_entries, collect_entry_evidence, describe_account_records
        entries = {entry["id"]: entry for entry in collect_entries(value["accounts"])}
        for section in list_value_sections(value):
            delivered["value"][section] = [dict(paragraph, delivered_evidence=[
                item for reference in paragraph["evidence"]
                for item in (collect_entry_evidence(entries, reference["id"]) if reference["kind"] == "account" else [reference])])
                for paragraph in value[section]]
        delivered["value"]["accounts"] = value["accounts"]
        if value.get("accounts_version") == 2:
            delivered["value"]["accounts_version"] = 2
        if delivery_version == 2:
            delivered["value"]["account_delivery_version"] = 2
        from .problem_account_derivations import describe_account_derivations
        derived = describe_account_derivations(records, value)
        delivered["value"]["derived_accounts"] = derived
        delivered["account_records"] = describe_account_records(records, value["accounts"], derived,
                                                               accounts_version=value.get("accounts_version", 1),
                                                               account_delivery_version=delivery_version, artifacts=artifacts)
    if pending:
        delivered["obligations"] = pending
    # Each projected record names how a reviewer cites it, by kind and id.
    for key, kind, field in (("claim", "problem_statement", "statement_id"), ("openness", "problem_openness", "id"),
                             ("value", "problem_value", "id"), ("assessment", "problem_assessment", "id"),
                             ("attempt", "problem_attempt", "id")):
        entry = delivered[key]
        if entry is not None and entry.get(field) is not None:
            entry["cite"] = {"kind": "record", "record_kind": kind, "id": entry[field]}
    for entry in delivered["readings"]:
        entry["cite"] = {"kind": "record", "record_kind": "reading", "id": entry["id"]}
    for row in delivered["openness_searches"]:
        row["cite"] = {"kind": "record", "record_kind": "literature_search", "id": row["search"]["id"]}
    if records.get('problem_forming_import'):
        from .problem_forming_import import describe_imports
        imports = describe_imports(records, artifacts, account_delivery_version=delivery_version)
        delivered['forming_imports'] = [{key: value for key, value in row.items() if key != 'records'} for row in imports]
        delivered.setdefault('account_records', []).extend(entry for row in imports for entry in row['records'])
    return delivered


def cite_record(kind, identifier, record):
    """The exact reference by which a reviewer cites a stored record that a packet carries."""
    return {"kind": "record", "record_kind": kind, "id": identifier, "digest": digest(record)}
