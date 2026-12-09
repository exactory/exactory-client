use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

use chrono::Utc;
use serde_json::{Map, Value, json};

use crate::error::{CoreError, CoreResult};
use crate::fs_atomic::{
    compute_file_hashes, compute_sha256_hex, read_regular_file, write_atomic_bytes,
};
use crate::math_search::is_native_attempt_resolved;
use crate::openness::assess_openness;
use crate::review::{
    PROBLEM_REVIEW_PROTOCOL, PROBLEM_REVIEW_PROTOCOL_V6, assess_assignment_state,
    compute_carry_set_digest, is_objection_applicable_to_candidate, load_assignment_packet,
    normalize_actor_id, project_review_chains, put_immutable_record, validate_evidence_entries,
};
use crate::store::{
    ArtifactRef, ArtifactStore, ResearchStore, StoreSnapshot, compute_canonical_digest,
    encode_canonical_json, validate_sha256_hex,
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
const V6_CANDIDATE_FIELDS: &[&str] = &["nearest_statements", "open_item", "expected_tie"];
const V6_VALUE_FIELDS: &[&str] = &[
    "open_item",
    "tie",
    "change_at_item",
    "attempt_entry",
    "why_unasked",
    "compared_with",
];
const EXPORT_KINDS: &[&str] = &["problem", "problem-override"];

fn is_problem_review_v6(meta: &Value) -> bool {
    meta.get("review_protocol").and_then(Value::as_str) == Some(PROBLEM_REVIEW_PROTOCOL_V6)
}

fn has_non_empty_field(obj: &Map<String, Value>, field: &str) -> bool {
    match obj.get(field) {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(Value::Array(arr)) => !arr.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
        Some(_) => true,
    }
}

fn parse_non_empty_string_array(
    obj: &Map<String, Value>,
    field: &str,
    required: bool,
) -> CoreResult<Vec<String>> {
    let Some(raw_val) = obj.get(field) else {
        return if required {
            Err(CoreError::Validation(format!(
                "missing required '{field}' array"
            )))
        } else {
            Ok(Vec::new())
        };
    };
    let arr = raw_val
        .as_array()
        .ok_or_else(|| CoreError::Validation(format!("field '{field}' must be an array")))?;
    let mut out = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let s = item
            .as_str()
            .ok_or_else(|| {
                CoreError::Validation(format!("field '{field}[{idx}]' must be a string"))
            })?
            .trim();
        if s.is_empty() {
            return Err(CoreError::Validation(format!(
                "field '{field}[{idx}]' must not be blank"
            )));
        }
        out.push(s.to_string());
    }
    Ok(out)
}

fn parse_forming_artifact_ref(obj: &Map<String, Value>, label: &str) -> CoreResult<ArtifactRef> {
    if obj.len() != 4 {
        return Err(CoreError::Validation(format!(
            "evidence.shape: {label} must be a 4-field ArtifactRef, source descriptor, or record descriptor"
        )));
    }
    if let Ok(aref) = serde_json::from_value::<ArtifactRef>(Value::Object(obj.clone())) {
        validate_sha256_hex(&aref.sha256)?;
        return Ok(aref);
    }
    let sha256 = obj
        .get("sha256")
        .or_else(|| obj.get("digest"))
        .or_else(|| obj.get("id"))
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CoreError::Validation(format!("evidence.shape: {label} missing sha256/digest/id"))
        })?;
    validate_sha256_hex(sha256)?;
    let path = require_str(obj, "path")?;
    let media_type = require_str(obj, "media_type")?;
    let size = obj
        .get("size")
        .or_else(|| obj.get("size_bytes"))
        .and_then(Value::as_u64)
        .ok_or_else(|| {
            CoreError::Validation(format!("evidence.shape: {label} missing size/size_bytes"))
        })?;
    Ok(ArtifactRef {
        sha256: sha256.to_string(),
        path: path.to_string(),
        size,
        media_type: media_type.to_string(),
    })
}

fn collect_forming_slots(fc: &Value) -> Vec<(&'static str, &Map<String, Value>)> {
    let mut items = Vec::new();
    if let Some(places) = fc
        .get("question")
        .and_then(|q| q.get("places"))
        .and_then(Value::as_array)
    {
        for entry in places {
            if let Some(map) = entry.as_object() {
                items.push(("question.places", map));
            }
        }
    }
    if let Some(inputs) = fc.get("inputs").and_then(Value::as_array) {
        for entry in inputs {
            if let Some(map) = entry.as_object() {
                items.push(("inputs", map));
            }
        }
    }
    if let Some(forms) = fc.get("forms").and_then(Value::as_array) {
        for form in forms {
            if let Some(grounds) = form.get("grounds").and_then(Value::as_array) {
                for entry in grounds {
                    if let Some(map) = entry.as_object() {
                        items.push(("forms.grounds", map));
                    }
                }
            }
        }
    }
    items
}

pub fn collect_and_verify_forming_evidence(
    snap: &StoreSnapshot,
    artifacts: &ArtifactStore,
    forming_calls: &[&Value],
) -> CoreResult<Value> {
    let mut entries = Vec::new();
    let mut digests = BTreeSet::new();
    let mut seen_entries = BTreeSet::new();
    let mut total_bytes = 0u64;

    for fc in forming_calls {
        let fc_id = fc.get("id").and_then(Value::as_str).unwrap_or("");
        for (idx, (slot, desc)) in collect_forming_slots(fc).into_iter().enumerate() {
            let label = format!("forming_call '{fc_id}' {slot}[{idx}]");
            let (entry_kind, digest, size_bytes) = if let Some(kind) =
                desc.get("kind").and_then(Value::as_str)
            {
                match kind {
                    "source" => {
                        let link =
                            desc.get("link").and_then(Value::as_object).ok_or_else(|| {
                                CoreError::Validation(format!(
                                    "evidence.shape: {label} source descriptor missing link object"
                                ))
                            })?;
                        let _ = require_str(link, "version_id")?;
                        let _ = require_str(link, "source_id")?;
                        let _ = require_str(link, "locator")?;
                        let art_obj = require_obj(
                            link.get("artifact").ok_or_else(|| {
                                CoreError::Validation(format!(
                                    "evidence.shape: {label} source link missing artifact"
                                ))
                            })?,
                            &format!("{label}.link.artifact"),
                        )?;
                        let aref =
                            parse_forming_artifact_ref(art_obj, &format!("{label}.link.artifact"))?;
                        artifacts.verify_any(&aref)?;
                        ("source", aref.sha256, aref.size)
                    }
                    "record" => {
                        let record_kind = require_str(desc, "record_kind")?;
                        let rec_id = require_str(desc, "id")?;
                        let stored = snap
                                .records
                                .get(record_kind)
                                .and_then(|m| m.get(rec_id))
                                .ok_or_else(|| {
                                    CoreError::Validation(format!(
                                        "forming_evidence_missing: {label} references unknown record '{record_kind}/{rec_id}'"
                                    ))
                                })?;
                        if let Some(expected_digest) = desc.get("digest").and_then(Value::as_str) {
                            validate_sha256_hex(expected_digest)?;
                            if stored.digest != expected_digest {
                                return Err(CoreError::Validation(format!(
                                    "forming_evidence_digest_mismatch: {label} digest mismatch for '{record_kind}/{rec_id}'"
                                )));
                            }
                        }
                        ("record", stored.digest.clone(), 0)
                    }
                    _ => {
                        return Err(CoreError::Validation(format!(
                            "evidence.shape: unsupported forming evidence kind '{kind}' at {label}"
                        )));
                    }
                }
            } else {
                let aref = parse_forming_artifact_ref(desc, &label)?;
                artifacts.verify_any(&aref)?;
                ("artifact", aref.sha256, aref.size)
            };

            let desc_val = Value::Object(desc.clone());
            let entry_key = compute_canonical_digest(&desc_val)?;
            if seen_entries.insert(entry_key) {
                total_bytes = total_bytes.saturating_add(size_bytes);
                digests.insert(digest.clone());
                entries.push(json!({
                    "forming_call_id": fc_id,
                    "slot": slot,
                    "kind": entry_kind,
                    "digest": digest,
                    "size_bytes": size_bytes,
                    "descriptor": desc_val,
                }));
            }
        }
    }

    Ok(json!({
        "evidence_count": entries.len(),
        "total_bytes": total_bytes,
        "digests": digests.into_iter().collect::<Vec<String>>(),
        "entries": entries,
    }))
}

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

    let review_protocol = match obj.get("review_protocol").filter(|v| !v.is_null()) {
        Some(val) => {
            let proto = val
                .as_str()
                .map(str::trim)
                .ok_or_else(|| CoreError::Validation("review_protocol must be a string".into()))?;
            if proto != PROBLEM_REVIEW_PROTOCOL && proto != PROBLEM_REVIEW_PROTOCOL_V6 {
                return Err(CoreError::Validation(format!(
                    "invalid review_protocol '{proto}' (expected {PROBLEM_REVIEW_PROTOCOL} or {PROBLEM_REVIEW_PROTOCOL_V6})"
                )));
            }
            Some(proto.to_string())
        }
        None => None,
    };

    let now = Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let mut meta = json!({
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
    if let (Some(proto), Some(map)) = (review_protocol, meta.as_object_mut()) {
        map.insert("review_protocol".into(), Value::String(proto));
    }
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
    if !collect_forming_slots(&payload).is_empty() {
        let snap = store.load_snapshot()?;
        let artifacts = store.build_artifact_store();
        let _ = collect_and_verify_forming_evidence(&snap, &artifacts, &[&payload])?;
    }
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
            let meta = tx
                .get_record("problem_meta", "workspace")
                .ok_or_else(|| CoreError::Validation("problem_not_initialized".into()))?;
            if is_problem_review_v6(meta) {
                for field in V6_CANDIDATE_FIELDS {
                    if !has_non_empty_field(obj, field) {
                        return Err(CoreError::Validation(format!(
                            "problem_v6_field_missing: candidate requires non-empty '{field}' under {PROBLEM_REVIEW_PROTOCOL_V6}"
                        )));
                    }
                }
            }
            if let Some(ref pid) = prev
                && tx.get_record("problem_candidate", pid).is_none()
            {
                return Err(CoreError::Validation(format!(
                    "previous candidate '{pid}' does not exist"
                )));
            }
            put_immutable_record(tx, "problem_candidate", &id, payload.clone())?;
            Ok(payload.clone())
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

fn collect_normalized_reviewers(snap: &StoreSnapshot, review_ids: &[String]) -> BTreeSet<String> {
    let mut reviewers = BTreeSet::new();
    for rid in review_ids {
        if let Some(asg_id) = snap
            .get_record("value_review", rid)
            .and_then(|vr| vr.get("assignment_id"))
            .and_then(Value::as_str)
            && let Some(rev) = snap
                .get_record("review_assignment", asg_id)
                .and_then(|a| a.get("reviewer_id"))
                .and_then(Value::as_str)
        {
            reviewers.insert(normalize_actor_id(rev));
        }
    }
    reviewers
}

fn has_clearing_first_question_adjudication(
    snap: &StoreSnapshot,
    meta: &Value,
    panel_reviewers: &BTreeSet<String>,
    refusing_objection_ids: &BTreeSet<String>,
) -> bool {
    let authors: BTreeSet<String> = meta
        .get("authors")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(normalize_actor_id)
                .collect()
        })
        .unwrap_or_default();
    snap.list_kind("review_adjudication").values().any(|adj| {
        let disp = adj.get("disposition").and_then(Value::as_str).unwrap_or("");
        if disp != "not_upheld" && disp != "not_binding" {
            return false;
        }
        let oid = adj
            .get("objection_id")
            .and_then(Value::as_str)
            .unwrap_or("");
        let targets_fq = oid.contains("first_question")
            || oid.contains("within_specialist_routine")
            || refusing_objection_ids.contains(oid);
        if !targets_fq {
            return false;
        }
        let Some(asg_id) = adj.get("assignment_id").and_then(Value::as_str) else {
            return false;
        };
        let Some(asg) = snap.get_record("review_assignment", asg_id) else {
            return false;
        };
        if asg.get("role").and_then(Value::as_str) != Some("adjudicator") {
            return false;
        }
        let adj_rev =
            normalize_actor_id(asg.get("reviewer_id").and_then(Value::as_str).unwrap_or(""));
        if adj_rev.is_empty() || panel_reviewers.contains(&adj_rev) || authors.contains(&adj_rev) {
            return false;
        }
        assess_assignment_state(snap, asg_id)
            .ok()
            .and_then(|st| st.get("ready").and_then(Value::as_bool))
            == Some(true)
    })
}

fn validate_v6_slate_first_questions(
    snap: &StoreSnapshot,
    meta: &Value,
    bar_ids: &[String],
    review_ids: &[String],
) -> CoreResult<()> {
    let bar_reviewers = collect_normalized_reviewers(snap, bar_ids);
    let slate_reviewers = collect_normalized_reviewers(snap, review_ids);
    if slate_reviewers.len() != 2 || slate_reviewers != bar_reviewers {
        return Err(CoreError::Validation(
            "problem_slate_first_question_unreviewed: v6 slate reviews must come from the same 2 bar reviewers"
                .into(),
        ));
    }
    let mut routine_refusals = 0usize;
    let mut refusing_obj_ids = BTreeSet::new();
    for rid in review_ids {
        let rv = snap.get_record("value_review", rid).ok_or_else(|| {
            CoreError::Validation(format!(
                "problem_slate_first_question_unreviewed: unknown slate value_review '{rid}'"
            ))
        })?;
        let fq = rv
            .get("first_question")
            .and_then(Value::as_object)
            .filter(|m| !m.is_empty())
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "problem_slate_first_question_unreviewed: slate value_review '{rid}' missing first_question payload"
                ))
            })?;
        let field_has_q = fq.get("field_has_question").and_then(Value::as_bool) == Some(true)
            || fq.get("status").and_then(Value::as_str) == Some("field_has_question")
            || fq.get("verdict").and_then(Value::as_str) == Some("field_has_question");
        if field_has_q {
            return Err(CoreError::Validation(format!(
                "problem_slate_field_has_question: slate value_review '{rid}' reports the field already has the first question"
            )));
        }
        let is_routine = fq.get("within_specialist_routine").and_then(Value::as_bool) == Some(true)
            || fq.get("status").and_then(Value::as_str) == Some("within_specialist_routine")
            || fq.get("verdict").and_then(Value::as_str) == Some("within_specialist_routine")
            || fq.get("refusal_reason").and_then(Value::as_str)
                == Some("within_specialist_routine");
        if is_routine {
            routine_refusals += 1;
            if let Some(objs) = rv.get("objections").and_then(Value::as_array) {
                for o in objs {
                    if let Some(oid) = o.get("id").and_then(Value::as_str) {
                        refusing_obj_ids.insert(oid.to_string());
                    }
                }
            }
        }
    }
    if routine_refusals >= 2 {
        return Err(CoreError::Validation(
            "problem_slate_field_has_question: both v6 slate reviews refused the first question as within_specialist_routine"
                .into(),
        ));
    }
    if routine_refusals == 1
        && !has_clearing_first_question_adjudication(snap, meta, &bar_reviewers, &refusing_obj_ids)
    {
        return Err(CoreError::Validation(
            "problem_slate_field_has_question: disagreed within_specialist_routine refusal requires a clearing independent review_adjudication"
                .into(),
        ));
    }
    Ok(())
}

fn verify_slate_review_bindings(
    store: &ResearchStore,
    snap: &StoreSnapshot,
    review_ids: &[String],
    bar_ids: &[String],
    cand_digest: &str,
    carry_digest: &str,
) -> CoreResult<()> {
    let expected_bars: BTreeSet<&str> = bar_ids.iter().map(String::as_str).collect();
    for rid in review_ids {
        let Some(vr) = snap.get_record("value_review", rid) else {
            continue;
        };
        if let Some(vr_obj) = vr.as_object()
            && vr_obj.get("bar_ids").is_some_and(|v| !v.is_null())
        {
            let vr_bars = parse_non_empty_string_array(vr_obj, "bar_ids", true)?;
            let vr_bar_set: BTreeSet<&str> = vr_bars.iter().map(String::as_str).collect();
            if vr_bar_set != expected_bars {
                return Err(CoreError::Validation(format!(
                    "problem_slate_bar_mismatch: slate value_review '{rid}' bar_ids do not match slate bar_review_ids"
                )));
            }
        }
        if let Some(asg_id) = vr.get("assignment_id").and_then(Value::as_str)
            && let Some(asg) = snap.get_record("review_assignment", asg_id)
            && asg.get("packet").is_some_and(|v| !v.is_null())
        {
            let pkt = load_assignment_packet(store, asg_id)?;
            if let Some(pkt_cand) = pkt.get("candidate_set_digest").and_then(Value::as_str)
                && pkt_cand != cand_digest
            {
                return Err(CoreError::Validation(format!(
                    "problem_slate_stale: slate value_review '{rid}' packet candidate_set_digest does not match current candidate set"
                )));
            }
            if let Some(pkt_carry) = pkt
                .pointer("/problem_objection_carry/import_set_digest")
                .and_then(Value::as_str)
                && pkt_carry != carry_digest
            {
                return Err(CoreError::Validation(format!(
                    "problem_slate_stale: slate value_review '{rid}' packet import_set_digest does not match current carried objections"
                )));
            }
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
    let selected = parse_non_empty_string_array(obj, "selected", true)?;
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
    let bar_ids = parse_non_empty_string_array(obj, "bar_review_ids", false)?;
    let review_ids = parse_non_empty_string_array(obj, "review_ids", false)?;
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
    let meta = require_problem_meta(&snap)?;
    let is_v6 = is_problem_review_v6(meta);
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
    let min_slate_reviews = if is_v6 { 2 } else { usize::from(has_carried) };
    let slate_err_code = if is_v6 {
        "problem_slate_first_question_unreviewed"
    } else {
        "problem_slate_review_pending"
    };
    verify_independent_review_ids(
        &snap,
        &review_ids,
        "slate",
        min_slate_reviews,
        2,
        slate_err_code,
    )?;

    let mut candidate_ids: Vec<String> = expected_keys.into_iter().collect();
    candidate_ids.sort();
    let cand_digest = compute_candidate_set_digest(&current)?;
    let carry_digest = compute_carry_set_digest(&carried)?;
    verify_slate_review_bindings(
        &store,
        &snap,
        &review_ids,
        &bar_ids,
        &cand_digest,
        &carry_digest,
    )?;
    if is_v6 {
        validate_v6_slate_first_questions(&snap, meta, &bar_ids, &review_ids)?;
    }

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
                "scope": o.get("scope").cloned().unwrap_or(Value::Null),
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

fn resolve_forming_evidence_for_value(
    snap: &StoreSnapshot,
    artifacts: &ArtifactStore,
    obj: &Map<String, Value>,
) -> CoreResult<Value> {
    let all_calls = snap.list_kind("forming_call");
    let selected: Vec<&Value> = if obj.get("forming_call_ids").is_some_and(|v| !v.is_null()) {
        let ids = parse_non_empty_string_array(obj, "forming_call_ids", true)?;
        ids.iter()
            .map(|fid| {
                all_calls
                    .get(fid)
                    .ok_or_else(|| CoreError::Validation(format!("unknown forming_call '{fid}'")))
            })
            .collect::<CoreResult<Vec<&Value>>>()?
    } else {
        all_calls.values().collect()
    };
    collect_and_verify_forming_evidence(snap, artifacts, &selected)
}

fn validate_problem_value_payload(
    snap: &StoreSnapshot,
    artifacts: &ArtifactStore,
    payload: &Value,
) -> CoreResult<(String, Value)> {
    let obj = require_obj(payload, "problem value payload")?;
    let id = require_str(obj, "id")?.to_string();
    let statement_id = require_str(obj, "statement_id")?.to_string();
    let accounts = require_obj(
        obj.get("accounts")
            .ok_or_else(|| CoreError::Validation("problem value requires 'accounts'".into()))?,
        "accounts",
    )?;
    if let Some(meta) = snap.get_record("problem_meta", "workspace")
        && is_problem_review_v6(meta)
    {
        for field in V6_VALUE_FIELDS {
            if !has_non_empty_field(obj, field) {
                return Err(CoreError::Validation(format!(
                    "problem_v6_field_missing: problem value requires non-empty '{field}' under {PROBLEM_REVIEW_PROTOCOL_V6}"
                )));
            }
        }
    }
    let stmt = find_current_statement(snap).ok_or_else(|| {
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
    let forming_evidence = resolve_forming_evidence_for_value(snap, artifacts, obj)?;
    Ok((id, forming_evidence))
}

pub fn preview_problem_value(workspace: &Path, payload: &Value) -> CoreResult<Value> {
    let store = ResearchStore::open(workspace, false)?;
    let snap = store.load_snapshot()?;
    let artifacts = store.build_artifact_store();
    let (_id, forming_evidence) = validate_problem_value_payload(&snap, &artifacts, payload)?;
    Ok(json!({
        "valid": true,
        "evidence_count": forming_evidence["evidence_count"],
        "total_bytes": forming_evidence["total_bytes"],
        "forming_evidence": forming_evidence,
    }))
}

pub fn record_problem_value(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let store = ResearchStore::open(workspace, false)?;
    let snap = store.load_snapshot()?;
    let artifacts = store.build_artifact_store();
    let (id, forming_evidence) = validate_problem_value_payload(&snap, &artifacts, &payload)?;

    let mut rec = payload.as_object().cloned().unwrap_or_default();
    rec.insert("accounts_version".into(), json!(2));
    if forming_evidence
        .get("evidence_count")
        .and_then(Value::as_u64)
        .is_some_and(|count| count > 0)
    {
        rec.insert("forming_evidence".into(), forming_evidence);
    }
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

fn find_latest_openness(snap: &StoreSnapshot) -> Option<&Value> {
    snap.events
        .iter()
        .flat_map(|e| e.changes.iter())
        .filter(|c| c.kind == "problem_openness")
        .map(|c| &c.value)
        .next_back()
        .or_else(|| {
            snap.records
                .get("problem_openness")
                .and_then(|m| m.values().last())
                .map(|r| &r.value)
        })
}

fn evaluate_problem_reviews(snap: &StoreSnapshot) -> Vec<Value> {
    let mut obligations = Vec::new();
    let is_v6 = snap
        .get_record("problem_meta", "workspace")
        .is_some_and(is_problem_review_v6);
    if is_v6
        && find_latest_openness(snap)
            .and_then(|rec| rec.get("first_question_withdrawn"))
            .and_then(Value::as_bool)
            == Some(true)
    {
        obligations.push(json!({"code": "problem_first_question_withdrawn"}));
    }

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

    let target_candidate_id = find_current_statement(snap).and_then(|s| {
        s.get("candidate_id")
            .and_then(Value::as_str)
            .map(str::to_string)
    });
    let mut all_objections: BTreeMap<String, (String, Option<String>)> = BTreeMap::new();
    for (rid, rv) in &vrs {
        if let Some(objs) = rv.get("objections").and_then(Value::as_array) {
            for o in objs {
                if !is_objection_applicable_to_candidate(o, target_candidate_id.as_deref()) {
                    continue;
                }
                if let Some(oid) = o.get("id").and_then(Value::as_str) {
                    let origin = o
                        .get("origin_review_id")
                        .and_then(Value::as_str)
                        .unwrap_or(rid.as_str())
                        .to_string();
                    let dedup_key = if let Some(mk) = o
                        .get("member_key")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        format!("member:{mk}")
                    } else {
                        format!("rev:{origin}:{oid}")
                    };
                    all_objections
                        .entry(dedup_key)
                        .or_insert_with(|| (oid.to_string(), Some(origin)));
                }
            }
        }
        if rv.get("stage").and_then(Value::as_str) == Some("result")
            && let Some(grades) = rv.get("grades")
            && let Ok(shortfalls) = assess_rubric_grades(grades)
        {
            for item in shortfalls {
                let oid = format!("rubric:{rid}:{item}");
                all_objections
                    .entry(format!("rev:{rid}:{oid}"))
                    .or_insert_with(|| (oid, Some(rid.clone())));
            }
        }
    }
    for carry in snap.list_kind("problem_objection_carry").values() {
        if let Some(entries) = carry
            .get("entries")
            .and_then(Value::as_array)
            .filter(|arr| !arr.is_empty())
        {
            for entry in entries {
                if !is_objection_applicable_to_candidate(entry, target_candidate_id.as_deref()) {
                    continue;
                }
                if let Some(oid) = entry.get("id").and_then(Value::as_str) {
                    let origin = entry
                        .get("review_id")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let dedup_key = if let Some(mk) = entry
                        .get("member_key")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        format!("member:{mk}")
                    } else {
                        format!("rev:{}:{oid}", origin.as_deref().unwrap_or(""))
                    };
                    all_objections
                        .entry(dedup_key)
                        .or_insert_with(|| (oid.to_string(), origin));
                }
            }
        } else if let Some(ids) = carry.get("imported_ids").and_then(Value::as_array) {
            for oid in ids.iter().filter_map(Value::as_str) {
                all_objections
                    .entry(format!("import:{oid}"))
                    .or_insert_with(|| (oid.to_string(), None));
            }
        }
    }

    let adjs = snap.list_kind("review_adjudication");
    for (oid, origin_review_id) in all_objections.into_values() {
        let is_rubric = oid.starts_with("rubric:");
        let cleared_by_adj = adjs.values().any(|a| {
            if a.get("objection_id").and_then(Value::as_str) != Some(oid.as_str()) {
                return false;
            }
            if let Some(adj_origin) = a.get("origin_review_id").and_then(Value::as_str)
                && origin_review_id.as_deref() != Some(adj_origin)
            {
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
            let mut item = json!({
                "code": if is_rubric { "problem_rubric_shortfall" } else { "problem_objection_unresolved" },
                "objection_id": oid,
            });
            if let (Some(orig), Some(map)) = (origin_review_id, item.as_object_mut()) {
                map.insert("origin_review_id".into(), Value::String(orig));
            }
            obligations.push(item);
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
    let expected_export_digest = obj.get("export_digest").and_then(Value::as_str);
    let readiness = assess_problem_post_readiness(workspace)?;
    if readiness.get("ready").and_then(Value::as_bool) != Some(true) {
        return Err(CoreError::Validation(format!(
            "problem_not_ready_to_post: {}",
            readiness["obligations"]
        )));
    }
    let store = ResearchStore::open(workspace, false)?;
    let snap = store.load_snapshot()?;
    let stmt = find_current_statement(&snap)
        .ok_or_else(|| CoreError::Validation("problem_statement_missing".into()))?;
    let stmt_digest = compute_statement_digest(&stmt)?;
    let (export_digest, _manifest) = verify_problem_export_dir(
        workspace,
        &export_dir,
        Some(&stmt_digest),
        expected_export_digest,
        true,
    )?;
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
    store.mutate(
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
    let stmt_digest = require_str(obj, "statement_digest")?.to_string();
    validate_sha256_hex(&stmt_digest)?;
    let _reason = require_str(obj, "reason")?;
    if !obj.contains_key("evidence") {
        return Err(CoreError::Validation("missing 'evidence'".into()));
    }
    let expected_ed = obj
        .get("export_digest")
        .and_then(Value::as_str)
        .map(str::to_string);
    if let Some(ed) = expected_ed.as_deref() {
        validate_sha256_hex(ed)?;
    }
    let mut rec = obj.clone();
    if let Some(raw_dir) = obj
        .get("export_directory")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let (verified_digest, _manifest) = verify_problem_export_dir(
            workspace,
            Path::new(raw_dir),
            Some(&stmt_digest),
            expected_ed.as_deref(),
            true,
        )?;
        if expected_ed.is_none() {
            rec.insert("export_digest".into(), Value::String(verified_digest));
        }
    }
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

pub(crate) fn summarize_problem_post(post: &Value) -> Value {
    json!({
        "id": post.get("id").cloned().unwrap_or(Value::Null),
        "problem_id": post.get("problem_id").cloned().unwrap_or(Value::Null),
        "gate": post.get("gate").cloned().unwrap_or(Value::Null),
        "statement_digest": post.get("statement_digest").cloned().unwrap_or(Value::Null),
        "export_digest": post.get("export_digest").cloned().unwrap_or(Value::Null),
    })
}

fn find_post_for_statement<'a>(snap: &'a StoreSnapshot, stmt_digest: &str) -> Option<&'a Value> {
    let matching: Vec<&Value> = snap
        .events
        .iter()
        .flat_map(|e| e.changes.iter())
        .filter(|c| {
            c.kind == "problem_post"
                && c.value.get("statement_digest").and_then(Value::as_str) == Some(stmt_digest)
        })
        .map(|c| &c.value)
        .collect();
    if let Some(passed) = matching
        .iter()
        .rev()
        .copied()
        .find(|p| p.get("gate").and_then(Value::as_str) == Some("passed"))
    {
        return Some(passed);
    }
    if let Some(latest) = matching.last().copied() {
        return Some(latest);
    }
    snap.records
        .get("problem_post")?
        .values()
        .map(|r| &r.value)
        .find(|p| p.get("statement_digest").and_then(Value::as_str) == Some(stmt_digest))
}

pub(crate) fn find_authoritative_problem_post(snap: &StoreSnapshot) -> Option<&Value> {
    if let Some(stmt) = find_current_statement(snap) {
        let stmt_digest = compute_statement_digest(&stmt).ok()?;
        return find_post_for_statement(snap, &stmt_digest);
    }
    snap.events
        .iter()
        .flat_map(|e| e.changes.iter())
        .filter(|c| c.kind == "problem_post")
        .map(|c| &c.value)
        .next_back()
        .or_else(|| {
            snap.records
                .get("problem_post")
                .and_then(|m| m.values().last())
                .map(|r| &r.value)
        })
}

pub(crate) fn compute_problem_post_readiness_from_snapshot(snap: &StoreSnapshot) -> Value {
    let (mut min_obs, has_slate, has_stmt, attempt_ok, open_ok) =
        evaluate_minimum_obligations(snap);
    let rev_obs = evaluate_problem_reviews(snap);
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

    let stmt_digest = find_current_statement(snap).and_then(|s| compute_statement_digest(&s).ok());
    let authoritative_post = stmt_digest
        .as_deref()
        .and_then(|sd| find_post_for_statement(snap, sd));
    let already_posted = authoritative_post.is_some();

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

    let post_summary = authoritative_post.map(summarize_problem_post);
    let terminal = already_posted.then_some("problem_already_posted");
    let chains = project_review_chains(snap, authoritative_post);

    json!({
        "ready": min_obs.is_empty(),
        "milestone": milestone,
        "already_posted": already_posted,
        "post": post_summary,
        "terminal": terminal,
        "chains": chains,
        "obligations": min_obs,
        "revision": snap.revision,
    })
}

pub fn assess_problem_post_readiness(workspace: &Path) -> CoreResult<Value> {
    let store = ResearchStore::open(workspace, false)?;
    let snap = store.load_snapshot()?;
    let _ = require_problem_meta(&snap)?;
    Ok(compute_problem_post_readiness_from_snapshot(&snap))
}

#[must_use]
pub fn resolve_export_citation_bindings(snap: &StoreSnapshot, work_ids: &[String]) -> Vec<Value> {
    let works = snap.list_kind("work");
    let correspondences = snap.list_kind("publication_correspondence");
    let mut seen = BTreeSet::new();
    let mut bindings = Vec::new();

    for raw_wid in work_ids {
        let wid = raw_wid.trim();
        if wid.is_empty() || !seen.insert(wid.to_string()) {
            continue;
        }
        let work = works.get(wid);
        let version_id = work
            .and_then(|w| {
                w.get("version_id")
                    .or_else(|| w.get("id"))
                    .and_then(Value::as_str)
            })
            .unwrap_or(wid)
            .to_string();
        let source_id = work
            .and_then(|w| w.get("source_id").and_then(Value::as_str))
            .map(str::to_string);
        let mut title = work
            .and_then(|w| w.get("title").and_then(Value::as_str))
            .map(str::to_string);
        let mut authors = work
            .and_then(|w| w.get("authors"))
            .cloned()
            .unwrap_or_else(|| json!([]));
        let mut doi = work
            .and_then(|w| w.get("doi").and_then(Value::as_str))
            .map(str::to_string);

        let matching_corr = correspondences.iter().find(|(_, corr)| {
            corr.get("work_id").and_then(Value::as_str) == Some(wid)
                || corr.get("version_id").and_then(Value::as_str) == Some(version_id.as_str())
                || corr.get("from_work_id").and_then(Value::as_str) == Some(wid)
                || corr.get("source_work_id").and_then(Value::as_str) == Some(wid)
                || source_id
                    .as_deref()
                    .is_some_and(|sid| corr.get("source_id").and_then(Value::as_str) == Some(sid))
        });

        let (upgraded, correspondence_id) = if let Some((cid, corr)) = matching_corr {
            if let Some(new_doi) = corr
                .get("journal_doi")
                .or_else(|| corr.get("published_doi"))
                .or_else(|| corr.get("doi"))
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
            {
                doi = Some(new_doi.to_string());
            }
            if let Some(new_title) = corr
                .get("journal_title")
                .or_else(|| corr.get("published_title"))
                .or_else(|| corr.get("title"))
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
            {
                title = Some(new_title.to_string());
            }
            if let Some(new_authors) = corr
                .get("published_authors")
                .or_else(|| corr.get("authors"))
                .and_then(Value::as_array)
                .filter(|a| !a.is_empty())
            {
                authors = Value::Array(new_authors.clone());
            }
            (true, Some(cid.clone()))
        } else {
            (false, None)
        };

        bindings.push(json!({
            "identifier": wid,
            "version_id": version_id,
            "title": title,
            "authors": authors,
            "doi": doi,
            "upgraded": upgraded,
            "correspondence_id": correspondence_id,
        }));
    }
    bindings
}

fn collect_referenced_work_ids_from_doc(doc: &Value, out: &mut BTreeSet<String>) {
    if let Some(arr) = doc.get("cited_work_ids").and_then(Value::as_array) {
        for item in arr.iter().filter_map(Value::as_str) {
            if !item.trim().is_empty() {
                out.insert(item.trim().to_string());
            }
        }
    }
    if let Some(arr) = doc.get("citations").and_then(Value::as_array) {
        for item in arr {
            if let Some(id) = item
                .as_str()
                .or_else(|| item.get("work_id").and_then(Value::as_str))
                .or_else(|| item.get("version_id").and_then(Value::as_str))
                && !id.trim().is_empty()
            {
                out.insert(id.trim().to_string());
            }
        }
    }
}

fn collect_export_work_ids(
    snap: &StoreSnapshot,
    stmt: &Value,
    value_rec: Option<&Value>,
) -> Vec<String> {
    let mut ids = BTreeSet::new();
    collect_referenced_work_ids_from_doc(stmt, &mut ids);
    let stmt_id = stmt.get("id").and_then(Value::as_str).unwrap_or("");
    if let Some(val) = value_rec {
        collect_referenced_work_ids_from_doc(val, &mut ids);
        for sec in ["motivation", "current_state", "changes_if_resolved"] {
            if let Some(paragraphs) = val.get(sec).and_then(Value::as_array) {
                for p in paragraphs {
                    if let Some(evs) = p.get("evidence").and_then(Value::as_array) {
                        for e in evs {
                            if e.get("kind").and_then(Value::as_str) == Some("reading")
                                && let Some(vid) = e.get("version_id").and_then(Value::as_str)
                            {
                                ids.insert(vid.to_string());
                            }
                        }
                    }
                }
            }
        }
    }
    for att in snap.list_kind("problem_attempt").values() {
        if att.get("statement_id").and_then(Value::as_str) == Some(stmt_id)
            && let Some(readings) = att
                .get("literature")
                .and_then(|l| l.get("readings"))
                .and_then(Value::as_array)
        {
            for r in readings {
                if let Some(vid) = r.get("version_id").and_then(Value::as_str) {
                    ids.insert(vid.to_string());
                }
            }
        }
    }
    ids.into_iter().collect()
}

fn normalize_lexical_path(path: &Path) -> PathBuf {
    let mut norm = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                norm.pop();
            }
            other => norm.push(other.as_os_str()),
        }
    }
    norm
}

fn resolve_export_destination(
    workspace: &Path,
    destination: Option<&Path>,
    export_digest: &str,
) -> CoreResult<(PathBuf, PathBuf)> {
    let exports_root =
        normalize_lexical_path(&workspace.join("final").join("problem").join("exports"));
    let dest = match destination {
        Some(raw) => {
            let joined = if raw.is_absolute() {
                raw.to_path_buf()
            } else {
                workspace.join(raw)
            };
            let norm = normalize_lexical_path(&joined);
            if !norm.starts_with(&exports_root) || norm == exports_root {
                return Err(CoreError::Usage(format!(
                    "problem export destination must reside under {}",
                    exports_root.display()
                )));
            }
            norm
        }
        None => {
            let short = export_digest.get(..16).unwrap_or(export_digest);
            let mut candidate = exports_root.join(short);
            let mut suffix = 2u32;
            while candidate.exists() {
                candidate = exports_root.join(format!("{short}-{suffix}"));
                suffix = suffix.saturating_add(1);
            }
            candidate
        }
    };
    Ok((exports_root, dest))
}

pub fn verify_problem_export_dir(
    workspace: &Path,
    export_dir: &Path,
    expected_stmt_digest: Option<&str>,
    expected_export_digest: Option<&str>,
    require_under_exports: bool,
) -> CoreResult<(String, Value)> {
    let candidate = if export_dir.is_absolute() {
        export_dir.to_path_buf()
    } else {
        workspace.join(export_dir)
    };
    let meta = fs::symlink_metadata(&candidate).map_err(|e| CoreError::format_io(&candidate, e))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(CoreError::Validation(format!(
            "problem_export_invalid: '{}' must be a regular directory",
            export_dir.display()
        )));
    }
    let canon_dir =
        fs::canonicalize(&candidate).map_err(|e| CoreError::format_io(&candidate, e))?;
    if require_under_exports {
        let exports_root = workspace.join("final").join("problem").join("exports");
        let canon_root = fs::canonicalize(&exports_root).map_err(|_| {
            CoreError::Validation(format!(
                "problem_export_outside_root: export directory '{}' must reside under {}",
                export_dir.display(),
                exports_root.display()
            ))
        })?;
        if !canon_dir.starts_with(&canon_root) || canon_dir == canon_root {
            return Err(CoreError::Validation(format!(
                "problem_export_outside_root: export directory '{}' must reside strictly under {}",
                export_dir.display(),
                exports_root.display()
            )));
        }
    }

    let manifest_path = canon_dir.join("manifest.json");
    let manifest_hashes = compute_file_hashes(&manifest_path)?;
    let manifest_bytes = read_regular_file(&manifest_path)?;
    if compute_sha256_hex(&manifest_bytes) != manifest_hashes.sha256_hex {
        return Err(CoreError::Validation(
            "problem_export_file_corrupt: manifest.json changed during verification".into(),
        ));
    }
    let export_digest = manifest_hashes.sha256_hex;
    if let Some(exp_ed) = expected_export_digest {
        validate_sha256_hex(exp_ed)?;
        if export_digest != exp_ed {
            return Err(CoreError::Validation(format!(
                "problem_export_digest_mismatch: expected export_digest '{exp_ed}', found '{export_digest}'"
            )));
        }
    }

    let manifest: Value = serde_json::from_slice(&manifest_bytes)
        .map_err(|e| CoreError::Json(format!("invalid export manifest.json: {e}")))?;
    let mobj = require_obj(&manifest, "export manifest")?;
    let manifest_stmt_digest = require_str(mobj, "statement_digest")?;
    validate_sha256_hex(manifest_stmt_digest)?;
    if let Some(exp_sd) = expected_stmt_digest
        && manifest_stmt_digest != exp_sd
    {
        return Err(CoreError::Validation(format!(
            "problem_export_statement_mismatch: manifest statement_digest '{manifest_stmt_digest}' differs from expected '{exp_sd}'"
        )));
    }
    let files_obj = require_obj(
        mobj.get("files")
            .ok_or_else(|| CoreError::Validation("export manifest missing 'files'".into()))?,
        "export manifest.files",
    )?;

    let mut actual_files = BTreeSet::new();
    for entry_res in fs::read_dir(&canon_dir).map_err(|e| CoreError::format_io(&canon_dir, e))? {
        let entry = entry_res.map_err(|e| CoreError::format_io(&canon_dir, e))?;
        let ftype = entry
            .file_type()
            .map_err(|e| CoreError::format_io(&entry.path(), e))?;
        if ftype.is_symlink() || !ftype.is_file() {
            return Err(CoreError::Validation(format!(
                "problem_export_files_mismatch: refusing non-regular entry '{}'",
                entry.path().display()
            )));
        }
        let name = entry
            .file_name()
            .to_str()
            .map(str::to_string)
            .ok_or_else(|| {
                CoreError::Validation("problem_export_files_mismatch: non-UTF-8 file name".into())
            })?;
        if name != "manifest.json" {
            actual_files.insert(name);
        }
    }
    let expected_files: BTreeSet<String> = files_obj.keys().cloned().collect();
    if actual_files != expected_files {
        return Err(CoreError::Validation(format!(
            "problem_export_files_mismatch: directory files {actual_files:?} differ from manifest.files {expected_files:?}"
        )));
    }
    for (fname, expected_val) in files_obj {
        let mut comps = Path::new(fname).components();
        let single_normal =
            matches!(comps.next(), Some(Component::Normal(_))) && comps.next().is_none();
        if !single_normal || fname == "manifest.json" {
            return Err(CoreError::Validation(format!(
                "problem_export_files_mismatch: invalid manifest file entry '{fname}'"
            )));
        }
        let expected_hash = expected_val.as_str().ok_or_else(|| {
            CoreError::Validation(format!(
                "export manifest.files['{fname}'] must be a SHA-256 hex string"
            ))
        })?;
        validate_sha256_hex(expected_hash)?;
        let hashes = compute_file_hashes(&canon_dir.join(fname))?;
        if hashes.sha256_hex != expected_hash {
            return Err(CoreError::Validation(format!(
                "problem_export_file_corrupt: '{fname}' expected SHA-256 '{expected_hash}', found '{}'",
                hashes.sha256_hex
            )));
        }
    }
    Ok((export_digest, manifest))
}

pub fn export_problem_bundle_with_kind(
    workspace: &Path,
    destination: Option<&Path>,
    export_kind: &str,
) -> CoreResult<Value> {
    if !EXPORT_KINDS.contains(&export_kind) {
        return Err(CoreError::Validation(format!(
            "invalid export_kind '{export_kind}' (expected one of: {})",
            EXPORT_KINDS.join(", ")
        )));
    }
    let store = ResearchStore::open(workspace, false)?;
    let snap = store.load_snapshot()?;
    let stmt = find_current_statement(&snap)
        .ok_or_else(|| CoreError::Validation("problem_statement_missing".into()))?;
    let readiness = compute_problem_post_readiness_from_snapshot(&snap);
    let value_rec = snap.list_kind("problem_value").into_values().last();
    let stmt_digest = compute_statement_digest(&stmt)?;

    let stmt_bytes = encode_canonical_json(&stmt)?.into_bytes();
    let read_bytes = encode_canonical_json(&readiness)?.into_bytes();
    let val_bytes = encode_canonical_json(value_rec.as_ref().unwrap_or(&Value::Null))?.into_bytes();
    let mut files_map = Map::new();
    files_map.insert(
        "statement.json".into(),
        json!(compute_sha256_hex(&stmt_bytes)),
    );
    files_map.insert(
        "readiness.json".into(),
        json!(compute_sha256_hex(&read_bytes)),
    );
    files_map.insert("value.json".into(), json!(compute_sha256_hex(&val_bytes)));

    let work_ids = collect_export_work_ids(&snap, &stmt, value_rec.as_ref());
    let citations_bytes = if work_ids.is_empty() {
        None
    } else {
        let bindings = resolve_export_citation_bindings(&snap, &work_ids);
        let bytes = encode_canonical_json(&Value::Array(bindings))?.into_bytes();
        files_map.insert("citations.json".into(), json!(compute_sha256_hex(&bytes)));
        Some(bytes)
    };

    let forming_digests: Vec<String> = value_rec
        .as_ref()
        .and_then(|v| v.pointer("/forming_evidence/digests"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    let mut manifest_obj = Map::new();
    manifest_obj.insert("schema_version".into(), json!(1));
    manifest_obj.insert("export_kind".into(), Value::String(export_kind.to_string()));
    manifest_obj.insert("revision".into(), json!(snap.revision));
    manifest_obj.insert("statement_digest".into(), Value::String(stmt_digest));
    if !forming_digests.is_empty() {
        manifest_obj.insert(
            "forming_evidence".into(),
            json!({ "digests": forming_digests }),
        );
    }
    manifest_obj.insert("files".into(), Value::Object(files_map));
    let manifest = Value::Object(manifest_obj);
    let manifest_bytes = encode_canonical_json(&manifest)?.into_bytes();
    let export_digest = compute_sha256_hex(&manifest_bytes);

    let (exports_root, dest) = resolve_export_destination(workspace, destination, &export_digest)?;
    fs::create_dir_all(&dest).map_err(|e| CoreError::format_io(&dest, e))?;
    let canon_root =
        fs::canonicalize(&exports_root).map_err(|e| CoreError::format_io(&exports_root, e))?;
    let canon_dest = fs::canonicalize(&dest).map_err(|e| CoreError::format_io(&dest, e))?;
    if !canon_dest.starts_with(&canon_root) || canon_dest == canon_root {
        return Err(CoreError::Usage(format!(
            "problem export destination must reside under {}",
            exports_root.display()
        )));
    }

    write_atomic_bytes(&dest.join("statement.json"), &stmt_bytes, false)?;
    write_atomic_bytes(&dest.join("readiness.json"), &read_bytes, false)?;
    write_atomic_bytes(&dest.join("value.json"), &val_bytes, false)?;
    if let Some(cit_bytes) = citations_bytes {
        write_atomic_bytes(&dest.join("citations.json"), &cit_bytes, false)?;
    }
    write_atomic_bytes(&dest.join("manifest.json"), &manifest_bytes, false)?;

    Ok(json!({
        "destination": dest.display().to_string(),
        "export_digest": export_digest,
        "export_kind": export_kind,
        "revision": snap.revision,
        "manifest": manifest,
    }))
}

pub fn export_problem_bundle(workspace: &Path, destination: Option<&Path>) -> CoreResult<Value> {
    export_problem_bundle_with_kind(workspace, destination, "problem")
}

fn match_exact_utf8_title_span(
    text: &str,
    title: &str,
    obj: &Map<String, Value>,
) -> CoreResult<(usize, usize)> {
    let start_opt = obj
        .get("title_byte_start")
        .or_else(|| obj.get("title_span").and_then(|s| s.get("byte_start")))
        .filter(|v| !v.is_null());
    let end_opt = obj
        .get("title_byte_end")
        .or_else(|| obj.get("title_span").and_then(|s| s.get("byte_end")))
        .filter(|v| !v.is_null());
    if start_opt.is_some() || end_opt.is_some() {
        let start_u64 = start_opt.and_then(Value::as_u64).ok_or_else(|| {
            CoreError::Validation(
                "citation_metadata_invalid: title_byte_start must be a non-negative integer".into(),
            )
        })?;
        let end_u64 = end_opt.and_then(Value::as_u64).ok_or_else(|| {
            CoreError::Validation(
                "citation_metadata_invalid: title_byte_end must be a non-negative integer".into(),
            )
        })?;
        let start = usize::try_from(start_u64).map_err(|_| {
            CoreError::Validation("citation_metadata_invalid: title_byte_start out of range".into())
        })?;
        let end = usize::try_from(end_u64).map_err(|_| {
            CoreError::Validation("citation_metadata_invalid: title_byte_end out of range".into())
        })?;
        if text.get(start..end) != Some(title) {
            return Err(CoreError::Validation(
                "citation_metadata_title_mismatch: title does not match exact UTF-8 byte slice"
                    .into(),
            ));
        }
        return Ok((start, end));
    }
    let start = text.find(title).ok_or_else(|| {
        CoreError::Validation(
            "citation_metadata_title_mismatch: title not found as exact UTF-8 byte slice in source artifact"
                .into(),
        )
    })?;
    Ok((start, start.saturating_add(title.len())))
}

pub fn record_problem_citation_metadata(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_obj(&payload, "problem citation metadata payload")?;
    let work_id = require_str(obj, "work_id")?.to_string();
    let id = obj
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&work_id)
        .to_string();
    let title = obj
        .get("title")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            CoreError::Validation(
                "citation_metadata_invalid: missing or empty string field 'title'".into(),
            )
        })?
        .to_string();
    let authors = parse_non_empty_string_array(obj, "authors", true)?;
    if authors.is_empty() {
        return Err(CoreError::Validation(
            "citation_metadata_invalid: authors must be a non-empty string array".into(),
        ));
    }

    let store = ResearchStore::open(workspace, false)?;
    let snap = store.load_snapshot()?;
    let artifacts = store.build_artifact_store();
    let art_val = if let Some(av) = obj.get("artifact").filter(|v| !v.is_null()) {
        av.clone()
    } else if let Some(source_id) = obj.get("source_id").and_then(Value::as_str) {
        let src = snap
            .get_record("source", source_id)
            .ok_or_else(|| CoreError::Validation(format!("unknown source record '{source_id}'")))?;
        src.get("artifact")
            .or_else(|| src.get("body_artifact"))
            .cloned()
            .ok_or_else(|| {
                CoreError::Validation(format!("source '{source_id}' has no captured artifact"))
            })?
    } else {
        return Err(CoreError::Validation(
            "citation_metadata_invalid: provide 'artifact' or 'source_id'".into(),
        ));
    };
    let aref: ArtifactRef = serde_json::from_value(art_val).map_err(|e| {
        CoreError::Validation(format!(
            "citation_metadata_invalid: invalid artifact reference: {e}"
        ))
    })?;
    let raw_bytes = artifacts.read_verified(&aref)?;
    let text = std::str::from_utf8(&raw_bytes).map_err(|_| {
        CoreError::Validation(
            "citation_metadata_invalid: source artifact is not valid UTF-8".into(),
        )
    })?;
    let (byte_start, byte_end) = match_exact_utf8_title_span(text, &title, obj)?;

    let mut rec = json!({
        "id": id,
        "work_id": work_id,
        "title": title,
        "authors": authors,
        "artifact": aref,
        "title_byte_start": byte_start,
        "title_byte_end": byte_end,
        "verification_status": "verified_by_record",
    });
    if let Some(map) = rec.as_object_mut() {
        if let Some(url) = obj
            .get("url")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            map.insert("url".into(), Value::String(url.to_string()));
        }
        if let Some(source_id) = obj
            .get("source_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            map.insert("source_id".into(), Value::String(source_id.to_string()));
        }
    }

    store.mutate(
        "problem.citation_metadata",
        payload,
        expected_revision,
        request_id,
        |tx| {
            put_immutable_record(tx, "problem_citation_metadata", &id, rec.clone())?;
            Ok(rec)
        },
    )
}

fn is_stored_citation_metadata_valid(meta: &Value, artifacts: &ArtifactStore) -> bool {
    let Some(obj) = meta.as_object() else {
        return false;
    };
    let Some(title) = obj
        .get("title")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    else {
        return false;
    };
    let Ok(authors) = parse_non_empty_string_array(obj, "authors", true) else {
        return false;
    };
    if authors.is_empty() {
        return false;
    }
    let Some(art_val) = obj.get("artifact") else {
        return false;
    };
    let Ok(aref) = serde_json::from_value::<ArtifactRef>(art_val.clone()) else {
        return false;
    };
    let Ok(bytes) = artifacts.read_verified(&aref) else {
        return false;
    };
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return false;
    };
    match_exact_utf8_title_span(text, title, obj).is_ok()
}

pub fn check_problem_citations(workspace: &Path, citations: &[Value]) -> CoreResult<Value> {
    let store = ResearchStore::open(workspace, false)?;
    let snap = store.load_snapshot()?;
    let artifacts = store.build_artifact_store();
    let works = snap.list_kind("work");
    let metadata_records = snap.list_kind("problem_citation_metadata");
    let mut results = Vec::with_capacity(citations.len());

    for cit in citations {
        let work_id = cit
            .as_str()
            .or_else(|| cit.get("work_id").and_then(Value::as_str))
            .or_else(|| cit.get("version_id").and_then(Value::as_str))
            .or_else(|| cit.get("id").and_then(Value::as_str))
            .unwrap_or("")
            .trim();
        let work = works.get(work_id);
        let url = cit
            .get("url")
            .and_then(Value::as_str)
            .or_else(|| work.and_then(|w| w.get("url").and_then(Value::as_str)))
            .or_else(|| work_id.strip_prefix("url:"))
            .or_else(|| work_id.starts_with("https://").then_some(work_id))
            .unwrap_or("")
            .trim();
        let has_persistent_id = work_id.starts_with("doi:")
            || work_id.starts_with("arxiv:")
            || cit
                .get("doi")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
            || cit
                .get("arxiv_id")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
            || work
                .and_then(|w| w.get("doi").and_then(Value::as_str))
                .is_some_and(|s| !s.trim().is_empty())
            || work
                .and_then(|w| w.get("arxiv_id").and_then(Value::as_str))
                .is_some_and(|s| !s.trim().is_empty());
        let is_https_only =
            !has_persistent_id && (work_id.starts_with("url:") || url.starts_with("https://"));

        if is_https_only {
            let matched = metadata_records.values().find(|meta| {
                let id_match = !work_id.is_empty()
                    && meta.get("work_id").and_then(Value::as_str) == Some(work_id);
                let url_match =
                    !url.is_empty() && meta.get("url").and_then(Value::as_str) == Some(url);
                let title_match = cit
                    .get("title")
                    .and_then(Value::as_str)
                    .is_none_or(|t| meta.get("title").and_then(Value::as_str) == Some(t));
                let authors_match = cit
                    .get("authors")
                    .and_then(Value::as_array)
                    .filter(|a| !a.is_empty())
                    .is_none_or(|a| meta.get("authors").and_then(Value::as_array) == Some(a));
                (id_match || url_match)
                    && title_match
                    && authors_match
                    && is_stored_citation_metadata_valid(meta, &artifacts)
            });
            if let Some(meta) = matched {
                results.push(json!({
                    "work_id": work_id,
                    "url": if url.is_empty() { Value::Null } else { json!(url) },
                    "status": "verified_by_record",
                    "metadata_id": meta.get("id").cloned().unwrap_or(Value::Null),
                    "title": meta.get("title").cloned().unwrap_or(Value::Null),
                    "authors": meta.get("authors").cloned().unwrap_or_else(|| json!([])),
                }));
            } else {
                results.push(json!({
                    "work_id": work_id,
                    "url": if url.is_empty() { Value::Null } else { json!(url) },
                    "status": "unverified",
                    "reason": "missing_or_invalid_citation_metadata",
                }));
            }
        } else if has_persistent_id {
            results.push(json!({
                "work_id": work_id,
                "status": "identifier_present",
            }));
        } else {
            results.push(json!({
                "work_id": work_id,
                "status": "unverified",
                "reason": "missing_persistent_identifier",
            }));
        }
    }

    let all_verified = results.iter().all(|r| r["status"] != "unverified");
    Ok(json!({
        "revision": snap.revision,
        "checked_count": results.len(),
        "all_verified": all_verified,
        "citations": results,
    }))
}
