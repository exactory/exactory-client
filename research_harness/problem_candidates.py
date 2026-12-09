"""Candidate problems, the compared slate and its selection decision.

A candidate is a sourced question worth comparing, not a claim. The slate binds
the selection to two blind problem bars, the comparison and the provisional
potential grades. Selection authorizes further research expenditure; it
establishes neither openness nor significance.
"""

from .artifacts import ArtifactStore
from .errors import ResearchError
from .evidence import digest
from .graph import obligation
from .operations import fields, immutable_record, normalized_text, prepared_mutation, strings, text
from .problem_claims import RETIRED_KINDS, find_current_statement, find_latest, has_retired_kind, require_problem
from .research_decisions import _independence, _pair
from .review_context_repair import slot_id
from .review_protocol import build_problem_subject, is_previous_prompt, validate_problem_bars, read_slate_scientific_packet
from . import problem_rubric, strategy

SOURCE_KINDS = ("own_record", "literature", "computation", "section", "user", "thought_experiment", "phenomenon")
DISPOSITIONS = ("open", "selected", "deferred", "rejected")


def find_current_candidates(records):
    """Every candidate that no later candidate names as its previous version."""
    candidates = records.get("problem_candidate", {})
    superseded = {row["previous"] for row in candidates.values() if row["previous"] is not None}
    return {identifier: row for identifier, row in candidates.items() if identifier not in superseded}


def record_candidate(store, payload, *, expected_revision, request_id):
    artifacts = store.build_artifact_store()

    def prepare(records, value):
        require_problem(records)
        for name in ('nearest', 'open_item'):
            if isinstance(value, dict) and name not in value:
                raise ResearchError('invalid_input', 'Supply the required candidate member.', dict(path='/' + name))
        fields(value, ("id", "previous", "statement", "source", "observation", "neighbours", "potential", "notes",
                       "disposition", "nearest", "open_item"))
        for key in ("id", "statement", "observation"):
            text(value[key], "Candidate " + key)
        if value["previous"] is not None:
            text(value["previous"], "Previous candidate ID")
            if value["previous"] not in records.get("problem_candidate", {}):
                raise ResearchError("problem_candidate_missing", "Name an existing candidate as the previous version",
                                    {"candidate_id": value["previous"]})
        from .problem_first_question import validate_candidate_first_question_fields
        validate_candidate_first_question_fields(records, artifacts, value)
        source = value["source"]
        fields(source, ("kind", "reference", "evidence"))
        strategy.choice(source["kind"], SOURCE_KINDS, "Candidate source kind", "invalid_input")
        if source["kind"] in RETIRED_KINDS and not has_retired_kind(records, source["kind"]):
            raise ResearchError("problem_start_kind_removed",
                                "Give the source kind that names where the material came from: own_record, "
                                "literature, computation, section or user. The kind " + source["kind"] + " belongs "
                                "to a kind of start that release 0.91.3 removed. Only a record that already holds "
                                "this kind accepts it",
                                {"kind": source["kind"]})
        text(source["reference"], "Candidate source reference")
        strategy.evidence(records, artifacts, source["evidence"], required=False)
        if source["kind"] == "phenomenon" and not any(
                reference.get("kind") == "record" and reference["record_kind"] == "forming_call"
                for reference in source["evidence"]):
            raise ResearchError("problem_candidate_forming_missing",
                                "Cite in source.evidence at least one forming call of this record, as {kind: record, "
                                "record_kind: forming_call, id, digest}: a candidate of the kind phenomenon derives "
                                "from recorded forms. Record the call with forming first")
        strings(value["neighbours"], "Candidate neighbours")
        problem_rubric.validate_grades(value["potential"], potential=True)
        if not isinstance(value["notes"], str):
            raise ResearchError("invalid_input", "Candidate notes are a string, possibly empty")
        disposition = value["disposition"]
        fields(disposition, ("status", "reason", "evidence_needed"))
        strategy.choice(disposition["status"], DISPOSITIONS, "Candidate disposition", "invalid_input")
        text(disposition["reason"], "Candidate disposition reason")
        if disposition["evidence_needed"] is not None:
            text(disposition["evidence_needed"], "Evidence that would raise the candidate")
        record = dict(value, recorded_revision=expected_revision + 1)
        return [immutable_record(records, "problem_candidate", value["id"], record)], record

    return prepared_mutation(store, "problem.candidate", payload, prepare,
                             expected_revision=expected_revision, request_id=request_id)


def compute_candidate_set_digest(records):
    """Bind a slate review to the exact current candidates: their ids and record digests."""
    return digest([{"id": identifier, "digest": digest(row)}
                   for identifier, row in sorted(find_current_candidates(records).items())])


def find_slate(records):
    return find_latest(records, "problem_slate")


def find_current_slate(records):
    """The latest slate while it disposes of exactly the current candidates; a stale slate counts as none."""
    slate = find_slate(records)
    if slate is None or slate["candidate_ids"] != sorted(find_current_candidates(records)):
        return None
    return slate


def _collect_candidate_lineage(records, identifiers):
    """The named candidates and every later version that descends from them through `previous`."""
    children = {}
    for identifier, row in records.get("problem_candidate", {}).items():
        if row["previous"] is not None:
            children.setdefault(row["previous"], []).append(identifier)
    lineage, pending = set(), list(identifiers)
    while pending:
        identifier = pending.pop()
        if identifier not in lineage:
            lineage.add(identifier)
            pending.extend(children.get(identifier, ()))
    return lineage


def collect_bound_slate_reviews(records, artifacts):
    """Retain authenticated historical scope without requiring today's selection currency."""
    from .evaluation import Evaluation
    from .review_protocol import read_assignment_output, authenticate_provenance
    from .review_composite import read_final_output
    from .research_decisions import _response
    evaluation = Evaluation.of(records, artifacts)
    bound = []
    for review in sorted(records.get("value_review", {}).values(), key=lambda row: (row["recorded_revision"], row["id"])):
        if review["payload"]["stage"] != "slate" or review.get("subject", {}).get("kind") != "problem":
            continue
        if not all('candidate_ids' in objection for objection in review['payload']['objections']):
            assignment = records.get('review_assignment', {}).get(review['assignment_id'], {})
            parameters = assignment.get('prompt', {}).get('parameters', {})
            from .review_session_v4 import PROTOCOL as SESSION_PROTOCOL
            if not ('session_chain' in assignment or 'review_parts' in assignment
                    or 'review_parts' in parameters or parameters.get('source_rules') == SESSION_PROTOCOL):
                continue

        def authenticate():
            # Later contamination and successors cannot remove an observed finding.
            # Retain the same artifact arena without reopening a store per review.
            historical = {kind: {key: row for key, row in rows.items()
                                if row.get('recorded_revision', 0) <= review['recorded_revision']}
                          for kind, rows in records.items()}
            retained = Evaluation.of(historical, evaluation)
            try:
                assignment = historical['review_assignment'][review['assignment_id']]
                packet = read_slate_scientific_packet(historical, retained, assignment)
                if 'candidate_set_digest' not in packet:
                    return False
                attempt, _ = read_assignment_output(historical, retained, assignment['id'])
                output, composite = read_final_output(historical, retained, assignment)
                identity = None if composite is None else dict(id=composite['id'], digest=digest(composite))
                if (assignment.get('subject') != review['subject'] or packet.get('subject') != review['subject']
                        or attempt is None or not authenticate_provenance(historical, retained, assignment, attempt)
                        or output != _response(review['payload']) or digest(output) != review['output_digest']
                        or review.get('composite') != identity):
                    raise ResearchError('research_review_binding_stale', 'The retained slate observation does not verify',
                                        {'review_id': review['id']})
                if 'first_question_objections' in review:
                    from .problem_first_question import collect_first_question_objections
                    collect_first_question_objections(historical, retained, review)
                return True
            except (KeyError, TypeError, ValueError) as error:
                raise ResearchError('research_review_binding_stale', 'The retained slate binding is incomplete',
                                    {'review_id': review['id']}) from error

        if evaluation.once(('bound_slate_review', digest(review)), authenticate):
            bound.append(review)
    return bound


def project_slate_objection(records, objection):
    """The slate objection as it concerns the current statement, naming the current versions of its candidates, or
    None when it concerns other candidates only.

    A named candidate stays the same candidate along its `previous` lineage, whatever a later version changes.
    Candidates are never removed, so every named lineage keeps a current version. An objection concerns the statement
    that formulates a candidate of a named lineage; an objection that names no candidate concerns the slate as a whole
    and every statement. Only evidence or an adjudication resolves an objection."""
    statement = find_current_statement(records)
    candidate_id = None if statement is None else statement.get("candidate_id")
    lineage = _collect_candidate_lineage(records, objection["candidate_ids"])
    if objection["candidate_ids"] and candidate_id not in lineage:
        return None
    return dict(objection, candidate_ids=sorted(lineage & set(find_current_candidates(records))))


def describe_candidates(records, *, problem_contract=None, first_question_contract=None):
    """A slate reviewer's view of every current candidate, without the author's notes and disposition."""
    candidates = [{"id": identifier, "digest": digest(row), "statement": row["statement"],
             "source": {"kind": row["source"]["kind"], "reference": row["source"]["reference"]},
             "observation": row["observation"], "neighbours": row["neighbours"], "potential": row["potential"]}
            for identifier, row in sorted(find_current_candidates(records).items())]
    from .problem_first_question import PROBLEM_PROTOCOL_V6, is_first_question_contract
    if problem_contract is not None or first_question_contract is not None:
        if problem_contract != PROBLEM_PROTOCOL_V6 or not is_first_question_contract(first_question_contract):
            raise ResearchError('invalid_review_context', 'Unknown candidate projection contract.')
        current = find_current_candidates(records)
        for candidate in candidates:
            if 'open_item' in current[candidate['id']]:
                candidate['open_item'] = current[candidate['id']]['open_item']
    return candidates


def count_candidates(records):
    """The number of current candidates and of the candidates in each list of the latest slate."""
    slate = find_slate(records)
    counts = {"current": len(find_current_candidates(records))}
    for key in ("selected", "deferred", "rejected"):
        counts[key] = 0 if slate is None else len(slate[key])
    return counts


def _verify_bars(records, artifacts, bar_review_ids):
    try:
        bars = _pair(records, bar_review_ids, build_problem_subject(records, "slate"), "bar")
    except ResearchError as error:
        raise ResearchError("problem_bar_pending", "Cite two observed independent problem bars",
                            {"bar_review_ids": bar_review_ids}) from error
    for bar in bars:
        if is_previous_prompt(records["review_assignment"][bar["assignment_id"]]):
            raise ResearchError("problem_bar_calibration_required",
                                "Assign this version 1 bar again to the same reviewer with an empty context: the "
                                "harness refreshes it on the current bar template in the same session and slot",
                                {"review_id": bar["id"]})
    validate_problem_bars(records, artifacts, bars)
    pending = _independence(records, artifacts, bars)
    if pending:
        raise ResearchError(pending[0]["code"], pending[0]["explanation"], {"obligations": pending})


def _is_current_review(records, artifacts, review, bar_review_ids, candidate_ids):
    """An observed, still independent slate review of exactly these bars and candidates."""
    if (review is None or review["payload"]["stage"] != "slate"
            or review.get("subject") != build_problem_subject(records, "slate")):
        return False
    findings = review["payload"]["value"]
    from .evaluation import Evaluation
    from .review_protocol import find_current_problem_bar_ids
    artifacts = Evaluation.of(records, artifacts)
    assignment = records['review_assignment'][review['assignment_id']]
    packet = read_slate_scientific_packet(records, artifacts, assignment)
    current = find_current_candidates(records)
    if (assignment.get('subject') != review['subject'] or packet.get('subject') != review['subject']
            or sorted(candidate_ids) != sorted(current)
            or sorted((row['id'], row['digest']) for row in packet.get('candidates', []))
            != sorted((identifier, digest(row)) for identifier, row in current.items())
            or sorted(packet.get('bar_ids', [])) != sorted(bar_review_ids)
            or sorted(bar_review_ids) != sorted(find_current_problem_bar_ids(records, artifacts))):
        return False
    delivered_bars = packet.get('bars')
    if delivered_bars is None:
        # Earlier ordinary continuations retain bar IDs and replay their actual
        # earlier deliveries instead of repeating the bar records in this turn.
        from .research_decisions import read_review_citation_delivery
        delivered = {bar['id']: bar for observed in read_review_citation_delivery(
            records, artifacts, assignment)['packets'] for bar in observed.get('bars', [])}
        delivered_bars = [delivered[identifier] for identifier in bar_review_ids if identifier in delivered]
    references = [row.get('record_reference') for row in delivered_bars]
    expected = [dict(kind='record', record_kind='value_review', id=identifier,
                     digest=digest(records['value_review'][identifier])) for identifier in bar_review_ids]
    if sorted(references, key=lambda row: (row or {}).get('id', '')) != sorted(expected, key=lambda row: row['id']):
        return False
    if records.get('problem_objection_carry'):
        from .problem_objection_carry import import_set_digest, has_imported_objections
        if has_imported_objections(records) and packet.get('problem_objection_carry', {}).get('import_set_digest') != import_set_digest(records):
            return False
    return (set(findings["bar_ids"]) == set(bar_review_ids) and set(findings["rubric_potential"]) == set(candidate_ids)
            and packet.get("candidate_set_digest") == compute_candidate_set_digest(records)
            and not _independence(records, artifacts, [review]))


def _verify_reviews(records, artifacts, review_ids, bar_review_ids, candidate_ids):
    """Zero to two slate reviews from distinct reviewers and review slots."""
    strings(review_ids, "Slate review IDs")
    if len(review_ids) > 2:
        raise ResearchError("invalid_input", "Cite at most two observed slate reviews")
    if records.get('problem_objection_carry'):
        from .problem_objection_carry import has_imported_objections, import_set_digest
        if has_imported_objections(records) and not review_ids:
            raise ResearchError('problem_slate_review_unverified', 'A nonempty carry requires a current focused destination slate review',
                                dict(import_set_digest=import_set_digest(records)))
    reviewers, slots = set(), set()
    for identifier in review_ids:
        review = records.get("value_review", {}).get(identifier)
        if not _is_current_review(records, artifacts, review, bar_review_ids, candidate_ids):
            raise ResearchError("problem_slate_review_unverified",
                                "Cite observed independent slate reviews of these bars and current candidates",
                                {"review_id": identifier})
        reviewer = normalized_text(review["reviewer_id"])
        slot = slot_id(records, records["review_assignment"][review["assignment_id"]])
        if reviewer in reviewers or slot in slots:
            raise ResearchError("problem_slate_review_unverified", "Cite slate reviews from distinct reviewers and slots",
                                {"review_id": identifier})
        reviewers.add(reviewer)
        slots.add(slot)


def record_slate(store, payload, *, expected_revision, request_id):
    artifacts = store.build_artifact_store()

    def prepare(records, value):
        require_problem(records)
        fields(value, ("id", "selected", "deferred", "rejected", "bar_review_ids", "review_ids", "comparison", "reason"))
        text(value["id"], "Slate ID")
        text(value["comparison"], "Candidate comparison")
        for identifier in strategy.items(value["selected"], "Selected candidates", code="invalid_input"):
            text(identifier, "Selected candidate ID")
        for entry in strategy.items(value["deferred"], "Deferred candidates", code="invalid_input"):
            fields(entry, ("candidate_id", "evidence_needed"))
            text(entry["candidate_id"], "Deferred candidate ID")
            text(entry["evidence_needed"], "Evidence that would raise the deferred candidate")
        for entry in strategy.items(value["rejected"], "Rejected candidates", code="invalid_input"):
            fields(entry, ("candidate_id", "reason"))
            text(entry["candidate_id"], "Rejected candidate ID")
            text(entry["reason"], "Reason for rejecting the candidate")
        candidates = find_current_candidates(records)
        named = value["selected"] + [entry["candidate_id"] for entry in value["deferred"] + value["rejected"]]
        missing = sorted(set(candidates) - set(named))
        extra = sorted({identifier for identifier in named if identifier not in candidates or named.count(identifier) > 1})
        if missing or extra:
            raise ResearchError("problem_slate_incomplete", "Give every current candidate exactly one disposition",
                                {"missing": missing, "extra": extra})
        if not value["selected"]:
            text(value["reason"], "Reason for selecting no candidate", code="problem_slate_reason_missing")
        elif value["reason"] != "":
            text(value["reason"], "Slate reason")
        _verify_bars(records, artifacts, value["bar_review_ids"])
        first_question_binding = []
        from .review_protocol import NEW_PROBLEM_CONTRACTS, PROBLEM_PROTOCOL_V6
        first_question = (PROBLEM_PROTOCOL_V6 in NEW_PROBLEM_CONTRACTS or any(
            'first_question' in (records.get('value_review', {}).get(identifier, {}).get('payload', {}).get('value') or {})
            for identifier in value['review_ids']))
        if value['selected'] and first_question:
            from .problem_first_question import evaluate_first_question, STATE_CODES, DIAGNOSTIC_MESSAGES
            for identifier in value['selected']:
                assessment = evaluate_first_question(records, artifacts, identifier, value['review_ids'])
                if assessment['state'] != 'admitted':
                    code = STATE_CODES[assessment['state']]
                    raise ResearchError(code, DIAGNOSTIC_MESSAGES[code], dict(candidate_id=identifier,
                        diagnostics=assessment['diagnostics'], objection_ids=[row['id'] for row in assessment['objections']]))
                first_question_binding.append(assessment['scope'])
        _verify_reviews(records, artifacts, value["review_ids"], value["bar_review_ids"], sorted(candidates))
        for identifier in value["selected"]:
            shortfalls = problem_rubric.assess_potential(candidates[identifier]["potential"])
            if candidates[identifier].get("open_item") is None:
                shortfalls.append(dict(item="significance", required="A qualifying recorded open item and tie",
                                       graded=candidates[identifier]["potential"]["significance"]))
            if shortfalls:
                raise ResearchError("problem_slate_candidate_below_threshold",
                                    "Defer a candidate below the potential threshold with the evidence that would raise it",
                                    {"candidate_id": identifier, "shortfalls": shortfalls})
        if not value["review_ids"] and any(
                candidates[identifier]["source"]["kind"] == "phenomenon" or any(
                    reference.get("kind") == "record" and reference["record_kind"] in ("forming_call", "form_outcome")
                    for reference in candidates[identifier]["source"]["evidence"])
                for identifier in value["selected"]):
            raise ResearchError("problem_slate_review_required",
                                "Obtain a current slate review (review-assignment with role slate, to one of the two "
                                "bar reviewers) and name it in review_ids: this slate selects a candidate formed in "
                                "this record, one of the kind phenomenon or one whose source evidence cites a forming "
                                "call or a form outcome")
        record = dict(value, candidate_ids=sorted(candidates), recorded_revision=expected_revision + 1)
        if first_question_binding:
            record['first_question_binding'] = first_question_binding
        if records.get('problem_objection_carry'):
            from .problem_objection_carry import import_set_digest
            record['problem_objection_carry_digest'] = import_set_digest(records)
        return [immutable_record(records, "problem_slate", value["id"], record)], record

    return prepared_mutation(store, "problem.slate", payload, prepare,
                             expected_revision=expected_revision, request_id=request_id)


def assess_slate(records, artifacts):
    slate = find_slate(records)
    if slate is None:
        return [obligation("problem_slate_missing", "Compare the current candidates and record the selection decision.")]
    current = sorted(find_current_candidates(records))
    if records.get('problem_objection_carry'):
        from .problem_objection_carry import import_set_digest, has_imported_objections
        if has_imported_objections(records) and slate.get('problem_objection_carry_digest') != import_set_digest(records):
            return [obligation('problem_slate_stale', 'Assess the complete carried objection set in a focused slate review and record a current slate.',
                               slate_id=slate['id'], reason='problem_objection_carry_changed')]
    if slate["candidate_ids"] != current:
        return [obligation("problem_slate_stale", "Record a new slate that disposes of every current candidate.",
                           slate_id=slate["id"], missing=sorted(set(current) - set(slate["candidate_ids"])),
                           extra=sorted(set(slate["candidate_ids"]) - set(current)))]
    statement = find_current_statement(records)
    from .problem_delivery import find_post
    posted = find_post(records, statement) is not None
    from .review_protocol import NEW_PROBLEM_CONTRACTS, PROBLEM_PROTOCOL_V6
    if (not posted and slate['selected']
            and (PROBLEM_PROTOCOL_V6 in NEW_PROBLEM_CONTRACTS or slate.get('first_question_binding'))):
        from .problem_first_question import evaluate_first_question, STATE_CODES, DIAGNOSTIC_MESSAGES
        obligations = []
        for identifier in slate['selected']:
            assessment = evaluate_first_question(records, artifacts, identifier, slate['review_ids'])
            if assessment['state'] != 'admitted':
                code = STATE_CODES[assessment['state']]
                obligations.append(obligation(code, DIAGNOSTIC_MESSAGES[code], candidate_id=identifier,
                    slate_id=slate['id'], diagnostics=assessment['diagnostics']))
        if obligations:
            return obligations
    if statement is None or statement.get("candidate_id") in slate["selected"]:
        return []
    return [obligation("problem_candidate_unselected", "Formulate a candidate that the latest slate selects.",
                       statement_id=statement["id"], candidate_id=statement.get("candidate_id"))]
