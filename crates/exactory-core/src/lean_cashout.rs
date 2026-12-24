//! Frozen wire schema and strict validation for `exactory-lean-cashout-bundle-v1`.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::error::{CoreError, CoreResult};
use crate::fs_atomic::compute_sha256_hex;
use crate::math_search::is_valid_step_dir_name;
use crate::store::{
    StoreEvent, compute_canonical_digest, encode_canonical_json, validate_sha256_hex,
};
use crate::validation::{DEFAULT_JSON_MAX_DEPTH, parse_strict_json};

pub const LEAN_CASHOUT_BUNDLE_SCHEMA_VERSION: &str = "exactory-lean-cashout-bundle-v1";
pub const LEAN_FIRST_AUDIT_PROTOCOL_V1: &str = "exactory-lean-first-audit-v1";
pub const LEAN_DECLARATION_RECEIPT_PROTOCOL_V1: &str = "exactory-lean-declaration-receipt-v1";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LeanCashoutBundle {
    pub schema_version: String,
    pub source: LeanCashoutSource,
    pub entries: Vec<LeanCashoutEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "source_tool", rename_all = "snake_case", deny_unknown_fields)]
pub enum LeanCashoutSource {
    MathSolver {
        slug: String,
        attack_root_digest: String,
    },
    MathConjecturer {
        workspace_slug: String,
        source_revision: u64,
        event_history_digest: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CashoutUnitKind {
    Definition,
    Lemma,
    Reduction,
    Counterexample,
    PartialBound,
    Theorem,
    ScopedObstruction,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CashoutVerificationStanding {
    LeanKernelVerified,
    PendingVerification,
    UnformalizedFrontier,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CashoutAxiomStatus {
    StandardOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CashoutSemanticCorrespondenceStanding {
    Direct,
    ReviewAttested,
    RequiresReview,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CashoutUpstreamReadiness {
    MathlibCandidate,
    LibraryLocal,
    ExploratoryScratch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CashoutTheoremOutcome {
    Proof,
    Counterexample,
    Reduction,
    Obstruction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum CashoutOrigin {
    Unit {
        unit_number: u64,
        unit_sha256: String,
        evidence_sha256: String,
    },
    Step {
        step_dir: String,
        result_sha256: String,
    },
    Declaration {
        receipt_sha256: String,
    },
    ProblemLeanCashout {
        record_id: String,
        record_digest: String,
    },
    NativeAcceptance {
        attempt_digest: String,
        acceptance_id: String,
    },
    AuxiliaryClaim {
        value_id: String,
        value_digest: String,
        claim_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CashoutLeanFile {
    pub path: String,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CashoutDeclarationMaterial {
    pub declaration_receipt_sha256: String,
    pub lean_file: CashoutLeanFile,
    pub type_digest: String,
    pub value_digest: String,
    pub dependency_closure_digest: String,
    pub environment_digest: String,
    pub mathlib_commit: Option<String>,
    pub mathlib_imports: Vec<String>,
    pub dependency_declarations: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CashoutTheoremEvidence {
    pub step_dir: String,
    pub result_sha256: String,
    pub receipt_sha256: String,
    pub formal_target_digest: String,
    pub formal_semantics_digest: String,
    pub formal_obligation_expression: String,
    pub outcome: CashoutTheoremOutcome,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CashoutKernel {
    pub module: String,
    pub declaration_name: String,
    pub lean_toolchain: Option<String>,
    pub lean_program_sha256: String,
    pub theorem: Option<CashoutTheoremEvidence>,
    pub material: Option<CashoutDeclarationMaterial>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LeanCashoutEntry {
    pub cashout_id: String,
    pub origins: Vec<CashoutOrigin>,
    pub lineage_ids: Vec<String>,
    pub unit_kind: CashoutUnitKind,
    pub statement_summary: String,
    pub verification_standing: CashoutVerificationStanding,
    pub axiom_status: Option<CashoutAxiomStatus>,
    pub semantic_correspondence_standing: CashoutSemanticCorrespondenceStanding,
    pub correspondence_attestation_digest: Option<String>,
    pub kernel: Option<CashoutKernel>,
    pub compression_rationale: Option<String>,
    pub upstream_readiness: Option<CashoutUpstreamReadiness>,
    pub unformalized_reason: Option<String>,
}

const BUNDLE_KEYS: &[&str] = &["schema_version", "source", "entries"];
const SOURCE_SOLVER_KEYS: &[&str] = &["source_tool", "slug", "attack_root_digest"];
const SOURCE_CONJECTURER_KEYS: &[&str] = &[
    "source_tool",
    "workspace_slug",
    "source_revision",
    "event_history_digest",
];
const ENTRY_KEYS: &[&str] = &[
    "cashout_id",
    "origins",
    "lineage_ids",
    "unit_kind",
    "statement_summary",
    "verification_standing",
    "axiom_status",
    "semantic_correspondence_standing",
    "correspondence_attestation_digest",
    "kernel",
    "compression_rationale",
    "upstream_readiness",
    "unformalized_reason",
];
const KERNEL_KEYS: &[&str] = &[
    "module",
    "declaration_name",
    "lean_toolchain",
    "lean_program_sha256",
    "theorem",
    "material",
];
const THEOREM_KEYS: &[&str] = &[
    "step_dir",
    "result_sha256",
    "receipt_sha256",
    "formal_target_digest",
    "formal_semantics_digest",
    "formal_obligation_expression",
    "outcome",
];
const MATERIAL_KEYS: &[&str] = &[
    "declaration_receipt_sha256",
    "lean_file",
    "type_digest",
    "value_digest",
    "dependency_closure_digest",
    "environment_digest",
    "mathlib_commit",
    "mathlib_imports",
    "dependency_declarations",
];
const LEAN_FILE_KEYS: &[&str] = &["path", "sha256"];
const ORIGIN_UNIT_KEYS: &[&str] = &["kind", "unit_number", "unit_sha256", "evidence_sha256"];
const ORIGIN_STEP_KEYS: &[&str] = &["kind", "step_dir", "result_sha256"];
const ORIGIN_DECL_KEYS: &[&str] = &["kind", "receipt_sha256"];
const ORIGIN_PROBLEM_CASHOUT_KEYS: &[&str] = &["kind", "record_id", "record_digest"];
const ORIGIN_NATIVE_ACC_KEYS: &[&str] = &["kind", "attempt_digest", "acceptance_id"];
const ORIGIN_AUX_CLAIM_KEYS: &[&str] = &["kind", "value_id", "value_digest", "claim_id"];

pub fn validate_hex40(raw: &str, field: &str) -> CoreResult<()> {
    let valid = raw.len() == 40
        && raw
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if valid {
        Ok(())
    } else {
        Err(CoreError::Validation(format!(
            "cashout_invalid_hex40: {field} must be 40 lowercase hex characters"
        )))
    }
}

pub fn validate_non_blank(raw: &str, field: &str) -> CoreResult<()> {
    if raw.trim().is_empty() {
        Err(CoreError::Validation(format!(
            "cashout_blank_string: {field} must be a non-blank string"
        )))
    } else {
        Ok(())
    }
}

fn validate_hex64(raw: &str, field: &str) -> CoreResult<()> {
    validate_sha256_hex(raw).map_err(|_| {
        CoreError::Validation(format!(
            "cashout_invalid_sha256: {field} must be 64 lowercase hex characters"
        ))
    })
}

pub(crate) fn is_reserved_lean_path_segment(part: &str) -> bool {
    let lower = part.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        ".exactory"
            | ".git"
            | ".search"
            | ".sealed"
            | ".verifier"
            | "check-unit.json"
            | "deterministic"
            | "evidence-manifest.json"
            | "evidence_manifest.json"
            | "sealed"
            | "step-locks"
            | "verification-receipt.json"
            | "verified-declarations"
            | "verified-steps"
            | "verifier"
            | "verifier-ledger"
            | "verifier-state"
            | "verifier.lock"
    ) || lower.starts_with("verifier-key")
}

#[must_use]
pub fn is_valid_cashout_step_dir(step_dir: &str) -> bool {
    !step_dir.trim().is_empty()
        && step_dir.trim() == step_dir
        && is_valid_step_dir_name(step_dir)
        && !is_reserved_lean_path_segment(step_dir)
}

#[must_use]
pub fn is_confined_step_rel_lean_path(path: &str) -> bool {
    if path.is_empty()
        || path.trim() != path
        || !path.ends_with(".lean")
        || path.starts_with('/')
        || path.ends_with('/')
        || path.contains([':', '\\', '\0'])
        || path.chars().any(char::is_control)
    {
        return false;
    }
    path.split('/').all(|part| {
        !part.is_empty() && part != "." && part != ".." && !is_reserved_lean_path_segment(part)
    })
}

pub fn compute_attack_root_digest(attack_root: &Path) -> CoreResult<String> {
    let canon = fs::canonicalize(attack_root).map_err(|e| CoreError::format_io(attack_root, e))?;
    let canon_str = canon.to_str().ok_or_else(|| {
        CoreError::Validation(format!(
            "cashout_invalid_attack_root: canonical path '{}' is not valid UTF-8",
            canon.display()
        ))
    })?;
    Ok(compute_sha256_hex(canon_str.as_bytes()))
}

pub fn compute_event_history_digest(events: &[StoreEvent]) -> CoreResult<String> {
    let digests: Vec<&str> = events.iter().map(|ev| ev.digest.as_str()).collect();
    compute_canonical_digest(&json!(digests))
}

fn reject_json_floats(value: &Value, path: &str) -> CoreResult<()> {
    match value {
        Value::Number(num) => {
            if num.is_f64() {
                return Err(CoreError::Validation(format!(
                    "cashout_float_rejected: {path} must be an integer, not a float"
                )));
            }
            Ok(())
        }
        Value::Array(items) => {
            for (idx, item) in items.iter().enumerate() {
                reject_json_floats(item, &format!("{path}[{idx}]"))?;
            }
            Ok(())
        }
        Value::Object(map) => {
            for (key, val) in map {
                reject_json_floats(val, &format!("{path}.{key}"))?;
            }
            Ok(())
        }
        Value::Null | Value::Bool(_) | Value::String(_) => Ok(()),
    }
}

pub fn parse_strict_cashout_json(raw: &str) -> CoreResult<Value> {
    let value = parse_strict_json(raw, DEFAULT_JSON_MAX_DEPTH)?;
    reject_json_floats(&value, "$")?;
    Ok(value)
}

fn require_object<'a>(value: &'a Value, label: &str) -> CoreResult<&'a Map<String, Value>> {
    value.as_object().ok_or_else(|| {
        CoreError::Validation(format!("cashout_schema_invalid: {label} must be an object"))
    })
}

fn validate_exact_keys(obj: &Map<String, Value>, required: &[&str], label: &str) -> CoreResult<()> {
    for &key in required {
        if !obj.contains_key(key) {
            return Err(CoreError::Validation(format!(
                "cashout_missing_key: {label} is missing required key '{key}'"
            )));
        }
    }
    for key in obj.keys() {
        if !required.contains(&key.as_str()) {
            return Err(CoreError::Validation(format!(
                "cashout_unknown_key: {label} contains unknown key '{key}'"
            )));
        }
    }
    Ok(())
}

fn validate_bundle_wire_shape(root: &Value) -> CoreResult<()> {
    let obj = require_object(root, "bundle")?;
    validate_exact_keys(obj, BUNDLE_KEYS, "bundle")?;
    let source = require_object(&obj["source"], "bundle.source")?;
    match source.get("source_tool").and_then(Value::as_str) {
        Some("math_solver") => validate_exact_keys(source, SOURCE_SOLVER_KEYS, "bundle.source")?,
        Some("math_conjecturer") => {
            validate_exact_keys(source, SOURCE_CONJECTURER_KEYS, "bundle.source")?
        }
        other => {
            return Err(CoreError::Validation(format!(
                "cashout_invalid_source_tool: invalid source_tool {other:?}"
            )));
        }
    }
    let entries = obj["entries"].as_array().ok_or_else(|| {
        CoreError::Validation("cashout_schema_invalid: bundle.entries must be an array".into())
    })?;
    for (idx, entry_val) in entries.iter().enumerate() {
        let entry_label = format!("bundle.entries[{idx}]");
        let entry = require_object(entry_val, &entry_label)?;
        validate_exact_keys(entry, ENTRY_KEYS, &entry_label)?;
        let origins = entry["origins"].as_array().ok_or_else(|| {
            CoreError::Validation(format!(
                "cashout_schema_invalid: {entry_label}.origins must be an array"
            ))
        })?;
        for (oidx, origin_val) in origins.iter().enumerate() {
            let olabel = format!("{entry_label}.origins[{oidx}]");
            let origin = require_object(origin_val, &olabel)?;
            match origin.get("kind").and_then(Value::as_str) {
                Some("unit") => validate_exact_keys(origin, ORIGIN_UNIT_KEYS, &olabel)?,
                Some("step") => validate_exact_keys(origin, ORIGIN_STEP_KEYS, &olabel)?,
                Some("declaration") => validate_exact_keys(origin, ORIGIN_DECL_KEYS, &olabel)?,
                Some("problem_lean_cashout") => {
                    validate_exact_keys(origin, ORIGIN_PROBLEM_CASHOUT_KEYS, &olabel)?
                }
                Some("native_acceptance") => {
                    validate_exact_keys(origin, ORIGIN_NATIVE_ACC_KEYS, &olabel)?
                }
                Some("auxiliary_claim") => {
                    validate_exact_keys(origin, ORIGIN_AUX_CLAIM_KEYS, &olabel)?
                }
                other => {
                    return Err(CoreError::Validation(format!(
                        "cashout_invalid_origin_kind: {olabel} has invalid kind {other:?}"
                    )));
                }
            }
        }
        if !entry["kernel"].is_null() {
            let klabel = format!("{entry_label}.kernel");
            let kernel = require_object(&entry["kernel"], &klabel)?;
            validate_exact_keys(kernel, KERNEL_KEYS, &klabel)?;
            if !kernel["theorem"].is_null() {
                let tlabel = format!("{klabel}.theorem");
                let thm = require_object(&kernel["theorem"], &tlabel)?;
                validate_exact_keys(thm, THEOREM_KEYS, &tlabel)?;
            }
            if !kernel["material"].is_null() {
                let mlabel = format!("{klabel}.material");
                let mat = require_object(&kernel["material"], &mlabel)?;
                validate_exact_keys(mat, MATERIAL_KEYS, &mlabel)?;
                let llabel = format!("{mlabel}.lean_file");
                let lf = require_object(&mat["lean_file"], &llabel)?;
                validate_exact_keys(lf, LEAN_FILE_KEYS, &llabel)?;
            }
        }
    }
    Ok(())
}

pub fn parse_lean_cashout_bundle_str(raw: &str) -> CoreResult<LeanCashoutBundle> {
    let value = parse_strict_cashout_json(raw)?;
    validate_bundle_wire_shape(&value)?;
    let bundle: LeanCashoutBundle = serde_json::from_value(value)
        .map_err(|err| CoreError::Validation(format!("cashout_schema_invalid: {err}")))?;
    validate_lean_cashout_bundle(&bundle)?;
    Ok(bundle)
}

pub fn compute_entry_cashout_id(entry: &LeanCashoutEntry) -> CoreResult<String> {
    let mut val = serde_json::to_value(entry).map_err(|e| CoreError::Json(e.to_string()))?;
    let obj = val.as_object_mut().ok_or_else(|| {
        CoreError::Validation("cashout_entry_invalid: serialized entry is not an object".into())
    })?;
    obj.remove("cashout_id");
    compute_canonical_digest(&val)
}

fn validate_sorted_unique_non_blank(items: &[String], label: &str) -> CoreResult<()> {
    let mut prev: Option<&str> = None;
    for (idx, item) in items.iter().enumerate() {
        validate_non_blank(item, &format!("{label}[{idx}]"))?;
        if let Some(p) = prev
            && p >= item.as_str()
        {
            return Err(CoreError::Validation(format!(
                "cashout_unsorted_or_duplicate: {label} must be strictly sorted and deduplicated"
            )));
        }
        prev = Some(item.as_str());
    }
    Ok(())
}

fn encode_origin_canonical(origin: &CashoutOrigin) -> CoreResult<String> {
    let val = serde_json::to_value(origin).map_err(|e| CoreError::Json(e.to_string()))?;
    encode_canonical_json(&val)
}

fn sort_and_dedup_strings(items: &mut Vec<String>) {
    items.sort();
    items.dedup();
}

fn sort_and_dedup_origins(origins: &mut Vec<CashoutOrigin>) -> CoreResult<()> {
    let mut keyed: Vec<(String, CashoutOrigin)> = Vec::with_capacity(origins.len());
    for origin in origins.drain(..) {
        keyed.push((encode_origin_canonical(&origin)?, origin));
    }
    keyed.sort_by(|a, b| a.0.cmp(&b.0));
    keyed.dedup_by(|a, b| a.0 == b.0);
    origins.extend(keyed.into_iter().map(|(_, o)| o));
    Ok(())
}

fn validate_origin(origin: &CashoutOrigin, label: &str) -> CoreResult<()> {
    match origin {
        CashoutOrigin::Unit {
            unit_number,
            unit_sha256,
            evidence_sha256,
        } => {
            if *unit_number == 0 {
                return Err(CoreError::Validation(format!(
                    "cashout_invalid_unit_number: {label}.unit_number must be >= 1"
                )));
            }
            validate_hex64(unit_sha256, &format!("{label}.unit_sha256"))?;
            validate_hex64(evidence_sha256, &format!("{label}.evidence_sha256"))?;
        }
        CashoutOrigin::Step {
            step_dir,
            result_sha256,
        } => {
            if !is_valid_cashout_step_dir(step_dir) {
                return Err(CoreError::Validation(format!(
                    "cashout_invalid_step_dir: {label}.step_dir '{step_dir}' is invalid"
                )));
            }
            validate_hex64(result_sha256, &format!("{label}.result_sha256"))?;
        }
        CashoutOrigin::Declaration { receipt_sha256 } => {
            validate_hex64(receipt_sha256, &format!("{label}.receipt_sha256"))?;
        }
        CashoutOrigin::ProblemLeanCashout {
            record_id,
            record_digest,
        } => {
            validate_non_blank(record_id, &format!("{label}.record_id"))?;
            validate_hex64(record_digest, &format!("{label}.record_digest"))?;
        }
        CashoutOrigin::NativeAcceptance {
            attempt_digest,
            acceptance_id,
        } => {
            validate_hex64(attempt_digest, &format!("{label}.attempt_digest"))?;
            validate_non_blank(acceptance_id, &format!("{label}.acceptance_id"))?;
        }
        CashoutOrigin::AuxiliaryClaim {
            value_id,
            value_digest,
            claim_id,
        } => {
            validate_non_blank(value_id, &format!("{label}.value_id"))?;
            validate_hex64(value_digest, &format!("{label}.value_digest"))?;
            validate_non_blank(claim_id, &format!("{label}.claim_id"))?;
        }
    }
    Ok(())
}

fn validate_entry_invariants(entry: &LeanCashoutEntry, label: &str) -> CoreResult<()> {
    validate_hex64(&entry.cashout_id, &format!("{label}.cashout_id"))?;
    validate_non_blank(
        &entry.statement_summary,
        &format!("{label}.statement_summary"),
    )?;
    if let Some(ref rationale) = entry.compression_rationale {
        validate_non_blank(rationale, &format!("{label}.compression_rationale"))?;
    }
    if let Some(ref reason) = entry.unformalized_reason {
        validate_non_blank(reason, &format!("{label}.unformalized_reason"))?;
    }
    if entry.origins.is_empty() {
        return Err(CoreError::Validation(format!(
            "cashout_missing_origins: {label}.origins must be non-empty"
        )));
    }
    let mut prev_origin: Option<String> = None;
    for (oidx, origin) in entry.origins.iter().enumerate() {
        validate_origin(origin, &format!("{label}.origins[{oidx}]"))?;
        let key = encode_origin_canonical(origin)?;
        if let Some(ref p) = prev_origin
            && p >= &key
        {
            return Err(CoreError::Validation(format!(
                "cashout_unsorted_or_duplicate: {label}.origins must be strictly sorted and deduplicated"
            )));
        }
        prev_origin = Some(key);
    }
    validate_sorted_unique_non_blank(&entry.lineage_ids, &format!("{label}.lineage_ids"))?;

    match entry.semantic_correspondence_standing {
        CashoutSemanticCorrespondenceStanding::ReviewAttested => {
            let digest = entry
                .correspondence_attestation_digest
                .as_deref()
                .ok_or_else(|| {
                    CoreError::Validation(format!(
                        "cashout_invariant_violation: {label} review_attested requires non-null correspondence_attestation_digest"
                    ))
                })?;
            validate_hex64(
                digest,
                &format!("{label}.correspondence_attestation_digest"),
            )?;
        }
        CashoutSemanticCorrespondenceStanding::Direct
        | CashoutSemanticCorrespondenceStanding::RequiresReview => {
            if entry.correspondence_attestation_digest.is_some() {
                return Err(CoreError::Validation(format!(
                    "cashout_invariant_violation: {label} non-review_attested standing requires null correspondence_attestation_digest"
                )));
            }
        }
    }

    match entry.verification_standing {
        CashoutVerificationStanding::LeanKernelVerified => {
            if entry.axiom_status != Some(CashoutAxiomStatus::StandardOnly) {
                return Err(CoreError::Validation(format!(
                    "cashout_invariant_violation: {label} lean_kernel_verified requires axiom_status 'standard_only'"
                )));
            }
            if entry.unformalized_reason.is_some() {
                return Err(CoreError::Validation(format!(
                    "cashout_invariant_violation: {label} lean_kernel_verified requires null unformalized_reason"
                )));
            }
            let kernel = entry.kernel.as_ref().ok_or_else(|| {
                CoreError::Validation(format!(
                    "cashout_invariant_violation: {label} lean_kernel_verified requires non-null kernel"
                ))
            })?;
            validate_non_blank(&kernel.module, &format!("{label}.kernel.module"))?;
            validate_non_blank(
                &kernel.declaration_name,
                &format!("{label}.kernel.declaration_name"),
            )?;
            if let Some(ref tc) = kernel.lean_toolchain {
                validate_non_blank(tc, &format!("{label}.kernel.lean_toolchain"))?;
            }
            validate_hex64(
                &kernel.lean_program_sha256,
                &format!("{label}.kernel.lean_program_sha256"),
            )?;
            if entry.unit_kind == CashoutUnitKind::Definition {
                if kernel.material.is_none() || kernel.theorem.is_some() {
                    return Err(CoreError::Validation(format!(
                        "cashout_invariant_violation: {label} verified definition requires non-null kernel.material and null kernel.theorem"
                    )));
                }
            } else if kernel.theorem.is_none() {
                return Err(CoreError::Validation(format!(
                    "cashout_invariant_violation: {label} verified non-definition requires non-null kernel.theorem"
                )));
            }
            if let Some(ref thm) = kernel.theorem {
                if !is_valid_cashout_step_dir(&thm.step_dir) {
                    return Err(CoreError::Validation(format!(
                        "cashout_invalid_step_dir: {label}.kernel.theorem.step_dir '{}' is invalid",
                        thm.step_dir
                    )));
                }
                validate_hex64(
                    &thm.result_sha256,
                    &format!("{label}.kernel.theorem.result_sha256"),
                )?;
                validate_hex64(
                    &thm.receipt_sha256,
                    &format!("{label}.kernel.theorem.receipt_sha256"),
                )?;
                validate_hex64(
                    &thm.formal_target_digest,
                    &format!("{label}.kernel.theorem.formal_target_digest"),
                )?;
                validate_hex64(
                    &thm.formal_semantics_digest,
                    &format!("{label}.kernel.theorem.formal_semantics_digest"),
                )?;
                validate_non_blank(
                    &thm.formal_obligation_expression,
                    &format!("{label}.kernel.theorem.formal_obligation_expression"),
                )?;
            }
            if let Some(ref mat) = kernel.material {
                if kernel.lean_toolchain.is_none() {
                    return Err(CoreError::Validation(format!(
                        "cashout_invariant_violation: {label} kernel.material requires non-null kernel.lean_toolchain"
                    )));
                }
                validate_hex64(
                    &mat.declaration_receipt_sha256,
                    &format!("{label}.kernel.material.declaration_receipt_sha256"),
                )?;
                if !is_confined_step_rel_lean_path(&mat.lean_file.path) {
                    return Err(CoreError::Validation(format!(
                        "cashout_invalid_lean_path: {label}.kernel.material.lean_file.path '{}' must be a confined step-relative .lean path",
                        mat.lean_file.path
                    )));
                }
                validate_hex64(
                    &mat.lean_file.sha256,
                    &format!("{label}.kernel.material.lean_file.sha256"),
                )?;
                validate_hex64(
                    &mat.type_digest,
                    &format!("{label}.kernel.material.type_digest"),
                )?;
                validate_hex64(
                    &mat.value_digest,
                    &format!("{label}.kernel.material.value_digest"),
                )?;
                validate_hex64(
                    &mat.dependency_closure_digest,
                    &format!("{label}.kernel.material.dependency_closure_digest"),
                )?;
                validate_hex64(
                    &mat.environment_digest,
                    &format!("{label}.kernel.material.environment_digest"),
                )?;
                validate_sorted_unique_non_blank(
                    &mat.mathlib_imports,
                    &format!("{label}.kernel.material.mathlib_imports"),
                )?;
                validate_sorted_unique_non_blank(
                    &mat.dependency_declarations,
                    &format!("{label}.kernel.material.dependency_declarations"),
                )?;
                if let Some(ref commit) = mat.mathlib_commit {
                    validate_hex40(commit, &format!("{label}.kernel.material.mathlib_commit"))?;
                }
                if !mat.mathlib_imports.is_empty() && mat.mathlib_commit.is_none() {
                    return Err(CoreError::Validation(format!(
                        "cashout_invariant_violation: {label} non-empty mathlib_imports requires 40-hex mathlib_commit"
                    )));
                }
            }
        }
        CashoutVerificationStanding::PendingVerification => {
            if entry.kernel.is_some()
                || entry.axiom_status.is_some()
                || entry.semantic_correspondence_standing
                    != CashoutSemanticCorrespondenceStanding::RequiresReview
                || entry.correspondence_attestation_digest.is_some()
                || entry.unformalized_reason.is_some()
            {
                return Err(CoreError::Validation(format!(
                    "cashout_invariant_violation: {label} pending_verification requires null kernel, null axiom_status, requires_review, null correspondence_attestation_digest, and null unformalized_reason"
                )));
            }
        }
        CashoutVerificationStanding::UnformalizedFrontier => {
            if entry.kernel.is_some()
                || entry.axiom_status.is_some()
                || entry.semantic_correspondence_standing
                    != CashoutSemanticCorrespondenceStanding::RequiresReview
                || entry.correspondence_attestation_digest.is_some()
                || entry.unformalized_reason.is_none()
            {
                return Err(CoreError::Validation(format!(
                    "cashout_invariant_violation: {label} unformalized_frontier requires null kernel, null axiom_status, requires_review, null correspondence_attestation_digest, and non-null unformalized_reason"
                )));
            }
        }
    }

    let expected_id = compute_entry_cashout_id(entry)?;
    if entry.cashout_id != expected_id {
        return Err(CoreError::Validation(format!(
            "cashout_id_mismatch: {label}.cashout_id '{}' disagrees with computed '{expected_id}'",
            entry.cashout_id
        )));
    }
    Ok(())
}

pub fn validate_lean_cashout_bundle(bundle: &LeanCashoutBundle) -> CoreResult<()> {
    if bundle.schema_version != LEAN_CASHOUT_BUNDLE_SCHEMA_VERSION {
        return Err(CoreError::Validation(format!(
            "cashout_schema_invalid: schema_version must be '{LEAN_CASHOUT_BUNDLE_SCHEMA_VERSION}'"
        )));
    }
    match &bundle.source {
        LeanCashoutSource::MathSolver {
            slug,
            attack_root_digest,
        } => {
            validate_non_blank(slug, "bundle.source.slug")?;
            validate_hex64(attack_root_digest, "bundle.source.attack_root_digest")?;
        }
        LeanCashoutSource::MathConjecturer {
            workspace_slug,
            source_revision: _,
            event_history_digest,
        } => {
            validate_non_blank(workspace_slug, "bundle.source.workspace_slug")?;
            validate_hex64(event_history_digest, "bundle.source.event_history_digest")?;
        }
    }
    let mut prev_id: Option<&str> = None;
    for (idx, entry) in bundle.entries.iter().enumerate() {
        validate_entry_invariants(entry, &format!("bundle.entries[{idx}]"))?;
        if let Some(p) = prev_id
            && p >= entry.cashout_id.as_str()
        {
            return Err(CoreError::Validation(
                "cashout_entries_unsorted: bundle.entries must be strictly sorted ascending by cashout_id"
                    .into(),
            ));
        }
        prev_id = Some(entry.cashout_id.as_str());
    }
    Ok(())
}

pub fn build_lean_cashout_entry(mut entry: LeanCashoutEntry) -> CoreResult<LeanCashoutEntry> {
    sort_and_dedup_origins(&mut entry.origins)?;
    sort_and_dedup_strings(&mut entry.lineage_ids);
    if let Some(ref mut kernel) = entry.kernel
        && let Some(ref mut mat) = kernel.material
    {
        sort_and_dedup_strings(&mut mat.mathlib_imports);
        sort_and_dedup_strings(&mut mat.dependency_declarations);
    }
    entry.cashout_id = compute_entry_cashout_id(&entry)?;
    validate_entry_invariants(&entry, "entry")?;
    Ok(entry)
}

pub fn finalize_lean_cashout_bundle(
    source: LeanCashoutSource,
    mut entries: Vec<LeanCashoutEntry>,
) -> CoreResult<LeanCashoutBundle> {
    entries.sort_by(|a, b| a.cashout_id.cmp(&b.cashout_id));
    let mut deduped: Vec<LeanCashoutEntry> = Vec::with_capacity(entries.len());
    let mut seen = BTreeSet::new();
    for entry in entries {
        if seen.insert(entry.cashout_id.clone()) {
            deduped.push(entry);
        }
    }
    let bundle = LeanCashoutBundle {
        schema_version: LEAN_CASHOUT_BUNDLE_SCHEMA_VERSION.to_string(),
        source,
        entries: deduped,
    };
    validate_lean_cashout_bundle(&bundle)?;
    Ok(bundle)
}

pub fn encode_lean_cashout_bundle_canonical(bundle: &LeanCashoutBundle) -> CoreResult<String> {
    validate_lean_cashout_bundle(bundle)?;
    let val = serde_json::to_value(bundle).map_err(|e| CoreError::Json(e.to_string()))?;
    encode_canonical_json(&val)
}
