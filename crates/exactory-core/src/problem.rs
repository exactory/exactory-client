use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

use chrono::Utc;
use serde_json::{Map, Value, json};

use crate::error::{CoreError, CoreResult};
use crate::fs_atomic::{compute_sha256_hex, write_atomic_bytes};
use crate::math_search::is_native_attempt_resolved;
use crate::openness::assess_openness;
use crate::review::{
    assess_assignment_state, compute_carry_set_digest, normalize_actor_id, put_immutable_record,
    validate_evidence_entries,
};
use crate::store::{
    ResearchStore, StoreSnapshot, compute_canonical_digest, encode_canonical_json,
    validate_sha256_hex,
};
use crate::validation::{split_math_statement, validate_plain_text_bounds};

pub const PROBLEM_CHECKS: &[&str] = &[
    "problem_statement",
    "problem_openness",
    "problem_value",
    "problem_citations",
    "stop",
];
pub const ADMISSION_ITEMS: &[&str] = &["A1", "A2", "A3", "A4", "A5", "A6", "A7"];
pub const NON_ADMISSION_ITEMS: &[&str] = &[
    "B1",
    "B2",
    "priority",
    "attempt",
    "accessibility",
    "calibration",
];
pub const RUBRIC_GROUNDS: &[&str] = &["B1", "B2"];
pub const RUBRIC_CRITERIA: &[&str] = &["V1", "V2", "V3", "V4", "V5", "V6", "V7", "V8"];
pub const ACCESSIBILITY_CLASSES: &[&str] = &["E-F", "E-A", "E-N"];
const RETIRED_KINDS: &[&str] = &["phenomenon", "thought_experiment"];
const CANDIDATE_SOURCE_KINDS: &[&str] =
    &["own_record", "literature", "computation", "section", "user"];
const CANDIDATE_DISPOSITIONS: &[&str] = &["open", "selected", "deferred", "rejected"];
const CLAIM_STANDINGS: &[&str] = &[
    "refuted",
    "proved",
    "implied_by_known_results",
    "found_in_literature",
    "supported",
    "unresolved",
    "without_evidence",
    "not_examined",
];
const FORM_DISPOSITIONS: &[&str] = &["open", "superseded", "taken_up_as_candidate", "set_aside"];
const ADMISSIBLE_EVIDENCE_KINDS: &[&str] = &["reading", "computation", "result"];
const REQUIRED_ACCOUNT_SECTIONS: &[&str] = &[
    "answer",
    "answer_evidence",
    "boundaries",
    "explanatory_use",
    "alternatives",
    "strength",
    "relations",
    "refuted_conjectures",
];
const ALTERNATIVE_ROLES: &[&str] = &[
    "stronger",
    "weaker",
    "same_assertion",
    "other_assertion",
    "no_alternative",
];
const STRENGTH_HEADS: &[&str] = &["range_of_instances", "constants", "exponents", "exactness"];
const RELATION_KINDS: &[&str] = &[
    "implies",
    "follows_from",
    "equivalent_to",
    "incompatible_with",
    "strengthens",
    "generalizes",
    "presents_anew",
];
const SEARCH_WAYS: &[&str] = &[
    "raise_deferred",
    "pose_stated_item",
    "study_refutation",
    "attack_stated_question",
    "next_exploration",
];
const NORMAL_MAX_MOVES: u64 = 24;
const NORMAL_MAX_RUNS: u64 = 24;
const NORMAL_MAX_WORKERS: u64 = 1;
const NORMAL_MAX_TIMEOUT_SECS: f64 = 300.0;

fn require_obj<'a>(value: &'a Value, label: &str) -> CoreResult<&'a Map<String, Value>> {
    value
        .as_object()
        .ok_or_else(|| CoreError::Validation(format!("{label} must be a JSON object")))
}

fn require_str<'a>(obj: &'a Map<String, Value>, field: &str) -> CoreResult<&'a str> {
    obj.get(field)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CoreError::Validation(format!("missing or empty string field '{field}'")))
}

fn require_enum<'a>(
    obj: &'a Map<String, Value>,
    field: &str,
    allowed: &[&str],
) -> CoreResult<&'a str> {
    let val = require_str(obj, field)?;
    if allowed.contains(&val) {
        Ok(val)
    } else {
        Err(CoreError::Validation(format!(
            "invalid {field} '{val}' (expected one of: {})",
            allowed.join(", ")
        )))
    }
}

fn validate_math_area_prefix(area: &str) -> CoreResult<()> {
    if area.starts_with("math.") && area.len() > 5 {
        Ok(())
    } else {
        Err(CoreError::Validation(format!(
            "problem area must start with 'math.' (got '{area}')"
        )))
    }
}

fn require_level(obj: &Map<String, Value>, field: &str) -> CoreResult<u64> {
    let val = obj
        .get(field)
        .and_then(Value::as_u64)
        .ok_or_else(|| CoreError::Validation(format!("{field} must be an integer in 0..=3")))?;
    if val <= 3 {
        Ok(val)
    } else {
        Err(CoreError::Validation(format!(
            "{field} must be in 0..=3 (got {val})"
        )))
    }
}

fn require_verdict<'a>(obj: &'a Map<String, Value>, field: &str) -> CoreResult<&'a str> {
    require_enum(obj, field, &["pass", "fail"])
}

pub fn compute_statement_digest(statement_record: &Value) -> CoreResult<String> {
    let obj = require_obj(statement_record, "problem_statement")?;
    let stmt = require_str(obj, "statement")?;
    let crit = require_str(obj, "resolution_criteria")?;
    compute_canonical_digest(&json!({
        "statement": stmt,
        "resolution_criteria": crit,
    }))
}

pub fn find_current_candidates(snapshot: &StoreSnapshot) -> BTreeMap<String, Value> {
    let all = snapshot.list_kind("problem_candidate");
    let superseded: BTreeSet<String> = all
        .values()
        .filter_map(|c| {
            c.get("previous")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect();
    all.into_iter()
        .filter(|(k, _)| !superseded.contains(k))
        .collect()
}

pub fn compute_candidate_set_digest(candidates: &BTreeMap<String, Value>) -> CoreResult<String> {
    let mut rows = Vec::with_capacity(candidates.len());
    for (id, val) in candidates {
        rows.push(json!({
            "id": id,
            "digest": compute_canonical_digest(val)?,
        }));
    }
    compute_canonical_digest(&Value::Array(rows))
}

pub fn find_current_statement(snapshot: &StoreSnapshot) -> Option<Value> {
    let sel = snapshot.get_record("problem_selection", "current")?;
    let sid = sel.get("statement_id").and_then(Value::as_str)?;
    snapshot.get_record("problem_statement", sid).cloned()
}

pub fn has_problem_workspace(snapshot: &StoreSnapshot) -> bool {
    snapshot.get_record("problem_meta", "workspace").is_some()
}

fn require_problem_meta(snapshot: &StoreSnapshot) -> CoreResult<&Value> {
    snapshot
        .get_record("problem_meta", "workspace")
        .ok_or_else(|| {
            CoreError::Validation(
                "problem_not_initialized: run `exactory problem init` first".into(),
            )
        })
}

pub fn assess_rubric_grades(grades: &Value) -> CoreResult<Vec<String>> {
    let obj = require_obj(grades, "grades")?;
    let admission = require_obj(
        obj.get("admission")
            .ok_or_else(|| CoreError::Validation("grades missing 'admission'".into()))?,
        "grades.admission",
    )?;
    let mut shortfalls = Vec::new();
    for item in ADMISSION_ITEMS {
        if require_verdict(admission, item)? != "pass" {
            shortfalls.push((*item).to_string());
        }
    }
    let sig = require_obj(
        obj.get("significance")
            .ok_or_else(|| CoreError::Validation("grades missing 'significance'".into()))?,
        "grades.significance",
    )?;
    let b1 = require_level(sig, "B1")?;
    let b2 = require_level(sig, "B2")?;
    let priority = require_level(obj, "priority")?;
    let attempt = require_verdict(obj, "attempt")?;
    let acc = require_enum(obj, "accessibility", ACCESSIBILITY_CLASSES)?;
    let calibration = require_verdict(obj, "calibration")?;

    let min_sig = if acc == "E-F" { 2 } else { 3 };
    if b1.max(b2) < min_sig {
        shortfalls.push("significance".into());
    }
    if priority < 2 {
        shortfalls.push("priority".into());
    }
    if attempt != "pass" {
        shortfalls.push("attempt".into());
    }
    if calibration != "pass" {
        shortfalls.push("calibration".into());
    }
    Ok(shortfalls)
}

pub fn assess_rubric_potential(
    potential: &Value,
    require_readiness: bool,
) -> CoreResult<Vec<String>> {
    let obj = require_obj(potential, "potential")?;
    let sig = require_obj(
        obj.get("significance")
            .ok_or_else(|| CoreError::Validation("potential missing 'significance'".into()))?,
        "potential.significance",
    )?;
    let b1 = require_level(sig, "B1")?;
    let b2 = require_level(sig, "B2")?;
    let _priority = require_level(obj, "priority")?;
    let mut shortfalls = Vec::new();
    if b1.max(b2) < 2 {
        shortfalls.push("significance".into());
    }
    if require_readiness {
        if require_verdict(obj, "readiness")? != "pass" {
            shortfalls.push("readiness".into());
        }
    } else if obj.get("readiness").is_some_and(|v| !v.is_null()) {
        let _ = require_verdict(obj, "readiness")?;
    }
    Ok(shortfalls)
}

pub fn init_problem_workspace(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_obj(&payload, "problem init payload")?;
    if obj.contains_key("start") {
        return Err(CoreError::Validation(
            "retired field 'start' is rejected on new problem workspaces".into(),
        ));
    }
    let slug = require_str(obj, "slug")?.to_string();
    let area = require_str(obj, "area")?.to_string();
    validate_math_area_prefix(&area)?;
    let field = require_str(obj, "field")?.to_string();
    let authors: Vec<String> = obj
        .get("authors")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .ok_or_else(|| CoreError::Validation("authors must be a non-empty string array".into()))?
        .iter()
        .map(|v| {
            v.as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .ok_or_else(|| CoreError::Validation("authors entries must be non-empty".into()))
        })
        .collect::<CoreResult<Vec<String>>>()?;

    let now = Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let meta = json!({
        "slug": slug,
        "area": area,
        "field": field,
        "authors": authors,
        "version": 1,
        "orchestration": "problem_creation",
        "created": now,
        "updated": now,
        "research": {
            "profile": "research",
            "target": null,
        },
    });
    let store = ResearchStore::open(workspace, true)?;
    store.mutate(
        "problem.initialize",
        payload,
        expected_revision,
        request_id,
        |tx| {
            put_immutable_record(tx, "problem_meta", "workspace", meta.clone())?;
            Ok(meta)
        },
    )
}

pub fn add_problem_area(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_obj(&payload, "problem area payload")?;
    let id = require_str(obj, "id")?.to_string();
    let area = require_str(obj, "area")?.to_string();
    validate_math_area_prefix(&area)?;
    let _reason = require_str(obj, "reason")?;

    let store = ResearchStore::open(workspace, false)?;
    store.mutate(
        "problem.area",
        payload.clone(),
        expected_revision,
        request_id,
        |tx| {
            let meta = tx.get_record("problem_meta", "workspace").ok_or_else(|| {
                CoreError::Validation("problem_not_initialized".into())
            })?;
            for asg in tx.list_kind("review_assignment").values() {
                if matches!(asg.get("role").and_then(Value::as_str), Some("slate" | "result")) {
                    return Err(CoreError::Validation(
                        "problem_area_new_record_required: cannot add math.* areas after a slate or result review assignment exists".into(),
                    ));
                }
            }
            let root_area = meta.get("area").and_then(Value::as_str).unwrap_or("");
            let dup = root_area == area
                || tx
                    .list_kind("problem_area")
                    .values()
                    .any(|r| r.get("area").and_then(Value::as_str) == Some(area.as_str()));
            if dup {
                return Err(CoreError::Validation(format!(
                    "problem_area_duplicate: area '{area}' is already registered"
                )));
            }
            put_immutable_record(tx, "problem_area", &id, payload.clone())?;
            Ok(payload)
        },
    )
}

pub fn record_forming_call(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_obj(&payload, "forming call payload")?;
    let id = require_str(obj, "id")?.to_string();
    let move_obj = require_obj(
        obj.get("move")
            .ok_or_else(|| CoreError::Validation("forming call missing 'move'".into()))?,
        "move",
    )?;
    let move_kind = require_str(move_obj, "kind")?;
    let _ = require_str(move_obj, "description")?;
    let amounts = require_obj(
        obj.get("amounts")
            .ok_or_else(|| CoreError::Validation("forming call missing 'amounts'".into()))?,
        "amounts",
    )?;
    if move_kind == "transfer" && obj.get("dictionary").is_none_or(Value::is_null) {
        return Err(CoreError::Validation(
            "forming move.kind 'transfer' requires non-null 'dictionary'".into(),
        ));
    }
    if move_kind == "comparison"
        && (obj
            .get("comparison_count")
            .and_then(Value::as_u64)
            .is_none()
            || amounts.get("pairs").and_then(Value::as_u64).is_none())
    {
        return Err(CoreError::Validation(
            "forming move.kind 'comparison' requires 'comparison_count' and 'amounts.pairs'".into(),
        ));
    }
    let performer = require_obj(
        obj.get("performer")
            .ok_or_else(|| CoreError::Validation("forming call missing 'performer'".into()))?,
        "performer",
    )?;
    let _ = require_enum(performer, "kind", &["session", "model_lane"])?;
    if let Some(forms) = obj.get("forms").and_then(Value::as_array) {
        for f in forms {
            let fobj = require_obj(f, "forms[]")?;
            let _ = require_str(fobj, "id")?;
            let purpose = require_obj(
                fobj.get("purpose")
                    .ok_or_else(|| CoreError::Validation("form missing 'purpose'".into()))?,
                "form.purpose",
            )?;
            let _ = require_enum(purpose, "kind", &["expected_statement", "alternative"])?;
        }
    }
    let _ = require_str(obj, "stopping_reason")?;

    let store = ResearchStore::open(workspace, false)?;
    store.mutate(
        "problem.forming",
        payload.clone(),
        expected_revision,
        request_id,
        |tx| {
            if tx.get_record("problem_meta", "workspace").is_none() {
                return Err(CoreError::Validation("problem_not_initialized".into()));
            }
            put_immutable_record(tx, "forming_call", &id, payload.clone())?;
            Ok(payload)
        },
    )
}

pub fn record_form_outcome(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_obj(&payload, "form outcome payload")?;
    let id = require_str(obj, "id")?.to_string();
    let _form_id = require_str(obj, "form_id")?;
    let target = require_obj(
        obj.get("target")
            .ok_or_else(|| CoreError::Validation("form outcome missing 'target'".into()))?,
        "target",
    )?;
    let target_kind = require_enum(
        target,
        "kind",
        &["form", "expected_relation", "planned_check"],
    )?;
    let _ = require_str(target, "id")?;
    let _ = require_str(obj, "reason")?;

    let mut rec = obj.clone();
    if target_kind == "form" {
        let standing = require_enum(obj, "standing", CLAIM_STANDINGS)?;
        let disp = require_enum(obj, "disposition", FORM_DISPOSITIONS)?;
        if standing == "not_examined" && obj.get("lack_of_means").is_none_or(Value::is_null) {
            return Err(CoreError::Validation(
                "standing 'not_examined' requires non-null 'lack_of_means'".into(),
            ));
        }
        let evidence = obj
            .get("evidence")
            .and_then(Value::as_array)
            .ok_or_else(|| CoreError::Validation("field 'evidence' must be an array".into()))?;
        let has_admissible = evidence.iter().any(|e| {
            e.get("kind")
                .and_then(Value::as_str)
                .is_some_and(|k| ADMISSIBLE_EVIDENCE_KINDS.contains(&k))
        });
        if matches!(standing, "refuted" | "supported") && evidence.is_empty() {
            return Err(CoreError::Validation(format!(
                "standing '{standing}' requires at least one evidence item"
            )));
        }
        if matches!(
            standing,
            "proved" | "implied_by_known_results" | "found_in_literature"
        ) && !has_admissible
        {
            return Err(CoreError::Validation(format!(
                "standing '{standing}' requires at least one admissible evidence item (reading, computation, or result)"
            )));
        }
        if standing == "refuted" {
            if !has_admissible && obj.get("counterexample").is_none_or(Value::is_null) {
                return Err(CoreError::Validation(
                    "standing 'refuted' without admissible evidence requires a non-null 'counterexample'".into(),
                ));
            }
            let basis = if has_admissible {
                "admissible_evidence"
            } else {
                "exploratory_computation"
            };
            rec.insert("refutation_basis".into(), Value::String(basis.into()));
        }
        if disp == "taken_up_as_candidate" {
            let cid = require_str(obj, "candidate_id")?;
            let snap = ResearchStore::open(workspace, false)?.load_snapshot()?;
            if snap.get_record("problem_candidate", cid).is_none() {
                return Err(CoreError::Validation(format!(
                    "disposition 'taken_up_as_candidate' references unknown candidate '{cid}'"
                )));
            }
        }
    }

    let stored = Value::Object(rec);
    let store = ResearchStore::open(workspace, false)?;
    store.mutate(
        "problem.form_outcome",
        payload,
        expected_revision,
        request_id,
        |tx| {
            if tx.get_record("problem_meta", "workspace").is_none() {
                return Err(CoreError::Validation("problem_not_initialized".into()));
            }
            put_immutable_record(tx, "form_outcome", &id, stored.clone())?;
            Ok(stored)
        },
    )
}

pub fn record_problem_candidate(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_obj(&payload, "problem candidate payload")?;
    let id = require_str(obj, "id")?.to_string();
    let _statement = require_str(obj, "statement")?;
    let source = require_obj(
        obj.get("source")
            .ok_or_else(|| CoreError::Validation("candidate missing 'source'".into()))?,
        "source",
    )?;
    let src_kind = require_str(source, "kind")?;
    if RETIRED_KINDS.contains(&src_kind) || !CANDIDATE_SOURCE_KINDS.contains(&src_kind) {
        return Err(CoreError::Validation(format!(
            "invalid or retired candidate source.kind '{src_kind}'"
        )));
    }
    if let Some(ev) = source.get("evidence").and_then(Value::as_array) {
        validate_evidence_entries(ev)?;
    }
    let disp = require_obj(
        obj.get("disposition")
            .ok_or_else(|| CoreError::Validation("candidate missing 'disposition'".into()))?,
        "disposition",
    )?;
    let _ = require_enum(disp, "status", CANDIDATE_DISPOSITIONS)?;
    let pot = obj
        .get("potential")
        .ok_or_else(|| CoreError::Validation("candidate missing 'potential'".into()))?;
    let _ = assess_rubric_potential(pot, false)?;

    let prev = obj
        .get("previous")
        .and_then(Value::as_str)
        .map(str::to_string);

    let store = ResearchStore::open(workspace, false)?;
    store.mutate(
        "problem.candidate",
        payload.clone(),
        expected_revision,
        request_id,
        |tx| {
            if tx.get_record("problem_meta", "workspace").is_none() {
                return Err(CoreError::Validation("problem_not_initialized".into()));
            }
            if let Some(ref pid) = prev
                && tx.get_record("problem_candidate", pid).is_none()
            {
                return Err(CoreError::Validation(format!(
                    "previous candidate '{pid}' does not exist"
                )));
            }
            put_immutable_record(tx, "problem_candidate", &id, payload.clone())?;
            Ok(payload)
        },
    )
}

pub fn record_problem_candidate_transfer(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_obj(&payload, "candidate transfer payload")?;
    let id = require_str(obj, "id")?.to_string();
    let cid = require_str(obj, "candidate_id")?.to_string();
    let _dest = require_str(obj, "destination_workspace")?;
    let _reason = require_str(obj, "reason")?;

    let store = ResearchStore::open(workspace, false)?;
    store.mutate(
        "problem.candidate_transfer",
        payload.clone(),
        expected_revision,
        request_id,
        |tx| {
            if tx.get_record("problem_candidate", &cid).is_none() {
                return Err(CoreError::Validation(format!(
                    "unknown problem_candidate '{cid}'"
                )));
            }
            put_immutable_record(tx, "forming_transfer", &id, payload.clone())?;
            Ok(payload)
        },
    )
}

fn verify_independent_review_ids(
    snap: &StoreSnapshot,
    review_ids: &[String],
    expected_stage: &str,
    min_count: usize,
    max_count: usize,
    err_code: &str,
) -> CoreResult<()> {
    if review_ids.len() < min_count || review_ids.len() > max_count {
        return Err(CoreError::Validation(format!(
            "{err_code}: expected {min_count}..={max_count} verified '{expected_stage}' reviews (got {})",
            review_ids.len()
        )));
    }
    let mut reviewers = BTreeSet::new();
    let mut slots = BTreeSet::new();
    for rid in review_ids {
        let vr = snap.get_record("value_review", rid).ok_or_else(|| {
            CoreError::Validation(format!("{err_code}: unknown value_review '{rid}'"))
        })?;
        if vr.get("stage").and_then(Value::as_str) != Some(expected_stage) {
            return Err(CoreError::Validation(format!(
                "{err_code}: value_review '{rid}' stage is not '{expected_stage}'"
            )));
        }
        let asg_id = vr
            .get("assignment_id")
            .and_then(Value::as_str)
            .unwrap_or("");
        let st = assess_assignment_state(snap, asg_id)?;
        if st.get("ready").and_then(Value::as_bool) != Some(true) {
            return Err(CoreError::Validation(format!(
                "{err_code}: assignment '{asg_id}' is not ready"
            )));
        }
        let asg = snap
            .get_record("review_assignment", asg_id)
            .ok_or_else(|| {
                CoreError::Validation(format!("{err_code}: missing assignment '{asg_id}'"))
            })?;
        let rev_norm =
            normalize_actor_id(asg.get("reviewer_id").and_then(Value::as_str).unwrap_or(""));
        let slot = asg
            .get("slot_id")
            .and_then(Value::as_str)
            .unwrap_or(asg_id)
            .to_string();
        if !reviewers.insert(rev_norm) || !slots.insert(slot) {
            return Err(CoreError::Validation(format!(
                "review_not_independent: duplicate reviewer or slot in '{expected_stage}' reviews"
            )));
        }
    }
    Ok(())
}

pub fn record_problem_slate(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_obj(&payload, "problem slate payload")?;
    let id = require_str(obj, "id")?.to_string();
    let selected: Vec<String> = obj
        .get("selected")
        .and_then(Value::as_array)
        .ok_or_else(|| CoreError::Validation("slate missing 'selected' array".into()))?
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    let deferred: Vec<String> = obj
        .get("deferred")
        .and_then(Value::as_array)
        .ok_or_else(|| CoreError::Validation("slate missing 'deferred' array".into()))?
        .iter()
        .map(|d| {
            let dobj = require_obj(d, "deferred[]")?;
            let _ = require_str(dobj, "evidence_needed")?;
            Ok(require_str(dobj, "candidate_id")?.to_string())
        })
        .collect::<CoreResult<Vec<String>>>()?;
    let rejected: Vec<String> = obj
        .get("rejected")
        .and_then(Value::as_array)
        .ok_or_else(|| CoreError::Validation("slate missing 'rejected' array".into()))?
        .iter()
        .map(|r| {
            let robj = require_obj(r, "rejected[]")?;
            let _ = require_str(robj, "reason")?;
            Ok(require_str(robj, "candidate_id")?.to_string())
        })
        .collect::<CoreResult<Vec<String>>>()?;
    let bar_ids: Vec<String> = obj
        .get("bar_review_ids")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let review_ids: Vec<String> = obj
        .get("review_ids")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let _comparison = require_str(obj, "comparison")?;
    let reason = obj
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();

    if selected.is_empty() && reason.is_empty() {
        return Err(CoreError::Validation(
            "problem_slate_reason_missing: empty selected list requires non-empty reason".into(),
        ));
    }

    let store = ResearchStore::open(workspace, false)?;
    let snap = store.load_snapshot()?;
    let _ = require_problem_meta(&snap)?;
    let current = find_current_candidates(&snap);
    let mut seen = BTreeSet::new();
    for cid in selected
        .iter()
        .chain(deferred.iter())
        .chain(rejected.iter())
    {
        if !seen.insert(cid.clone()) {
            return Err(CoreError::Validation(format!(
                "problem_slate_incomplete: duplicate candidate '{cid}' in slate partition"
            )));
        }
    }
    let expected_keys: BTreeSet<String> = current.keys().cloned().collect();
    if seen != expected_keys {
        return Err(CoreError::Validation(
            "problem_slate_incomplete: slate must partition every current candidate exactly once"
                .into(),
        ));
    }
    for cid in &selected {
        let cand = &current[cid];
        let pot = cand
            .get("potential")
            .ok_or_else(|| CoreError::Validation(format!("candidate '{cid}' missing potential")))?;
        let gaps = assess_rubric_potential(pot, true)?;
        if !gaps.is_empty() {
            return Err(CoreError::Validation(format!(
                "problem_slate_candidate_below_threshold: candidate '{cid}' failed {gaps:?}"
            )));
        }
    }

    verify_independent_review_ids(&snap, &bar_ids, "bar", 2, 2, "problem_bar_pending")?;
    let carried = snap.list_kind("problem_objection_carry");
    let has_carried = carried.values().any(|c| {
        c.get("imported_ids")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty())
    });
    let min_slate_reviews = usize::from(has_carried);
    verify_independent_review_ids(
        &snap,
        &review_ids,
        "slate",
        min_slate_reviews,
        2,
        "problem_slate_review_pending",
    )?;

    let mut candidate_ids: Vec<String> = expected_keys.into_iter().collect();
    candidate_ids.sort();
    let cand_digest = compute_candidate_set_digest(&current)?;
    let carry_digest = compute_carry_set_digest(&carried)?;

    let mut rec = obj.clone();
    rec.insert("candidate_ids".into(), json!(candidate_ids));
    rec.insert("candidate_set_digest".into(), Value::String(cand_digest));
    rec.insert(
        "problem_objection_carry_digest".into(),
        Value::String(carry_digest),
    );
    let stored = Value::Object(rec);

    store.mutate(
        "problem.slate",
        payload,
        expected_revision,
        request_id,
        |tx| {
            put_immutable_record(tx, "problem_slate", &id, stored.clone())?;
            Ok(stored)
        },
    )
}

pub fn carry_problem_objections(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_obj(&payload, "carry objections payload")?;
    let id = require_str(obj, "id")?.to_string();
    let src_path = PathBuf::from(require_str(obj, "source_workspace")?);
    let src_rev = obj
        .get("source_revision")
        .and_then(Value::as_u64)
        .ok_or_else(|| CoreError::Validation("source_revision must be an integer".into()))?;

    let dest_canon = fs::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf());
    let src_canon = fs::canonicalize(&src_path).map_err(|e| CoreError::format_io(&src_path, e))?;
    if dest_canon == src_canon {
        return Err(CoreError::Validation(
            "problem_objection_self_import: cannot import objections from the same workspace"
                .into(),
        ));
    }

    let dest_store = ResearchStore::open(workspace, false)?;
    let dest_snap = dest_store.load_snapshot()?;
    let dest_origin = require_problem_meta(&dest_snap)?
        .get("slug")
        .and_then(Value::as_str)
        .unwrap_or("destination")
        .to_string();

    let src_store = ResearchStore::open(&src_canon, false)?;
    let src_snap = src_store.load_snapshot()?;
    if src_snap.revision != src_rev {
        return Err(CoreError::Validation(format!(
            "problem_objection_source_revision_mismatch: expected {src_rev}, found {}",
            src_snap.revision
        )));
    }
    let src_origin = src_snap
        .get_record("problem_meta", "workspace")
        .and_then(|m| m.get("slug"))
        .and_then(Value::as_str)
        .unwrap_or("source")
        .to_string();

    let mut imported_ids = Vec::new();
    let mut member_keys = Vec::new();
    let mut entries = Vec::new();
    for (vr_id, vr) in src_snap.list_kind("value_review") {
        if !matches!(
            vr.get("stage").and_then(Value::as_str),
            Some("bar" | "slate")
        ) {
            continue;
        }
        let Some(objs) = vr.get("objections").and_then(Value::as_array) else {
            continue;
        };
        for o in objs {
            let Some(oid) = o.get("id").and_then(Value::as_str) else {
                continue;
            };
            let qualified = if src_origin == dest_origin {
                oid.to_string()
            } else {
                format!("{oid}@origin:{src_origin}")
            };
            let mkey = compute_canonical_digest(&json!([src_origin, oid, src_origin, vr_id, 1]))?;
            imported_ids.push(qualified.clone());
            member_keys.push(mkey.clone());
            entries.push(json!({
                "id": qualified,
                "origin": src_origin,
                "origin_id": oid,
                "review_id": vr_id,
                "member_key": mkey,
                "summary": o.get("summary").cloned().unwrap_or(Value::Null),
            }));
        }
    }

    let carry_rec = json!({
        "id": id,
        "protocol": "exactory-problem-objection-carry-v1",
        "source_workspace": src_canon.display().to_string(),
        "source_origin": src_origin,
        "source_revision": src_rev,
        "imported_ids": imported_ids,
        "member_keys": member_keys,
        "entries": entries,
    });
    let carried_ev = json!({
        "id": id,
        "purpose": "source_resolution",
        "adjudications": src_snap.list_kind("review_adjudication").values().cloned().collect::<Vec<Value>>(),
    });

    dest_store.mutate(
        "problem.objections.carry",
        payload,
        expected_revision,
        request_id,
        |tx| {
            put_immutable_record(tx, "problem_objection_carry", &id, carry_rec.clone())?;
            put_immutable_record(tx, "problem_carried_evidence", &id, carried_ev)?;
            Ok(carry_rec)
        },
    )
}

pub fn record_problem_statement(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_obj(&payload, "problem statement payload")?;
    let id = require_str(obj, "id")?.to_string();
    let title = validate_plain_text_bounds("title", require_str(obj, "title")?, 8, 200, true)?;
    let area = require_str(obj, "area")?.to_string();
    validate_math_area_prefix(&area)?;
    let (body, details) = split_math_statement(require_str(obj, "statement")?)?;
    let body_checked = validate_plain_text_bounds("statement", &body, 50, 20_000, true)?;
    if let Some(ref det) = details {
        let _ = validate_plain_text_bounds("statement_details", det, 1, 20_000, true)?;
    }
    let criteria = validate_plain_text_bounds(
        "resolution_criteria",
        require_str(obj, "resolution_criteria")?,
        50,
        5_000,
        true,
    )?;

    let mut rec = obj.clone();
    rec.insert("title".into(), Value::String(title));
    rec.insert("statement".into(), Value::String(body_checked));
    rec.insert("resolution_criteria".into(), Value::String(criteria));
    if !rec.contains_key("neighbours") {
        rec.insert("neighbours".into(), json!([]));
    }
    let stmt_val = Value::Object(rec.clone());
    let stmt_digest = compute_statement_digest(&stmt_val)?;
    rec.insert("statement_digest".into(), Value::String(stmt_digest));
    let stored = Value::Object(rec);

    let store = ResearchStore::open(workspace, false)?;
    store.mutate(
        "problem.statement",
        payload,
        expected_revision,
        request_id,
        |tx| {
            if tx.get_record("problem_meta", "workspace").is_none() {
                return Err(CoreError::Validation("problem_not_initialized".into()));
            }
            put_immutable_record(tx, "problem_statement", &id, stored.clone())?;
            tx.put_record("problem_selection", "current", json!({"statement_id": id}))?;
            Ok(stored)
        },
    )
}

pub fn record_problem_attempt(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_obj(&payload, "problem attempt payload")?;
    let id = require_str(obj, "id")?.to_string();
    let statement_id = require_str(obj, "statement_id")?.to_string();
    let kind = require_enum(obj, "kind", &["solver", "literature"])?;

    let has_solver = obj.get("solver").is_some_and(|v| !v.is_null());
    let has_lit = obj.get("literature").is_some_and(|v| !v.is_null());
    if (kind == "solver" && (!has_solver || has_lit))
        || (kind == "literature" && (!has_lit || has_solver))
    {
        return Err(CoreError::Validation(
            "provide exactly one of 'solver' or 'literature' matching 'kind'".into(),
        ));
    }
    let outcomes = require_obj(
        obj.get("outcomes")
            .ok_or_else(|| CoreError::Validation("attempt missing 'outcomes'".into()))?,
        "outcomes",
    )?;
    let resolved = outcomes
        .get("resolved")
        .and_then(Value::as_bool)
        .ok_or_else(|| CoreError::Validation("outcomes.resolved must be a boolean".into()))?;

    let ext_reason = obj
        .get("proportion")
        .and_then(|p| p.get("extension_reason"))
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    if let Some(metrics) = obj.get("metrics").and_then(Value::as_object) {
        let exceeded = metrics.get("moves").and_then(Value::as_u64).unwrap_or(0) > NORMAL_MAX_MOVES
            || metrics.get("runs").and_then(Value::as_u64).unwrap_or(0) > NORMAL_MAX_RUNS
            || metrics.get("workers").and_then(Value::as_u64).unwrap_or(0) > NORMAL_MAX_WORKERS
            || metrics
                .get("timeout_seconds")
                .and_then(Value::as_f64)
                .unwrap_or(0.0)
                > NORMAL_MAX_TIMEOUT_SECS;
        if exceeded && !ext_reason {
            return Err(CoreError::Validation(
                "problem_attempt_extension_unexplained: exceeding 24 moves / 24 runs / 1 worker / 300s requires proportion.extension_reason".into(),
            ));
        }
    }

    let store = ResearchStore::open(workspace, false)?;
    let snap = store.load_snapshot()?;
    let current = find_current_statement(&snap).ok_or_else(|| {
        CoreError::Validation("problem_statement_missing: no current statement".into())
    })?;
    if current.get("id").and_then(Value::as_str) != Some(statement_id.as_str()) {
        return Err(CoreError::Validation(format!(
            "attempt statement_id '{statement_id}' does not match current statement"
        )));
    }
    if kind == "solver" {
        let solver = require_obj(&obj["solver"], "solver")?;
        let digest = require_str(solver, "native_attempt_digest")?;
        validate_sha256_hex(digest)?;
        let _ = require_str(solver, "applicability")?;
        let native = snap.get_record("native_attempt", digest).ok_or_else(|| {
            CoreError::Validation(format!(
                "problem_attempt_unbound: native_attempt '{digest}' not found in store"
            ))
        })?;
        let attack_root = native
            .get("attack_root")
            .and_then(Value::as_str)
            .unwrap_or("");
        let objective_id = native
            .get("objective_id")
            .and_then(Value::as_str)
            .unwrap_or("");
        let current_key = compute_canonical_digest(&json!({
            "attack_root": attack_root,
            "objective_id": objective_id,
        }))?;
        let current_ptr = snap
            .get_record("native_attempt_current", &current_key)
            .and_then(|p| p.get("native_attempt_digest"))
            .and_then(Value::as_str);
        if current_ptr != Some(digest) {
            return Err(CoreError::Validation(format!(
                "problem_attempt_superseded: native_attempt '{digest}' is not the latest delivered snapshot"
            )));
        }
        let orig_claim = &native["contract"]["original_claim"];
        if orig_claim["scope"].get("kind").and_then(Value::as_str) != Some("named") {
            return Err(CoreError::Validation(
                "problem_attempt_scope_restricted: solver attempt requires scope.kind == 'named'"
                    .into(),
            ));
        }
        if orig_claim.get("statement").and_then(Value::as_str)
            != current.get("statement").and_then(Value::as_str)
        {
            return Err(CoreError::Validation(
                "problem_attempt_statement_mismatch: native attempt statement differs from current statement".into(),
            ));
        }
        if resolved != is_native_attempt_resolved(native) {
            return Err(CoreError::Validation(
                "problem_attempt_outcome_mismatch: outcomes.resolved differs from delivered native attempt state".into(),
            ));
        }
        if let Some(totals) = native.get("totals").and_then(Value::as_object) {
            let exceeded = totals.get("moves").and_then(Value::as_u64).unwrap_or(0)
                > NORMAL_MAX_MOVES
                || totals.get("runs").and_then(Value::as_u64).unwrap_or(0) > NORMAL_MAX_RUNS
                || totals.get("workers").and_then(Value::as_u64).unwrap_or(0) > NORMAL_MAX_WORKERS
                || totals
                    .get("timeout_seconds")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0)
                    > NORMAL_MAX_TIMEOUT_SECS;
            if exceeded && !ext_reason {
                return Err(CoreError::Validation(
                    "problem_attempt_extension_unexplained: native attempt totals exceed 24/24/1/300s without proportion.extension_reason".into(),
                ));
            }
        }
        let root_ob = native["contract"]
            .get("root_obligation")
            .and_then(Value::as_str)
            .unwrap_or("obligation-000001");
        let acceptances = native
            .get("acceptances")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        if let Some(footholds) = outcomes.get("footholds").and_then(Value::as_array) {
            for fh in footholds {
                if let Some(acc_id) = fh["evidence"].get("acceptance_id").and_then(Value::as_str) {
                    let valid = acceptances.iter().any(|a| {
                        a.get("id").and_then(Value::as_str) == Some(acc_id)
                            && a.get("status").and_then(Value::as_str) == Some("accepted")
                            && matches!(
                                a.get("outcome").and_then(Value::as_str),
                                Some("proof" | "reduction")
                            )
                    });
                    if !valid {
                        return Err(CoreError::Validation(format!(
                            "foothold acceptance '{acc_id}' must be an accepted proof or reduction"
                        )));
                    }
                }
            }
        }
        if let Some(obstructions) = outcomes.get("obstructions").and_then(Value::as_array) {
            for ob in obstructions {
                if let Some(acc_id) = ob["evidence"].get("acceptance_id").and_then(Value::as_str) {
                    let valid = acceptances.iter().any(|a| {
                        a.get("id").and_then(Value::as_str) == Some(acc_id)
                            && a.get("status").and_then(Value::as_str) == Some("accepted")
                            && a.get("obligation_id").and_then(Value::as_str) != Some(root_ob)
                            && matches!(
                                a.get("outcome").and_then(Value::as_str),
                                Some("obstruction" | "counterexample")
                            )
                    });
                    if !valid {
                        return Err(CoreError::Validation(format!(
                            "obstruction acceptance '{acc_id}' must be an accepted non-root obstruction or counterexample"
                        )));
                    }
                }
            }
        }
    } else if kind == "literature" {
        let lit = require_obj(&obj["literature"], "literature")?;
        let _ = require_str(lit, "description")?;
        let readings = lit
            .get("readings")
            .and_then(Value::as_array)
            .filter(|a| !a.is_empty())
            .ok_or_else(|| {
                CoreError::Validation("literature.readings must be a non-empty array".into())
            })?;
        for r in readings {
            let robj = require_obj(r, "literature.readings[]")?;
            let rid = require_str(robj, "reading_id")?;
            let vid = require_str(robj, "version_id")?;
            let stored = snap.get_record("reading", rid).ok_or_else(|| {
                CoreError::Validation(format!("unknown reading '{rid}' in literature attempt"))
            })?;
            if stored.get("depth").and_then(Value::as_str) != Some("fulltext")
                || stored.get("version_id").and_then(Value::as_str) != Some(vid)
            {
                return Err(CoreError::Validation(format!(
                    "literature attempt reading '{rid}' must be a fulltext reading for '{vid}'"
                )));
            }
        }
    }

    store.mutate(
        "problem.attempt",
        payload.clone(),
        expected_revision,
        request_id,
        |tx| {
            put_immutable_record(tx, "problem_attempt", &id, payload.clone())?;
            Ok(payload)
        },
    )
}

fn check_account_graph_acyclic(edges: &BTreeMap<String, Vec<String>>) -> CoreResult<()> {
    let mut state: BTreeMap<&str, u8> = BTreeMap::new();
    for start in edges.keys() {
        let mut stack: Vec<(&str, usize)> = vec![(start.as_str(), 0)];
        while let Some((node, idx)) = stack.last_mut() {
            if *idx == 0 {
                match state.get(*node).copied().unwrap_or(0) {
                    2 => {
                        stack.pop();
                        continue;
                    }
                    1 => {
                        return Err(CoreError::Validation(format!(
                            "problem_account_reference_cycle: cycle detected at '{node}'"
                        )));
                    }
                    _ => {
                        state.insert(*node, 1);
                    }
                }
            }
            let neighbors = edges.get(*node).map(Vec::as_slice).unwrap_or(&[]);
            if *idx < neighbors.len() {
                let next = neighbors[*idx].as_str();
                *idx += 1;
                if state.get(next).copied().unwrap_or(0) == 1 {
                    return Err(CoreError::Validation(format!(
                        "problem_account_reference_cycle: cycle involving '{next}'"
                    )));
                }
                stack.push((next, 0));
            } else {
                state.insert(*node, 2);
                stack.pop();
            }
        }
    }
    Ok(())
}

fn validate_accounts_v2(
    accounts: &Map<String, Value>,
    neighbours: &[String],
) -> CoreResult<(BTreeSet<String>, BTreeSet<String>)> {
    for req in REQUIRED_ACCOUNT_SECTIONS {
        if !accounts.contains_key(*req) {
            return Err(CoreError::Validation(format!(
                "accounts missing required section '{req}'"
            )));
        }
    }
    let answer = require_obj(&accounts["answer"], "accounts.answer")?;
    let ans_status = require_enum(answer, "status", &["none", "forecast", "conjectured"])?;
    let ans_ev = accounts["answer_evidence"]
        .as_array()
        .ok_or_else(|| CoreError::Validation("accounts.answer_evidence must be an array".into()))?;
    if ans_status == "conjectured"
        && !ans_ev
            .iter()
            .any(|e| e.get("direction").and_then(Value::as_str) == Some("for"))
    {
        return Err(CoreError::Validation(
            "conjectured answer requires at least one answer_evidence entry with direction 'for'"
                .into(),
        ));
    }

    let alts = accounts["alternatives"]
        .as_array()
        .ok_or_else(|| CoreError::Validation("accounts.alternatives must be an array".into()))?;
    let mut alt_neighbours = BTreeSet::new();
    for a in alts {
        let aobj = require_obj(a, "alternatives[]")?;
        let _ = require_enum(aobj, "role", ALTERNATIVE_ROLES)?;
        if let Some(n) = aobj.get("neighbour").and_then(Value::as_str) {
            alt_neighbours.insert(n.to_string());
        }
    }
    let expected_neigh: BTreeSet<String> = neighbours.iter().cloned().collect();
    if !expected_neigh.is_subset(&alt_neighbours) {
        return Err(CoreError::Validation(
            "accounts.alternatives must cover every declared statement neighbour".into(),
        ));
    }

    let strengths = accounts["strength"]
        .as_array()
        .ok_or_else(|| CoreError::Validation("accounts.strength must be an array".into()))?;
    let mut heads = BTreeSet::new();
    for s in strengths {
        let sobj = require_obj(s, "strength[]")?;
        heads.insert(require_enum(sobj, "head", STRENGTH_HEADS)?);
    }
    if heads.len() != STRENGTH_HEADS.len() {
        return Err(CoreError::Validation(
            "accounts.strength must include all four heads: range_of_instances, constants, exponents, exactness".into(),
        ));
    }

    let mut all_ids = BTreeSet::new();
    let mut expected_rel_ids = BTreeSet::new();
    let mut edges: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (sec_name, sec_val) in accounts {
        let Some(arr) = sec_val.as_array() else {
            continue;
        };
        for item in arr {
            let Some(iobj) = item.as_object() else {
                continue;
            };
            if let Some(eid) = iobj.get("id").and_then(Value::as_str) {
                if eid == "statement" || !all_ids.insert(eid.to_string()) {
                    return Err(CoreError::Validation(format!(
                        "problem_account_id_conflict: invalid or duplicate account entry id '{eid}'"
                    )));
                }
                if sec_name == "relations" {
                    let _ = require_enum(iobj, "kind", RELATION_KINDS)?;
                    let standing = require_enum(iobj, "standing", &["established", "expected"])?;
                    if standing == "expected" {
                        expected_rel_ids.insert(eid.to_string());
                    }
                }
                if let Some(refs) = iobj.get("refs").and_then(Value::as_array) {
                    edges.insert(
                        eid.to_string(),
                        refs.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect(),
                    );
                }
            }
        }
    }
    check_account_graph_acyclic(&edges)?;

    let has_passed_test_check = accounts
        .get("checks")
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.iter()
                .any(|c| c.get("passed").and_then(Value::as_bool) == Some(true))
        });
    let has_passed_test_ev = ans_ev.iter().any(|e| {
        e.get("kind")
            .and_then(|k| k.get("kind"))
            .and_then(Value::as_str)
            == Some("passed_test")
    });
    let has_gain = accounts.get("gain").is_some_and(|v| !v.is_null());
    if has_passed_test_check || has_passed_test_ev || has_gain {
        let cov_nonempty = accounts
            .get("search_coverage")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty());
        if accounts.get("checks").is_none() || !has_gain || !cov_nonempty {
            return Err(CoreError::Validation(
                "tier-two value account requires 'checks', 'gain', and non-empty 'search_coverage'"
                    .into(),
            ));
        }
    }

    let refuted = accounts["refuted_conjectures"]
        .as_array()
        .ok_or_else(|| CoreError::Validation("refuted_conjectures must be an array".into()))?;
    if !refuted.is_empty() {
        let replacements = accounts
            .get("replacement")
            .and_then(Value::as_array)
            .filter(|a| a.len() >= refuted.len())
            .ok_or_else(|| {
                CoreError::Validation(
                    "every refuted_conjectures entry requires a matching replacement entry backed by admissible evidence".into(),
                )
            })?;
        for rep in replacements {
            let robj = require_obj(rep, "replacement[]")?;
            let ok = robj
                .get("evidence")
                .and_then(Value::as_array)
                .is_some_and(|ev| {
                    !ev.is_empty()
                        && ev.iter().all(|e| {
                            e.get("kind")
                                .and_then(Value::as_str)
                                .is_some_and(|k| ADMISSIBLE_EVIDENCE_KINDS.contains(&k))
                        })
                });
            if !ok {
                return Err(CoreError::Validation(
                    "replacement evidence must consist strictly of admissible entries (reading, computation, result)".into(),
                ));
            }
        }
    }
    Ok((all_ids, expected_rel_ids))
}

fn validate_value_section(
    name: &str,
    section: &Value,
    min_utf16: usize,
    max_utf16: usize,
    account_ids: &BTreeSet<String>,
    expected_rel_ids: &BTreeSet<String>,
) -> CoreResult<()> {
    let paragraphs = section
        .as_array()
        .filter(|a| !a.is_empty())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "section '{name}' must be a non-empty paragraph array"
            ))
        })?;
    let mut joined = Vec::with_capacity(paragraphs.len());
    for (idx, p) in paragraphs.iter().enumerate() {
        let pobj = require_obj(p, &format!("{name}[{idx}]"))?;
        let text = require_str(pobj, "text")?;
        joined.push(text);
        let field_fact = pobj.get("field_fact").and_then(Value::as_bool) == Some(true);
        let evs = pobj
            .get("evidence")
            .and_then(Value::as_array)
            .filter(|a| !a.is_empty())
            .ok_or_else(|| {
                CoreError::Validation(format!("{name}[{idx}] must cite non-empty evidence"))
            })?;
        let mut all_expected = true;
        for e in evs {
            let eobj = require_obj(e, &format!("{name}[{idx}].evidence[]"))?;
            match eobj.get("kind").and_then(Value::as_str) {
                Some("account") => {
                    let aid = require_str(eobj, "id")?;
                    if !account_ids.contains(aid) {
                        return Err(CoreError::Validation(format!(
                            "{name}[{idx}] cites unknown account entry '{aid}'"
                        )));
                    }
                    if !expected_rel_ids.contains(aid) {
                        all_expected = false;
                    }
                }
                Some("reading") if field_fact => {
                    let _ = require_str(eobj, "version_id")?;
                    let _ = require_str(eobj, "reading_id")?;
                    all_expected = false;
                }
                _ => {
                    return Err(CoreError::Validation(format!(
                        "{name}[{idx}] evidence must cite an account entry (or reading when field_fact is true)"
                    )));
                }
            }
        }
        if all_expected {
            return Err(CoreError::Validation(format!(
                "problem_value_expected_only: {name}[{idx}] cites solely expected relations"
            )));
        }
    }
    let _ = validate_plain_text_bounds(name, &joined.join("\n\n"), min_utf16, max_utf16, true)?;
    Ok(())
}

pub fn record_problem_value(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_obj(&payload, "problem value payload")?;
    let id = require_str(obj, "id")?.to_string();
    let statement_id = require_str(obj, "statement_id")?.to_string();
    let accounts = require_obj(
        obj.get("accounts")
            .ok_or_else(|| CoreError::Validation("problem value requires 'accounts'".into()))?,
        "accounts",
    )?;
    let store = ResearchStore::open(workspace, false)?;
    let snap = store.load_snapshot()?;
    let stmt = find_current_statement(&snap).ok_or_else(|| {
        CoreError::Validation("problem_statement_missing: no current statement".into())
    })?;
    if stmt.get("id").and_then(Value::as_str) != Some(statement_id.as_str()) {
        return Err(CoreError::Validation(
            "problem value statement_id does not match current statement".into(),
        ));
    }
    let neighbours: Vec<String> = stmt
        .get("neighbours")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let (account_ids, expected_rel_ids) = validate_accounts_v2(accounts, &neighbours)?;

    validate_value_section(
        "motivation",
        obj.get("motivation").unwrap_or(&Value::Null),
        100,
        10_000,
        &account_ids,
        &expected_rel_ids,
    )?;
    validate_value_section(
        "current_state",
        obj.get("current_state").unwrap_or(&Value::Null),
        100,
        10_000,
        &account_ids,
        &expected_rel_ids,
    )?;
    validate_value_section(
        "changes_if_resolved",
        obj.get("changes_if_resolved").unwrap_or(&Value::Null),
        100,
        5_000,
        &account_ids,
        &expected_rel_ids,
    )?;

    let mut rec = obj.clone();
    rec.insert("accounts_version".into(), json!(2));
    let stored = Value::Object(rec);
    store.mutate(
        "problem.value",
        payload,
        expected_revision,
        request_id,
        |tx| {
            put_immutable_record(tx, "problem_value", &id, stored.clone())?;
            Ok(stored)
        },
    )
}

pub fn record_problem_assessment(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_obj(&payload, "problem assessment payload")?;
    let id = require_str(obj, "id")?.to_string();
    let statement_id = require_str(obj, "statement_id")?.to_string();
    let grades = obj
        .get("grades")
        .ok_or_else(|| CoreError::Validation("assessment missing 'grades'".into()))?;
    let shortfalls = assess_rubric_grades(grades)?;
    let items = require_obj(
        obj.get("items")
            .ok_or_else(|| CoreError::Validation("assessment missing 'items'".into()))?,
        "items",
    )?;
    for key in ADMISSION_ITEMS.iter().chain(NON_ADMISSION_ITEMS.iter()) {
        let entry = require_obj(
            items.get(*key).ok_or_else(|| {
                CoreError::Validation(format!("assessment.items missing '{key}'"))
            })?,
            &format!("items.{key}"),
        )?;
        let _ = require_str(entry, "note")?;
        let ev = entry
            .get("evidence")
            .and_then(Value::as_array)
            .ok_or_else(|| CoreError::Validation(format!("items.{key}.evidence must be array")))?;
        validate_evidence_entries(ev)?;
    }
    let primary = require_obj(
        obj.get("primary")
            .ok_or_else(|| CoreError::Validation("assessment missing 'primary'".into()))?,
        "primary",
    )?;
    let ground = require_enum(primary, "ground", RUBRIC_GROUNDS)?;
    let _criterion = require_enum(primary, "criterion", RUBRIC_CRITERIA)?;
    let sig_val = grades["significance"][ground].as_u64().unwrap_or(0);
    if sig_val == 0 {
        return Err(CoreError::Validation(format!(
            "grades.significance.{ground} must be > 0 for primary ground"
        )));
    }

    let store = ResearchStore::open(workspace, false)?;
    let snap = store.load_snapshot()?;
    let stmt = find_current_statement(&snap)
        .ok_or_else(|| CoreError::Validation("problem_statement_missing".into()))?;
    if stmt.get("id").and_then(Value::as_str) != Some(statement_id.as_str()) {
        return Err(CoreError::Validation(
            "assessment statement_id does not match current statement".into(),
        ));
    }
    let mut rec = obj.clone();
    rec.insert("shortfalls".into(), json!(shortfalls));
    let stored = Value::Object(rec);
    store.mutate(
        "problem.assessment",
        payload,
        expected_revision,
        request_id,
        |tx| {
            put_immutable_record(tx, "problem_assessment", &id, stored.clone())?;
            Ok(stored)
        },
    )
}

fn evaluate_problem_reviews(snap: &StoreSnapshot) -> Vec<Value> {
    let mut obligations = Vec::new();
    let vrs = snap.list_kind("value_review");
    let bar_ids: Vec<String> = vrs
        .iter()
        .filter(|(_, v)| v.get("stage").and_then(Value::as_str) == Some("bar"))
        .map(|(k, _)| k.clone())
        .collect();
    if bar_ids.len() < 2
        || verify_independent_review_ids(snap, &bar_ids[..2], "bar", 2, 2, "problem_bar_pending")
            .is_err()
    {
        obligations.push(json!({"code": "problem_bar_pending"}));
    }

    let result_ids: Vec<String> = vrs
        .iter()
        .filter(|(_, v)| v.get("stage").and_then(Value::as_str) == Some("result"))
        .map(|(k, _)| k.clone())
        .collect();
    if result_ids.len() < 2
        || verify_independent_review_ids(
            snap,
            &result_ids[..2],
            "result",
            2,
            2,
            "problem_result_pending",
        )
        .is_err()
    {
        obligations.push(json!({"code": "problem_result_pending"}));
        return obligations;
    }

    let active_results: Vec<&Value> = result_ids.iter().rev().take(2).map(|id| &vrs[id]).collect();
    for rv in &active_results {
        if rv["value"].get("status").and_then(Value::as_str) != Some("sufficient") {
            obligations
                .push(json!({"code": "problem_result_not_sufficient", "review_id": rv["id"]}));
        }
        let passed: BTreeSet<&str> = rv["value"]
            .get("assurances")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter(|x| x.get("status").and_then(Value::as_str) == Some("passed"))
                    .filter_map(|x| x.get("check").and_then(Value::as_str))
                    .collect()
            })
            .unwrap_or_default();
        if !PROBLEM_CHECKS.iter().all(|c| passed.contains(c)) {
            obligations.push(json!({"code": "problem_checks_incomplete", "review_id": rv["id"]}));
        }
    }

    let mut all_objections = BTreeSet::new();
    for (rid, rv) in &vrs {
        if let Some(objs) = rv.get("objections").and_then(Value::as_array) {
            for o in objs {
                if let Some(oid) = o.get("id").and_then(Value::as_str) {
                    all_objections.insert(oid.to_string());
                }
            }
        }
        if rv.get("stage").and_then(Value::as_str) == Some("result")
            && let Some(grades) = rv.get("grades")
            && let Ok(shortfalls) = assess_rubric_grades(grades)
        {
            for item in shortfalls {
                all_objections.insert(format!("rubric:{rid}:{item}"));
            }
        }
    }
    for carry in snap.list_kind("problem_objection_carry").values() {
        if let Some(ids) = carry.get("imported_ids").and_then(Value::as_array) {
            for oid in ids.iter().filter_map(Value::as_str) {
                all_objections.insert(oid.to_string());
            }
        }
    }

    let adjs = snap.list_kind("review_adjudication");
    for oid in all_objections {
        let is_rubric = oid.starts_with("rubric:");
        let cleared_by_adj = adjs.values().any(|a| {
            if a.get("objection_id").and_then(Value::as_str) != Some(oid.as_str()) {
                return false;
            }
            let asg_id = a.get("assignment_id").and_then(Value::as_str).unwrap_or("");
            let ready = assess_assignment_state(snap, asg_id)
                .ok()
                .and_then(|s| s.get("ready").and_then(Value::as_bool))
                == Some(true);
            let disp = a.get("disposition").and_then(Value::as_str).unwrap_or("");
            ready && (disp == "not_upheld" || (!is_rubric && disp == "not_binding"))
        });
        let cleared_by_results = !is_rubric
            && active_results.len() == 2
            && active_results.iter().all(|rv| {
                let marked_resolved = rv["value"]
                    .get("objection_findings")
                    .and_then(Value::as_array)
                    .is_some_and(|arr| {
                        arr.iter().any(|f| {
                            f.get("id").and_then(Value::as_str) == Some(oid.as_str())
                                && f.get("status").and_then(Value::as_str) == Some("resolved")
                        })
                    });
                let restated = rv
                    .get("objections")
                    .and_then(Value::as_array)
                    .is_some_and(|arr| {
                        arr.iter()
                            .any(|o| o.get("id").and_then(Value::as_str) == Some(oid.as_str()))
                    });
                marked_resolved && !restated
            });
        if !cleared_by_adj && !cleared_by_results {
            obligations.push(json!({
                "code": if is_rubric { "problem_rubric_shortfall" } else { "problem_objection_unresolved" },
                "objection_id": oid,
            }));
        }
    }
    obligations
}

fn evaluate_minimum_obligations(snap: &StoreSnapshot) -> (Vec<Value>, bool, bool, bool, bool) {
    let mut obligations = Vec::new();
    let current_cands = find_current_candidates(snap);
    let mut expected_keys: Vec<String> = current_cands.keys().cloned().collect();
    expected_keys.sort();
    let carry_digest =
        compute_carry_set_digest(&snap.list_kind("problem_objection_carry")).unwrap_or_default();
    let current_slate = snap
        .list_kind("problem_slate")
        .into_values()
        .last()
        .filter(|sl| {
            sl.get("candidate_ids") == Some(&json!(expected_keys))
                && sl
                    .get("problem_objection_carry_digest")
                    .and_then(Value::as_str)
                    == Some(carry_digest.as_str())
        });
    let has_slate = current_slate.is_some();
    if !has_slate {
        obligations.push(json!({"code": "problem_slate_missing"}));
    }

    let stmt = find_current_statement(snap);
    let has_stmt = stmt.is_some();
    let stmt_id = stmt
        .as_ref()
        .and_then(|s| s.get("id").and_then(Value::as_str))
        .unwrap_or("");
    if let (Some(sl), Some(st)) = (&current_slate, &stmt)
        && let Some(cid) = st.get("candidate_id").and_then(Value::as_str)
        && !sl["selected"]
            .as_array()
            .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(cid)))
    {
        obligations.push(json!({"code": "problem_candidate_unselected", "candidate_id": cid}));
    }
    if !has_stmt {
        obligations.push(json!({"code": "problem_statement_missing"}));
    }

    let attempts: Vec<Value> = snap
        .list_kind("problem_attempt")
        .into_values()
        .filter(|a| a.get("statement_id").and_then(Value::as_str) == Some(stmt_id))
        .collect();
    let mut attempt_ok = true;
    if attempts.is_empty() {
        obligations.push(json!({"code": "problem_attempt_missing"}));
        attempt_ok = false;
    } else if attempts
        .iter()
        .any(|a| a["outcomes"].get("resolved").and_then(Value::as_bool) == Some(true))
    {
        obligations.push(json!({"code": "problem_attempt_resolved"}));
        attempt_ok = false;
    }

    let open_obs = assess_openness(snap);
    let open_ok = open_obs.is_empty();
    obligations.extend(open_obs);

    let has_val = snap
        .list_kind("problem_value")
        .values()
        .any(|v| v.get("statement_id").and_then(Value::as_str) == Some(stmt_id));
    if !has_val {
        obligations.push(json!({"code": "problem_value_missing"}));
    }

    let assess = snap
        .list_kind("problem_assessment")
        .into_values()
        .rfind(|a| a.get("statement_id").and_then(Value::as_str) == Some(stmt_id));
    match assess {
        None => obligations.push(json!({"code": "problem_assessment_missing"})),
        Some(a) => {
            if a.get("shortfalls")
                .and_then(Value::as_array)
                .is_some_and(|s| !s.is_empty())
            {
                obligations.push(
                    json!({"code": "problem_assessment_shortfall", "shortfalls": a["shortfalls"]}),
                );
            }
        }
    }

    (obligations, has_slate, has_stmt, attempt_ok, open_ok)
}

pub fn record_problem_decision(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_obj(&payload, "problem decision payload")?;
    let id = require_str(obj, "id")?.to_string();
    let action = require_enum(obj, "action", &["post", "revise", "withdraw"])?;
    let _reason = require_str(obj, "reason")?;
    let store = ResearchStore::open(workspace, false)?;
    let snap = store.load_snapshot()?;
    let _ = require_problem_meta(&snap)?;

    if action == "post" {
        let (mut obs, _, _, _, _) = evaluate_minimum_obligations(&snap);
        obs.extend(evaluate_problem_reviews(&snap));
        if !obs.is_empty() {
            return Err(CoreError::Validation(format!(
                "problem_not_ready_to_post: unresolved obligations: {}",
                Value::Array(obs)
            )));
        }
    }

    store.mutate(
        "problem.decision",
        payload.clone(),
        expected_revision,
        request_id,
        |tx| {
            put_immutable_record(tx, "problem_decision", &id, payload.clone())?;
            Ok(payload)
        },
    )
}

pub fn record_problem_posted(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_obj(&payload, "problem posted payload")?;
    let problem_id = require_str(obj, "problem_id")?.to_string();
    let export_dir = PathBuf::from(require_str(obj, "export_directory")?);
    let readiness = assess_problem_post_readiness(workspace)?;
    if readiness.get("ready").and_then(Value::as_bool) != Some(true) {
        return Err(CoreError::Validation(format!(
            "problem_not_ready_to_post: {}",
            readiness["obligations"]
        )));
    }
    let manifest_bytes = fs::read(export_dir.join("manifest.json"))
        .map_err(|e| CoreError::format_io(&export_dir.join("manifest.json"), e))?;
    let export_digest = compute_sha256_hex(&manifest_bytes);
    let snap = ResearchStore::open(workspace, false)?.load_snapshot()?;
    let stmt = find_current_statement(&snap)
        .ok_or_else(|| CoreError::Validation("problem_statement_missing".into()))?;
    let stmt_digest = compute_statement_digest(&stmt)?;
    let key = compute_canonical_digest(
        &json!({"problem_id": problem_id, "export_digest": export_digest}),
    )?;
    let rec = json!({
        "id": key,
        "problem_id": problem_id,
        "export_directory": export_dir.display().to_string(),
        "export_digest": export_digest,
        "statement_digest": stmt_digest,
        "gate": "passed",
        "recorded_at": Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
    });
    ResearchStore::open(workspace, false)?.mutate(
        "problem.posted",
        payload,
        expected_revision,
        request_id,
        |tx| {
            put_immutable_record(tx, "problem_post", &key, rec.clone())?;
            Ok(rec)
        },
    )
}

pub fn record_problem_post_external(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_obj(&payload, "external problem post payload")?;
    let id = require_str(obj, "id")?.to_string();
    let _problem_id = require_str(obj, "problem_id")?;
    validate_sha256_hex(require_str(obj, "statement_digest")?)?;
    let _reason = require_str(obj, "reason")?;
    if !obj.contains_key("evidence") {
        return Err(CoreError::Validation("missing 'evidence'".into()));
    }
    if let Some(ed) = obj.get("export_digest").and_then(Value::as_str) {
        validate_sha256_hex(ed)?;
    }
    let mut rec = obj.clone();
    rec.insert("gate".into(), Value::String("bypassed".into()));
    let stored = Value::Object(rec);
    ResearchStore::open(workspace, false)?.mutate(
        "problem.post_external",
        payload,
        expected_revision,
        request_id,
        |tx| {
            put_immutable_record(tx, "problem_post", &id, stored.clone())?;
            Ok(stored)
        },
    )
}

pub fn record_problem_post_fact(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_obj(&payload, "problem post fact payload")?;
    let id = require_str(obj, "id")?.to_string();
    let post_id = require_str(obj, "post_id")?.to_string();
    let _fact = require_str(obj, "fact")?;
    let _date = require_str(obj, "date")?;
    let _bears = require_obj(
        obj.get("bears_on")
            .ok_or_else(|| CoreError::Validation("missing 'bears_on'".into()))?,
        "bears_on",
    )?;
    if let Some(src) = obj.get("source") {
        validate_evidence_entries(std::slice::from_ref(src))?;
    } else {
        return Err(CoreError::Validation("missing 'source'".into()));
    }
    ResearchStore::open(workspace, false)?.mutate(
        "problem.post_fact",
        payload.clone(),
        expected_revision,
        request_id,
        |tx| {
            if tx.get_record("problem_post", &post_id).is_none() {
                return Err(CoreError::Validation(format!(
                    "unknown problem_post '{post_id}'"
                )));
            }
            put_immutable_record(tx, "problem_post_fact", &id, payload.clone())?;
            Ok(payload)
        },
    )
}

pub fn record_problem_report(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_obj(&payload, "problem report payload")?;
    let id = require_str(obj, "id")?.to_string();
    let reopen_when = require_str(obj, "reopen_when")?.to_string();

    let store = ResearchStore::open(workspace, false)?;
    let snap = store.load_snapshot()?;
    let _ = require_problem_meta(&snap)?;

    let mut latest_form_disp: BTreeMap<String, String> = BTreeMap::new();
    for ev in &snap.events {
        for ch in &ev.changes {
            if ch.kind == "form_outcome"
                && ch.value["target"].get("kind").and_then(Value::as_str) == Some("form")
                && let (Some(fid), Some(disp)) = (
                    ch.value.get("form_id").and_then(Value::as_str),
                    ch.value.get("disposition").and_then(Value::as_str),
                )
            {
                latest_form_disp.insert(fid.to_string(), disp.to_string());
            }
        }
    }
    let open_forms: Vec<&String> = latest_form_disp
        .iter()
        .filter(|(_, d)| d.as_str() == "open")
        .map(|(f, _)| f)
        .collect();
    if !open_forms.is_empty() {
        return Err(CoreError::Validation(format!(
            "problem_report_forms_open: close open forms before writing report: {open_forms:?}"
        )));
    }

    let has_forms = !snap.list_kind("forming_call").is_empty();
    let has_posts = !snap.list_kind("problem_post").is_empty();
    let outcome = if !has_forms {
        "No statement was formed"
    } else if !has_posts {
        "Statements were formed and none was posted"
    } else {
        "Only ordinary problems were posted"
    };
    let rec = json!({
        "id": id,
        "reopen_when": reopen_when,
        "outcome": outcome,
        "form_count": latest_form_disp.len(),
        "post_count": snap.list_kind("problem_post").len(),
    });
    store.mutate(
        "problem.report",
        payload,
        expected_revision,
        request_id,
        |tx| {
            put_immutable_record(tx, "problem_report", &id, rec.clone())?;
            Ok(rec)
        },
    )
}

pub fn record_problem_search_step(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_obj(&payload, "problem search step payload")?;
    let id = require_str(obj, "id")?.to_string();
    let slate_id = require_str(obj, "slate_id")?.to_string();
    let _way = require_enum(obj, "way", SEARCH_WAYS)?;
    let _learned = require_str(obj, "learned")?;
    let _plan = require_str(obj, "plan")?;
    if obj
        .get("other_leads")
        .and_then(Value::as_array)
        .is_some_and(|a| a.len() > 16)
    {
        return Err(CoreError::Validation(
            "other_leads exceeds maximum limit of 16".into(),
        ));
    }
    ResearchStore::open(workspace, false)?.mutate(
        "problem.search_step",
        payload.clone(),
        expected_revision,
        request_id,
        |tx| {
            if tx.get_record("problem_slate", &slate_id).is_none() {
                return Err(CoreError::Validation(format!(
                    "unknown problem_slate '{slate_id}'"
                )));
            }
            put_immutable_record(tx, "problem_search_step", &id, payload.clone())?;
            Ok(payload)
        },
    )
}

pub fn assess_problem_post_readiness(workspace: &Path) -> CoreResult<Value> {
    let store = ResearchStore::open(workspace, false)?;
    let snap = store.load_snapshot()?;
    let _ = require_problem_meta(&snap)?;

    let (mut min_obs, has_slate, has_stmt, attempt_ok, open_ok) =
        evaluate_minimum_obligations(&snap);
    let rev_obs = evaluate_problem_reviews(&snap);
    let min_empty = min_obs.is_empty();
    let rev_empty = rev_obs.is_empty();

    let latest_post_decision = snap
        .events
        .iter()
        .flat_map(|e| e.changes.iter())
        .filter(|c| c.kind == "problem_decision")
        .map(|c| &c.value)
        .next_back();
    let decided_post =
        latest_post_decision.and_then(|d| d.get("action").and_then(Value::as_str)) == Some("post");

    let stmt_digest = find_current_statement(&snap).and_then(|s| compute_statement_digest(&s).ok());
    let already_posted = stmt_digest.as_deref().is_some_and(|sd| {
        snap.list_kind("problem_post")
            .values()
            .any(|p| p.get("statement_digest").and_then(Value::as_str) == Some(sd))
    });

    min_obs.extend(rev_obs);
    if !decided_post {
        min_obs.push(json!({"code": "problem_decision_missing"}));
    }
    if already_posted {
        min_obs.push(json!({"code": "problem_already_posted"}));
    }

    let milestone = if already_posted {
        "post"
    } else if min_empty && rev_empty && decided_post {
        "value"
    } else if has_stmt && attempt_ok && open_ok {
        "openness"
    } else if has_stmt && attempt_ok {
        "attempt"
    } else if has_slate && has_stmt {
        "formulation"
    } else if has_slate {
        "slate"
    } else {
        "exploration"
    };

    Ok(json!({
        "ready": min_obs.is_empty(),
        "milestone": milestone,
        "already_posted": already_posted,
        "obligations": min_obs,
        "revision": snap.revision,
    }))
}

pub fn export_problem_bundle(workspace: &Path, destination: Option<&Path>) -> CoreResult<Value> {
    let exports_root = workspace.join("final").join("problem").join("exports");
    let dest = match destination {
        Some(raw) => {
            let joined = if raw.is_absolute() {
                raw.to_path_buf()
            } else {
                workspace.join(raw)
            };
            let mut norm = PathBuf::new();
            for comp in joined.components() {
                match comp {
                    Component::CurDir => {}
                    Component::ParentDir => {
                        norm.pop();
                    }
                    other => norm.push(other.as_os_str()),
                }
            }
            if !norm.starts_with(&exports_root) || norm == exports_root {
                return Err(CoreError::Usage(format!(
                    "problem export destination must reside under {}",
                    exports_root.display()
                )));
            }
            norm
        }
        None => exports_root.join("latest"),
    };

    let store = ResearchStore::open(workspace, false)?;
    let snap = store.load_snapshot()?;
    let stmt = find_current_statement(&snap)
        .ok_or_else(|| CoreError::Validation("problem_statement_missing".into()))?;
    let readiness = assess_problem_post_readiness(workspace)?;
    let value_rec = snap.list_kind("problem_value").into_values().last();

    fs::create_dir_all(&dest).map_err(|e| CoreError::format_io(&dest, e))?;
    let stmt_bytes = encode_canonical_json(&stmt)?.into_bytes();
    let read_bytes = encode_canonical_json(&readiness)?.into_bytes();
    let val_bytes = encode_canonical_json(&value_rec.unwrap_or(Value::Null))?.into_bytes();
    write_atomic_bytes(&dest.join("statement.json"), &stmt_bytes, false)?;
    write_atomic_bytes(&dest.join("readiness.json"), &read_bytes, false)?;
    write_atomic_bytes(&dest.join("value.json"), &val_bytes, false)?;

    let manifest = json!({
        "schema_version": 1,
        "revision": snap.revision,
        "statement_digest": compute_statement_digest(&stmt)?,
        "files": {
            "statement.json": compute_sha256_hex(&stmt_bytes),
            "readiness.json": compute_sha256_hex(&read_bytes),
            "value.json": compute_sha256_hex(&val_bytes),
        },
    });
    let manifest_bytes = encode_canonical_json(&manifest)?.into_bytes();
    let export_digest = compute_sha256_hex(&manifest_bytes);
    write_atomic_bytes(&dest.join("manifest.json"), &manifest_bytes, false)?;

    Ok(json!({
        "destination": dest.display().to_string(),
        "export_digest": export_digest,
        "revision": snap.revision,
    }))
}
