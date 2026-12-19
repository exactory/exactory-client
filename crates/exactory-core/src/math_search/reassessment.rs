//! Read-only planning projections and reviewed strategy transitions.
//! These records carry planning evidence only. The service still verifies
//! reviewer attestations against the locked store before committing an event.

use super::{
    BTreeMap, BTreeSet, CoreError, CoreResult, Deserialize,
    MAX_STRATEGY_CONTEXT_PIVOT_CHECKS_COUNT, Serialize, Value, compute_canonical_digest, json,
    normalize_actor_id, normalize_and_validate_scope, require_obj, validate_sha256_hex,
};
use std::path::Path;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PlanBinding {
    pub problem_digest: String,
    pub preconditions_digest: String,
    pub openings_digest: String,
    pub ranking_digest: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StrategyFailure {
    pub node_id: String,
    pub strategy: String,
    pub revision: u64,
    pub observation: String,
    pub problem_digest: Option<String>,
    pub source: Value,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FailureObservation {
    pub failure_seq: u64,
    #[serde(flatten)]
    pub failure: StrategyFailure,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StoredAssessment {
    pub id: String,
    pub predecessor_id: Option<String>,
    pub recorded_revision: u64,
    #[serde(default)]
    pub review_standing: Value,
    pub context: Value,
    pub assessment: Value,
    pub review: Value,
    pub digest: String,
}

/// Controller-owned inputs. The scheduler supplies residual obligations after
/// dependency audit, and the native planner supplies current bindings and defects.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct StrategyContextSummary {
    pub objective_id: String,
    pub contract_digest: String,
    pub original_claim_digest: Option<String>,
    pub revision: u64,
    pub nodes: BTreeMap<String, Value>,
    pub proposals: BTreeMap<String, Value>,
    pub accounts: BTreeMap<String, Value>,
    pub checkpoints: BTreeMap<String, Value>,
    pub acceptances: BTreeMap<String, Value>,
    pub invalidations: BTreeMap<String, Value>,
    pub retreats: Vec<Value>,
    pub pivot_literature_checks: Vec<Value>,
    pub journal_observations: BTreeMap<String, Value>,
    pub journal_receipts: BTreeMap<String, Value>,
    pub moves: BTreeMap<String, Value>,
    pub runs: BTreeMap<String, Value>,
    pub run_interpretations: BTreeMap<String, Value>,
    pub strategy_failures: BTreeMap<String, StrategyFailure>,
    /// The controller retains observations even when native preconditions change.
    pub failure_observations: BTreeMap<String, FailureObservation>,
    pub evidence_ordinals: BTreeMap<String, u64>,
    pub remaining_obligation_ids: BTreeSet<String>,
    pub selected_routes: BTreeMap<String, Value>,
    pub obligation_orders: BTreeMap<String, Value>,
    pub deferred_node_ids: BTreeSet<String>,
    pub route_alternative_orders: BTreeMap<String, Value>,
    pub side_interval: Option<Value>,
    pub plan_bindings: BTreeMap<String, PlanBinding>,
    pub native_eligibility: Vec<Value>,
    pub policy_enabled: bool,
    pub assessments: Vec<StoredAssessment>,
    pub pending_moves: Vec<String>,
    pub native_intents: BTreeMap<String, Value>,
    pub legacy_intents: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ValidatedReassessment {
    pub review_standing: Value,
    pub assessment: Value,
    pub review: Value,
    pub digest: String,
}

// Shared strict JSON and review checks for both sets of controller events.
// Keep submitted values intact. Normalization is only for identity comparisons.
pub(super) fn require(ok: bool, message: &str) -> CoreResult<()> {
    if ok {
        Ok(())
    } else {
        Err(CoreError::Validation(message.into()))
    }
}

pub(super) fn validate_fields(v: &Value, keys: &str) -> CoreResult<()> {
    let obj = require_obj(v, "record")?;
    if obj.len() != keys.split_ascii_whitespace().count()
        || !keys.split_ascii_whitespace().all(|k| obj.contains_key(k))
    {
        return Err(CoreError::Validation(format!(
            "Expected exactly these fields [{keys}]"
        )));
    }
    Ok(())
}

pub(super) fn read_text(v: &Value) -> CoreResult<&str> {
    v.as_str()
        .filter(|s| !s.trim().is_empty() && !s.contains('\0'))
        .ok_or_else(|| CoreError::Validation("Expected nonempty text without NUL".into()))
}

pub(super) fn read_digest(v: &Value) -> CoreResult<&str> {
    let digest = read_text(v)?;
    validate_sha256_hex(digest)?;
    Ok(digest)
}

pub(super) fn read_list(v: &Value) -> CoreResult<&[Value]> {
    v.as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| CoreError::Validation("Expected an array".into()))
}

pub(super) fn read_strings(v: &Value) -> CoreResult<BTreeSet<&str>> {
    let mut result = BTreeSet::new();
    for item in read_list(v)? {
        require(result.insert(read_text(item)?), "Duplicate string in list")?;
    }
    Ok(result)
}

pub(super) fn validate_relative_path(path: &str) -> CoreResult<()> {
    let lower = path.to_ascii_lowercase();
    let framed = format!("/{lower}/");
    require(
        !path.contains(['\\', '\0', ':'])
            && !path.chars().any(char::is_control)
            && !framed.contains("/research/sources/sealed/")
            && !framed.contains("/research/probes/")
            && !lower.split('/').any(|s| {
                matches!(
                    s,
                    "" | "."
                        | ".."
                        | ".search"
                        | ".exactory"
                        | ".git"
                        | ".sealed"
                        | "sealed"
                        | "verifier"
                        | ".verifier"
                        | "verified-steps"
                        | "verifier-state"
                        | "verifier-keys"
                        | "verifier.lock"
                        | "step-locks"
                        | "verifier-key-v1.bin"
                        | "check-unit.json"
                ) || s.starts_with("verifier-key")
            }),
        "Expected a confined relative path",
    )
}

pub(super) fn validate_inputs(inputs: &Value) -> CoreResult<()> {
    let mut seen = BTreeSet::new();
    for input in read_list(inputs)? {
        validate_fields(input, "path digest kind")?;
        validate_relative_path(read_text(&input["path"])?)?;
        let kind = read_text(&input["kind"])?;
        require(
            matches!(kind, "artifact" | "blob")
                && seen.insert((kind, read_digest(&input["digest"])?)),
            "Unknown or duplicate review input",
        )?;
    }
    Ok(())
}

fn validate_provenance(v: &Value) -> CoreResult<()> {
    validate_fields(v, "source actor_id attestation_id")?;
    require(
        matches!(read_text(&v["source"])?, "host" | "operator"),
        "Invalid provenance source",
    )?;
    read_text(&v["actor_id"])?;
    read_text(&v["attestation_id"])?;
    Ok(())
}

fn validate_openness(v: &Value, claim_digest: &str) -> CoreResult<()> {
    if let Some(minimum) = v.get("minimum") {
        validate_fields(
            v,
            "outcome statement_digest evidence searched_at coverage reason minimum",
        )?;
        crate::openness::validate_openness_minimum(minimum)?;
    } else {
        validate_fields(
            v,
            "outcome statement_digest evidence searched_at coverage reason",
        )?;
    }
    require(
        matches!(
            read_text(&v["outcome"])?,
            "supported_open" | "already_solved" | "unresolved"
        ) && v["statement_digest"] == claim_digest,
        "Invalid openness finding or claim",
    )?;
    let evidence = read_strings(&v["evidence"])?;
    require(!evidence.is_empty(), "Missing openness evidence")?;
    for digest in evidence {
        validate_sha256_hex(digest)?;
    }
    read_text(&v["coverage"])?;
    read_text(&v["reason"])?;
    let date = read_text(&v["searched_at"])?;
    require(
        date.parse::<chrono::NaiveDate>()
            .is_ok_and(|d| d.to_string() == date),
        "Expected ISO search date",
    )
}

pub(super) fn validate_result_review<'a>(
    review: &Value,
    subject: &Value,
    claim_digest: &str,
    authors: impl IntoIterator<Item = &'a Value>,
) -> CoreResult<String> {
    let version = if let Some(v) = review.get("schema_version") {
        validate_fields(
            review,
            "schema_version subject_digest claim_digest reviewer decision findings",
        )?;
        require(matches!(v.as_u64(), Some(1 | 2)), "Unknown review version")?;
        v.as_u64().unwrap_or_default()
    } else {
        validate_fields(
            review,
            "subject_digest claim_digest reviewer decision findings",
        )?;
        1
    };
    let digest = compute_canonical_digest(subject)?;
    validate_sha256_hex(claim_digest)?;
    require(
        review["decision"] == "approve"
            && review["claim_digest"] == claim_digest
            && review["subject_digest"] == digest,
        "Result review must approve the exact subject and claim",
    )?;
    let reviewer = &review["reviewer"];
    validate_provenance(reviewer)?;
    for author in authors {
        validate_provenance(author)?;
        require(
            normalize_actor_id(read_text(&author["actor_id"])?)
                != normalize_actor_id(read_text(&reviewer["actor_id"])?)
                && read_text(&author["attestation_id"])?.trim()
                    != read_text(&reviewer["attestation_id"])?.trim(),
            "Independent reviewer and attestation required",
        )?;
    }
    let findings = &review["findings"];
    if version == 2 {
        validate_fields(
            findings,
            "statement assumptions scope dependencies policy openness",
        )?;
        validate_openness(&findings["openness"], claim_digest)?;
    } else {
        validate_fields(findings, "statement assumptions scope dependencies policy")?;
    }
    for key in [
        "statement",
        "assumptions",
        "scope",
        "dependencies",
        "policy",
    ] {
        read_text(&findings[key])?;
    }
    Ok(digest)
}

fn retained_failures(s: &StrategyContextSummary) -> BTreeMap<String, StrategyFailure> {
    let mut failures = s.strategy_failures.clone();
    for (id, observation) in &s.failure_observations {
        failures.insert(id.clone(), observation.failure.clone());
    }
    failures
}

fn build_evidence(s: &StrategyContextSummary) -> CoreResult<BTreeMap<String, Value>> {
    let mut evidence = BTreeMap::new();
    for (kind, records) in [
        ("checkpoint", &s.checkpoints),
        ("acceptance", &s.acceptances),
        ("invalidation", &s.invalidations),
    ] {
        for (id, record) in records {
            evidence.insert(format!("{kind}:{id}"), json!({"kind":kind,(kind):record}));
        }
    }
    for (id, mv) in &s.moves {
        let key = format!("{}:{}", read_text(&mv["node_id"])?, mv["move"]);
        let Some(receipt) = s
            .journal_receipts
            .get(&key)
            .or_else(|| s.journal_receipts.get(id))
        else {
            continue;
        };
        let line = s.journal_observations.get(id);
        let changed = receipt["problem_digest"] != mv["problem_digest"];
        if changed || line.is_none_or(|l| l["failure_signal_fired"] != false) {
            evidence.insert(format!("journal:{id}"),json!({"kind":"journal","node_id":mv["node_id"],
                "strategy":mv["strategy"],"problem_changed":changed,"problem_digest":receipt["problem_digest"],
                "journal_prefix_digest":receipt["journal_prefix_digest"],"observation":line}));
        }
    }
    for (id, run) in &s.runs {
        if run["status"] == "terminal" {
            evidence.insert(
                format!("run:{id}"),
                json!({"kind":"run","node_id":run["node_id"],"result_digest":run["result_digest"],
                "termination":run["termination"],"interpretation":s.run_interpretations.get(id)}),
            );
        }
    }
    for (id, failure) in &retained_failures(s) {
        require(
            id == &format!("strategy-failure:{}:{}", failure.node_id, failure.strategy),
            "Strategy failure identity mismatch",
        )?;
        let mut record = json!(failure);
        record["kind"] = json!("strategy_failure");
        if let Some(observation) = s.failure_observations.get(id) {
            require(
                observation.failure_seq > 0,
                "Missing failure event sequence",
            )?;
            record["failure_seq"] = json!(observation.failure_seq);
        }
        evidence.insert(id.clone(), record);
    }
    for (index, retreat) in s.retreats.iter().enumerate() {
        evidence.insert(
            format!("retreat:{}", index + 1),
            json!({"kind":"retreat","retreat":retreat}),
        );
    }
    for (key, record) in &mut evidence {
        if let Some(seq) = s.evidence_ordinals.get(key) {
            require(*seq > 0, "Missing evidence event sequence")?;
            record["evidence_seq"] = json!(seq);
        }
    }
    Ok(evidence)
}

fn build_inventory(s: &StrategyContextSummary) -> CoreResult<Vec<Value>> {
    let mut inventory = BTreeMap::new();
    for (id, node) in &s.nodes {
        if node["proposal_id"].is_null()
            || matches!(
                node["status"].as_str(),
                Some("finished" | "retreated" | "imported" | "retired")
            )
        {
            continue;
        }
        let pid = read_text(&node["proposal_id"])?;
        let proposal = node
            .get("admission")
            .or_else(|| s.proposals.get(pid))
            .unwrap_or(node);
        let record = proposal.get("record").unwrap_or(proposal);
        let claim_digest = compute_canonical_digest(&node["claim"])?;
        if let Some(pin) = node.get("claim_digest") {
            require(pin == &claim_digest, "Node claim digest changed")?;
        }
        for study in read_list(&record["studies"]["strategies"])? {
            let method = read_text(&study["method"])?;
            let row = json!({"node_id":id,"strategy":method,"study_digest":read_digest(&study["digest"])?,
                "claim_digest":claim_digest,"proposal_id":pid});
            require(
                inventory.insert((id, method), row).is_none(),
                "Duplicate admitted strategy",
            )?;
        }
    }
    Ok(inventory.into_values().collect())
}

fn read_pair(v: &Value) -> CoreResult<(&str, &str)> {
    Ok((read_text(&v["node_id"])?, read_text(&v["strategy"])?))
}

fn validate_plan(binding: &Value) -> CoreResult<()> {
    validate_fields(
        binding,
        "problem_digest preconditions_digest openings_digest ranking_digest",
    )?;
    for digest in require_obj(binding, "plan")?.values() {
        read_digest(digest)?;
    }
    Ok(())
}

pub fn build_strategy_context_data(s: &StrategyContextSummary) -> CoreResult<Value> {
    validate_sha256_hex(&s.contract_digest)?;
    require(!s.objective_id.trim().is_empty(), "Missing objective ID")?;
    let evidence = build_evidence(s)?;
    let inventory = build_inventory(s)?;
    let mut priorities = json!({"selected_routes":s.selected_routes,"obligation_orders":s.obligation_orders,
        "deferred_node_ids":s.deferred_node_ids,"route_alternative_orders":s.route_alternative_orders});
    if let Some(interval) = &s.side_interval
        && interval.get("instruction").is_some()
    {
        priorities["side_interval"] = interval.clone();
    }
    let mut context = json!({"objective_id":s.objective_id,"contract_digest":s.contract_digest,"evidence":evidence,
        "strategies":inventory,"remaining_obligation_ids":s.remaining_obligation_ids,"planning_priorities":priorities});
    let latest = s.assessments.last();
    // The predecessor binds the review, but a new assessment alone does not
    // create a new scientific reason to reassess.
    let changed = latest.is_some_and(|last| {
        let mut previous = last.context.clone();
        if let Some(obj) = previous.as_object_mut() {
            obj.remove("previous_assessment");
        }
        previous != context
    });
    if let Some(last) = latest {
        context["previous_assessment"] = json!({"id":last.id,"digest":last.digest});
    }
    let digest = compute_canonical_digest(&context)?;
    let mut stale = Vec::new();
    let bindings = json!(s.plan_bindings);
    for binding in s.plan_bindings.values() {
        validate_plan(&json!(binding))?;
    }
    if let Some(previous) = latest {
        for (id, expected) in
            require_obj(&previous.assessment["plan_bindings"], "previous bindings")?
        {
            if bindings.get(id) != Some(expected) {
                stale.push(id);
            }
        }
    }
    let mut eligibility = BTreeMap::new();
    for row in &s.native_eligibility {
        require(
            eligibility.insert(read_pair(row)?, row).is_none(),
            "Duplicate native eligibility",
        )?;
    }
    let required = !stale.is_empty()
        || latest.map_or(
            !evidence.is_empty() || priorities.get("side_interval").is_some(),
            |_| changed,
        );
    let total = s.pivot_literature_checks.len();
    let recent =
        &s.pivot_literature_checks[total.saturating_sub(MAX_STRATEGY_CONTEXT_PIVOT_CHECKS_COUNT)..];
    let pending = !s.pending_moves.is_empty()
        || !s.native_intents.is_empty()
        || !s.legacy_intents.is_empty()
        || s.runs.iter().any(|(id, r)| {
            r["status"] != "terminal"
                || (!r["computation_digest"].is_null() && !s.run_interpretations.contains_key(id))
        });
    let lineage: BTreeMap<_, _> = s
        .accounts
        .iter()
        .map(|(id, a)| (id, &a["lineage_owner"]))
        .collect();
    Ok(
        json!({"objective_id":s.objective_id,"revision":s.revision,"nodes":s.nodes,"retreats":s.retreats,
        "pivot_literature_checks_total":total,"pivot_literature_checks":recent,"recent_pivot_literature_checks":recent,
        "context":context,"context_digest":digest,"plan_bindings":bindings,"native_eligibility":eligibility.into_values().collect::<Vec<_>>(),
        "stale_plan_node_ids":stale,"required":required,"policy_enabled":s.policy_enabled,"upgrade_required":!s.policy_enabled,
        "assessment_id":latest.map(|a|&a.id),"assessment_digest":latest.map(|a|&a.digest),
        "pending_work":pending,"account_lineage":lineage,"original_claim_digest":s.original_claim_digest}),
    )
}

fn compute_claim_identity(claim: &Value) -> CoreResult<Value> {
    let mut normalized = claim.clone();
    if let Some(scope) = claim.get("scope") {
        normalized["scope"] = normalize_and_validate_scope(scope, true)?;
    }
    if let Some(ids) = claim.get("assumption_ids") {
        normalized["assumption_ids"] = json!(read_strings(ids)?);
    }
    Ok(normalized)
}

fn has_shared_lineage(current: &Value, node_id: &str, source_id: &str) -> CoreResult<bool> {
    let nodes = require_obj(&current["nodes"], "nodes")?;
    let mut frontier = vec![node_id];
    let mut seen = BTreeSet::new();
    while let Some(id) = frontier.pop() {
        if id == source_id {
            return Ok(true);
        }
        if !seen.insert(id) {
            continue;
        }
        let n = nodes
            .get(id)
            .ok_or_else(|| CoreError::Validation("Missing predecessor".into()))?;
        for key in ["logical_predecessor", "logical_parent"] {
            if !n[key].is_null() {
                frontier.push(read_text(&n[key])?);
            }
        }
        if let Some(ids) = n.get("logical_predecessors") {
            frontier.extend(read_strings(ids)?);
        }
    }
    let node = &nodes[node_id];
    let source = nodes
        .get(source_id)
        .ok_or_else(|| CoreError::Validation("Missing failure source".into()))?;
    let a = read_text(&node["account_id"])?;
    let b = read_text(&source["account_id"])?;
    let lineage = &current["account_lineage"];
    Ok(a == b
        || lineage[a].as_str().unwrap_or(a) == lineage[b].as_str().unwrap_or(b)
        || (!source["claim"].is_null()
            && compute_claim_identity(&node["claim"])?
                == compute_claim_identity(&source["claim"])?))
}

fn validate_references<'a>(
    ids: &'a Value,
    evidence: &Value,
    required: bool,
) -> CoreResult<BTreeSet<&'a str>> {
    let refs = read_strings(ids)?;
    require(
        (!required || !refs.is_empty()) && refs.iter().all(|id| evidence.get(*id).is_some()),
        "Unknown or missing assessment evidence",
    )?;
    Ok(refs)
}

fn validate_resolutions(
    row: &Value,
    current: &Value,
    failures: &BTreeMap<String, StrategyFailure>,
) -> CoreResult<()> {
    let evidence = &current["context"]["evidence"];
    let (node, method) = read_pair(row)?;
    let continuing = row["disposition"] == "continue";
    let mut related = BTreeMap::new();
    for (id, failure) in failures {
        if method == failure.strategy && has_shared_lineage(current, node, &failure.node_id)? {
            require(
                !continuing || failure.node_id != node,
                "A natively failed strategy needs a successor",
            )?;
            related.insert(id.as_str(), evidence[id]["failure_seq"].as_u64());
        }
    }
    for resolution in read_list(&row["failure_resolutions"])? {
        validate_fields(resolution, "failure_id changed_input evidence_ids")?;
        read_text(&resolution["changed_input"])?;
        let failure_seq = related
            .remove(read_text(&resolution["failure_id"])?)
            .ok_or_else(|| {
                CoreError::Validation("Unrelated or duplicate failure resolution".into())
            })?;
        let refs = validate_references(&resolution["evidence_ids"], evidence, true)?;
        require(
            refs.iter().any(|id| {
                let item = &evidence[*id];
                matches!(
                    item["kind"].as_str(),
                    Some("checkpoint" | "acceptance" | "journal" | "run")
                ) && failure_seq
                    .zip(item["evidence_seq"].as_u64())
                    .is_some_and(|(failure, seq)| seq > failure)
            }),
            "Retry requires new evidence after the failure",
        )?;
    }
    require(
        !continuing || related.is_empty(),
        "Missing changed-input evidence for inherited failure",
    )
}

const ASSESSMENT_FIELDS: &str = "context_digest author what_changed remaining_obligation_ids considered_failure_ids assessments plan_bindings strategy_order next_hypotheses no_new_hypothesis_reason";

fn validate_context_digest(current: &Value) -> CoreResult<String> {
    let digest = compute_canonical_digest(&current["context"])?;
    require(
        current["context_digest"] == digest,
        "Strategy context digest mismatch",
    )?;
    Ok(digest)
}

pub fn validate_reassessment_spec(
    spec: &Value,
    current_context: &Value,
    nonterminal_strategies: &[Value],
    retained_failures: &BTreeMap<String, StrategyFailure>,
    continuing_eligibility: &[Value],
    contract_claim: &Value,
    admission_authors: &[Value],
) -> CoreResult<ValidatedReassessment> {
    validate_reassessment_spec_verified(
        spec,
        &ProspectiveReviewContext {
            current: current_context,
            base_root: Path::new(""),
            verifier: &Unverified,
        },
        nonterminal_strategies,
        retained_failures,
        continuing_eligibility,
        contract_claim,
        admission_authors,
    )
}

fn validate_reassessment_spec_verified(
    spec: &Value,
    authority: &ProspectiveReviewContext<'_>,
    nonterminal_strategies: &[Value],
    retained_failures: &BTreeMap<String, StrategyFailure>,
    continuing_eligibility: &[Value],
    contract_claim: &Value,
    admission_authors: &[Value],
) -> CoreResult<ValidatedReassessment> {
    let current_context = authority.current;
    if spec.get("inputs").is_some() {
        validate_fields(spec, "assessment review inputs")?;
        validate_inputs(&spec["inputs"])?;
    } else {
        validate_fields(spec, "assessment review")?;
    }
    let a = &spec["assessment"];
    validate_fields(a, ASSESSMENT_FIELDS)?;
    let ctx = &current_context["context"];
    require(
        current_context["pending_work"] == false && current_context["policy_enabled"] == true,
        "Reconcile pending work and enable strategy policy before reassessment",
    )?;
    require(
        a["context_digest"] == validate_context_digest(current_context)?,
        "Stale assessment",
    )?;
    read_text(&a["what_changed"])?;
    require(
        read_strings(&a["remaining_obligation_ids"])?
            == read_strings(&ctx["remaining_obligation_ids"])?,
        "Residual obligations differ",
    )?;
    let evidence = &ctx["evidence"];
    let records = require_obj(evidence, "evidence")?;
    let considered = read_strings(&a["considered_failure_ids"])?;
    require(
        considered
            .iter()
            .copied()
            .eq(retained_failures.keys().map(String::as_str))
            && records
                .keys()
                .filter(|id| id.starts_with("strategy-failure:"))
                .eq(retained_failures.keys()),
        "Every retained failure must be considered",
    )?;
    for (id, failure) in retained_failures {
        let mut expected = json!(failure);
        expected["kind"] = json!("strategy_failure");
        for key in ["failure_seq", "evidence_seq"] {
            if let Some(seq) = evidence[id].get(key) {
                require(
                    seq.as_u64().is_some_and(|v| v > 0),
                    "Invalid controller sequence",
                )?;
                expected[key] = seq.clone();
            }
        }
        require(evidence[id] == expected, "Failure evidence changed")?;
    }
    require(
        read_list(&ctx["strategies"])? == nonterminal_strategies,
        "Strategy inventory changed",
    )?;
    let mut expected = BTreeSet::new();
    for row in nonterminal_strategies {
        require(
            expected.insert(read_pair(row)?),
            "Duplicate strategy in inventory",
        )?;
    }
    let mut eligible = BTreeSet::new();
    require(
        read_list(&current_context["native_eligibility"])? == continuing_eligibility,
        "Eligibility changed",
    )?;
    for row in continuing_eligibility {
        if row["eligible"] == true && read_list(&row["defects"])?.is_empty() {
            eligible.insert(read_pair(row)?);
        }
    }
    let mut continuing = BTreeSet::new();
    for row in read_list(&a["assessments"])? {
        validate_fields(
            row,
            "node_id strategy disposition reason next_action evidence_ids failure_resolutions",
        )?;
        let pair = read_pair(row)?;
        require(expected.remove(&pair), "Unknown or duplicate strategy")?;
        read_text(&row["reason"])?;
        read_text(&row["next_action"])?;
        validate_references(&row["evidence_ids"], evidence, !records.is_empty())?;
        validate_resolutions(row, current_context, retained_failures)?;
        match read_text(&row["disposition"])? {
            "continue" => {
                require(eligible.contains(&pair), "Ineligible continuing strategy")?;
                continuing.insert(pair);
            }
            "retire" | "revise" | "defer" => {}
            _ => return Err(CoreError::Validation("Invalid strategy disposition".into())),
        }
    }
    require(expected.is_empty(), "Missing strategy classification")?;
    let mut order = BTreeSet::new();
    for row in read_list(&a["strategy_order"])? {
        validate_fields(row, "node_id strategy")?;
        require(order.insert(read_pair(row)?), "Duplicate strategy in order")?;
    }
    require(
        order == continuing,
        "Strategy order differs from continuing strategies",
    )?;
    let nodes: BTreeSet<_> = continuing.iter().map(|(node, _)| *node).collect();
    let bindings = require_obj(&a["plan_bindings"], "plan bindings")?;
    require(
        nodes.into_iter().eq(bindings.keys().map(String::as_str)),
        "Incorrect continuing node bindings",
    )?;
    for (id, binding) in bindings {
        validate_plan(binding)?;
        require(
            current_context["plan_bindings"][id] == *binding,
            "Native plan changed",
        )?;
    }
    let hypotheses = read_list(&a["next_hypotheses"])?;
    if hypotheses.is_empty() {
        read_text(&a["no_new_hypothesis_reason"])?;
    } else {
        require(
            a["no_new_hypothesis_reason"].is_null(),
            "Conflicting hypothesis explanation",
        )?;
    }
    for h in hypotheses {
        validate_fields(h, "statement evidence_ids success_criterion failure_signal")?;
        for key in ["statement", "success_criterion", "failure_signal"] {
            read_text(&h[key])?;
        }
        validate_references(&h["evidence_ids"], evidence, !records.is_empty())?;
    }
    let digest = validate_result_review(
        &spec["review"],
        a,
        &compute_canonical_digest(contract_claim)?,
        std::iter::once(&a["author"]).chain(admission_authors),
    )?;
    Ok(ValidatedReassessment {
        review_standing: authority.verify("result", a, &spec["review"], spec.get("inputs"))?,
        assessment: a.clone(),
        review: spec["review"].clone(),
        digest,
    })
}

/// Append the reviewed projection. Revision and resource accounting belong to the reducer.
pub fn validate_and_apply_reassess(
    state: &mut StrategyContextSummary,
    spec: &Value,
    contract_claim: &Value,
    admission_authors: &[Value],
) -> CoreResult<Value> {
    validate_and_apply_reassess_verified(
        state,
        spec,
        contract_claim,
        admission_authors,
        Path::new(""),
        &Unverified,
    )
}

pub(crate) fn validate_and_apply_reassess_verified(
    state: &mut StrategyContextSummary,
    spec: &Value,
    contract_claim: &Value,
    admission_authors: &[Value],
    base_root: &Path,
    verifier: &dyn ProspectiveReviewVerifier,
) -> CoreResult<Value> {
    let current = build_strategy_context_data(state)?;
    let validated = validate_reassessment_spec_verified(
        spec,
        &ProspectiveReviewContext {
            current: &current,
            base_root,
            verifier,
        },
        read_list(&current["context"]["strategies"])?,
        &retained_failures(state),
        read_list(&current["native_eligibility"])?,
        contract_claim,
        admission_authors,
    )?;
    let standing = validated.review_standing.clone();
    require(
        !state.assessments.iter().any(|a| {
            a.review_standing["proof_digest"] == standing["proof_digest"]
                || a.review["reviewer"]["attestation_id"]
                    == validated.review["reviewer"]["attestation_id"]
        }),
        "Reused assessment attestation",
    )?;
    let event = json!(validated);
    state.assessments.push(StoredAssessment {
        id: format!("assessment-{:06}", state.assessments.len() + 1),
        predecessor_id: state.assessments.last().map(|r| r.id.clone()),
        recorded_revision: state
            .revision
            .checked_add(1)
            .ok_or_else(|| CoreError::Validation("Revision overflow".into()))?,
        context: current["context"].clone(),
        review_standing: standing,
        assessment: validated.assessment,
        review: validated.review,
        digest: validated.digest,
    });
    Ok(event)
}

/// Only the controller's pinned store or workspace verifier can supply this
/// observation. Neither the review spec nor its provenance labels are proof.
pub(crate) struct VerifiedProspectiveReviewStanding {
    pub packet_sha256: String,
    pub review_sha256: String,
    pub reviewer_id: String,
    pub attestation_id: String,
    pub proof_digest: String,
    pub assignment_id: Option<String>,
    pub subagent_id: Option<String>,
}

pub(crate) struct ProspectiveReviewAttestationRequest<'a> {
    pub packet: &'a Value,
    pub review: &'a Value,
}

/// Verify the observed output and independence against the pinned workspace.
/// Reject superseded assignments, reused artifacts, unverified isolation and
/// unbound openness records. Return digests from that observation.
pub(crate) trait ProspectiveReviewVerifier {
    fn verify(
        &self,
        request: &ProspectiveReviewAttestationRequest<'_>,
    ) -> CoreResult<VerifiedProspectiveReviewStanding>;

    fn verify_foundation_against_store(
        &self,
        _foundation: &Value,
    ) -> CoreResult<super::computation::VerifiedFoundationSnapshot> {
        Err(CoreError::Validation(
            "A pinned foundation store is required".into(),
        ))
    }
}

pub(super) struct Unverified;

impl ProspectiveReviewVerifier for Unverified {
    fn verify(
        &self,
        _: &ProspectiveReviewAttestationRequest<'_>,
    ) -> CoreResult<VerifiedProspectiveReviewStanding> {
        Err(CoreError::Validation(
            "Independent review attestation required".into(),
        ))
    }
}

pub(crate) struct ProspectiveReviewContext<'a> {
    pub current: &'a Value,
    pub base_root: &'a Path,
    pub verifier: &'a dyn ProspectiveReviewVerifier,
}

impl ProspectiveReviewContext<'_> {
    pub(super) fn verify(
        &self,
        kind: &str,
        subject: &Value,
        review: &Value,
        inputs: Option<&Value>,
    ) -> CoreResult<Value> {
        let reviewer = &review["reviewer"];
        let mut spec = json!({"kind":kind,"subject":subject,"claim_digest":review["claim_digest"],
            "reviewer":reviewer,"inputs":inputs.unwrap_or(&json!([]))});
        if let Some(minimum) = review.pointer("/findings/openness/minimum") {
            spec["openness"] = minimum.clone();
        }
        let packet = build_prospective_review_packet_at(self.base_root, &spec, self.current)?;
        require(
            review["decision"] == "approve"
                && review["subject_digest"] == packet["subject_digest"]
                && reviewer["source"] == "host",
            "Expected an observed host approval",
        )?;
        let request = ProspectiveReviewAttestationRequest {
            packet: &packet,
            review,
        };
        let observed = self.verifier.verify(&request)?;
        validate_sha256_hex(&observed.proof_digest)?;
        require(
            request.packet["packet_sha256"] == observed.packet_sha256
                && compute_canonical_digest(request.review)? == observed.review_sha256
                && reviewer["actor_id"] == observed.reviewer_id
                && reviewer["attestation_id"] == observed.attestation_id,
            "Review observation does not match the current packet and approval",
        )?;
        let mut standing = match (&observed.assignment_id, &observed.subagent_id) {
            (Some(id), None)
                if !id.trim().is_empty()
                    && observed.attestation_id == format!("review-assignment:{id}") =>
            {
                json!({"standing":"verified_assignment","assignment_id":id})
            }
            (None, Some(id))
                if !id.trim().is_empty()
                    && observed
                        .attestation_id
                        .strip_prefix("isolated-same-family:")
                        .is_some_and(|s| !s.trim().is_empty()) =>
            {
                json!({"standing":"isolated_same_family_review","independence_standing":"single_family_degraded",
                    "performer_independence":"isolated_same_family","subagent_id":id})
            }
            _ => {
                return Err(CoreError::Validation(
                    "Unverified reviewer assignment or isolation".into(),
                ));
            }
        };
        standing["packet_sha256"] = json!(observed.packet_sha256);
        standing["review_sha256"] = json!(observed.review_sha256);
        standing["reviewer_id"] = json!(observed.reviewer_id);
        standing["attestation_id"] = json!(observed.attestation_id);
        standing["proof_digest"] = json!(observed.proof_digest);
        Ok(standing)
    }
}

#[cfg(test)]
#[derive(Default)]
pub(super) struct TestVerifier {
    pub packet: Option<Value>,
    pub foundation: Option<Value>,
}

#[cfg(test)]
impl ProspectiveReviewVerifier for TestVerifier {
    fn verify(
        &self,
        req: &ProspectiveReviewAttestationRequest<'_>,
    ) -> CoreResult<VerifiedProspectiveReviewStanding> {
        let reviewer = &req.review["reviewer"];
        let attestation = read_text(&reviewer["attestation_id"])?;
        Ok(VerifiedProspectiveReviewStanding {
            packet_sha256: read_digest(
                self.packet.as_ref().unwrap_or(&req.packet["packet_sha256"]),
            )?
            .into(),
            review_sha256: compute_canonical_digest(req.review)?,
            reviewer_id: read_text(&reviewer["actor_id"])?.into(),
            attestation_id: attestation.into(),
            proof_digest: compute_canonical_digest(reviewer)?,
            assignment_id: attestation
                .strip_prefix("review-assignment:")
                .map(String::from),
            subagent_id: attestation
                .strip_prefix("isolated-same-family:")
                .map(String::from),
        })
    }

    fn verify_foundation_against_store(
        &self,
        _: &Value,
    ) -> CoreResult<super::computation::VerifiedFoundationSnapshot> {
        let f = self
            .foundation
            .as_ref()
            .ok_or_else(|| CoreError::Validation("Missing test store".into()))?;
        Ok(super::computation::VerifiedFoundationSnapshot {
            workspace: read_text(&f["workspace"])?.into(),
            revision: f["revision"].as_u64().unwrap_or_default(),
            snapshot_digest: read_digest(&f["snapshot_digest"])?.into(),
            preparation_digest: read_digest(&f["preparation_digest"])?.into(),
            claim_binding: f["claim_binding"].clone(),
            profile: read_text(&f["profile"])?.into(),
        })
    }
}

pub(crate) fn verify_and_capture_prospective_inputs(
    base_root: &Path,
    inputs: &[Value],
) -> CoreResult<Vec<Value>> {
    let mut remaining = super::MAX_REVIEW_ARTIFACT_BYTES;
    let mut seen = BTreeSet::new();
    let mut captured = Vec::new();
    for input in inputs {
        let kind = if input.get("role").is_some() {
            validate_fields(input, "path digest role")?;
            read_text(&input["role"])?;
            "artifact"
        } else {
            validate_fields(input, "path digest kind")?;
            read_text(&input["kind"])?
        };
        let path = read_text(&input["path"])?;
        let digest = read_digest(&input["digest"])?;
        require(
            matches!(kind, "artifact" | "blob") && seen.insert(path),
            "Duplicate or unknown review input",
        )?;
        let bytes = super::analytical::read_review_bytes(base_root, path, digest, remaining)?;
        remaining -= bytes.len() as u64;
        if kind == "blob" {
            let value = super::parse_strict_json(
                std::str::from_utf8(&bytes).map_err(|e| CoreError::Json(e.to_string()))?,
                super::DEFAULT_JSON_MAX_DEPTH,
            )?;
            require(
                compute_canonical_digest(&value)? == digest,
                "Expected canonical JSON blob",
            )?;
        }
        captured.push(
            json!({"kind":kind,"digest":digest,"path":path,"size":bytes.len(),"sha256":digest,
            "encoding":"base64","data":super::analytical::encode_base64(&bytes)}),
        );
    }
    Ok(captured)
}

pub fn build_prospective_review_packet(spec: &Value, current_context: &Value) -> CoreResult<Value> {
    // A caller without an authoritative root cannot export file inputs.
    build_prospective_review_packet_at(Path::new(""), spec, current_context)
}

pub(crate) fn build_prospective_review_packet_at(
    base_root: &Path,
    spec: &Value,
    current_context: &Value,
) -> CoreResult<Value> {
    if let Some(minimum) = spec.get("openness") {
        validate_fields(spec, "kind subject claim_digest reviewer inputs openness")?;
        crate::openness::validate_openness_minimum(minimum)?;
    } else {
        validate_fields(spec, "kind subject claim_digest reviewer inputs")?;
    }
    let kind = read_text(&spec["kind"])?;
    require(
        matches!(kind, "proposal" | "result" | "recovery"),
        "Unknown prospective review kind",
    )?;
    validate_inputs(&spec["inputs"])?;
    validate_provenance(&spec["reviewer"])?;
    if kind == "recovery" {
        require(
            spec["claim_digest"].is_null(),
            "Recovery cannot bind a claim",
        )?;
    } else {
        read_digest(&spec["claim_digest"])?;
    }
    let ctx = &current_context["context"];
    let objective = read_text(&ctx["objective_id"])?;
    let contract = read_digest(&ctx["contract_digest"])?;
    let current_digest = validate_context_digest(current_context)?;
    let subject = &spec["subject"];
    let fields = require_obj(subject, "prospective review subject")?;
    require(
        !fields.is_empty() && !fields.contains_key("review"),
        "Expected an unsigned review subject",
    )?;
    if kind != "recovery"
        && let Some(claim) = subject.get("claim")
    {
        require(
            claim.is_object() && compute_canonical_digest(claim)? == spec["claim_digest"],
            "Subject claim mismatch",
        )?;
    }
    let target = if kind == "proposal" {
        require(subject["claim"].is_object(), "Missing proposal claim")?;
        objective
    } else if kind == "recovery" {
        objective
    } else if let Some(context_digest) = subject.get("context_digest") {
        validate_fields(subject, ASSESSMENT_FIELDS)?;
        if !current_context["original_claim_digest"].is_null() {
            require(
                current_context["original_claim_digest"] == spec["claim_digest"],
                "Assessment claim mismatch",
            )?;
        }
        require(
            context_digest == &current_digest,
            "Stale assessment subject",
        )?;
        objective
    } else if !fields.contains_key("node_id") {
        require(
            subject.get("claim").is_some()
                || subject.get("snapshot_digest").is_some()
                || subject.get("acceptance_ids").is_some()
                || subject.get("checkpoint_id").is_some()
                || (subject["run_id"].is_string()
                    && subject["commands"].is_array()
                    && subject["claim_digest"] == spec["claim_digest"]
                    && read_digest(&subject["input_digest"]).is_ok()),
            "Unknown result subject",
        )?;
        if let Some(claim) = subject.get("claim_digest") {
            require(claim == &spec["claim_digest"], "Result claim mismatch")?;
        }
        objective
    } else {
        let node_id = read_text(&subject["node_id"])?;
        let node = &current_context["nodes"][node_id];
        require(node.is_object(), "Unknown subject node")?;
        if subject.get("proposal_digest").is_some() {
            if subject.get("foundation").is_some() {
                validate_fields(
                    subject,
                    "node_id proposal_digest previous_snapshot_digest foundation reason",
                )?;
            } else {
                validate_fields(subject, "node_id proposal_digest computation")?;
            }
            read_digest(&subject["proposal_digest"])?;
            if let Some(d) = node.get("proposal_digest") {
                require(d == &subject["proposal_digest"], "Stale proposal")?;
            }
        } else if fields.contains_key("claim") {
            require(
                matches!(
                    subject["kind"].as_str(),
                    Some("proof" | "obstruction" | "reduction" | "hypothesis")
                ),
                "Unknown checkpoint subject",
            )?;
            read_text(&subject["id"])?;
        } else {
            validate_fields(subject, "node_id task spec_without_input_review")?;
            let input = &subject["spec_without_input_review"];
            require(
                input.is_object()
                    && input.get("input_review").is_none()
                    && matches!(input["kind"].as_str(), Some("certificate" | "lean")),
                "Expected an unsigned verification input",
            )?;
            if let Some(task) = node.pointer("/admission/task") {
                require(task == &subject["task"], "Verification task mismatch")?;
            }
        }
        if let Some(claim) = node.get("claim") {
            require(
                spec["claim_digest"] == compute_canonical_digest(claim)?,
                "Claim mismatch",
            )?;
        }
        node_id
    };
    let subject_digest = compute_canonical_digest(subject)?;
    let mut packet = json!({"objective_id":objective,"contract_digest":contract,"target_id":target,"spec":spec,
        "subject_digest":subject_digest,"context":ctx,"assessment_id":current_context["assessment_id"],
        "assessment_digest":current_context["assessment_digest"],"plan_bindings":current_context["plan_bindings"]});
    let inputs = read_list(&spec["inputs"])?;
    if kind == "result" && subject.get("import_id").is_some() {
        for field in ["proposal_digest", "snapshot_digest"] {
            let pin = read_digest(&subject[field])?;
            require(
                inputs
                    .iter()
                    .any(|input| input["kind"] == "blob" && input["digest"] == pin),
                "Adoption allowance requires the exact proposal and snapshot blobs",
            )?;
        }
    }
    let mut all = inputs.to_vec();
    if let Some(artifacts) = subject.pointer("/spec_without_input_review/artifacts") {
        all.extend_from_slice(read_list(artifacts)?);
    }
    if !all.is_empty() {
        require(
            !base_root.as_os_str().is_empty(),
            "Review inputs require a pinned root",
        )?;
        let captured = verify_and_capture_prospective_inputs(base_root, &all)?;
        let descriptors: Vec<_> = captured
            .iter()
            .take(inputs.len())
            .map(|item| {
                json!({"kind":item["kind"],"digest":item["digest"],
                "artifact":{"path":item["path"],"size":item["size"],"sha256":item["sha256"]}})
            })
            .collect();
        packet["scientific_context"] =
            json!({"schema_version":1,"supplementary_inputs":descriptors});
        packet["evidence"] = json!(captured);
    }
    if let Some(minimum) = spec.get("openness") {
        packet["scientific_context"]["openness_minimum"] = minimum.clone();
    }
    let sha = compute_canonical_digest(&packet)?;
    Ok(
        json!({"protocol":"native-math-review-v1","target":target,"target_id":target,"objective_id":objective,
        "contract_digest":contract,"packet":packet,"subject_digest":subject_digest,"packet_sha256":sha,
        "subject_envelope":{"schema_version":2,"objective_id":objective,"contract_digest":contract,
            "target_id":target,"packet_sha256":sha,"subject_digest":subject_digest}}),
    )
}
#[cfg(test)]
mod tests {
    use super::*;

    fn sample_state() -> CoreResult<StrategyContextSummary> {
        let d = "a".repeat(64);
        serde_json::from_value(json!({
            "objective_id":"o","revision":9,"contract_digest":d,"policy_enabled":true,
            "nodes":{"n":{"id":"n","proposal_id":"p","status":"active","account_id":"a",
                "claim":{"statement":"test"},"admission":{"studies":{"strategies":[{"method":"m","digest":d}]}}}},
            "plan_bindings":{"n":{"problem_digest":d,"openings_digest":d,"ranking_digest":d,"preconditions_digest":d}},
            "native_eligibility":[{"node_id":"n","strategy":"m","eligible":true,"defects":[]}],
            "remaining_obligation_ids":["z","a"],
            "journal_observations":{"move1":{"failure_signal_fired":false}},
            "moves":{"move1":{"node_id":"n","strategy":"m","move":1,"problem_digest":d}},
            "journal_receipts":{"n:1":{"problem_digest":d,"journal_prefix_digest":d}}
        })).map_err(|e|CoreError::Json(e.to_string()))
    }

    fn make_author(id: &str) -> Value {
        json!({"actor_id":id,"attestation_id":format!("review-assignment:{id}"),"source":"host"})
    }

    fn make_spec(ctx: &Value) -> CoreResult<Value> {
        let a = json!({"author":make_author("writer"),"what_changed":"New inputs",
            "context_digest":ctx["context_digest"],"remaining_obligation_ids":["z","a"],
            "considered_failure_ids":[],"assessments":[{"node_id":"n","strategy":"m",
                "disposition":"continue","reason":"feasible","next_action":"try","evidence_ids":[],"failure_resolutions":[]}],
            "plan_bindings":ctx["plan_bindings"],"strategy_order":[{"node_id":"n","strategy":"m"}],
            "next_hypotheses":[],"no_new_hypothesis_reason":"still promising"});
        Ok(
            json!({"assessment":a,"review":{"reviewer":make_author("reader"),"decision":"approve",
            "claim_digest":compute_canonical_digest(&json!({"statement":"test"}))?,
            "subject_digest":compute_canonical_digest(&a)?,
            "findings":{"statement":"checked","assumptions":"checked","scope":"checked","dependencies":"checked","policy":"checked"}}}),
        )
    }

    fn apply_spec(state: &mut StrategyContextSummary, spec: &Value) -> CoreResult<Value> {
        validate_and_apply_reassess_verified(
            state,
            spec,
            &json!({"statement":"test"}),
            &[make_author("proposer")],
            Path::new("."),
            &TestVerifier::default(),
        )
    }

    #[test]
    fn reassessment_requires_current_verified_standing() -> CoreResult<()> {
        let mut state = sample_state()?;
        let ctx = build_strategy_context_data(&state)?;
        let spec = make_spec(&ctx)?;
        let claim = json!({"statement":"test"});
        assert!(validate_and_apply_reassess(&mut state, &spec, &claim, &[]).is_err());
        assert!(
            validate_reassessment_spec(
                &spec,
                &ctx,
                read_list(&ctx["context"]["strategies"])?,
                &state.strategy_failures,
                read_list(&ctx["native_eligibility"])?,
                &claim,
                &[]
            )
            .is_err()
        );
        let mut labels = spec.clone();
        labels["review"]["reviewer"]["attestation_id"] = json!("h2");
        assert!(apply_spec(&mut state, &labels).is_err());
        let event = apply_spec(&mut state, &spec)?;
        assert_eq!(event["review_standing"]["standing"], "verified_assignment");
        assert_eq!(
            state.assessments[0].review_standing,
            event["review_standing"]
        );
        let latest = build_strategy_context_data(&state)?;
        assert_ne!(latest["context_digest"], ctx["context_digest"]);
        assert!(apply_spec(&mut state, &spec).is_err());
        let mut next = make_spec(&latest)?;
        assert!(apply_spec(&mut state, &next).is_err());
        next["review"]["reviewer"]["attestation_id"] = json!("review-assignment:fresh");
        let stale = TestVerifier {
            packet: Some(event["review_standing"]["packet_sha256"].clone()),
            ..Default::default()
        };
        assert!(
            validate_and_apply_reassess_verified(
                &mut state,
                &next,
                &claim,
                &[],
                Path::new("."),
                &stale
            )
            .is_err()
        );
        next["review"]["reviewer"]["attestation_id"] = json!("isolated-same-family:session");
        let degraded = apply_spec(&mut state, &next)?;
        assert_eq!(
            degraded["review_standing"]["independence_standing"],
            "single_family_degraded"
        );
        assert_eq!(
            degraded["review_standing"]["performer_independence"],
            "isolated_same_family"
        );
        assert_eq!(state.assessments.len(), 2);
        Ok(())
    }

    #[test]
    fn result_packet_accepts_verifier_policy_and_checkpoint_subjects() -> CoreResult<()> {
        let ctx = build_strategy_context_data(&sample_state()?)?;
        let claim = &ctx["nodes"]["n"]["claim"];
        let digest = compute_canonical_digest(claim)?;
        let mut spec = json!({"kind":"result","claim_digest":digest,"reviewer":make_author("reader"),"inputs":[]});
        for subject in [
            json!({"schema_version":1,"run_id":"r","input_digest":"a".repeat(64),"claim_digest":digest,
                "commands":[],"declaration":null,"theorem_type_digest":null,"toolchain_digest":null}),
            json!({"id":"checkpoint-1","node_id":"n","kind":"proof","claim":claim,"obligation_id":"o"}),
        ] {
            spec["subject"] = subject.clone();
            assert_eq!(
                build_prospective_review_packet(&spec, &ctx)?["subject_digest"],
                compute_canonical_digest(&subject)?
            );
        }
        Ok(())
    }

    #[test]
    fn adoption_allowance_requires_both_blob_inputs() -> Result<(), Box<dyn std::error::Error>> {
        let tmp = tempfile::tempdir()?;
        let ctx = build_strategy_context_data(&sample_state()?)?;
        let proposal = b"{\"claim\":{}}";
        let snapshot = b"{\"files\":[]}";
        let pd = super::super::compute_sha256_hex(proposal);
        let sd = super::super::compute_sha256_hex(snapshot);
        std::fs::write(tmp.path().join("proposal"), proposal)?;
        std::fs::write(tmp.path().join("snapshot"), snapshot)?;
        let mut request = json!({"kind":"result","subject":{"import_id":"import-000001","proposal_digest":pd,
            "snapshot_digest":sd,"claim_digest":sd,"limits":{}},"claim_digest":sd,
            "reviewer":make_author("reader"),"inputs":[{"path":"proposal","kind":"blob","digest":pd}]});
        assert!(build_prospective_review_packet_at(tmp.path(), &request, &ctx).is_err());
        request["inputs"]
            .as_array_mut()
            .ok_or("Missing inputs")?
            .push(json!({"path":"snapshot","kind":"blob","digest":sd}));
        let packet = build_prospective_review_packet_at(tmp.path(), &request, &ctx)?;
        assert_eq!(read_list(&packet["packet"]["evidence"])?.len(), 2);
        std::fs::write(tmp.path().join("snapshot"), b"{\"files\":[]}\n")?;
        assert!(build_prospective_review_packet_at(tmp.path(), &request, &ctx).is_err());
        Ok(())
    }

    #[test]
    fn prospective_subjects_capture_immutable_inputs() -> Result<(), Box<dyn std::error::Error>> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let ctx = build_strategy_context_data(&sample_state()?)?;
        let path = root.join("input");
        std::fs::write(&path, b"abc")?;
        let digest = super::super::compute_sha256_hex(b"abc");
        let mut request = json!({"kind":"proposal","subject":{"claim":{"statement":"test"},"task":{"kind":"proof"}},
            "claim_digest":compute_canonical_digest(&json!({"statement":"test"}))?,"reviewer":make_author("reader"),
            "inputs":[{"path":"input","kind":"artifact","digest":digest}],
            "openness":{"schema_version":2,"statement":"test","searches":[],"neighbours":[]}});
        assert!(build_prospective_review_packet(&request, &ctx).is_err());
        let packet = build_prospective_review_packet_at(root, &request, &ctx)?;
        assert_eq!(
            packet["packet"]["scientific_context"]["openness_minimum"],
            request["openness"]
        );
        assert_eq!(
            packet["packet"]["scientific_context"]["supplementary_inputs"][0]["artifact"]["sha256"],
            digest
        );
        request["kind"] = json!("recovery");
        request["subject"] = json!({"snapshot_digest":digest});
        assert!(build_prospective_review_packet_at(root, &request, &ctx).is_err());
        request["claim_digest"] = Value::Null;
        build_prospective_review_packet_at(root, &request, &ctx)?;
        for bytes in [b"xyz".as_slice(), b""] {
            std::fs::write(&path, bytes)?;
            assert!(build_prospective_review_packet_at(root, &request, &ctx).is_err());
        }
        std::fs::remove_file(&path)?;
        assert!(build_prospective_review_packet_at(root, &request, &ctx).is_err());
        #[cfg(unix)]
        {
            let external = tempfile::tempdir()?;
            std::fs::write(external.path().join("file"), b"abc")?;
            std::os::unix::fs::symlink(external.path().join("file"), &path)?;
            assert!(build_prospective_review_packet_at(root, &request, &ctx).is_err());
        }
        assert_eq!(packet["packet"]["evidence"][0]["data"], "YWJj");
        Ok(())
    }

    #[test]
    fn context_tracks_scientific_evidence_but_ignores_ordinary_moves_and_pivots() -> CoreResult<()>
    {
        let mut s = sample_state()?;
        let old = build_strategy_context_data(&s)?;
        assert_eq!(old["context"]["evidence"], json!({}));
        assert_eq!(old["required"], false);
        assert_eq!(
            old["context"]["remaining_obligation_ids"],
            json!(["a", "z"])
        );
        s.pivot_literature_checks = (0..7).map(|n| json!(n)).collect();
        s.revision += 1;
        let ctx = build_strategy_context_data(&s)?;
        assert_eq!(ctx["context_digest"], old["context_digest"]);
        assert_eq!(
            ctx["recent_pivot_literature_checks"],
            json!([2, 3, 4, 5, 6])
        );
        assert_eq!(ctx["pivot_literature_checks_total"], 7);
        if let Some(r) = s.journal_receipts.get_mut("n:1") {
            r["problem_digest"] = json!("b".repeat(64));
        }
        s.checkpoints.insert("c".into(), json!({}));
        s.acceptances
            .insert("a".into(), json!({"invalidated":true}));
        s.retreats.push(json!({"reason":"cost"}));
        s.runs.insert(
            "r".into(),
            json!({"node_id":"n","status":"terminal","termination":"exit"}),
        );
        let changed = build_strategy_context_data(&s)?;
        assert_eq!(changed["required"], true);
        assert_eq!(changed, build_strategy_context_data(&s)?);
        for key in [
            "journal:move1",
            "run:r",
            "acceptance:a",
            "checkpoint:c",
            "retreat:1",
        ] {
            assert!(changed["context"]["evidence"][key].is_object());
        }
        Ok(())
    }

    #[test]
    fn reviewed_assessment_is_append_only_and_plan_drift_requires_refresh() -> CoreResult<()> {
        let mut s = sample_state()?;
        let spec = make_spec(&build_strategy_context_data(&s)?)?;
        let event = apply_spec(&mut s, &spec)?;
        assert_eq!(event["digest"], spec["review"]["subject_digest"]);
        let ctx = build_strategy_context_data(&s)?;
        assert_eq!(ctx["assessment_id"], "assessment-000001");
        assert_eq!(ctx["required"], false);
        if let Some(binding) = s.plan_bindings.get_mut("n") {
            binding.ranking_digest = "b".repeat(64);
        }
        let changed = build_strategy_context_data(&s)?;
        assert_eq!(changed["stale_plan_node_ids"], json!(["n"]));
        assert_eq!(changed["required"], true);
        assert!(apply_spec(&mut s, &spec).is_err());
        assert_eq!(s.assessments.len(), 1);
        s.selected_routes.insert("z".into(), json!("new"));
        assert_ne!(
            build_strategy_context_data(&s)?["context_digest"],
            ctx["context_digest"]
        );
        Ok(())
    }

    #[test]
    fn closed_assessment_requires_exact_inventory_residuals_eligibility_and_review()
    -> CoreResult<()> {
        let mut s = sample_state()?;
        let base = make_spec(&build_strategy_context_data(&s)?)?;
        for (field, bad) in [
            ("assessments", json!([])),
            ("context_digest", json!("a".repeat(64))),
            ("remaining_obligation_ids", json!(["z"])),
            ("strategy_order", json!([])),
            ("plan_bindings", json!({})),
            ("extra", Value::Null),
            ("no_new_hypothesis_reason", json!(" ")),
        ] {
            let mut spec = base.clone();
            spec["assessment"][field] = bad;
            spec["review"]["subject_digest"] =
                json!(compute_canonical_digest(&spec["assessment"])?);
            assert!(apply_spec(&mut s, &spec).is_err(), "{field}");
        }
        for (key, value) in [
            ("decision", json!("reject")),
            ("claim_digest", json!("a".repeat(64))),
            ("subject_digest", json!("a".repeat(64))),
            ("reviewer", make_author("Writer")),
            ("reviewer", make_author("proposer")),
            ("schema_version", json!(2)),
        ] {
            let mut spec = base.clone();
            spec["review"][key] = value;
            assert!(apply_spec(&mut s, &spec).is_err(), "{key}");
        }
        s.pending_moves.push("move".into());
        assert!(apply_spec(&mut s, &base).is_err());
        s.pending_moves.clear();
        s.native_eligibility[0]["eligible"] = json!(false);
        assert!(apply_spec(&mut s, &base).is_err());
        assert!(s.assessments.is_empty());
        Ok(())
    }

    #[test]
    fn related_successor_needs_newer_evidence_and_same_node_cannot_retry() -> CoreResult<()> {
        for (node, seq, ok) in [
            ("past", 3, false),
            ("past", 5, false),
            ("n", 12, false),
            ("past", 12, true),
        ] {
            for key in ["checkpoint:c", "acceptance:a", "run:r"] {
                let mut s = sample_state()?;
                s.nodes.insert(
                    "past".into(),
                    json!({"status":"retreated","account_id":"a"}),
                );
                let fid = format!("strategy-failure:{node}:m");
                s.strategy_failures.insert(
                    fid.clone(),
                    StrategyFailure {
                        node_id: node.into(),
                        strategy: "m".into(),
                        revision: 99,
                        observation: "failure".into(),
                        problem_digest: None,
                        source: json!({}),
                    },
                );
                s.checkpoints.insert("c".into(), json!({}));
                s.acceptances
                    .insert("a".into(), json!({"status":"accepted"}));
                s.runs.insert("r".into(), json!({"status":"terminal"}));
                s.evidence_ordinals.insert(key.into(), seq);
                s.failure_observations.insert(
                    fid.clone(),
                    FailureObservation {
                        failure_seq: 5,
                        failure: s.strategy_failures[&fid].clone(),
                    },
                );
                let before = build_strategy_context_data(&s)?;
                s.strategy_failures.clear();
                assert_eq!(before, build_strategy_context_data(&s)?);
                assert_eq!(before["context"]["evidence"][&fid]["failure_seq"], 5);
                let mut spec = make_spec(&build_strategy_context_data(&s)?)?;
                spec["assessment"]["considered_failure_ids"] = json!([fid]);
                spec["assessment"]["assessments"][0]["evidence_ids"] = json!([key]);
                spec["review"]["subject_digest"] =
                    json!(compute_canonical_digest(&spec["assessment"])?);
                assert!(apply_spec(&mut s, &spec).is_err());
                spec["assessment"]["assessments"][0]["failure_resolutions"] = json!([{"failure_id":fid,
                "changed_input":"new bound","evidence_ids":[key]}]);
                spec["review"]["subject_digest"] =
                    json!(compute_canonical_digest(&spec["assessment"])?);
                assert_eq!(apply_spec(&mut s, &spec).is_ok(), ok);
            }
        }
        Ok(())
    }

    #[test]
    fn prospective_packet_binds_exact_subject_and_current_context() -> CoreResult<()> {
        let ctx = build_strategy_context_data(&sample_state()?)?;
        let spec = make_spec(&ctx)?;
        let mut request = json!({"kind":"result","subject":spec["assessment"],"inputs":[],
            "claim_digest":spec["review"]["claim_digest"],"reviewer":make_author("reader")});
        let packet = build_prospective_review_packet(&request, &ctx)?;
        assert_eq!(packet["subject_digest"], spec["review"]["subject_digest"]);
        assert_eq!(
            packet["subject_envelope"]["packet_sha256"],
            compute_canonical_digest(&packet["packet"])?
        );
        request["subject"]["context_digest"] = json!("f".repeat(64));
        assert!(build_prospective_review_packet(&request, &ctx).is_err());
        Ok(())
    }

    #[test]
    fn successor_claim_or_logical_ancestor_keeps_failure_relevant() -> CoreResult<()> {
        for mode in ["claim", "logical", "lineage"] {
            let mut s = sample_state()?;
            let mut source = json!({"status":"retreated","account_id":"old"});
            if let Some(node) = s.nodes.get_mut("n") {
                match mode {
                    "claim" => {
                        source["claim"] = json!({"statement":"test","scope":{"kind":"case_ids","case_ids":["x","y"]}});
                        node["claim"] = json!({"statement":"test","scope":{"kind":"case_ids","case_ids":["y","x"]}});
                    }
                    "logical" => node["logical_predecessors"] = json!(["old"]),
                    _ => {
                        s.accounts
                            .insert("a".into(), json!({"lineage_owner":"old"}));
                        s.accounts
                            .insert("old".into(), json!({"lineage_owner":"old"}));
                    }
                }
            }
            s.nodes.insert("old".into(), source);
            s.strategy_failures.insert(
                "strategy-failure:old:m".into(),
                StrategyFailure {
                    node_id: "old".into(),
                    strategy: "m".into(),
                    revision: 1,
                    observation: "failed".into(),
                    problem_digest: None,
                    source: json!({}),
                },
            );
            let mut spec = make_spec(&build_strategy_context_data(&s)?)?;
            spec["assessment"]["considered_failure_ids"] = json!(["strategy-failure:old:m"]);
            spec["assessment"]["assessments"][0]["evidence_ids"] =
                json!(["strategy-failure:old:m"]);
            spec["review"]["subject_digest"] =
                json!(compute_canonical_digest(&spec["assessment"])?);
            assert!(apply_spec(&mut s, &spec).is_err(), "{mode}");
            spec["assessment"]["assessments"][0]["disposition"] = json!("retire");
            spec["assessment"]["plan_bindings"] = json!({});
            spec["assessment"]["strategy_order"] = json!([]);
            spec["review"]["subject_digest"] =
                json!(compute_canonical_digest(&spec["assessment"])?);
            apply_spec(&mut s, &spec)?;
        }
        Ok(())
    }

    #[test]
    fn packet_rejects_wrong_root_claim_and_changes_after_review() -> CoreResult<()> {
        let mut s = sample_state()?;
        let mut ctx = build_strategy_context_data(&s)?;
        let spec = make_spec(&ctx)?;
        ctx["original_claim_digest"] = spec["review"]["claim_digest"].clone();
        let mut request = json!({"kind":"result","subject":spec["assessment"],"inputs":[],
            "claim_digest":spec["review"]["claim_digest"],"reviewer":make_author("reader")});
        let packet = build_prospective_review_packet(&request, &ctx)?;
        request["claim_digest"] = json!("e".repeat(64));
        assert!(build_prospective_review_packet(&request, &ctx).is_err());
        request["claim_digest"] = spec["review"]["claim_digest"].clone();
        apply_spec(&mut s, &spec)?;
        let current = build_strategy_context_data(&s)?;
        assert!(build_prospective_review_packet(&request, &current).is_err());
        request["subject"]["context_digest"] = current["context_digest"].clone();
        let after = build_prospective_review_packet(&request, &current)?;
        assert_ne!(packet["packet_sha256"], after["packet_sha256"]);
        Ok(())
    }

    #[test]
    fn v2_review_and_hypotheses_require_current_evidence() -> CoreResult<()> {
        let mut s = sample_state()?;
        s.checkpoints.insert("c".into(), json!({"id":"c"}));
        let mut spec = make_spec(&build_strategy_context_data(&s)?)?;
        spec["assessment"]["assessments"][0]["evidence_ids"] = json!(["checkpoint:c"]);
        spec["assessment"]["no_new_hypothesis_reason"] = Value::Null;
        spec["assessment"]["next_hypotheses"] = json!([{"statement":"bounded","success_criterion":"proven",
            "failure_signal":"unbounded","evidence_ids":["unknown"]}]);
        spec["review"]["schema_version"] = json!(2);
        spec["review"]["findings"]["openness"] = json!({"statement_digest":spec["review"]["claim_digest"],
            "outcome":"supported_open","evidence":["a".repeat(64)],"searched_at":"2026-12-19","coverage":"current","reason":"open"});
        spec["review"]["subject_digest"] = json!(compute_canonical_digest(&spec["assessment"])?);
        assert!(apply_spec(&mut s, &spec).is_err());
        spec["assessment"]["next_hypotheses"][0]["evidence_ids"] = json!(["checkpoint:c"]);
        spec["review"]["subject_digest"] = json!(compute_canonical_digest(&spec["assessment"])?);
        apply_spec(&mut s, &spec)?;
        Ok(())
    }
}
