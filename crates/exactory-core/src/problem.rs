use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use chrono::Utc;
use regex::Regex;
use serde_json::{Map, Value, json};
use unicode_normalization::UnicodeNormalization;
use url::Url;

use crate::acquisition::extract_normalized_doi;
use crate::check::normalize_title_for_match;
use crate::error::{CoreError, CoreResult};
use crate::fs_atomic::{
    compute_file_hashes, compute_sha256_hex, ensure_private_dir, read_regular_file_capped,
    write_atomic_bytes,
};
use crate::math_search::{
    ExpectedReductionPremise, STANDING_LOCAL_UNATTESTED_REVIEW,
    resolve_native_attempt_resolution_outcome_in_snapshot,
};
use crate::openness::{
    BETA_VENUE_DEFERRED_TAG, BETA_VENUE_RECHECK_OBLIGATION, assess_openness,
    is_latest_openness_beta_venue_deferred,
};
pub use crate::problem_v7::{
    AuditOutcome, AuxiliaryClaim, ClaimLinkInput, ClaimRef, ClaimStrengthClass, ClassicalContrast,
    CommunitySize, CommunitySizeBand, FalsificationAudit, FalsificationProbe, OriginMode,
    PROBLEM_CHECKS_V7, PROBLEM_REVIEW_PROTOCOL_V7, PerformerIndependence, ProbeKind,
    PublicationMode, RUBRIC_CONTRACTS_V7, ScarcityGround, ScarcityGroundKind, StagedClaimLink,
    VerificationStanding, WeakestSufficientForm, compute_audit_outcome, stage_claim_links,
    verify_claim_links_against_github_links,
};
use crate::problem_v7::{
    inspect_v7_auxiliary_standing, parse_stored_v7_auxiliary_claims,
    validate_auxiliary_claims_in_verifier_dir, validate_classical_contrast,
    validate_community_size, validate_optional_origin_mode, validate_scarcity_ground_with_known,
};
pub use crate::problem_v8::{
    ADMISSION_PROJECTION_SCHEMA_V1, POST_FACT_EFFECTS, PROBLEM_CHECKS_V8,
    PROBLEM_CLAIM_CORRECTION_PROTOCOL_V1, PROBLEM_LINEAGE_PROTOCOL_V1, PROBLEM_REVIEW_PROTOCOL_V8,
    RUBRIC_CONTRACTS_V8, TERMINAL_OUTCOME_CLOSED_NO_OPEN_PROBLEM, TERMINATION_REASONS,
    build_problem_admission_projection, has_problem_review_v7_contracts, is_problem_review_v8,
    is_supported_problem_review_protocol, preview_problem_claim_correction,
    preview_problem_lineage, project_problem_admission, record_problem_claim_correction,
    record_problem_lineage,
};
use crate::problem_v8::{
    AdmissionProjectionInput, CorrectionStandingStatus, ObjectionKind, OriginStanding,
    UnresolvedObjectionItem, ValidatedV8ValueFields, build_admission_projection_value,
    collect_target_lineage_ids, compute_correction_standing, compute_lineage_digest,
    compute_v8_slate_subject_digests, compute_v8_subject_digests_from_snapshot,
    derive_openness_standing, find_active_closed_report, find_active_lineage,
    find_active_lineage_from_maps, find_latest_event_record,
    is_problem_review_v6_or_later_protocol, resolve_active_lineage_current_standing,
    resolve_objection_lineage_id, validate_correction_confirmation_ref,
    validate_optional_lineage_ref, validate_v8_formulation_value_grade,
    validate_v8_independent_alternatives_array, validate_v8_opportunity_abundance_assessment,
    validate_v8_value_fields,
};
use crate::review::{
    IndependenceStanding, ModelLineage, PROBLEM_REVIEW_PROTOCOL, PROBLEM_REVIEW_PROTOCOL_V6,
    PanelIndependence, assess_assignment_state, assess_assignment_state_tx, assess_route_state,
    classify_stored_route_probe, collect_panel_independence_for_reviews, compute_carry_set_digest,
    format_authoring_provenance_value, is_capacity_probe, is_objection_applicable_to_candidate,
    is_objection_applicable_to_target, is_problem_review_v7, merge_authoring_provenance_lineages,
    normalize_actor_id, project_review_chains, put_immutable_record, resolve_model_lineage,
    validate_authoring_provenance, validate_evidence_entries, validate_v7_naturalness_grade,
};
use crate::sources::{
    SCHOLARLY_SOURCES, format_persistent_abs_url, is_valid_iacr_bare_id, strip_version_suffix,
};
use crate::store::{
    ArtifactRef, ArtifactStore, ResearchStore, StoreEvent, StoreSnapshot, StoreTx,
    compute_canonical_digest, encode_canonical_json, validate_sha256_hex,
};
use crate::validation::{
    DEFAULT_JSON_MAX_DEPTH, count_utf16_units, is_format_char, is_valid_persistent_bare_id,
    normalize_citation_locator, parse_persistent_source_abs_url, parse_prefixed_scholarly_work_id,
    parse_strict_json, split_math_statement, validate_pinned_github_url,
    validate_plain_text_bounds,
};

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
pub const CANDIDATE_SOURCE_KINDS: &[&str] =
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
const ADMISSIBLE_EVIDENCE_SCHEMAS_HINT: &str = "reading: {\"kind\": \"reading\", \"reading_id\"|\"id\": \"...\", optional \"version_id\": \"...\"}; computation: {\"kind\": \"computation\", \"computation_id\"|\"run_id\"|\"id\"|\"digest\": \"...\" or \"artifact\": {\"sha256\", \"path\", \"size\", \"media_type\"}}; result: {\"kind\": \"result\", \"result_id\"|\"acceptance_id\"|\"id\"|\"digest\": \"...\" or \"artifact\": {\"sha256\", \"path\", \"size\", \"media_type\"}}; record: {\"kind\": \"record\", \"record_kind\": \"reading\"|\"computation\"|\"result\", \"id\": \"...\", optional \"digest\": \"<sha256>\"}";
const READING_ID_FIELDS: &[&str] = &["reading_id", "id"];
const COMPUTATION_ID_FIELDS: &[&str] = &["computation_id", "run_id", "id", "digest"];
const RESULT_ID_FIELDS: &[&str] = &["result_id", "acceptance_id", "id", "digest"];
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
const REQUIRED_EXPORT_FILES: &[&str] = &["statement.json", "readiness.json", "value.json"];
const PUBLIC_CLAIM_LINKS_FILE_NAME: &str = "public-claim-links.json";
const MAX_EXPORT_JSON_BYTES: u64 = 4 * 1024 * 1024;
const MAX_AUTO_EXPORT_ATTEMPTS: u32 = 1024;
const SOURCE_ARTIFACT_FIELDS: &[&str] =
    &["text", "response", "original", "artifact", "body_artifact"];
const LOCAL_UNATTESTED_REVIEW_REFUSED_ERR_MSG: &str = "local_unattested_review_refused: standalone local_unattested_review attempts cannot be recorded in a problem workspace";
const NATIVE_ATTEMPT_SUMMARY_FIELDS: &[&str] = &[
    "isolation_assurance_tier",
    "independence_standing",
    "axiom_check_status",
];

enum RecordSource<'a> {
    Snapshot(&'a StoreSnapshot),
    Tx(&'a StoreTx),
}

impl<'a> RecordSource<'a> {
    fn get_record(&self, kind: &str, key: &str) -> Option<&'a Value> {
        match self {
            Self::Snapshot(snap) => snap.get_record(kind, key),
            Self::Tx(tx) => tx.get_record(kind, key),
        }
    }

    fn get_record_digest(&self, kind: &str, key: &str) -> CoreResult<Option<String>> {
        match self {
            Self::Snapshot(snap) => Ok(snap
                .records
                .get(kind)
                .and_then(|m| m.get(key))
                .map(|r| r.digest.clone())),
            Self::Tx(tx) => tx
                .get_record(kind, key)
                .map(compute_canonical_digest)
                .transpose(),
        }
    }

    fn list_kind(&self, kind: &str) -> BTreeMap<String, Value> {
        match self {
            Self::Snapshot(snap) => snap.list_kind(kind),
            Self::Tx(tx) => tx.list_kind(kind),
        }
    }

    fn assess_assignment_state(&self, assignment_id: &str) -> CoreResult<Value> {
        match self {
            Self::Snapshot(snap) => assess_assignment_state(snap, assignment_id),
            Self::Tx(tx) => assess_assignment_state_tx(tx, assignment_id),
        }
    }
}

fn parse_optional_non_empty_str<'a>(
    obj: &'a Map<String, Value>,
    field: &str,
    trim_output: bool,
) -> CoreResult<Option<&'a str>> {
    match obj.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Err(CoreError::Validation(format!(
                    "field '{field}' must be a non-empty string when provided"
                )))
            } else if trim_output {
                Ok(Some(trimmed))
            } else {
                Ok(Some(s.as_str()))
            }
        }
        Some(_) => Err(CoreError::Validation(format!(
            "field '{field}' must be a non-empty string when provided"
        ))),
    }
}

fn resolve_source_artifact(src: &Value) -> Option<&Value> {
    SOURCE_ARTIFACT_FIELDS
        .iter()
        .find_map(|field| src.get(*field).filter(|v| !v.is_null()))
}

fn extract_review_protocol(meta: &Value) -> Option<&str> {
    meta.get("review_protocol").and_then(Value::as_str)
}

fn is_meta_problem_review_v7(meta: &Value) -> bool {
    is_problem_review_v7(extract_review_protocol(meta))
}

pub(crate) fn is_meta_problem_review_v8(meta: &Value) -> bool {
    is_problem_review_v8(extract_review_protocol(meta))
}

fn has_meta_v7_contracts(meta: &Value) -> bool {
    has_problem_review_v7_contracts(extract_review_protocol(meta))
}

pub(crate) fn is_problem_review_v6_or_later(meta: &Value) -> bool {
    is_problem_review_v6_or_later_protocol(extract_review_protocol(meta))
}

fn strip_native_attempt_summary_fields(record: &mut Map<String, Value>) {
    for field in NATIVE_ATTEMPT_SUMMARY_FIELDS {
        record.remove(*field);
    }
}

fn has_local_unattested_standing(record: &Map<String, Value>) -> bool {
    record
        .get("standing")
        .and_then(Value::as_str)
        .map(str::trim)
        == Some(STANDING_LOCAL_UNATTESTED_REVIEW)
}

fn collect_stage_review_ids(reviews: &[(&str, &Value)]) -> Vec<String> {
    reviews.iter().map(|(id, _)| (*id).to_string()).collect()
}

fn has_any_non_empty_str_field(obj: &Map<String, Value>, fields: &[&str]) -> bool {
    fields.iter().any(|field| {
        obj.get(*field)
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
    })
}

fn validate_optional_evidence_artifact(
    obj: &Map<String, Value>,
    kind: &str,
    idx: usize,
) -> CoreResult<bool> {
    let Some(art_val) = obj.get("artifact").filter(|v| !v.is_null()) else {
        return Ok(false);
    };
    let aref: ArtifactRef = serde_json::from_value(art_val.clone()).map_err(|e| {
        CoreError::Validation(format!(
            "evidence.shape: evidence[{idx}] with kind '{kind}' has invalid artifact: {e}"
        ))
    })?;
    validate_sha256_hex(&aref.sha256)?;
    Ok(true)
}

fn validate_admissible_evidence_entry(
    obj: &Map<String, Value>,
    kind: &str,
    idx: usize,
) -> CoreResult<()> {
    let required_any = match kind {
        "reading" => READING_ID_FIELDS,
        "computation" => COMPUTATION_ID_FIELDS,
        "result" => RESULT_ID_FIELDS,
        _ => {
            return Err(CoreError::Validation(format!(
                "evidence.shape: unsupported admissible evidence kind '{kind}' at index {idx}"
            )));
        }
    };
    let has_valid_artifact = if matches!(kind, "computation" | "result") {
        validate_optional_evidence_artifact(obj, kind, idx)?
    } else {
        false
    };
    if !has_any_non_empty_str_field(obj, required_any) && !has_valid_artifact {
        let shape_hint = match kind {
            "reading" => {
                ", optional version_id (for example {\"kind\": \"reading\", \"version_id\": \"...\", \"reading_id\": \"...\"})"
            }
            "computation" | "result" => {
                ", or a valid 4-field 'artifact' object {\"sha256\", \"path\", \"size\", \"media_type\"}"
            }
            _ => "",
        };
        return Err(CoreError::Validation(format!(
            "evidence.shape: evidence[{idx}] with kind '{kind}' requires one of: {}{shape_hint}",
            required_any.join(", ")
        )));
    }
    if let Some(version_val) = obj.get("version_id").filter(|v| !v.is_null())
        && version_val.as_str().is_none_or(|s| s.trim().is_empty())
    {
        return Err(CoreError::Validation(format!(
            "evidence.shape: evidence[{idx}].version_id must be a non-empty string when provided"
        )));
    }
    if let Some(digest_val) = obj.get("digest").filter(|v| !v.is_null()) {
        let digest = digest_val.as_str().ok_or_else(|| {
            CoreError::Validation(format!(
                "evidence.shape: evidence[{idx}].digest must be a SHA-256 hex string"
            ))
        })?;
        validate_sha256_hex(digest)?;
    }
    Ok(())
}

pub(crate) fn validate_problem_evidence_entries(entries: &[Value]) -> CoreResult<()> {
    for (idx, item) in entries.iter().enumerate() {
        let obj = require_obj(item, &format!("evidence[{idx}]"))?;
        if let Some(kind) = obj.get("kind").and_then(Value::as_str)
            && ADMISSIBLE_EVIDENCE_KINDS.contains(&kind)
        {
            validate_admissible_evidence_entry(obj, kind, idx)?;
            continue;
        }
        validate_evidence_entries(std::slice::from_ref(item)).map_err(|err| {
            CoreError::Validation(format!(
                "{err} (problem evidence also accepts 'reading', 'computation', or 'result' entries; item index {idx})"
            ))
        })?;
    }
    Ok(())
}

fn explain_inadmissible_evidence_entry(entry: &Value, idx: usize) -> Option<String> {
    let Some(obj) = entry.as_object() else {
        return Some("entry must be a JSON object".into());
    };
    match obj.get("kind").and_then(Value::as_str) {
        Some(kind) if ADMISSIBLE_EVIDENCE_KINDS.contains(&kind) => {
            validate_admissible_evidence_entry(obj, kind, idx)
                .err()
                .map(|e| e.to_string())
        }
        Some("record") => {
            let record_kind = obj.get("record_kind").and_then(Value::as_str).unwrap_or("");
            if !ADMISSIBLE_EVIDENCE_KINDS.contains(&record_kind) {
                return Some(format!(
                    "kind 'record' requires record_kind in [{}] (got '{record_kind}')",
                    ADMISSIBLE_EVIDENCE_KINDS.join(", ")
                ));
            }
            validate_evidence_entries(std::slice::from_ref(entry))
                .err()
                .map(|e| e.to_string())
        }
        Some(other) => Some(format!(
            "kind '{other}' is not admissible (expected one of: {ADMISSIBLE_EVIDENCE_SCHEMAS_HINT})"
        )),
        None => Some(format!(
            "missing string field 'kind' (expected one of: {ADMISSIBLE_EVIDENCE_SCHEMAS_HINT})"
        )),
    }
}

fn is_admissible_evidence_entry(entry: &Value) -> bool {
    explain_inadmissible_evidence_entry(entry, 0).is_none()
}

fn extract_local_artifact_record_ref(entry: &Value) -> Option<(&str, &str)> {
    let obj = entry.as_object()?;
    if obj.get("kind").and_then(Value::as_str) != Some("record")
        || obj.get("record_kind").and_then(Value::as_str) != Some("local_artifact")
    {
        return None;
    }
    let id = obj
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let digest = obj
        .get("digest")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    Some((id, digest))
}

fn resolve_relation_kind<'a>(obj: &'a Map<String, Value>, path: &str) -> CoreResult<&'a str> {
    let has_relation = obj.get("relation").is_some_and(|v| !v.is_null());
    let has_kind = obj.get("kind").is_some_and(|v| !v.is_null());
    let rel_path = format!("{path}.relation");
    let kind_path = format!("{path}.kind");
    match (has_relation, has_kind) {
        (true, true) => {
            let rel = require_enum_at(obj, "relation", RELATION_KINDS, &rel_path)?;
            let kind = require_enum_at(obj, "kind", RELATION_KINDS, &kind_path)?;
            if rel != kind {
                return Err(CoreError::Validation(format!(
                    "conflicting {path} fields: relation '{rel}' differs from kind '{kind}'"
                )));
            }
            Ok(rel)
        }
        (true, false) => require_enum_at(obj, "relation", RELATION_KINDS, &rel_path),
        (false, true) => require_enum_at(obj, "kind", RELATION_KINDS, &kind_path),
        (false, false) => Err(CoreError::Validation(format!(
            "missing or empty string field '{rel_path}' (or legacy '{kind_path}')"
        ))),
    }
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

fn parse_unique_non_empty_string_array(
    raw_val: &Value,
    field: &str,
    err_prefix: Option<&str>,
) -> CoreResult<Vec<String>> {
    let build_err = |msg: String| match err_prefix {
        Some(prefix) => CoreError::Validation(format!("{prefix}: {msg}")),
        None => CoreError::Validation(msg),
    };
    let arr = raw_val
        .as_array()
        .ok_or_else(|| build_err(format!("field '{field}' must be an array")))?;
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let s = item
            .as_str()
            .ok_or_else(|| build_err(format!("field '{field}[{idx}]' must be a string")))?
            .trim();
        if s.is_empty() {
            return Err(build_err(format!(
                "field '{field}[{idx}]' must not be blank"
            )));
        }
        if !seen.insert(s.to_string()) {
            return Err(build_err(format!(
                "field '{field}' contains duplicate entry '{s}'"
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
    if let Ok(mut aref) = serde_json::from_value::<ArtifactRef>(Value::Object(obj.clone())) {
        validate_sha256_hex(&aref.sha256)?;
        aref.media_type = aref.media_type.trim().to_string();
        return Ok(aref);
    }
    let sha256 = obj
        .get("sha256")
        .or_else(|| obj.get("digest"))
        .or_else(|| obj.get("id"))
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "evidence.shape: {label} missing sha256/digest/id (expected a 4-field artifact reference {{sha256, path, size, media_type}}, {{\"kind\": \"source\", \"link\": ...}}, or {{\"kind\": \"record\", \"record_kind\", \"id\", \"digest\"}})"
            ))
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

fn collect_forming_slots(fc: &Value) -> CoreResult<Vec<(&'static str, &Map<String, Value>)>> {
    let mut items = Vec::new();
    if let Some(q_val) = fc.get("question").filter(|v| !v.is_null()) {
        let q_obj = q_val.as_object().ok_or_else(|| {
            CoreError::Validation(
                "evidence.shape: forming call 'question' must be an object".into(),
            )
        })?;
        if let Some(places_val) = q_obj.get("places").filter(|v| !v.is_null()) {
            let places = places_val.as_array().ok_or_else(|| {
                CoreError::Validation("evidence.shape: question.places must be an array".into())
            })?;
            for (idx, entry) in places.iter().enumerate() {
                match entry {
                    Value::Object(map) => items.push(("question.places", map)),
                    // Preserve non-empty place label strings (e.g. math area names used in fixtures).
                    Value::String(text) if !text.trim().is_empty() => {}
                    _ => {
                        return Err(CoreError::Validation(format!(
                            "evidence.shape: question.places[{idx}] must be an object or non-empty string"
                        )));
                    }
                }
            }
        }
    }
    if let Some(inputs_val) = fc.get("inputs").filter(|v| !v.is_null()) {
        let inputs = inputs_val.as_array().ok_or_else(|| {
            CoreError::Validation("evidence.shape: inputs must be an array".into())
        })?;
        for (idx, entry) in inputs.iter().enumerate() {
            let map = entry.as_object().ok_or_else(|| {
                CoreError::Validation(format!(
                    "evidence.shape: inputs[{idx}] must be a descriptor object"
                ))
            })?;
            items.push(("inputs", map));
        }
    }
    if let Some(forms_val) = fc.get("forms").filter(|v| !v.is_null()) {
        let forms = forms_val.as_array().ok_or_else(|| {
            CoreError::Validation("evidence.shape: forms must be an array".into())
        })?;
        for (fidx, form) in forms.iter().enumerate() {
            let fobj = form.as_object().ok_or_else(|| {
                CoreError::Validation(format!("evidence.shape: forms[{fidx}] must be an object"))
            })?;
            if let Some(grounds_val) = fobj.get("grounds").filter(|v| !v.is_null()) {
                let grounds = grounds_val.as_array().ok_or_else(|| {
                    CoreError::Validation(format!(
                        "evidence.shape: forms[{fidx}].grounds must be an array"
                    ))
                })?;
                for (gidx, entry) in grounds.iter().enumerate() {
                    let map = entry.as_object().ok_or_else(|| {
                        CoreError::Validation(format!(
                            "evidence.shape: forms[{fidx}].grounds[{gidx}] must be a descriptor object"
                        ))
                    })?;
                    items.push(("forms.grounds", map));
                }
            }
        }
    }
    Ok(items)
}

fn collect_and_verify_forming_evidence_in_source(
    src_store: &RecordSource<'_>,
    artifacts: &ArtifactStore,
    forming_calls: &[&Value],
) -> CoreResult<Value> {
    let mut entries = Vec::new();
    let mut digests = BTreeSet::new();
    let mut seen_entries = BTreeSet::new();
    let mut total_bytes = 0u64;

    for fc in forming_calls {
        let fc_id = fc.get("id").and_then(Value::as_str).unwrap_or("");
        for (idx, (slot, desc)) in collect_forming_slots(fc)?.into_iter().enumerate() {
            let label = format!("forming_call '{fc_id}' {slot}[{idx}]");
            let (entry_kind, digest, size_bytes, entry_key) = if let Some(kind_val) =
                desc.get("kind").filter(|v| !v.is_null())
            {
                let kind = kind_val.as_str().ok_or_else(|| {
                    CoreError::Validation(format!("evidence.shape: {label} kind must be a string"))
                })?;
                match kind {
                    "source" => {
                        let link =
                            desc.get("link").and_then(Value::as_object).ok_or_else(|| {
                                CoreError::Validation(format!(
                                    "evidence.shape: {label} source descriptor missing link object"
                                ))
                            })?;
                        let _ = require_str(link, "version_id")?;
                        let source_id = require_str(link, "source_id")?;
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
                        let source_rec =
                                src_store.get_record("source", source_id).ok_or_else(|| {
                                    CoreError::Validation(format!(
                                        "forming_evidence_missing: {label} references unknown source '{source_id}'"
                                    ))
                                })?;
                        let matches_source = SOURCE_ARTIFACT_FIELDS
                            .iter()
                            .filter_map(|field| source_rec.get(*field).filter(|v| !v.is_null()))
                            .any(|val| {
                                val.get("path").and_then(Value::as_str) == Some(aref.path.as_str())
                                    && val.get("sha256").and_then(Value::as_str)
                                        == Some(aref.sha256.as_str())
                            });
                        if !matches_source {
                            return Err(CoreError::Validation(format!(
                                "forming_evidence_source_mismatch: {label} artifact does not match source '{source_id}'"
                            )));
                        }
                        let key = compute_canonical_digest(&json!({
                            "path": aref.path,
                            "sha256": aref.sha256,
                            "size": aref.size,
                            "media_type": aref.media_type,
                        }))?;
                        ("source", aref.sha256, aref.size, key)
                    }
                    "record" => {
                        let record_kind = require_str(desc, "record_kind")?;
                        let rec_id = require_str(desc, "id")?;
                        let stored_digest = src_store
                                .get_record_digest(record_kind, rec_id)?
                                .ok_or_else(|| {
                                    CoreError::Validation(format!(
                                        "forming_evidence_missing: {label} references unknown record '{record_kind}/{rec_id}'"
                                    ))
                                })?;
                        if let Some(digest_val) = desc.get("digest").filter(|v| !v.is_null()) {
                            let expected_digest = digest_val.as_str().ok_or_else(|| {
                                    CoreError::Validation(format!(
                                        "evidence.shape: {label} record digest must be a SHA-256 hex string"
                                    ))
                                })?;
                            validate_sha256_hex(expected_digest)?;
                            if stored_digest != expected_digest {
                                return Err(CoreError::Validation(format!(
                                    "forming_evidence_digest_mismatch: {label} digest mismatch for '{record_kind}/{rec_id}'"
                                )));
                            }
                        }
                        let key = compute_canonical_digest(&json!({
                            "kind": "record",
                            "record_kind": record_kind,
                            "id": rec_id,
                            "digest": stored_digest,
                        }))?;
                        ("record", stored_digest, 0, key)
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
                let key = compute_canonical_digest(&json!({
                    "path": aref.path,
                    "sha256": aref.sha256,
                    "size": aref.size,
                    "media_type": aref.media_type,
                }))?;
                ("artifact", aref.sha256, aref.size, key)
            };

            let desc_val = Value::Object(desc.clone());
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

pub fn collect_and_verify_forming_evidence(
    snap: &StoreSnapshot,
    artifacts: &ArtifactStore,
    forming_calls: &[&Value],
) -> CoreResult<Value> {
    collect_and_verify_forming_evidence_in_source(
        &RecordSource::Snapshot(snap),
        artifacts,
        forming_calls,
    )
}

fn require_obj<'a>(value: &'a Value, label: &str) -> CoreResult<&'a Map<String, Value>> {
    value
        .as_object()
        .ok_or_else(|| CoreError::Validation(format!("{label} must be a JSON object")))
}

fn require_str_at<'a>(obj: &'a Map<String, Value>, field: &str, path: &str) -> CoreResult<&'a str> {
    obj.get(field)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CoreError::Validation(format!("missing or empty string field '{path}'")))
}

fn require_enum_at<'a>(
    obj: &'a Map<String, Value>,
    field: &str,
    allowed: &[&str],
    path: &str,
) -> CoreResult<&'a str> {
    let val = require_str_at(obj, field, path)?;
    if allowed.contains(&val) {
        Ok(val)
    } else {
        Err(CoreError::Validation(format!(
            "invalid {path} '{val}' (expected one of: {})",
            allowed.join(", ")
        )))
    }
}

fn require_str<'a>(obj: &'a Map<String, Value>, field: &str) -> CoreResult<&'a str> {
    require_str_at(obj, field, field)
}

fn require_enum<'a>(
    obj: &'a Map<String, Value>,
    field: &str,
    allowed: &[&str],
) -> CoreResult<&'a str> {
    require_enum_at(obj, field, allowed, field)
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
    let mut payload = Map::new();
    payload.insert("statement".into(), Value::String(stmt.to_string()));
    if let Some(details) = obj
        .get("statement_details")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        payload.insert(
            "statement_details".into(),
            Value::String(details.to_string()),
        );
    }
    payload.insert(
        "resolution_criteria".into(),
        Value::String(crit.to_string()),
    );
    compute_canonical_digest(&Value::Object(payload))
}

fn find_current_candidates_in_source(src: &RecordSource<'_>) -> BTreeMap<String, Value> {
    let all = src.list_kind("problem_candidate");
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

pub fn find_current_candidates(snapshot: &StoreSnapshot) -> BTreeMap<String, Value> {
    find_current_candidates_in_source(&RecordSource::Snapshot(snapshot))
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

fn find_current_statement_in_source(src: &RecordSource<'_>) -> Option<Value> {
    let sel = src.get_record("problem_selection", "current")?;
    let sid = sel.get("statement_id").and_then(Value::as_str)?;
    src.get_record("problem_statement", sid).cloned()
}

pub(crate) fn find_current_statement_in_tx(tx: &StoreTx) -> Option<Value> {
    find_current_statement_in_source(&RecordSource::Tx(tx))
}

pub fn find_current_statement(snapshot: &StoreSnapshot) -> Option<Value> {
    find_current_statement_in_source(&RecordSource::Snapshot(snapshot))
}

pub fn has_problem_workspace(snapshot: &StoreSnapshot) -> bool {
    snapshot.get_record("problem_meta", "workspace").is_some()
}

fn require_problem_meta_in_source<'a>(src: &RecordSource<'a>) -> CoreResult<&'a Value> {
    src.get_record("problem_meta", "workspace").ok_or_else(|| {
        CoreError::Validation("problem_not_initialized: run `exactory problem init` first".into())
    })
}

fn require_problem_meta(snapshot: &StoreSnapshot) -> CoreResult<&Value> {
    require_problem_meta_in_source(&RecordSource::Snapshot(snapshot))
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
            if !is_supported_problem_review_protocol(proto) {
                return Err(CoreError::Validation(format!(
                    "invalid review_protocol '{proto}' (expected {PROBLEM_REVIEW_PROTOCOL}, {PROBLEM_REVIEW_PROTOCOL_V6}, {PROBLEM_REVIEW_PROTOCOL_V7}, or {PROBLEM_REVIEW_PROTOCOL_V8})"
                )));
            }
            proto.to_string()
        }
        None => PROBLEM_REVIEW_PROTOCOL_V8.to_string(),
    };

    let now = Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let meta = json!({
        "slug": slug,
        "area": area,
        "field": field,
        "authors": authors,
        "version": 1,
        "orchestration": "problem_creation",
        "review_protocol": review_protocol,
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
    let artifacts = store.build_artifact_store();
    store.mutate(
        "problem.forming",
        payload.clone(),
        expected_revision,
        request_id,
        |tx| {
            if tx.get_record("problem_meta", "workspace").is_none() {
                return Err(CoreError::Validation("problem_not_initialized".into()));
            }
            let _ = collect_and_verify_forming_evidence_in_source(
                &RecordSource::Tx(tx),
                &artifacts,
                &[&payload],
            )?;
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
    let form_id = require_str(obj, "form_id")?.to_string();
    let target = require_obj(
        obj.get("target")
            .ok_or_else(|| CoreError::Validation("form outcome missing 'target'".into()))?,
        "target",
    )?;
    let target_kind = require_enum(
        target,
        "kind",
        &["form", "expected_relation", "planned_check"],
    )?
    .to_string();
    let target_id = require_str(target, "id")?.to_string();
    let _ = require_str(obj, "reason")?;

    let mut rec = obj.clone();
    let mut required_candidate_id: Option<String> = None;
    let mut required_local_artifacts: Vec<(String, String)> = Vec::new();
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
        let has_admissible = evidence.iter().any(is_admissible_evidence_entry);
        let local_artifact_refs: Vec<(String, String)> = evidence
            .iter()
            .filter_map(extract_local_artifact_record_ref)
            .map(|(art_id, digest)| (art_id.to_string(), digest.to_string()))
            .collect();
        if matches!(standing, "refuted" | "supported") && evidence.is_empty() {
            return Err(CoreError::Validation(format!(
                "standing '{standing}' requires at least one evidence item"
            )));
        }
        if standing == "proved" && !has_admissible {
            if local_artifact_refs.is_empty() {
                return Err(CoreError::Validation(
                    "standing 'proved' requires at least one admissible evidence item (reading, computation, or result) or a local_artifact record reference with non-empty 'id' and 'digest'".into(),
                ));
            }
            required_local_artifacts = local_artifact_refs;
            rec.insert("proof_basis".into(), Value::String("local_artifact".into()));
        }
        if matches!(standing, "implied_by_known_results" | "found_in_literature") && !has_admissible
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
            required_candidate_id = Some(require_str(obj, "candidate_id")?.to_string());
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
            let declared_form_ids: BTreeSet<String> = tx
                .list_kind("forming_call")
                .values()
                .filter_map(|fc| fc.get("forms").and_then(Value::as_array))
                .flatten()
                .filter_map(|f| f.get("id").and_then(Value::as_str))
                .map(str::to_string)
                .collect();
            if !declared_form_ids.contains(&form_id) {
                return Err(CoreError::Validation(format!(
                    "strategy_reference_missing: form outcome '{id}' references unknown form_id '{form_id}' (record the parent forming_call first)"
                )));
            }
            if target_kind == "form" && !declared_form_ids.contains(&target_id) {
                return Err(CoreError::Validation(format!(
                    "strategy_reference_missing: form outcome '{id}' target.id references unknown form '{target_id}' (record the parent forming_call first)"
                )));
            }
            if let Some(ref cid) = required_candidate_id
                && tx.get_record("problem_candidate", cid).is_none()
            {
                return Err(CoreError::Validation(format!(
                    "disposition 'taken_up_as_candidate' references unknown candidate '{cid}'"
                )));
            }
            for (art_id, expected_digest) in &required_local_artifacts {
                validate_sha256_hex(expected_digest)?;
                let stored_digest = RecordSource::Tx(tx)
                    .get_record_digest("local_artifact", art_id)?
                    .ok_or_else(|| {
                        CoreError::Validation(format!(
                            "form_outcome_evidence_missing: form outcome '{id}' references unknown record 'local_artifact/{art_id}'"
                        ))
                    })?;
                if stored_digest != *expected_digest {
                    return Err(CoreError::Validation(format!(
                        "form_outcome_evidence_digest_mismatch: form outcome '{id}' digest mismatch for 'local_artifact/{art_id}'"
                    )));
                }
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
            "invalid or retired candidate source.kind '{src_kind}' (expected one of: {})",
            CANDIDATE_SOURCE_KINDS.join(", ")
        )));
    }
    if let Some(ev) = source.get("evidence").and_then(Value::as_array) {
        validate_problem_evidence_entries(ev)?;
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

    let refuted_predecessor_ids = match obj.get("refuted_predecessor_ids") {
        None | Some(Value::Null) => None,
        Some(raw_ids) => Some(parse_unique_non_empty_string_array(
            raw_ids,
            "refuted_predecessor_ids",
            None,
        )?),
    };
    let source_refuted_predecessor_ids = match source.get("refuted_predecessor_ids") {
        None | Some(Value::Null) => None,
        Some(raw_ids) => Some(parse_unique_non_empty_string_array(
            raw_ids,
            "source.refuted_predecessor_ids",
            None,
        )?),
    };
    let stored = if refuted_predecessor_ids.is_some() || source_refuted_predecessor_ids.is_some() {
        let mut rec = obj.clone();
        if let Some(ids) = refuted_predecessor_ids {
            rec.insert("refuted_predecessor_ids".into(), json!(ids));
        }
        if let Some(ids) = source_refuted_predecessor_ids
            && let Some(src_obj) = rec.get_mut("source").and_then(Value::as_object_mut)
        {
            src_obj.insert("refuted_predecessor_ids".into(), json!(ids));
        }
        Value::Object(rec)
    } else {
        payload.clone()
    };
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
            if is_problem_review_v6_or_later(meta) {
                let proto = extract_review_protocol(meta).unwrap_or(PROBLEM_REVIEW_PROTOCOL_V6);
                for field in V6_CANDIDATE_FIELDS {
                    if !has_non_empty_field(obj, field) {
                        return Err(CoreError::Validation(format!(
                            "problem_v6_field_missing: candidate requires non-empty '{field}' under {proto}"
                        )));
                    }
                }
            }
            if obj.get("lineage_id").is_some_and(|v| !v.is_null()) {
                let lid = obj
                    .get("lineage_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        CoreError::Validation(
                            "problem_v8_lineage_invalid: field 'lineage_id' must be a non-empty string"
                                .into(),
                        )
                    })?;
                if tx.get_record("problem_lineage", lid).is_none() {
                    return Err(CoreError::Validation(format!(
                        "problem_v8_lineage_missing: unknown problem_lineage '{lid}'"
                    )));
                }
            }
            if let Some(fc_id) = source
                .get("forming_call_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                && tx.get_record("forming_call", fc_id).is_none()
            {
                return Err(CoreError::Validation(format!(
                    "strategy_reference_missing: candidate '{id}' source.forming_call_id references unknown forming_call '{fc_id}'"
                )));
            }
            if let Some(ev) = source.get("evidence").and_then(Value::as_array) {
                for (idx, item) in ev.iter().enumerate() {
                    if item.get("kind").and_then(Value::as_str) == Some("record")
                        && item.get("record_kind").and_then(Value::as_str) == Some("forming_call")
                        && let Some(fc_id) = item.get("id").and_then(Value::as_str)
                        && tx.get_record("forming_call", fc_id).is_none()
                    {
                        return Err(CoreError::Validation(format!(
                            "strategy_reference_missing: candidate '{id}' source.evidence[{idx}] references unknown forming_call '{fc_id}'"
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
            put_immutable_record(tx, "problem_candidate", &id, stored.clone())?;
            Ok(stored)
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

fn verify_independent_review_ids_in_source(
    src: &RecordSource<'_>,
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
        let vr = src.get_record("value_review", rid).ok_or_else(|| {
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
        let st = src.assess_assignment_state(asg_id)?;
        if st.get("ready").and_then(Value::as_bool) != Some(true) {
            return Err(CoreError::Validation(format!(
                "{err_code}: assignment '{asg_id}' is not ready"
            )));
        }
        let asg = src.get_record("review_assignment", asg_id).ok_or_else(|| {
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

fn collect_normalized_reviewers(src: &RecordSource<'_>, review_ids: &[String]) -> BTreeSet<String> {
    let mut reviewers = BTreeSet::new();
    for rid in review_ids {
        if let Some(asg_id) = src
            .get_record("value_review", rid)
            .and_then(|vr| vr.get("assignment_id"))
            .and_then(Value::as_str)
            && let Some(rev) = src
                .get_record("review_assignment", asg_id)
                .and_then(|a| a.get("reviewer_id"))
                .and_then(Value::as_str)
        {
            reviewers.insert(normalize_actor_id(rev));
        }
    }
    reviewers
}

fn is_first_question_objection(obj: &Value, declared_oid: Option<&str>) -> bool {
    let Some(oid) = obj.get("id").and_then(Value::as_str).map(str::trim) else {
        return false;
    };
    if oid.is_empty() {
        return false;
    }
    if declared_oid == Some(oid) {
        return true;
    }
    let has_fq_tag = ["kind", "category", "topic", "check", "code"]
        .iter()
        .any(|field| {
            matches!(
                obj.get(*field).and_then(Value::as_str),
                Some("first_question" | "within_specialist_routine" | "field_has_question")
            )
        });
    has_fq_tag || oid.contains("first_question") || oid.contains("within_specialist_routine")
}

fn has_clearing_first_question_adjudication(
    src: &RecordSource<'_>,
    meta: &Value,
    panel_reviewers: &BTreeSet<String>,
    refusing_objections: &BTreeSet<(String, String)>,
) -> bool {
    if refusing_objections.is_empty() {
        return false;
    }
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
    src.list_kind("review_adjudication").values().any(|adj| {
        let disp = adj.get("disposition").and_then(Value::as_str).unwrap_or("");
        if disp != "not_upheld" && disp != "not_binding" {
            return false;
        }
        let Some(oid) = adj.get("objection_id").and_then(Value::as_str) else {
            return false;
        };
        let Some(origin_rid) = adj.get("origin_review_id").and_then(Value::as_str) else {
            return false;
        };
        if !refusing_objections.contains(&(origin_rid.to_string(), oid.to_string())) {
            return false;
        }
        let Some(asg_id) = adj.get("assignment_id").and_then(Value::as_str) else {
            return false;
        };
        let Some(asg) = src.get_record("review_assignment", asg_id) else {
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
        src.assess_assignment_state(asg_id)
            .ok()
            .and_then(|st| st.get("ready").and_then(Value::as_bool))
            == Some(true)
    })
}

type RoutineRefusalEntry = (usize, BTreeSet<(String, String)>);

enum FirstQuestionVerdict {
    FieldHasQuestion,
    WithinSpecialistRoutine,
    Clear,
    Unclear,
}

fn classify_first_question_entry(fq: &Map<String, Value>) -> FirstQuestionVerdict {
    let field_has_q = fq.get("field_has_question").and_then(Value::as_bool) == Some(true)
        || fq.get("status").and_then(Value::as_str) == Some("field_has_question")
        || fq.get("verdict").and_then(Value::as_str) == Some("field_has_question");
    if field_has_q {
        return FirstQuestionVerdict::FieldHasQuestion;
    }
    let is_routine = fq.get("within_specialist_routine").and_then(Value::as_bool) == Some(true)
        || fq.get("status").and_then(Value::as_str) == Some("within_specialist_routine")
        || fq.get("verdict").and_then(Value::as_str) == Some("within_specialist_routine")
        || fq.get("refusal_reason").and_then(Value::as_str) == Some("within_specialist_routine");
    if is_routine {
        return FirstQuestionVerdict::WithinSpecialistRoutine;
    }
    let explicitly_clear = fq.get("field_has_question").and_then(Value::as_bool) == Some(false)
        || matches!(
            fq.get("status").and_then(Value::as_str),
            Some("ok" | "clear" | "no_existing_question")
        )
        || matches!(
            fq.get("verdict").and_then(Value::as_str),
            Some("ok" | "clear" | "no_existing_question")
        );
    if explicitly_clear {
        FirstQuestionVerdict::Clear
    } else {
        FirstQuestionVerdict::Unclear
    }
}

fn collect_refusing_first_question_objections(
    rv: &Value,
    rid: &str,
    fq: &Map<String, Value>,
    candidate_id: Option<&str>,
    refusing_objs: &mut BTreeSet<(String, String)>,
) {
    let declared_oid = fq
        .get("objection_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(objs) = rv.get("objections").and_then(Value::as_array) {
        for o in objs {
            if let Some(cid) = candidate_id
                && !is_objection_applicable_to_candidate(o, Some(cid))
            {
                continue;
            }
            if is_first_question_objection(o, declared_oid)
                && let Some(oid) = o.get("id").and_then(Value::as_str)
            {
                refusing_objs.insert((rid.to_string(), oid.to_string()));
            }
        }
    }
}

fn validate_v6_slate_first_questions(
    src: &RecordSource<'_>,
    meta: &Value,
    bar_ids: &[String],
    review_ids: &[String],
) -> CoreResult<()> {
    let bar_reviewers = collect_normalized_reviewers(src, bar_ids);
    let slate_reviewers = collect_normalized_reviewers(src, review_ids);
    if slate_reviewers.len() != 2 || slate_reviewers != bar_reviewers {
        return Err(CoreError::Validation(
            "problem_slate_first_question_unreviewed: v6 slate reviews must come from the same 2 bar reviewers"
                .into(),
        ));
    }
    let mut routine_refusals = 0usize;
    let mut refusing_objs: BTreeSet<(String, String)> = BTreeSet::new();
    for rid in review_ids {
        let rv = src.get_record("value_review", rid).ok_or_else(|| {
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
        match classify_first_question_entry(fq) {
            FirstQuestionVerdict::FieldHasQuestion => {
                return Err(CoreError::Validation(format!(
                    "problem_slate_field_has_question: slate value_review '{rid}' reports the field already has the first question"
                )));
            }
            FirstQuestionVerdict::WithinSpecialistRoutine => {
                routine_refusals += 1;
                collect_refusing_first_question_objections(rv, rid, fq, None, &mut refusing_objs);
            }
            FirstQuestionVerdict::Clear => {}
            FirstQuestionVerdict::Unclear => {
                return Err(CoreError::Validation(format!(
                    "problem_slate_first_question_unreviewed: slate value_review '{rid}' first_question lacks explicit clearance"
                )));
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
        && !has_clearing_first_question_adjudication(src, meta, &bar_reviewers, &refusing_objs)
    {
        return Err(CoreError::Validation(
            "problem_slate_field_has_question: disagreed within_specialist_routine refusal requires a clearing independent review_adjudication"
                .into(),
        ));
    }
    Ok(())
}

fn validate_v7_slate_first_questions(
    src: &RecordSource<'_>,
    meta: &Value,
    bar_ids: &[String],
    review_ids: &[String],
    partition: &BTreeSet<String>,
    selected: &[String],
) -> CoreResult<()> {
    let bar_reviewers = collect_normalized_reviewers(src, bar_ids);
    let slate_reviewers = collect_normalized_reviewers(src, review_ids);
    if slate_reviewers.len() != 2 || slate_reviewers != bar_reviewers {
        return Err(CoreError::Validation(
            "problem_slate_first_question_unreviewed: v7 slate reviews must come from the same 2 bar reviewers"
                .into(),
        ));
    }
    let partition_keys: BTreeSet<&str> = partition.iter().map(String::as_str).collect();
    let selected_set: BTreeSet<&str> = selected.iter().map(String::as_str).collect();
    let mut routine_by_candidate: BTreeMap<String, RoutineRefusalEntry> = BTreeMap::new();
    for rid in review_ids {
        let rv = src.get_record("value_review", rid).ok_or_else(|| {
            CoreError::Validation(format!(
                "problem_slate_first_question_unreviewed: unknown slate value_review '{rid}'"
            ))
        })?;
        let fq_map = rv
            .get("value")
            .and_then(|v| v.get("first_question"))
            .and_then(Value::as_object)
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "problem_slate_first_question_partition_mismatch: slate value_review '{rid}' missing object 'value.first_question'"
                ))
            })?;
        let fq_keys: BTreeSet<&str> = fq_map.keys().map(String::as_str).collect();
        if fq_keys != partition_keys {
            let missing: Vec<&str> = partition_keys.difference(&fq_keys).copied().collect();
            let extra: Vec<&str> = fq_keys.difference(&partition_keys).copied().collect();
            return Err(CoreError::Validation(format!(
                "problem_slate_first_question_partition_mismatch: slate value_review '{rid}' value.first_question keys do not match slate partition (missing: {missing:?}, extra: {extra:?})"
            )));
        }
        for (cid, raw_entry) in fq_map {
            let entry = raw_entry
                .as_object()
                .filter(|m| !m.is_empty())
                .ok_or_else(|| {
                    CoreError::Validation(format!(
                        "problem_slate_first_question_unreviewed: slate value_review '{rid}' value.first_question['{cid}'] must be a non-empty object"
                    ))
                })?;
            let is_selected = selected_set.contains(cid.as_str());
            match classify_first_question_entry(entry) {
                FirstQuestionVerdict::FieldHasQuestion if is_selected => {
                    return Err(CoreError::Validation(format!(
                        "problem_slate_field_has_question: slate value_review '{rid}' reports the field already has the first question for candidate '{cid}'"
                    )));
                }
                FirstQuestionVerdict::WithinSpecialistRoutine if is_selected => {
                    let (count, refusing_objs) =
                        routine_by_candidate.entry(cid.clone()).or_default();
                    *count += 1;
                    collect_refusing_first_question_objections(
                        rv,
                        rid,
                        entry,
                        Some(cid.as_str()),
                        refusing_objs,
                    );
                }
                FirstQuestionVerdict::FieldHasQuestion
                | FirstQuestionVerdict::WithinSpecialistRoutine
                | FirstQuestionVerdict::Clear => {}
                FirstQuestionVerdict::Unclear => {
                    return Err(CoreError::Validation(format!(
                        "problem_slate_first_question_unreviewed: slate value_review '{rid}' value.first_question['{cid}'] lacks explicit clearance or refusal"
                    )));
                }
            }
        }
    }
    for (cid, (routine_refusals, refusing_objs)) in &routine_by_candidate {
        if *routine_refusals >= 2 {
            return Err(CoreError::Validation(format!(
                "problem_slate_field_has_question: both v7 slate reviews refused the first question for candidate '{cid}' as within_specialist_routine"
            )));
        }
        if *routine_refusals == 1
            && !has_clearing_first_question_adjudication(src, meta, &bar_reviewers, refusing_objs)
        {
            return Err(CoreError::Validation(format!(
                "problem_slate_field_has_question: disagreed within_specialist_routine refusal for candidate '{cid}' requires a clearing independent review_adjudication"
            )));
        }
    }
    Ok(())
}

fn validate_v8_slate_first_questions(
    src: &RecordSource<'_>,
    meta: &Value,
    review_ids: &[String],
    partition: &BTreeSet<String>,
    selected: &[String],
) -> CoreResult<()> {
    let slate_reviewers = collect_normalized_reviewers(src, review_ids);
    if slate_reviewers.len() != 2 {
        return Err(CoreError::Validation(
            "problem_slate_first_question_unreviewed: v8 slate reviews require 2 distinct independent reviewers"
                .into(),
        ));
    }
    let partition_keys: BTreeSet<&str> = partition.iter().map(String::as_str).collect();
    let selected_set: BTreeSet<&str> = selected.iter().map(String::as_str).collect();
    let mut routine_by_candidate: BTreeMap<String, RoutineRefusalEntry> = BTreeMap::new();
    for rid in review_ids {
        let rv = src.get_record("value_review", rid).ok_or_else(|| {
            CoreError::Validation(format!(
                "problem_slate_first_question_unreviewed: unknown slate value_review '{rid}'"
            ))
        })?;
        let val = rv.get("value").and_then(Value::as_object).ok_or_else(|| {
            CoreError::Validation(format!(
                "problem_slate_first_question_unreviewed: slate value_review '{rid}' missing object 'value'"
            ))
        })?;
        let fq_map = val
            .get("first_question")
            .and_then(Value::as_object)
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "problem_slate_first_question_partition_mismatch: slate value_review '{rid}' missing object 'value.first_question'"
                ))
            })?;
        let fq_keys: BTreeSet<&str> = fq_map.keys().map(String::as_str).collect();
        if fq_keys != partition_keys {
            let missing: Vec<&str> = partition_keys.difference(&fq_keys).copied().collect();
            let extra: Vec<&str> = fq_keys.difference(&partition_keys).copied().collect();
            return Err(CoreError::Validation(format!(
                "problem_slate_first_question_partition_mismatch: slate value_review '{rid}' value.first_question keys do not match slate partition (missing: {missing:?}, extra: {extra:?})"
            )));
        }
        let ind_map = val
            .get("independent_alternatives")
            .and_then(Value::as_object)
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "problem_slate_alternatives_missing: slate value_review '{rid}' missing object 'value.independent_alternatives'"
                ))
            })?;
        let ind_keys: BTreeSet<&str> = ind_map.keys().map(String::as_str).collect();
        if ind_keys != partition_keys {
            return Err(CoreError::Validation(format!(
                "problem_slate_alternatives_partition_mismatch: slate value_review '{rid}' value.independent_alternatives keys do not match slate partition"
            )));
        }
        for (cid, raw_alts) in ind_map {
            validate_v8_independent_alternatives_array(
                raw_alts,
                &format!("slate value_review '{rid}' value.independent_alternatives['{cid}']"),
            )?;
        }
        validate_v8_opportunity_abundance_assessment(
            val.get("opportunity_abundance_assessment"),
            &format!("slate value_review '{rid}' value.opportunity_abundance_assessment"),
        )?;
        for (cid, raw_entry) in fq_map {
            let entry = raw_entry
                .as_object()
                .filter(|m| !m.is_empty())
                .ok_or_else(|| {
                    CoreError::Validation(format!(
                        "problem_slate_first_question_unreviewed: slate value_review '{rid}' value.first_question['{cid}'] must be a non-empty object"
                    ))
                })?;
            let is_selected = selected_set.contains(cid.as_str());
            match classify_first_question_entry(entry) {
                FirstQuestionVerdict::FieldHasQuestion if is_selected => {
                    return Err(CoreError::Validation(format!(
                        "problem_slate_field_has_question: slate value_review '{rid}' reports the field already has the first question for candidate '{cid}'"
                    )));
                }
                FirstQuestionVerdict::WithinSpecialistRoutine if is_selected => {
                    let (count, refusing_objs) =
                        routine_by_candidate.entry(cid.clone()).or_default();
                    *count += 1;
                    collect_refusing_first_question_objections(
                        rv,
                        rid,
                        entry,
                        Some(cid.as_str()),
                        refusing_objs,
                    );
                }
                FirstQuestionVerdict::FieldHasQuestion
                | FirstQuestionVerdict::WithinSpecialistRoutine
                | FirstQuestionVerdict::Clear => {}
                FirstQuestionVerdict::Unclear => {
                    return Err(CoreError::Validation(format!(
                        "problem_slate_first_question_unreviewed: slate value_review '{rid}' value.first_question['{cid}'] lacks explicit clearance or refusal"
                    )));
                }
            }
        }
    }
    for (cid, (routine_refusals, refusing_objs)) in &routine_by_candidate {
        if *routine_refusals >= 2 {
            return Err(CoreError::Validation(format!(
                "problem_slate_field_has_question: both v8 slate reviews refused the first question for candidate '{cid}' as within_specialist_routine"
            )));
        }
        if *routine_refusals == 1
            && !has_clearing_first_question_adjudication(src, meta, &slate_reviewers, refusing_objs)
        {
            return Err(CoreError::Validation(format!(
                "problem_slate_field_has_question: disagreed within_specialist_routine refusal for candidate '{cid}' requires a clearing independent review_adjudication"
            )));
        }
    }
    Ok(())
}

fn load_packet_from_assignment(asg: &Value, artifacts: &ArtifactStore) -> CoreResult<Value> {
    let packet_ref: ArtifactRef =
        serde_json::from_value(asg.get("packet").cloned().ok_or_else(|| {
            CoreError::Validation("assignment missing packet artifact ref".into())
        })?)
        .map_err(|e| CoreError::Validation(format!("invalid assignment packet ref: {e}")))?;
    let bytes = artifacts.read_verified(&packet_ref)?;
    let raw = std::str::from_utf8(&bytes)
        .map_err(|_| CoreError::Validation("invalid packet artifact: not valid UTF-8".into()))?;
    parse_strict_json(raw, DEFAULT_JSON_MAX_DEPTH)
}

struct SlateBindingContext<'a> {
    review_ids: &'a [String],
    bar_ids: &'a [String],
    cand_digest: &'a str,
    carry_digest: &'a str,
    is_v8: bool,
    lineage_digest: Option<&'a str>,
}

fn verify_slate_review_bindings(
    src: &RecordSource<'_>,
    artifacts: &ArtifactStore,
    ctx: &SlateBindingContext<'_>,
) -> CoreResult<()> {
    let SlateBindingContext {
        review_ids,
        bar_ids,
        cand_digest,
        carry_digest,
        is_v8,
        lineage_digest,
    } = *ctx;
    let mut expected_bars_sorted: Vec<&str> = bar_ids.iter().map(String::as_str).collect();
    expected_bars_sorted.sort_unstable();
    expected_bars_sorted.dedup();
    for rid in review_ids {
        let Some(vr) = src.get_record("value_review", rid) else {
            continue;
        };
        let vr_obj = require_obj(vr, &format!("value_review '{rid}'"))?;
        match vr_obj.get("bar_ids") {
            None | Some(Value::Null) => {
                if !expected_bars_sorted.is_empty() {
                    return Err(CoreError::Validation(format!(
                        "problem_slate_bar_mismatch: slate value_review '{rid}' missing required bar_ids"
                    )));
                }
            }
            Some(_) => {
                let mut vr_bars = parse_non_empty_string_array(vr_obj, "bar_ids", true)?;
                vr_bars.sort();
                if vr_bars
                    .iter()
                    .map(String::as_str)
                    .ne(expected_bars_sorted.iter().copied())
                {
                    return Err(CoreError::Validation(format!(
                        "problem_slate_bar_mismatch: slate value_review '{rid}' bar_ids do not match slate bar_review_ids"
                    )));
                }
            }
        }
        if let Some(asg_id) = vr.get("assignment_id").and_then(Value::as_str)
            && let Some(asg) = src.get_record("review_assignment", asg_id)
            && asg.get("packet").is_some_and(|v| !v.is_null())
        {
            let pkt = load_packet_from_assignment(asg, artifacts)?;
            let pkt_obj = require_obj(&pkt, &format!("assignment '{asg_id}' packet"))?;
            if let Some(pkt_cand) = pkt_obj.get("candidate_set_digest").filter(|v| !v.is_null())
                && pkt_cand.as_str() != Some(cand_digest)
            {
                return Err(CoreError::Validation(format!(
                    "problem_slate_stale: slate value_review '{rid}' packet candidate_set_digest does not match current candidate set"
                )));
            }
            if let Some(carry_val) = pkt_obj
                .get("problem_objection_carry")
                .filter(|v| !v.is_null())
            {
                let carry_obj = carry_val.as_object().ok_or_else(|| {
                    CoreError::Validation(format!(
                        "problem_slate_stale: slate value_review '{rid}' packet problem_objection_carry must be an object"
                    ))
                })?;
                if let Some(pkt_carry) = carry_obj.get("import_set_digest").filter(|v| !v.is_null())
                    && pkt_carry.as_str() != Some(carry_digest)
                {
                    return Err(CoreError::Validation(format!(
                        "problem_slate_stale: slate value_review '{rid}' packet import_set_digest does not match current carried objections"
                    )));
                }
            }
            if is_v8 {
                let expected_digests =
                    compute_v8_slate_subject_digests(cand_digest, carry_digest, lineage_digest);
                if pkt_obj.get("subject_digests") != Some(&expected_digests) {
                    return Err(CoreError::Validation(format!(
                        "problem_slate_stale: slate value_review '{rid}' packet subject_digests does not match current candidate set, carried objections, and lineage"
                    )));
                }
            }
            if pkt_obj.get("bar_review_ids").is_some_and(|v| !v.is_null()) {
                let mut pkt_bars = parse_non_empty_string_array(pkt_obj, "bar_review_ids", true)?;
                pkt_bars.sort();
                if pkt_bars
                    .iter()
                    .map(String::as_str)
                    .ne(expected_bars_sorted.iter().copied())
                {
                    return Err(CoreError::Validation(format!(
                        "problem_slate_bar_mismatch: slate value_review '{rid}' packet bar_review_ids do not match slate bar_review_ids"
                    )));
                }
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

    let base_rec = obj.clone();
    let store = ResearchStore::open(workspace, false)?;
    let pre_events = store.load_snapshot()?.events;
    let artifacts = store.build_artifact_store();
    store.mutate(
        "problem.slate",
        payload,
        expected_revision,
        request_id,
        |tx| {
            let src = RecordSource::Tx(tx);
            let meta = require_problem_meta_in_source(&src)?.clone();
            let is_v6_or_later = is_problem_review_v6_or_later(&meta);
            let is_v7 = is_meta_problem_review_v7(&meta);
            let is_v8 = is_meta_problem_review_v8(&meta);
            let current = find_current_candidates_in_source(&src);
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
                let pot = cand.get("potential").ok_or_else(|| {
                    CoreError::Validation(format!("candidate '{cid}' missing potential"))
                })?;
                let gaps = assess_rubric_potential(pot, true)?;
                if !gaps.is_empty() {
                    return Err(CoreError::Validation(format!(
                        "problem_slate_candidate_below_threshold: candidate '{cid}' failed {gaps:?}"
                    )));
                }
            }

            verify_independent_review_ids_in_source(
                &src,
                &bar_ids,
                "bar",
                2,
                2,
                "problem_bar_pending",
            )?;
            let carried = src.list_kind("problem_objection_carry");
            let has_carried = carried.values().any(|c| {
                c.get("imported_ids")
                    .and_then(Value::as_array)
                    .is_some_and(|a| !a.is_empty())
            });
            let min_slate_reviews = if is_v6_or_later {
                2
            } else {
                usize::from(has_carried)
            };
            let slate_err_code = if is_v6_or_later {
                "problem_slate_first_question_unreviewed"
            } else {
                "problem_slate_review_pending"
            };
            verify_independent_review_ids_in_source(
                &src,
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
            let lineages = src.list_kind("problem_lineage");
            let lineage_digest = if is_v8 {
                match find_active_lineage_from_maps(&pre_events, &lineages, None, None) {
                    Some((_, rec)) => Some(compute_lineage_digest(rec)?),
                    None => None,
                }
            } else {
                None
            };
            verify_slate_review_bindings(
                &src,
                &artifacts,
                &SlateBindingContext {
                    review_ids: &review_ids,
                    bar_ids: &bar_ids,
                    cand_digest: &cand_digest,
                    carry_digest: &carry_digest,
                    is_v8,
                    lineage_digest: lineage_digest.as_deref(),
                },
            )?;
            if is_v8 {
                validate_v8_slate_first_questions(&src, &meta, &review_ids, &seen, &selected)?;
            } else if is_v7 {
                validate_v7_slate_first_questions(
                    &src,
                    &meta,
                    &bar_ids,
                    &review_ids,
                    &seen,
                    &selected,
                )?;
            } else if is_v6_or_later {
                validate_v6_slate_first_questions(&src, &meta, &bar_ids, &review_ids)?;
            }

            let mut rec = base_rec;
            rec.insert("selected".into(), json!(selected));
            rec.insert("bar_review_ids".into(), json!(bar_ids));
            rec.insert("review_ids".into(), json!(review_ids));
            rec.insert("candidate_ids".into(), json!(candidate_ids));
            rec.insert("candidate_set_digest".into(), Value::String(cand_digest));
            rec.insert(
                "problem_objection_carry_digest".into(),
                Value::String(carry_digest),
            );
            let stored = Value::Object(rec);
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
    let dest_meta = require_problem_meta(&dest_snap)?;
    let dest_origin = dest_meta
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
    let src_meta = src_snap.get_record("problem_meta", "workspace");
    let src_origin = src_meta
        .and_then(|m| m.get("slug"))
        .and_then(Value::as_str)
        .unwrap_or("source")
        .to_string();
    let is_v8_carry =
        is_meta_problem_review_v8(dest_meta) || src_meta.is_some_and(is_meta_problem_review_v8);

    let mut imported_ids = Vec::new();
    let mut member_keys = Vec::new();
    let mut seen_member_keys = BTreeSet::new();
    let mut entries = Vec::new();
    let src_adjs = src_snap.list_kind("review_adjudication");
    let is_cleared_in_src = |oid: &str, origin_rev: Option<&str>| -> bool {
        let is_non_waivable = oid.starts_with("rubric:") || oid.starts_with("naturalness_zero:");
        src_adjs.values().any(|a| {
            if a.get("objection_id").and_then(Value::as_str) != Some(oid) {
                return false;
            }
            if let Some(orig) = a.get("origin_review_id").and_then(Value::as_str)
                && origin_rev.is_some()
                && Some(orig) != origin_rev
            {
                return false;
            }
            let asg_id = a.get("assignment_id").and_then(Value::as_str).unwrap_or("");
            let ready = assess_assignment_state(&src_snap, asg_id)
                .ok()
                .and_then(|s| s.get("ready").and_then(Value::as_bool))
                == Some(true);
            let disp = a.get("disposition").and_then(Value::as_str).unwrap_or("");
            ready && (disp == "not_upheld" || (!is_non_waivable && disp == "not_binding"))
        })
    };
    for (vr_id, vr) in src_snap.list_kind("value_review") {
        let stage = vr.get("stage").and_then(Value::as_str);
        let stage_ok = if is_v8_carry {
            matches!(stage, Some("bar" | "slate" | "result"))
        } else {
            matches!(stage, Some("bar" | "slate"))
        };
        if !stage_ok {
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
            if !seen_member_keys.insert(mkey.clone()) {
                continue;
            }
            let mut entry = json!({
                "id": qualified,
                "origin": src_origin,
                "origin_id": oid,
                "review_id": vr_id,
                "member_key": mkey,
                "scope": o.get("scope").cloned().unwrap_or(Value::Null),
                "summary": o.get("summary").cloned().unwrap_or(Value::Null),
            });
            if is_v8_carry
                && let Some(lid) = resolve_objection_lineage_id(&src_snap, o)
                && let Some(map) = entry.as_object_mut()
            {
                map.insert("lineage_id".into(), Value::String(lid));
            }
            imported_ids.push(qualified);
            member_keys.push(mkey);
            entries.push(entry);
        }
    }
    if is_v8_carry {
        let src_artifacts = src_store.build_artifact_store();
        let src_is_v8 = src_meta.is_some_and(is_meta_problem_review_v8);
        let src_min_fv = match resolve_active_lineage_current_standing(&src_snap) {
            Some(OriginStanding::ExploratoryNovelConcept) => 1,
            _ => 2,
        };
        let src_stmt = find_current_statement(&src_snap);
        let src_stmt_id = src_stmt
            .as_ref()
            .and_then(|s| s.get("id").and_then(Value::as_str))
            .map(str::to_string);
        let src_lineage_id = find_active_lineage(&src_snap)
            .map(|(lid, _)| lid.to_string())
            .or_else(|| {
                src_stmt.as_ref().and_then(|s| {
                    s.get("lineage_id")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
            });
        let src_vrs = src_snap.list_kind("value_review");
        let src_active_results = select_stage_reviews_for_workspace(
            &src_snap,
            Some(&src_artifacts),
            &src_vrs,
            "result",
            2,
        );
        for (vr_id, vr) in src_active_results {
            let Some(grades_val) = vr.get("grades").filter(|v| !v.is_null()) else {
                continue;
            };
            let mut synthesized: Vec<(String, &'static str)> = Vec::new();
            if src_is_v8 && grades_val.get("naturalness").and_then(Value::as_u64) == Some(0) {
                synthesized.push((
                    format!("naturalness_zero:{vr_id}"),
                    "naturalness grade is 0 in source result review",
                ));
            }
            if let Ok(mut shortfalls) = assess_rubric_grades(grades_val) {
                if src_is_v8
                    && let Some(grades_obj) = grades_val.as_object()
                    && let Ok(fv) = validate_v8_formulation_value_grade(grades_obj, "grades")
                    && fv < src_min_fv
                    && !shortfalls.iter().any(|s| s == "formulation_value")
                {
                    shortfalls.push("formulation_value".into());
                }
                for item in shortfalls {
                    synthesized.push((
                        format!("rubric:{vr_id}:{item}"),
                        "rubric shortfall carried from source result review",
                    ));
                }
            }
            for (oid, summary) in synthesized {
                if is_cleared_in_src(&oid, Some(vr_id)) {
                    continue;
                }
                let qualified = if src_origin == dest_origin {
                    oid.clone()
                } else {
                    format!("{oid}@origin:{src_origin}")
                };
                let mkey =
                    compute_canonical_digest(&json!([src_origin, oid, src_origin, vr_id, 1]))?;
                if !seen_member_keys.insert(mkey.clone()) {
                    continue;
                }
                let scope = match &src_stmt_id {
                    Some(sid) => json!({ "kind": "statement", "statement_id": sid }),
                    None => Value::Null,
                };
                let mut entry = json!({
                    "id": qualified,
                    "origin": src_origin,
                    "origin_id": oid,
                    "review_id": vr_id,
                    "member_key": mkey,
                    "scope": scope,
                    "summary": summary,
                });
                if let (Some(lid), Some(map)) = (&src_lineage_id, entry.as_object_mut()) {
                    map.insert("lineage_id".into(), Value::String(lid.clone()));
                }
                imported_ids.push(qualified);
                member_keys.push(mkey);
                entries.push(entry);
            }
        }
        for carry in src_snap.list_kind("problem_objection_carry").values() {
            let Some(prev_entries) = carry.get("entries").and_then(Value::as_array) else {
                continue;
            };
            for prev_entry in prev_entries {
                let Some(oid) = prev_entry.get("id").and_then(Value::as_str) else {
                    continue;
                };
                let origin_rev = prev_entry.get("review_id").and_then(Value::as_str);
                if is_cleared_in_src(oid, origin_rev) {
                    continue;
                }
                let origin = prev_entry
                    .get("origin")
                    .and_then(Value::as_str)
                    .unwrap_or(&src_origin)
                    .to_string();
                let origin_id = prev_entry
                    .get("origin_id")
                    .and_then(Value::as_str)
                    .unwrap_or(oid)
                    .to_string();
                let mkey = match prev_entry
                    .get("member_key")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    Some(k) => k.to_string(),
                    None => compute_canonical_digest(&json!([
                        origin,
                        origin_id,
                        origin,
                        origin_rev.unwrap_or(""),
                        1
                    ]))?,
                };
                if !seen_member_keys.insert(mkey.clone()) {
                    continue;
                }
                let mut entry = json!({
                    "id": oid,
                    "origin": origin,
                    "origin_id": origin_id,
                    "review_id": prev_entry.get("review_id").cloned().unwrap_or(Value::Null),
                    "member_key": mkey,
                    "scope": prev_entry.get("scope").cloned().unwrap_or(Value::Null),
                    "summary": prev_entry.get("summary").cloned().unwrap_or(Value::Null),
                });
                if let Some(lid) = prev_entry
                    .get("lineage_id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or_else(|| resolve_objection_lineage_id(&src_snap, prev_entry))
                    && let Some(map) = entry.as_object_mut()
                {
                    map.insert("lineage_id".into(), Value::String(lid));
                }
                imported_ids.push(oid.to_string());
                member_keys.push(mkey);
                entries.push(entry);
            }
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
    let (body, details_from_sep) = split_math_statement(require_str(obj, "statement")?)?;
    let explicit_details = match obj.get("statement_details").filter(|v| !v.is_null()) {
        Some(val) => {
            let raw = val.as_str().ok_or_else(|| {
                CoreError::Validation("field 'statement_details' must be a string".into())
            })?;
            Some(validate_plain_text_bounds(
                "statement_details",
                raw,
                1,
                20_000,
                true,
            )?)
        }
        None => None,
    };
    let details_checked = match (details_from_sep, explicit_details) {
        (Some(_), Some(_)) => {
            return Err(CoreError::Validation(
                "provide statement details either after '---' in 'statement' or in 'statement_details', not both"
                    .into(),
            ));
        }
        (Some(det), None) | (None, Some(det)) => Some(det),
        (None, None) => None,
    };
    let criteria = validate_plain_text_bounds(
        "resolution_criteria",
        require_str(obj, "resolution_criteria")?,
        50,
        5_000,
        true,
    )?;
    let authoring_provenance = obj
        .get("authoring_provenance")
        .filter(|v| !v.is_null())
        .map(validate_authoring_provenance)
        .transpose()?;

    let mut rec = obj.clone();
    rec.remove("authoring_provenance");
    rec.insert("title".into(), Value::String(title));
    rec.insert("statement".into(), Value::String(body));
    if let Some(det) = details_checked {
        rec.insert("statement_details".into(), Value::String(det));
    } else {
        rec.remove("statement_details");
    }
    rec.insert("resolution_criteria".into(), Value::String(criteria));
    if !rec.contains_key("neighbours") {
        rec.insert("neighbours".into(), json!([]));
    }
    let stmt_val = Value::Object(rec.clone());
    let stmt_digest = compute_statement_digest(&stmt_val)?;
    rec.insert("statement_digest".into(), Value::String(stmt_digest));
    if let Some(lineages) = authoring_provenance {
        rec.insert(
            "authoring_provenance".into(),
            format_authoring_provenance_value(&lineages),
        );
    }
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
            if let Some(lid) = stored
                .get("lineage_id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                && tx.get_record("problem_lineage", lid).is_none()
            {
                return Err(CoreError::Validation(format!(
                    "problem_v8_lineage_missing: unknown problem_lineage '{lid}'"
                )));
            }
            put_immutable_record(tx, "problem_statement", &id, stored.clone())?;
            tx.put_record("problem_selection", "current", json!({"statement_id": id}))?;
            Ok(stored)
        },
    )
}

fn parse_strict_outcome_array<'a>(
    outcomes: &'a Map<String, Value>,
    field_name: &str,
) -> CoreResult<&'a [Value]> {
    match outcomes.get(field_name) {
        None => Ok(&[]),
        Some(Value::Array(items)) => Ok(items.as_slice()),
        Some(_) => Err(CoreError::Validation(format!(
            "outcomes_invalid: outcomes.{field_name} must be an array"
        ))),
    }
}

fn require_outcome_non_empty_str<'a>(
    obj: &'a Map<String, Value>,
    field: &str,
    context: &str,
) -> CoreResult<&'a str> {
    obj.get(field)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "outcomes_invalid: {context} requires non-empty string '{field}'"
            ))
        })
}

fn validate_unresolved_outcomes(outcomes: &Map<String, Value>) -> CoreResult<()> {
    for (idx, item) in parse_strict_outcome_array(outcomes, "unresolved")?
        .iter()
        .enumerate()
    {
        let item_obj = item.as_object().ok_or_else(|| {
            CoreError::Validation(format!(
                "outcomes_invalid: outcomes.unresolved[{idx}] must be an object"
            ))
        })?;
        let _ = require_outcome_non_empty_str(
            item_obj,
            "description",
            &format!("outcomes.unresolved[{idx}]"),
        )?;
    }
    Ok(())
}

fn extract_assumption_ids_set(raw: Option<&Value>, label: &str) -> CoreResult<BTreeSet<String>> {
    let Some(val) = raw.filter(|v| !v.is_null()) else {
        return Ok(BTreeSet::new());
    };
    let arr = val.as_array().ok_or_else(|| {
        CoreError::Validation(format!("{label} must be an array of non-empty strings"))
    })?;
    let mut set = BTreeSet::new();
    for item in arr {
        let s = item
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CoreError::Validation(format!("{label} must contain only non-empty strings"))
            })?;
        set.insert(s.to_string());
    }
    Ok(set)
}

fn resolve_native_root_assumption_ids(native: &Value) -> CoreResult<BTreeSet<String>> {
    let mut assumptions = extract_assumption_ids_set(
        native.pointer("/contract/original_claim/assumption_ids"),
        "native_attempt.contract.original_claim.assumption_ids",
    )?;
    assumptions.extend(extract_assumption_ids_set(
        native.pointer("/contract/assumption_ids"),
        "native_attempt.contract.assumption_ids",
    )?);
    let root_ob_id = native
        .pointer("/contract/root_obligation")
        .and_then(Value::as_str)
        .unwrap_or("obligation-000001");
    if let Some(obligations) = native.get("obligations").and_then(Value::as_array) {
        for ob in obligations {
            if ob.get("id").and_then(Value::as_str) == Some(root_ob_id) {
                assumptions.extend(extract_assumption_ids_set(
                    ob.pointer("/claim/assumption_ids"),
                    "native_attempt.obligations[root].claim.assumption_ids",
                )?);
            }
        }
    }
    Ok(assumptions)
}

fn check_native_resolution_assumptions_for_statement(
    snap: &StoreSnapshot,
    native: &Value,
    stmt: &Value,
) -> CoreResult<(bool, Option<String>)> {
    let Some(outcome) = resolve_native_attempt_resolution_outcome_in_snapshot(native, Some(snap))
    else {
        return Ok((false, None));
    };
    let native_assumptions = resolve_native_root_assumption_ids(native)?;
    let parent_assumptions = extract_assumption_ids_set(
        stmt.get("assumption_ids"),
        "problem_statement.assumption_ids",
    )?;
    match outcome {
        "proof" => {
            let extra: Vec<String> = native_assumptions
                .difference(&parent_assumptions)
                .cloned()
                .collect();
            if extra.is_empty() {
                Ok((true, None))
            } else {
                Ok((
                    false,
                    Some(format!(
                        "conditional native root proof requires assumptions {extra:?} absent from parent problem_statement"
                    )),
                ))
            }
        }
        "counterexample" => {
            if native_assumptions == parent_assumptions {
                Ok((true, None))
            } else {
                let extra: Vec<String> = native_assumptions
                    .difference(&parent_assumptions)
                    .cloned()
                    .collect();
                let missing: Vec<String> = parent_assumptions
                    .difference(&native_assumptions)
                    .cloned()
                    .collect();
                Ok((
                    false,
                    Some(format!(
                        "native root counterexample assumption set {native_assumptions:?} does not match parent problem_statement assumption set {parent_assumptions:?} (extra: {extra:?}, missing: {missing:?})"
                    )),
                ))
            }
        }
        _ => Ok((false, None)),
    }
}

fn parse_strict_claim_assumptions_set(
    claim_obj: &Value,
    field_label: &str,
) -> CoreResult<BTreeSet<String>> {
    match claim_obj.get("assumption_ids") {
        None => Ok(BTreeSet::new()),
        Some(Value::Array(items)) => {
            let mut out = BTreeSet::new();
            for (idx, item) in items.iter().enumerate() {
                let id = item
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        CoreError::Validation(format!(
                            "evidence_formal_target_invalid: {field_label}.assumption_ids[{idx}] must be a non-empty string"
                        ))
                    })?;
                out.insert(id.to_string());
            }
            Ok(out)
        }
        Some(_) => Err(CoreError::Validation(format!(
            "evidence_formal_target_invalid: {field_label}.assumption_ids must be an array of non-empty strings"
        ))),
    }
}

fn resolve_expected_reduction_premises_indexed(
    field: &str,
    rid: &str,
    subject_index: &crate::problem_v7::DeliveredNativeIndexes<'_>,
    subject_scans: &mut usize,
) -> CoreResult<Vec<ExpectedReductionPremise>> {
    *subject_scans += 1;
    let route_rec = subject_index.route_by_id.get(rid).copied().ok_or_else(|| {
        CoreError::Validation(format!(
            "evidence_formal_target_mismatch: {field} references missing route '{rid}'"
        ))
    })?;
    let prem_ids = route_rec
        .get("premises")
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "evidence_formal_target_mismatch: {field} route '{rid}' has missing or empty premises"
            ))
        })?;
    let mut expected_list = Vec::with_capacity(prem_ids.len());
    for (pidx, pid_val) in prem_ids.iter().enumerate() {
        let pid = pid_val
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "evidence_formal_target_mismatch: {field} route '{rid}' premises[{pidx}] must be a non-empty string"
                ))
            })?;
        *subject_scans += 1;
        let pob = subject_index
            .ob_by_id
            .get(pid)
            .copied()
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "evidence_formal_target_mismatch: {field} route '{rid}' premise obligation '{pid}' is missing"
                ))
            })?;
        let pclaim = pob.get("claim").filter(|v| v.is_object()).ok_or_else(|| {
            CoreError::Validation(format!(
                "evidence_formal_target_mismatch: {field} route '{rid}' premise obligation '{pid}' missing claim"
            ))
        })?;
        let pstmt = pclaim
            .get("statement")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "evidence_formal_target_mismatch: {field} route '{rid}' premise obligation '{pid}' missing claim.statement"
                ))
            })?;
        let passumps = parse_strict_claim_assumptions_set(
            pclaim,
            &format!("{field} route '{rid}' premise '{pid}'.claim"),
        )?;
        expected_list.push(ExpectedReductionPremise {
            obligation_id: pid.to_string(),
            claim_statement: pstmt.to_string(),
            assumption_ids: passumps,
        });
    }
    Ok(expected_list)
}

fn validate_native_lean_acceptance_formal_targets(
    snap: &StoreSnapshot,
    artifacts: Option<&ArtifactStore>,
    native: &Value,
    native_key_opt: Option<&str>,
    verifier_dir_opt: Option<&Path>,
) -> CoreResult<()> {
    let _ = validate_delivered_native_attempt_full_with_stats(
        snap,
        artifacts,
        native_key_opt,
        native,
        verifier_dir_opt,
    )?;
    Ok(())
}

/// Validates BOTH Lean formal-target / step-evidence bindings AND composed root witness + live
/// review lineage for a delivered `native_attempt` using ONE shared set of snapshot and subject
/// indexes (Round 27 P2-2), returning combined scan statistics across both phases.
pub fn validate_delivered_native_attempt_full_with_stats(
    snap: &StoreSnapshot,
    artifacts: Option<&ArtifactStore>,
    native_key_opt: Option<&str>,
    native: &Value,
    verifier_dir_opt: Option<&Path>,
) -> CoreResult<ParentNativeAttemptValidationStats> {
    let is_v2_summary = crate::math_search::is_v2_delivered_native_summary(native);

    let acceptances = native
        .get("acceptances")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let subject_index = crate::problem_v7::DeliveredNativeIndexes::build_from_native(native);
    let mut shared_review_index: Option<crate::review::ReviewSnapshotIndex<'_>> = None;
    let mut shared_link_index: Option<crate::problem_v7::NativeLinkIndex<'_>> = None;
    let mut lean_stats = ParentNativeAttemptValidationStats {
        parent_subject_record_scans: subject_index.indexed_subject_count,
        ..ParentNativeAttemptValidationStats::default()
    };
    let root_ob = native
        .pointer("/contract/root_obligation")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("obligation-000001");
    let contract_claim_opt = native
        .pointer("/contract/original_claim")
        .filter(|v| v.is_object());
    let contract_stmt_opt = contract_claim_opt
        .and_then(|c| c.get("statement"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let contract_assumptions_opt = contract_claim_opt
        .map(|c| parse_strict_claim_assumptions_set(c, "native_attempt.contract.original_claim"))
        .transpose()?;

    for (idx, acc) in acceptances.iter().enumerate() {
        if acc.get("status").and_then(Value::as_str) != Some("accepted") {
            continue;
        }
        if acc.get("standard").and_then(Value::as_str) != Some("lean-kernel") {
            continue;
        }
        let acc_id = acc
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("acceptance");
        let field = format!("native_attempt.acceptances[{idx}] ({acc_id})");
        let acc_outcome = acc
            .get("outcome")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "evidence_formal_target_invalid: {field} is missing outcome"
                ))
            })?;
        // P1-3: Require the referenced obligation to exist and strictly decode its statement and
        // assumption_ids so missing or malformed mathematical subject bindings can never disable
        // target verification.
        let ob_id = acc
            .get("obligation_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "evidence_formal_target_mismatch: {field} is missing obligation_id"
                ))
            })?;
        lean_stats.parent_subject_record_scans += 1;
        let ob_rec = subject_index.ob_by_id.get(ob_id).copied().ok_or_else(|| {
            CoreError::Validation(format!(
                "evidence_formal_target_mismatch: {field} references missing obligation '{ob_id}'"
            ))
        })?;
        let ob_claim = ob_rec
            .get("claim")
            .filter(|v| v.is_object())
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "evidence_formal_target_mismatch: {field} obligation '{ob_id}' is missing claim object"
                ))
            })?;
        let ob_stmt = ob_claim
            .get("statement")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "evidence_formal_target_mismatch: {field} obligation '{ob_id}' is missing claim.statement"
                ))
            })?;
        let ob_assumptions = parse_strict_claim_assumptions_set(
            ob_claim,
            &format!("{field} obligation '{ob_id}'.claim"),
        )?;
        if ob_id == root_ob {
            if let Some(c_stmt) = contract_stmt_opt
                && c_stmt != ob_stmt
            {
                return Err(CoreError::Validation(format!(
                    "evidence_formal_target_mismatch: {field} root obligation '{ob_id}' statement disagrees with contract.original_claim.statement"
                )));
            }
            if let Some(ref c_assumps) = contract_assumptions_opt
                && *c_assumps != ob_assumptions
            {
                return Err(CoreError::Validation(format!(
                    "evidence_formal_target_mismatch: {field} root obligation '{ob_id}' assumption_ids disagree with contract.original_claim.assumption_ids"
                )));
            }
        }
        let expected_route_premises: Option<Vec<ExpectedReductionPremise>> = if acc_outcome
            == "reduction"
        {
            if is_v2_summary {
                let rid = acc
                    .get("route_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        CoreError::Validation(format!(
                            "evidence_formal_target_mismatch: {field} v2 reduction acceptance is missing route_id"
                        ))
                    })?;
                Some(resolve_expected_reduction_premises_indexed(
                    &field,
                    rid,
                    &subject_index,
                    &mut lean_stats.parent_subject_record_scans,
                )?)
            } else if let Some(rid) = acc
                .get("route_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                && !subject_index.route_by_id.is_empty()
            {
                Some(resolve_expected_reduction_premises_indexed(
                    &field,
                    rid,
                    &subject_index,
                    &mut lean_stats.parent_subject_record_scans,
                )?)
            } else {
                None
            }
        } else {
            None
        };
        let is_eligible_for_credit =
            acc.get("witness_eligible").and_then(Value::as_bool) != Some(false);
        // P1-1, P0-2, P1-3, Round 27 P2-2: Unconditionally validate every accepted lean-kernel
        // counterexample, proof, or reduction against the shared authenticated Lean evidence
        // validator using ONE shared set of snapshot/subject indexes.
        if matches!(acc_outcome, "counterexample" | "proof" | "reduction") {
            let review_idx = shared_review_index.get_or_insert_with(|| {
                let idx = crate::review::ReviewSnapshotIndex::build_from_snapshot(snap);
                lean_stats.parent_review_record_scans += idx.indexed_record_count;
                idx
            });
            let link_idx = shared_link_index.get_or_insert_with(|| {
                let idx = crate::problem_v7::NativeLinkIndex::build_from_snapshot(snap);
                lean_stats.parent_link_scans += idx.indexed_link_count;
                idx
            });
            let parent_indexes = crate::problem_v7::ParentReviewIndexes {
                review: review_idx,
                links: link_idx,
                subjects: &subject_index,
            };
            let (_, delta) =
                crate::problem_v7::validate_authenticated_lean_acceptance_in_snapshot_with_stats(
                    snap,
                    artifacts,
                    &crate::problem_v7::AuthenticatedLeanAcceptanceCheck {
                        field: &field,
                        entry: acc,
                        parent: native,
                        expected_claim_statement: Some(ob_stmt),
                        expected_assumptions: Some(&ob_assumptions),
                        expected_outcome: acc_outcome,
                        expected_route_premises: expected_route_premises.as_deref(),
                        require_settled_correspondence: is_eligible_for_credit,
                        require_live_review: false,
                        require_production: true,
                        verifier_dir_opt,
                        indexes_opt: Some(parent_indexes),
                    },
                )?;
            lean_stats.parent_link_scans += delta.link_scans;
            lean_stats.parent_review_record_scans += delta.review_record_scans;
            lean_stats.parent_assignment_supersession_scans += delta.assignment_supersession_scans;
            lean_stats.parent_subject_record_scans += delta.subject_record_scans;
        }
    }
    // P0-2: Independently validate the composed root witness (explicit summary_policy_version or
    // positive historical provenance, well-founded conflict resolution, mandatory checkpoint/claim
    // binding, policy agreement, Lean semantic edge equality, and exact exported witness ids) plus
    // indexed live review lineage across all accepted entries and established routes, reusing the
    // already-built indexes with zero duplicate index construction.
    let mut lineage_stats = validate_delivered_native_attempt_review_lineage_with_shared_indexes(
        snap,
        artifacts,
        native_key_opt,
        native,
        Some(&subject_index),
        &mut shared_review_index,
        &mut shared_link_index,
    )?;
    lineage_stats.parent_link_scans += lean_stats.parent_link_scans;
    lineage_stats.parent_review_record_scans += lean_stats.parent_review_record_scans;
    lineage_stats.parent_assignment_supersession_scans +=
        lean_stats.parent_assignment_supersession_scans;
    lineage_stats.parent_subject_record_scans += lean_stats.parent_subject_record_scans;
    Ok(lineage_stats)
}

#[derive(Debug, Default, Clone)]
pub struct ParentNativeAttemptValidationStats {
    pub lifecycle: crate::problem_v7::LifecycleValidationStats,
    pub parent_link_scans: usize,
    pub parent_review_record_scans: usize,
    pub parent_assignment_supersession_scans: usize,
    pub parent_subject_record_scans: usize,
}

pub fn validate_delivered_native_attempt_review_lineage_with_stats(
    snap: &StoreSnapshot,
    artifacts: Option<&ArtifactStore>,
    native_key_opt: Option<&str>,
    native: &Value,
) -> CoreResult<ParentNativeAttemptValidationStats> {
    let mut review_index_opt = None;
    let mut link_index_opt = None;
    validate_delivered_native_attempt_review_lineage_with_shared_indexes(
        snap,
        artifacts,
        native_key_opt,
        native,
        None,
        &mut review_index_opt,
        &mut link_index_opt,
    )
}

fn validate_delivered_native_attempt_review_lineage_with_shared_indexes<'a>(
    snap: &'a StoreSnapshot,
    artifacts: Option<&ArtifactStore>,
    native_key_opt: Option<&str>,
    native: &'a Value,
    shared_subject_index: Option<&'a crate::problem_v7::DeliveredNativeIndexes<'a>>,
    shared_review_index: &mut Option<crate::review::ReviewSnapshotIndex<'a>>,
    shared_link_index: &mut Option<crate::problem_v7::NativeLinkIndex<'a>>,
) -> CoreResult<ParentNativeAttemptValidationStats> {
    let acceptances = native
        .get("acceptances")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let routes = native
        .get("routes")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let root_witness =
        crate::math_search::validate_delivered_native_root_witness_in_snapshot(native, Some(snap))?;
    let mut stats = ParentNativeAttemptValidationStats::default();
    let owned_subject_index;
    let subject_index = if let Some(pre) = shared_subject_index {
        pre
    } else {
        owned_subject_index = crate::problem_v7::DeliveredNativeIndexes::build_from_native(native);
        stats.parent_subject_record_scans += owned_subject_index.indexed_subject_count;
        &owned_subject_index
    };
    let mut shared_chronology_memo = crate::problem_v7::PinnedChronologyMemo::new();
    let lifecycle_stats =
        crate::problem_v7::validate_native_attempt_delivery_event_and_omissions_with_shared_indexes(
            crate::problem_v7::NativeDeliveryValidationInput {
                snap,
                artifacts_opt: artifacts,
                native_key_opt,
                native,
                is_v2: root_witness.is_v2,
                shared_subject_index: Some(subject_index),
            },
            shared_review_index,
            Some(&mut shared_chronology_memo),
        )?;
    stats.lifecycle = lifecycle_stats;
    if root_witness.resolved || root_witness.is_v2 {
        let Some(art_store) = artifacts else {
            return Err(CoreError::Validation(
                "native_review_artifacts_missing: resolving or v2 native_attempt requires artifact store for live review lineage authentication"
                    .into(),
            ));
        };
        let review_index = shared_review_index.get_or_insert_with(|| {
            let idx = crate::review::ReviewSnapshotIndex::build_from_snapshot(snap);
            stats.parent_review_record_scans += idx.indexed_record_count;
            idx
        });
        let link_index = shared_link_index.get_or_insert_with(|| {
            let idx = crate::problem_v7::NativeLinkIndex::build_from_snapshot(snap);
            stats.parent_link_scans += idx.indexed_link_count;
            idx
        });
        let parent_indexes = crate::problem_v7::ParentReviewIndexes {
            review: review_index,
            links: link_index,
            subjects: subject_index,
        };
        let acc_by_id: BTreeMap<&str, &Value> = acceptances
            .iter()
            .filter_map(|a| {
                a.get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|id| (id, a))
            })
            .collect();
        let mut authed_acc_ids: BTreeSet<String> = BTreeSet::new();
        let mut authed_acc_invocations: BTreeMap<String, (String, String)> = BTreeMap::new();
        for acc_id in &root_witness.witness_acceptance_ids {
            let acc = acc_by_id.get(acc_id.as_str()).copied().ok_or_else(|| {
                CoreError::Validation(format!(
                    "native_attempt_witness_mismatch: witness acceptance '{acc_id}' missing from native_attempt.acceptances"
                ))
            })?;
            let field = format!("native_attempt.witness_acceptance ({acc_id})");
            let res = crate::problem_v7::validate_live_native_acceptance_review_standing_indexed(
                &field,
                snap,
                art_store,
                native,
                acc,
                false,
                Some(parent_indexes),
            )?;
            stats.parent_link_scans += res.scan_delta.link_scans;
            stats.parent_review_record_scans += res.scan_delta.review_record_scans;
            stats.parent_assignment_supersession_scans +=
                res.scan_delta.assignment_supersession_scans;
            stats.parent_subject_record_scans += res.scan_delta.subject_record_scans;
            authed_acc_invocations.insert(acc_id.clone(), (res.assignment_id, res.invocation_id));
            authed_acc_ids.insert(acc_id.clone());
        }
        // P0-2: Authenticate ALL accepted records (including competing proofs and counterexamples)
        // relevant to conflict determination on v2 summaries, not only selected witness entries.
        if root_witness.is_v2 {
            for acc in acceptances {
                if acc.get("status").and_then(Value::as_str).map(str::trim) != Some("accepted") {
                    continue;
                }
                let acc_id = acc
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        CoreError::Validation(
                            "native_attempt_witness_invalid: accepted entry in v2 native_attempt is missing id".into(),
                        )
                    })?;
                if !authed_acc_ids.insert(acc_id.to_string()) {
                    continue;
                }
                let field = format!("native_attempt.acceptance ({acc_id})");
                let res =
                    crate::problem_v7::validate_live_native_acceptance_review_standing_indexed(
                        &field,
                        snap,
                        art_store,
                        native,
                        acc,
                        false,
                        Some(parent_indexes),
                    )?;
                stats.parent_link_scans += res.scan_delta.link_scans;
                stats.parent_review_record_scans += res.scan_delta.review_record_scans;
                stats.parent_assignment_supersession_scans +=
                    res.scan_delta.assignment_supersession_scans;
                stats.parent_subject_record_scans += res.scan_delta.subject_record_scans;
                authed_acc_invocations
                    .insert(acc_id.to_string(), (res.assignment_id, res.invocation_id));
            }
        }
        let mut authed_route_ids: BTreeSet<String> = BTreeSet::new();
        for route_id in &root_witness.witness_route_ids {
            let route = subject_index
                .route_by_id
                .get(route_id.as_str())
                .copied()
                .ok_or_else(|| {
                    CoreError::Validation(format!(
                        "native_attempt_witness_mismatch: witness route '{route_id}' missing from native_attempt.routes"
                    ))
                })?;
            let est_kind = route
                .pointer("/establishment/kind")
                .and_then(Value::as_str)
                .or_else(|| {
                    if route.get("acceptance_id").and_then(Value::as_str).is_some() {
                        Some("reduction_acceptance")
                    } else if route.get("review_id").and_then(Value::as_str).is_some() {
                        Some("route_review")
                    } else {
                        None
                    }
                });
            if est_kind == Some("route_review") {
                let req_pol = root_witness
                    .witness_route_policies
                    .get(route_id)
                    .map(String::as_str)
                    .unwrap_or("reviewed");
                let field = format!("native_attempt.witness_route ({route_id})");
                let delta = crate::problem_v7::validate_live_native_route_review_standing_indexed(
                    &crate::problem_v7::LiveNativeRouteStandingRequest {
                        field_prefix: &field,
                        snap,
                        artifacts: art_store,
                        native,
                        route,
                        required_policy: req_pol,
                        indexes_opt: Some(parent_indexes),
                    },
                    Some(&mut shared_chronology_memo),
                )?;
                stats.parent_link_scans += delta.link_scans;
                stats.parent_review_record_scans += delta.review_record_scans;
                stats.parent_assignment_supersession_scans += delta.assignment_supersession_scans;
                stats.parent_subject_record_scans += delta.subject_record_scans;
                authed_route_ids.insert(route_id.clone());
            } else if est_kind == Some("reduction_acceptance") {
                let est_acc_id = route
                    .pointer("/establishment/acceptance_id")
                    .or_else(|| route.get("acceptance_id"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        CoreError::Validation(format!(
                            "native_route_review_unauthenticated: witness route '{route_id}' reduction establishment is missing acceptance_id"
                        ))
                    })?;
                let (asg_id, inv_id) = authed_acc_invocations.get(est_acc_id).ok_or_else(|| {
                    CoreError::Validation(format!(
                        "native_route_review_unauthenticated: witness route '{route_id}' references unauthenticated reduction acceptance '{est_acc_id}'"
                    ))
                })?;
                let field = format!("native_attempt.witness_route ({route_id})");
                let delta =
                    crate::problem_v7::validate_live_native_reduction_route_chronology_indexed(
                        &crate::problem_v7::LiveNativeReductionRouteChronologyRequest {
                            field_prefix: &field,
                            snap,
                            artifacts: art_store,
                            native,
                            route,
                            acceptance_id: est_acc_id,
                            approving_assignment_id: asg_id,
                            approving_invocation_id: inv_id,
                            indexes: parent_indexes,
                        },
                        &mut shared_chronology_memo,
                    )?;
                stats.parent_link_scans += delta.link_scans;
                stats.parent_review_record_scans += delta.review_record_scans;
                stats.parent_assignment_supersession_scans += delta.assignment_supersession_scans;
                stats.parent_subject_record_scans += delta.subject_record_scans;
                authed_route_ids.insert(route_id.clone());
            }
        }
        if root_witness.is_v2 {
            for route in routes {
                let is_established = matches!(
                    route.get("status").and_then(Value::as_str),
                    Some("established" | "accepted")
                );
                if !is_established {
                    continue;
                }
                let est_kind = route
                    .pointer("/establishment/kind")
                    .and_then(Value::as_str)
                    .or_else(|| {
                        if route.get("acceptance_id").and_then(Value::as_str).is_some() {
                            Some("reduction_acceptance")
                        } else if route.get("review_id").and_then(Value::as_str).is_some() {
                            Some("route_review")
                        } else {
                            None
                        }
                    });
                let Some(route_id) = route
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                if !authed_route_ids.insert(route_id.to_string()) {
                    continue;
                }
                if est_kind == Some("route_review") {
                    let req_pol = route
                        .get("conclusion")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .and_then(|cid| subject_index.ob_by_id.get(cid).copied())
                        .and_then(|o| o.get("proof_policy"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .unwrap_or("reviewed");
                    let field = format!("native_attempt.route ({route_id})");
                    let delta =
                        crate::problem_v7::validate_live_native_route_review_standing_indexed(
                            &crate::problem_v7::LiveNativeRouteStandingRequest {
                                field_prefix: &field,
                                snap,
                                artifacts: art_store,
                                native,
                                route,
                                required_policy: req_pol,
                                indexes_opt: Some(parent_indexes),
                            },
                            Some(&mut shared_chronology_memo),
                        )?;
                    stats.parent_link_scans += delta.link_scans;
                    stats.parent_review_record_scans += delta.review_record_scans;
                    stats.parent_assignment_supersession_scans +=
                        delta.assignment_supersession_scans;
                    stats.parent_subject_record_scans += delta.subject_record_scans;
                } else if est_kind == Some("reduction_acceptance") {
                    let est_acc_id = route
                        .pointer("/establishment/acceptance_id")
                        .or_else(|| route.get("acceptance_id"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            CoreError::Validation(format!(
                                "native_route_review_unauthenticated: route '{route_id}' reduction establishment is missing acceptance_id"
                            ))
                        })?;
                    let (asg_id, inv_id) =
                        authed_acc_invocations.get(est_acc_id).ok_or_else(|| {
                            CoreError::Validation(format!(
                                "native_route_review_unauthenticated: route '{route_id}' references unauthenticated reduction acceptance '{est_acc_id}'"
                            ))
                        })?;
                    let field = format!("native_attempt.route ({route_id})");
                    let delta =
                        crate::problem_v7::validate_live_native_reduction_route_chronology_indexed(
                            &crate::problem_v7::LiveNativeReductionRouteChronologyRequest {
                                field_prefix: &field,
                                snap,
                                artifacts: art_store,
                                native,
                                route,
                                acceptance_id: est_acc_id,
                                approving_assignment_id: asg_id,
                                approving_invocation_id: inv_id,
                                indexes: parent_indexes,
                            },
                            &mut shared_chronology_memo,
                        )?;
                    stats.parent_link_scans += delta.link_scans;
                    stats.parent_review_record_scans += delta.review_record_scans;
                    stats.parent_assignment_supersession_scans +=
                        delta.assignment_supersession_scans;
                    stats.parent_subject_record_scans += delta.subject_record_scans;
                }
            }
        }
        stats.lifecycle.chronology_candidate_scans += shared_chronology_memo.candidate_scans;
        stats.lifecycle.chronology_adv_auth_calls += shared_chronology_memo.adv_auth_calls;
        stats.lifecycle.chronology_scope_resolutions += shared_chronology_memo.scope_resolutions;
        stats.lifecycle.chronology_scope_index_membership_checks +=
            shared_chronology_memo.scope_index_membership_checks;
        stats.lifecycle.lifecycle_event_scans += shared_chronology_memo.event_scans;
        stats.lifecycle.review_record_scans += shared_chronology_memo.review_record_scans;
    }
    Ok(stats)
}

fn validate_solver_attempt_outcome_evidence(
    snap: &StoreSnapshot,
    artifacts: Option<&ArtifactStore>,
    native: &Value,
    outcomes: &Map<String, Value>,
) -> CoreResult<()> {
    let acceptances = native
        .get("acceptances")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let root_ob = native["contract"]
        .get("root_obligation")
        .and_then(Value::as_str)
        .unwrap_or("obligation-000001");
    validate_unresolved_outcomes(outcomes)?;
    let mut shared_budget =
        crate::math_search::WitnessWorkBudget::new(crate::math_search::MAX_WITNESS_WORK_UNITS);
    for (field_name, expect_non_root) in [("footholds", false), ("obstructions", true)] {
        let items = parse_strict_outcome_array(outcomes, field_name)?;
        for (idx, item) in items.iter().enumerate() {
            let item_ctx = format!("solver outcomes.{field_name}[{idx}]");
            let item_obj = item.as_object().ok_or_else(|| {
                CoreError::Validation(format!(
                    "outcomes_invalid: outcomes.{field_name}[{idx}] must be an object"
                ))
            })?;
            let _ = require_outcome_non_empty_str(item_obj, "claim", &item_ctx)?;
            if expect_non_root {
                let _ = require_outcome_non_empty_str(item_obj, "scope", &item_ctx)?;
            }
            let ev_obj = item_obj
                .get("evidence")
                .and_then(Value::as_object)
                .ok_or_else(|| {
                    CoreError::Validation(format!(
                        "outcomes_invalid: {item_ctx} requires an 'evidence' object"
                    ))
                })?;
            let ev_kind =
                require_outcome_non_empty_str(ev_obj, "kind", &format!("{item_ctx}.evidence"))?;
            if ev_kind != "acceptance" {
                return Err(CoreError::Validation(format!(
                    "outcomes_invalid: {item_ctx}.evidence.kind must be 'acceptance' for solver attempts (got '{ev_kind}')"
                )));
            }
            if ev_obj.contains_key("reading_id") || ev_obj.contains_key("version_id") {
                return Err(CoreError::Validation(format!(
                    "outcomes_invalid: {item_ctx}.evidence for kind 'acceptance' must not include reading fields"
                )));
            }
            let acc_id = require_outcome_non_empty_str(
                ev_obj,
                "acceptance_id",
                &format!("{item_ctx}.evidence"),
            )?;
            let matched = acceptances.iter().find(|a| {
                a.get("id").and_then(Value::as_str) == Some(acc_id)
                    && a.get("status").and_then(Value::as_str) == Some("accepted")
                    && if expect_non_root {
                        a.get("obligation_id").and_then(Value::as_str) != Some(root_ob)
                            && matches!(
                                a.get("outcome").and_then(Value::as_str),
                                Some("obstruction" | "counterexample")
                            )
                    } else {
                        matches!(
                            a.get("outcome").and_then(Value::as_str),
                            Some("proof" | "reduction")
                        )
                    }
            });
            if matched.is_none() {
                return Err(CoreError::Validation(if expect_non_root {
                    format!(
                        "problem_attempt_evidence_missing: obstruction acceptance '{acc_id}' must be an accepted non-root obstruction or counterexample"
                    )
                } else {
                    format!(
                        "problem_attempt_evidence_missing: foothold acceptance '{acc_id}' must be an accepted proof or reduction"
                    )
                }));
            }
            let art_store = artifacts.ok_or_else(|| {
                CoreError::Validation(format!(
                    "native_review_artifacts_missing: {item_ctx} requires artifact store for live review lineage authentication"
                ))
            })?;
            crate::problem_v7::authenticate_delivered_native_acceptance_closure_with_budget(
                &item_ctx,
                snap,
                art_store,
                native,
                acc_id,
                false,
                &mut shared_budget,
            )
            .map_err(|e| {
                CoreError::Validation(if expect_non_root {
                    format!(
                        "problem_attempt_evidence_missing: obstruction acceptance '{acc_id}' failed strict validation or review authentication: {e}"
                    )
                } else {
                    format!(
                        "problem_attempt_evidence_missing: foothold acceptance '{acc_id}' failed strict validation or review authentication: {e}"
                    )
                })
            })?;
        }
    }
    Ok(())
}

fn is_native_attempt_resolved_for_statement(
    snap: &StoreSnapshot,
    native: &Value,
    stmt: &Value,
) -> CoreResult<bool> {
    Ok(check_native_resolution_assumptions_for_statement(snap, native, stmt)?.0)
}

pub fn record_problem_attempt(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    record_problem_attempt_in_verifier_dir(workspace, payload, expected_revision, request_id, None)
}

pub fn record_problem_attempt_in_verifier_dir(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
    verifier_dir_opt: Option<&Path>,
) -> CoreResult<Value> {
    let obj = require_obj(&payload, "problem attempt payload")?;
    let id = require_str(obj, "id")?.to_string();
    let statement_id = require_str(obj, "statement_id")?.to_string();
    let kind = require_enum(obj, "kind", &["solver", "literature"])?;
    let caller_provenance = obj
        .get("authoring_provenance")
        .filter(|v| !v.is_null())
        .map(validate_authoring_provenance)
        .transpose()?;
    if has_local_unattested_standing(obj) {
        return Err(CoreError::Validation(
            LOCAL_UNATTESTED_REVIEW_REFUSED_ERR_MSG.into(),
        ));
    }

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
    let mut stored_obj = obj.clone();
    strip_native_attempt_summary_fields(&mut stored_obj);
    stored_obj.remove("authoring_provenance");
    let mut resolved_provenance = caller_provenance;
    if kind == "solver" {
        let solver = require_obj(&obj["solver"], "solver")?;
        if has_local_unattested_standing(solver) {
            return Err(CoreError::Validation(
                LOCAL_UNATTESTED_REVIEW_REFUSED_ERR_MSG.into(),
            ));
        }
        let digest = require_str(solver, "native_attempt_digest")?;
        validate_sha256_hex(digest)?;
        let _ = require_str(solver, "applicability")?;
        let native = snap.get_record("native_attempt", digest).ok_or_else(|| {
            CoreError::Validation(format!(
                "problem_attempt_unbound: native_attempt '{digest}' not found in store"
            ))
        })?;
        let acceptances = native
            .get("acceptances")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let has_native_unattested = native
            .as_object()
            .is_some_and(has_local_unattested_standing)
            || acceptances.iter().any(|acc| {
                acc.get("status").and_then(Value::as_str) == Some("accepted")
                    && acc.as_object().is_some_and(has_local_unattested_standing)
            });
        if has_native_unattested {
            return Err(CoreError::Validation(
                LOCAL_UNATTESTED_REVIEW_REFUSED_ERR_MSG.into(),
            ));
        }
        let is_v2_native = crate::math_search::is_v2_delivered_native_summary(native);
        if is_v2_native {
            let _ = crate::problem_v7::validate_v2_native_attempt_current_pointer(
                &snap, native, digest,
            )?;
        } else {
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
        let artifacts = store.build_artifact_store();
        validate_native_lean_acceptance_formal_targets(
            &snap,
            Some(&artifacts),
            native,
            Some(digest),
            verifier_dir_opt,
        )?;
        let (effective_resolved, assumption_mismatch_reason) =
            check_native_resolution_assumptions_for_statement(&snap, native, &current)?;
        if resolved && let Some(reason) = assumption_mismatch_reason {
            return Err(CoreError::Validation(format!(
                "problem_attempt_assumption_mismatch: {reason}"
            )));
        }
        if resolved != effective_resolved {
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
        validate_solver_attempt_outcome_evidence(&snap, Some(&artifacts), native, outcomes)?;
        let native_provenance = native
            .get("authoring_provenance")
            .filter(|v| !v.is_null())
            .map(validate_authoring_provenance)
            .transpose()?;
        let contract_provenance = native
            .pointer("/contract/authoring_provenance")
            .filter(|v| !v.is_null())
            .map(validate_authoring_provenance)
            .transpose()?;
        let mut combined_provenance: Option<Vec<ModelLineage>> = None;
        for source in [native_provenance, contract_provenance, resolved_provenance]
            .into_iter()
            .flatten()
        {
            combined_provenance = Some(match combined_provenance {
                Some(existing) => merge_authoring_provenance_lineages(&existing, &source),
                None => merge_authoring_provenance_lineages(&source, &[]),
            });
        }
        resolved_provenance = combined_provenance;
        for field in NATIVE_ATTEMPT_SUMMARY_FIELDS {
            if let Some(native_val) = native.get(*field).filter(|v| !v.is_null()) {
                stored_obj.insert((*field).to_string(), native_val.clone());
            }
        }
    } else if kind == "literature" {
        let lit = require_obj(&obj["literature"], "literature")?;
        let mut lit_errors: Vec<String> = Vec::new();
        let mut valid_lit_readings: BTreeSet<(String, String)> = BTreeSet::new();
        if lit
            .get("description")
            .and_then(Value::as_str)
            .is_none_or(|s| s.trim().is_empty())
        {
            lit_errors.push("missing or empty string field 'description'".into());
        }
        match lit.get("readings").and_then(Value::as_array) {
            None => lit_errors.push("literature.readings must be a non-empty array".into()),
            Some(readings) if readings.is_empty() => {
                lit_errors.push("literature.readings must be a non-empty array".into());
            }
            Some(readings) => {
                for (idx, r) in readings.iter().enumerate() {
                    let Some(robj) = r.as_object() else {
                        lit_errors.push(format!(
                            "literature.readings[{idx}] must be a JSON object with 'reading_id' and 'version_id'"
                        ));
                        continue;
                    };
                    let rid = robj
                        .get("reading_id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    let vid = robj
                        .get("version_id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    if rid.is_none() {
                        lit_errors.push(format!(
                            "literature.readings[{idx}] missing or empty string field 'reading_id'"
                        ));
                    }
                    if vid.is_none() {
                        lit_errors.push(format!(
                            "literature.readings[{idx}] missing or empty string field 'version_id'"
                        ));
                    }
                    if let (Some(rid), Some(vid)) = (rid, vid) {
                        match snap.get_record("reading", rid) {
                            None => lit_errors.push(format!(
                                "unknown reading '{rid}' in literature.readings[{idx}]"
                            )),
                            Some(stored) => {
                                if stored.get("depth").and_then(Value::as_str) != Some("fulltext")
                                    || stored.get("version_id").and_then(Value::as_str) != Some(vid)
                                {
                                    lit_errors.push(format!(
                                        "literature attempt reading '{rid}' must be a fulltext reading for '{vid}'"
                                    ));
                                } else {
                                    valid_lit_readings.insert((vid.to_string(), rid.to_string()));
                                }
                            }
                        }
                    }
                }
            }
        }
        if !lit_errors.is_empty() {
            return Err(CoreError::Validation(lit_errors.join("; ")));
        }
        validate_unresolved_outcomes(outcomes)?;
        for (field_name, require_scope) in [("footholds", false), ("obstructions", true)] {
            let items = parse_strict_outcome_array(outcomes, field_name)?;
            for (idx, item) in items.iter().enumerate() {
                let item_ctx = format!("literature outcomes.{field_name}[{idx}]");
                let item_obj = item.as_object().ok_or_else(|| {
                    CoreError::Validation(format!(
                        "outcomes_invalid: outcomes.{field_name}[{idx}] must be an object"
                    ))
                })?;
                let _ = require_outcome_non_empty_str(item_obj, "claim", &item_ctx)?;
                if require_scope {
                    let _ = require_outcome_non_empty_str(item_obj, "scope", &item_ctx)?;
                }
                let ev_obj = item_obj
                    .get("evidence")
                    .and_then(Value::as_object)
                    .ok_or_else(|| {
                        CoreError::Validation(format!(
                            "outcomes_invalid: {item_ctx} requires an 'evidence' object"
                        ))
                    })?;
                let ev_kind =
                    require_outcome_non_empty_str(ev_obj, "kind", &format!("{item_ctx}.evidence"))?;
                if ev_kind != "reading" {
                    return Err(CoreError::Validation(format!(
                        "outcomes_invalid: {item_ctx}.evidence.kind must be 'reading' for literature attempts (got '{ev_kind}')"
                    )));
                }
                if ev_obj.contains_key("acceptance_id") {
                    return Err(CoreError::Validation(format!(
                        "outcomes_invalid: {item_ctx}.evidence for kind 'reading' must not include acceptance_id"
                    )));
                }
                let vid = require_outcome_non_empty_str(
                    ev_obj,
                    "version_id",
                    &format!("{item_ctx}.evidence"),
                )?;
                let rid = require_outcome_non_empty_str(
                    ev_obj,
                    "reading_id",
                    &format!("{item_ctx}.evidence"),
                )?;
                if !valid_lit_readings.contains(&(vid.to_string(), rid.to_string())) {
                    return Err(CoreError::Validation(format!(
                        "problem_attempt_evidence_missing: literature {field_name} reading '{rid}' for version '{vid}' is not bound in literature.readings"
                    )));
                }
            }
        }
    }

    if let Some(lineages) = resolved_provenance {
        stored_obj.insert(
            "authoring_provenance".into(),
            format_authoring_provenance_value(&lineages),
        );
    }
    let stored = Value::Object(stored_obj);
    let mut sanitized_payload = payload;
    if let Some(payload_obj) = sanitized_payload.as_object_mut() {
        strip_native_attempt_summary_fields(payload_obj);
    }
    store.mutate(
        "problem.attempt",
        sanitized_payload,
        expected_revision,
        request_id,
        |tx| {
            put_immutable_record(tx, "problem_attempt", &id, stored.clone())?;
            Ok(stored)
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

struct ValidatedAccountIds {
    all_ids: BTreeSet<String>,
    admissible_entry_ids: BTreeSet<String>,
    expected_rel_ids: BTreeSet<String>,
    none_answer_id: Option<String>,
}

fn validate_accounts_v2(
    accounts: &Map<String, Value>,
    neighbours: &[String],
    require_replacement_evidence: bool,
) -> CoreResult<ValidatedAccountIds> {
    for req in REQUIRED_ACCOUNT_SECTIONS {
        if !accounts.contains_key(*req) {
            return Err(CoreError::Validation(format!(
                "accounts missing required section '{req}'"
            )));
        }
    }
    let answer = require_obj(&accounts["answer"], "accounts.answer")?;
    let ans_status = require_enum_at(
        answer,
        "status",
        &["none", "forecast", "conjectured"],
        "accounts.answer.status",
    )?;
    let answer_id = answer
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let mut all_ids = BTreeSet::new();
    let mut none_answer_id = None;
    if let Some(aid) = answer_id {
        if aid == "statement" {
            return Err(CoreError::Validation(
                "problem_account_id_conflict: invalid or duplicate account entry id 'statement'"
                    .into(),
            ));
        }
        if ans_status == "none" {
            none_answer_id = Some(aid);
        } else {
            all_ids.insert(aid);
        }
    }
    let ans_ev = accounts["answer_evidence"]
        .as_array()
        .ok_or_else(|| CoreError::Validation("accounts.answer_evidence must be an array".into()))?;
    for (idx, entry) in ans_ev.iter().enumerate() {
        let item_path = format!("accounts.answer_evidence[{idx}]");
        let eobj = require_obj(entry, &item_path)?;
        if eobj.get("direction").is_some_and(|v| !v.is_null()) {
            let dir_path = format!("{item_path}.direction");
            let _ = require_str_at(eobj, "direction", &dir_path)?;
        }
    }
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
    for (idx, a) in alts.iter().enumerate() {
        let item_path = format!("accounts.alternatives[{idx}]");
        let role_path = format!("{item_path}.role");
        let aobj = require_obj(a, &item_path)?;
        let _ = require_enum_at(aobj, "role", ALTERNATIVE_ROLES, &role_path)?;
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
    for (idx, s) in strengths.iter().enumerate() {
        let item_path = format!("accounts.strength[{idx}]");
        let head_path = format!("{item_path}.head");
        let sobj = require_obj(s, &item_path)?;
        heads.insert(require_enum_at(sobj, "head", STRENGTH_HEADS, &head_path)?);
    }
    if heads.len() != STRENGTH_HEADS.len() {
        return Err(CoreError::Validation(
            "accounts.strength must include all four heads: range_of_instances, constants, exponents, exactness".into(),
        ));
    }

    let mut expected_rel_ids = BTreeSet::new();
    let mut admissible_entry_ids = BTreeSet::new();
    let mut edges: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (sec_name, sec_val) in accounts {
        let Some(arr) = sec_val.as_array() else {
            continue;
        };
        for (idx, item) in arr.iter().enumerate() {
            let Some(iobj) = item.as_object() else {
                continue;
            };
            if let Some(eid) = iobj.get("id").and_then(Value::as_str) {
                if eid == "statement"
                    || none_answer_id.as_deref() == Some(eid)
                    || !all_ids.insert(eid.to_string())
                {
                    return Err(CoreError::Validation(format!(
                        "problem_account_id_conflict: invalid or duplicate account entry id '{eid}'"
                    )));
                }
                if iobj
                    .get("evidence")
                    .and_then(Value::as_array)
                    .is_some_and(|ev| !ev.is_empty() && ev.iter().all(is_admissible_evidence_entry))
                {
                    admissible_entry_ids.insert(eid.to_string());
                }
                if sec_name == "relations" {
                    let rel_path = format!("accounts.relations[{idx}]");
                    let standing_path = format!("{rel_path}.standing");
                    let _ = resolve_relation_kind(iobj, &rel_path)?;
                    let standing = require_enum_at(
                        iobj,
                        "standing",
                        &["established", "expected"],
                        &standing_path,
                    )?;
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
    let replacement_entries = accounts.get("replacement").and_then(Value::as_array);
    if !refuted.is_empty()
        || (require_replacement_evidence && replacement_entries.is_some_and(|a| !a.is_empty()))
    {
        let replacements = replacement_entries
            .filter(|a| a.len() >= refuted.len())
            .ok_or_else(|| {
                CoreError::Validation(
                    "every refuted_conjectures entry requires a matching replacement entry backed by admissible evidence".into(),
                )
            })?;
        for (rep_idx, rep) in replacements.iter().enumerate() {
            let robj = require_obj(rep, &format!("replacement[{rep_idx}]"))?;
            let mut has_inline_evidence = false;
            if let Some(ev_val) = robj.get("evidence").filter(|v| !v.is_null()) {
                let ev = ev_val.as_array().ok_or_else(|| {
                    CoreError::Validation(format!(
                        "replacement[{rep_idx}].evidence must be an array"
                    ))
                })?;
                if !ev.is_empty() {
                    for (ev_idx, entry) in ev.iter().enumerate() {
                        if let Some(reason) = explain_inadmissible_evidence_entry(entry, ev_idx) {
                            return Err(CoreError::Validation(format!(
                                "replacement[{rep_idx}].evidence[{ev_idx}] is inadmissible: {reason}"
                            )));
                        }
                    }
                    has_inline_evidence = true;
                }
            }
            let mut has_cited_evidence = false;
            if let Some(ids_val) = robj.get("evidence_ids").filter(|v| !v.is_null()) {
                let ids = ids_val.as_array().ok_or_else(|| {
                    CoreError::Validation(format!(
                        "replacement[{rep_idx}].evidence_ids must be an array"
                    ))
                })?;
                if !ids.is_empty() {
                    let mut invalid_reasons = Vec::new();
                    for (id_idx, id_val) in ids.iter().enumerate() {
                        match id_val.as_str() {
                            Some(s) if admissible_entry_ids.contains(s) => {}
                            Some(s) if all_ids.contains(s) => invalid_reasons.push(format!(
                                "replacement[{rep_idx}].evidence_ids[{id_idx}] '{s}' does not carry admissible evidence"
                            )),
                            Some(s) => invalid_reasons.push(format!(
                                "replacement[{rep_idx}].evidence_ids[{id_idx}] references unknown account entry '{s}'"
                            )),
                            None => invalid_reasons.push(format!(
                                "replacement[{rep_idx}].evidence_ids[{id_idx}] must be a non-empty string"
                            )),
                        }
                    }
                    if !invalid_reasons.is_empty() {
                        return Err(CoreError::Validation(invalid_reasons.join("; ")));
                    }
                    has_cited_evidence = true;
                }
            }
            if !has_inline_evidence && !has_cited_evidence {
                return Err(CoreError::Validation(format!(
                    "replacement[{rep_idx}] requires non-empty admissible 'evidence' (reading, computation, result, or matching record ref) or 'evidence_ids' referencing admissible account entries"
                )));
            }
        }
    }
    Ok(ValidatedAccountIds {
        all_ids,
        admissible_entry_ids,
        expected_rel_ids,
        none_answer_id,
    })
}

fn validate_value_section(
    name: &str,
    section: &Value,
    min_utf16: usize,
    max_utf16: usize,
    validated_accounts: &ValidatedAccountIds,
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
        let para_path = format!("{name}[{idx}]");
        let pobj = require_obj(p, &para_path)?;
        let text = require_str_at(pobj, "text", &format!("{para_path}.text"))?;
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
        for (ev_idx, e) in evs.iter().enumerate() {
            let ev_path = format!("{para_path}.evidence[{ev_idx}]");
            let eobj = require_obj(e, &ev_path)?;
            match eobj.get("kind").and_then(Value::as_str) {
                Some("account") => {
                    let aid = require_str_at(eobj, "id", &format!("{ev_path}.id"))?;
                    if validated_accounts.none_answer_id.as_deref() == Some(aid) {
                        return Err(CoreError::Validation(format!(
                            "{name}[{idx}] cites account entry '{aid}', which is unavailable while accounts.answer.status is 'none' (cite concrete answer_evidence entries or set accounts.answer.status to 'forecast' or 'conjectured')"
                        )));
                    }
                    if !validated_accounts.all_ids.contains(aid) {
                        return Err(CoreError::Validation(format!(
                            "{name}[{idx}] cites unknown account entry '{aid}'"
                        )));
                    }
                    if !validated_accounts.expected_rel_ids.contains(aid) {
                        all_expected = false;
                    }
                }
                Some("reading") if field_fact => {
                    let _ = require_str_at(eobj, "version_id", &format!("{ev_path}.version_id"))?;
                    let _ = require_str_at(eobj, "reading_id", &format!("{ev_path}.reading_id"))?;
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

struct ValidatedV7ValueFields {
    auxiliary_claims: Value,
    classical_contrast: Value,
    scarcity_ground: Value,
    community_size: Value,
    origin_mode: Option<Value>,
    forming_call_ids: Value,
}

fn serialize_validated_v7_field<T: serde::Serialize>(field: &str, value: &T) -> CoreResult<Value> {
    serde_json::to_value(value).map_err(|err| {
        CoreError::Validation(format!("failed to serialize validated '{field}': {err}"))
    })
}

pub(crate) fn collect_latest_form_outcomes(
    form_outcomes: &BTreeMap<String, Value>,
    events: &[StoreEvent],
) -> BTreeMap<String, Value> {
    let logged_keys: BTreeSet<&str> = events
        .iter()
        .flat_map(|ev| ev.changes.iter())
        .filter(|ch| ch.kind == "form_outcome")
        .map(|ch| ch.key.as_str())
        .collect();
    let mut latest: BTreeMap<String, Value> = BTreeMap::new();
    let mut record_if_form = |val: &Value| {
        if val
            .get("target")
            .and_then(|t| t.get("kind"))
            .and_then(Value::as_str)
            == Some("form")
            && let Some(fid) = val
                .get("form_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            latest.insert(fid.to_string(), val.clone());
        }
    };
    let mut unlogged: Vec<(&str, &Value)> = form_outcomes
        .iter()
        .filter(|(key, _)| !logged_keys.contains(key.as_str()))
        .map(|(key, val)| (key.as_str(), val))
        .collect();
    unlogged.sort_by(|(ka, va), (kb, vb)| {
        let ra = va
            .get("recorded_revision")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let rb = vb
            .get("recorded_revision")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        (ra, ka).cmp(&(rb, kb))
    });
    for (_, val) in unlogged {
        record_if_form(val);
    }
    for ev in events {
        for ch in &ev.changes {
            if ch.kind == "form_outcome" {
                record_if_form(&ch.value);
            }
        }
    }
    latest
}

fn parse_optional_replacement_target_id(
    robj: &Map<String, Value>,
    field: &str,
    idx: usize,
) -> CoreResult<Option<String>> {
    match robj.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Err(CoreError::Validation(format!(
                    "problem_replacement_bijection_invalid: accounts.replacement[{idx}].{field} must be a non-empty string when provided"
                )))
            } else {
                Ok(Some(trimmed.to_string()))
            }
        }
        Some(_) => Err(CoreError::Validation(format!(
            "problem_replacement_bijection_invalid: accounts.replacement[{idx}].{field} must be a non-empty string when provided"
        ))),
    }
}

fn ensure_target_set_matches(
    field: &str,
    expected: &BTreeSet<String>,
    seen: &BTreeSet<String>,
) -> CoreResult<()> {
    if expected == seen {
        return Ok(());
    }
    let missing: Vec<&str> = expected.difference(seen).map(String::as_str).collect();
    let unexpected: Vec<&str> = seen.difference(expected).map(String::as_str).collect();
    Err(CoreError::Validation(format!(
        "problem_replacement_bijection_invalid: replacement '{field}' targets mismatch (missing: {missing:?}, unexpected: {unexpected:?})"
    )))
}

fn validate_v7_replacement_bijection(
    snap: &StoreSnapshot,
    accounts: &Map<String, Value>,
) -> CoreResult<()> {
    let refuted = accounts
        .get("refuted_conjectures")
        .and_then(Value::as_array)
        .ok_or_else(|| CoreError::Validation("refuted_conjectures must be an array".into()))?;
    let mut expected_refuted_ids = BTreeSet::new();
    for (idx, item) in refuted.iter().enumerate() {
        let robj = require_obj(item, &format!("accounts.refuted_conjectures[{idx}]"))?;
        let rid = require_str_at(
            robj,
            "id",
            &format!("accounts.refuted_conjectures[{idx}].id"),
        )?;
        if !expected_refuted_ids.insert(rid.to_string()) {
            return Err(CoreError::Validation(format!(
                "problem_replacement_bijection_invalid: duplicate accounts.refuted_conjectures id '{rid}'"
            )));
        }
    }

    let latest_outcomes =
        collect_latest_form_outcomes(&snap.list_kind("form_outcome"), &snap.events);
    let mut expected_form_ids = BTreeSet::new();
    if let Some(forming_calls) = snap.records.get("forming_call") {
        for stored in forming_calls.values() {
            let Some(forms) = stored.value.get("forms").and_then(Value::as_array) else {
                continue;
            };
            for form in forms {
                let is_expected_stmt = form
                    .get("purpose")
                    .and_then(|p| p.get("kind"))
                    .and_then(Value::as_str)
                    == Some("expected_statement");
                if !is_expected_stmt {
                    continue;
                }
                if let Some(fid) = form
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    && latest_outcomes
                        .get(fid)
                        .and_then(|out| out.get("standing"))
                        .and_then(Value::as_str)
                        == Some("refuted")
                {
                    expected_form_ids.insert(fid.to_string());
                }
            }
        }
    }

    let replacements: &[Value] = match accounts.get("replacement") {
        None | Some(Value::Null) => &[],
        Some(Value::Array(arr)) => arr.as_slice(),
        Some(_) => {
            return Err(CoreError::Validation(
                "problem_replacement_bijection_invalid: accounts.replacement must be an array"
                    .into(),
            ));
        }
    };

    let mut seen_refuted_ids = BTreeSet::new();
    let mut seen_form_ids = BTreeSet::new();
    for (idx, rep) in replacements.iter().enumerate() {
        let robj = rep.as_object().ok_or_else(|| {
            CoreError::Validation(format!(
                "problem_replacement_bijection_invalid: accounts.replacement[{idx}] must be a JSON object"
            ))
        })?;
        let refuted_id = parse_optional_replacement_target_id(robj, "refuted_id", idx)?;
        let form_id = parse_optional_replacement_target_id(robj, "form_id", idx)?;
        match (refuted_id, form_id) {
            (Some(rid), None) => {
                if !seen_refuted_ids.insert(rid.clone()) {
                    return Err(CoreError::Validation(format!(
                        "problem_replacement_bijection_invalid: duplicate replacement refuted_id '{rid}'"
                    )));
                }
            }
            (None, Some(fid)) => {
                if !seen_form_ids.insert(fid.clone()) {
                    return Err(CoreError::Validation(format!(
                        "problem_replacement_bijection_invalid: duplicate replacement form_id '{fid}'"
                    )));
                }
            }
            (Some(_), Some(_)) => {
                return Err(CoreError::Validation(format!(
                    "problem_replacement_bijection_invalid: accounts.replacement[{idx}] must set exactly one of 'refuted_id' or 'form_id', not both"
                )));
            }
            (None, None) => {
                return Err(CoreError::Validation(format!(
                    "problem_replacement_bijection_invalid: accounts.replacement[{idx}] must set exactly one of 'refuted_id' or 'form_id'"
                )));
            }
        }
    }

    ensure_target_set_matches("refuted_id", &expected_refuted_ids, &seen_refuted_ids)?;
    ensure_target_set_matches("form_id", &expected_form_ids, &seen_form_ids)?;
    Ok(())
}

fn format_collected_validation_errors(mut errors: Vec<String>) -> CoreError {
    if errors.len() == 1 {
        return CoreError::Validation(errors.remove(0));
    }
    CoreError::Validation(format!(
        "{} validation errors in problem value:\n- {}",
        errors.len(),
        errors.join("\n- ")
    ))
}

fn validate_v7_value_fields(
    snap: &StoreSnapshot,
    artifacts: &ArtifactStore,
    obj: &Map<String, Value>,
    validated_accounts: &ValidatedAccountIds,
    verifier_dir_opt: Option<&Path>,
) -> Result<ValidatedV7ValueFields, Vec<String>> {
    let mut errors = Vec::new();
    let require_field = |field: &str| -> CoreResult<&Value> {
        obj.get(field).ok_or_else(|| {
            CoreError::Validation(format!(
                "problem_v7_field_missing: problem value requires '{field}' under {PROBLEM_REVIEW_PROTOCOL_V7}"
            ))
        })
    };
    let auxiliary_claims = match require_field("auxiliary_claims").and_then(|raw| {
        validate_auxiliary_claims_in_verifier_dir(raw, snap, artifacts, verifier_dir_opt)
    }) {
        Ok(val) => Some(val),
        Err(err) => {
            errors.push(err.to_string());
            None
        }
    };
    let classical_contrast = match require_field("classical_contrast").and_then(|raw| {
        validate_classical_contrast(raw, &validated_accounts.all_ids, snap, artifacts)
    }) {
        Ok(val) => Some(val),
        Err(err) => {
            errors.push(err.to_string());
            None
        }
    };
    let scarcity_ground = match require_field("scarcity_ground").and_then(|raw| {
        validate_scarcity_ground_with_known(
            raw,
            &validated_accounts.admissible_entry_ids,
            Some(&validated_accounts.all_ids),
        )
    }) {
        Ok(val) => Some(val),
        Err(err) => {
            errors.push(err.to_string());
            None
        }
    };
    let community_size = match require_field("community_size")
        .and_then(|raw| validate_community_size(raw, "community_size"))
    {
        Ok(val) => Some(val),
        Err(err) => {
            errors.push(err.to_string());
            None
        }
    };
    let origin_mode = match validate_optional_origin_mode(obj.get("origin_mode")) {
        Ok(val) => Some(val),
        Err(err) => {
            errors.push(err.to_string());
            None
        }
    };

    let forming_ids = match obj
        .get("forming_call_ids")
        .filter(|v| !v.is_null())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "problem_value_forming_call_ids_required: problem value requires explicit 'forming_call_ids' array under {PROBLEM_REVIEW_PROTOCOL_V7}"
            ))
        })
        .and_then(|raw| {
            parse_unique_non_empty_string_array(
                raw,
                "forming_call_ids",
                Some("problem_value_forming_call_ids_required"),
            )
        }) {
        Ok(ids) => {
            let forming_calls = snap.records.get("forming_call");
            for fid in &ids {
                if !forming_calls.is_some_and(|calls| calls.contains_key(fid)) {
                    errors.push(format!("unknown forming_call '{fid}'"));
                }
            }
            Some(ids)
        }
        Err(err) => {
            errors.push(err.to_string());
            None
        }
    };

    if !errors.is_empty() {
        return Err(errors);
    }
    let (
        Some(auxiliary_claims),
        Some(classical_contrast),
        Some(scarcity_ground),
        Some(community_size),
        Some(origin_mode),
        Some(forming_ids),
    ) = (
        auxiliary_claims,
        classical_contrast,
        scarcity_ground,
        community_size,
        origin_mode,
        forming_ids,
    )
    else {
        return Err(vec!["invalid v7 problem value fields".into()]);
    };

    let serialize = |res: CoreResult<Value>| res.map_err(|err| vec![err.to_string()]);
    let serialized_origin = match origin_mode.as_ref() {
        Some(mode) => Some(serialize(serialize_validated_v7_field(
            "origin_mode",
            mode,
        ))?),
        None => None,
    };
    Ok(ValidatedV7ValueFields {
        auxiliary_claims: serialize(serialize_validated_v7_field(
            "auxiliary_claims",
            &auxiliary_claims,
        ))?,
        classical_contrast: serialize(serialize_validated_v7_field(
            "classical_contrast",
            &classical_contrast,
        ))?,
        scarcity_ground: serialize(serialize_validated_v7_field(
            "scarcity_ground",
            &scarcity_ground,
        ))?,
        community_size: serialize(serialize_validated_v7_field(
            "community_size",
            &community_size,
        ))?,
        origin_mode: serialized_origin,
        forming_call_ids: json!(forming_ids),
    })
}

fn select_forming_calls_by_id<'a>(
    all_calls: &'a BTreeMap<String, Value>,
    ids: &[String],
) -> CoreResult<Vec<&'a Value>> {
    ids.iter()
        .map(|fid| {
            all_calls
                .get(fid)
                .ok_or_else(|| CoreError::Validation(format!("unknown forming_call '{fid}'")))
        })
        .collect()
}

fn resolve_forming_evidence_for_value(
    src: &RecordSource<'_>,
    artifacts: &ArtifactStore,
    obj: &Map<String, Value>,
) -> CoreResult<Value> {
    let all_calls = src.list_kind("forming_call");
    let selected: Vec<&Value> = if obj.get("forming_call_ids").is_some_and(|v| !v.is_null()) {
        let ids = parse_non_empty_string_array(obj, "forming_call_ids", true)?;
        select_forming_calls_by_id(&all_calls, &ids)?
    } else {
        all_calls.values().collect()
    };
    collect_and_verify_forming_evidence_in_source(src, artifacts, &selected)
}

fn validate_problem_value_payload(
    snap: &StoreSnapshot,
    artifacts: &ArtifactStore,
    payload: &Value,
    verifier_dir_opt: Option<&Path>,
) -> CoreResult<(
    String,
    Value,
    Option<ValidatedV7ValueFields>,
    Option<ValidatedV8ValueFields>,
)> {
    let src = RecordSource::Snapshot(snap);
    let obj = require_obj(payload, "problem value payload")?;
    let id = require_str(obj, "id")?.to_string();
    let statement_id = require_str(obj, "statement_id")?.to_string();
    let accounts = require_obj(
        obj.get("accounts")
            .ok_or_else(|| CoreError::Validation("problem value requires 'accounts'".into()))?,
        "accounts",
    )?;
    let meta = src.get_record("problem_meta", "workspace");
    let has_v7_contracts = meta.is_some_and(has_meta_v7_contracts);
    let is_v8 = meta.is_some_and(is_meta_problem_review_v8);
    if let Some(meta) = meta
        && is_problem_review_v6_or_later(meta)
    {
        let proto = extract_review_protocol(meta).unwrap_or(PROBLEM_REVIEW_PROTOCOL_V6);
        for field in V6_VALUE_FIELDS {
            if !has_non_empty_field(obj, field) {
                return Err(CoreError::Validation(format!(
                    "problem_v6_field_missing: problem value requires non-empty '{field}' under {proto}"
                )));
            }
        }
    }
    let stmt = find_current_statement_in_source(&src).ok_or_else(|| {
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
    let mut errors = Vec::new();
    if has_v7_contracts
        && accounts
            .get("refuted_conjectures")
            .is_some_and(Value::is_array)
        && let Err(err) = validate_v7_replacement_bijection(snap, accounts)
    {
        errors.push(err.to_string());
    }
    let validated_accounts = match validate_accounts_v2(accounts, &neighbours, has_v7_contracts) {
        Ok(acc) => acc,
        Err(err) => {
            errors.push(err.to_string());
            return Err(format_collected_validation_errors(errors));
        }
    };

    for (sec_name, min_len, max_len) in [
        ("motivation", 100, 10_000),
        ("current_state", 100, 10_000),
        ("changes_if_resolved", 100, 5_000),
    ] {
        if let Err(err) = validate_value_section(
            sec_name,
            obj.get(sec_name).unwrap_or(&Value::Null),
            min_len,
            max_len,
            &validated_accounts,
        ) {
            errors.push(err.to_string());
        }
    }
    let v7_fields = if has_v7_contracts {
        match validate_v7_value_fields(snap, artifacts, obj, &validated_accounts, verifier_dir_opt)
        {
            Ok(fields) => Some(fields),
            Err(mut v7_errs) => {
                errors.append(&mut v7_errs);
                None
            }
        }
    } else {
        None
    };
    let v8_fields = if is_v8 {
        match validate_v8_value_fields(
            snap,
            obj,
            &stmt,
            accounts,
            &validated_accounts.all_ids,
            &validated_accounts.admissible_entry_ids,
        ) {
            Ok(fields) => Some(fields),
            Err(mut v8_errs) => {
                errors.append(&mut v8_errs);
                None
            }
        }
    } else {
        None
    };
    let forming_evidence = match resolve_forming_evidence_for_value(&src, artifacts, obj) {
        Ok(ev) => Some(ev),
        Err(err) => {
            errors.push(err.to_string());
            None
        }
    };
    if !errors.is_empty() {
        return Err(format_collected_validation_errors(errors));
    }
    let Some(forming_evidence) = forming_evidence else {
        return Err(CoreError::Validation("invalid forming evidence".into()));
    };
    Ok((id, forming_evidence, v7_fields, v8_fields))
}

pub fn preview_problem_value(workspace: &Path, payload: &Value) -> CoreResult<Value> {
    preview_problem_value_in_verifier_dir(workspace, payload, None)
}

pub fn preview_problem_value_in_verifier_dir(
    workspace: &Path,
    payload: &Value,
    verifier_dir: Option<&Path>,
) -> CoreResult<Value> {
    let store = ResearchStore::open(workspace, false)?;
    let snap = store.load_snapshot()?;
    let artifacts = store.build_artifact_store();
    let (_id, forming_evidence, _v7_fields, _v8_fields) =
        validate_problem_value_payload(&snap, &artifacts, payload, verifier_dir)?;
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
    record_problem_value_in_verifier_dir(workspace, payload, expected_revision, request_id, None)
}

pub fn record_problem_value_in_verifier_dir(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
    verifier_dir: Option<&Path>,
) -> CoreResult<Value> {
    let store = ResearchStore::open(workspace, false)?;
    let artifacts = store.build_artifact_store();
    let payload_for_tx = payload.clone();
    store.mutate(
        "problem.value",
        payload,
        expected_revision,
        request_id,
        |tx| {
            let snap = store.load_snapshot()?;
            let (id, forming_evidence, v7_fields, v8_fields) =
                validate_problem_value_payload(&snap, &artifacts, &payload_for_tx, verifier_dir)?;
            let mut rec = payload_for_tx.as_object().cloned().unwrap_or_default();
            rec.insert("accounts_version".into(), json!(2));
            if let Some(v7) = v7_fields {
                rec.insert("auxiliary_claims".into(), v7.auxiliary_claims);
                rec.insert("classical_contrast".into(), v7.classical_contrast);
                rec.insert("scarcity_ground".into(), v7.scarcity_ground);
                rec.insert("community_size".into(), v7.community_size);
                if let Some(origin_mode) = v7.origin_mode {
                    rec.insert("origin_mode".into(), origin_mode);
                }
                rec.insert("forming_call_ids".into(), v7.forming_call_ids);
            }
            if let Some(v8) = v8_fields {
                rec.insert("formulation_choices".into(), v8.formulation_choices);
                rec.insert("gain_accounting".into(), v8.gain_accounting);
                rec.insert(
                    "non_posting_alternatives".into(),
                    v8.non_posting_alternatives,
                );
                if let Some(reason) = v8.absence_of_substantive_alternative_reason {
                    rec.insert("absence_of_substantive_alternative_reason".into(), reason);
                }
                if let Some(lid) = v8.lineage_id {
                    rec.insert("lineage_id".into(), lid);
                }
            }
            if forming_evidence
                .get("evidence_count")
                .and_then(Value::as_u64)
                .is_some_and(|count| count > 0)
            {
                rec.insert("forming_evidence".into(), forming_evidence);
            } else {
                rec.remove("forming_evidence");
            }
            let stored = Value::Object(rec);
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
        validate_problem_evidence_entries(ev)?;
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
    let mut shortfalls = shortfalls;
    if let Some(meta) = snap.get_record("problem_meta", "workspace")
        && has_meta_v7_contracts(meta)
    {
        let grades_obj = require_obj(grades, "grades")?;
        let _ = validate_v7_naturalness_grade(grades_obj, "grades")?;
        if is_meta_problem_review_v8(meta) {
            let fv = validate_v8_formulation_value_grade(grades_obj, "grades")?;
            let min_fv = match resolve_active_lineage_current_standing(&snap) {
                Some(OriginStanding::ExploratoryNovelConcept) => 1,
                _ => 2,
            };
            if fv < min_fv && !shortfalls.iter().any(|s| s == "formulation_value") {
                shortfalls.push("formulation_value".into());
            }
        }
    }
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
    snap.find_latest_record("problem_openness")
}

fn select_active_stage_reviews<'a>(
    snap: &'a StoreSnapshot,
    vrs: &'a BTreeMap<String, Value>,
    stage: &str,
    required_count: usize,
) -> Vec<(&'a str, &'a Value)> {
    let mut first_seen: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
    for (event_idx, event) in snap.events.iter().enumerate() {
        for (change_idx, change) in event.changes.iter().enumerate() {
            if change.kind == "value_review" {
                first_seen
                    .entry(change.key.as_str())
                    .or_insert((event_idx, change_idx));
            }
        }
    }
    let mut matching: Vec<(&'a str, &'a Value)> = vrs
        .iter()
        .filter(|(_, rv)| rv.get("stage").and_then(Value::as_str) == Some(stage))
        .map(|(id, rv)| (id.as_str(), rv))
        .collect();
    matching.sort_by_key(|(id, _)| (first_seen.get(*id).copied(), *id));
    let start_idx = matching.len().saturating_sub(required_count);
    matching.split_off(start_idx)
}

fn select_active_v8_stage_reviews<'a>(
    snap: &'a StoreSnapshot,
    artifacts: Option<&ArtifactStore>,
    vrs: &'a BTreeMap<String, Value>,
    stage: &str,
    required_count: usize,
) -> Vec<(&'a str, &'a Value)> {
    let mut first_seen: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
    for (event_idx, event) in snap.events.iter().enumerate() {
        for (change_idx, change) in event.changes.iter().enumerate() {
            if change.kind == "value_review" {
                first_seen
                    .entry(change.key.as_str())
                    .or_insert((event_idx, change_idx));
            }
        }
    }
    let expected_digests = if stage == "result" {
        compute_v8_subject_digests_from_snapshot(snap).ok()
    } else if stage == "slate" {
        let candidates = find_current_candidates(snap);
        let carried = snap.list_kind("problem_objection_carry");
        let cand_dig = compute_candidate_set_digest(&candidates).ok();
        let carry_dig = compute_carry_set_digest(&carried).ok();
        let lin_dig = find_active_lineage_from_maps(
            &snap.events,
            &snap.list_kind("problem_lineage"),
            None,
            None,
        )
        .and_then(|(_, rec)| compute_lineage_digest(rec).ok());
        match (cand_dig, carry_dig) {
            (Some(cd), Some(crd)) => Some(compute_v8_slate_subject_digests(
                &cd,
                &crd,
                lin_dig.as_deref(),
            )),
            _ => None,
        }
    } else {
        None
    };
    let mut by_slot: BTreeMap<String, ((usize, usize), &'a str, &'a Value)> = BTreeMap::new();
    for (id, rv) in vrs {
        if rv.get("stage").and_then(Value::as_str) != Some(stage) {
            continue;
        }
        let asg_id = rv
            .get("assignment_id")
            .and_then(Value::as_str)
            .unwrap_or("");
        let asg = snap.get_record("review_assignment", asg_id);
        if matches!(stage, "result" | "slate") {
            let Some(ref expected) = expected_digests else {
                continue;
            };
            let Some(asg_rec) = asg else {
                continue;
            };
            let Some(art_store) = artifacts else {
                continue;
            };
            let Ok(pkt) = load_packet_from_assignment(asg_rec, art_store) else {
                continue;
            };
            if pkt.get("subject_digests") != Some(expected) {
                continue;
            }
        }
        let slot = asg
            .and_then(|rec| rec.get("slot_id"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(asg_id)
            .to_string();
        let pos = first_seen.get(id.as_str()).copied().unwrap_or((0, 0));
        match by_slot.get(&slot) {
            Some((prev_pos, prev_id, _)) if (pos, id.as_str()) <= (*prev_pos, *prev_id) => {}
            _ => {
                by_slot.insert(slot, (pos, id.as_str(), rv));
            }
        }
    }
    let mut matching: Vec<((usize, usize), &'a str, &'a Value)> = by_slot.into_values().collect();
    matching.sort_by_key(|(pos, id, _)| (*pos, *id));
    let start_idx = matching.len().saturating_sub(required_count);
    matching
        .split_off(start_idx)
        .into_iter()
        .map(|(_, id, rv)| (id, rv))
        .collect()
}

fn select_stage_reviews_for_workspace<'a>(
    snap: &'a StoreSnapshot,
    artifacts: Option<&ArtifactStore>,
    vrs: &'a BTreeMap<String, Value>,
    stage: &str,
    required_count: usize,
) -> Vec<(&'a str, &'a Value)> {
    if snap
        .get_record("problem_meta", "workspace")
        .is_some_and(is_meta_problem_review_v8)
    {
        select_active_v8_stage_reviews(snap, artifacts, vrs, stage, required_count)
    } else {
        select_active_stage_reviews(snap, vrs, stage, required_count)
    }
}

struct ProblemReviewEvaluation {
    obligations: Vec<Value>,
    active_result_ids: Vec<String>,
    unresolved_objections: Vec<UnresolvedObjectionItem>,
}

fn evaluate_problem_reviews_detailed(
    snap: &StoreSnapshot,
    artifacts: Option<&ArtifactStore>,
) -> ProblemReviewEvaluation {
    let mut obligations = Vec::new();
    let mut unresolved_items = Vec::new();
    let meta = snap.get_record("problem_meta", "workspace");
    let is_v6_or_later = meta.is_some_and(is_problem_review_v6_or_later);
    let is_v7 = meta.is_some_and(is_meta_problem_review_v7);
    let is_v8 = meta.is_some_and(is_meta_problem_review_v8);
    if is_v6_or_later
        && find_latest_openness(snap)
            .and_then(|rec| rec.get("first_question_withdrawn"))
            .and_then(Value::as_bool)
            == Some(true)
    {
        obligations.push(json!({"code": "problem_first_question_withdrawn"}));
    }

    let vrs = snap.list_kind("value_review");
    let active_bars = select_stage_reviews_for_workspace(snap, artifacts, &vrs, "bar", 2);
    let active_bar_ids = collect_stage_review_ids(&active_bars);
    let snap_src = RecordSource::Snapshot(snap);
    if active_bar_ids.len() < 2
        || verify_independent_review_ids_in_source(
            &snap_src,
            &active_bar_ids,
            "bar",
            2,
            2,
            "problem_bar_pending",
        )
        .is_err()
    {
        obligations.push(json!({"code": "problem_bar_pending"}));
    }

    let active_results = select_stage_reviews_for_workspace(snap, artifacts, &vrs, "result", 2);
    let active_result_ids = collect_stage_review_ids(&active_results);
    if active_result_ids.len() < 2
        || verify_independent_review_ids_in_source(
            &snap_src,
            &active_result_ids,
            "result",
            2,
            2,
            "problem_result_pending",
        )
        .is_err()
    {
        obligations.push(json!({"code": "problem_result_pending"}));
        return ProblemReviewEvaluation {
            obligations,
            active_result_ids,
            unresolved_objections: unresolved_items,
        };
    }

    let target_candidate_id = find_current_statement(snap).and_then(|s| {
        s.get("candidate_id")
            .and_then(Value::as_str)
            .map(str::to_string)
    });
    let target_lineage_ids = if is_v8 {
        collect_target_lineage_ids(snap)
    } else {
        BTreeSet::new()
    };
    let min_fv = match resolve_active_lineage_current_standing(snap) {
        Some(OriginStanding::ExploratoryNovelConcept) => 1,
        _ => 2,
    };
    #[derive(PartialEq, Eq, PartialOrd, Ord)]
    enum ObjectionKey {
        Local(String, String),
        CarriedMember(String),
        CarriedRev(Option<String>, String),
        CarriedImport(String),
    }

    let mut all_objections: BTreeMap<ObjectionKey, (String, Option<String>, ObjectionKind)> =
        BTreeMap::new();
    for &(rid, rv) in &active_results {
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
        let required_checks = if is_v8 {
            PROBLEM_CHECKS_V8
        } else if is_v7 {
            PROBLEM_CHECKS_V7
        } else {
            PROBLEM_CHECKS
        };
        if !required_checks.iter().all(|c| passed.contains(c)) {
            obligations.push(json!({"code": "problem_checks_incomplete", "review_id": rv["id"]}));
        }
        let maybe_shortfalls = if is_v6_or_later {
            match rv.get("grades").filter(|v| !v.is_null()) {
                None => {
                    obligations.push(json!({
                        "code": "problem_rubric_review_required",
                        "review_id": rid,
                    }));
                    None
                }
                Some(grades) => match assess_rubric_grades(grades) {
                    Err(_) => {
                        obligations.push(json!({
                            "code": "problem_rubric_regrade_required",
                            "review_id": rid,
                        }));
                        None
                    }
                    Ok(mut shortfalls) => {
                        if is_v8 && let Some(grades_obj) = grades.as_object() {
                            if let Ok(fv) =
                                validate_v8_formulation_value_grade(grades_obj, "grades")
                            {
                                if fv < min_fv
                                    && !shortfalls.iter().any(|s| s == "formulation_value")
                                {
                                    shortfalls.push("formulation_value".into());
                                }
                            } else {
                                obligations.push(json!({
                                    "code": "problem_rubric_regrade_required",
                                    "review_id": rid,
                                }));
                            }
                            if grades_obj.get("naturalness").and_then(Value::as_u64) == Some(0) {
                                let nid = format!("naturalness_zero:{rid}");
                                all_objections
                                    .entry(ObjectionKey::Local(rid.to_string(), nid.clone()))
                                    .or_insert_with(|| {
                                        (nid, Some(rid.to_string()), ObjectionKind::NaturalnessZero)
                                    });
                            }
                        }
                        Some(shortfalls)
                    }
                },
            }
        } else {
            rv.get("grades")
                .and_then(|grades| assess_rubric_grades(grades).ok())
        };
        if let Some(shortfalls) = maybe_shortfalls {
            for item in shortfalls {
                let oid = format!("rubric:{rid}:{item}");
                all_objections
                    .entry(ObjectionKey::Local(rid.to_string(), oid.clone()))
                    .or_insert_with(|| (oid, Some(rid.to_string()), ObjectionKind::Rubric));
            }
        }
    }

    let ws_slug = snap
        .get_record("problem_meta", "workspace")
        .and_then(|m| m.get("slug"))
        .and_then(Value::as_str)
        .unwrap_or("");
    for (rid, rv) in &vrs {
        if let Some(objs) = rv.get("objections").and_then(Value::as_array) {
            for o in objs {
                let applicable = if is_v8 {
                    let obj_lid = resolve_objection_lineage_id(snap, o);
                    let obj_ref = obj_lid.as_deref().map(|lid| (ws_slug, lid));
                    is_objection_applicable_to_target(
                        o,
                        target_candidate_id.as_deref(),
                        obj_ref,
                        &target_lineage_ids,
                    )
                } else {
                    is_objection_applicable_to_candidate(o, target_candidate_id.as_deref())
                };
                if !applicable {
                    continue;
                }
                if let Some(oid) = o.get("id").and_then(Value::as_str) {
                    let origin = rid.clone();
                    let kind = if oid.starts_with("naturalness_zero:") {
                        ObjectionKind::NaturalnessZero
                    } else if oid.starts_with("rubric:") {
                        ObjectionKind::Rubric
                    } else {
                        ObjectionKind::Substantive
                    };
                    all_objections
                        .entry(ObjectionKey::Local(origin.clone(), oid.to_string()))
                        .or_insert_with(|| (oid.to_string(), Some(origin), kind));
                }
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
                let applicable = if is_v8 {
                    let entry_origin = entry
                        .get("origin")
                        .and_then(Value::as_str)
                        .unwrap_or(ws_slug);
                    let obj_lid = resolve_objection_lineage_id(snap, entry);
                    let obj_ref = obj_lid.as_deref().map(|lid| (entry_origin, lid));
                    is_objection_applicable_to_target(
                        entry,
                        target_candidate_id.as_deref(),
                        obj_ref,
                        &target_lineage_ids,
                    )
                } else {
                    is_objection_applicable_to_candidate(entry, target_candidate_id.as_deref())
                };
                if !applicable {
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
                        ObjectionKey::CarriedMember(mk.to_string())
                    } else {
                        ObjectionKey::CarriedRev(origin.clone(), oid.to_string())
                    };
                    all_objections
                        .entry(dedup_key)
                        .or_insert_with(|| (oid.to_string(), origin, ObjectionKind::Carried));
                }
            }
        } else if let Some(ids) = carry.get("imported_ids").and_then(Value::as_array) {
            for oid in ids.iter().filter_map(Value::as_str) {
                all_objections
                    .entry(ObjectionKey::CarriedImport(oid.to_string()))
                    .or_insert_with(|| (oid.to_string(), None, ObjectionKind::Carried));
            }
        }
    }

    let collected: Vec<(String, Option<String>, ObjectionKind)> =
        all_objections.into_values().collect();
    let mut origins_by_oid: BTreeMap<&str, BTreeSet<Option<&str>>> = BTreeMap::new();
    let mut counts_by_oid: BTreeMap<&str, usize> = BTreeMap::new();
    for (oid, origin, _) in &collected {
        origins_by_oid
            .entry(oid.as_str())
            .or_default()
            .insert(origin.as_deref());
        *counts_by_oid.entry(oid.as_str()).or_insert(0) += 1;
    }

    let matches_origin = |raw_origin: Option<&Value>,
                          expected_origin: Option<&str>,
                          requires_explicit: bool|
     -> bool {
        match raw_origin {
            None | Some(Value::Null) => !requires_explicit,
            Some(Value::String(s)) => expected_origin == Some(s.as_str()),
            Some(_) => false,
        }
    };

    let adjs = snap.list_kind("review_adjudication");
    for (oid, origin_review_id, kind) in &collected {
        let is_rubric = oid.starts_with("rubric:");
        let is_nat_zero =
            *kind == ObjectionKind::NaturalnessZero || oid.starts_with("naturalness_zero:");
        let requires_explicit_origin = origins_by_oid
            .get(oid.as_str())
            .is_some_and(|origins| origins.len() > 1)
            || counts_by_oid
                .get(oid.as_str())
                .is_some_and(|count| *count > 1);
        let cleared_by_adj = adjs.values().any(|a| {
            if a.get("objection_id").and_then(Value::as_str) != Some(oid.as_str()) {
                return false;
            }
            if !matches_origin(
                a.get("origin_review_id"),
                origin_review_id.as_deref(),
                requires_explicit_origin,
            ) {
                return false;
            }
            let asg_id = a.get("assignment_id").and_then(Value::as_str).unwrap_or("");
            let ready = assess_assignment_state(snap, asg_id)
                .ok()
                .and_then(|s| s.get("ready").and_then(Value::as_bool))
                == Some(true);
            let disp = a.get("disposition").and_then(Value::as_str).unwrap_or("");
            ready && (disp == "not_upheld" || (!is_rubric && !is_nat_zero && disp == "not_binding"))
        });
        let cleared_by_results = !is_rubric
            && !is_nat_zero
            && active_results.len() == 2
            && active_results.iter().all(|(_, rv)| {
                let marked_resolved = rv["value"]
                    .get("objection_findings")
                    .and_then(Value::as_array)
                    .is_some_and(|arr| {
                        arr.iter().any(|f| {
                            f.get("id").and_then(Value::as_str) == Some(oid.as_str())
                                && f.get("status").and_then(Value::as_str) == Some("resolved")
                                && matches_origin(
                                    f.get("origin_review_id"),
                                    origin_review_id.as_deref(),
                                    requires_explicit_origin,
                                )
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
                map.insert("origin_review_id".into(), Value::String(orig.clone()));
            }
            obligations.push(item);
            unresolved_items.push(UnresolvedObjectionItem {
                id: oid.clone(),
                origin_review_id: origin_review_id.clone(),
                kind: *kind,
            });
        }
    }
    ProblemReviewEvaluation {
        obligations,
        active_result_ids,
        unresolved_objections: unresolved_items,
    }
}

fn evaluate_minimum_obligations(
    snap: &StoreSnapshot,
    artifacts: Option<&ArtifactStore>,
    verifier_dir_opt: Option<&Path>,
) -> (Vec<Value>, bool, bool, bool, bool) {
    let mut obligations = Vec::new();
    let current_cands = find_current_candidates(snap);
    let mut expected_keys: Vec<String> = current_cands.keys().cloned().collect();
    expected_keys.sort();
    let carry_digest =
        compute_carry_set_digest(&snap.list_kind("problem_objection_carry")).unwrap_or_default();
    let current_slate = find_latest_event_record(snap, "problem_slate", |_| true)
        .map(|(_, sl)| sl)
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

    let all_attempts = snap.list_kind("problem_attempt");
    let attempts: Vec<&Value> = all_attempts
        .values()
        .filter(|a| a.get("statement_id").and_then(Value::as_str) == Some(stmt_id))
        .collect();
    let mut attempt_ok = true;
    if attempts.is_empty() {
        let mut entry = build_statement_obligation("problem_attempt_missing", has_stmt, stmt_id);
        if has_stmt && !stmt_id.is_empty() {
            let prior_statement_ids: Vec<String> = all_attempts
                .values()
                .filter_map(|a| a.get("statement_id").and_then(Value::as_str))
                .filter(|sid| !sid.is_empty() && *sid != stmt_id)
                .map(str::to_string)
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            if !prior_statement_ids.is_empty() {
                entry.insert(
                    "prior_attempt_statement_ids".into(),
                    json!(prior_statement_ids),
                );
            }
        }
        obligations.push(Value::Object(entry));
        attempt_ok = false;
    } else {
        let current_stmt_text = stmt
            .as_ref()
            .and_then(|s| s.get("statement"))
            .and_then(Value::as_str);
        let mut any_resolved = false;
        for a in &attempts {
            let kind = a.get("kind").and_then(Value::as_str).unwrap_or("");
            if kind == "solver" {
                let recorded_dig = a
                    .pointer("/solver/native_attempt_digest")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let recorded_native =
                    recorded_dig.and_then(|d| snap.get_record("native_attempt", d));
                let Some(recorded_native) = recorded_native else {
                    let mut entry = build_statement_obligation(
                        "problem_attempt_current_binding_invalid",
                        has_stmt,
                        stmt_id,
                    );
                    if let Some(aid) = a.get("id").and_then(Value::as_str) {
                        entry.insert("attempt_id".into(), Value::String(aid.to_string()));
                    }
                    obligations.push(Value::Object(entry));
                    attempt_ok = false;
                    continue;
                };
                let recorded_is_v2 =
                    crate::math_search::is_v2_delivered_native_summary(recorded_native);
                let identity_opt = if recorded_is_v2 {
                    crate::problem_v7::extract_required_v2_native_identity(recorded_native).ok()
                } else {
                    Some((
                        recorded_native
                            .get("attack_root")
                            .and_then(Value::as_str)
                            .unwrap_or(""),
                        recorded_native
                            .get("objective_id")
                            .and_then(Value::as_str)
                            .unwrap_or(""),
                    ))
                };
                let Some((attack_root, objective_id)) = identity_opt else {
                    let mut entry = build_statement_obligation(
                        "problem_attempt_current_binding_invalid",
                        has_stmt,
                        stmt_id,
                    );
                    if let Some(aid) = a.get("id").and_then(Value::as_str) {
                        entry.insert("attempt_id".into(), Value::String(aid.to_string()));
                    }
                    obligations.push(Value::Object(entry));
                    attempt_ok = false;
                    continue;
                };
                let current_key = compute_canonical_digest(&json!({
                    "attack_root": attack_root,
                    "objective_id": objective_id,
                }))
                .ok();
                let current_ptr_rec = current_key
                    .as_deref()
                    .and_then(|k| snap.get_record("native_attempt_current", k));
                let latest_dig = current_ptr_rec
                    .and_then(|p| p.get("native_attempt_digest"))
                    .and_then(Value::as_str);
                let latest_native = latest_dig.and_then(|d| snap.get_record("native_attempt", d));
                let Some(latest_native) = latest_native else {
                    let mut entry = build_statement_obligation(
                        "problem_attempt_current_binding_invalid",
                        has_stmt,
                        stmt_id,
                    );
                    if let Some(aid) = a.get("id").and_then(Value::as_str) {
                        entry.insert("attempt_id".into(), Value::String(aid.to_string()));
                    }
                    obligations.push(Value::Object(entry));
                    attempt_ok = false;
                    continue;
                };
                let latest_is_v2 =
                    crate::math_search::is_v2_delivered_native_summary(latest_native);
                let latest_pointer_valid = if latest_is_v2 {
                    latest_dig.is_some_and(|d| {
                        crate::problem_v7::validate_v2_native_attempt_current_pointer(
                            snap,
                            latest_native,
                            d,
                        )
                        .is_ok_and(|(lr, lo)| lr == attack_root && lo == objective_id)
                    })
                } else {
                    true
                };
                let latest_stmt = latest_native
                    .pointer("/contract/original_claim/statement")
                    .and_then(Value::as_str);
                let outcomes_valid =
                    a.get("outcomes")
                        .and_then(Value::as_object)
                        .is_none_or(|outcomes_obj| {
                            validate_solver_attempt_outcome_evidence(
                                snap,
                                artifacts,
                                latest_native,
                                outcomes_obj,
                            )
                            .is_ok()
                        });
                if !latest_pointer_valid
                    || latest_stmt != current_stmt_text
                    || validate_native_lean_acceptance_formal_targets(
                        snap,
                        artifacts,
                        latest_native,
                        latest_dig,
                        verifier_dir_opt,
                    )
                    .is_err()
                    || !outcomes_valid
                {
                    let mut entry = build_statement_obligation(
                        "problem_attempt_current_binding_invalid",
                        has_stmt,
                        stmt_id,
                    );
                    if let Some(aid) = a.get("id").and_then(Value::as_str) {
                        entry.insert("attempt_id".into(), Value::String(aid.to_string()));
                    }
                    obligations.push(Value::Object(entry));
                    attempt_ok = false;
                    continue;
                }
                if let Some(current_stmt_rec) = stmt.as_ref()
                    && is_native_attempt_resolved_for_statement(
                        snap,
                        latest_native,
                        current_stmt_rec,
                    )
                    .unwrap_or(false)
                {
                    any_resolved = true;
                }
            } else if a["outcomes"].get("resolved").and_then(Value::as_bool) == Some(true) {
                any_resolved = true;
            }
        }
        if any_resolved {
            obligations.push(Value::Object(build_statement_obligation(
                "problem_attempt_resolved",
                has_stmt,
                stmt_id,
            )));
            attempt_ok = false;
        }
    }

    let open_obs = assess_openness(snap);
    let open_ok = open_obs.is_empty();
    obligations.extend(open_obs);

    let has_val = snap
        .list_kind("problem_value")
        .values()
        .any(|v| v.get("statement_id").and_then(Value::as_str) == Some(stmt_id));
    if !has_val {
        obligations.push(Value::Object(build_statement_obligation(
            "problem_value_missing",
            has_stmt,
            stmt_id,
        )));
    }

    let assess = find_latest_event_record(snap, "problem_assessment", |a| {
        a.get("statement_id").and_then(Value::as_str) == Some(stmt_id)
    })
    .map(|(_, a)| a);
    match assess {
        None => obligations.push(Value::Object(build_statement_obligation(
            "problem_assessment_missing",
            has_stmt,
            stmt_id,
        ))),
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

    (
        deduplicate_obligations(obligations),
        has_slate,
        has_stmt,
        attempt_ok,
        open_ok,
    )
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
    let meta = require_problem_meta(&snap)?;

    if action == "post" {
        let has_v7_contracts = has_meta_v7_contracts(meta);
        let is_v8 = is_meta_problem_review_v8(meta);
        let artifacts = store.build_artifact_store();
        let (mut obs, _, _, _, _) = evaluate_minimum_obligations(&snap, Some(&artifacts), None);
        let eval = evaluate_problem_reviews_detailed(&snap, Some(&artifacts));
        let active_result_ids = eval.active_result_ids;
        obs.extend(eval.obligations);
        if has_v7_contracts {
            let aux_status = inspect_workspace_v7_auxiliary_status(&snap, Some(&artifacts), None);
            let verified_families = collect_verified_live_model_families(&snap);
            append_v7_auxiliary_obligations(&mut obs, &aux_status, verified_families.len());
            if verified_families.len() >= 3 {
                let panel = compute_problem_panel_independence(&snap, Some(&artifacts), false);
                match panel.standing {
                    IndependenceStanding::CrossFamilyAttested => {}
                    IndependenceStanding::SingleFamilyDegraded => {
                        validate_v7_degraded_post_decision(
                            &snap,
                            Some(&artifacts),
                            obj,
                            &verified_families,
                        )?;
                    }
                    IndependenceStanding::Bypassed
                    | IndependenceStanding::UnknownIsolation
                    | IndependenceStanding::Contaminated => {
                        obs.push(json!({"code": "problem_cross_family_review_required"}));
                    }
                }
            }
        }
        if is_v8 {
            if find_active_closed_report(&snap).is_some() {
                obs.push(json!({"code": "problem_closed_without_open_problem"}));
            }
            let auth_post_id = find_authoritative_problem_post(&snap)
                .and_then(|p| p.get("id").or_else(|| p.get("problem_id")))
                .and_then(Value::as_str);
            let curr_stmt_id = find_current_statement(&snap)
                .and_then(|s| s.get("id").and_then(Value::as_str).map(str::to_string));
            let correction =
                compute_correction_standing(&snap, auth_post_id, curr_stmt_id.as_deref());
            if correction.status != CorrectionStandingStatus::Clean {
                obs.push(json!({
                    "code": "problem_correction_standing_blocked",
                    "status": correction.status.as_str(),
                    "active_fact_ids": correction.active_fact_ids,
                }));
            }
            if matches!(
                resolve_active_lineage_current_standing(&snap),
                Some(OriginStanding::ExploratoryNovelConcept)
            ) {
                obs.push(json!({"code": "problem_exploratory_cannot_post"}));
            }
            if let Some(sid) = curr_stmt_id.as_deref()
                && find_latest_event_record(&snap, "problem_assessment", |a| {
                    a.get("statement_id").and_then(Value::as_str) == Some(sid)
                })
                .and_then(|(_, a)| {
                    a.pointer("/grades/formulation_value")
                        .and_then(Value::as_u64)
                })
                .is_some_and(|v| v < 2)
            {
                obs.push(json!({"code": "problem_formulation_value_below_release_threshold"}));
            }
            for rid in &active_result_ids {
                if snap
                    .get_record("value_review", rid)
                    .and_then(|rv| rv.pointer("/grades/formulation_value"))
                    .and_then(Value::as_u64)
                    .is_some_and(|v| v < 2)
                {
                    obs.push(json!({
                        "code": "problem_formulation_value_below_release_threshold",
                        "review_id": rid,
                    }));
                }
            }
        }
        let (is_beta_deferred, beta_items) =
            is_latest_openness_beta_venue_deferred(&snap, &artifacts)?;
        if is_beta_deferred {
            append_beta_venue_recheck_obligation(&mut obs, beta_items);
        }
        let obs = deduplicate_obligations(obs);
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
    let expected_export_digest =
        parse_optional_non_empty_str(obj, "export_digest", false)?.map(str::to_string);
    if let Some(ed) = expected_export_digest.as_deref() {
        validate_sha256_hex(ed)?;
    }
    let store = ResearchStore::open(workspace, false)?;
    let artifacts = store.build_artifact_store();
    store.mutate(
        "problem.posted",
        payload,
        expected_revision,
        request_id,
        |tx| {
            let snap = store.load_snapshot()?;
            let _ = require_problem_meta(&snap)?;
            let readiness = compute_problem_post_readiness_with_artifacts(&snap, &artifacts, None)?;
            if readiness.get("ready").and_then(Value::as_bool) != Some(true) {
                return Err(CoreError::Validation(format!(
                    "problem_not_ready_to_post: {}",
                    readiness["obligations"]
                )));
            }
            let stmt = find_current_statement(&snap)
                .ok_or_else(|| CoreError::Validation("problem_statement_missing".into()))?;
            let stmt_digest = compute_statement_digest(&stmt)?;
            let (export_digest, manifest) = verify_problem_export_dir(
                workspace,
                &export_dir,
                Some(&stmt_digest),
                expected_export_digest.as_deref(),
                true,
            )?;
            if manifest.get("export_kind").and_then(Value::as_str) != Some("problem") {
                return Err(CoreError::Validation(
                    "problem_export_kind_invalid: 'problem posted' requires an export with export_kind 'problem' (use 'problem post-external' for 'problem-override' exports)".into(),
                ));
            }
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
            put_immutable_record(tx, "problem_post", &key, rec.clone())?;
            Ok(rec)
        },
    )
}

fn find_target_statement_with_record_digest<'a>(
    snap: &'a StoreSnapshot,
    statement_id: Option<&str>,
) -> CoreResult<Option<(&'a Value, String)>> {
    if let Some(sid) = statement_id {
        let stored = snap
            .records
            .get("problem_statement")
            .and_then(|m| m.get(sid))
            .ok_or_else(|| CoreError::Validation(format!("unknown problem_statement '{sid}'")))?;
        return Ok(Some((&stored.value, stored.digest.clone())));
    }
    let Some(current) = snap.find_latest_record("problem_statement") else {
        return Ok(None);
    };
    let rec_digest = current
        .get("id")
        .and_then(Value::as_str)
        .and_then(|sid| {
            snap.records
                .get("problem_statement")
                .and_then(|m| m.get(sid))
        })
        .map(|s| s.digest.clone())
        .unwrap_or_default();
    Ok(Some((current, rec_digest)))
}

fn has_non_empty_external_evidence(value: &Value) -> bool {
    match value {
        Value::String(s) => s
            .chars()
            .any(|ch| !ch.is_whitespace() && !is_format_char(ch)),
        Value::Array(items) => items.iter().any(has_non_empty_external_evidence),
        Value::Object(map) => map.values().any(has_non_empty_external_evidence),
        _ => false,
    }
}

fn prepare_problem_post_external(
    workspace: &Path,
    snap: &StoreSnapshot,
    payload: &Value,
) -> CoreResult<(String, Value)> {
    let obj = require_obj(payload, "external problem post payload")?;
    let id = require_str(obj, "id")?.to_string();
    let _problem_id = require_str(obj, "problem_id")?;
    let stmt_digest = require_str(obj, "statement_digest")?.to_string();
    validate_sha256_hex(&stmt_digest)?;
    let _reason = require_str(obj, "reason")?;
    if !obj
        .get("evidence")
        .is_some_and(has_non_empty_external_evidence)
    {
        return Err(CoreError::Validation(
            "field 'evidence' must be a non-empty string, array, or object".into(),
        ));
    }
    let statement_id = parse_optional_non_empty_str(obj, "statement_id", false)?;
    if let Some((stmt_val, record_digest)) =
        find_target_statement_with_record_digest(snap, statement_id)?
    {
        let canonical_digest = compute_statement_digest(stmt_val)?;
        if stmt_digest != canonical_digest {
            let envelope_hint = if stmt_digest == record_digest {
                " (matches stored problem_statement record envelope hash / manifest.files[\"statement.json\"])"
            } else {
                ""
            };
            return Err(CoreError::Validation(format!(
                "problem_post_statement_digest_mismatch: received statement_digest '{stmt_digest}'{envelope_hint}, expected canonical statement_digest '{canonical_digest}' (from problem_statement.statement_digest or export manifest.statement_digest)"
            )));
        }
    }
    let expected_ed =
        parse_optional_non_empty_str(obj, "export_digest", false)?.map(str::to_string);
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
    } else if expected_ed.is_none()
        && let Some(matched_digest) = find_unique_matching_export_digest(workspace, &stmt_digest)?
    {
        rec.insert("export_digest".into(), Value::String(matched_digest));
    }
    rec.insert("gate".into(), Value::String("bypassed".into()));
    Ok((id, Value::Object(rec)))
}

pub fn preview_problem_post_external(workspace: &Path, payload: &Value) -> CoreResult<Value> {
    let store = ResearchStore::open(workspace, false)?;
    let snap = store.load_snapshot()?;
    let (id, record) = prepare_problem_post_external(workspace, &snap, payload)?;
    if snap.get_record("problem_post", &id).is_some() {
        return Err(CoreError::Validation(format!(
            "record_conflict: immutable record 'problem_post/{id}' already exists"
        )));
    }
    Ok(json!({
        "valid": true,
        "check_only": true,
        "revision": snap.revision,
        "record": record,
    }))
}

pub fn record_problem_post_external(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let store = ResearchStore::open(workspace, false)?;
    let snap = store.load_snapshot()?;
    let (id, stored) = prepare_problem_post_external(workspace, &snap, &payload)?;
    store.mutate(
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
        validate_problem_evidence_entries(std::slice::from_ref(src))?;
    } else {
        return Err(CoreError::Validation("missing 'source'".into()));
    }
    if let Some(effect_val) = obj.get("effect").filter(|v| !v.is_null()) {
        let effect = effect_val
            .as_str()
            .ok_or_else(|| CoreError::Validation("field 'effect' must be a string".into()))?;
        if !POST_FACT_EFFECTS.contains(&effect) {
            return Err(CoreError::Validation(format!(
                "invalid effect '{effect}' (expected one of: {})",
                POST_FACT_EFFECTS.join(", ")
            )));
        }
    }
    let confirmed = match obj.get("confirmed").filter(|v| !v.is_null()) {
        None => false,
        Some(v) => v
            .as_bool()
            .ok_or_else(|| CoreError::Validation("field 'confirmed' must be a boolean".into()))?,
    };
    let has_valid_effect = obj
        .get("effect")
        .and_then(Value::as_str)
        .is_some_and(|e| POST_FACT_EFFECTS.contains(&e));
    let store = ResearchStore::open(workspace, false)?;
    let pre_snap = store.load_snapshot()?;
    let _ = validate_correction_confirmation_ref(&pre_snap, obj, confirmed)?;
    store.mutate(
        "problem.post_fact",
        payload.clone(),
        expected_revision,
        request_id,
        |tx| {
            let meta = tx.get_record("problem_meta", "workspace");
            if meta.is_some_and(is_meta_problem_review_v8) && !has_valid_effect {
                return Err(CoreError::Validation(format!(
                    "problem_v8_post_fact_effect_required: field 'effect' is required under {PROBLEM_REVIEW_PROTOCOL_V8} (expected one of: {})",
                    POST_FACT_EFFECTS.join(", ")
                )));
            }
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
    let meta = require_problem_meta(&snap)?;
    let is_v8 = is_meta_problem_review_v8(meta);

    let latest_form_disp: BTreeMap<String, String> =
        collect_latest_form_outcomes(&snap.list_kind("form_outcome"), &snap.events)
            .into_iter()
            .filter_map(|(fid, val)| {
                val.get("disposition")
                    .and_then(Value::as_str)
                    .map(|disp| (fid, disp.to_string()))
            })
            .collect();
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

    let posts = snap.list_kind("problem_post");
    let has_forms = !snap.list_kind("forming_call").is_empty()
        || !snap.list_kind("problem_statement").is_empty();
    let has_unassessed_post = posts
        .values()
        .any(|p| p.get("gate").and_then(Value::as_str) == Some("bypassed"));
    let default_outcome = if !has_forms {
        "No statement was formed"
    } else if posts.is_empty() {
        "Statements were formed and none was posted"
    } else if has_unassessed_post {
        "Statements were posted and the kind of at least one is unassessed"
    } else {
        "Only ordinary problems were posted"
    };
    let mut rec = json!({
        "id": id,
        "reopen_when": reopen_when,
        "outcome": default_outcome,
        "form_count": latest_form_disp.len(),
        "post_count": posts.len(),
    });
    if let Some(lid) = validate_optional_lineage_ref(&snap, obj, "lineage_id")?
        && let Some(map) = rec.as_object_mut()
    {
        map.insert("lineage_id".into(), Value::String(lid));
    }
    if let Some(term_raw) = obj.get("terminal_outcome").filter(|v| !v.is_null()) {
        if !is_v8 {
            return Err(CoreError::Validation(format!(
                "terminal_outcome is only supported under {PROBLEM_REVIEW_PROTOCOL_V8}"
            )));
        }
        let term = term_raw.as_str().ok_or_else(|| {
            CoreError::Validation("field 'terminal_outcome' must be a string".into())
        })?;
        if term != TERMINAL_OUTCOME_CLOSED_NO_OPEN_PROBLEM {
            return Err(CoreError::Validation(format!(
                "invalid terminal_outcome '{term}' (expected '{TERMINAL_OUTCOME_CLOSED_NO_OPEN_PROBLEM}')"
            )));
        }
        let term_reason = require_enum(obj, "termination_reason", TERMINATION_REASONS)?;
        let inv_gain_summary = require_str(obj, "investigation_gain_summary")?;
        let lineage_ids = match obj.get("lineage_ids") {
            Some(Value::Array(arr)) => {
                let mut ids = Vec::with_capacity(arr.len());
                for (idx, item) in arr.iter().enumerate() {
                    let lid = item
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            CoreError::Validation(format!(
                                "lineage_ids[{idx}] must be a non-empty string"
                            ))
                        })?;
                    if snap.get_record("problem_lineage", lid).is_none() {
                        return Err(CoreError::Validation(format!(
                            "problem_v8_lineage_missing: unknown problem_lineage '{lid}'"
                        )));
                    }
                    ids.push(lid.to_string());
                }
                ids
            }
            _ => {
                return Err(CoreError::Validation(
                    "closed_without_open_problem report requires 'lineage_ids' array".into(),
                ));
            }
        };
        let exp_summary = obj.get("expenditure_summary").filter(|v| match v {
            Value::String(s) => !s.trim().is_empty(),
            Value::Object(m) => !m.is_empty(),
            _ => false,
        }).ok_or_else(|| {
            CoreError::Validation(
                "closed_without_open_problem report requires non-empty 'expenditure_summary' (string or object)".into(),
            )
        })?;
        if let Some(map) = rec.as_object_mut() {
            map.insert("outcome".into(), Value::String(term.to_string()));
            map.insert("terminal_outcome".into(), Value::String(term.to_string()));
            map.insert(
                "termination_reason".into(),
                Value::String(term_reason.to_string()),
            );
            map.insert(
                "investigation_gain_summary".into(),
                Value::String(inv_gain_summary.to_string()),
            );
            map.insert("lineage_ids".into(), json!(lineage_ids));
            map.insert("expenditure_summary".into(), exp_summary.clone());
        }
    }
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

fn build_statement_obligation(code: &str, has_stmt: bool, stmt_id: &str) -> Map<String, Value> {
    let mut entry = Map::new();
    entry.insert("code".into(), Value::String(code.to_string()));
    if has_stmt && !stmt_id.is_empty() {
        entry.insert("statement_id".into(), Value::String(stmt_id.to_string()));
    }
    entry
}

fn find_unique_matching_export_digest(
    workspace: &Path,
    stmt_digest: &str,
) -> CoreResult<Option<String>> {
    let exports_root = workspace.join("final").join("problem").join("exports");
    let entries = match fs::read_dir(&exports_root) {
        Ok(iter) => iter,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(CoreError::format_io(&exports_root, err)),
    };
    let mut matching_digests = BTreeSet::new();
    for entry_res in entries {
        let entry = entry_res.map_err(|err| CoreError::format_io(&exports_root, err))?;
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_dir() || !path.join("manifest.json").is_file()
        {
            continue;
        }
        if let Ok((export_digest, _manifest)) =
            verify_problem_export_dir(workspace, &path, Some(stmt_digest), None, true)
        {
            matching_digests.insert(export_digest);
        }
    }
    match matching_digests.len() {
        0 => Ok(None),
        1 => Ok(matching_digests.into_iter().next()),
        _ => {
            let listed = matching_digests.into_iter().collect::<Vec<_>>().join(", ");
            Err(CoreError::Validation(format!(
                "problem_export_ambiguous: multiple verified exports under final/problem/exports match statement_digest '{stmt_digest}' ({listed}); pass 'export_digest' or 'export_directory'"
            )))
        }
    }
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

fn deduplicate_obligations(items: Vec<Value>) -> Vec<Value> {
    let mut seen = BTreeSet::new();
    let mut unique = Vec::with_capacity(items.len());
    for item in items {
        let key = encode_canonical_json(&item).unwrap_or_else(|_| item.to_string());
        if seen.insert(key) {
            unique.push(item);
        }
    }
    unique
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
    if let Some((stmt, record_digest)) = find_target_statement_with_record_digest(snap, None)
        .ok()
        .flatten()
    {
        let stmt_digest = compute_statement_digest(stmt).ok()?;
        let stmt_id = stmt.get("id").and_then(Value::as_str);
        return find_post_for_statement(snap, &stmt_digest).or_else(|| {
            (!record_digest.is_empty())
                .then(|| find_post_for_statement(snap, &record_digest))
                .flatten()
                .filter(|post| {
                    let post_sid = post.get("statement_id").and_then(Value::as_str);
                    post_sid.is_none() || post_sid == stmt_id
                })
        });
    }
    snap.find_latest_record("problem_post")
}

fn collect_workspace_author_lineage(snap: &StoreSnapshot) -> Vec<ModelLineage> {
    let Some(stmt) = find_current_statement(snap) else {
        return Vec::new();
    };
    let read_valid = |record: &Value| -> Vec<ModelLineage> {
        record
            .get("authoring_provenance")
            .filter(|v| !v.is_null())
            .and_then(|raw| validate_authoring_provenance(raw).ok())
            .unwrap_or_default()
    };
    let mut merged = merge_authoring_provenance_lineages(&read_valid(&stmt), &[]);
    if let Some(stmt_id) = stmt.get("id").and_then(Value::as_str)
        && let Some(attempts) = snap.records.get("problem_attempt")
    {
        for record in attempts.values() {
            if record.value.get("statement_id").and_then(Value::as_str) == Some(stmt_id) {
                let attempt_lineage = read_valid(&record.value);
                if !attempt_lineage.is_empty() {
                    merged = merge_authoring_provenance_lineages(&merged, &attempt_lineage);
                }
            }
        }
    }
    merged
}

fn compute_problem_panel_independence(
    snap: &StoreSnapshot,
    artifacts: Option<&ArtifactStore>,
    force_bypassed: bool,
) -> PanelIndependence {
    let vrs = snap.list_kind("value_review");
    let active_results = select_stage_reviews_for_workspace(snap, artifacts, &vrs, "result", 2);
    let active_result_ids = collect_stage_review_ids(&active_results);
    let snap_src = RecordSource::Snapshot(snap);
    let is_actor_isolated = active_results.len() >= 2
        && verify_independent_review_ids_in_source(
            &snap_src,
            &active_result_ids,
            "result",
            2,
            2,
            "problem_result_pending",
        )
        .is_ok();
    let has_bypassed_post = find_authoritative_problem_post(snap)
        .and_then(|post| post.get("gate"))
        .and_then(Value::as_str)
        == Some("bypassed");
    let authors = collect_workspace_author_lineage(snap);
    collect_panel_independence_for_reviews(
        snap,
        &active_results,
        &authors,
        is_actor_isolated,
        force_bypassed || has_bypassed_post,
    )
}

fn resolve_selected_candidate_source_kind(snap: &StoreSnapshot) -> Option<String> {
    let cand_id = find_current_statement(snap)
        .and_then(|stmt| {
            stmt.get("candidate_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .or_else(|| {
            let selected = snap
                .find_latest_record("problem_slate")?
                .get("selected")?
                .as_array()?;
            if selected.len() == 1 {
                selected
                    .first()?
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            } else {
                None
            }
        })?;
    snap.get_record("problem_candidate", &cand_id)?
        .get("source")?
        .get("kind")?
        .as_str()
        .map(str::to_string)
}

struct V7AuxiliaryStatus {
    has_unsurvived_strong_local: bool,
    has_session_only_strong_local: bool,
    has_isolated_same_family_strong_local: bool,
    parse_error: Option<String>,
    support_error: Option<String>,
}

impl V7AuxiliaryStatus {
    fn standing_label(&self) -> Option<&'static str> {
        if self.has_session_only_strong_local {
            Some("unrefereed_session_only")
        } else if self.has_isolated_same_family_strong_local {
            Some("single_family_degraded")
        } else {
            None
        }
    }
}

pub(crate) fn find_active_problem_value(snap: &StoreSnapshot) -> Option<&Value> {
    let stmt = find_current_statement(snap)?;
    let stmt_id = stmt.get("id").and_then(Value::as_str)?;
    snap.events
        .iter()
        .rev()
        .flat_map(|event| event.changes.iter().rev())
        .filter(|change| change.kind == "problem_value")
        .find_map(|change| {
            snap.get_record("problem_value", &change.key)
                .filter(|val| val.get("statement_id").and_then(Value::as_str) == Some(stmt_id))
        })
        .or_else(|| {
            snap.records
                .get("problem_value")?
                .values()
                .rev()
                .map(|rec| &rec.value)
                .find(|val| val.get("statement_id").and_then(Value::as_str) == Some(stmt_id))
        })
}

fn inspect_workspace_v7_auxiliary_status(
    snap: &StoreSnapshot,
    artifacts: Option<&ArtifactStore>,
    verifier_dir_opt: Option<&Path>,
) -> V7AuxiliaryStatus {
    let has_v7_contracts = snap
        .get_record("problem_meta", "workspace")
        .is_some_and(has_meta_v7_contracts);
    if !has_v7_contracts {
        return V7AuxiliaryStatus {
            has_unsurvived_strong_local: false,
            has_session_only_strong_local: false,
            has_isolated_same_family_strong_local: false,
            parse_error: None,
            support_error: None,
        };
    }
    let Some(value_rec) = find_active_problem_value(snap) else {
        return V7AuxiliaryStatus {
            has_unsurvived_strong_local: false,
            has_session_only_strong_local: false,
            has_isolated_same_family_strong_local: false,
            parse_error: None,
            support_error: None,
        };
    };
    match parse_stored_v7_auxiliary_claims(value_rec) {
        Ok(claims) => {
            let flags = inspect_v7_auxiliary_standing(&claims);
            // Revalidate live auxiliary support against current snapshot and verified CAS artifacts
            // so superseded native proofs or contaminated/revoked reviews cannot keep stale credit (P1-A).
            let support_error = if let Some(raw_claims) =
                value_rec.get("auxiliary_claims").filter(|v| !v.is_null())
            {
                if let Some(art_store) = artifacts {
                    validate_auxiliary_claims_in_verifier_dir(
                        raw_claims,
                        snap,
                        art_store,
                        verifier_dir_opt,
                    )
                    .err()
                    .map(|e| e.to_string())
                } else {
                    None
                }
            } else {
                None
            };
            V7AuxiliaryStatus {
                has_unsurvived_strong_local: flags.has_unsurvived,
                has_session_only_strong_local: flags.has_session_only,
                has_isolated_same_family_strong_local: flags.has_isolated_same_family,
                parse_error: None,
                support_error,
            }
        }
        Err(err) => V7AuxiliaryStatus {
            has_unsurvived_strong_local: true,
            has_session_only_strong_local: false,
            has_isolated_same_family_strong_local: false,
            parse_error: Some(err.to_string()),
            support_error: None,
        },
    }
}

fn append_v7_auxiliary_obligations(
    obligations: &mut Vec<Value>,
    status: &V7AuxiliaryStatus,
    verified_family_count: usize,
) {
    if let Some(detail) = &status.support_error {
        obligations.push(json!({
            "code": "problem_auxiliary_claims_stale",
            "detail": detail,
        }));
    }
    if status.has_unsurvived_strong_local {
        let mut entry = Map::new();
        entry.insert(
            "code".into(),
            Value::String("problem_auxiliary_claim_audit_unsurvived".into()),
        );
        if let Some(detail) = &status.parse_error {
            entry.insert("detail".into(), Value::String(detail.clone()));
        }
        obligations.push(Value::Object(entry));
    }
    if status.has_session_only_strong_local {
        obligations.push(json!({"code": "problem_auxiliary_claim_session_only"}));
    } else if status.has_isolated_same_family_strong_local && verified_family_count >= 3 {
        obligations.push(json!({"code": "problem_auxiliary_claim_single_family_only"}));
    }
}

fn append_beta_venue_recheck_obligation(obligations: &mut Vec<Value>, deferrals: Vec<Value>) {
    let mut entry = Map::new();
    entry.insert(
        "code".into(),
        Value::String(BETA_VENUE_RECHECK_OBLIGATION.into()),
    );
    if !deferrals.is_empty() {
        entry.insert("deferrals".into(), Value::Array(deferrals));
    }
    obligations.push(Value::Object(entry));
}

fn collect_latest_route_probe_ids(snap: &StoreSnapshot) -> BTreeMap<(String, bool), String> {
    let Some(records) = snap.records.get("review_route_probe") else {
        return BTreeMap::new();
    };
    let logged_keys: BTreeSet<&str> = snap
        .events
        .iter()
        .flat_map(|ev| ev.changes.iter())
        .filter(|ch| ch.kind == "review_route_probe")
        .map(|ch| ch.key.as_str())
        .collect();
    let mut latest: BTreeMap<(String, bool), String> = BTreeMap::new();
    let mut record_probe = |key: &str, val: &Value| {
        if let Some(route_id) = val.get("route_id").and_then(Value::as_str) {
            latest.insert(
                (route_id.to_string(), is_capacity_probe(val)),
                key.to_string(),
            );
        }
    };
    let mut unlogged: Vec<(&str, &Value)> = records
        .iter()
        .filter(|(key, _)| !logged_keys.contains(key.as_str()))
        .map(|(key, rec)| (key.as_str(), &rec.value))
        .collect();
    unlogged.sort_by(|(ka, va), (kb, vb)| {
        let ra = va
            .get("recorded_revision")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let rb = vb
            .get("recorded_revision")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        (ra, ka).cmp(&(rb, kb))
    });
    for (key, val) in unlogged {
        record_probe(key, val);
    }
    for ev in &snap.events {
        for ch in &ev.changes {
            if ch.kind == "review_route_probe" && records.contains_key(&ch.key) {
                record_probe(&ch.key, &ch.value);
            }
        }
    }
    latest
}

fn resolve_route_model_family(route: &Value) -> Option<String> {
    let adapter = route.get("adapter").and_then(Value::as_str)?;
    let model = route.get("model").and_then(Value::as_str).unwrap_or("");
    let endpoint = route.get("endpoint").and_then(Value::as_str);
    let lineage = resolve_model_lineage(adapter, model, endpoint);
    (lineage.model_family != "unknown").then_some(lineage.model_family)
}

pub(crate) fn collect_verified_live_model_families(snap: &StoreSnapshot) -> BTreeSet<String> {
    let Some(routes) = snap.records.get("review_route") else {
        return BTreeSet::new();
    };
    let mut families = BTreeSet::new();
    for (route_id, stored) in routes {
        let is_verified = assess_route_state(snap, route_id).is_ok_and(|state| {
            state.get("context_status").and_then(Value::as_str) == Some("verified_for_route")
                && state.get("retired").and_then(Value::as_bool) != Some(true)
        });
        if is_verified && let Some(family) = resolve_route_model_family(&stored.value) {
            families.insert(family);
        }
    }
    families
}

fn collect_active_result_reviewer_families(
    snap: &StoreSnapshot,
    artifacts: Option<&ArtifactStore>,
) -> BTreeSet<String> {
    let vrs = snap.list_kind("value_review");
    let active_results = select_stage_reviews_for_workspace(snap, artifacts, &vrs, "result", 2);
    let mut families = BTreeSet::new();
    for (_, rv) in active_results {
        let att_route_id = rv
            .get("attempt_id")
            .and_then(Value::as_str)
            .and_then(|att_id| {
                snap.get_record("review_attempt", att_id)
                    .or_else(|| snap.get_record("review_output_correction", att_id))
            })
            .and_then(|att| att.get("route_id"))
            .and_then(Value::as_str);
        let asg_route_id = rv
            .get("assignment_id")
            .and_then(Value::as_str)
            .and_then(|asg_id| snap.get_record("review_assignment", asg_id))
            .and_then(|asg| asg.get("route_id"))
            .and_then(Value::as_str);
        if let Some(route_id) = att_route_id.or(asg_route_id)
            && let Some(route) = snap.get_record("review_route", route_id)
            && let Some(family) = resolve_route_model_family(route)
        {
            families.insert(family);
        }
    }
    families
}

fn validate_v7_degraded_post_decision(
    snap: &StoreSnapshot,
    artifacts: Option<&ArtifactStore>,
    decision_obj: &Map<String, Value>,
    verified_families: &BTreeSet<String>,
) -> CoreResult<()> {
    const ERR_PREFIX: &str = "problem_degraded_decision_justification_required";
    let has_reason = decision_obj
        .get("degraded_reason")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    if !has_reason {
        return Err(CoreError::Validation(format!(
            "{ERR_PREFIX}: single_family_degraded post decision requires non-empty string 'degraded_reason'"
        )));
    }

    let mut has_valid_failed_probes = false;
    if let Some(raw_failed) = decision_obj
        .get("failed_probe_ids")
        .filter(|v| !v.is_null())
    {
        let probe_ids =
            parse_unique_non_empty_string_array(raw_failed, "failed_probe_ids", Some(ERR_PREFIX))?;
        if !probe_ids.is_empty() {
            let reviewer_families = collect_active_result_reviewer_families(snap, artifacts);
            let latest_probe_ids = collect_latest_route_probe_ids(snap);
            let probes = snap.records.get("review_route_probe");
            let mut failed_probe_families = BTreeSet::new();
            for pid in &probe_ids {
                let probe = probes.and_then(|m| m.get(pid)).ok_or_else(|| {
                    CoreError::Validation(format!(
                        "{ERR_PREFIX}: failed_probe_ids references unknown review_route_probe '{pid}'"
                    ))
                })?;
                let route_id = probe
                    .value
                    .get("route_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        CoreError::Validation(format!(
                            "{ERR_PREFIX}: review_route_probe '{pid}' is missing route_id"
                        ))
                    })?;
                let route = snap.get_record("review_route", route_id).ok_or_else(|| {
                    CoreError::Validation(format!(
                        "{ERR_PREFIX}: review_route_probe '{pid}' references unknown review_route '{route_id}'"
                    ))
                })?;
                let route_digest = route
                    .get("route_digest")
                    .and_then(Value::as_str)
                    .filter(|digest| !digest.trim().is_empty())
                    .ok_or_else(|| {
                        CoreError::Validation(format!(
                            "{ERR_PREFIX}: review_route '{route_id}' for probe '{pid}' is missing non-empty route_digest"
                        ))
                    })?;
                if probe.value.get("route_digest").and_then(Value::as_str) != Some(route_digest) {
                    return Err(CoreError::Validation(format!(
                        "{ERR_PREFIX}: review_route_probe '{pid}' route_digest does not match review_route '{route_id}'"
                    )));
                }
                let route_adapter = route.get("adapter").and_then(Value::as_str);
                if classify_stored_route_probe(&probe.value, route_digest, route_adapter)
                    == "verified_for_route"
                {
                    return Err(CoreError::Validation(format!(
                        "{ERR_PREFIX}: review_route_probe '{pid}' is verified_for_route and cannot justify degraded standing"
                    )));
                }
                let is_capacity = is_capacity_probe(&probe.value);
                if latest_probe_ids
                    .get(&(route_id.to_string(), is_capacity))
                    .map(String::as_str)
                    != Some(pid.as_str())
                {
                    return Err(CoreError::Validation(format!(
                        "{ERR_PREFIX}: review_route_probe '{pid}' is not the latest probe for route '{route_id}'"
                    )));
                }
                let probe_family = resolve_route_model_family(route).ok_or_else(|| {
                    CoreError::Validation(format!(
                        "{ERR_PREFIX}: review_route_probe '{pid}' route '{route_id}' has unknown model family"
                    ))
                })?;
                if reviewer_families.contains(&probe_family) {
                    return Err(CoreError::Validation(format!(
                        "{ERR_PREFIX}: review_route_probe '{pid}' belongs to active reviewer model family '{probe_family}'"
                    )));
                }
                failed_probe_families.insert(probe_family);
            }
            let alternate_families: BTreeSet<String> = verified_families
                .difference(&reviewer_families)
                .cloned()
                .collect();
            if !alternate_families.is_subset(&failed_probe_families) {
                let uncovered: Vec<&str> = alternate_families
                    .difference(&failed_probe_families)
                    .map(String::as_str)
                    .collect();
                return Err(CoreError::Validation(format!(
                    "{ERR_PREFIX}: failed_probe_ids must cover every verified alternate model family (missing: {uncovered:?})"
                )));
            }
            has_valid_failed_probes = true;
        }
    }

    let mut has_valid_overlap_note = false;
    if let Some(raw_overlap) = decision_obj
        .get("author_overlap_note")
        .filter(|v| !v.is_null())
    {
        if !raw_overlap.as_str().is_some_and(|s| !s.trim().is_empty()) {
            return Err(CoreError::Validation(format!(
                "{ERR_PREFIX}: field 'author_overlap_note' must be a non-empty string when provided"
            )));
        }
        let author_families: BTreeSet<String> = collect_workspace_author_lineage(snap)
            .into_iter()
            .map(|entry| entry.model_family)
            .filter(|family| family != "unknown")
            .collect();
        if verified_families.is_empty() || !verified_families.is_subset(&author_families) {
            return Err(CoreError::Validation(format!(
                "{ERR_PREFIX}: author_overlap_note is allowed only when authoring_provenance covers every verified live model family"
            )));
        }
        has_valid_overlap_note = true;
    }

    if !has_valid_failed_probes && !has_valid_overlap_note {
        return Err(CoreError::Validation(format!(
            "{ERR_PREFIX}: single_family_degraded post decision requires non-empty 'failed_probe_ids' for an alternate model family or a valid 'author_overlap_note'"
        )));
    }
    Ok(())
}

fn is_v7_cross_family_review_missing(
    snap: &StoreSnapshot,
    artifacts: Option<&ArtifactStore>,
    panel: PanelIndependence,
    active_post_decision: Option<&Map<String, Value>>,
) -> bool {
    let verified_families = collect_verified_live_model_families(snap);
    if verified_families.len() < 3 {
        return false;
    }
    match panel.standing {
        IndependenceStanding::CrossFamilyAttested => false,
        IndependenceStanding::SingleFamilyDegraded => active_post_decision.is_none_or(|dec| {
            validate_v7_degraded_post_decision(snap, artifacts, dec, &verified_families).is_err()
        }),
        IndependenceStanding::Bypassed
        | IndependenceStanding::UnknownIsolation
        | IndependenceStanding::Contaminated => true,
    }
}

fn build_problem_post_readiness(
    snap: &StoreSnapshot,
    artifacts: Option<&ArtifactStore>,
    verifier_dir_opt: Option<&Path>,
    aux_status: &V7AuxiliaryStatus,
    beta_deferral: Option<Vec<Value>>,
) -> Value {
    let meta = snap.get_record("problem_meta", "workspace");
    let has_v7_contracts = meta.is_some_and(has_meta_v7_contracts);
    let is_v8 = meta.is_some_and(is_meta_problem_review_v8);
    let (mut min_obs, has_slate, has_stmt, attempt_ok, mut open_ok) =
        evaluate_minimum_obligations(snap, artifacts, verifier_dir_opt);
    let min_obs_excluding_beta = min_obs.is_empty();
    let is_beta_deferred = beta_deferral.is_some();
    if let Some(beta_items) = beta_deferral {
        append_beta_venue_recheck_obligation(&mut min_obs, beta_items);
        open_ok = false;
    }
    let eval = evaluate_problem_reviews_detailed(snap, artifacts);
    let mut rev_obs = eval.obligations;
    let active_result_ids = eval.active_result_ids;
    let unresolved_objections = eval.unresolved_objections;

    let latest_post_decision = snap
        .events
        .iter()
        .flat_map(|e| e.changes.iter())
        .filter(|c| c.kind == "problem_decision")
        .map(|c| &c.value)
        .next_back();
    let decided_post =
        latest_post_decision.and_then(|d| d.get("action").and_then(Value::as_str)) == Some("post");
    let active_post_decision = latest_post_decision
        .filter(|_| decided_post)
        .and_then(Value::as_object);
    let panel = compute_problem_panel_independence(snap, artifacts, false);

    if has_v7_contracts {
        let verified_family_count = collect_verified_live_model_families(snap).len();
        append_v7_auxiliary_obligations(&mut rev_obs, aux_status, verified_family_count);
        if is_v7_cross_family_review_missing(snap, artifacts, panel, active_post_decision) {
            rev_obs.push(json!({"code": "problem_cross_family_review_required"}));
        }
    }

    let authoritative_post = has_stmt
        .then(|| find_authoritative_problem_post(snap))
        .flatten();
    let already_posted = authoritative_post.is_some();
    let active_post_id = authoritative_post
        .and_then(|p| p.get("id").or_else(|| p.get("problem_id")))
        .and_then(Value::as_str);
    let curr_stmt_id = find_current_statement(snap)
        .and_then(|s| s.get("id").and_then(Value::as_str).map(str::to_string));
    let correction_standing =
        compute_correction_standing(snap, active_post_id, curr_stmt_id.as_deref());
    let active_closed_report = is_v8.then(|| find_active_closed_report(snap)).flatten();

    let min_empty = min_obs.is_empty();
    let rev_empty = rev_obs.is_empty();

    min_obs.extend(rev_obs);
    if is_v8 && correction_standing.status != CorrectionStandingStatus::Clean {
        min_obs.push(json!({
            "code": "problem_correction_standing_blocked",
            "status": correction_standing.status.as_str(),
            "active_fact_ids": correction_standing.active_fact_ids,
        }));
    }
    if active_closed_report.is_some() && !already_posted {
        min_obs.push(json!({"code": "problem_closed_without_open_problem"}));
    }
    if is_v8
        && matches!(
            resolve_active_lineage_current_standing(snap),
            Some(OriginStanding::ExploratoryNovelConcept)
        )
    {
        min_obs.push(json!({"code": "problem_exploratory_cannot_post"}));
    }
    if !decided_post {
        min_obs.push(json!({"code": "problem_decision_missing"}));
    }
    if already_posted {
        min_obs.push(json!({"code": "problem_already_posted"}));
    }
    let obligations = deduplicate_obligations(min_obs);

    let milestone = if already_posted {
        "post"
    } else if active_closed_report.is_some() {
        "closed"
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
    let terminal = if already_posted {
        Some("problem_already_posted")
    } else if active_closed_report.is_some() {
        Some(TERMINAL_OUTCOME_CLOSED_NO_OPEN_PROBLEM)
    } else {
        None
    };
    let chains = project_review_chains(snap, authoritative_post);
    let source_kind = resolve_selected_candidate_source_kind(snap);

    let mut readiness = json!({
        "ready": obligations.is_empty(),
        "milestone": milestone,
        "already_posted": already_posted,
        "post": post_summary,
        "terminal": terminal,
        "chains": chains,
        "independence_standing": panel.standing.as_str(),
        "is_author_family_disjoint": panel.is_author_family_disjoint,
        "source_kind": source_kind,
        "obligations": obligations,
        "revision": snap.revision,
    });
    let snapshot_for_proj = is_v8.then(|| readiness.clone());
    if let Some(readiness_obj) = readiness.as_object_mut() {
        if let Some(standing_label) = aux_status.standing_label() {
            readiness_obj.insert(
                "auxiliary_claim_standing".into(),
                Value::String(standing_label.into()),
            );
        }
        if is_beta_deferred {
            readiness_obj.insert("beta_venue_deferred".into(), Value::Bool(true));
        }
        if is_v8 {
            if let Ok(cs_val) = serde_json::to_value(&correction_standing) {
                readiness_obj.insert("correction_standing".into(), cs_val);
            }
            let vrs = snap.list_kind("value_review");
            let active_results_vec =
                select_stage_reviews_for_workspace(snap, artifacts, &vrs, "result", 2);
            let openness_standing =
                derive_openness_standing(snap, is_beta_deferred, &correction_standing);
            let posted_statement_id = authoritative_post
                .and_then(|p| p.get("statement_id"))
                .and_then(Value::as_str)
                .map(str::to_string);
            let proto = extract_review_protocol(meta.unwrap_or(&Value::Null))
                .unwrap_or(PROBLEM_REVIEW_PROTOCOL_V8);
            if let Some(ref snap_readiness) = snapshot_for_proj
                && let Ok(proj) = build_admission_projection_value(AdmissionProjectionInput {
                    snap,
                    readiness: snap_readiness,
                    review_protocol: proto,
                    active_result_ids: &active_result_ids,
                    active_result_reviews: &active_results_vec,
                    unresolved_objections,
                    openness_standing,
                    correction_standing,
                    min_obs_excluding_beta,
                    rev_obs_empty: rev_empty,
                    active_closed_report,
                    post_id: active_post_id.map(str::to_string),
                    posted_statement_id,
                    auxiliary_claim_standing: aux_status.standing_label().map(str::to_string),
                })
            {
                readiness_obj.insert("admission_projection".into(), proj);
            }
        }
    }
    readiness
}

pub(crate) fn compute_problem_admission_projection_from_snapshot(
    snap: &StoreSnapshot,
    artifacts: Option<&ArtifactStore>,
    verifier_dir_opt: Option<&Path>,
) -> CoreResult<Value> {
    let meta = require_problem_meta(snap)?;
    let proto = extract_review_protocol(meta).unwrap_or(PROBLEM_REVIEW_PROTOCOL_V8);
    let aux_status = inspect_workspace_v7_auxiliary_status(snap, artifacts, verifier_dir_opt);
    let (is_beta_deferred, beta_items) = match artifacts {
        Some(art) => is_latest_openness_beta_venue_deferred(snap, art)?,
        None => (false, Vec::new()),
    };
    let readiness = build_problem_post_readiness(
        snap,
        artifacts,
        verifier_dir_opt,
        &aux_status,
        is_beta_deferred.then_some(beta_items),
    );
    if let Some(existing) = readiness.get("admission_projection") {
        return Ok(existing.clone());
    }
    let (min_obs, _, has_stmt, _, _) =
        evaluate_minimum_obligations(snap, artifacts, verifier_dir_opt);
    let eval = evaluate_problem_reviews_detailed(snap, artifacts);
    let rev_obs = eval.obligations;
    let active_result_ids = eval.active_result_ids;
    let unresolved_objections = eval.unresolved_objections;
    let authoritative_post = has_stmt
        .then(|| find_authoritative_problem_post(snap))
        .flatten();
    let active_post_id = authoritative_post
        .and_then(|p| p.get("id").or_else(|| p.get("problem_id")))
        .and_then(Value::as_str)
        .map(str::to_string);
    let posted_statement_id = authoritative_post
        .and_then(|p| p.get("statement_id"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let curr_stmt_id = find_current_statement(snap)
        .and_then(|s| s.get("id").and_then(Value::as_str).map(str::to_string));
    let correction_standing =
        compute_correction_standing(snap, active_post_id.as_deref(), curr_stmt_id.as_deref());
    let openness_standing = derive_openness_standing(snap, is_beta_deferred, &correction_standing);
    let vrs = snap.list_kind("value_review");
    let active_results_vec = select_stage_reviews_for_workspace(snap, artifacts, &vrs, "result", 2);
    let active_closed_report = find_active_closed_report(snap);
    build_admission_projection_value(AdmissionProjectionInput {
        snap,
        readiness: &readiness,
        review_protocol: proto,
        active_result_ids: &active_result_ids,
        active_result_reviews: &active_results_vec,
        unresolved_objections,
        openness_standing,
        correction_standing,
        min_obs_excluding_beta: min_obs.is_empty(),
        rev_obs_empty: rev_obs.is_empty(),
        active_closed_report,
        post_id: active_post_id,
        posted_statement_id,
        auxiliary_claim_standing: aux_status.standing_label().map(str::to_string),
    })
}

fn compute_problem_post_readiness_with_artifacts(
    snap: &StoreSnapshot,
    artifacts: &ArtifactStore,
    verifier_dir_opt: Option<&Path>,
) -> CoreResult<Value> {
    let aux_status = inspect_workspace_v7_auxiliary_status(snap, Some(artifacts), verifier_dir_opt);
    let (is_beta_deferred, beta_items) = is_latest_openness_beta_venue_deferred(snap, artifacts)?;
    Ok(build_problem_post_readiness(
        snap,
        Some(artifacts),
        verifier_dir_opt,
        &aux_status,
        is_beta_deferred.then_some(beta_items),
    ))
}

pub(crate) fn compute_problem_post_readiness_from_snapshot(
    snap: &StoreSnapshot,
    artifacts: Option<&ArtifactStore>,
) -> Value {
    let aux_status = inspect_workspace_v7_auxiliary_status(snap, artifacts, None);
    build_problem_post_readiness(snap, artifacts, None, &aux_status, None)
}

pub fn assess_problem_post_readiness(workspace: &Path) -> CoreResult<Value> {
    assess_problem_post_readiness_in_verifier_dir(workspace, None)
}

pub fn assess_problem_post_readiness_in_verifier_dir(
    workspace: &Path,
    verifier_dir: Option<&Path>,
) -> CoreResult<Value> {
    let store = ResearchStore::open(workspace, false)?;
    let artifacts = store.build_artifact_store();
    let snap = store.load_snapshot()?;
    let _ = require_problem_meta(&snap)?;
    compute_problem_post_readiness_with_artifacts(&snap, &artifacts, verifier_dir)
}

struct ExportBindingCandidate {
    is_prose_only: u8,
    is_missing_metadata: u8,
    has_mathml: u8,
    identifier: String,
    norm_doi: Option<String>,
    versioned_source_base: Option<String>,
    norm_title: String,
    author_surnames: BTreeSet<String>,
    value: Value,
}

struct ExportWorkIds {
    work_ids: Vec<String>,
    active_count: usize,
}

struct SearchDispositionScope {
    out_of_scope: BTreeSet<String>,
    other: BTreeSet<String>,
}

fn normalize_raw_doi(raw: &str) -> Option<String> {
    if let Some(doi) = extract_normalized_doi(raw) {
        return Some(doi);
    }
    let lower = raw.trim().to_ascii_lowercase();
    (lower.starts_with("10.") && lower.contains('/')).then_some(lower)
}

fn extract_versioned_source_base_key(raw: &str) -> Option<String> {
    let (spec, bare_id) = parse_prefixed_scholarly_work_id(raw)?;
    if !spec.has_version_suffix {
        return None;
    }
    let bare_lower = bare_id.to_ascii_lowercase();
    let base_lower = strip_version_suffix(&bare_lower);
    (!base_lower.is_empty()).then(|| format!("{}{}", spec.id_prefix, base_lower))
}

fn has_versioned_source_suffix(raw: &str) -> bool {
    let Some((spec, bare_id)) = parse_prefixed_scholarly_work_id(raw) else {
        return false;
    };
    if !spec.has_version_suffix {
        return false;
    }
    let bare_lower = bare_id.to_ascii_lowercase();
    let base_lower = strip_version_suffix(&bare_lower);
    !base_lower.is_empty() && base_lower != bare_lower
}

fn format_lowercase_versioned_source_id(raw: &str) -> Option<String> {
    let (spec, bare_id) = parse_prefixed_scholarly_work_id(raw)?;
    if !spec.has_version_suffix {
        return None;
    }
    Some(format!(
        "{}{}",
        spec.id_prefix,
        bare_id.to_ascii_lowercase()
    ))
}

fn has_title_and_authors(work: &Value) -> bool {
    let has_title = work
        .get("title")
        .and_then(Value::as_str)
        .is_some_and(|t| !t.trim().is_empty());
    let has_authors = work
        .get("authors")
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.iter()
                .any(|a| a.as_str().is_some_and(|s| !s.trim().is_empty()))
        });
    has_title && has_authors
}

fn extract_author_surnames(authors: Option<&Value>) -> BTreeSet<String> {
    let mut surnames = BTreeSet::new();
    let Some(arr) = authors.and_then(Value::as_array) else {
        return surnames;
    };
    for raw in arr.iter().filter_map(Value::as_str) {
        let folded: String = raw
            .nfkd()
            .filter(char::is_ascii)
            .map(|ch| {
                if ch.is_ascii_alphabetic() {
                    ch.to_ascii_lowercase()
                } else {
                    ' '
                }
            })
            .collect();
        if let Some(surname) = folded.split_whitespace().next_back() {
            surnames.insert(surname.to_string());
        }
    }
    surnames
}

fn is_duplicate_binding(a: &ExportBindingCandidate, b: &ExportBindingCandidate) -> bool {
    if let (Some(doi_a), Some(doi_b)) = (&a.norm_doi, &b.norm_doi)
        && doi_a == doi_b
    {
        return true;
    }
    if let (Some(base_a), Some(base_b)) = (&a.versioned_source_base, &b.versioned_source_base)
        && base_a == base_b
    {
        return true;
    }
    !a.norm_title.is_empty()
        && a.norm_title == b.norm_title
        && !a.author_surnames.is_empty()
        && a.author_surnames
            .iter()
            .any(|surname| b.author_surnames.contains(surname))
}

fn merge_duplicate_binding_metadata(
    winner: &mut ExportBindingCandidate,
    loser: &ExportBindingCandidate,
) {
    let Some(winner_obj) = winner.value.as_object_mut() else {
        return;
    };
    let Some(loser_obj) = loser.value.as_object() else {
        return;
    };
    let winner_missing_title = winner_obj
        .get("title")
        .and_then(Value::as_str)
        .is_none_or(|t| t.trim().is_empty());
    if winner_missing_title
        && let Some(loser_title) = loser_obj
            .get("title")
            .and_then(Value::as_str)
            .filter(|t| !t.trim().is_empty())
    {
        winner_obj.insert("title".into(), Value::String(loser_title.to_string()));
        winner.norm_title.clone_from(&loser.norm_title);
    }
    let winner_missing_authors = winner_obj
        .get("authors")
        .and_then(Value::as_array)
        .is_none_or(|arr| {
            arr.iter()
                .all(|a| a.as_str().is_none_or(|s| s.trim().is_empty()))
        });
    if winner_missing_authors
        && let Some(loser_authors) = loser_obj
            .get("authors")
            .and_then(Value::as_array)
            .filter(|arr| !arr.is_empty())
    {
        winner_obj.insert("authors".into(), Value::Array(loser_authors.clone()));
        winner.author_surnames.clone_from(&loser.author_surnames);
    }
    let same_versioned_base = winner.versioned_source_base.is_some()
        && winner.versioned_source_base == loser.versioned_source_base;
    let winner_ver = winner_obj
        .get("version_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    let loser_ver = loser_obj
        .get("version_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    if same_versioned_base
        && !has_versioned_source_suffix(winner_ver)
        && has_versioned_source_suffix(loser_ver)
    {
        winner_obj.insert("version_id".into(), Value::String(loser_ver.to_string()));
    }
}

#[must_use]
pub fn resolve_export_citation_bindings(snap: &StoreSnapshot, work_ids: &[String]) -> Vec<Value> {
    resolve_export_citation_bindings_prioritized(snap, work_ids, work_ids.len())
}

fn resolve_export_citation_bindings_prioritized(
    snap: &StoreSnapshot,
    work_ids: &[String],
    active_count: usize,
) -> Vec<Value> {
    let works = snap.list_kind("work");
    let correspondences = snap.list_kind("publication_correspondence");
    let mut seen = BTreeSet::new();
    let mut candidates = Vec::new();

    for (idx, raw_wid) in work_ids.iter().enumerate() {
        let wid = raw_wid.trim();
        if wid.is_empty() || !seen.insert(wid.to_string()) {
            continue;
        }
        let canonical_key = canonicalize_export_work_id(&works, wid);
        let work = works.get(wid).or_else(|| works.get(&canonical_key));
        let version_id = if has_versioned_source_suffix(wid) {
            format_lowercase_versioned_source_id(wid).unwrap_or_else(|| wid.to_string())
        } else {
            work.and_then(|w| {
                w.get("version_id")
                    .or_else(|| w.get("id"))
                    .and_then(Value::as_str)
            })
            .unwrap_or(wid)
            .to_string()
        };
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
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| normalize_raw_doi(s).unwrap_or_else(|| s.to_ascii_lowercase()));

        let matching_corr = correspondences.iter().find(|(_, corr)| {
            let matches_key = |field: &str| {
                corr.get(field).and_then(Value::as_str).is_some_and(|val| {
                    val == wid || val == canonical_key.as_str() || val == version_id.as_str()
                })
            };
            matches_key("work_id")
                || matches_key("version_id")
                || matches_key("from_work_id")
                || matches_key("source_work_id")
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
                doi = Some(
                    normalize_raw_doi(new_doi)
                        .unwrap_or_else(|| new_doi.trim().to_ascii_lowercase()),
                );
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

        let matching_citation_meta =
            find_latest_event_record(snap, "problem_citation_metadata", |meta| {
                meta.get("verification_status").and_then(Value::as_str)
                    == Some("verified_by_record")
                    && ["work_id", "version_id"].iter().any(|field| {
                        meta.get(*field).and_then(Value::as_str).is_some_and(|val| {
                            val.eq_ignore_ascii_case(wid)
                                || val.eq_ignore_ascii_case(&canonical_key)
                                || val.eq_ignore_ascii_case(&version_id)
                        })
                    })
            })
            .map(|(_, meta)| meta);
        if let Some(meta) = matching_citation_meta {
            if let Some(override_title) = meta
                .get("title")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
            {
                title = Some(override_title.to_string());
            }
            if let Some(override_authors) = meta
                .get("authors")
                .and_then(Value::as_array)
                .filter(|arr| !arr.is_empty())
            {
                authors = Value::Array(override_authors.clone());
            }
        }

        let norm_doi = doi
            .as_deref()
            .and_then(normalize_raw_doi)
            .or_else(|| normalize_raw_doi(wid))
            .or_else(|| normalize_raw_doi(&canonical_key));
        let versioned_source_base = extract_versioned_source_base_key(wid)
            .or_else(|| extract_versioned_source_base_key(&version_id))
            .or_else(|| extract_versioned_source_base_key(&canonical_key));
        let norm_title = title
            .as_deref()
            .map(normalize_title_for_match)
            .unwrap_or_default();
        let author_surnames = extract_author_surnames(Some(&authors));
        let has_mathml = u8::from(
            title
                .as_deref()
                .is_some_and(|t| t.to_ascii_lowercase().contains("<mml:")),
        );
        let value = json!({
            "identifier": wid,
            "version_id": version_id,
            "title": title,
            "authors": authors,
            "doi": doi,
            "upgraded": upgraded,
            "correspondence_id": correspondence_id,
        });
        let is_missing_metadata = u8::from(!has_title_and_authors(&value));
        candidates.push(ExportBindingCandidate {
            is_prose_only: u8::from(idx >= active_count),
            is_missing_metadata,
            has_mathml,
            identifier: wid.to_string(),
            norm_doi,
            versioned_source_base,
            norm_title,
            author_surnames,
            value,
        });
    }

    // Sort highest-priority representatives first so duplicate elimination is deterministic.
    candidates.sort_by(|a, b| {
        (
            a.is_prose_only,
            a.is_missing_metadata,
            a.has_mathml,
            a.identifier.as_str(),
        )
            .cmp(&(
                b.is_prose_only,
                b.is_missing_metadata,
                b.has_mathml,
                b.identifier.as_str(),
            ))
    });

    let mut kept: Vec<ExportBindingCandidate> = Vec::with_capacity(candidates.len());
    for candidate in candidates {
        if let Some(existing) = kept
            .iter_mut()
            .find(|existing| is_duplicate_binding(existing, &candidate))
        {
            merge_duplicate_binding_metadata(existing, &candidate);
        } else {
            kept.push(candidate);
        }
    }
    kept.into_iter().map(|candidate| candidate.value).collect()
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

fn canonicalize_export_work_id(works: &BTreeMap<String, Value>, raw_id: &str) -> String {
    let trimmed = raw_id.trim();
    if works.contains_key(trimmed) {
        return trimmed.to_string();
    }
    if let Some(norm_doi) = normalize_raw_doi(trimmed)
        && let Some((_, key)) = works
            .iter()
            .filter_map(|(k, w)| {
                let matches = normalize_raw_doi(k).as_deref() == Some(norm_doi.as_str())
                    || w.get("doi")
                        .and_then(Value::as_str)
                        .and_then(normalize_raw_doi)
                        .as_deref()
                        == Some(norm_doi.as_str());
                matches.then_some((u8::from(!has_title_and_authors(w)), k.as_str()))
            })
            .min()
    {
        return key.to_string();
    }
    if let Some(target_base) = extract_versioned_source_base_key(trimmed)
        && let Some((_, key)) = works
            .iter()
            .filter_map(|(k, w)| {
                let key_base = extract_versioned_source_base_key(k);
                let ver = w.get("version_id").and_then(Value::as_str).map(str::trim);
                let ver_base = ver.and_then(extract_versioned_source_base_key);
                if key_base.as_deref() != Some(target_base.as_str())
                    && ver_base.as_deref() != Some(target_base.as_str())
                {
                    return None;
                }
                let rank: u8 = if k.eq_ignore_ascii_case(trimmed) {
                    0
                } else if ver.is_some_and(|v| v.eq_ignore_ascii_case(trimmed)) {
                    1
                } else if has_title_and_authors(w) {
                    2
                } else {
                    3
                };
                Some((rank, k.as_str()))
            })
            .min()
    {
        return key.to_string();
    }
    trimmed.to_string()
}

fn resolve_export_work_id(works: &BTreeMap<String, Value>, raw_id: &str) -> String {
    let trimmed = raw_id.trim();
    let canonical = canonicalize_export_work_id(works, trimmed);
    if has_versioned_source_suffix(trimmed)
        && !trimmed.eq_ignore_ascii_case(&canonical)
        && let Some(versioned) = format_lowercase_versioned_source_id(trimmed)
    {
        versioned
    } else {
        canonical
    }
}

fn collect_work_ids_from_evidence_array(
    readings: &BTreeMap<String, Value>,
    works: &BTreeMap<String, Value>,
    entries: &[Value],
    out: &mut BTreeSet<String>,
) {
    for entry in entries {
        let kind = entry.get("kind").and_then(Value::as_str);
        let is_reading = kind == Some("reading")
            || (kind == Some("record")
                && entry.get("record_kind").and_then(Value::as_str) == Some("reading"));
        if !is_reading {
            continue;
        }
        if let Some(vid) = entry
            .get("version_id")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            out.insert(resolve_export_work_id(works, vid));
            continue;
        }
        if let Some(rid) = entry
            .get("reading_id")
            .or_else(|| entry.get("id"))
            .and_then(Value::as_str)
            .and_then(|rid| readings.get(rid))
            .and_then(|rec| rec.get("version_id").and_then(Value::as_str))
            .filter(|s| !s.trim().is_empty())
        {
            out.insert(resolve_export_work_id(works, rid));
        }
    }
}

fn is_prose_token_delimiter(ch: char) -> bool {
    ch.is_whitespace()
        || matches!(
            ch,
            '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>' | '"' | '\'' | ',' | ';'
        )
}

fn extract_normalized_url_host(raw_url: &str) -> Option<String> {
    let parsed = Url::parse(raw_url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    Some(host.strip_prefix("www.").unwrap_or(&host).to_string())
}

fn is_preceded_by_other_source_qualifier(prefix_lower: &str, source_id: &str) -> bool {
    let trimmed_end = prefix_lower.trim_end();
    let token_start = prefix_lower
        .rfind(is_prose_token_delimiter)
        .map_or(0, |idx| {
            prefix_lower[idx..]
                .chars()
                .next()
                .map_or(prefix_lower.len(), |ch| idx + ch.len_utf8())
        });
    let current_token = &prefix_lower[token_start..];
    if current_token.contains("://") {
        let is_same_source_url = SCHOLARLY_SOURCES
            .iter()
            .find(|spec| spec.source_id == source_id)
            .and_then(|spec| spec.abs_base_url)
            .and_then(extract_normalized_url_host)
            .is_some_and(|same_host| {
                extract_normalized_url_host(current_token)
                    .is_some_and(|tok_host| tok_host == same_host)
            });
        if !is_same_source_url {
            return true;
        }
    }
    let token_without_scheme = current_token
        .strip_prefix("https://")
        .or_else(|| current_token.strip_prefix("http://"))
        .unwrap_or(current_token);
    let token_without_www = token_without_scheme
        .strip_prefix("www.")
        .unwrap_or(token_without_scheme);
    let token_authority = token_without_www
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("");
    let token_host_port = token_authority
        .rsplit('@')
        .next()
        .unwrap_or(token_authority);
    let token_host = token_host_port.split(':').next().unwrap_or("");

    SCHOLARLY_SOURCES
        .iter()
        .filter(|other| other.source_id != source_id)
        .any(|other| {
            trimmed_end.ends_with(other.id_prefix)
                || other
                    .abs_base_url
                    .and_then(extract_normalized_url_host)
                    .is_some_and(|peer_host| !peer_host.is_empty() && token_host == peer_host)
        })
}

fn contains_source_url_for_work(
    haystack_lower: &str,
    source_id: &str,
    bare_lower: &str,
    base_lower: &str,
) -> bool {
    haystack_lower.split(is_prose_token_delimiter).any(|token| {
        let trimmed = token.trim_end_matches('.');
        let cleaned = trimmed.strip_prefix("url:").unwrap_or(trimmed);
        let Some((tok_spec, tok_bare)) = parse_persistent_source_abs_url(cleaned, true) else {
            return false;
        };
        if tok_spec.source_id != source_id {
            return false;
        }
        let tok_bare_lower = tok_bare.to_ascii_lowercase();
        let tok_base_lower = strip_version_suffix(&tok_bare_lower);
        tok_bare_lower == bare_lower || (!base_lower.is_empty() && tok_base_lower == base_lower)
    })
}

fn contains_ascii_case_insensitive_token(
    haystack_lower: &str,
    needle_lower: &str,
    excluded_peer_source_id: Option<&str>,
) -> bool {
    if needle_lower.is_empty() {
        return false;
    }
    let bytes = haystack_lower.as_bytes();
    let mut offset = 0usize;
    while let Some(pos) = haystack_lower[offset..].find(needle_lower) {
        let start = offset + pos;
        let end = start + needle_lower.len();
        let left_ok = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
        let right_ok = end == bytes.len()
            || !bytes[end].is_ascii_alphanumeric()
            || (needle_lower.contains('.') && bytes[end] == b'v');
        let qualifier_ok = excluded_peer_source_id.is_none_or(|source_id| {
            !is_preceded_by_other_source_qualifier(&haystack_lower[..start], source_id)
        });
        if left_ok && right_ok && qualifier_ok {
            return true;
        }
        offset = haystack_lower[start..]
            .chars()
            .next()
            .map_or(bytes.len(), |c| start + c.len_utf8());
    }
    false
}

fn collect_work_match_keys(
    raw_id: &str,
    work: Option<&Value>,
    works: &BTreeMap<String, Value>,
) -> Vec<String> {
    let mut keys = Vec::new();
    let trimmed = raw_id.trim();
    if !trimmed.is_empty() {
        keys.push(format!("id:{}", trimmed.to_ascii_lowercase()));
    }
    let canonical = canonicalize_export_work_id(works, trimmed);
    if !canonical.is_empty() {
        keys.push(format!("id:{}", canonical.to_ascii_lowercase()));
    }
    if let Some(doi) = normalize_raw_doi(trimmed) {
        keys.push(format!("doi:{doi}"));
    }
    if let Some(base_key) = extract_versioned_source_base_key(trimmed) {
        keys.push(base_key);
    }
    let resolved = work
        .or_else(|| works.get(trimmed))
        .or_else(|| works.get(&canonical));
    if let Some(entry) = resolved {
        if let Some(doi) = entry
            .get("doi")
            .and_then(Value::as_str)
            .and_then(normalize_raw_doi)
        {
            keys.push(format!("doi:{doi}"));
        }
        if let Some(vid) = entry
            .get("version_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            keys.push(format!("id:{}", vid.to_ascii_lowercase()));
            if let Some(base_key) = extract_versioned_source_base_key(vid) {
                keys.push(base_key);
            }
        }
    }
    keys
}

fn collect_search_disposition_scope(
    snap: &StoreSnapshot,
    works: &BTreeMap<String, Value>,
) -> SearchDispositionScope {
    let mut out_of_scope = BTreeSet::new();
    let mut other = BTreeSet::new();
    for search in snap.list_kind("literature_search").values() {
        if let Some(disps) = search.get("dispositions").and_then(Value::as_object) {
            for (wid, dval) in disps {
                if let Some(disp) = dval.as_str().map(str::trim) {
                    let target = if disp == "out_of_scope" {
                        &mut out_of_scope
                    } else {
                        &mut other
                    };
                    target.extend(collect_work_match_keys(wid, None, works));
                }
            }
        }
    }
    SearchDispositionScope {
        out_of_scope,
        other,
    }
}

fn is_strictly_out_of_scope(keys: &[String], scope: &SearchDispositionScope) -> bool {
    keys.iter().any(|k| scope.out_of_scope.contains(k))
        && !keys.iter().any(|k| scope.other.contains(k))
}

fn find_latest_attempt_for_statement<'a>(
    snap: &'a StoreSnapshot,
    stmt_id: &str,
) -> Option<&'a Value> {
    let is_for_stmt =
        |rec: &Value| rec.get("statement_id").and_then(Value::as_str) == Some(stmt_id);
    snap.events
        .iter()
        .rev()
        .flat_map(|event| event.changes.iter().rev())
        .filter(|change| change.kind == "problem_attempt")
        .find_map(|change| {
            snap.get_record("problem_attempt", &change.key)
                .filter(|rec| is_for_stmt(rec))
        })
        .or_else(|| {
            snap.records.get("problem_attempt").and_then(|entries| {
                entries
                    .values()
                    .rev()
                    .map(|record| &record.value)
                    .find(|rec| is_for_stmt(rec))
            })
        })
}

fn collect_acquired_works_cited_in_prose(
    works: &BTreeMap<String, Value>,
    prose_parts: &[&str],
    disposition_scope: &SearchDispositionScope,
    out: &mut BTreeSet<String>,
) {
    if works.is_empty() || prose_parts.is_empty() {
        return;
    }
    let haystack_lower = prose_parts.join("\n").to_ascii_lowercase();
    for (work_key, work_val) in works {
        let match_keys = collect_work_match_keys(work_key, Some(work_val), works);
        if is_strictly_out_of_scope(&match_keys, disposition_scope) {
            continue;
        }
        let mut matched = false;
        let key_lower = work_key.to_ascii_lowercase();
        if contains_ascii_case_insensitive_token(&haystack_lower, &key_lower, None) {
            matched = true;
        }
        if !matched
            && let Some((spec, bare_id)) = parse_prefixed_scholarly_work_id(work_key)
            && spec.has_version_suffix
        {
            let bare_lower = bare_id.to_ascii_lowercase();
            let base_lower = strip_version_suffix(&bare_lower);
            let has_base = !base_lower.is_empty();
            let prefixed_base = format!("{}{}", spec.id_prefix, base_lower);
            matched = (has_base
                && contains_ascii_case_insensitive_token(&haystack_lower, &prefixed_base, None))
                || contains_source_url_for_work(
                    &haystack_lower,
                    spec.source_id,
                    &bare_lower,
                    &base_lower,
                )
                || (spec.source_id == "arxiv"
                    && (contains_ascii_case_insensitive_token(
                        &haystack_lower,
                        &bare_lower,
                        Some(spec.source_id),
                    ) || (has_base
                        && contains_ascii_case_insensitive_token(
                            &haystack_lower,
                            &base_lower,
                            Some(spec.source_id),
                        ))));
        }
        if !matched && let Some(norm_doi) = extract_normalized_doi(work_key) {
            matched = contains_ascii_case_insensitive_token(&haystack_lower, &norm_doi, None);
        }
        if !matched
            && let Some(doi) = work_val
                .get("doi")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| s.starts_with("10."))
        {
            matched = contains_ascii_case_insensitive_token(&haystack_lower, &doi, None);
        }
        if matched {
            out.insert(work_key.clone());
        }
    }
}

fn collect_export_work_ids(
    snap: &StoreSnapshot,
    stmt: &Value,
    value_rec: Option<&Value>,
) -> ExportWorkIds {
    let works = snap.list_kind("work");
    let readings = snap.list_kind("reading");
    let mut raw_ids = BTreeSet::new();
    let mut prose_parts: Vec<&str> = Vec::new();
    collect_referenced_work_ids_from_doc(stmt, &mut raw_ids);
    for field in ["statement", "statement_details", "resolution_criteria"] {
        if let Some(text) = stmt.get(field).and_then(Value::as_str) {
            prose_parts.push(text);
        }
    }
    let stmt_id = stmt.get("id").and_then(Value::as_str).unwrap_or("");
    let mut active_ids: BTreeSet<String> = raw_ids
        .into_iter()
        .map(|id| resolve_export_work_id(&works, &id))
        .collect();
    if let Some(val) = value_rec {
        let mut val_raw = BTreeSet::new();
        collect_referenced_work_ids_from_doc(val, &mut val_raw);
        for id in val_raw {
            active_ids.insert(resolve_export_work_id(&works, &id));
        }
        for sec in ["motivation", "current_state", "changes_if_resolved"] {
            if let Some(paragraphs) = val.get(sec).and_then(Value::as_array) {
                for p in paragraphs {
                    if let Some(text) = p.get("text").and_then(Value::as_str) {
                        prose_parts.push(text);
                    }
                    if let Some(evs) = p.get("evidence").and_then(Value::as_array) {
                        collect_work_ids_from_evidence_array(
                            &readings,
                            &works,
                            evs,
                            &mut active_ids,
                        );
                    }
                }
            }
        }
        if let Some(accounts) = val.get("accounts").and_then(Value::as_object) {
            for sec_val in accounts.values() {
                if let Some(items) = sec_val.as_array() {
                    for item in items {
                        if let Some(evs) = item.get("evidence").and_then(Value::as_array) {
                            collect_work_ids_from_evidence_array(
                                &readings,
                                &works,
                                evs,
                                &mut active_ids,
                            );
                        }
                    }
                }
            }
        }
    }
    if let Some(att) = find_latest_attempt_for_statement(snap, stmt_id)
        && let Some(att_readings) = att
            .get("literature")
            .and_then(|l| l.get("readings"))
            .and_then(Value::as_array)
    {
        for r in att_readings {
            if let Some(vid) = r.get("version_id").and_then(Value::as_str) {
                active_ids.insert(resolve_export_work_id(&works, vid));
            }
        }
    }
    let disposition_scope = collect_search_disposition_scope(snap, &works);
    let mut prose_ids = BTreeSet::new();
    collect_acquired_works_cited_in_prose(&works, &prose_parts, &disposition_scope, &mut prose_ids);
    let active_count = active_ids.len();
    let mut work_ids: Vec<String> = Vec::with_capacity(active_count + prose_ids.len());
    work_ids.extend(active_ids.iter().cloned());
    for pid in prose_ids {
        if !active_ids.contains(&pid) {
            work_ids.push(pid);
        }
    }
    ExportWorkIds {
        work_ids,
        active_count,
    }
}

fn collapse_single_line_text(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn extract_export_binding_year(snap: &StoreSnapshot, identifier: &str) -> Option<String> {
    let works = snap.list_kind("work");
    let canonical_key = canonicalize_export_work_id(&works, identifier);
    let work = works
        .get(identifier)
        .or_else(|| works.get(&canonical_key))?;
    if let Some(year_val) = work.get("year") {
        if let Some(n) = year_val.as_i64() {
            return Some(n.to_string());
        }
        if let Some(s) = year_val.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            return Some(s.to_string());
        }
    }
    let meta_match = find_latest_event_record(snap, "problem_citation_metadata", |m| {
        ["work_id", "version_id"].iter().any(|field| {
            m.get(*field).and_then(Value::as_str).is_some_and(|vid| {
                vid.eq_ignore_ascii_case(identifier) || vid.eq_ignore_ascii_case(&canonical_key)
            })
        })
    })
    .map(|(_, m)| m);
    meta_match.and_then(|m| {
        m.get("year").and_then(|y| {
            y.as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| y.as_i64().map(|n| n.to_string()))
        })
    })
}

fn format_post_ready_locator(binding: &Value) -> Option<String> {
    if let Some(doi) = binding
        .get("doi")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && let Ok(norm) = normalize_citation_locator("citation.locator", doi)
    {
        return Some(norm);
    }
    let ident = binding
        .get("identifier")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let raw_candidate = if let Some((spec, bare_id)) = parse_prefixed_scholarly_work_id(ident) {
        match spec.source_id {
            "arxiv" => format!("arXiv:{bare_id}"),
            "doi" | "crossref" | "datacite" => {
                return extract_normalized_doi(ident)
                    .and_then(|doi| normalize_citation_locator("citation.locator", &doi).ok());
            }
            "pubmed" => {
                if !bare_id.is_empty()
                    && bare_id.bytes().all(|b| b.is_ascii_digit())
                    && let Some(abs_url) = format_persistent_abs_url(spec, bare_id)
                {
                    abs_url
                } else {
                    return None;
                }
            }
            "iacr" => {
                if is_valid_iacr_bare_id(bare_id)
                    && let Some(abs_url) = format_persistent_abs_url(spec, bare_id)
                {
                    abs_url
                } else {
                    return None;
                }
            }
            _ => {
                if spec.is_persistent_locator
                    && is_valid_persistent_bare_id(bare_id)
                    && let Some(abs_url) = format_persistent_abs_url(spec, bare_id)
                {
                    abs_url
                } else {
                    ident.to_string()
                }
            }
        }
    } else if let Some(doi) = extract_normalized_doi(ident) {
        doi
    } else if let Some(rest) = ident
        .get(..4)
        .filter(|p| p.eq_ignore_ascii_case("url:"))
        .map(|_| ident[4..].trim())
    {
        rest.to_string()
    } else {
        ident.to_string()
    };
    normalize_citation_locator("citation.locator", &raw_candidate).ok()
}

fn build_post_citation_entries_and_refs(
    snap: &StoreSnapshot,
    bindings: &[Value],
) -> (Vec<Value>, Vec<Value>) {
    let mut post_entries = Vec::new();
    let mut lookup_refs = Vec::new();
    for binding in bindings {
        let ident = binding
            .get("identifier")
            .and_then(Value::as_str)
            .unwrap_or("");
        let authors: Vec<String> = binding
            .get("authors")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(collapse_single_line_text)
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let title = binding
            .get("title")
            .and_then(Value::as_str)
            .map(collapse_single_line_text)
            .filter(|s| !s.is_empty());
        let year = extract_export_binding_year(snap, ident);
        let doi = binding
            .get("doi")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|d| normalize_citation_locator("citation.locator", d).ok());
        let prefixed_source = parse_prefixed_scholarly_work_id(ident);
        let arxiv_id = prefixed_source
            .filter(|(spec, _)| spec.source_id == "arxiv")
            .map(|(_, bare_id)| bare_id.to_string());
        let hexagon_id = prefixed_source
            .filter(|(spec, bare_id)| {
                spec.source_id == "hexagon" && is_valid_persistent_bare_id(bare_id)
            })
            .map(|(_, bare_id)| bare_id.to_string());

        let mut bib = Map::new();
        if let Some(ref d) = doi {
            bib.insert("doi".into(), Value::String(d.clone()));
        }
        if let Some(ref ax) = arxiv_id {
            bib.insert("arxivId".into(), Value::String(ax.clone()));
        }
        if let Some(ref hx) = hexagon_id {
            bib.insert("hexagonId".into(), Value::String(hx.clone()));
        }
        if let Some(ref t) = title {
            bib.insert("title".into(), Value::String(t.clone()));
        }
        if !authors.is_empty() {
            bib.insert("authors".into(), json!(authors));
        }
        if let Some(ref y) = year {
            bib.insert("year".into(), Value::String(y.clone()));
        }
        if !bib.is_empty() {
            lookup_refs.push(json!({ "bibliography": Value::Object(bib) }));
        }

        if let Some(locator) = format_post_ready_locator(binding) {
            let mut parts = Vec::new();
            if !authors.is_empty() {
                parts.push(authors.join(", "));
            }
            if let Some(ref t) = title {
                parts.push(t.trim_end_matches('.').to_string());
            }
            if let Some(ref y) = year {
                parts.push(y.clone());
            }
            let mut citation = parts.join(". ");
            if citation.is_empty() {
                citation = format!("Reference {locator}");
            } else if count_utf16_units(&citation) < 10 {
                citation = format!("{citation} ({locator})");
            }
            if count_utf16_units(&citation) > 1000 {
                let mut truncated = String::new();
                let mut units = 0usize;
                for ch in citation.chars() {
                    let next = units + ch.len_utf16();
                    if next > 1000 {
                        break;
                    }
                    truncated.push(ch);
                    units = next;
                }
                citation = truncated.trim_end().to_string();
            }
            post_entries.push(json!({
                "citation": citation,
                "locator": locator,
            }));
        }
    }
    (post_entries, lookup_refs)
}

fn join_value_section_markdown(value_rec: &Value, section: &str) -> Option<String> {
    let paragraphs = value_rec.get(section)?.as_array()?;
    let parts: Vec<&str> = paragraphs
        .iter()
        .filter_map(|p| p.get("text").and_then(Value::as_str))
        .collect();
    (!parts.is_empty()).then(|| parts.join("\n\n"))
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

fn ensure_safe_dir_step(base: &Path, anchor: &Path, part: &std::ffi::OsStr) -> CoreResult<PathBuf> {
    let next = base.join(part);
    match fs::create_dir(&next) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
        Err(err) => return Err(CoreError::format_io(&next, err)),
    }
    let meta = fs::symlink_metadata(&next).map_err(|e| CoreError::format_io(&next, e))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(CoreError::Validation(format!(
            "problem_export_invalid: refusing symlink or non-directory ancestor '{}'",
            next.display()
        )));
    }
    let canon_next = fs::canonicalize(&next).map_err(|e| CoreError::format_io(&next, e))?;
    if !canon_next.starts_with(anchor) {
        return Err(CoreError::Usage(format!(
            "problem export destination must reside under {}",
            anchor.display()
        )));
    }
    Ok(canon_next)
}

fn claim_export_destination(
    workspace: &Path,
    destination: Option<&Path>,
    export_digest: &str,
) -> CoreResult<PathBuf> {
    let canon_ws = fs::canonicalize(workspace).map_err(|e| CoreError::format_io(workspace, e))?;
    let raw_exports_root =
        normalize_lexical_path(&workspace.join("final").join("problem").join("exports"));
    let canon_exports_lex = canon_ws.join("final").join("problem").join("exports");

    let rel_parts_opt: Option<Vec<OsString>> = match destination {
        Some(raw) => {
            let joined = if raw.is_absolute() {
                raw.to_path_buf()
            } else {
                workspace.join(raw)
            };
            let norm = normalize_lexical_path(&joined);
            let rel = norm
                .strip_prefix(&raw_exports_root)
                .or_else(|_| norm.strip_prefix(&canon_exports_lex))
                .map_err(|_| {
                    CoreError::Usage(format!(
                        "problem export destination must reside under {}",
                        raw_exports_root.display()
                    ))
                })?;
            let mut parts = Vec::new();
            for comp in rel.components() {
                match comp {
                    Component::Normal(part) => parts.push(part.to_os_string()),
                    _ => {
                        return Err(CoreError::Usage(format!(
                            "problem export destination must reside under {}",
                            raw_exports_root.display()
                        )));
                    }
                }
            }
            if parts.is_empty() {
                return Err(CoreError::Usage(format!(
                    "problem export destination must reside under {}",
                    raw_exports_root.display()
                )));
            }
            Some(parts)
        }
        None => None,
    };

    let mut exports_cur = canon_ws.clone();
    for seg in ["final", "problem"] {
        exports_cur = ensure_safe_dir_step(&exports_cur, &canon_ws, seg.as_ref())?;
    }
    let exports_root = exports_cur.join("exports");
    ensure_private_dir(&exports_root)?;
    let canon_root =
        fs::canonicalize(&exports_root).map_err(|e| CoreError::format_io(&exports_root, e))?;
    if !canon_root.starts_with(&canon_ws) {
        return Err(CoreError::Usage(format!(
            "problem export root must reside under {}",
            canon_ws.display()
        )));
    }

    let claimed = if let Some(rel_parts) = rel_parts_opt {
        let mut deepest_existing = canon_root.clone();
        let mut probe = canon_root.clone();
        let mut hit_missing = false;
        for part in &rel_parts {
            probe.push(part);
            if hit_missing {
                continue;
            }
            match fs::symlink_metadata(&probe) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() || !meta.is_dir() {
                        return Err(CoreError::Validation(format!(
                            "problem_export_invalid: refusing symlink or non-directory path '{}'",
                            probe.display()
                        )));
                    }
                    deepest_existing = probe.clone();
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    hit_missing = true;
                }
                Err(err) => return Err(CoreError::format_io(&probe, err)),
            }
        }
        let canon_ancestor = fs::canonicalize(&deepest_existing)
            .map_err(|e| CoreError::format_io(&deepest_existing, e))?;
        if !canon_ancestor.starts_with(&canon_root) {
            return Err(CoreError::Usage(format!(
                "problem export destination must reside under {}",
                canon_root.display()
            )));
        }
        let Some((leaf, parents)) = rel_parts.split_last() else {
            return Err(CoreError::Usage(format!(
                "problem export destination must reside under {}",
                canon_root.display()
            )));
        };
        let mut parent = canon_root.clone();
        for part in parents {
            parent = ensure_safe_dir_step(&parent, &canon_root, part)?;
        }
        let candidate = parent.join(leaf);
        match fs::create_dir(&candidate) {
            Ok(()) => candidate,
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                return Err(CoreError::Validation(format!(
                    "problem_export_exists: export destination '{}' already exists",
                    candidate.display()
                )));
            }
            Err(err) => return Err(CoreError::format_io(&candidate, err)),
        }
    } else {
        let short = export_digest.get(..16).unwrap_or(export_digest);
        let mut found = None;
        let mut suffix: u32 = 1;
        for _ in 0..MAX_AUTO_EXPORT_ATTEMPTS {
            let name = if suffix == 1 {
                short.to_string()
            } else {
                format!("{short}-{suffix}")
            };
            let candidate = canon_root.join(name);
            match fs::create_dir(&candidate) {
                Ok(()) => {
                    found = Some(candidate);
                    break;
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                    suffix = suffix.checked_add(1).ok_or_else(|| {
                        CoreError::Validation(
                            "problem_export_exists: export directory suffix overflow".into(),
                        )
                    })?;
                }
                Err(err) => return Err(CoreError::format_io(&candidate, err)),
            }
        }
        found.ok_or_else(|| {
            CoreError::Validation(format!(
                "problem_export_exists: exhausted {MAX_AUTO_EXPORT_ATTEMPTS} export directory attempts for '{short}'"
            ))
        })?
    };

    let meta = fs::symlink_metadata(&claimed).map_err(|e| CoreError::format_io(&claimed, e))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(CoreError::Validation(format!(
            "problem_export_invalid: refusing symlink or non-directory destination '{}'",
            claimed.display()
        )));
    }
    let canon_dest = fs::canonicalize(&claimed).map_err(|e| CoreError::format_io(&claimed, e))?;
    if !canon_dest.starts_with(&canon_root) || canon_dest == canon_root {
        return Err(CoreError::Usage(format!(
            "problem export destination must reside under {}",
            canon_root.display()
        )));
    }
    Ok(canon_dest)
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
    let manifest_bytes = read_regular_file_capped(&manifest_path, MAX_EXPORT_JSON_BYTES)?;
    let export_digest = compute_sha256_hex(&manifest_bytes);
    if let Some(exp_ed) = expected_export_digest {
        validate_sha256_hex(exp_ed)?;
        if export_digest != exp_ed {
            return Err(CoreError::Validation(format!(
                "problem_export_digest_mismatch: expected export_digest '{exp_ed}', found '{export_digest}'"
            )));
        }
    }

    let manifest_raw = std::str::from_utf8(&manifest_bytes).map_err(|_| {
        CoreError::Validation("problem_export_invalid: manifest.json is not valid UTF-8".into())
    })?;
    let manifest = parse_strict_json(manifest_raw, DEFAULT_JSON_MAX_DEPTH)?;
    let mobj = require_obj(&manifest, "export manifest")?;
    let export_kind = mobj
        .get("export_kind")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CoreError::Validation(
                "problem_export_invalid: export manifest missing string 'export_kind'".into(),
            )
        })?;
    if !EXPORT_KINDS.contains(&export_kind) {
        return Err(CoreError::Validation(format!(
            "problem_export_invalid: invalid export_kind '{export_kind}' (expected one of: {})",
            EXPORT_KINDS.join(", ")
        )));
    }
    let manifest_stmt_digest = mobj
        .get("statement_digest")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CoreError::Validation("missing or empty string field 'statement_digest'".into())
        })?;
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
    for required in REQUIRED_EXPORT_FILES {
        if !files_obj.contains_key(*required) {
            return Err(CoreError::Validation(format!(
                "problem_export_files_mismatch: export manifest.files missing required '{required}'"
            )));
        }
    }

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
        if name != "manifest.json"
            && (name != PUBLIC_CLAIM_LINKS_FILE_NAME || files_obj.contains_key(&name))
        {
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

    let stmt_path = canon_dir.join("statement.json");
    let stmt_bytes = read_regular_file_capped(&stmt_path, MAX_EXPORT_JSON_BYTES)?;
    let expected_stmt_hash = files_obj
        .get("statement.json")
        .and_then(Value::as_str)
        .unwrap_or("");
    if compute_sha256_hex(&stmt_bytes) != expected_stmt_hash {
        return Err(CoreError::Validation(
            "problem_export_file_corrupt: 'statement.json' changed during verification".into(),
        ));
    }
    let stmt_raw = std::str::from_utf8(&stmt_bytes).map_err(|_| {
        CoreError::Validation("problem_export_invalid: statement.json is not valid UTF-8".into())
    })?;
    let stmt_val = parse_strict_json(stmt_raw, DEFAULT_JSON_MAX_DEPTH)?;
    let computed_stmt_digest = compute_statement_digest(&stmt_val)?;
    if computed_stmt_digest != manifest_stmt_digest {
        return Err(CoreError::Validation(format!(
            "problem_export_statement_mismatch: statement.json digest '{computed_stmt_digest}' differs from manifest statement_digest '{manifest_stmt_digest}'"
        )));
    }
    Ok((export_digest, manifest))
}

fn extract_string_array_at_pointer(value: &Value, pointer: &str) -> Vec<String> {
    value
        .pointer(pointer)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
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
    let artifacts = store.build_artifact_store();
    let snap = store.load_snapshot()?;
    let has_v7_contracts = snap
        .get_record("problem_meta", "workspace")
        .is_some_and(has_meta_v7_contracts);
    let stmt = find_current_statement(&snap)
        .ok_or_else(|| CoreError::Validation("problem_statement_missing".into()))?;
    let aux_status = inspect_workspace_v7_auxiliary_status(&snap, Some(&artifacts), None);
    let (is_beta_deferred, beta_items) = is_latest_openness_beta_venue_deferred(&snap, &artifacts)?;
    let mut readiness = build_problem_post_readiness(
        &snap,
        Some(&artifacts),
        None,
        &aux_status,
        is_beta_deferred.then_some(beta_items),
    );
    if export_kind == "problem" && readiness.get("ready").and_then(Value::as_bool) != Some(true) {
        return Err(CoreError::Validation(format!(
            "problem_not_ready_to_export: cannot export with --kind problem while readiness is false (unresolved obligations: {}); pass --kind problem-override only with explicit override authorization",
            readiness["obligations"]
        )));
    }
    let is_override_export = export_kind == "problem-override";
    let panel = compute_problem_panel_independence(&snap, Some(&artifacts), is_override_export);
    if is_override_export && let Some(readiness_obj) = readiness.as_object_mut() {
        readiness_obj.insert(
            "independence_standing".into(),
            Value::String(panel.standing.as_str().to_string()),
        );
        readiness_obj.insert(
            "is_author_family_disjoint".into(),
            Value::Bool(panel.is_author_family_disjoint),
        );
    }
    let value_rec = if has_v7_contracts {
        find_active_problem_value(&snap).cloned()
    } else {
        snap.find_latest_record("problem_value").cloned()
    };
    let stmt_digest = compute_statement_digest(&stmt)?;

    let mut emitted_files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    emitted_files.insert(
        "statement.json".into(),
        encode_canonical_json(&stmt)?.into_bytes(),
    );
    emitted_files.insert(
        "readiness.json".into(),
        encode_canonical_json(&readiness)?.into_bytes(),
    );
    emitted_files.insert(
        "value.json".into(),
        encode_canonical_json(value_rec.as_ref().unwrap_or(&Value::Null))?.into_bytes(),
    );
    if let Some(title) = stmt.get("title").and_then(Value::as_str) {
        emitted_files.insert("title.txt".into(), title.as_bytes().to_vec());
    }
    if let Some(body) = stmt.get("statement").and_then(Value::as_str) {
        let statement_md = match stmt
            .get("statement_details")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            Some(details) => format!("{body}\n\n---\n\n{details}"),
            None => body.to_string(),
        };
        emitted_files.insert("statement.md".into(), statement_md.into_bytes());
    }
    if let Some(criteria) = stmt.get("resolution_criteria").and_then(Value::as_str) {
        emitted_files.insert(
            "resolution-criteria.md".into(),
            criteria.as_bytes().to_vec(),
        );
    }
    if let Some(ref val) = value_rec {
        for (sec, fname) in [
            ("motivation", "motivation.md"),
            ("changes_if_resolved", "changes-if-resolved.md"),
            ("current_state", "current-state.md"),
        ] {
            if let Some(md) = join_value_section_markdown(val, sec) {
                emitted_files.insert(fname.into(), md.into_bytes());
            }
        }
    }
    let classical_contrast_manifest = if has_v7_contracts
        && let Some(rendered) = value_rec
            .as_ref()
            .and_then(|val| val.get("classical_contrast"))
            .and_then(|cc| cc.get("rendered_sentence"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        let bytes = format!("{rendered}\n").into_bytes();
        let sha256 = compute_sha256_hex(&bytes);
        emitted_files.insert("classical-contrast.md".into(), bytes);
        Some(json!({
            "path": "classical-contrast.md",
            "sha256": sha256,
        }))
    } else {
        None
    };
    if has_v7_contracts && !is_override_export && classical_contrast_manifest.is_none() {
        return Err(CoreError::Validation(
            "problem_v7_field_missing: exported v7 problem_value is missing classical_contrast.rendered_sentence"
                .into(),
        ));
    }

    let export_works = collect_export_work_ids(&snap, &stmt, value_rec.as_ref());
    if !export_works.work_ids.is_empty() {
        let bindings = resolve_export_citation_bindings_prioritized(
            &snap,
            &export_works.work_ids,
            export_works.active_count,
        );
        let (post_entries, lookup_refs) = build_post_citation_entries_and_refs(&snap, &bindings);
        emitted_files.insert(
            "citation-bindings.json".into(),
            encode_canonical_json(&Value::Array(bindings))?.into_bytes(),
        );
        emitted_files.insert(
            "citations.json".into(),
            encode_canonical_json(&Value::Array(post_entries))?.into_bytes(),
        );
        emitted_files.insert(
            "citation-refs.json".into(),
            encode_canonical_json(&Value::Array(lookup_refs))?.into_bytes(),
        );
    }

    let mut files_map = Map::new();
    for (fname, bytes) in &emitted_files {
        files_map.insert(fname.clone(), json!(compute_sha256_hex(bytes)));
    }

    let forming_digests: Vec<String> = if has_v7_contracts {
        match value_rec
            .as_ref()
            .and_then(Value::as_object)
            .and_then(|obj| obj.get("forming_call_ids"))
            .filter(|v| !v.is_null())
        {
            Some(raw_ids) => {
                let ids = parse_unique_non_empty_string_array(
                    raw_ids,
                    "forming_call_ids",
                    Some("problem_value_forming_call_ids_required"),
                )?;
                if ids.is_empty() {
                    Vec::new()
                } else {
                    let all_calls = snap.list_kind("forming_call");
                    let selected = select_forming_calls_by_id(&all_calls, &ids)?;
                    let ev = collect_and_verify_forming_evidence(&snap, &artifacts, &selected)?;
                    extract_string_array_at_pointer(&ev, "/digests")
                }
            }
            None if !is_override_export => {
                return Err(CoreError::Validation(format!(
                    "problem_value_forming_call_ids_required: exported v7 problem_value is missing 'forming_call_ids' under {PROBLEM_REVIEW_PROTOCOL_V7}"
                )));
            }
            None => Vec::new(),
        }
    } else {
        value_rec
            .as_ref()
            .map(|v| extract_string_array_at_pointer(v, "/forming_evidence/digests"))
            .unwrap_or_default()
    };

    let mut manifest_obj = Map::new();
    manifest_obj.insert("schema_version".into(), json!(1));
    manifest_obj.insert("export_kind".into(), Value::String(export_kind.to_string()));
    manifest_obj.insert("revision".into(), json!(snap.revision));
    manifest_obj.insert("statement_digest".into(), Value::String(stmt_digest));
    manifest_obj.insert(
        "independence_standing".into(),
        Value::String(panel.standing.as_str().to_string()),
    );
    manifest_obj.insert(
        "is_author_family_disjoint".into(),
        Value::Bool(panel.is_author_family_disjoint),
    );
    if has_v7_contracts {
        if is_override_export {
            manifest_obj.insert("gate".into(), Value::String("bypassed".into()));
        }
        if let Some(standing_label) = aux_status.standing_label()
            && (is_override_export || standing_label == "single_family_degraded")
        {
            manifest_obj.insert(
                "auxiliary_claim_standing".into(),
                Value::String(standing_label.into()),
            );
        }
    }
    if is_beta_deferred {
        manifest_obj.insert("beta_venue_deferred".into(), Value::Bool(true));
        manifest_obj.insert("deferral_tags".into(), json!([BETA_VENUE_DEFERRED_TAG]));
    }
    if let Some(contrast_meta) = classical_contrast_manifest {
        manifest_obj.insert("classical_contrast".into(), contrast_meta);
    }
    if has_v7_contracts || !forming_digests.is_empty() {
        manifest_obj.insert(
            "forming_evidence".into(),
            json!({ "digests": forming_digests }),
        );
    }
    manifest_obj.insert("files".into(), Value::Object(files_map));
    let manifest = Value::Object(manifest_obj);
    let manifest_bytes = encode_canonical_json(&manifest)?.into_bytes();
    let export_digest = compute_sha256_hex(&manifest_bytes);

    let canon_dest = claim_export_destination(workspace, destination, &export_digest)?;
    for (fname, bytes) in &emitted_files {
        write_atomic_bytes(&canon_dest.join(fname), bytes, false)?;
    }
    write_atomic_bytes(&canon_dest.join("manifest.json"), &manifest_bytes, false)?;

    Ok(json!({
        "destination": canon_dest.display().to_string(),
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

    let artifact_opt = obj.get("artifact").filter(|v| !v.is_null()).cloned();
    let source_id_opt = parse_optional_non_empty_str(obj, "source_id", true)
        .map_err(|e| CoreError::Validation(format!("citation_metadata_invalid: {e}")))?
        .map(str::to_string);
    let url_opt = obj
        .get("url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let year_opt = obj.get("year").and_then(|v| {
        v.as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| v.as_i64().map(|n| n.to_string()))
    });
    let obj_for_span = obj.clone();

    let store = ResearchStore::open(workspace, false)?;
    let artifacts = store.build_artifact_store();
    store.mutate(
        "problem.citation_metadata",
        payload,
        expected_revision,
        request_id,
        |tx| {
            let art_val = if let Some(av) = artifact_opt {
                av
            } else if let Some(source_id) = source_id_opt.as_deref() {
                let src = tx.get_record("source", source_id).ok_or_else(|| {
                    CoreError::Validation(format!("unknown source record '{source_id}'"))
                })?;
                resolve_source_artifact(src).cloned().ok_or_else(|| {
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
            let (byte_start, byte_end) = match_exact_utf8_title_span(text, &title, &obj_for_span)?;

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
                if let Some(url) = url_opt {
                    map.insert("url".into(), Value::String(url));
                }
                if let Some(source_id) = source_id_opt {
                    map.insert("source_id".into(), Value::String(source_id));
                }
                if let Some(year) = year_opt {
                    map.insert("year".into(), Value::String(year));
                }
            }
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

fn matches_static_regex(cell: &'static OnceLock<Option<Regex>>, pattern: &str, text: &str) -> bool {
    cell.get_or_init(|| Regex::new(pattern).ok())
        .as_ref()
        .is_some_and(|re| re.is_match(text))
}

fn is_valid_doi_suffix(raw: &str) -> bool {
    static DOI_RE: OnceLock<Option<Regex>> = OnceLock::new();
    matches_static_regex(&DOI_RE, r"^10\.\d{4,9}/\S+$", raw.trim())
}

fn is_valid_arxiv_suffix(raw: &str) -> bool {
    static ARXIV_RE: OnceLock<Option<Regex>> = OnceLock::new();
    matches_static_regex(
        &ARXIV_RE,
        r"^(?:\d{4}\.\d{4,5}(?:v\d+)?|[a-z-]+(?:\.[A-Z]{2})?/\d{7}(?:v\d+)?)$",
        raw.trim(),
    )
}

fn has_valid_field_doi(record: &Value) -> bool {
    record
        .get("doi")
        .and_then(Value::as_str)
        .is_some_and(|raw| {
            let trimmed = raw.trim();
            is_valid_doi_suffix(trimmed.strip_prefix("doi:").unwrap_or(trimmed))
        })
}

fn has_valid_field_arxiv(record: &Value) -> bool {
    record
        .get("arxiv_id")
        .and_then(Value::as_str)
        .is_some_and(|raw| {
            let trimmed = raw.trim();
            is_valid_arxiv_suffix(trimmed.strip_prefix("arxiv:").unwrap_or(trimmed))
        })
}

fn has_persistent_scholarly_work_id(raw: &str) -> bool {
    let Some((spec, bare_id)) = parse_prefixed_scholarly_work_id(raw) else {
        return false;
    };
    if !spec.is_persistent_locator {
        return false;
    }
    match spec.source_id {
        "doi" | "crossref" | "datacite" => is_valid_doi_suffix(bare_id),
        "arxiv" => is_valid_arxiv_suffix(bare_id),
        "pubmed" => !bare_id.is_empty() && bare_id.bytes().all(|b| b.is_ascii_digit()),
        "iacr" => is_valid_iacr_bare_id(bare_id),
        _ => {
            is_valid_persistent_bare_id(bare_id)
                && format_persistent_abs_url(spec, bare_id).is_some()
        }
    }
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
        let canonical_key = canonicalize_export_work_id(&works, work_id);
        let work = works.get(work_id).or_else(|| works.get(&canonical_key));
        let url = cit
            .get("url")
            .and_then(Value::as_str)
            .or_else(|| work.and_then(|w| w.get("url").and_then(Value::as_str)))
            .or_else(|| work_id.strip_prefix("url:"))
            .or_else(|| work_id.starts_with("https://").then_some(work_id))
            .unwrap_or("")
            .trim();
        let has_persistent_id = has_persistent_scholarly_work_id(work_id)
            || has_valid_field_doi(cit)
            || has_valid_field_arxiv(cit)
            || work.is_some_and(has_valid_field_doi)
            || work.is_some_and(has_valid_field_arxiv);
        let is_https_only =
            !has_persistent_id && (work_id.starts_with("url:") || url.starts_with("https://"));

        if is_https_only {
            let matched = metadata_records.values().find(|meta| {
                let meta_work_id = meta
                    .get("work_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                let meta_url = meta
                    .get("url")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                let id_match = !work_id.is_empty() && meta_work_id == work_id;
                let url_match = !url.is_empty() && meta_url == url;
                let locator_match = if !work_id.is_empty()
                    && !url.is_empty()
                    && !meta_work_id.is_empty()
                    && !meta_url.is_empty()
                {
                    id_match && url_match
                } else {
                    id_match || url_match
                };
                let title_match = match cit.get("title") {
                    None => true,
                    Some(Value::String(t)) if !t.trim().is_empty() => {
                        meta.get("title").and_then(Value::as_str) == Some(t.as_str())
                    }
                    Some(_) => false,
                };
                let authors_match = match cit.get("authors") {
                    None => true,
                    Some(Value::Array(arr))
                        if !arr.is_empty()
                            && arr.iter().all(|item| {
                                item.as_str().is_some_and(|s| !s.trim().is_empty())
                            }) =>
                    {
                        meta.get("authors").and_then(Value::as_array) == Some(arr)
                    }
                    Some(_) => false,
                };
                locator_match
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

pub fn validate_pinned_github_proof_url(url: &str) -> CoreResult<String> {
    validate_pinned_github_url("proof-github-link url", url, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lab::RuntimeStamp;
    use crate::store::{STORE_SCHEMA_VERSION, StoreChange, StoreEvent, StoredRecord};

    const GIT_SHA1_HEX_LEN: usize = 40;

    fn build_test_snapshot(events: Vec<StoreEvent>) -> StoreSnapshot {
        StoreSnapshot {
            schema_version: STORE_SCHEMA_VERSION,
            revision: events.len() as u64,
            runtime: RuntimeStamp {
                kind: "test".into(),
                version: "0.0.0".into(),
                constitution_sha256: "0".repeat(64),
            },
            records: BTreeMap::new(),
            events,
            receipts: BTreeMap::new(),
        }
    }

    fn build_review_event(revision: u64, keys: &[&str]) -> StoreEvent {
        let changes = keys
            .iter()
            .map(|key| StoreChange {
                kind: "value_review".into(),
                key: (*key).to_string(),
                value: Value::Null,
            })
            .collect();
        StoreEvent {
            revision,
            request_id: format!("req-{revision}"),
            operation: "review.record".into(),
            payload: Value::Null,
            changes,
            result: Value::Null,
            digest: "0".repeat(64),
        }
    }

    fn build_replacement_accounts(replacement: Value) -> Value {
        json!({
            "answer": { "status": "none" },
            "answer_evidence": [],
            "boundaries": [{ "id": "b-no-ev" }],
            "explanatory_use": [{
                "id": "e-valid",
                "evidence": [{ "kind": "reading", "reading_id": "r-1" }],
            }],
            "alternatives": [],
            "strength": [
                { "head": "range_of_instances" },
                { "head": "constants" },
                { "head": "exponents" },
                { "head": "exactness" },
            ],
            "relations": [],
            "refuted_conjectures": [{ "id": "ref-1" }],
            "replacement": [replacement],
        })
    }

    #[test]
    fn select_active_stage_reviews_orders_by_event_insertion_sequence()
    -> Result<(), Box<dyn std::error::Error>> {
        let snap = build_test_snapshot(vec![
            build_review_event(1, &["vr-z-first", "vr-bar-other"]),
            build_review_event(2, &["vr-m-second", "vr-a-third"]),
            build_review_event(3, &["vr-z-first"]),
        ]);
        let mut vrs = BTreeMap::new();
        for (id, stage) in [
            ("vr-unlogged", "result"),
            ("vr-z-first", "result"),
            ("vr-bar-other", "bar"),
            ("vr-m-second", "result"),
            ("vr-a-third", "result"),
        ] {
            vrs.insert(id.to_string(), json!({ "id": id, "stage": stage }));
        }

        let active = select_active_stage_reviews(&snap, &vrs, "result", 2);
        let active_ids: Vec<&str> = active.iter().map(|(id, _)| *id).collect();
        assert_eq!(active_ids, vec!["vr-m-second", "vr-a-third"]);

        let all = select_active_stage_reviews(&snap, &vrs, "result", 10);
        let all_ids: Vec<&str> = all.iter().map(|(id, _)| *id).collect();
        assert_eq!(
            all_ids,
            vec!["vr-unlogged", "vr-z-first", "vr-m-second", "vr-a-third"]
        );
        Ok(())
    }

    #[test]
    fn replacement_validates_evidence_ids_even_with_inline_evidence()
    -> Result<(), Box<dyn std::error::Error>> {
        let inline_ev = json!([{ "kind": "reading", "reading_id": "r-inline" }]);
        let invalid_cases = [
            (json!(["unknown-id"]), "unknown account entry"),
            (json!(["b-no-ev"]), "does not carry admissible evidence"),
            (json!([123]), "must be a non-empty string"),
            (json!("e-valid"), "must be an array"),
        ];
        for (bad_ids, expected_msg) in invalid_cases {
            let accounts = build_replacement_accounts(json!({
                "evidence": inline_ev,
                "evidence_ids": bad_ids,
            }));
            let map = accounts.as_object().ok_or("accounts must be an object")?;
            let Err(CoreError::Validation(msg)) = validate_accounts_v2(map, &[], false) else {
                return Err(format!("expected validation error for {bad_ids}").into());
            };
            assert!(msg.contains(expected_msg), "unexpected error: {msg}");
        }

        let valid_accounts = build_replacement_accounts(json!({
            "evidence": inline_ev,
            "evidence_ids": ["e-valid"],
        }));
        let valid_map = valid_accounts
            .as_object()
            .ok_or("accounts must be an object")?;
        validate_accounts_v2(valid_map, &[], false)?;

        let empty_accounts = build_replacement_accounts(json!({
            "evidence_ids": [],
        }));
        let empty_map = empty_accounts
            .as_object()
            .ok_or("accounts must be an object")?;
        assert!(validate_accounts_v2(empty_map, &[], false).is_err());
        Ok(())
    }

    #[test]
    fn post_external_rejects_null_empty_string_array_and_object_evidence()
    -> Result<(), Box<dyn std::error::Error>> {
        let snap = build_test_snapshot(Vec::new());
        let digest = "a".repeat(64);
        let mut payloads = vec![json!({
            "id": "post-missing",
            "problem_id": "prob-1",
            "statement_digest": digest,
            "reason": "manual override",
        })];
        for bad_evidence in [
            Value::Null,
            json!(""),
            json!("   \t\n "),
            json!("\u{200b}\u{200c}\u{200d}\u{feff}\u{2060}\u{00ad} "),
            json!([]),
            json!([null, "", "  ", "\u{200b}", [], {}]),
            json!({}),
            json!({ "url": "", "nested": [null, { "note": "\u{feff}" }] }),
            json!(42),
            json!(true),
        ] {
            payloads.push(json!({
                "id": "post-bad",
                "problem_id": "prob-1",
                "statement_digest": digest,
                "reason": "manual override",
                "evidence": bad_evidence,
            }));
        }
        for payload in payloads {
            let Err(CoreError::Validation(msg)) =
                prepare_problem_post_external(Path::new("."), &snap, &payload)
            else {
                return Err(format!("expected rejection for payload {payload}").into());
            };
            assert_eq!(
                msg,
                "field 'evidence' must be a non-empty string, array, or object"
            );
        }
        assert!(has_non_empty_external_evidence(&json!(
            "https://example.org"
        )));
        assert!(has_non_empty_external_evidence(&json!(["item"])));
        assert!(has_non_empty_external_evidence(&json!({ "k": "v" })));
        assert!(has_non_empty_external_evidence(
            &json!({ "outer": [null, { "inner": "receipt" }] })
        ));
        Ok(())
    }

    #[test]
    fn validate_pinned_github_proof_url_accepts_40_hex_sha1_and_rejects_branches()
    -> Result<(), Box<dyn std::error::Error>> {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(sha.len(), GIT_SHA1_HEX_LEN);
        let valid_urls = [
            format!("https://github.com/org/repo/blob/{sha}/Proof.lean"),
            format!("https://github.com/org/repo/tree/{sha}/src/proofs"),
            format!("https://github.com/org/repo/blob/{sha}/Proof.lean#L12"),
            format!("https://github.com/org/repo/blob/{sha}/Proof.lean#L12-L24"),
        ];
        for url in valid_urls {
            assert_eq!(validate_pinned_github_proof_url(&url)?, url);
        }

        let overlong_path = "a".repeat(460);
        let invalid_urls = [
            "https://github.com/org/repo/blob/main/Proof.lean".to_string(),
            "https://github.com/org/repo/tree/v1.0.0/src".to_string(),
            format!(
                "https://github.com/org/repo/blob/{}/Proof.lean",
                sha.to_ascii_uppercase()
            ),
            format!("https://github.com/org/repo/blob/{}/Proof.lean", &sha[..39]),
            format!("https://github.com/org/repo/blob/{sha}a/Proof.lean"),
            format!(
                "https://github.com/org/repo/blob/{}/Proof.lean",
                "g".repeat(GIT_SHA1_HEX_LEN)
            ),
            format!("https://github.com/org/repo/raw/{sha}/Proof.lean"),
            format!("https://github.com/org/repo/blob/{sha}"),
            format!("https://github.com/org/repo/blob/{sha}/"),
            format!("https://github.com/org/repo/blob/{sha}/?plain=1"),
            format!("https://github.com/org/repo/blob/{sha}/#L1"),
            format!("https://github.com/org/repo/blob/{sha}/?x=/foo"),
            format!("https://github.com/org/repo/blob/{sha}/Proof.lean?"),
            format!("https://github.com/org/repo/blob/{sha}/Proof.lean?plain=1#L12"),
            format!("https://github.com/org/repo/blob/{sha}/Proof.lean#"),
            format!("https://github.com/org/repo/blob/{sha}/Proof.lean#readme"),
            format!("https://github.com/org/repo/blob/{sha}/../../main/Proof.lean"),
            format!("https://github.com/org/repo/blob/{sha}/dir%5cProof.lean"),
            format!("https://github.com/org/repo/blob/{sha}/dir%5CProof.lean"),
            format!("https://github.com/org/repo/blob/{sha}/Proof%00.lean"),
            format!("https://github.com/-org/repo/blob/{sha}/Proof.lean"),
            format!("https://github.com/org-/repo/blob/{sha}/Proof.lean"),
            format!("https://github.com/bad_org/repo/blob/{sha}/Proof.lean"),
            format!("https://github.com/org/bad$repo/blob/{sha}/Proof.lean"),
            format!("https://github.com//repo/blob/{sha}/Proof.lean"),
            format!("https://github.com/org//blob/{sha}/Proof.lean"),
            format!("https://github.com/org/repo/blob/{sha}/{overlong_path}.lean"),
            format!("https://gitlab.com/org/repo/blob/{sha}/Proof.lean"),
        ];
        for url in invalid_urls {
            assert!(
                validate_pinned_github_proof_url(&url).is_err(),
                "expected rejection for {url}"
            );
        }
        Ok(())
    }

    #[test]
    fn trims_local_unattested_standing_and_strips_summary_fields()
    -> Result<(), Box<dyn std::error::Error>> {
        let padded = json!({ "standing": "  local_unattested_review \n" });
        let padded_map = padded.as_object().ok_or("expected JSON object")?;
        assert!(has_local_unattested_standing(padded_map));

        let other = json!({ "standing": "attested" });
        let other_map = other.as_object().ok_or("expected JSON object")?;
        assert!(!has_local_unattested_standing(other_map));

        let mut attempt = json!({
            "id": "att-1",
            "isolation_assurance_tier": "observed_runtime_rollout",
            "independence_standing": "cross_family_attested",
            "axiom_check_status": "passed_zero_axioms",
        });
        let attempt_map = attempt.as_object_mut().ok_or("expected JSON object")?;
        strip_native_attempt_summary_fields(attempt_map);
        assert_eq!(attempt_map.len(), 1);
        assert_eq!(attempt_map.get("id"), Some(&json!("att-1")));
        Ok(())
    }

    #[test]
    fn merges_authoring_provenance_without_erasing_native_lineage()
    -> Result<(), Box<dyn std::error::Error>> {
        let native = vec![ModelLineage {
            model_family: "google".into(),
            serving_provider: "google".into(),
        }];
        let empty_pairs: Vec<(String, String)> = merge_authoring_provenance_lineages(&native, &[])
            .into_iter()
            .map(|entry| (entry.model_family, entry.serving_provider))
            .collect();
        assert_eq!(empty_pairs, vec![("google".into(), "google".into())]);

        let caller = vec![
            ModelLineage {
                model_family: "google".into(),
                serving_provider: "google".into(),
            },
            ModelLineage {
                model_family: "openai".into(),
                serving_provider: "openai".into(),
            },
        ];
        let mut union_pairs: Vec<(String, String)> =
            merge_authoring_provenance_lineages(&native, &caller)
                .into_iter()
                .map(|entry| (entry.model_family, entry.serving_provider))
                .collect();
        union_pairs.sort();
        assert_eq!(
            union_pairs,
            vec![
                ("google".into(), "google".into()),
                ("openai".into(), "openai".into()),
            ]
        );
        Ok(())
    }

    #[test]
    fn collect_workspace_author_lineage_unions_all_attempts_for_current_statement()
    -> Result<(), Box<dyn std::error::Error>> {
        let wrap = |value: Value| StoredRecord {
            value,
            digest: "0".repeat(64),
        };
        let mut snap = build_test_snapshot(Vec::new());
        snap.records
            .entry("problem_selection".into())
            .or_default()
            .insert("current".into(), wrap(json!({ "statement_id": "stmt-1" })));
        snap.records
            .entry("problem_statement".into())
            .or_default()
            .insert(
                "stmt-1".into(),
                wrap(json!({
                    "id": "stmt-1",
                    "authoring_provenance": [
                        { "model_family": "anthropic", "serving_provider": "anthropic" }
                    ],
                })),
            );
        let attempts = snap.records.entry("problem_attempt".into()).or_default();
        attempts.insert(
            "att-1-solver".into(),
            wrap(json!({
                "id": "att-1-solver",
                "statement_id": "stmt-1",
                "kind": "solver",
                "authoring_provenance": [
                    { "model_family": "google", "serving_provider": "google" }
                ],
            })),
        );
        attempts.insert(
            "att-2-lit".into(),
            wrap(json!({
                "id": "att-2-lit",
                "statement_id": "stmt-1",
                "kind": "literature",
                "authoring_provenance": [
                    { "model_family": "openai", "serving_provider": "openai" },
                    { "model_family": "google", "serving_provider": "google" },
                ],
            })),
        );
        attempts.insert(
            "att-3-other-stmt".into(),
            wrap(json!({
                "id": "att-3-other-stmt",
                "statement_id": "stmt-2",
                "kind": "solver",
                "authoring_provenance": [
                    { "model_family": "other", "serving_provider": "other" }
                ],
            })),
        );
        let mut collected: Vec<(String, String)> = collect_workspace_author_lineage(&snap)
            .into_iter()
            .map(|entry| (entry.model_family, entry.serving_provider))
            .collect();
        collected.sort();
        assert_eq!(
            collected,
            vec![
                ("anthropic".into(), "anthropic".into()),
                ("google".into(), "google".into()),
                ("openai".into(), "openai".into()),
            ]
        );
        Ok(())
    }

    #[test]
    fn resolve_selected_candidate_source_kind_trims_blank_candidate_id()
    -> Result<(), Box<dyn std::error::Error>> {
        let wrap = |value: Value| StoredRecord {
            value,
            digest: "0".repeat(64),
        };
        let mut snap = build_test_snapshot(Vec::new());
        snap.records
            .entry("problem_selection".into())
            .or_default()
            .insert("current".into(), wrap(json!({ "statement_id": "stmt-1" })));
        snap.records
            .entry("problem_statement".into())
            .or_default()
            .insert(
                "stmt-1".into(),
                wrap(json!({ "id": "stmt-1", "candidate_id": "   \t " })),
            );
        snap.records
            .entry("problem_slate".into())
            .or_default()
            .insert(
                "slate-1".into(),
                wrap(json!({ "id": "slate-1", "selected": [" cand-1 "] })),
            );
        let candidates = snap.records.entry("problem_candidate".into()).or_default();
        candidates.insert(
            "cand-1".into(),
            wrap(json!({ "id": "cand-1", "source": { "kind": "computation" } })),
        );
        candidates.insert(
            "cand-2".into(),
            wrap(json!({ "id": "cand-2", "source": { "kind": "literature" } })),
        );
        assert_eq!(
            resolve_selected_candidate_source_kind(&snap).as_deref(),
            Some("computation")
        );

        snap.records
            .entry("problem_statement".into())
            .or_default()
            .insert(
                "stmt-1".into(),
                wrap(json!({ "id": "stmt-1", "candidate_id": " cand-2 " })),
            );
        assert_eq!(
            resolve_selected_candidate_source_kind(&snap).as_deref(),
            Some("literature")
        );
        Ok(())
    }

    #[test]
    fn hexagon_work_formats_as_persistent_locator_outside_url_only_ids()
    -> Result<(), Box<dyn std::error::Error>> {
        let wrap = |value: Value| StoredRecord {
            value,
            digest: "0".repeat(64),
        };
        let mut snap = build_test_snapshot(Vec::new());
        let works_entry = snap.records.entry("work".into()).or_default();
        works_entry.insert(
            "hexagon:2612.01095".into(),
            wrap(json!({
                "id": "hexagon:2612.01095",
                "title": "Sharp Hexagon Spectral Threshold",
                "authors": ["Ada Example"],
                "year": 2026,
            })),
        );
        works_entry.insert(
            "hexagon:2612.02000v2".into(),
            wrap(json!({
                "id": "hexagon:2612.02000v2",
                "version_id": "hexagon:2612.02000v2",
                "title": "Reverse Lookup Preprint",
                "authors": ["Grace Example"],
                "year": 2026,
            })),
        );
        works_entry.insert(
            "arxiv:2612.01095".into(),
            wrap(json!({
                "id": "arxiv:2612.01095",
                "title": "Distinct ArXiv Manuscript",
                "authors": ["Carl Example"],
                "year": 2026,
            })),
        );

        let bindings = resolve_export_citation_bindings_prioritized(
            &snap,
            &[
                "arxiv:2612.01095v1".into(),
                "hexagon:2612.01095v1".into(),
                "hexagon:2612.01095".into(),
            ],
            2,
        );
        assert_eq!(bindings.len(), 2, "bindings={bindings:?}");
        assert_eq!(bindings[0]["identifier"], json!("arxiv:2612.01095v1"));
        assert_eq!(bindings[0]["title"], json!("Distinct ArXiv Manuscript"));
        assert_eq!(bindings[1]["identifier"], json!("hexagon:2612.01095v1"));
        assert_eq!(bindings[1]["version_id"], json!("hexagon:2612.01095v1"));
        assert_eq!(
            bindings[1]["title"],
            json!("Sharp Hexagon Spectral Threshold")
        );

        let reverse = resolve_export_citation_bindings(&snap, &["hexagon:2612.02000".into()]);
        assert_eq!(reverse.len(), 1);
        assert_eq!(reverse[0]["version_id"], json!("hexagon:2612.02000v2"));
        assert_eq!(reverse[0]["title"], json!("Reverse Lookup Preprint"));

        let deduped = resolve_export_citation_bindings(
            &snap,
            &["hexagon:2612.01095".into(), "hexagon:2612.01095v1".into()],
        );
        assert_eq!(deduped.len(), 1);
        assert_eq!(deduped[0]["version_id"], json!("hexagon:2612.01095v1"));

        let (post_entries, lookup_refs) = build_post_citation_entries_and_refs(&snap, &bindings);
        assert_eq!(post_entries.len(), 2);
        assert_eq!(post_entries[0]["locator"], json!("arXiv:2612.01095v1"));
        assert_eq!(
            post_entries[1]["locator"],
            json!("https://hexagonmath.org/abs/2612.01095v1")
        );
        let parsed =
            crate::validation::parse_citations_json(&serde_json::to_string(&post_entries)?)?;
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].locator, "arXiv:2612.01095v1");
        assert_eq!(
            parsed[1].locator,
            "https://hexagonmath.org/abs/2612.01095v1"
        );

        assert_eq!(lookup_refs.len(), 2);
        assert_eq!(
            lookup_refs[0]["bibliography"]["arxivId"],
            json!("2612.01095v1")
        );
        assert!(lookup_refs[0]["bibliography"].get("hexagonId").is_none());
        assert_eq!(
            lookup_refs[1]["bibliography"]["hexagonId"],
            json!("2612.01095v1")
        );
        assert!(lookup_refs[1]["bibliography"].get("arxivId").is_none());
        assert_eq!(
            lookup_refs[1]["bibliography"]["title"],
            json!("Sharp Hexagon Spectral Threshold")
        );

        assert_eq!(
            format_post_ready_locator(&json!({"identifier": "doi:not-a-doi"})),
            None
        );
        assert_eq!(
            format_post_ready_locator(&json!({"identifier": "crossref:not-a-doi"})),
            None
        );
        assert_eq!(
            format_post_ready_locator(&json!({"identifier": "pubmed:not-a-pmid"})),
            None
        );
        assert_eq!(
            format_post_ready_locator(&json!({"identifier": "pubmed:12345678"})),
            Some(String::from("https://pubmed.ncbi.nlm.nih.gov/12345678"))
        );

        let works = snap.list_kind("work");
        let empty_scope = SearchDispositionScope {
            out_of_scope: BTreeSet::new(),
            other: BTreeSet::new(),
        };
        for prose in [
            "See https://hexagonmath.org/abs/2612.01095v1 for the construction.",
            "See https://hexagonmath.org/2612.01095v1 for the construction.",
            "See http://www.hexagonmath.org/2612.01095v1 for the construction.",
        ] {
            let mut hex_prose = BTreeSet::new();
            collect_acquired_works_cited_in_prose(&works, &[prose], &empty_scope, &mut hex_prose);
            assert_eq!(
                hex_prose,
                BTreeSet::from([String::from("hexagon:2612.01095")]),
                "prose={prose}"
            );
        }
        for non_arxiv_prose in [
            "See hexagon: 2612.01095v1 for the construction.",
            "See hexagonmath.org/pdf/2612.01095v1.pdf for the PDF.",
            "See doi.org/10.1234/hex.2612.01095 for the record.",
        ] {
            let mut matched_prose = BTreeSet::new();
            collect_acquired_works_cited_in_prose(
                &works,
                &[non_arxiv_prose],
                &empty_scope,
                &mut matched_prose,
            );
            assert!(
                !matched_prose.contains("arxiv:2612.01095"),
                "unexpected arxiv match for prose={non_arxiv_prose}: {matched_prose:?}"
            );
        }
        let mut arxiv_prose = BTreeSet::new();
        collect_acquired_works_cited_in_prose(
            &works,
            &["See arXiv:2612.01095v1 for the separate construction."],
            &empty_scope,
            &mut arxiv_prose,
        );
        assert_eq!(
            arxiv_prose,
            BTreeSet::from([String::from("arxiv:2612.01095")])
        );

        let dir = tempfile::tempdir()?;
        let _store = ResearchStore::open(dir.path(), true)?;
        let checked = check_problem_citations(
            dir.path(),
            &[
                json!({
                    "work_id": "hexagon:2612.01095v1",
                    "url": "https://hexagonmath.org/abs/2612.01095v1",
                }),
                json!({
                    "work_id": "url:https://example.org/untracked-note",
                }),
                json!({
                    "work_id": "hexagon:",
                }),
            ],
        )?;
        assert_eq!(
            checked["citations"][0]["status"],
            json!("identifier_present")
        );
        assert_eq!(checked["citations"][1]["status"], json!("unverified"));
        assert_eq!(
            checked["citations"][1]["reason"],
            json!("missing_or_invalid_citation_metadata")
        );
        assert_eq!(checked["citations"][2]["status"], json!("unverified"));
        assert_eq!(
            checked["citations"][2]["reason"],
            json!("missing_persistent_identifier")
        );
        Ok(())
    }

    #[test]
    fn v8_slate_subject_digests_and_degraded_result_families_require_artifacts()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let ws = dir.path();
        let store = ResearchStore::open(ws, true)?;
        let artifacts = store.build_artifact_store();
        let mut rev = 0;
        let rcpt = init_problem_workspace(
            ws,
            json!({
                "slug": "unit-v8-maj1",
                "area": "math.CO",
                "field": "Extremal bounds",
                "authors": ["author-1"],
            }),
            rev,
            "init",
        )?;
        rev = rcpt["revision"].as_u64().ok_or("rev")?;
        let lin_rcpt = record_problem_lineage(
            ws,
            json!({
                "id": "lin-1",
                "origin_standing": "established_ground",
                "current_standing": "established_ground",
                "origin_order": "motivation_precedes_formulation",
                "parents": [],
                "transition_kind": "initial",
                "self_generated_ancestry": true
            }),
            rev,
            "lin-1",
        )?;
        rev = lin_rcpt["revision"].as_u64().ok_or("rev")?;
        let lin_digest = lin_rcpt["result"]["lineage_digest"]
            .as_str()
            .ok_or("lin_digest")?
            .to_string();
        let stmt_rcpt = record_problem_statement(
            ws,
            json!({
                "id": "stmt-1",
                "title": "Unit extremal bound statement",
                "area": "math.CO",
                "statement": "For every integer n >= 1, determine the exact maximum value of B(n) over all admissible sequences.",
                "resolution_criteria": "Provide a complete proof establishing the exact maximum value of B(n) for every integer n >= 1, or exhibit a counterexample.",
                "lineage_id": "lin-1"
            }),
            rev,
            "stmt-1",
        )?;
        rev = stmt_rcpt["revision"].as_u64().ok_or("rev")?;

        let snap_before = store.load_snapshot()?;
        let cand_dig = compute_candidate_set_digest(&find_current_candidates(&snap_before))?;
        let carry_dig =
            compute_carry_set_digest(&snap_before.list_kind("problem_objection_carry"))?;
        let res_digests = compute_v8_subject_digests_from_snapshot(&snap_before)?;
        let matching_slate_pkt = artifacts.put_bytes(
            serde_json::to_vec(&json!({
                "subject_digests": compute_v8_slate_subject_digests(&cand_dig, &carry_dig, Some(&lin_digest))
            }))?
            .as_slice(),
            "application/json",
        )?;
        let stale_slate_pkt = artifacts.put_bytes(
            serde_json::to_vec(&json!({
                "subject_digests": compute_v8_slate_subject_digests(&cand_dig, &carry_dig, Some("deadbeef"))
            }))?
            .as_slice(),
            "application/json",
        )?;
        let matching_res_pkt = artifacts.put_bytes(
            serde_json::to_vec(&json!({ "subject_digests": res_digests }))?.as_slice(),
            "application/json",
        )?;

        store.mutate("seed.v8.maj1", json!({}), rev, "seed", |tx| {
            tx.put_record(
                "review_route",
                "route-openai",
                json!({
                    "id": "route-openai",
                    "adapter": "openai_responses_v1",
                    "model": "gpt-5",
                    "endpoint": "https://api.openai.com/v1/responses",
                    "route_digest": "1111111111111111111111111111111111111111111111111111111111111111"
                }),
            )?;
            tx.put_record(
                "review_assignment",
                "asg-slate-ok",
                json!({ "id": "asg-slate-ok", "slot_id": "s1", "role": "slate", "packet": matching_slate_pkt }),
            )?;
            tx.put_record(
                "review_assignment",
                "asg-slate-stale",
                json!({ "id": "asg-slate-stale", "slot_id": "s2", "role": "slate", "packet": stale_slate_pkt }),
            )?;
            tx.put_record(
                "review_assignment",
                "asg-res-ok",
                json!({ "id": "asg-res-ok", "slot_id": "r1", "role": "result", "route_id": "route-openai", "packet": matching_res_pkt }),
            )?;
            tx.put_record(
                "value_review",
                "vr-slate-ok",
                json!({ "id": "vr-slate-ok", "stage": "slate", "assignment_id": "asg-slate-ok" }),
            )?;
            tx.put_record(
                "value_review",
                "vr-slate-stale",
                json!({ "id": "vr-slate-stale", "stage": "slate", "assignment_id": "asg-slate-stale" }),
            )?;
            tx.put_record(
                "value_review",
                "vr-res-ok",
                json!({ "id": "vr-res-ok", "stage": "result", "assignment_id": "asg-res-ok" }),
            )?;
            tx.put_record(
                "problem_citation_metadata",
                "z-meta-first",
                json!({ "id": "z-meta-first", "work_id": "arxiv:2501.00001v1", "title": "First" }),
            )?;
            tx.put_record(
                "problem_citation_metadata",
                "a-meta-second",
                json!({ "id": "a-meta-second", "work_id": "arxiv:2501.00001v1", "title": "Second" }),
            )?;
            Ok(json!({}))
        })?;

        let snap = store.load_snapshot()?;
        let vrs = snap.list_kind("value_review");
        let active_slates =
            select_active_v8_stage_reviews(&snap, Some(&artifacts), &vrs, "slate", 2);
        assert_eq!(active_slates.len(), 1);
        assert_eq!(active_slates[0].0, "vr-slate-ok");

        assert!(collect_active_result_reviewer_families(&snap, None).is_empty());
        let fams = collect_active_result_reviewer_families(&snap, Some(&artifacts));
        assert_eq!(fams, BTreeSet::from([String::from("openai")]));

        let latest_meta = find_latest_event_record(&snap, "problem_citation_metadata", |m| {
            m.get("work_id").and_then(Value::as_str) == Some("arxiv:2501.00001v1")
        })
        .ok_or("missing latest meta")?;
        assert_eq!(latest_meta.0, "a-meta-second");
        Ok(())
    }
}
