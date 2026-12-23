//! Additive conjecturer Lean-first cashout records, audits, and read-only bundle export.

use std::collections::BTreeSet;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::{CoreError, CoreResult};
use crate::lean_cashout::{
    CashoutAxiomStatus, CashoutKernel, CashoutOrigin, CashoutSemanticCorrespondenceStanding,
    CashoutTheoremEvidence, CashoutTheoremOutcome, CashoutUnitKind, CashoutUpstreamReadiness,
    CashoutVerificationStanding, LEAN_FIRST_AUDIT_PROTOCOL_V1, LeanCashoutBundle, LeanCashoutEntry,
    LeanCashoutSource, build_lean_cashout_entry, compute_event_history_digest,
    finalize_lean_cashout_bundle, validate_non_blank,
};
use crate::math_search::{
    FORMAL_CORRESPONDENCE_DIRECT, FormalTargetCheckOptions, MAX_WITNESS_WORK_UNITS,
    STEP_VERIFIER_STANDING_PRODUCTION, WitnessWorkBudget, canonicalize_formal_target_with_options,
    compute_native_step_verification_key,
};
use crate::problem::compute_statement_digest;
use crate::problem_v7::{
    AuthenticatedLeanAcceptanceCheck, ClaimRef, VerificationStanding,
    authenticate_delivered_native_acceptance_closure_with_budget, parse_stored_v7_auxiliary_claims,
    validate_authenticated_lean_acceptance_in_snapshot, validate_v2_native_attempt_current_pointer,
};
use crate::problem_v8::{
    CorrectionStandingStatus, collect_lineage_closure, compute_correction_standing,
    effect_to_correction_status,
};
use crate::review::{normalize_actor_id, put_immutable_record};
use crate::store::{
    ArtifactStore, ResearchStore, StoreSnapshot, compute_canonical_digest, validate_sha256_hex,
};

pub const PROBLEM_LEAN_CASHOUT_RECORD_KIND: &str = "problem_lean_cashout";
pub const PROBLEM_LEAN_FIRST_AUDIT_RECORD_KIND: &str = "problem_lean_first_audit";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProblemCashoutProposal {
    pub entry_id: String,
    pub unit_kind: CashoutUnitKind,
    pub statement_summary: String,
    #[serde(default)]
    pub lineage_ids: Vec<String>,
    #[serde(default)]
    pub subject_statement_id: Option<String>,
    #[serde(default)]
    pub native_attempt_id: Option<String>,
    #[serde(default)]
    pub acceptance_id: Option<String>,
    #[serde(default)]
    pub auxiliary_value_id: Option<String>,
    #[serde(default)]
    pub auxiliary_claim_id: Option<String>,
    #[serde(default)]
    pub compression_rationale: Option<String>,
    #[serde(default)]
    pub upstream_readiness: Option<CashoutUpstreamReadiness>,
    #[serde(default)]
    pub unformalized_reason: Option<String>,
    #[serde(default)]
    pub expected_verified: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProblemLeanCashoutPayload {
    pub id: String,
    pub entries: Vec<ProblemCashoutProposal>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeanFirstAuditVerdict {
    Approved,
    RequiresReview,
    Rejected,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProblemLeanFirstAuditPayload {
    pub protocol: String,
    pub id: String,
    pub cashout_record_id: String,
    pub cashout_entry_id: String,
    pub reviewer_actor_id: String,
    pub author_actor_id: String,
    pub proposer_actor_id: String,
    pub subject_digest: String,
    pub formal_artifact_digests: Vec<String>,
    pub semantic_correspondence_verdict: LeanFirstAuditVerdict,
    pub definition_choices_audit: String,
    pub mathlib_convenience_check: String,
    pub contribution_assessment: String,
}

fn validate_problem_lean_cashout_payload(
    snap: &StoreSnapshot,
    payload: &Value,
) -> CoreResult<(String, Value)> {
    let parsed: ProblemLeanCashoutPayload = serde_json::from_value(payload.clone())
        .map_err(|err| CoreError::Validation(format!("problem_cashout_invalid: {err}")))?;
    validate_non_blank(&parsed.id, "id")?;
    let mut seen_entry_ids = BTreeSet::new();
    for (idx, entry) in parsed.entries.iter().enumerate() {
        let label = format!("entries[{idx}]");
        validate_non_blank(&entry.entry_id, &format!("{label}.entry_id"))?;
        if !seen_entry_ids.insert(entry.entry_id.clone()) {
            return Err(CoreError::Validation(format!(
                "problem_cashout_invalid: duplicate entry_id '{}'",
                entry.entry_id
            )));
        }
        validate_non_blank(
            &entry.statement_summary,
            &format!("{label}.statement_summary"),
        )?;
        if let Some(ref r) = entry.compression_rationale {
            validate_non_blank(r, &format!("{label}.compression_rationale"))?;
        }
        if let Some(ref reason) = entry.unformalized_reason {
            validate_non_blank(reason, &format!("{label}.unformalized_reason"))?;
            if entry.expected_verified == Some(true) {
                return Err(CoreError::Validation(format!(
                    "problem_cashout_invalid: {label} sets both unformalized_reason and expected_verified=true"
                )));
            }
        }
        for lid in &entry.lineage_ids {
            validate_non_blank(lid, &format!("{label}.lineage_ids"))?;
            if snap.get_record("problem_lineage", lid).is_none() {
                return Err(CoreError::Validation(format!(
                    "problem_cashout_invalid: {label} references unknown problem_lineage '{lid}'"
                )));
            }
        }
        if let Some(ref sid) = entry.subject_statement_id
            && snap.get_record("problem_statement", sid).is_none()
        {
            return Err(CoreError::Validation(format!(
                "problem_cashout_invalid: {label} references unknown problem_statement '{sid}'"
            )));
        }
        match (&entry.native_attempt_id, &entry.acceptance_id) {
            (Some(aid), Some(acc_id)) => {
                let native = snap.get_record("native_attempt", aid).ok_or_else(|| {
                    CoreError::Validation(format!(
                        "problem_cashout_invalid: {label} references unknown native_attempt '{aid}'"
                    ))
                })?;
                let has_acc = native
                    .get("acceptances")
                    .and_then(Value::as_array)
                    .is_some_and(|arr| {
                        arr.iter()
                            .any(|a| a.get("id").and_then(Value::as_str) == Some(acc_id.as_str()))
                    });
                if !has_acc {
                    return Err(CoreError::Validation(format!(
                        "problem_cashout_invalid: {label} acceptance_id '{acc_id}' missing from native_attempt '{aid}'"
                    )));
                }
            }
            (None, None) => {}
            _ => {
                return Err(CoreError::Validation(format!(
                    "problem_cashout_invalid: {label} must supply both native_attempt_id and acceptance_id or neither"
                )));
            }
        }
        match (&entry.auxiliary_value_id, &entry.auxiliary_claim_id) {
            (Some(vid), Some(cid)) => {
                let val_rec = snap.get_record("problem_value", vid).ok_or_else(|| {
                    CoreError::Validation(format!(
                        "problem_cashout_invalid: {label} references unknown problem_value '{vid}'"
                    ))
                })?;
                let claims = parse_stored_v7_auxiliary_claims(val_rec)?;
                if !claims.iter().any(|c| c.id == *cid) {
                    return Err(CoreError::Validation(format!(
                        "problem_cashout_invalid: {label} auxiliary_claim_id '{cid}' missing from problem_value '{vid}'"
                    )));
                }
            }
            (None, None) => {}
            _ => {
                return Err(CoreError::Validation(format!(
                    "problem_cashout_invalid: {label} must supply both auxiliary_value_id and auxiliary_claim_id or neither"
                )));
            }
        }
    }
    let stored = serde_json::to_value(&parsed).map_err(|e| CoreError::Json(e.to_string()))?;
    Ok((parsed.id, stored))
}

pub fn preview_problem_lean_cashout(workspace: &Path, payload: &Value) -> CoreResult<Value> {
    let store = ResearchStore::open(workspace, false)?;
    let snap = store.load_snapshot()?;
    let (id, stored) = validate_problem_lean_cashout_payload(&snap, payload)?;
    Ok(json!({
        "valid": true,
        "id": id,
        "record": stored,
    }))
}

pub fn record_problem_lean_cashout(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let store = ResearchStore::open(workspace, false)?;
    let payload_for_tx = payload.clone();
    store.mutate(
        "problem.lean_cashout",
        payload,
        expected_revision,
        request_id,
        |tx| {
            let snap = store.load_snapshot()?;
            let (id, stored) = validate_problem_lean_cashout_payload(&snap, &payload_for_tx)?;
            put_immutable_record(tx, PROBLEM_LEAN_CASHOUT_RECORD_KIND, &id, stored.clone())?;
            Ok(stored)
        },
    )
}

fn validate_problem_lean_first_audit_payload(
    snap: &StoreSnapshot,
    payload: &Value,
) -> CoreResult<(String, Value)> {
    let mut parsed: ProblemLeanFirstAuditPayload = serde_json::from_value(payload.clone())
        .map_err(|err| CoreError::Validation(format!("lean_first_audit_invalid: {err}")))?;
    if parsed.protocol != LEAN_FIRST_AUDIT_PROTOCOL_V1 {
        return Err(CoreError::Validation(format!(
            "lean_first_audit_invalid: protocol must be '{LEAN_FIRST_AUDIT_PROTOCOL_V1}'"
        )));
    }
    validate_non_blank(&parsed.id, "id")?;
    validate_non_blank(&parsed.cashout_record_id, "cashout_record_id")?;
    validate_non_blank(&parsed.cashout_entry_id, "cashout_entry_id")?;
    validate_non_blank(&parsed.definition_choices_audit, "definition_choices_audit")?;
    validate_non_blank(
        &parsed.mathlib_convenience_check,
        "mathlib_convenience_check",
    )?;
    validate_non_blank(&parsed.contribution_assessment, "contribution_assessment")?;
    validate_sha256_hex(&parsed.subject_digest)?;
    if parsed.formal_artifact_digests.is_empty() {
        return Err(CoreError::Validation(
            "lean_first_audit_invalid: formal_artifact_digests must be non-empty".into(),
        ));
    }
    for dig in &parsed.formal_artifact_digests {
        validate_sha256_hex(dig)?;
    }
    parsed.formal_artifact_digests.sort();
    parsed.formal_artifact_digests.dedup();

    validate_non_blank(&parsed.reviewer_actor_id, "reviewer_actor_id")?;
    validate_non_blank(&parsed.author_actor_id, "author_actor_id")?;
    validate_non_blank(&parsed.proposer_actor_id, "proposer_actor_id")?;
    let reviewer = normalize_actor_id(&parsed.reviewer_actor_id);
    let author = normalize_actor_id(&parsed.author_actor_id);
    let proposer = normalize_actor_id(&parsed.proposer_actor_id);
    if reviewer == author || reviewer == proposer {
        return Err(CoreError::Validation(
            "lean_first_audit_independence_violation: reviewer_actor_id must be disjoint from author_actor_id and proposer_actor_id"
                .into(),
        ));
    }

    let cashout_rec = snap
        .get_record(PROBLEM_LEAN_CASHOUT_RECORD_KIND, &parsed.cashout_record_id)
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "lean_first_audit_invalid: unknown problem_lean_cashout record '{}'",
                parsed.cashout_record_id
            ))
        })?;
    let target_entry = cashout_rec
        .get("entries")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter().find(|e| {
                e.get("entry_id").and_then(Value::as_str) == Some(&parsed.cashout_entry_id)
            })
        })
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "lean_first_audit_invalid: entry '{}' missing from problem_lean_cashout '{}'",
                parsed.cashout_entry_id, parsed.cashout_record_id
            ))
        })?;

    // Check reviewer independence against recorded workspace, cashout, and statement actors too.
    let mut disallowed_actors: BTreeSet<String> = BTreeSet::new();
    disallowed_actors.insert(author.clone());
    disallowed_actors.insert(proposer.clone());
    let collect_actor_fields = |obj: &Value, out: &mut BTreeSet<String>| {
        for key in ["author", "author_actor_id", "proposer", "proposer_actor_id"] {
            if let Some(raw) = obj.get(key).and_then(Value::as_str) {
                let norm = normalize_actor_id(raw);
                if !norm.is_empty() {
                    out.insert(norm);
                }
            }
        }
        if let Some(arr) = obj.get("authors").and_then(Value::as_array) {
            for item in arr {
                if let Some(raw) = item.as_str() {
                    let norm = normalize_actor_id(raw);
                    if !norm.is_empty() {
                        out.insert(norm);
                    }
                }
            }
        }
        if let Some(prov) = obj.get("authoring_provenance") {
            for key in ["author_id", "actor_id", "session_actor_id"] {
                if let Some(raw) = prov.get(key).and_then(Value::as_str) {
                    let norm = normalize_actor_id(raw);
                    if !norm.is_empty() {
                        out.insert(norm);
                    }
                }
            }
        }
    };
    if let Some(meta) = snap.get_record("problem_meta", "workspace") {
        collect_actor_fields(meta, &mut disallowed_actors);
    }
    collect_actor_fields(cashout_rec, &mut disallowed_actors);
    collect_actor_fields(target_entry, &mut disallowed_actors);
    if let Some(sid) = target_entry
        .get("subject_statement_id")
        .and_then(Value::as_str)
        && let Some(stmt) = snap.get_record("problem_statement", sid)
    {
        collect_actor_fields(stmt, &mut disallowed_actors);
    }
    if disallowed_actors.contains(&reviewer) {
        return Err(CoreError::Validation(
            "lean_first_audit_independence_violation: reviewer_actor_id must be disjoint from recorded workspace, statement, and cashout authors/proposers"
                .into(),
        ));
    }
    parsed.reviewer_actor_id = reviewer;
    parsed.author_actor_id = author;
    parsed.proposer_actor_id = proposer;
    let core_val = serde_json::to_value(&parsed).map_err(|e| CoreError::Json(e.to_string()))?;
    let audit_digest = compute_canonical_digest(&core_val)?;
    let mut stored = core_val;
    if let Some(obj) = stored.as_object_mut() {
        obj.insert("audit_digest".into(), Value::String(audit_digest));
    }
    Ok((parsed.id, stored))
}

pub fn preview_problem_lean_first_audit(workspace: &Path, payload: &Value) -> CoreResult<Value> {
    let store = ResearchStore::open(workspace, false)?;
    let snap = store.load_snapshot()?;
    let (id, stored) = validate_problem_lean_first_audit_payload(&snap, payload)?;
    Ok(json!({
        "valid": true,
        "id": id,
        "record": stored,
    }))
}

pub fn record_problem_lean_first_audit(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let store = ResearchStore::open(workspace, false)?;
    let payload_for_tx = payload.clone();
    store.mutate(
        "problem.lean_first_audit",
        payload,
        expected_revision,
        request_id,
        |tx| {
            let snap = store.load_snapshot()?;
            let (id, stored) = validate_problem_lean_first_audit_payload(&snap, &payload_for_tx)?;
            put_immutable_record(
                tx,
                PROBLEM_LEAN_FIRST_AUDIT_RECORD_KIND,
                &id,
                stored.clone(),
            )?;
            Ok(stored)
        },
    )
}

fn compute_subject_digest(
    snap: &StoreSnapshot,
    proposal: &ProblemCashoutProposal,
) -> CoreResult<String> {
    if let Some(ref sid) = proposal.subject_statement_id {
        let stmt = snap.get_record("problem_statement", sid).ok_or_else(|| {
            CoreError::Validation(format!(
                "problem_cashout_invalid: unknown problem_statement '{sid}'"
            ))
        })?;
        compute_statement_digest(stmt)
    } else {
        compute_canonical_digest(&json!({
            "unit_kind": proposal.unit_kind,
            "statement_summary": proposal.statement_summary,
        }))
    }
}

fn extract_statement_lineage_id(snap: &StoreSnapshot, stmt: &Value) -> Option<String> {
    stmt.get("lineage_id")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| {
            stmt.get("candidate_id")
                .and_then(Value::as_str)
                .and_then(|cid| snap.get_record("problem_candidate", cid))
                .and_then(|cand| cand.get("lineage_id"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
}

fn is_subject_corrected(snap: &StoreSnapshot, proposal: &ProblemCashoutProposal) -> bool {
    if proposal.subject_statement_id.is_none() && proposal.lineage_ids.is_empty() {
        return compute_correction_standing(snap, None, None).status
            != CorrectionStandingStatus::Clean;
    }
    let workspace_slug = snap
        .get_record("problem_meta", "workspace")
        .and_then(|m| m.get("slug"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let mut seed_lineages: BTreeSet<String> = proposal.lineage_ids.iter().cloned().collect();
    let mut relevant_statement_ids: BTreeSet<String> = BTreeSet::new();
    if let Some(ref sid) = proposal.subject_statement_id {
        relevant_statement_ids.insert(sid.clone());
        if let Some(stmt) = snap.get_record("problem_statement", sid)
            && let Some(lid) = extract_statement_lineage_id(snap, stmt)
        {
            seed_lineages.insert(lid);
        }
    }
    let lineage_closure = collect_lineage_closure(snap, workspace_slug, &seed_lineages);
    for (sid, srec) in snap.list_kind("problem_statement") {
        if let Some(lid) = extract_statement_lineage_id(snap, &srec)
            && lineage_closure.contains(&(workspace_slug.to_string(), lid))
        {
            relevant_statement_ids.insert(sid);
        }
    }
    let mut relevant_post_ids: BTreeSet<String> = BTreeSet::new();
    for (pid, prec) in snap.list_kind("problem_post") {
        if let Some(sid) = prec.get("statement_id").and_then(Value::as_str)
            && relevant_statement_ids.contains(sid)
        {
            relevant_post_ids.insert(pid);
        }
    }
    let is_non_clean = |rec: &Value| -> bool {
        let Some(effect) = rec.get("effect").and_then(Value::as_str) else {
            return false;
        };
        let confirmed = rec.get("confirmed").and_then(Value::as_bool) == Some(true);
        effect_to_correction_status(effect, confirmed) != CorrectionStandingStatus::Clean
    };
    if !relevant_statement_ids.is_empty() {
        for rec in snap.list_kind("problem_claim_correction").into_values() {
            if rec
                .get("statement_id")
                .and_then(Value::as_str)
                .is_some_and(|sid| relevant_statement_ids.contains(sid))
                && is_non_clean(&rec)
            {
                return true;
            }
        }
    }
    if !relevant_post_ids.is_empty() {
        for rec in snap.list_kind("problem_post_fact").into_values() {
            if rec
                .get("post_id")
                .and_then(Value::as_str)
                .is_some_and(|pid| relevant_post_ids.contains(pid))
                && is_non_clean(&rec)
            {
                return true;
            }
        }
    }
    false
}

fn find_valid_audit_digest(
    snap: &StoreSnapshot,
    cashout_record_id: &str,
    cashout_entry_id: &str,
    subject_digest: &str,
    artifact_digests: &[String],
    corrected: bool,
) -> Option<String> {
    if corrected {
        return None;
    }
    let mut expected_digs = artifact_digests.to_vec();
    expected_digs.sort();
    expected_digs.dedup();
    let mut matching: Vec<(String, String)> = Vec::new();
    for (id, rec) in snap.list_kind(PROBLEM_LEAN_FIRST_AUDIT_RECORD_KIND) {
        if rec.get("protocol").and_then(Value::as_str) != Some(LEAN_FIRST_AUDIT_PROTOCOL_V1)
            || rec.get("cashout_record_id").and_then(Value::as_str) != Some(cashout_record_id)
            || rec.get("cashout_entry_id").and_then(Value::as_str) != Some(cashout_entry_id)
            || rec.get("subject_digest").and_then(Value::as_str) != Some(subject_digest)
            || rec
                .get("semantic_correspondence_verdict")
                .and_then(Value::as_str)
                != Some("approved")
        {
            continue;
        }
        let rec_digs: Vec<String> = rec
            .get("formal_artifact_digests")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        if rec_digs != expected_digs {
            continue;
        }
        if let Some(dig) = rec.get("audit_digest").and_then(Value::as_str)
            && validate_sha256_hex(dig).is_ok()
        {
            matching.push((id, dig.to_string()));
        }
    }
    matching.sort_by(|a, b| a.0.cmp(&b.0));
    matching.pop().map(|(_, dig)| dig)
}

fn map_theorem_outcome(raw: &str) -> CashoutTheoremOutcome {
    match raw {
        "counterexample" => CashoutTheoremOutcome::Counterexample,
        "reduction" => CashoutTheoremOutcome::Reduction,
        "obstruction" => CashoutTheoremOutcome::Obstruction,
        _ => CashoutTheoremOutcome::Proof,
    }
}

fn authenticate_native_acceptance_for_cashout(
    snap: &StoreSnapshot,
    artifacts: &ArtifactStore,
    attempt_id: &str,
    acceptance_id: &str,
    verifier_dir_opt: Option<&Path>,
) -> CoreResult<(String, CashoutKernel, Vec<String>, bool)> {
    let native = snap
        .get_record("native_attempt", attempt_id)
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "cashout_native_attempt_missing: unknown native_attempt '{attempt_id}'"
            ))
        })?;
    let attempt_digest = native
        .get("native_attempt_digest")
        .and_then(Value::as_str)
        .filter(|s| validate_sha256_hex(s).is_ok())
        .map_or_else(|| compute_canonical_digest(native), |s| Ok(s.to_string()))?;
    let _ = validate_v2_native_attempt_current_pointer(snap, native, &attempt_digest)?;
    let acc = native
        .get("acceptances")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter()
                .find(|a| a.get("id").and_then(Value::as_str) == Some(acceptance_id))
        })
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "cashout_acceptance_missing: acceptance '{acceptance_id}' absent from native_attempt '{attempt_id}'"
            ))
        })?;
    let expected_outcome = acc
        .get("outcome")
        .and_then(Value::as_str)
        .unwrap_or("proof");
    let canonical_ft = validate_authenticated_lean_acceptance_in_snapshot(
        snap,
        Some(artifacts),
        &AuthenticatedLeanAcceptanceCheck {
            field: &format!("problem_lean_cashout({attempt_id}/{acceptance_id})"),
            entry: acc,
            parent: native,
            expected_claim_statement: None,
            expected_assumptions: None,
            expected_outcome,
            expected_route_premises: None,
            require_settled_correspondence: false,
            require_live_review: false,
            require_production: true,
            verifier_dir_opt,
            indexes_opt: None,
        },
    )?;
    let mut budget = WitnessWorkBudget::new(MAX_WITNESS_WORK_UNITS);
    let _closure = authenticate_delivered_native_acceptance_closure_with_budget(
        &format!("problem_lean_cashout({attempt_id}/{acceptance_id})"),
        snap,
        artifacts,
        native,
        acceptance_id,
        false,
        &mut budget,
    )?;

    let attack_root = native
        .get("attack_root")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CoreError::Validation("cashout_native_invalid: missing attack_root".into())
        })?;
    let objective_id = native
        .get("objective_id")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CoreError::Validation("cashout_native_invalid: missing objective_id".into())
        })?;
    let ft_canon = canonicalize_formal_target_with_options(
        &canonical_ft,
        FormalTargetCheckOptions {
            expected_claim_statement: None,
            expected_assumptions: None,
            expected_outcome: Some(expected_outcome),
            expected_route_premises: None,
            allow_promoted_correspondence: true,
        },
    )?;
    let ft_digest = ft_canon
        .get("formal_target_digest")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CoreError::Validation("cashout_native_invalid: missing formal_target_digest".into())
        })?
        .to_string();
    let module = ft_canon
        .get("module")
        .and_then(Value::as_str)
        .ok_or_else(|| CoreError::Validation("cashout_native_invalid: missing module".into()))?
        .to_string();
    let declaration_name = ft_canon
        .get("declaration")
        .and_then(Value::as_str)
        .ok_or_else(|| CoreError::Validation("cashout_native_invalid: missing declaration".into()))?
        .to_string();
    let formal_obligation_expression = ft_canon
        .get("formal_obligation_expression")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CoreError::Validation(
                "cashout_native_invalid: missing formal_obligation_expression".into(),
            )
        })?
        .to_string();
    let is_direct = ft_canon
        .get("correspondence_standing")
        .and_then(Value::as_str)
        == Some(FORMAL_CORRESPONDENCE_DIRECT);

    let step_entries = acc
        .pointer("/verified_step_evidence/entries")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            CoreError::Validation(
                "cashout_native_invalid: missing verified_step_evidence.entries".into(),
            )
        })?;
    let mut selected: Option<(String, String, String, String, Option<String>, String)> = None;
    for item in step_entries {
        let Some(receipt_sha) = item.get("receipt_sha256").and_then(Value::as_str) else {
            continue;
        };
        let Some(result_sha) = item.get("result_sha256").and_then(Value::as_str) else {
            continue;
        };
        let Some(step_dir) = item.get("step_dir").and_then(Value::as_str) else {
            continue;
        };
        let step_key =
            compute_native_step_verification_key(attack_root, objective_id, receipt_sha)?;
        let Some(step_rec) = snap.get_record("native_step_verification", &step_key) else {
            continue;
        };
        if step_rec.get("verifier_standing").and_then(Value::as_str)
            != Some(STEP_VERIFIER_STANDING_PRODUCTION)
        {
            continue;
        }
        let Some(sem_val) = step_rec.get("formal_semantics").filter(|v| !v.is_null()) else {
            continue;
        };
        let sem_digest = compute_canonical_digest(sem_val)?;
        let lean_prog_sha = step_rec
            .pointer("/toolchain/lean_program_sha256")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                CoreError::Validation(
                    "cashout_native_invalid: missing toolchain.lean_program_sha256".into(),
                )
            })?
            .to_string();
        let lean_tc = step_rec
            .pointer("/toolchain/lean_toolchain")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                step_rec
                    .pointer("/toolchain/lean_version")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            });
        selected = Some((
            step_dir.to_string(),
            result_sha.to_string(),
            receipt_sha.to_string(),
            sem_digest,
            lean_tc,
            lean_prog_sha,
        ));
        break;
    }
    let (step_dir, result_sha256, receipt_sha256, formal_semantics_digest, lean_toolchain, lean_program_sha256) =
        selected.ok_or_else(|| {
            CoreError::Validation(format!(
                "cashout_native_invalid: no matching authenticated step record for acceptance '{acceptance_id}'"
            ))
        })?;
    let mut artifact_digests = vec![
        result_sha256.clone(),
        receipt_sha256.clone(),
        ft_digest.clone(),
        formal_semantics_digest.clone(),
    ];
    artifact_digests.sort();
    artifact_digests.dedup();
    Ok((
        attempt_digest,
        CashoutKernel {
            module,
            declaration_name,
            lean_toolchain,
            lean_program_sha256,
            theorem: Some(CashoutTheoremEvidence {
                step_dir,
                result_sha256,
                receipt_sha256,
                formal_target_digest: ft_digest,
                formal_semantics_digest,
                formal_obligation_expression,
                outcome: map_theorem_outcome(expected_outcome),
            }),
            material: None,
        },
        artifact_digests,
        is_direct,
    ))
}

pub fn export_problem_cashout_bundle(workspace: &Path) -> CoreResult<LeanCashoutBundle> {
    export_problem_cashout_bundle_in_verifier_dir(workspace, None)
}

pub fn export_problem_cashout_bundle_in_verifier_dir(
    workspace: &Path,
    verifier_dir_opt: Option<&Path>,
) -> CoreResult<LeanCashoutBundle> {
    let store = ResearchStore::open(workspace, false)?;
    let snap = store.load_snapshot()?;
    let artifacts = ArtifactStore::new(workspace.to_path_buf());
    let workspace_slug = snap
        .get_record("problem_meta", "workspace")
        .and_then(|m| m.get("slug"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            CoreError::Validation("problem_meta/workspace missing non-empty slug".into())
        })?
        .to_string();
    let event_history_digest = compute_event_history_digest(&snap.events)?;
    let mut entries = Vec::new();
    for (rec_id, rec_val) in snap.list_kind(PROBLEM_LEAN_CASHOUT_RECORD_KIND) {
        let rec_digest = compute_canonical_digest(&rec_val)?;
        let parsed: ProblemLeanCashoutPayload = serde_json::from_value(rec_val).map_err(|e| {
            CoreError::Validation(format!(
                "problem_cashout_invalid: stored record '{rec_id}' failed parsing: {e}"
            ))
        })?;
        for proposal in parsed.entries {
            let subject_digest = compute_subject_digest(&snap, &proposal)?;
            let corrected = is_subject_corrected(&snap, &proposal);
            let mut origins = vec![CashoutOrigin::ProblemLeanCashout {
                record_id: rec_id.clone(),
                record_digest: rec_digest.clone(),
            }];
            if let Some(reason) = proposal.unformalized_reason {
                entries.push(build_lean_cashout_entry(LeanCashoutEntry {
                    cashout_id: String::new(),
                    origins,
                    lineage_ids: proposal.lineage_ids,
                    unit_kind: proposal.unit_kind,
                    statement_summary: proposal.statement_summary,
                    verification_standing: CashoutVerificationStanding::UnformalizedFrontier,
                    axiom_status: None,
                    semantic_correspondence_standing:
                        CashoutSemanticCorrespondenceStanding::RequiresReview,
                    correspondence_attestation_digest: None,
                    kernel: None,
                    compression_rationale: proposal.compression_rationale,
                    upstream_readiness: proposal.upstream_readiness,
                    unformalized_reason: Some(reason),
                })?);
                continue;
            }
            if let (Some(attempt_id), Some(acceptance_id)) = (
                proposal.native_attempt_id.as_deref(),
                proposal.acceptance_id.as_deref(),
            ) {
                let (attempt_digest, kernel, artifact_digests, is_direct) =
                    authenticate_native_acceptance_for_cashout(
                        &snap,
                        &artifacts,
                        attempt_id,
                        acceptance_id,
                        verifier_dir_opt,
                    )?;
                origins.push(CashoutOrigin::NativeAcceptance {
                    attempt_digest,
                    acceptance_id: acceptance_id.to_string(),
                });
                let attested = find_valid_audit_digest(
                    &snap,
                    &rec_id,
                    &proposal.entry_id,
                    &subject_digest,
                    &artifact_digests,
                    corrected,
                );
                let (corr_standing, corr_digest) = if corrected {
                    (CashoutSemanticCorrespondenceStanding::RequiresReview, None)
                } else if let Some(dig) = attested {
                    (
                        CashoutSemanticCorrespondenceStanding::ReviewAttested,
                        Some(dig),
                    )
                } else if proposal.unit_kind != CashoutUnitKind::Definition
                    && is_direct
                    && proposal.subject_statement_id.is_none()
                {
                    (CashoutSemanticCorrespondenceStanding::Direct, None)
                } else {
                    (CashoutSemanticCorrespondenceStanding::RequiresReview, None)
                };
                entries.push(build_lean_cashout_entry(LeanCashoutEntry {
                    cashout_id: String::new(),
                    origins,
                    lineage_ids: proposal.lineage_ids,
                    unit_kind: proposal.unit_kind,
                    statement_summary: proposal.statement_summary,
                    verification_standing: CashoutVerificationStanding::LeanKernelVerified,
                    axiom_status: Some(CashoutAxiomStatus::StandardOnly),
                    semantic_correspondence_standing: corr_standing,
                    correspondence_attestation_digest: corr_digest,
                    kernel: Some(kernel),
                    compression_rationale: proposal.compression_rationale,
                    upstream_readiness: proposal.upstream_readiness,
                    unformalized_reason: None,
                })?);
                continue;
            }
            if let (Some(value_id), Some(claim_id)) = (
                proposal.auxiliary_value_id.as_deref(),
                proposal.auxiliary_claim_id.as_deref(),
            ) {
                let val_rec = snap.get_record("problem_value", value_id).ok_or_else(|| {
                    CoreError::Validation(format!(
                        "problem_cashout_invalid: unknown problem_value '{value_id}'"
                    ))
                })?;
                let value_digest = compute_canonical_digest(val_rec)?;
                origins.push(CashoutOrigin::AuxiliaryClaim {
                    value_id: value_id.to_string(),
                    value_digest,
                    claim_id: claim_id.to_string(),
                });
                let claims = parse_stored_v7_auxiliary_claims(val_rec)?;
                let claim = claims.into_iter().find(|c| c.id == claim_id).ok_or_else(|| {
                    CoreError::Validation(format!(
                        "problem_cashout_invalid: auxiliary_claim '{claim_id}' missing from '{value_id}'"
                    ))
                })?;
                // Stored FormallyChecked label alone grants zero credit without resolution to an authenticated native acceptance.
                // Do not swallow authentication or tampering errors when expected_verified is not explicitly false.
                let mut resolved_entry = None;
                if claim.verification_standing == VerificationStanding::FormallyChecked
                    && proposal.expected_verified != Some(false)
                    && let ClaimRef::Result { id: attempt_id } = &claim.support_ref
                    && let Some(native) = snap.get_record("native_attempt", attempt_id)
                    && let Some(acceptances) = native.get("acceptances").and_then(Value::as_array)
                {
                    let accepted_ids: Vec<&str> = acceptances
                        .iter()
                        .filter(|a| a.get("status").and_then(Value::as_str) == Some("accepted"))
                        .filter_map(|a| a.get("id").and_then(Value::as_str))
                        .collect();
                    if accepted_ids.len() == 1 {
                        let res = authenticate_native_acceptance_for_cashout(
                            &snap,
                            &artifacts,
                            attempt_id,
                            accepted_ids[0],
                            verifier_dir_opt,
                        )?;
                        resolved_entry = Some((accepted_ids[0].to_string(), res));
                    } else if accepted_ids.len() > 1 {
                        return Err(CoreError::Validation(format!(
                            "cashout_auxiliary_ambiguous: formally_checked auxiliary claim '{value_id}/{claim_id}' references native_attempt '{attempt_id}' with {} accepted entries",
                            accepted_ids.len()
                        )));
                    }
                }
                if let Some((acc_id, (attempt_digest, kernel, artifact_digests, is_direct))) =
                    resolved_entry
                {
                    origins.push(CashoutOrigin::NativeAcceptance {
                        attempt_digest,
                        acceptance_id: acc_id,
                    });
                    let attested = find_valid_audit_digest(
                        &snap,
                        &rec_id,
                        &proposal.entry_id,
                        &subject_digest,
                        &artifact_digests,
                        corrected,
                    );
                    let (corr_standing, corr_digest) = if corrected {
                        (CashoutSemanticCorrespondenceStanding::RequiresReview, None)
                    } else if let Some(dig) = attested {
                        (
                            CashoutSemanticCorrespondenceStanding::ReviewAttested,
                            Some(dig),
                        )
                    } else if proposal.unit_kind != CashoutUnitKind::Definition
                        && is_direct
                        && proposal.subject_statement_id.is_none()
                    {
                        (CashoutSemanticCorrespondenceStanding::Direct, None)
                    } else {
                        (CashoutSemanticCorrespondenceStanding::RequiresReview, None)
                    };
                    entries.push(build_lean_cashout_entry(LeanCashoutEntry {
                        cashout_id: String::new(),
                        origins,
                        lineage_ids: proposal.lineage_ids,
                        unit_kind: proposal.unit_kind,
                        statement_summary: proposal.statement_summary,
                        verification_standing: CashoutVerificationStanding::LeanKernelVerified,
                        axiom_status: Some(CashoutAxiomStatus::StandardOnly),
                        semantic_correspondence_standing: corr_standing,
                        correspondence_attestation_digest: corr_digest,
                        kernel: Some(kernel),
                        compression_rationale: proposal.compression_rationale,
                        upstream_readiness: proposal.upstream_readiness,
                        unformalized_reason: None,
                    })?);
                } else {
                    if proposal.expected_verified == Some(true) {
                        return Err(CoreError::Validation(format!(
                            "cashout_auxiliary_unauthenticated: auxiliary_claim '{value_id}/{claim_id}' did not resolve to an authenticated native Lean acceptance"
                        )));
                    }
                    entries.push(build_lean_cashout_entry(LeanCashoutEntry {
                        cashout_id: String::new(),
                        origins,
                        lineage_ids: proposal.lineage_ids,
                        unit_kind: proposal.unit_kind,
                        statement_summary: proposal.statement_summary,
                        verification_standing: CashoutVerificationStanding::PendingVerification,
                        axiom_status: None,
                        semantic_correspondence_standing:
                            CashoutSemanticCorrespondenceStanding::RequiresReview,
                        correspondence_attestation_digest: None,
                        kernel: None,
                        compression_rationale: proposal.compression_rationale,
                        upstream_readiness: proposal.upstream_readiness,
                        unformalized_reason: None,
                    })?);
                }
                continue;
            }
            if proposal.expected_verified == Some(true) {
                return Err(CoreError::Validation(format!(
                    "cashout_verification_missing: entry '{}' expects verified standing without authenticated evidence reference",
                    proposal.entry_id
                )));
            }
            entries.push(build_lean_cashout_entry(LeanCashoutEntry {
                cashout_id: String::new(),
                origins,
                lineage_ids: proposal.lineage_ids,
                unit_kind: proposal.unit_kind,
                statement_summary: proposal.statement_summary,
                verification_standing: CashoutVerificationStanding::PendingVerification,
                axiom_status: None,
                semantic_correspondence_standing:
                    CashoutSemanticCorrespondenceStanding::RequiresReview,
                correspondence_attestation_digest: None,
                kernel: None,
                compression_rationale: proposal.compression_rationale,
                upstream_readiness: proposal.upstream_readiness,
                unformalized_reason: None,
            })?);
        }
    }
    finalize_lean_cashout_bundle(
        LeanCashoutSource::MathConjecturer {
            workspace_slug,
            source_revision: snap.revision,
            event_history_digest,
        },
        entries,
    )
}
