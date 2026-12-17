use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::Duration;

use reqwest::header::HeaderMap;
use reqwest::{Client, Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::Url;

use crate::CLI_VERSION_STR;
use crate::config::has_matching_origin;
use crate::error::{CoreError, CoreResult};
use crate::fs_atomic::{compute_sha256_hex, read_regular_file_capped, write_atomic_bytes};
use crate::http_guard::{build_no_redirect_client, send_same_origin_request, truncate_error_body};
use crate::math_search::{
    AttestationLookup, AxiomCheckStatus, ExpectedReductionPremise, FORMAL_CORRESPONDENCE_DIRECT,
    FORMAL_CORRESPONDENCE_REQUIRES_REVIEW, FORMAL_CORRESPONDENCE_REVIEW_ATTESTED,
    FormalTargetCheckOptions, MAX_WITNESS_WORK_UNITS, STANDING_LOCAL_UNATTESTED_REVIEW,
    STEP_VERIFIER_STANDING_PRODUCTION, WitnessWorkBudget,
    build_canonical_route_review_packet_and_digest, canonicalize_formal_target_with_options,
    compute_claim_identity, compute_delivered_acceptance_canonical_digest,
    compute_delivered_route_canonical_digest, compute_native_step_verification_key,
    is_v2_delivered_native_summary, parse_optional_formal_correspondence,
    validate_delivered_native_acceptance_credit_closure_with_budget,
    validate_delivered_native_acceptance_credit_closures_batch_with_budget,
    validate_formal_semantics_value, verify_authenticated_step_verification_record_in_verifier_dir,
};
use crate::research::{
    matches_authoritative_record_exact_version,
    matches_authoritative_record_exact_version_with_doi_bridge,
};
pub use crate::review::PerformerIndependence;
use crate::review::{
    IndependenceStanding, IsolationAssuranceTier, assess_assignment_state, assess_route_state,
    is_context_evidence_verified, resolve_model_lineage, validate_authoring_provenance,
};
use crate::store::{
    ArtifactRef, ArtifactStore, StoreSnapshot, compute_canonical_digest, encode_canonical_json,
    validate_media_type, validate_sha256_hex,
};
use crate::validation::{
    DEFAULT_JSON_MAX_DEPTH, POSTED_LINK_MAX_UTF16_LEN, count_utf16_units, is_format_char,
    parse_strict_json, validate_pinned_github_url,
};

pub const PROBLEM_REVIEW_PROTOCOL_V7: &str = "exactory-problem-review-v7";
pub const PROBLEM_CHECKS_V7: &[&str] = &[
    "problem_statement",
    "problem_openness",
    "problem_value",
    "problem_citations",
    "stop",
    "problem_auxiliary_claims",
];
pub const RUBRIC_CONTRACTS_V7: &[&str] = &[
    "accounts",
    "areas",
    "replacement",
    "changes_if_resolved",
    "auxiliary_claims",
    "scarcity",
    "classical_contrast",
];

const DEFAULT_RAW_GITHUB_BASE_URL: &str = "https://raw.githubusercontent.com";
const PUBLIC_CLAIM_LINKS_FILE_NAME: &str = "public-claim-links.json";
const VALUE_EXPORT_FILE_NAME: &str = "value.json";
const MAX_JSON_FILE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_CLAIM_ARTIFACT_BYTES: u64 = 64 * 1024 * 1024;
const RAW_FETCH_TIMEOUT_SECS: u64 = 30;
const REMOTE_ERROR_MAX_CHARS: usize = 160;
const COMPUTATION_RECORD_KINDS: &[&str] = &["computation", "execution", "run"];
const RESULT_RECORD_KINDS: &[&str] = &["result", "native_attempt"];
const DISALLOWED_FORMAL_STANDINGS: &[&str] = &[
    STANDING_LOCAL_UNATTESTED_REVIEW,
    "contaminated",
    "bypassed",
    "unknown_isolation",
];
const FULLTEXT_READING_DEPTH_VALUE: &str = "fulltext";
const ACCEPTED_STATUS_VALUE: &str = "accepted";
const LEAN_KERNEL_STANDARD_VALUE: &str = "lean-kernel";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaimStrengthClass {
    StrongLocal,
    DirectionalOrWitnessLocal,
    ComputationalObservation,
    ExternalTheorem,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationStanding {
    FormallyChecked,
    CrossFamilyAttested,
    SingleFamilyDegraded,
    UnrefereedSessionOnly,
    Bypassed,
    UnknownIsolation,
    Contaminated,
    ExternalFulltext,
}

impl From<IndependenceStanding> for VerificationStanding {
    fn from(standing: IndependenceStanding) -> Self {
        match standing {
            IndependenceStanding::CrossFamilyAttested => Self::CrossFamilyAttested,
            IndependenceStanding::SingleFamilyDegraded => Self::SingleFamilyDegraded,
            IndependenceStanding::Bypassed => Self::Bypassed,
            IndependenceStanding::UnknownIsolation => Self::UnknownIsolation,
            IndependenceStanding::Contaminated => Self::Contaminated,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PublicationMode {
    LinkedGithub,
    LinkedPartialProof,
    Omitted,
    DowngradedUnproved,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeKind {
    Perturbation,
    Boundary,
    Converse,
    Scaling,
    Computation,
    Other,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AuxiliaryReadinessFlags {
    pub has_unsurvived: bool,
    pub has_session_only: bool,
    pub has_isolated_same_family: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditOutcome {
    Survived,
    Refuted,
    Inconclusive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScarcityGroundKind {
    UnblocksNamedResult,
    SeparatesExplanations,
    DelimitsNamedMethod,
    SharpensDecisiveThreshold,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommunitySizeBand {
    NarrowSpecialist,
    Subfield,
    MultiSubfield,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OriginMode {
    UnconstrainedExploration,
    PostProofBoundary,
    SurveyOrWishlist,
    SpecialistReferral,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WeakestSufficientForm {
    pub statement: String,
    pub surplus_justification: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ClaimRef {
    Reading {
        reading_id: String,
        version_id: String,
        locator: String,
    },
    Computation {
        id: String,
    },
    Result {
        id: String,
    },
    CasArtifact {
        sha256: String,
        path: String,
        size: u64,
        media_type: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FalsificationProbe {
    pub probe_kind: ProbeKind,
    pub description: String,
    pub artifact_ref: ClaimRef,
    pub result: AuditOutcome,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FalsificationAudit {
    pub reverse_direction_check: String,
    pub checks: Vec<FalsificationProbe>,
    pub performer_independence: PerformerIndependence,
    pub outcome: AuditOutcome,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuxiliaryClaim {
    pub id: String,
    pub statement: String,
    pub strength_class: ClaimStrengthClass,
    pub weakest_sufficient: Option<WeakestSufficientForm>,
    pub support_ref: ClaimRef,
    pub verification_standing: VerificationStanding,
    pub falsification_audit: Option<FalsificationAudit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assumption_ids: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub formal_target: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClassicalContrast {
    pub account_id: String,
    pub difference_and_instance: String,
    pub witness_ref: ClaimRef,
    pub rendered_sentence: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScarcityGround {
    pub kind: ScarcityGroundKind,
    pub evidence_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommunitySize {
    pub band: CommunitySizeBand,
    pub basis: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaimLinkInput {
    pub claim_id: String,
    pub publication_mode: PublicationMode,
    pub public_locator: Option<String>,
    pub local_path: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StagedClaimLink {
    pub claim_id: String,
    pub publication_mode: PublicationMode,
    pub public_locator: Option<String>,
    pub sha256: Option<String>,
}

struct PinnedGithubBlobLocator<'a> {
    owner: &'a str,
    repo: &'a str,
    commit_sha: &'a str,
    file_path: &'a str,
}

enum ParsedGithubLocator<'a> {
    Blob(PinnedGithubBlobLocator<'a>),
    Tree,
    Other,
}

fn require_non_empty_trimmed<'a>(field: &str, raw: &'a str) -> CoreResult<&'a str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CoreError::Validation(format!("{field} must not be empty")));
    }
    Ok(trimmed)
}

fn collapse_whitespace(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_unformalized_strong_local(claim: &AuxiliaryClaim) -> bool {
    claim.strength_class == ClaimStrengthClass::StrongLocal
        && claim.verification_standing != VerificationStanding::FormallyChecked
}

fn is_usable_fulltext_capture(record: &Value) -> bool {
    record.get("status").and_then(Value::as_str) == Some("captured")
        && (record.get("text").is_some_and(|v| !v.is_null())
            || record.get("original").is_some_and(|v| !v.is_null()))
}

fn has_verified_fulltext_capture(snap: &StoreSnapshot, version_id: &str) -> bool {
    if snap
        .get_record("fulltext_capture", version_id)
        .is_some_and(|rec| {
            is_usable_fulltext_capture(rec)
                && matches_authoritative_record_exact_version(Some(version_id), rec, version_id)
        })
    {
        return true;
    }
    if let Some(captures) = snap.records.get("fulltext_capture")
        && captures.iter().any(|(key, stored)| {
            is_usable_fulltext_capture(&stored.value)
                && matches_authoritative_record_exact_version(
                    Some(key.as_str()),
                    &stored.value,
                    version_id,
                )
        })
    {
        return true;
    }
    if let Some(sources) = snap.records.get("source")
        && sources.iter().any(|(sid, stored)| {
            stored.value.get("provider").and_then(Value::as_str) == Some("fulltext")
                && is_usable_fulltext_capture(&stored.value)
                && matches_authoritative_record_exact_version(
                    Some(sid.as_str()),
                    &stored.value,
                    version_id,
                )
        })
    {
        return true;
    }
    if let (Some(works), Some(captures)) = (
        snap.records.get("work"),
        snap.records.get("fulltext_capture"),
    ) {
        return works.iter().any(|(work_id, stored)| {
            if !matches_authoritative_record_exact_version(
                Some(work_id.as_str()),
                &stored.value,
                version_id,
            ) {
                return false;
            }
            let work_doi = crate::research::resolve_validated_work_doi_for_version(
                work_id,
                &stored.value,
                version_id,
            );
            let work_target_vid = stored
                .value
                .get("version_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(work_id.as_str());
            captures.get(work_id).is_some_and(|cap| {
                is_usable_fulltext_capture(&cap.value)
                    && matches_authoritative_record_exact_version_with_doi_bridge(
                        Some(work_id.as_str()),
                        &cap.value,
                        work_target_vid,
                        work_doi.as_deref(),
                    )
            })
        });
    }
    false
}

fn collect_native_attempt_acceptances<'a>(
    snap: &'a StoreSnapshot,
    target_id: &str,
) -> Vec<(&'a str, &'a Value, &'a Value)> {
    let mut matches = Vec::new();
    let Some(attempts) = snap.records.get("native_attempt") else {
        return matches;
    };
    for (attempt_id, stored) in attempts {
        let Some(acceptances) = stored.value.get("acceptances").and_then(Value::as_array) else {
            continue;
        };
        for acc in acceptances {
            let matched = ["acceptance_id", "id"].into_iter().any(|key| {
                acc.get(key)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .is_some_and(|value| !value.is_empty() && value == target_id)
            });
            if matched {
                matches.push((attempt_id.as_str(), &stored.value, acc));
            }
        }
    }
    matches
}

fn validate_claim_ref(
    field: &str,
    claim_ref: &ClaimRef,
    snap: &StoreSnapshot,
    artifacts: &ArtifactStore,
    require_fulltext: bool,
) -> CoreResult<()> {
    match claim_ref {
        ClaimRef::Reading {
            reading_id,
            version_id,
            locator,
        } => {
            let reading_id = require_non_empty_trimmed(&format!("{field}.reading_id"), reading_id)?;
            let version_id = require_non_empty_trimmed(&format!("{field}.version_id"), version_id)?;
            let _ = require_non_empty_trimmed(&format!("{field}.locator"), locator)?;
            let reading = snap.get_record("reading", reading_id).ok_or_else(|| {
                CoreError::Validation(format!(
                    "{field}: reading '{reading_id}' not found in store"
                ))
            })?;
            let stored_version = reading
                .get("version_id")
                .and_then(Value::as_str)
                .map(str::trim);
            if stored_version != Some(version_id) {
                return Err(CoreError::Validation(format!(
                    "{field}: reading '{reading_id}' does not match version_id '{version_id}'"
                )));
            }
            if require_fulltext {
                let depth = reading.get("depth").and_then(Value::as_str).map(str::trim);
                if depth != Some(FULLTEXT_READING_DEPTH_VALUE) {
                    return Err(CoreError::Validation(format!(
                        "{field}: external_theorem reading '{reading_id}' must have depth '{FULLTEXT_READING_DEPTH_VALUE}'"
                    )));
                }
                if !has_verified_fulltext_capture(snap, version_id) {
                    return Err(CoreError::Validation(format!(
                        "{field}: external_theorem reading '{reading_id}' for '{version_id}' lacks a verified fulltext capture"
                    )));
                }
            }
            Ok(())
        }
        ClaimRef::Computation { id } => {
            let id = require_non_empty_trimmed(&format!("{field}.id"), id)?;
            if COMPUTATION_RECORD_KINDS
                .iter()
                .any(|kind| snap.get_record(kind, id).is_some())
            {
                Ok(())
            } else {
                Err(CoreError::Validation(format!(
                    "{field}: computation record '{id}' not found in store"
                )))
            }
        }
        ClaimRef::Result { id } => {
            let id = require_non_empty_trimmed(&format!("{field}.id"), id)?;
            let exists = RESULT_RECORD_KINDS
                .iter()
                .any(|kind| snap.get_record(kind, id).is_some())
                || !collect_native_attempt_acceptances(snap, id).is_empty();
            if exists {
                Ok(())
            } else {
                Err(CoreError::Validation(format!(
                    "{field}: result record '{id}' not found in store"
                )))
            }
        }
        ClaimRef::CasArtifact {
            sha256,
            path,
            size,
            media_type,
        } => {
            validate_media_type(media_type)?;
            let artifact_ref = ArtifactRef {
                sha256: sha256.clone(),
                path: path.clone(),
                size: *size,
                media_type: media_type.clone(),
            };
            let _ = artifacts.read_verified(&artifact_ref)?;
            Ok(())
        }
    }
}

fn has_disallowed_standing(record: &Value) -> bool {
    match record.get("standing") {
        None | Some(Value::Null) => false,
        Some(Value::String(standing)) => DISALLOWED_FORMAL_STANDINGS.contains(&standing.trim()),
        Some(_) => true,
    }
}

fn parse_independence_standing_value(field: &str, raw: &Value) -> CoreResult<IndependenceStanding> {
    let standing: IndependenceStanding = serde_json::from_value(raw.clone()).map_err(|err| {
        CoreError::Validation(format!("{field}: invalid independence_standing: {err}"))
    })?;
    match standing {
        IndependenceStanding::CrossFamilyAttested | IndependenceStanding::SingleFamilyDegraded => {
            Ok(standing)
        }
        IndependenceStanding::Bypassed
        | IndependenceStanding::UnknownIsolation
        | IndependenceStanding::Contaminated => Err(CoreError::Validation(format!(
            "{field}: disallowed independence_standing '{}' for formally_checked claim",
            standing.as_str()
        ))),
    }
}

fn parse_axiom_check_status_value(field: &str, raw: &Value) -> CoreResult<AxiomCheckStatus> {
    let status: AxiomCheckStatus = serde_json::from_value(raw.clone()).map_err(|err| {
        CoreError::Validation(format!("{field}: invalid axiom_check_status: {err}"))
    })?;
    match status {
        AxiomCheckStatus::PassedZeroAxioms | AxiomCheckStatus::PassedStandard => Ok(status),
        AxiomCheckStatus::NativeEvaluationOnly
        | AxiomCheckStatus::DisallowedAxiom
        | AxiomCheckStatus::MissingDeclarationOutput
        | AxiomCheckStatus::FailedExecution => Err(CoreError::Validation(format!(
            "{field}: disallowed axiom_check_status '{}' for formally_checked claim",
            status.as_str()
        ))),
    }
}

fn parse_isolation_assurance_tier_value(
    field: &str,
    raw: &Value,
) -> CoreResult<IsolationAssuranceTier> {
    serde_json::from_value(raw.clone()).map_err(|err| {
        CoreError::Validation(format!("{field}: invalid isolation_assurance_tier: {err}"))
    })
}

fn validate_optional_formal_guards(field: &str, record: &Value) -> CoreResult<()> {
    if has_disallowed_standing(record) {
        return Err(CoreError::Validation(format!(
            "{field}: disallowed standing for formally_checked claim"
        )));
    }
    if let Some(raw_tier) = record
        .get("isolation_assurance_tier")
        .filter(|value| !value.is_null())
    {
        let _ = parse_isolation_assurance_tier_value(field, raw_tier)?;
    }
    if let Some(raw_standing) = record
        .get("independence_standing")
        .filter(|value| !value.is_null())
    {
        let _ = parse_independence_standing_value(field, raw_standing)?;
    }
    if let Some(raw_axiom) = record
        .get("axiom_check_status")
        .filter(|value| !value.is_null())
    {
        let _ = parse_axiom_check_status_value(field, raw_axiom)?;
    }
    Ok(())
}

fn is_canonical_sha256_hex(raw: &str) -> bool {
    raw.len() == 64 && raw.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Extracts mandatory canonical `(attack_root, objective_id)` identity fields from a v2
/// `native_attempt` summary, failing closed when either field is missing, empty, or contains
/// surrounding whitespace (P0-1).
pub(crate) fn extract_required_v2_native_identity(native: &Value) -> CoreResult<(&str, &str)> {
    let attack_root = native
        .get("attack_root")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && s.trim() == *s)
        .ok_or_else(|| {
            CoreError::Validation(
                "native_attempt_identity_missing: v2 native_attempt requires non-empty canonical attack_root"
                    .into(),
            )
        })?;
    let objective_id = native
        .get("objective_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && s.trim() == *s)
        .ok_or_else(|| {
            CoreError::Validation(
                "native_attempt_identity_missing: v2 native_attempt requires non-empty canonical objective_id"
                    .into(),
            )
        })?;
    Ok((attack_root, objective_id))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NativeAttemptCurrentStanding {
    Current,
    Superseded,
}

fn inspect_v2_native_attempt_current_standing<'a>(
    snap: &StoreSnapshot,
    attempt_id: &str,
    native: &'a Value,
) -> CoreResult<(NativeAttemptCurrentStanding, &'a str, &'a str)> {
    let (attack_root, objective_id) = extract_required_v2_native_identity(native)?;
    if !is_canonical_sha256_hex(attempt_id) {
        return Err(CoreError::Validation(format!(
            "native_attempt_digest_mismatch: v2 native_attempt requires a 64-character canonical lowercase hex SHA-256 store key, got '{attempt_id}'"
        )));
    }
    let current_key = compute_canonical_digest(&json!({
        "attack_root": attack_root,
        "objective_id": objective_id,
    }))?;
    let ptr = snap
        .get_record("native_attempt_current", &current_key)
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "problem_attempt_superseded: native_attempt '{attempt_id}' has no current pointer for ('{attack_root}', '{objective_id}')"
            ))
        })?;
    let ptr_root = ptr
        .get("attack_root")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && s.trim() == *s);
    let ptr_obj = ptr
        .get("objective_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && s.trim() == *s);
    if ptr_root != Some(attack_root) || ptr_obj != Some(objective_id) {
        return Err(CoreError::Validation(format!(
            "native_attempt_identity_mismatch: native_attempt_current identity ({ptr_root:?}, {ptr_obj:?}) disagrees with native_attempt ('{attack_root}', '{objective_id}')"
        )));
    }
    let ptr_dig = ptr
        .get("native_attempt_digest")
        .and_then(Value::as_str)
        .filter(|s| is_canonical_sha256_hex(s))
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "native_attempt_digest_mismatch: native_attempt_current for ('{attack_root}', '{objective_id}') has invalid native_attempt_digest"
            ))
        })?;
    let standing = if ptr_dig == attempt_id {
        NativeAttemptCurrentStanding::Current
    } else {
        NativeAttemptCurrentStanding::Superseded
    };
    Ok((standing, attack_root, objective_id))
}

/// Validates that `native_attempt_current` exists for a v2 `native_attempt`, that its lookup key
/// agrees with both its stored `(attack_root, objective_id)` fields and the referenced native
/// record, and that its `native_attempt_digest` matches `expected_digest` (P0-1, P1-1).
pub(crate) fn validate_v2_native_attempt_current_pointer<'a>(
    snap: &StoreSnapshot,
    native: &'a Value,
    expected_digest: &str,
) -> CoreResult<(&'a str, &'a str)> {
    let (standing, attack_root, objective_id) =
        inspect_v2_native_attempt_current_standing(snap, expected_digest, native)?;
    if standing != NativeAttemptCurrentStanding::Current {
        return Err(CoreError::Validation(format!(
            "problem_attempt_superseded: native_attempt '{expected_digest}' is not the latest delivered snapshot"
        )));
    }
    Ok((attack_root, objective_id))
}

/// Pre-indexed borrowed view over `native_acceptance_review` and `native_route_review` records
/// so parent validation looks up delivery links in O(1) instead of rescanning full tables per
/// acceptance or route (Round 26 P2-1).
#[derive(Debug)]
pub(crate) struct NativeLinkIndex<'a> {
    pub(crate) acceptance_links_by_id: BTreeMap<&'a str, Vec<&'a Value>>,
    pub(crate) route_links_by_key: BTreeMap<(&'a str, &'a str), Vec<&'a Value>>,
    pub(crate) indexed_link_count: usize,
}

impl<'a> NativeLinkIndex<'a> {
    pub(crate) fn build_from_snapshot(snap: &'a StoreSnapshot) -> Self {
        let mut acceptance_links_by_id: BTreeMap<&'a str, Vec<&'a Value>> = BTreeMap::new();
        let mut route_links_by_key: BTreeMap<(&'a str, &'a str), Vec<&'a Value>> = BTreeMap::new();
        let mut indexed_link_count = 0usize;
        if let Some(links) = snap.records.get("native_acceptance_review") {
            for stored in links.values() {
                indexed_link_count += 1;
                if let Some(acc_id) = stored
                    .value
                    .get("acceptance_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    acceptance_links_by_id
                        .entry(acc_id)
                        .or_default()
                        .push(&stored.value);
                }
            }
        }
        if let Some(links) = snap.records.get("native_route_review") {
            for stored in links.values() {
                indexed_link_count += 1;
                if let Some(route_id) = stored
                    .value
                    .get("route_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    && let Some(review_id) = stored
                        .value
                        .get("review_id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                {
                    route_links_by_key
                        .entry((route_id, review_id))
                        .or_default()
                        .push(&stored.value);
                }
            }
        }
        Self {
            acceptance_links_by_id,
            route_links_by_key,
            indexed_link_count,
        }
    }
}

fn collect_native_acceptance_review_links_indexed<'a>(
    snap: &'a StoreSnapshot,
    native: &Value,
    acc: &Value,
    link_index_opt: Option<&NativeLinkIndex<'a>>,
) -> (Vec<&'a Value>, usize) {
    let Some(acc_id) = acc
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return (Vec::new(), 0);
    };
    let is_v2 = crate::math_search::is_v2_delivered_native_summary(native);
    let (attack_root, objective_id) = if is_v2 {
        match extract_required_v2_native_identity(native) {
            Ok((r, o)) => (Some(r), Some(o)),
            Err(_) => return (Vec::new(), 0),
        }
    } else {
        (
            native
                .get("attack_root")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty()),
            native
                .get("objective_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty()),
        )
    };
    let checkpoint_id = acc
        .get("checkpoint_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let acc_evidence_digests = acc.get("evidence_digests").filter(|v| v.is_array());
    let matches_link = |link: &&Value| -> bool {
        if link
            .get("acceptance_id")
            .and_then(Value::as_str)
            .map(str::trim)
            != Some(acc_id)
        {
            return false;
        }
        if is_v2 {
            if link.get("attack_root").and_then(Value::as_str) != attack_root
                || link.get("objective_id").and_then(Value::as_str) != objective_id
            {
                return false;
            }
        } else {
            if let Some(root) = attack_root
                && link
                    .get("attack_root")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    != Some(root)
            {
                return false;
            }
            if let Some(obj_id) = objective_id
                && link
                    .get("objective_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    != Some(obj_id)
            {
                return false;
            }
        }
        if let Some(ckpt_id) = checkpoint_id
            && link
                .get("checkpoint_id")
                .and_then(Value::as_str)
                .map(str::trim)
                != Some(ckpt_id)
        {
            return false;
        }
        if let Some(exp_digs) = acc_evidence_digests
            && let Some(link_digs) = link.get("evidence_digests").filter(|v| v.is_array())
            && link_digs != exp_digs
        {
            return false;
        }
        true
    };
    if let Some(idx) = link_index_opt {
        let bucket = idx
            .acceptance_links_by_id
            .get(acc_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let scanned = bucket.len();
        let matched = bucket.iter().copied().filter(matches_link).collect();
        return (matched, scanned);
    }
    let Some(links) = snap.records.get("native_acceptance_review") else {
        return (Vec::new(), 0);
    };
    let scanned = links.len();
    let matched = links
        .values()
        .map(|stored| &stored.value)
        .filter(matches_link)
        .collect();
    (matched, scanned)
}

fn collect_unique_link_str<'a>(
    field_prefix: &str,
    acc_id: &str,
    links: &[&'a Value],
    pointer: &str,
    label: &str,
) -> CoreResult<Option<&'a str>> {
    let mut values: BTreeSet<&'a str> = BTreeSet::new();
    for link in links {
        if let Some(val) = link
            .pointer(pointer)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            values.insert(val);
        }
    }
    if values.len() > 1 {
        return Err(CoreError::Validation(format!(
            "native_review_link_ambiguous: {field_prefix} native acceptance '{acc_id}' links carry conflicting {label} values"
        )));
    }
    Ok(values.into_iter().next())
}

fn collect_unique_link_bool(
    field_prefix: &str,
    entity_id: &str,
    links: &[&Value],
    pointer: &str,
    label: &str,
) -> CoreResult<Option<bool>> {
    let mut values: BTreeSet<bool> = BTreeSet::new();
    for link in links {
        if let Some(val) = link.pointer(pointer).and_then(Value::as_bool) {
            values.insert(val);
        }
    }
    if values.len() > 1 {
        return Err(CoreError::Validation(format!(
            "native_review_link_ambiguous: {field_prefix} '{entity_id}' links carry conflicting {label} values"
        )));
    }
    Ok(values.into_iter().next())
}

fn collect_unique_link_u64(
    field_prefix: &str,
    entity_id: &str,
    links: &[&Value],
    pointer: &str,
    label: &str,
) -> CoreResult<Option<u64>> {
    let mut values: BTreeSet<u64> = BTreeSet::new();
    for link in links {
        if let Some(val) = link.pointer(pointer).and_then(Value::as_u64) {
            values.insert(val);
        }
    }
    if values.len() > 1 {
        return Err(CoreError::Validation(format!(
            "native_review_link_ambiguous: {field_prefix} '{entity_id}' links carry conflicting {label} values"
        )));
    }
    Ok(values.into_iter().next())
}

fn strip_correspondence_standing_for_subject_eq(ft: &Value) -> Value {
    let mut cloned = ft.clone();
    if let Some(obj) = cloned.as_object_mut() {
        obj.remove("correspondence_standing");
    }
    cloned
}

pub(crate) struct DeliveredNativeIndexes<'a> {
    pub(crate) ckpt_by_id: BTreeMap<&'a str, &'a Value>,
    pub(crate) ob_by_id: BTreeMap<&'a str, &'a Value>,
    pub(crate) route_by_id: BTreeMap<&'a str, &'a Value>,
    pub(crate) summary_ckpt_by_id: BTreeMap<&'a str, &'a Value>,
    pub(crate) summary_ob_by_id: BTreeMap<&'a str, &'a Value>,
    pub(crate) indexed_subject_count: usize,
}

impl<'a> DeliveredNativeIndexes<'a> {
    pub(crate) fn build_from_native(native: &'a Value) -> Self {
        let mut ckpt_by_id: BTreeMap<&'a str, &'a Value> = BTreeMap::new();
        let mut ob_by_id: BTreeMap<&'a str, &'a Value> = BTreeMap::new();
        let mut route_by_id: BTreeMap<&'a str, &'a Value> = BTreeMap::new();
        let mut summary_ckpt_by_id: BTreeMap<&'a str, &'a Value> = BTreeMap::new();
        let mut summary_ob_by_id: BTreeMap<&'a str, &'a Value> = BTreeMap::new();
        let mut indexed_subject_count = 0usize;
        if let Some(arr) = native.get("checkpoints").and_then(Value::as_array) {
            for ckpt in arr {
                indexed_subject_count += 1;
                if let Some(cid) = ckpt
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    ckpt_by_id.insert(cid, ckpt);
                }
            }
        }
        if let Some(arr) = native.get("obligations").and_then(Value::as_array) {
            for ob in arr {
                indexed_subject_count += 1;
                if let Some(oid) = ob
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    ob_by_id.insert(oid, ob);
                }
            }
        }
        if let Some(arr) = native.get("routes").and_then(Value::as_array) {
            for route in arr {
                indexed_subject_count += 1;
                if let Some(rid) = route
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    route_by_id.insert(rid, route);
                }
            }
        }
        if let Some(summary) = native.get("summary").filter(|v| v.is_object()) {
            if let Some(arr) = summary.get("checkpoints").and_then(Value::as_array) {
                for ckpt in arr {
                    indexed_subject_count += 1;
                    if let Some(cid) = ckpt
                        .get("id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        summary_ckpt_by_id.insert(cid, ckpt);
                    }
                }
            }
            if let Some(arr) = summary.get("obligations").and_then(Value::as_array) {
                for ob in arr {
                    indexed_subject_count += 1;
                    if let Some(oid) = ob
                        .get("id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        summary_ob_by_id.insert(oid, ob);
                    }
                }
            }
        }
        Self {
            ckpt_by_id,
            ob_by_id,
            route_by_id,
            summary_ckpt_by_id,
            summary_ob_by_id,
            indexed_subject_count,
        }
    }
}

/// Verifies that the delivered checkpoint, acceptance, obligation, and (for reductions) route
/// inside `native` match the exact canonical `native_packet` authenticated by the live referee
/// review assignment (P0-1, Round 26 P2-1). Returns the subject-record visit count.
fn validate_authenticated_checkpoint_subject_indexed(
    field_prefix: &str,
    native: &Value,
    acc: &Value,
    auth_pkt: &Value,
    require_strict_envelope: bool,
    effective_contract_digest: &str,
    indexes_opt: Option<&DeliveredNativeIndexes<'_>>,
) -> CoreResult<usize> {
    let mut subject_scans = 0usize;
    let acc_id = acc
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("<unknown>");
    let ckpt_id = acc
        .get("checkpoint_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "native_review_subject_mismatch: {field_prefix} acceptance '{acc_id}' missing checkpoint_id"
            ))
        })?;
    let ob_id = acc
        .get("obligation_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "native_review_subject_mismatch: {field_prefix} acceptance '{acc_id}' missing obligation_id"
            ))
        })?;
    let ckpt = if let Some(idx) = indexes_opt {
        subject_scans += 1;
        idx.ckpt_by_id.get(ckpt_id).copied()
    } else {
        native
            .get("checkpoints")
            .and_then(Value::as_array)
            .and_then(|arr| {
                subject_scans += arr.len();
                arr.iter()
                    .find(|c| c.get("id").and_then(Value::as_str).map(str::trim) == Some(ckpt_id))
            })
    }
    .ok_or_else(|| {
        CoreError::Validation(format!(
            "native_review_subject_mismatch: {field_prefix} checkpoint '{ckpt_id}' for acceptance '{acc_id}' missing from native_attempt.checkpoints"
        ))
    })?;
    let ob = if let Some(idx) = indexes_opt {
        subject_scans += 1;
        idx.ob_by_id.get(ob_id).copied()
    } else {
        native
            .get("obligations")
            .and_then(Value::as_array)
            .and_then(|arr| {
                subject_scans += arr.len();
                arr.iter()
                    .find(|o| o.get("id").and_then(Value::as_str).map(str::trim) == Some(ob_id))
            })
    }
    .ok_or_else(|| {
        CoreError::Validation(format!(
            "native_review_subject_mismatch: {field_prefix} obligation '{ob_id}' for acceptance '{acc_id}' missing from native_attempt.obligations"
        ))
    })?;

    if auth_pkt.get("id").and_then(Value::as_str).map(str::trim) != Some(ckpt_id) {
        return Err(CoreError::Validation(format!(
            "native_review_subject_mismatch: {field_prefix} authenticated checkpoint packet id disagrees with delivered checkpoint '{ckpt_id}'"
        )));
    }
    let outcome = acc
        .get("outcome")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let expected_ckpt_kind = match outcome {
        "reduction" => "reduction",
        "proof" | "counterexample" => "proof",
        "obstruction" => "obstruction",
        _ => {
            return Err(CoreError::Validation(format!(
                "native_review_subject_mismatch: {field_prefix} acceptance '{acc_id}' has unsupported outcome '{outcome}'"
            )));
        }
    };
    let pkt_kind = auth_pkt
        .get("kind")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if pkt_kind != expected_ckpt_kind
        || ckpt.get("kind").and_then(Value::as_str).map(str::trim) != Some(pkt_kind)
    {
        return Err(CoreError::Validation(format!(
            "native_review_subject_mismatch: {field_prefix} authenticated checkpoint kind '{pkt_kind}' disagrees with delivered acceptance '{acc_id}' ({outcome})"
        )));
    }
    let pkt_ob = auth_pkt
        .get("obligation_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if pkt_ob != ob_id
        || ckpt
            .get("obligation_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .is_some_and(|c_ob| c_ob != ob_id)
    {
        return Err(CoreError::Validation(format!(
            "native_review_subject_mismatch: {field_prefix} authenticated checkpoint obligation '{pkt_ob}' disagrees with delivered acceptance '{acc_id}' obligation '{ob_id}'"
        )));
    }

    let pkt_claim = auth_pkt
        .get("claim")
        .filter(|v| v.is_object())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "native_review_subject_mismatch: {field_prefix} authenticated checkpoint packet '{ckpt_id}' missing claim object"
            ))
        })?;
    let ckpt_claim = ckpt.get("claim").filter(|v| v.is_object()).ok_or_else(|| {
        CoreError::Validation(format!(
            "native_review_subject_mismatch: {field_prefix} delivered checkpoint '{ckpt_id}' missing claim object"
        ))
    })?;
    if encode_canonical_json(pkt_claim)? != encode_canonical_json(ckpt_claim)? {
        return Err(CoreError::Validation(format!(
            "native_review_subject_mismatch: {field_prefix} delivered checkpoint '{ckpt_id}' claim disagrees with authenticated review packet"
        )));
    }
    let pkt_claim_id = compute_claim_identity(pkt_claim)?;
    let ob_claim = ob.get("claim").filter(|v| v.is_object()).ok_or_else(|| {
        CoreError::Validation(format!(
            "native_review_subject_mismatch: {field_prefix} delivered obligation '{ob_id}' missing claim object"
        ))
    })?;
    let ob_claim_id = compute_claim_identity(ob_claim)?;
    if matches!(expected_ckpt_kind, "proof" | "reduction") && pkt_claim_id != ob_claim_id {
        return Err(CoreError::Validation(format!(
            "native_review_subject_mismatch: {field_prefix} authenticated checkpoint '{ckpt_id}' claim identity '{pkt_claim_id}' disagrees with delivered obligation '{ob_id}' claim identity '{ob_claim_id}'"
        )));
    }
    if let Some(acc_cid) = acc
        .get("claim_identity")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && acc_cid != ob_claim_id
    {
        return Err(CoreError::Validation(format!(
            "native_review_subject_mismatch: {field_prefix} delivered acceptance '{acc_id}' claim_identity '{acc_cid}' disagrees with authenticated claim '{ob_claim_id}'"
        )));
    }
    if let (Some(pkt_ev), Some(acc_ev)) = (
        auth_pkt.get("evidence_digests").and_then(Value::as_array),
        acc.get("evidence_digests").and_then(Value::as_array),
    ) && pkt_ev != acc_ev
    {
        return Err(CoreError::Validation(format!(
            "native_review_subject_mismatch: {field_prefix} delivered acceptance '{acc_id}' evidence_digests disagrees with authenticated checkpoint packet"
        )));
    }

    let auth_cand_opt = auth_pkt.get("result_candidate").filter(|v| v.is_object());
    let ckpt_cand_opt = ckpt.get("result_candidate").filter(|v| v.is_object());
    if require_strict_envelope && auth_cand_opt.is_none() {
        return Err(CoreError::Validation(format!(
            "native_review_subject_mismatch: {field_prefix} strict authenticated checkpoint packet '{ckpt_id}' is missing result_candidate"
        )));
    }
    if auth_cand_opt.is_some() != ckpt_cand_opt.is_some()
        && (require_strict_envelope || ckpt_cand_opt.is_some())
    {
        return Err(CoreError::Validation(format!(
            "native_review_subject_mismatch: {field_prefix} delivered checkpoint '{ckpt_id}' result_candidate presence disagrees with authenticated review packet"
        )));
    }
    if let (Some(auth_cand), Some(ckpt_cand)) = (auth_cand_opt, ckpt_cand_opt) {
        if encode_canonical_json(auth_cand)? != encode_canonical_json(ckpt_cand)? {
            return Err(CoreError::Validation(format!(
                "native_review_subject_mismatch: {field_prefix} delivered checkpoint '{ckpt_id}' result_candidate disagrees with authenticated review packet"
            )));
        }
        let auth_cand_dig = compute_canonical_digest(auth_cand)?;
        if let Some(acc_cdig) = acc
            .get("result_candidate_digest")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && acc_cdig != auth_cand_dig
        {
            return Err(CoreError::Validation(format!(
                "native_review_subject_mismatch: {field_prefix} delivered acceptance '{acc_id}' result_candidate_digest '{acc_cdig}' disagrees with authenticated packet candidate '{auth_cand_dig}'"
            )));
        }
        if auth_cand.get("outcome").and_then(Value::as_str) != Some(outcome)
            || auth_cand.get("claim_identity").and_then(Value::as_str)
                != Some(pkt_claim_id.as_str())
            || auth_cand.get("classification").and_then(Value::as_str)
                != acc.get("classification").and_then(Value::as_str)
            || auth_cand.get("standard").and_then(Value::as_str)
                != acc.get("standard").and_then(Value::as_str)
        {
            return Err(CoreError::Validation(format!(
                "native_review_subject_mismatch: {field_prefix} delivered acceptance '{acc_id}' outcome/claim/classification/standard disagrees with authenticated checkpoint result_candidate"
            )));
        }
        let mut auth_deps: Vec<String> = auth_cand
            .get("dependency_ids")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "native_review_subject_mismatch: {field_prefix} authenticated result_candidate for '{ckpt_id}' missing dependency_ids"
                ))
            })?
            .iter()
            .map(|v| {
                v.as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .ok_or_else(|| {
                        CoreError::Validation(format!(
                            "native_review_subject_mismatch: {field_prefix} authenticated result_candidate for '{ckpt_id}' has invalid dependency_ids entry"
                        ))
                    })
            })
            .collect::<CoreResult<Vec<_>>>()?;
        auth_deps.sort();
        let mut acc_deps: Vec<String> = match acc.get("dependency_ids").filter(|v| !v.is_null()) {
            None => Vec::new(),
            Some(Value::Array(arr)) => arr
                .iter()
                .map(|v| {
                    v.as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .ok_or_else(|| {
                            CoreError::Validation(format!(
                                "native_review_subject_mismatch: {field_prefix} acceptance '{acc_id}' has invalid dependency_ids entry"
                            ))
                        })
                })
                .collect::<CoreResult<Vec<_>>>()?,
            Some(_) => {
                return Err(CoreError::Validation(format!(
                    "native_review_subject_mismatch: {field_prefix} acceptance '{acc_id}' dependency_ids must be an array"
                )));
            }
        };
        acc_deps.sort();
        if auth_deps != acc_deps {
            return Err(CoreError::Validation(format!(
                "native_review_subject_mismatch: {field_prefix} delivered acceptance '{acc_id}' dependency_ids disagrees with authenticated checkpoint result_candidate"
            )));
        }
        let auth_ft = auth_cand
            .get("formal_target")
            .filter(|v| !v.is_null())
            .or_else(|| auth_pkt.get("formal_target").filter(|v| !v.is_null()));
        let acc_ft = acc.get("formal_target").filter(|v| !v.is_null());
        match (auth_ft, acc_ft) {
            (Some(aft), Some(dft)) => {
                if encode_canonical_json(&strip_correspondence_standing_for_subject_eq(aft))?
                    != encode_canonical_json(&strip_correspondence_standing_for_subject_eq(dft))?
                {
                    return Err(CoreError::Validation(format!(
                        "native_review_subject_mismatch: {field_prefix} delivered acceptance '{acc_id}' formal_target disagrees with authenticated checkpoint packet"
                    )));
                }
            }
            (Some(_), None) | (None, Some(_)) => {
                return Err(CoreError::Validation(format!(
                    "native_review_subject_mismatch: {field_prefix} delivered acceptance '{acc_id}' formal_target presence disagrees with authenticated checkpoint packet"
                )));
            }
            (None, None) => {}
        }
        if outcome == "reduction" {
            let auth_rid = auth_cand
                .get("route_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    CoreError::Validation(format!(
                        "native_review_subject_mismatch: {field_prefix} authenticated reduction result_candidate for '{ckpt_id}' missing route_id"
                    ))
                })?;
            if acc.get("route_id").and_then(Value::as_str).map(str::trim) != Some(auth_rid)
                || ckpt
                    .get("route_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .is_some_and(|r| r != auth_rid)
            {
                return Err(CoreError::Validation(format!(
                    "native_review_subject_mismatch: {field_prefix} delivered reduction '{acc_id}' route_id disagrees with authenticated checkpoint packet '{auth_rid}'"
                )));
            }
            let route = if let Some(idx) = indexes_opt {
                subject_scans += 1;
                idx.route_by_id.get(auth_rid).copied()
            } else {
                native
                    .get("routes")
                    .and_then(Value::as_array)
                    .and_then(|arr| {
                        subject_scans += arr.len();
                        arr.iter().find(|r| {
                            r.get("id").and_then(Value::as_str).map(str::trim) == Some(auth_rid)
                        })
                    })
            }
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "native_review_subject_mismatch: {field_prefix} reduction '{acc_id}' references missing route '{auth_rid}'"
                ))
            })?;
            if let Some(auth_prems) = auth_cand
                .get("premise_obligation_ids")
                .and_then(Value::as_array)
                && route.get("premises").and_then(Value::as_array) != Some(auth_prems)
            {
                return Err(CoreError::Validation(format!(
                    "native_review_subject_mismatch: {field_prefix} delivered route '{auth_rid}' premises disagree with authenticated reduction checkpoint '{ckpt_id}'"
                )));
            }
            let auth_imp_dig_opt = auth_cand
                .get("route_implication_digest")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if require_strict_envelope && auth_imp_dig_opt.is_none() {
                return Err(CoreError::Validation(format!(
                    "native_review_subject_mismatch: {field_prefix} strict reduction candidate for '{ckpt_id}' missing route_implication_digest"
                )));
            }
            if let Some(auth_imp_dig) = auth_imp_dig_opt {
                let objective_id = native
                    .get("objective_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                let owned_obs;
                let obs_by_id: &BTreeMap<&str, &Value> = if let Some(idx) = indexes_opt {
                    &idx.ob_by_id
                } else {
                    owned_obs = native
                        .get("obligations")
                        .and_then(Value::as_array)
                        .map(|arr| {
                            subject_scans += arr.len();
                            arr.iter()
                                .filter_map(|o| {
                                    o.get("id")
                                        .and_then(Value::as_str)
                                        .map(str::trim)
                                        .map(|id| (id, o))
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    &owned_obs
                };
                subject_scans += 1 + route
                    .get("premises")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                let (reconstructed_imp_dig, _) = build_canonical_route_review_packet_and_digest(
                    objective_id,
                    effective_contract_digest,
                    auth_rid,
                    route,
                    |oid| {
                        obs_by_id
                            .get(oid)
                            .and_then(|o| o.get("claim"))
                            .map(compute_claim_identity)
                            .transpose()
                    },
                )?;
                if reconstructed_imp_dig != auth_imp_dig {
                    return Err(CoreError::Validation(format!(
                        "native_review_subject_mismatch: {field_prefix} delivered route '{auth_rid}' implication digest '{reconstructed_imp_dig}' disagrees with authenticated reduction checkpoint '{auth_imp_dig}'"
                    )));
                }
            }
        } else {
            // Round 35 P0-1: Non-reduction acceptances and checkpoints MUST NOT carry a `route_id`
            // association so a proof or counterexample can never be linked to an unrelated route
            // adverse lifecycle transition.
            let has_non_empty_route_id = |v: &Value| {
                v.get("route_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .is_some_and(|s| !s.is_empty())
            };
            if has_non_empty_route_id(acc)
                || has_non_empty_route_id(ckpt)
                || has_non_empty_route_id(auth_cand)
                || has_non_empty_route_id(auth_pkt)
            {
                return Err(CoreError::Validation(format!(
                    "native_review_subject_mismatch: {field_prefix} non-reduction acceptance '{acc_id}' (outcome '{outcome}') cannot carry route_id metadata"
                )));
            }
        }
    }
    Ok(subject_scans)
}

fn extract_sorted_string_list(val: Option<&Value>, label: &str) -> CoreResult<Vec<String>> {
    let Some(raw) = val else {
        return Ok(Vec::new());
    };
    let arr = raw.as_array().ok_or_else(|| {
        CoreError::Validation(format!(
            "native_attempt_acceptance_status_unauthenticated: {label} must be an array of strings"
        ))
    })?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "native_attempt_acceptance_status_unauthenticated: {label} contains invalid entry"
                ))
            })?;
        out.push(s.to_string());
    }
    out.sort();
    Ok(out)
}

fn is_positively_identified_historical_v1_acceptance(native: &Value, acc: &Value) -> bool {
    acc.get("acceptance_policy_version").and_then(Value::as_u64) == Some(1)
        && native
            .pointer("/state/witness_mode")
            .and_then(Value::as_str)
            == Some("historical_v1_closure")
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct LifecycleValidationStats {
    pub orig_auth_calls: usize,
    pub adv_auth_calls: usize,
    pub causal_visits: usize,
    pub review_record_scans: usize,
    pub lifecycle_event_scans: usize,
    pub chronology_candidate_scans: usize,
    pub chronology_adv_auth_calls: usize,
    pub chronology_scope_resolutions: usize,
    pub chronology_scope_index_membership_checks: usize,
}

type LatestAdverseByCkptMap = BTreeMap<(String, String, String, String), Option<(String, u64)>>;

/// Once-per-snapshot resolved index over non-ordinary native/result assignments derived strictly
/// from CAS-verified blind packets rather than unverified assignment scope metadata (Round 29 P1-3,
/// Round 32 P0-1 & P2-1). Keys `by_target` by authenticated `(env_obj_id, env_cdig, target_id)`
/// and `by_digest` by authenticated `native_packet` / historical digest so validating many
/// checkpoints, routes, or closures runs in O(K) once per snapshot and tampered assignment scope
/// metadata can never hide an authenticated review.
#[derive(Debug, Default, Clone)]
pub(crate) struct ResolvedPacketDerivedScope {
    pub(crate) by_target: BTreeMap<(String, String, String), Vec<String>>,
    pub(crate) by_digest: BTreeMap<String, Vec<String>>,
}

struct PendingCkptAdverseInvs<'a> {
    cid: &'a str,
    ckpt_sha: String,
    invs: Vec<(String, String, Option<String>)>,
}

/// Reusable per-snapshot memo for checkpoint, route, and closure store adverse-review chronology
/// checks (Round 28 P2-1, Round 29 P1-3 & P2-1, Round 32 P0-1 & P1-1): shares ONE lazily built
/// event-revision index, ONE once-per-snapshot verified blind-packet target/digest index, ONE
/// per-target cache of latest authenticated adverse reviews, and ONE aggregate work budget.
#[derive(Debug, Clone)]
pub(crate) struct PinnedChronologyMemo {
    pub(crate) attempt_event_rev_by_id: Option<BTreeMap<(String, String), u64>>,
    pub(crate) latest_adverse_by_ckpt: LatestAdverseByCkptMap,
    pub(crate) resolved_packet_index: Option<ResolvedPacketDerivedScope>,
    pub(crate) review_index_charged: bool,
    pub(crate) budget: crate::math_search::WitnessWorkBudget,
    pub(crate) index_budget: crate::math_search::WitnessWorkBudget,
    pub(crate) candidate_scans: usize,
    pub(crate) adv_auth_calls: usize,
    pub(crate) scope_resolutions: usize,
    pub(crate) scope_index_membership_checks: usize,
    pub(crate) event_index_builds: usize,
    pub(crate) event_scans: usize,
    pub(crate) review_record_scans: usize,
    pub(crate) projected_event_units: usize,
}

impl PinnedChronologyMemo {
    pub(crate) fn new() -> Self {
        Self {
            attempt_event_rev_by_id: None,
            latest_adverse_by_ckpt: BTreeMap::new(),
            resolved_packet_index: None,
            review_index_charged: false,
            budget: crate::math_search::WitnessWorkBudget::new(
                crate::math_search::MAX_WITNESS_WORK_UNITS,
            ),
            index_budget: crate::math_search::WitnessWorkBudget::new(MAX_SNAPSHOT_INDEX_SCAN_UNITS),
            candidate_scans: 0,
            adv_auth_calls: 0,
            scope_resolutions: 0,
            scope_index_membership_checks: 0,
            event_index_builds: 0,
            event_scans: 0,
            review_record_scans: 0,
            projected_event_units: 0,
        }
    }
}

#[derive(Clone, Copy)]
enum EventRevMapRef<'a> {
    Borrowed(&'a BTreeMap<(&'a str, &'a str), u64>),
    Owned(&'a BTreeMap<(String, String), u64>),
}

impl EventRevMapRef<'_> {
    fn get_rev(self, rec_kind: &str, inv_id: &str) -> Option<u64> {
        match self {
            Self::Borrowed(m) => m.get(&(rec_kind, inv_id)).copied(),
            Self::Owned(m) => m.get(&(rec_kind.to_string(), inv_id.to_string())).copied(),
        }
    }
}

#[derive(Clone)]
struct VerifiedCausalAcceptance {
    checkpoint_id: String,
    checkpoint_sha256: String,
    route_id: Option<String>,
    authenticated_deps: Vec<String>,
    orig_order_rev: u64,
}

struct VerifiedAdverseReviewCacheEntry {
    verified: crate::math_search::VerifiedReviewAttestation,
    adv_order_rev: u64,
    lookup_reviewer_id: String,
    lookup_ckpt_sha: String,
    require_strict: bool,
}

struct LifecycleValidationCache {
    verified_orig: BTreeMap<String, VerifiedCausalAcceptance>,
    verified_adv: BTreeMap<(String, String, String, bool), VerifiedAdverseReviewCacheEntry>,
    causal_reach: BTreeMap<(String, String), Option<String>>,
    adverse_causes: Vec<(String, String, u64)>,
    route_adverse_causes: Vec<(String, String, u64)>,
    latest_adverse_by_ckpt: LatestAdverseByCkptMap,
    resolved_packet_index: Option<ResolvedPacketDerivedScope>,
    budget: crate::math_search::WitnessWorkBudget,
    stats: LifecycleValidationStats,
}

impl LifecycleValidationCache {
    fn new() -> Self {
        Self {
            verified_orig: BTreeMap::new(),
            verified_adv: BTreeMap::new(),
            causal_reach: BTreeMap::new(),
            adverse_causes: Vec::new(),
            route_adverse_causes: Vec::new(),
            latest_adverse_by_ckpt: BTreeMap::new(),
            resolved_packet_index: None,
            budget: crate::math_search::WitnessWorkBudget::new(
                crate::math_search::MAX_WITNESS_WORK_UNITS,
            ),
            stats: LifecycleValidationStats::default(),
        }
    }
}

/// Separate upper bound for one-time reusable snapshot index construction (events and review
/// tables) so unrelated workspace activity cannot prematurely exhaust the per-objective
/// `MAX_WITNESS_WORK_UNITS` mathematical lifecycle graph budget (Round 26 P1-4).
pub const MAX_SNAPSHOT_INDEX_SCAN_UNITS: usize = 1_000_000;

struct ProposedLifecycleOverlay<'a> {
    new_links_by_key: &'a BTreeMap<String, Value>,
    new_lifecycles_by_key: &'a BTreeMap<String, Value>,
    allow_uncommitted_controller_invalidation: bool,
    projected_tx_changes: usize,
}

fn project_acceptance_link_semantic_fields(link: &Value) -> Value {
    let mut obj = serde_json::Map::new();
    for key in [
        "attack_root",
        "objective_id",
        "acceptance_digest",
        "delivered_acceptance_digest",
        "acceptance_id",
        "checkpoint_id",
        "evidence_digests",
        "review",
    ] {
        if let Some(val) = link.get(key)
            && !val.is_null()
        {
            obj.insert(key.to_string(), val.clone());
        }
    }
    Value::Object(obj)
}

/// Detects genuine `0.95.0` historical `native_acceptance_review` links, which stored only the
/// base metadata plus `review: { "assignment_id": ... }` without v2 expanded fields (Round 26 P1-2).
fn is_historical_v1_acceptance_link(link: &Value) -> bool {
    if link
        .get("delivered_acceptance_digest")
        .is_some_and(|v| !v.is_null())
    {
        return false;
    }
    let Some(review_obj) = link.get("review").and_then(Value::as_object) else {
        return false;
    };
    review_obj.len() == 1
        && review_obj
            .get("assignment_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .is_some_and(|s| !s.is_empty())
}

fn project_historical_v1_acceptance_link_fields(link: &Value) -> Value {
    let mut obj = serde_json::Map::new();
    for key in [
        "attack_root",
        "objective_id",
        "acceptance_digest",
        "acceptance_id",
        "checkpoint_id",
        "evidence_digests",
    ] {
        if let Some(val) = link.get(key)
            && !val.is_null()
        {
            obj.insert(key.to_string(), val.clone());
        }
    }
    if let Some(asg_id) = link
        .pointer("/review/assignment_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let mut rv = serde_json::Map::new();
        rv.insert("assignment_id".into(), Value::String(asg_id.to_string()));
        obj.insert("review".into(), Value::Object(rv));
    }
    Value::Object(obj)
}

fn project_lifecycle_semantic_fields(lc: &Value) -> Value {
    let mut obj = serde_json::Map::new();
    for key in [
        "attack_root",
        "objective_id",
        "acceptance_id",
        "status",
        "delivered_acceptance_digest",
        "checkpoint_id",
        "reason",
        "adverse_review",
    ] {
        if let Some(val) = lc.get(key)
            && !val.is_null()
        {
            obj.insert(key.to_string(), val.clone());
        }
    }
    Value::Object(obj)
}

fn project_route_link_semantic_fields(link: &Value) -> Value {
    let mut obj = serde_json::Map::new();
    for key in [
        "attack_root",
        "objective_id",
        "route_id",
        "review_id",
        "route_digest",
        "delivered_route_digest",
        "review",
    ] {
        if let Some(val) = link.get(key)
            && !val.is_null()
        {
            obj.insert(key.to_string(), val.clone());
        }
    }
    Value::Object(obj)
}

pub(crate) fn verify_existing_acceptance_link_matches(
    link_key: &str,
    existing: &Value,
    proposed: &Value,
) -> CoreResult<()> {
    let proposed_is_historical_v1 = proposed
        .pointer("/review/strict_envelope")
        .and_then(Value::as_bool)
        == Some(false)
        && proposed
            .pointer("/review/acceptance_policy_version")
            .and_then(Value::as_u64)
            == Some(1);
    if proposed_is_historical_v1 && is_historical_v1_acceptance_link(existing) {
        let existing_dig =
            compute_canonical_digest(&project_historical_v1_acceptance_link_fields(existing))?;
        let proposed_dig =
            compute_canonical_digest(&project_historical_v1_acceptance_link_fields(proposed))?;
        if existing_dig != proposed_dig {
            return Err(CoreError::Validation(format!(
                "native_review_link_conflict: destination store already contains a conflicting historical native_acceptance_review record at key '{link_key}'"
            )));
        }
        return Ok(());
    }
    let existing_dig =
        compute_canonical_digest(&project_acceptance_link_semantic_fields(existing))?;
    let proposed_dig =
        compute_canonical_digest(&project_acceptance_link_semantic_fields(proposed))?;
    if existing_dig != proposed_dig {
        return Err(CoreError::Validation(format!(
            "native_review_link_conflict: destination store already contains a conflicting native_acceptance_review record at key '{link_key}'"
        )));
    }
    Ok(())
}

pub(crate) fn verify_existing_lifecycle_matches(
    lc_key: &str,
    existing: &Value,
    proposed: &Value,
) -> CoreResult<()> {
    let existing_dig = compute_canonical_digest(&project_lifecycle_semantic_fields(existing))?;
    let proposed_dig = compute_canonical_digest(&project_lifecycle_semantic_fields(proposed))?;
    if existing_dig != proposed_dig {
        return Err(CoreError::Validation(format!(
            "native_attempt_lifecycle_conflict: destination store already contains a conflicting native_acceptance_lifecycle record at key '{lc_key}'"
        )));
    }
    Ok(())
}

/// Pre-indexed logical-identity conflict checker for `native_acceptance_lifecycle` records
/// (Round 26 P0-1, Round 27 P2-1). Built once in O(|records|) per pinned snapshot or transaction
/// (charged to `budget`) and queried in O(1) per proposed lifecycle record, preventing both
/// terminal-status substitution at alternate digest-derived keys and O(N^2) table rescans.
pub(crate) struct NativeLifecycleLogicalIndex {
    by_acc_id: BTreeMap<String, Vec<(String, Value)>>,
}

impl NativeLifecycleLogicalIndex {
    pub(crate) fn build_from_records(
        existing_lcs: Option<&BTreeMap<String, crate::store::StoredRecord>>,
        att_root: &str,
        obj_id: &str,
        budget: &mut crate::math_search::WitnessWorkBudget,
    ) -> CoreResult<Self> {
        let mut by_acc_id: BTreeMap<String, Vec<(String, Value)>> = BTreeMap::new();
        if let Some(records) = existing_lcs {
            for (ex_key, stored) in records {
                budget.charge(1, "native_attempt_lifecycle_resource_limit")?;
                let ex_lc = &stored.value;
                if ex_lc.get("attack_root").and_then(Value::as_str) != Some(att_root)
                    || ex_lc.get("objective_id").and_then(Value::as_str) != Some(obj_id)
                {
                    continue;
                }
                let ex_acc_id = ex_lc
                    .get("acceptance_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                if !ex_acc_id.is_empty() {
                    by_acc_id
                        .entry(ex_acc_id.to_string())
                        .or_default()
                        .push((ex_key.clone(), ex_lc.clone()));
                }
            }
        }
        Ok(Self { by_acc_id })
    }

    pub(crate) fn verify_and_record(
        &mut self,
        lc_key: &str,
        proposed: &Value,
        budget: &mut crate::math_search::WitnessWorkBudget,
    ) -> CoreResult<()> {
        budget.charge(1, "native_attempt_lifecycle_resource_limit")?;
        let Some(prop_acc_id) = proposed
            .get("acceptance_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Err(CoreError::Validation(
                "native_attempt_lifecycle_invalid: proposed native_acceptance_lifecycle record missing acceptance_id"
                    .into(),
            ));
        };
        let prop_status = proposed
            .get("status")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if let Some(existing_entries) = self.by_acc_id.get(prop_acc_id) {
            for (ex_key, ex_lc) in existing_entries {
                budget.charge(1, "native_attempt_lifecycle_resource_limit")?;
                if ex_key != lc_key {
                    let ex_status = ex_lc
                        .get("status")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .unwrap_or("");
                    return Err(CoreError::Validation(format!(
                        "native_attempt_lifecycle_conflict: destination store already contains a terminal native_acceptance_lifecycle record for acceptance '{prop_acc_id}' at key '{ex_key}' (status='{ex_status}') incompatible with proposed key '{lc_key}' (status='{prop_status}')"
                    )));
                }
                verify_existing_lifecycle_matches(lc_key, ex_lc, proposed)?;
            }
            return Ok(());
        }
        self.by_acc_id
            .entry(prop_acc_id.to_string())
            .or_default()
            .push((lc_key.to_string(), proposed.clone()));
        Ok(())
    }
}

pub(crate) struct CheckpointChronologyCheckRequest<'a> {
    pub(crate) snap: &'a StoreSnapshot,
    pub(crate) artifacts: &'a ArtifactStore,
    pub(crate) review_index: &'a crate::review::ReviewSnapshotIndex<'a>,
    pub(crate) obj_id: &'a str,
    pub(crate) contract_digest: &'a str,
    pub(crate) ckpt_id: &'a str,
    pub(crate) ckpt_sha: &'a str,
    pub(crate) approving_inv_id: &'a str,
    pub(crate) context_label: &'a str,
    pub(crate) err_prefix: &'a str,
}

/// Collects all candidate result-role (`"native_math"` and `"result"`) review assignments that
/// might target `(obj_id, contract_digest, ckpt_id)` — covering BOTH explicit/dossier-indexed
/// assignments and packet-derived assignments whose target is stored only inside the verified
/// CAS blind packet (Round 28 P0-1). Returns `(assignment_id, is_explicit_target)` pairs.
/// Loads and verifies an assignment's blind-packet JSON using the single shared provenance
/// classifier `review::classify_assignment_native_math_provenance` (Round 30 P1-2 & P1-3,
/// Round 31 P0-1, P1-2, & P1-3):
/// - `Contradictory` (`subject_kind == "ordinary"` alongside native provenance signals) ALWAYS
///   fails closed so tampered discriminators can never hide genuine adverse reviews.
/// - `ModernNative` MUST carry an intact object `packet` `ArtifactRef` whose verified CAS payload
///   is a JSON object containing a non-empty object-valued `review_subject.native_packet` or
///   `native_packet`; missing/malformed references, non-object JSON, empty objects, raw
///   checkpoints, or packets stripped of `native_packet` fail closed without falling back to
///   historical mode.
/// - `HistoricalNative` fails closed on malformed (`null`/non-object) `packet` values and
///   corrupted or non-object CAS blind packets, while permitting genuinely absent (`None`)
///   historical `packet` keys.
/// - `AuthoritativeOrdinary` is disjoint and skipped without touching CAS; `LegacyOrdinary`
///   inspects intact blind packets for historical digest discovery without letting missing or
///   unreadable ordinary packets block unrelated math objectives.
fn read_verified_assignment_blind_packet_for_chronology(
    cand_asg: &Value,
    cand_asg_id: &str,
    artifacts: &ArtifactStore,
    err_prefix: &str,
    context_label: &str,
) -> CoreResult<Option<Value>> {
    use crate::review::AssignmentNativeMathProvenance;

    let prov = crate::review::classify_assignment_native_math_provenance(cand_asg);
    match prov {
        AssignmentNativeMathProvenance::Contradictory => {
            return Err(CoreError::Validation(format!(
                "{err_prefix}: completed review_assignment '{cand_asg_id}'{context_label} has contradictory subject_kind='ordinary' alongside native mathematics provenance"
            )));
        }
        AssignmentNativeMathProvenance::AuthoritativeOrdinary => {
            return Ok(None);
        }
        AssignmentNativeMathProvenance::ModernNative
        | AssignmentNativeMathProvenance::HistoricalNative
        | AssignmentNativeMathProvenance::LegacyOrdinary => {}
    }
    let modern_native = prov == AssignmentNativeMathProvenance::ModernNative;
    let native_scoped = matches!(
        prov,
        AssignmentNativeMathProvenance::ModernNative
            | AssignmentNativeMathProvenance::HistoricalNative
    );
    let pkt_val = match cand_asg.get("packet") {
        None => {
            if modern_native {
                return Err(CoreError::Validation(format!(
                    "{err_prefix}: completed review_assignment '{cand_asg_id}'{context_label} is missing required blind packet reference"
                )));
            }
            return Ok(None);
        }
        Some(v) if !v.is_object() => {
            if native_scoped {
                return Err(CoreError::Validation(format!(
                    "{err_prefix}: completed review_assignment '{cand_asg_id}'{context_label} has malformed non-object blind packet reference"
                )));
            }
            return Ok(None);
        }
        Some(v) => v,
    };
    let pkt_ref: ArtifactRef = match serde_json::from_value(pkt_val.clone()) {
        Ok(r) => r,
        Err(e) => {
            if native_scoped {
                return Err(CoreError::Validation(format!(
                    "{err_prefix}: completed review_assignment '{cand_asg_id}'{context_label} has invalid blind packet reference: {e}"
                )));
            }
            return Ok(None);
        }
    };
    let pkt_bytes = match artifacts.read_verified(&pkt_ref) {
        Ok(b) => b,
        Err(e) => {
            if native_scoped {
                return Err(CoreError::Validation(format!(
                    "{err_prefix}: completed review_assignment '{cand_asg_id}'{context_label} blind packet integrity check failed: {e}"
                )));
            }
            return Ok(None);
        }
    };
    let pkt_json = match std::str::from_utf8(&pkt_bytes)
        .ok()
        .and_then(|s| parse_strict_json(s.trim(), DEFAULT_JSON_MAX_DEPTH).ok())
    {
        Some(v) => v,
        None => {
            if native_scoped {
                return Err(CoreError::Validation(format!(
                    "{err_prefix}: completed review_assignment '{cand_asg_id}'{context_label} blind packet is not valid JSON"
                )));
            }
            return Ok(None);
        }
    };
    if !pkt_json.is_object() {
        if native_scoped {
            return Err(CoreError::Validation(format!(
                "{err_prefix}: completed review_assignment '{cand_asg_id}'{context_label} blind packet must be a JSON object"
            )));
        }
        return Ok(None);
    }
    if modern_native {
        let _ = crate::math_search::validate_modern_blind_packet_and_assignment_scope(
            artifacts,
            cand_asg,
            cand_asg_id,
            &pkt_json,
        )
        .map_err(|err| {
            CoreError::Validation(format!(
                "{err_prefix}: completed modern native review_assignment '{cand_asg_id}'{context_label} failed blind packet integrity check: {err}"
            ))
        })?;
    }
    Ok(Some(pkt_json))
}

struct TrackedAssignmentKey<'a> {
    id: &'a str,
    eq_comparisons: &'a Cell<usize>,
}

impl PartialEq for TrackedAssignmentKey<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.eq_comparisons.set(self.eq_comparisons.get() + 1);
        self.id == other.id
    }
}

impl Eq for TrackedAssignmentKey<'_> {}

impl Hash for TrackedAssignmentKey<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

/// Resolves verified blind-packet target and digest bindings ONCE per pinned snapshot across all
/// non-ordinary native/result assignments without trusting assignment scope metadata
/// (Round 29 P1-3, Round 30 P1-2/P1-3/P2-1, Round 31 P0-1/P1-2/P1-3/P2-1, Round 32 P0-1/P1-2/P2-1).
/// Deduplicates destination bucket insertions through `HashSet<TrackedAssignmentKey>` so actual
/// container equality comparisons stay O(1) per alias and are directly measured.
fn ensure_packet_derived_index_resolved(
    snap: &StoreSnapshot,
    artifacts: &ArtifactStore,
    review_index: &crate::review::ReviewSnapshotIndex<'_>,
    err_prefix: &str,
    state: &mut ChronologyScanState<'_>,
) -> CoreResult<()> {
    if state.resolved_index.is_some() {
        return Ok(());
    }
    let mut resolved = ResolvedPacketDerivedScope::default();
    let eq_comparisons = Cell::new(0usize);
    let mut by_target_seen: BTreeMap<(String, String, String), HashSet<TrackedAssignmentKey<'_>>> =
        BTreeMap::new();
    let mut by_digest_seen: BTreeMap<String, HashSet<TrackedAssignmentKey<'_>>> = BTreeMap::new();
    let ids = &review_index.packet_derived_result_assignments;
    if !ids.is_empty() {
        *state.scope_resolutions += 1;
        for &aid in ids {
            state
                .budget
                .charge(1, "native_attempt_lifecycle_resource_limit")?;
            *state.candidate_scans += 1;
            let Some(cand_asg) = snap.get_record("review_assignment", aid) else {
                continue;
            };
            let Ok((asg_state, asg_scanned)) =
                crate::review::assess_assignment_state_indexed(review_index, aid)
            else {
                continue;
            };
            *state.review_record_scans += asg_scanned;
            if asg_state.get("ready").and_then(Value::as_bool) != Some(true) {
                continue;
            }
            let Some(pkt_json) = read_verified_assignment_blind_packet_for_chronology(
                cand_asg, aid, artifacts, err_prefix, "",
            )?
            else {
                continue;
            };
            let native_pkt_opt = pkt_json
                .pointer("/review_subject/native_packet")
                .or_else(|| pkt_json.get("native_packet"))
                .filter(|v| v.is_object());
            if let Some(np) = native_pkt_opt {
                let verified_obj = pkt_json
                    .pointer("/review_subject/subject_envelope/objective_id")
                    .or_else(|| pkt_json.pointer("/review_subject/objective_id"))
                    .or_else(|| np.get("objective_id"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("")
                    .to_string();
                let verified_cdig = pkt_json
                    .pointer("/review_subject/subject_envelope/contract_digest")
                    .or_else(|| pkt_json.pointer("/review_subject/contract_digest"))
                    .or_else(|| np.get("contract_digest"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("")
                    .to_string();
                if let Some(tid) = extract_packet_derived_target_id(np) {
                    let tkey = (verified_obj, verified_cdig, tid.to_string());
                    if by_target_seen.entry(tkey.clone()).or_default().insert(
                        TrackedAssignmentKey {
                            id: aid,
                            eq_comparisons: &eq_comparisons,
                        },
                    ) {
                        resolved
                            .by_target
                            .entry(tkey)
                            .or_default()
                            .push(aid.to_string());
                    }
                }
                let actual_np_sha = compute_canonical_digest(np)?;
                if by_digest_seen
                    .entry(actual_np_sha.clone())
                    .or_default()
                    .insert(TrackedAssignmentKey {
                        id: aid,
                        eq_comparisons: &eq_comparisons,
                    })
                {
                    resolved
                        .by_digest
                        .entry(actual_np_sha)
                        .or_default()
                        .push(aid.to_string());
                }
            } else {
                let hist_obj = pkt_json
                    .pointer("/review_subject/objective_id")
                    .or_else(|| pkt_json.pointer("/context/objective_id"))
                    .or_else(|| pkt_json.get("objective_id"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("")
                    .to_string();
                let hist_cdig = pkt_json
                    .pointer("/review_subject/contract_digest")
                    .or_else(|| pkt_json.pointer("/context/contract_digest"))
                    .or_else(|| pkt_json.get("contract_digest"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("")
                    .to_string();
                let mut indexed_explicit_target = false;
                for ptr in [
                    "/review_subject/target_id",
                    "/context/target_id",
                    "/target_id",
                ] {
                    if let Some(tid) = pkt_json
                        .pointer(ptr)
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        indexed_explicit_target = true;
                        let tkey = (hist_obj.clone(), hist_cdig.clone(), tid.to_string());
                        if by_target_seen.entry(tkey.clone()).or_default().insert(
                            TrackedAssignmentKey {
                                id: aid,
                                eq_comparisons: &eq_comparisons,
                            },
                        ) {
                            resolved
                                .by_target
                                .entry(tkey)
                                .or_default()
                                .push(aid.to_string());
                        }
                    }
                }
                let has_hist_ckpt_sha = [
                    "/checkpoint_sha256",
                    "/review_subject/checkpoint_sha256",
                    "/context/checkpoint_sha256",
                ]
                .iter()
                .any(|ptr| {
                    pkt_json
                        .pointer(ptr)
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .is_some_and(|s| !s.is_empty())
                });
                // Round 34 P0-1: Mirror historical objective-target binding semantics when a
                // historical non-checkpoint blind packet identifies only `objective_id` without a
                // redundant `target_id`.
                if !indexed_explicit_target && !has_hist_ckpt_sha && !hist_obj.is_empty() {
                    let tkey = (hist_obj.clone(), hist_cdig.clone(), hist_obj.clone());
                    if by_target_seen.entry(tkey.clone()).or_default().insert(
                        TrackedAssignmentKey {
                            id: aid,
                            eq_comparisons: &eq_comparisons,
                        },
                    ) {
                        resolved
                            .by_target
                            .entry(tkey)
                            .or_default()
                            .push(aid.to_string());
                    }
                }
                for ptr in [
                    "/checkpoint_sha256",
                    "/review_subject/checkpoint_sha256",
                    "/context/checkpoint_sha256",
                    "/packet_sha256",
                    "/review_subject/packet_sha256",
                    "/context/packet_sha256",
                ] {
                    if let Some(dsha) = pkt_json
                        .pointer(ptr)
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        let dkey = dsha.to_string();
                        if by_digest_seen.entry(dkey.clone()).or_default().insert(
                            TrackedAssignmentKey {
                                id: aid,
                                eq_comparisons: &eq_comparisons,
                            },
                        ) {
                            resolved
                                .by_digest
                                .entry(dkey)
                                .or_default()
                                .push(aid.to_string());
                        }
                    }
                }
            }
        }
    }
    *state.scope_index_membership_checks += eq_comparisons.get();
    *state.resolved_index = Some(resolved);
    Ok(())
}

struct ResultChronologyQuery<'a> {
    snap: &'a StoreSnapshot,
    artifacts: &'a ArtifactStore,
    review_index: &'a crate::review::ReviewSnapshotIndex<'a>,
    obj_id: &'a str,
    contract_digest: &'a str,
    target_id: &'a str,
    target_digest: &'a str,
    err_prefix: &'a str,
}

fn collect_result_chronology_candidates_cached(
    query: &ResultChronologyQuery<'_>,
    state: &mut ChronologyScanState<'_>,
) -> CoreResult<Vec<String>> {
    ensure_packet_derived_index_resolved(
        query.snap,
        query.artifacts,
        query.review_index,
        query.err_prefix,
        state,
    )?;
    let mut out: Vec<String> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    if let Some(ids) = query
        .review_index
        .result_assignments_by_target
        .get(query.target_id)
    {
        for &aid in ids {
            if seen.insert(aid.to_string()) {
                out.push(aid.to_string());
            }
        }
    }
    if !query.target_digest.is_empty()
        && let Some(ids) = query
            .review_index
            .result_assignments_by_digest
            .get(query.target_digest)
    {
        for &aid in ids {
            if seen.insert(aid.to_string()) {
                out.push(aid.to_string());
            }
        }
    }
    if let Some(resolved) = state.resolved_index.as_ref() {
        for key in [
            (
                query.obj_id.to_string(),
                query.contract_digest.to_string(),
                query.target_id.to_string(),
            ),
            (
                query.obj_id.to_string(),
                String::new(),
                query.target_id.to_string(),
            ),
            (
                String::new(),
                query.contract_digest.to_string(),
                query.target_id.to_string(),
            ),
            (String::new(), String::new(), query.target_id.to_string()),
        ] {
            if let Some(ids) = resolved.by_target.get(&key) {
                for aid in ids {
                    if seen.insert(aid.clone()) {
                        out.push(aid.clone());
                    }
                }
            }
        }
        if !query.target_digest.is_empty()
            && let Some(ids) = resolved.by_digest.get(query.target_digest)
        {
            for aid in ids {
                if seen.insert(aid.clone()) {
                    out.push(aid.clone());
                }
            }
        }
    }
    Ok(out)
}

fn extract_packet_derived_target_id(np: &Value) -> Option<&str> {
    let is_ckpt = np
        .get("id")
        .and_then(Value::as_str)
        .is_some_and(|s| s.trim().starts_with("checkpoint-"))
        && np.get("kind").is_some_and(Value::is_string)
        && np.get("claim").is_some_and(Value::is_object);
    let is_cls = np.get("kind").and_then(Value::as_str) == Some("objective_closure_candidate");
    if is_ckpt {
        np.get("id")
    } else if is_cls {
        np.get("objective_id")
    } else {
        np.get("target_id")
    }
    .and_then(Value::as_str)
    .map(str::trim)
    .filter(|s| !s.is_empty())
}

fn check_historical_assignment_matches_checkpoint(
    cand_asg: &Value,
    pkt_json: Option<&Value>,
    obj_id: &str,
    contract_digest: &str,
    ckpt_id: &str,
    ckpt_sha: &str,
) -> bool {
    fn read_str<'a>(val: &'a Value, ptr: &str) -> Option<&'a str> {
        val.pointer(ptr)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }
    for ptr in ["/review_subject/objective_id", "/context/objective_id"] {
        if read_str(cand_asg, ptr).is_some_and(|o| o != obj_id) {
            return false;
        }
    }
    if let Some(pkt) = pkt_json {
        for ptr in [
            "/review_subject/objective_id",
            "/context/objective_id",
            "/objective_id",
        ] {
            if read_str(pkt, ptr).is_some_and(|o| o != obj_id) {
                return false;
            }
        }
    }
    for ptr in [
        "/review_subject/contract_digest",
        "/context/contract_digest",
        "/contract_digest",
    ] {
        if read_str(cand_asg, ptr).is_some_and(|c| c != contract_digest) {
            return false;
        }
    }
    if let Some(pkt) = pkt_json {
        for ptr in [
            "/review_subject/contract_digest",
            "/context/contract_digest",
            "/contract_digest",
        ] {
            if read_str(pkt, ptr).is_some_and(|c| c != contract_digest) {
                return false;
            }
        }
    }
    // Check explicit target bindings (excluding statement-level dossier IDs such as `"stmt-1"`,
    // which historical digest-bound checkpoint reviews routinely carry, Round 29 P0-1).
    let mut has_explicit_target_match = false;
    for ptr in ["/review_subject/target_id", "/context/target_id"] {
        if let Some(tid) = read_str(cand_asg, ptr) {
            if tid != ckpt_id {
                return false;
            }
            has_explicit_target_match = true;
        }
    }
    if let Some(pkt) = pkt_json {
        for ptr in [
            "/review_subject/target_id",
            "/context/target_id",
            "/target_id",
        ] {
            if let Some(tid) = read_str(pkt, ptr) {
                if tid != ckpt_id {
                    return false;
                }
                has_explicit_target_match = true;
            }
        }
    }
    if let Some(did) = cand_asg
        .get("dossier_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if did == ckpt_id {
            has_explicit_target_match = true;
        } else if did.starts_with("checkpoint-") {
            return false;
        }
    }
    // Check positive checkpoint_sha256 binding matching historical `resolve_review_attestation`
    // (`math_search.rs:1533-1561`): allow matching `checkpoint_sha256` without requiring a
    // redundant `target_id`, while rejecting any contradictory digest.
    let mut has_positive_ckpt_sha_match = false;
    for ptr in [
        "/review_subject/checkpoint_sha256",
        "/context/checkpoint_sha256",
        "/checkpoint_sha256",
    ] {
        if let Some(sha) = read_str(cand_asg, ptr) {
            if sha != ckpt_sha {
                return false;
            }
            has_positive_ckpt_sha_match = true;
        }
    }
    if let Some(pkt) = pkt_json {
        for ptr in [
            "/checkpoint_sha256",
            "/review_subject/checkpoint_sha256",
            "/context/checkpoint_sha256",
        ] {
            if let Some(sha) = read_str(pkt, ptr) {
                if sha != ckpt_sha {
                    return false;
                }
                has_positive_ckpt_sha_match = true;
            }
        }
    }
    for ptr in ["/context/packet_sha256", "/packet_sha256"] {
        if read_str(cand_asg, ptr).is_some_and(|sha| sha != ckpt_sha) {
            return false;
        }
    }
    if let Some(pkt) = pkt_json {
        for ptr in [
            "/packet_sha256",
            "/review_subject/packet_sha256",
            "/context/packet_sha256",
        ] {
            if read_str(pkt, ptr).is_some_and(|sha| sha != ckpt_sha) {
                return false;
            }
        }
    }
    has_positive_ckpt_sha_match || has_explicit_target_match
}

/// Checks whether a historical (non-strict) review assignment matches a non-checkpoint target
/// (route or objective closure) without conflating different explicit `packet_sha256` bindings
/// (Round 33 P2-1): preserves compatibility when packet digest metadata is genuinely absent while
/// disqualifying any contradictory explicit digest, target, objective, contract, or checkpoint
/// binding.
fn check_historical_assignment_matches_non_checkpoint_target(
    cand_asg: &Value,
    pkt_json: Option<&Value>,
    obj_id: &str,
    contract_digest: &str,
    target_id: &str,
    expected_pkt_sha: &str,
) -> bool {
    fn read_str<'a>(val: &'a Value, ptr: &str) -> Option<&'a str> {
        val.pointer(ptr)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }
    let expected_obj = obj_id.trim();
    let expected_cdig = contract_digest.trim();
    let expected_target = target_id.trim();
    let expected_pkt = expected_pkt_sha.trim();
    let is_objective_target = !expected_obj.is_empty() && expected_target == expected_obj;
    let mut has_objective_target_match = false;
    if !expected_obj.is_empty() {
        for ptr in [
            "/review_subject/objective_id",
            "/context/objective_id",
            "/objective_id",
        ] {
            if let Some(o) = read_str(cand_asg, ptr) {
                if o != expected_obj {
                    return false;
                }
                if is_objective_target {
                    has_objective_target_match = true;
                }
            }
        }
        if let Some(pkt) = pkt_json {
            for ptr in [
                "/review_subject/objective_id",
                "/context/objective_id",
                "/objective_id",
            ] {
                if let Some(o) = read_str(pkt, ptr) {
                    if o != expected_obj {
                        return false;
                    }
                    if is_objective_target {
                        has_objective_target_match = true;
                    }
                }
            }
        }
    }
    if !expected_cdig.is_empty() {
        for ptr in [
            "/review_subject/contract_digest",
            "/context/contract_digest",
            "/contract_digest",
        ] {
            if read_str(cand_asg, ptr).is_some_and(|c| c != expected_cdig) {
                return false;
            }
        }
        if let Some(pkt) = pkt_json {
            for ptr in [
                "/review_subject/contract_digest",
                "/context/contract_digest",
                "/contract_digest",
            ] {
                if read_str(pkt, ptr).is_some_and(|c| c != expected_cdig) {
                    return false;
                }
            }
        }
    }
    // Non-checkpoint target must not bind a checkpoint_sha256.
    for ptr in [
        "/review_subject/checkpoint_sha256",
        "/context/checkpoint_sha256",
        "/checkpoint_sha256",
    ] {
        if read_str(cand_asg, ptr).is_some() {
            return false;
        }
    }
    if let Some(pkt) = pkt_json {
        for ptr in [
            "/checkpoint_sha256",
            "/review_subject/checkpoint_sha256",
            "/review_subject/subject_envelope/checkpoint_sha256",
            "/context/checkpoint_sha256",
        ] {
            if read_str(pkt, ptr).is_some() {
                return false;
            }
        }
    }
    let mut has_target_match = false;
    for ptr in [
        "/review_subject/target_id",
        "/context/target_id",
        "/target_id",
    ] {
        if let Some(tid) = read_str(cand_asg, ptr) {
            if tid != expected_target {
                return false;
            }
            has_target_match = true;
        }
    }
    if let Some(pkt) = pkt_json {
        for ptr in [
            "/review_subject/target_id",
            "/context/target_id",
            "/target_id",
        ] {
            if let Some(tid) = read_str(pkt, ptr) {
                if tid != expected_target {
                    return false;
                }
                has_target_match = true;
            }
        }
    }
    if let Some(did) = cand_asg
        .get("dossier_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if did == expected_target {
            has_target_match = true;
        } else if did.starts_with("route-") || did.starts_with("checkpoint-") {
            return false;
        }
    }
    let mut has_pkt_match = false;
    if !expected_pkt.is_empty() {
        for ptr in [
            "/review_subject/packet_sha256",
            "/review_subject/blind_packet_sha256",
            "/context/packet_sha256",
            "/context/blind_packet_sha256",
            "/packet_sha256",
        ] {
            if let Some(sha) = read_str(cand_asg, ptr) {
                if !crate::math_search::is_compatible_non_checkpoint_packet_digest(
                    sha,
                    expected_pkt,
                    expected_cdig,
                    false,
                ) {
                    return false;
                }
                if sha == expected_pkt {
                    has_pkt_match = true;
                }
            }
        }
        if let Some(pkt) = pkt_json {
            for ptr in [
                "/packet_sha256",
                "/blind_packet_sha256",
                "/review_subject/packet_sha256",
                "/review_subject/blind_packet_sha256",
                "/context/packet_sha256",
                "/context/blind_packet_sha256",
            ] {
                if let Some(sha) = read_str(pkt, ptr) {
                    if !crate::math_search::is_compatible_non_checkpoint_packet_digest(
                        sha,
                        expected_pkt,
                        expected_cdig,
                        false,
                    ) {
                        return false;
                    }
                    if sha == expected_pkt {
                        has_pkt_match = true;
                    }
                }
            }
        }
    }
    has_target_match || has_pkt_match || has_objective_target_match
}

struct CheckpointAdverseScanInput<'a> {
    snap: &'a StoreSnapshot,
    artifacts: &'a ArtifactStore,
    review_index: &'a crate::review::ReviewSnapshotIndex<'a>,
    obj_id: &'a str,
    contract_digest: &'a str,
    ckpt_id: &'a str,
    ckpt_sha: &'a str,
    err_prefix: &'a str,
}

struct ChronologyScanState<'a> {
    resolved_index: &'a mut Option<ResolvedPacketDerivedScope>,
    budget: &'a mut crate::math_search::WitnessWorkBudget,
    candidate_scans: &'a mut usize,
    adv_auth_calls: &'a mut usize,
    review_record_scans: &'a mut usize,
    scope_resolutions: &'a mut usize,
    scope_index_membership_checks: &'a mut usize,
}

/// Authenticates every completed matching adverse review (`"native_math"` or `"result"`, including
/// packet-derived targets and historical digest-bound reviews) for
/// `(obj_id, contract_digest, ckpt_id, ckpt_sha)` (Round 28 P0-1 & P1-1, Round 29 P0-1/P1-1/P1-2/P1-3):
/// fails closed on missing/corrupted evidence, malformed modern `subject_envelope`, scope metadata
/// disagreements, or non-JSON strict-v2 outputs via typed error classification (Round 32 P0-1 & P1-2).
fn collect_authenticated_checkpoint_adverse_invocations(
    input: &CheckpointAdverseScanInput<'_>,
    state: &mut ChronologyScanState<'_>,
) -> CoreResult<Vec<(String, String, Option<String>)>> {
    let candidates = collect_result_chronology_candidates_cached(
        &ResultChronologyQuery {
            snap: input.snap,
            artifacts: input.artifacts,
            review_index: input.review_index,
            obj_id: input.obj_id,
            contract_digest: input.contract_digest,
            target_id: input.ckpt_id,
            target_digest: input.ckpt_sha,
            err_prefix: input.err_prefix,
        },
        state,
    )?;
    if candidates.is_empty() {
        return Ok(Vec::new());
    }
    let mut authed_adverse_invs: Vec<(String, String, Option<String>)> = Vec::new();
    for cand_asg_id in candidates {
        state
            .budget
            .charge(1, "native_attempt_lifecycle_resource_limit")?;
        *state.candidate_scans += 1;
        let Some(cand_asg) = input.snap.get_record("review_assignment", &cand_asg_id) else {
            continue;
        };
        let Ok((asg_state, asg_scanned)) =
            crate::review::assess_assignment_state_indexed(input.review_index, &cand_asg_id)
        else {
            continue;
        };
        *state.review_record_scans += asg_scanned;
        if asg_state.get("ready").and_then(Value::as_bool) != Some(true) {
            continue;
        }
        // Step 1: Determine whether this completed assignment positively matches
        // `(obj_id, contract_digest, ckpt_id, ckpt_sha)` using its verified blind packet (or
        // positively identified historical digest/context bindings). Modern native assignments
        // missing or carrying malformed `packet` references fail closed (Round 30 P1-2).
        let cand_strict: bool;
        let ckpt_label = format!(" on checkpoint '{}'", input.ckpt_id);
        let pkt_json_opt = read_verified_assignment_blind_packet_for_chronology(
            cand_asg,
            &cand_asg_id,
            input.artifacts,
            input.err_prefix,
            &ckpt_label,
        )?;
        if let Some(pkt_json) = pkt_json_opt {
            let native_pkt_opt = pkt_json
                .pointer("/review_subject/native_packet")
                .or_else(|| pkt_json.get("native_packet"))
                .filter(|v| v.is_object());
            if let Some(np) = native_pkt_opt {
                if extract_packet_derived_target_id(np) != Some(input.ckpt_id) {
                    continue;
                }
                let pkt_obj = pkt_json
                    .pointer("/review_subject/objective_id")
                    .or_else(|| pkt_json.pointer("/review_subject/subject_envelope/objective_id"))
                    .or_else(|| np.get("objective_id"))
                    .or_else(|| cand_asg.pointer("/context/objective_id"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if pkt_obj.is_some_and(|o| o != input.obj_id) {
                    continue;
                }
                let pkt_cdig = pkt_json
                    .pointer("/review_subject/contract_digest")
                    .or_else(|| {
                        pkt_json.pointer("/review_subject/subject_envelope/contract_digest")
                    })
                    .or_else(|| np.get("contract_digest"))
                    .or_else(|| cand_asg.pointer("/context/contract_digest"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if pkt_cdig.is_some_and(|c| c != input.contract_digest) {
                    continue;
                }
                let actual_np_sha = compute_canonical_digest(np)?;
                if actual_np_sha != input.ckpt_sha {
                    continue;
                }
                cand_strict = true;
            } else {
                if !check_historical_assignment_matches_checkpoint(
                    cand_asg,
                    Some(&pkt_json),
                    input.obj_id,
                    input.contract_digest,
                    input.ckpt_id,
                    input.ckpt_sha,
                ) {
                    continue;
                }
                cand_strict = false;
            }
        } else {
            if !check_historical_assignment_matches_checkpoint(
                cand_asg,
                None,
                input.obj_id,
                input.contract_digest,
                input.ckpt_id,
                input.ckpt_sha,
            ) {
                continue;
            }
            cand_strict = false;
        }

        // Step 2: Verify output artifact integrity and syntax via the shared reader
        // (`read_verified_attempt_output_artifact`). Missing/corrupt artifacts, malformed JSON
        // syntax, or non-JSON strict-v2 outputs fail closed, while verified historical non-JSON
        // plaintext outputs on non-strict assignments remain compatible and intact JSON objects
        // with unsupported semantic values (such as `"decision": "abstain"`) do not establish
        // adverse standing (Round 28 P1-1, Round 29 P1-2).
        let attempt_id_label = asg_state
            .get("attempt_id")
            .and_then(Value::as_str)
            .unwrap_or(&cand_asg_id);
        let verified_art = crate::math_search::read_verified_attempt_output_artifact(
            input.artifacts,
            &asg_state,
            attempt_id_label,
        )
        .map_err(|e| {
            CoreError::Validation(format!(
                "{}: completed review_assignment '{cand_asg_id}' on checkpoint '{}' output verification failed: {e}",
                input.err_prefix, input.ckpt_id
            ))
        })?;
        let parsed_obj = match verified_art {
            crate::math_search::VerifiedAttemptOutputArtifact::NonJson { .. } => {
                if cand_strict {
                    return Err(CoreError::Validation(format!(
                        "{}: completed strict review_assignment '{cand_asg_id}' on checkpoint '{}' output artifact is not structured JSON",
                        input.err_prefix, input.ckpt_id
                    )));
                }
                continue;
            }
            crate::math_search::VerifiedAttemptOutputArtifact::JsonObject { value, .. } => value,
        };
        let Some(dec_raw) = parsed_obj
            .get("decision")
            .and_then(Value::as_str)
            .map(str::trim)
        else {
            continue;
        };
        let Some(dec_enum) = crate::math_search::MathReviewDecision::parse_strict(dec_raw) else {
            continue;
        };
        let has_blocking = parsed_obj
            .get("blocking_objections")
            .and_then(Value::as_array)
            .is_some_and(|v| !v.is_empty());
        if !dec_enum.is_adverse(has_blocking) {
            continue;
        }
        let Some(cand_reviewer) = cand_asg
            .get("reviewer_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let att_id = format!("review-assignment:{cand_asg_id}");
        let lookup = crate::math_search::AttestationLookup {
            attestation_id: &att_id,
            reviewer_id: cand_reviewer,
            role: "result",
            target_id: input.ckpt_id,
            objective_id: input.obj_id,
            checkpoint_sha256: input.ckpt_sha,
            packet_sha256: input.ckpt_sha,
            contract_digest: input.contract_digest,
            require_strict_envelope: cand_strict,
        };
        state
            .budget
            .charge(1, "native_attempt_lifecycle_resource_limit")?;
        *state.adv_auth_calls += 1;
        let (verified_adv, scanned) =
            match crate::math_search::resolve_review_attestation_in_snapshot_typed(
                input.snap,
                input.artifacts,
                &lookup,
                Some(input.review_index),
                false,
            ) {
                Ok(res) => res,
                Err(crate::math_search::AttestationResolutionError {
                    kind: crate::math_search::AttestationResolutionFailureKind::EvidenceIntegrity,
                    error,
                }) => {
                    return Err(CoreError::Validation(format!(
                        "{}: completed adverse review_assignment '{cand_asg_id}' on checkpoint '{}' failed evidence integrity check: {error}",
                        input.err_prefix, input.ckpt_id
                    )));
                }
                Err(crate::math_search::AttestationResolutionError {
                    kind: crate::math_search::AttestationResolutionFailureKind::SubjectNotApplicable,
                    ..
                }) => {
                    continue;
                }
            };
        *state.review_record_scans += scanned;
        if scanned > 0 {
            state
                .budget
                .charge(scanned, "native_attempt_lifecycle_resource_limit")?;
        }
        // Step 3: Authenticate subject/actor bindings on the verified referee output WITHOUT
        // running approval admissibility so `"approve"` carrying nonempty `blocking_objections`
        // is admitted as an authenticated adverse review while mismatched target, packet digest,
        // objective, contract, or reviewer outputs are rejected (Round 28 P1-1, Round 29 P1-1).
        if crate::math_search::verify_attestation_output_subject_binding(
            &verified_adv,
            &lookup,
            &format!(
                "checkpoint '{}' adverse review '{cand_asg_id}'",
                input.ckpt_id
            ),
        )
        .is_err()
        {
            continue;
        }
        let verified_has_blocking = verified_adv
            .output_blocking_objections
            .as_ref()
            .is_some_and(|v| !v.is_empty());
        let verified_dec_ok = verified_adv
            .output_decision
            .as_deref()
            .and_then(crate::math_search::MathReviewDecision::parse_strict)
            .is_some_and(|d| d.is_adverse(verified_has_blocking));
        if !verified_dec_ok {
            continue;
        }
        authed_adverse_invs.push((
            cand_asg_id,
            verified_adv.invocation_id,
            verified_adv.invocation_record_kind,
        ));
    }
    Ok(authed_adverse_invs)
}

fn ensure_memo_review_index_charged(
    memo: &mut PinnedChronologyMemo,
    review_index: &crate::review::ReviewSnapshotIndex<'_>,
) -> CoreResult<()> {
    if !memo.review_index_charged {
        memo.review_index_charged = true;
        if review_index.indexed_record_count > 0 {
            memo.index_budget.charge(
                review_index.indexed_record_count,
                "native_attempt_lifecycle_resource_limit",
            )?;
        }
    }
    Ok(())
}

fn ensure_memo_attempt_event_rev_map<'a>(
    snap: &StoreSnapshot,
    memo: &'a mut PinnedChronologyMemo,
) -> CoreResult<&'a BTreeMap<(String, String), u64>> {
    if memo.attempt_event_rev_by_id.is_none() {
        let mut stats = LifecycleValidationStats::default();
        let ev_idx = index_lifecycle_store_events(snap, &mut memo.index_budget, &mut stats)?;
        if memo.projected_event_units > 0 {
            memo.index_budget.charge(
                memo.projected_event_units,
                "native_attempt_lifecycle_resource_limit",
            )?;
            stats.lifecycle_event_scans += memo.projected_event_units;
        }
        let owned_map: BTreeMap<(String, String), u64> = ev_idx
            .attempt_event_rev_by_id
            .into_iter()
            .map(|((k, id), rev)| ((k.to_string(), id.to_string()), rev))
            .collect();
        memo.attempt_event_rev_by_id = Some(owned_map);
        memo.event_index_builds += 1;
        memo.event_scans += stats.lifecycle_event_scans;
    }
    memo.attempt_event_rev_by_id
        .as_ref()
        .ok_or_else(|| CoreError::Validation("missing event revision index".into()))
}

pub(crate) fn resolve_review_invocation_ordering_revision_cached(
    snap: &StoreSnapshot,
    invocation_id: &str,
    context_label: &str,
    memo: &mut PinnedChronologyMemo,
) -> CoreResult<u64> {
    let rev_map = ensure_memo_attempt_event_rev_map(snap, memo)?;
    resolve_review_attempt_ordering_revision_from_ref(
        snap,
        EventRevMapRef::Owned(rev_map),
        invocation_id,
        context_label,
    )
}

fn resolve_latest_checkpoint_adverse_review_cached(
    input: &CheckpointAdverseScanInput<'_>,
    memo: &mut PinnedChronologyMemo,
) -> CoreResult<Option<(String, u64)>> {
    let ckpt_key = (
        input.obj_id.to_string(),
        input.contract_digest.to_string(),
        input.ckpt_id.to_string(),
        input.ckpt_sha.to_string(),
    );
    if let Some(cached) = memo.latest_adverse_by_ckpt.get(&ckpt_key) {
        return Ok(cached.clone());
    }
    ensure_memo_review_index_charged(memo, input.review_index)?;
    let authed_adverse_invs = {
        let mut scan_state = ChronologyScanState {
            resolved_index: &mut memo.resolved_packet_index,
            budget: &mut memo.budget,
            candidate_scans: &mut memo.candidate_scans,
            adv_auth_calls: &mut memo.adv_auth_calls,
            review_record_scans: &mut memo.review_record_scans,
            scope_resolutions: &mut memo.scope_resolutions,
            scope_index_membership_checks: &mut memo.scope_index_membership_checks,
        };
        collect_authenticated_checkpoint_adverse_invocations(input, &mut scan_state)?
    };
    let resolved = if authed_adverse_invs.is_empty() {
        None
    } else {
        let rev_map = ensure_memo_attempt_event_rev_map(input.snap, memo)?;
        let mut latest: Option<(String, u64)> = None;
        for (adv_asg_id, adv_inv_id, adv_rec_kind) in authed_adverse_invs {
            let adv_order_rev = resolve_review_record_ordering_revision_from_ref(
                input.snap,
                EventRevMapRef::Owned(rev_map),
                adv_rec_kind.as_deref(),
                &adv_inv_id,
                &format!(
                    "checkpoint '{}' adverse review '{adv_asg_id}'",
                    input.ckpt_id
                ),
            )?;
            if latest.as_ref().is_none_or(|(_, r)| adv_order_rev > *r) {
                latest = Some((adv_asg_id, adv_order_rev));
            }
        }
        latest
    };
    memo.latest_adverse_by_ckpt
        .insert(ckpt_key, resolved.clone());
    Ok(resolved)
}

/// Resolves and caches the latest authenticated store adverse review `(assignment_id, order_rev)`
/// for `(obj_id, contract_digest, ckpt_id, ckpt_sha)` using `PinnedChronologyMemo`, sharing ONE
/// lazily built event-revision index, ONE per-scope packet-derived target index, and ONE shared
/// budget across the entire snapshot operation (Round 28 P0-1/P1-1/P2-1, Round 29 P1-3/P2-1).
pub(crate) fn verify_checkpoint_approval_postdates_store_adverse_reviews_cached(
    req: &CheckpointChronologyCheckRequest<'_>,
    memo: &mut PinnedChronologyMemo,
) -> CoreResult<()> {
    let latest_adv = resolve_latest_checkpoint_adverse_review_cached(
        &CheckpointAdverseScanInput {
            snap: req.snap,
            artifacts: req.artifacts,
            review_index: req.review_index,
            obj_id: req.obj_id,
            contract_digest: req.contract_digest,
            ckpt_id: req.ckpt_id,
            ckpt_sha: req.ckpt_sha,
            err_prefix: req.err_prefix,
        },
        memo,
    )?;
    let Some((adv_asg_id, adv_order_rev)) = latest_adv else {
        return Ok(());
    };
    let rev_map = ensure_memo_attempt_event_rev_map(req.snap, memo)?;
    let orig_order_rev = resolve_review_attempt_ordering_revision_from_ref(
        req.snap,
        EventRevMapRef::Owned(rev_map),
        req.approving_inv_id,
        req.context_label,
    )?;
    if orig_order_rev <= adv_order_rev {
        return Err(CoreError::Validation(format!(
            "{}: {} approval (rev={orig_order_rev}) on checkpoint '{}' predates authenticated adverse review '{adv_asg_id}' (rev={adv_order_rev})",
            req.err_prefix, req.context_label, req.ckpt_id
        )));
    }
    Ok(())
}

pub(crate) struct TargetResultChronologyCheckRequest<'a> {
    pub(crate) snap: &'a StoreSnapshot,
    pub(crate) artifacts: &'a ArtifactStore,
    pub(crate) review_index: &'a crate::review::ReviewSnapshotIndex<'a>,
    pub(crate) obj_id: &'a str,
    pub(crate) contract_digest: &'a str,
    pub(crate) target_id: &'a str,
    pub(crate) packet_sha256: &'a str,
    pub(crate) approving_assignment_id: &'a str,
    pub(crate) approving_inv_id: &'a str,
    pub(crate) context_label: &'a str,
    pub(crate) err_prefix: &'a str,
}

/// Enforces store-backed reverse chronological precedence for route and objective-closure result
/// approvals so an earlier approval cannot re-establish a rejected route or select a superseded
/// objective-closure approval (Round 32 P1-1). Reuses `PinnedChronologyMemo`'s once-per-snapshot
/// verified blind-packet index, lazy event-revision index, and typed integrity error handling.
pub(crate) fn verify_target_result_approval_postdates_store_adverse_reviews_cached(
    req: &TargetResultChronologyCheckRequest<'_>,
    memo: &mut PinnedChronologyMemo,
) -> CoreResult<()> {
    let target_key = (
        req.obj_id.to_string(),
        req.contract_digest.to_string(),
        req.target_id.to_string(),
        req.packet_sha256.to_string(),
    );
    let latest_adv = if let Some(cached) = memo.latest_adverse_by_ckpt.get(&target_key) {
        cached.clone()
    } else {
        ensure_memo_review_index_charged(memo, req.review_index)?;
        let authed_adverse_invs = {
            let mut scan_state = ChronologyScanState {
                resolved_index: &mut memo.resolved_packet_index,
                budget: &mut memo.budget,
                candidate_scans: &mut memo.candidate_scans,
                adv_auth_calls: &mut memo.adv_auth_calls,
                review_record_scans: &mut memo.review_record_scans,
                scope_resolutions: &mut memo.scope_resolutions,
                scope_index_membership_checks: &mut memo.scope_index_membership_checks,
            };
            let candidates = collect_result_chronology_candidates_cached(
                &ResultChronologyQuery {
                    snap: req.snap,
                    artifacts: req.artifacts,
                    review_index: req.review_index,
                    obj_id: req.obj_id,
                    contract_digest: req.contract_digest,
                    target_id: req.target_id,
                    target_digest: req.packet_sha256,
                    err_prefix: req.err_prefix,
                },
                &mut scan_state,
            )?;
            let mut found: Vec<(String, String, Option<String>)> = Vec::new();
            let target_label = format!(" on target '{}'", req.target_id);
            for cand_asg_id in candidates {
                scan_state
                    .budget
                    .charge(1, "native_attempt_lifecycle_resource_limit")?;
                *scan_state.candidate_scans += 1;
                let Some(cand_asg) = req.snap.get_record("review_assignment", &cand_asg_id) else {
                    continue;
                };
                let Ok((asg_state, asg_scanned)) =
                    crate::review::assess_assignment_state_indexed(req.review_index, &cand_asg_id)
                else {
                    continue;
                };
                *scan_state.review_record_scans += asg_scanned;
                if asg_state.get("ready").and_then(Value::as_bool) != Some(true) {
                    continue;
                }
                let pkt_json_opt = read_verified_assignment_blind_packet_for_chronology(
                    cand_asg,
                    &cand_asg_id,
                    req.artifacts,
                    req.err_prefix,
                    &target_label,
                )?;
                let cand_strict = if let Some(ref pkt_json) = pkt_json_opt {
                    let native_pkt_opt = pkt_json
                        .pointer("/review_subject/native_packet")
                        .or_else(|| pkt_json.get("native_packet"))
                        .filter(|v| v.is_object());
                    if let Some(np) = native_pkt_opt {
                        if extract_packet_derived_target_id(np) != Some(req.target_id) {
                            continue;
                        }
                        let pkt_obj = pkt_json
                            .pointer("/review_subject/subject_envelope/objective_id")
                            .or_else(|| pkt_json.pointer("/review_subject/objective_id"))
                            .or_else(|| np.get("objective_id"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty());
                        if !req.obj_id.is_empty() && pkt_obj.is_some_and(|o| o != req.obj_id) {
                            continue;
                        }
                        let pkt_cdig = pkt_json
                            .pointer("/review_subject/subject_envelope/contract_digest")
                            .or_else(|| pkt_json.pointer("/review_subject/contract_digest"))
                            .or_else(|| np.get("contract_digest"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty());
                        if !req.contract_digest.is_empty()
                            && pkt_cdig.is_some_and(|c| c != req.contract_digest)
                        {
                            continue;
                        }
                        let actual_np_sha = compute_canonical_digest(np)?;
                        if !req.packet_sha256.is_empty() && actual_np_sha != req.packet_sha256 {
                            continue;
                        }
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };
                if !cand_strict
                    && !check_historical_assignment_matches_non_checkpoint_target(
                        cand_asg,
                        pkt_json_opt.as_ref(),
                        req.obj_id,
                        req.contract_digest,
                        req.target_id,
                        req.packet_sha256,
                    )
                {
                    continue;
                }
                let attempt_id_label = asg_state
                    .get("attempt_id")
                    .and_then(Value::as_str)
                    .unwrap_or(&cand_asg_id);
                let verified_art = crate::math_search::read_verified_attempt_output_artifact(
                    req.artifacts,
                    &asg_state,
                    attempt_id_label,
                )
                .map_err(|e| {
                    CoreError::Validation(format!(
                        "{}: completed review_assignment '{cand_asg_id}'{target_label} output verification failed: {e}",
                        req.err_prefix
                    ))
                })?;
                let parsed_obj = match verified_art {
                    crate::math_search::VerifiedAttemptOutputArtifact::NonJson { .. } => {
                        if cand_strict {
                            return Err(CoreError::Validation(format!(
                                "{}: completed strict review_assignment '{cand_asg_id}'{target_label} output artifact is not structured JSON",
                                req.err_prefix
                            )));
                        }
                        continue;
                    }
                    crate::math_search::VerifiedAttemptOutputArtifact::JsonObject {
                        value, ..
                    } => value,
                };
                let Some(dec_raw) = parsed_obj
                    .get("decision")
                    .and_then(Value::as_str)
                    .map(str::trim)
                else {
                    continue;
                };
                let Some(dec_enum) = crate::math_search::MathReviewDecision::parse_strict(dec_raw)
                else {
                    continue;
                };
                let has_blocking = parsed_obj
                    .get("blocking_objections")
                    .and_then(Value::as_array)
                    .is_some_and(|v| !v.is_empty());
                if !dec_enum.is_adverse(has_blocking) {
                    continue;
                }
                let Some(cand_reviewer) = cand_asg
                    .get("reviewer_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let att_id = format!("review-assignment:{cand_asg_id}");
                let lookup = crate::math_search::AttestationLookup {
                    attestation_id: &att_id,
                    reviewer_id: cand_reviewer,
                    role: "result",
                    target_id: req.target_id,
                    objective_id: req.obj_id,
                    checkpoint_sha256: "",
                    packet_sha256: req.packet_sha256,
                    contract_digest: req.contract_digest,
                    require_strict_envelope: cand_strict,
                };
                scan_state
                    .budget
                    .charge(1, "native_attempt_lifecycle_resource_limit")?;
                *scan_state.adv_auth_calls += 1;
                let (verified_adv, scanned) =
                    match crate::math_search::resolve_review_attestation_in_snapshot_typed(
                        req.snap,
                        req.artifacts,
                        &lookup,
                        Some(req.review_index),
                        false,
                    ) {
                        Ok(res) => res,
                        Err(crate::math_search::AttestationResolutionError {
                            kind:
                                crate::math_search::AttestationResolutionFailureKind::EvidenceIntegrity,
                            error,
                        }) => {
                            return Err(CoreError::Validation(format!(
                                "{}: completed adverse review_assignment '{cand_asg_id}'{target_label} failed evidence integrity check: {error}",
                                req.err_prefix
                            )));
                        }
                        Err(crate::math_search::AttestationResolutionError {
                            kind:
                                crate::math_search::AttestationResolutionFailureKind::SubjectNotApplicable,
                            ..
                        }) => {
                            continue;
                        }
                    };
                *scan_state.review_record_scans += scanned;
                if scanned > 0 {
                    scan_state
                        .budget
                        .charge(scanned, "native_attempt_lifecycle_resource_limit")?;
                }
                if crate::math_search::verify_attestation_output_subject_binding(
                    &verified_adv,
                    &lookup,
                    &format!("target '{}' adverse review '{cand_asg_id}'", req.target_id),
                )
                .is_err()
                {
                    continue;
                }
                let verified_has_blocking = verified_adv
                    .output_blocking_objections
                    .as_ref()
                    .is_some_and(|v| !v.is_empty());
                let verified_dec_ok = verified_adv
                    .output_decision
                    .as_deref()
                    .and_then(crate::math_search::MathReviewDecision::parse_strict)
                    .is_some_and(|d| d.is_adverse(verified_has_blocking));
                if !verified_dec_ok {
                    continue;
                }
                found.push((
                    cand_asg_id,
                    verified_adv.invocation_id,
                    verified_adv.invocation_record_kind,
                ));
            }
            found
        };
        let resolved = if authed_adverse_invs.is_empty() {
            None
        } else {
            let rev_map = ensure_memo_attempt_event_rev_map(req.snap, memo)?;
            let mut latest: Option<(String, u64)> = None;
            for (adv_asg_id, adv_inv_id, adv_rec_kind) in authed_adverse_invs {
                let adv_order_rev = resolve_review_record_ordering_revision_from_ref(
                    req.snap,
                    EventRevMapRef::Owned(rev_map),
                    adv_rec_kind.as_deref(),
                    &adv_inv_id,
                    &format!("target '{}' adverse review '{adv_asg_id}'", req.target_id),
                )?;
                if latest.as_ref().is_none_or(|(_, r)| adv_order_rev > *r) {
                    latest = Some((adv_asg_id, adv_order_rev));
                }
            }
            latest
        };
        memo.latest_adverse_by_ckpt
            .insert(target_key, resolved.clone());
        resolved
    };
    let Some((adv_asg_id, adv_order_rev)) = latest_adv else {
        return Ok(());
    };
    if adv_asg_id == req.approving_assignment_id {
        return Ok(());
    }
    let rev_map = ensure_memo_attempt_event_rev_map(req.snap, memo)?;
    let orig_order_rev = resolve_review_attempt_ordering_revision_from_ref(
        req.snap,
        EventRevMapRef::Owned(rev_map),
        req.approving_inv_id,
        req.context_label,
    )?;
    if orig_order_rev <= adv_order_rev {
        return Err(CoreError::Validation(format!(
            "{}: {} approval (assignment '{}', rev={orig_order_rev}) on target '{}' predates authenticated adverse review '{adv_asg_id}' (rev={adv_order_rev})",
            req.err_prefix, req.context_label, req.approving_assignment_id, req.target_id
        )));
    }
    Ok(())
}

pub(crate) struct ClosureLifecycleCheckRequest<'a> {
    pub(crate) dest_snap: &'a StoreSnapshot,
    pub(crate) artifacts: &'a ArtifactStore,
    pub(crate) shared_review_index: Option<&'a crate::review::ReviewSnapshotIndex<'a>>,
    pub(crate) att_root: &'a str,
    pub(crate) obj_id: &'a str,
    pub(crate) contract_digest: &'a str,
    pub(crate) scoped_acceptance_ids: &'a BTreeSet<String>,
    pub(crate) acc_ckpt_by_id: &'a BTreeMap<String, String>,
    pub(crate) acc_ckpt_sha_by_id: &'a BTreeMap<String, String>,
    pub(crate) verified_acc_inv_by_id: &'a BTreeMap<String, String>,
    pub(crate) scoped_route_ids: &'a BTreeSet<String>,
    pub(crate) acc_route_by_id: &'a BTreeMap<String, String>,
    pub(crate) route_approval_inv_by_id: &'a BTreeMap<String, String>,
}

struct DestAdverseAuthContext<'a> {
    snap: &'a StoreSnapshot,
    art_store: &'a ArtifactStore,
    review_index: &'a crate::review::ReviewSnapshotIndex<'a>,
    attempt_event_rev_by_id: EventRevMapRef<'a>,
    obj_id: &'a str,
    expected_contract_digest: &'a str,
}

/// Validates a closure's exact contributing acceptance IDs and their checkpoints against BOTH
/// destination `native_acceptance_lifecycle` records AND store-level checkpoint adverse reviews
/// (Round 26 P1-2, Round 27 P0-1 & P1-1, Round 28 P0-1/P1-1/P2-1, Round 29 P2-1), reusing the
/// caller's pinned `ReviewSnapshotIndex` and `PinnedChronologyMemo` when supplied so the full
/// closure delivery operation builds ONE review index, ONE per-scope packet index, ONE lazy
/// event-revision index, and authenticates each checkpoint's store adverse reviews at most ONCE.
pub(crate) fn validate_closure_acceptances_against_destination_lifecycles(
    req: &ClosureLifecycleCheckRequest<'_>,
    shared_memo: Option<&mut PinnedChronologyMemo>,
) -> CoreResult<()> {
    let mut matching_adverse_lcs: Vec<&Value> = Vec::new();
    let scoped_ckpts: BTreeSet<&str> = req.acc_ckpt_by_id.values().map(String::as_str).collect();
    if let Some(existing_lcs) = req.dest_snap.records.get("native_acceptance_lifecycle") {
        for stored in existing_lcs.values() {
            let ex_lc = &stored.value;
            if ex_lc.get("attack_root").and_then(Value::as_str) != Some(req.att_root)
                || ex_lc.get("objective_id").and_then(Value::as_str) != Some(req.obj_id)
            {
                continue;
            }
            let ex_status = ex_lc
                .get("status")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if !matches!(ex_status, "superseded" | "invalidated") {
                continue;
            }
            let ex_acc_id = ex_lc
                .get("acceptance_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if req.scoped_acceptance_ids.contains(ex_acc_id) {
                return Err(CoreError::Validation(format!(
                    "native_closure_superseded_acceptance: closure depends on acceptance '{ex_acc_id}' which has terminal lifecycle status '{ex_status}' in destination store"
                )));
            }
            match ex_lc.get("reason").and_then(Value::as_str).map(str::trim) {
                Some("adverse_review_supersession") => {
                    if let Some(adv_ckpt_id) = ex_lc
                        .pointer("/adverse_review/checkpoint_id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        && scoped_ckpts.contains(adv_ckpt_id)
                    {
                        matching_adverse_lcs.push(ex_lc);
                    }
                }
                Some("route_adverse_review_supersession") => {
                    if let Some(adv_route_id) = ex_lc
                        .pointer("/adverse_review/route_id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        && req.scoped_route_ids.contains(adv_route_id)
                    {
                        matching_adverse_lcs.push(ex_lc);
                    }
                }
                _ => {}
            }
        }
    }
    let owned_review_index: Option<crate::review::ReviewSnapshotIndex<'_>> =
        if req.shared_review_index.is_none() {
            Some(crate::review::ReviewSnapshotIndex::build_from_snapshot(
                req.dest_snap,
            ))
        } else {
            None
        };
    let review_index = req
        .shared_review_index
        .or(owned_review_index.as_ref())
        .ok_or_else(|| CoreError::Validation("missing review snapshot index".into()))?;
    let mut owned_memo = if shared_memo.is_none() {
        Some(PinnedChronologyMemo::new())
    } else {
        None
    };
    let memo = match shared_memo {
        Some(m) => m,
        None => owned_memo
            .as_mut()
            .ok_or_else(|| CoreError::Validation("missing chronology memo".into()))?,
    };
    let mut authed_adv_ckpt_revs: BTreeMap<String, u64> = BTreeMap::new();
    let mut authed_adv_route_revs: BTreeMap<String, u64> = BTreeMap::new();
    if !matching_adverse_lcs.is_empty() {
        ensure_memo_review_index_charged(memo, review_index)?;
        let rev_map = ensure_memo_attempt_event_rev_map(req.dest_snap, memo)?;
        let auth_ctx = DestAdverseAuthContext {
            snap: req.dest_snap,
            art_store: req.artifacts,
            review_index,
            attempt_event_rev_by_id: EventRevMapRef::Owned(rev_map),
            obj_id: req.obj_id,
            expected_contract_digest: req.contract_digest,
        };
        let mut seen_adv_pairs: BTreeSet<(String, String)> = BTreeSet::new();
        for ex_lc in matching_adverse_lcs {
            if let Some((adv_target, adv_order_rev)) =
                authenticate_destination_adverse_lifecycle_record(
                    &auth_ctx,
                    ex_lc,
                    &mut seen_adv_pairs,
                )?
            {
                match adv_target {
                    DestAdverseLifecycleTarget::Checkpoint(adv_ckpt_id) => {
                        let entry = authed_adv_ckpt_revs.entry(adv_ckpt_id).or_insert(0);
                        if adv_order_rev > *entry {
                            *entry = adv_order_rev;
                        }
                    }
                    DestAdverseLifecycleTarget::Route(adv_route_id) => {
                        let entry = authed_adv_route_revs.entry(adv_route_id).or_insert(0);
                        if adv_order_rev > *entry {
                            *entry = adv_order_rev;
                        }
                    }
                }
            }
        }
    }
    for acc_id in req.scoped_acceptance_ids {
        let Some(ckpt_id) = req.acc_ckpt_by_id.get(acc_id) else {
            continue;
        };
        if let Some(ckpt_sha) = req.acc_ckpt_sha_by_id.get(acc_id) {
            let store_adv = resolve_latest_checkpoint_adverse_review_cached(
                &CheckpointAdverseScanInput {
                    snap: req.dest_snap,
                    artifacts: req.artifacts,
                    review_index,
                    obj_id: req.obj_id,
                    contract_digest: req.contract_digest,
                    ckpt_id,
                    ckpt_sha,
                    err_prefix: "native_closure_superseded_acceptance",
                },
                memo,
            )?;
            if let Some((adv_asg_id, store_adv_rev)) = store_adv {
                let Some(orig_inv_id) = req.verified_acc_inv_by_id.get(acc_id) else {
                    return Err(CoreError::Validation(format!(
                        "native_closure_superseded_acceptance: closure acceptance '{acc_id}' on adversely reviewed checkpoint '{ckpt_id}' lacks verified invocation ordering"
                    )));
                };
                let rev_map = ensure_memo_attempt_event_rev_map(req.dest_snap, memo)?;
                let orig_order_rev = resolve_review_attempt_ordering_revision_from_ref(
                    req.dest_snap,
                    EventRevMapRef::Owned(rev_map),
                    orig_inv_id,
                    &format!("closure acceptance '{acc_id}'"),
                )?;
                if orig_order_rev <= store_adv_rev {
                    return Err(CoreError::Validation(format!(
                        "native_closure_superseded_acceptance: closure acceptance '{acc_id}' (rev={orig_order_rev}) on checkpoint '{ckpt_id}' predates authenticated adverse review '{adv_asg_id}' (rev={store_adv_rev})"
                    )));
                }
            }
        }
        if let Some(&adv_order_rev) = authed_adv_ckpt_revs.get(ckpt_id) {
            let Some(orig_inv_id) = req.verified_acc_inv_by_id.get(acc_id) else {
                return Err(CoreError::Validation(format!(
                    "native_closure_superseded_acceptance: closure acceptance '{acc_id}' on adversely reviewed checkpoint '{ckpt_id}' lacks verified invocation ordering"
                )));
            };
            let rev_map = ensure_memo_attempt_event_rev_map(req.dest_snap, memo)?;
            let orig_order_rev = resolve_review_attempt_ordering_revision_from_ref(
                req.dest_snap,
                EventRevMapRef::Owned(rev_map),
                orig_inv_id,
                &format!("closure acceptance '{acc_id}'"),
            )?;
            if orig_order_rev <= adv_order_rev {
                return Err(CoreError::Validation(format!(
                    "native_closure_superseded_acceptance: closure acceptance '{acc_id}' (rev={orig_order_rev}) on checkpoint '{ckpt_id}' predates destination adverse review (rev={adv_order_rev})"
                )));
            }
        }
        if let Some(route_id) = req.acc_route_by_id.get(acc_id)
            && let Some(&adv_order_rev) = authed_adv_route_revs.get(route_id)
        {
            let Some(orig_inv_id) = req.verified_acc_inv_by_id.get(acc_id) else {
                return Err(CoreError::Validation(format!(
                    "native_closure_superseded_acceptance: closure reduction acceptance '{acc_id}' on adversely reviewed route '{route_id}' lacks verified invocation ordering"
                )));
            };
            let rev_map = ensure_memo_attempt_event_rev_map(req.dest_snap, memo)?;
            let orig_order_rev = resolve_review_attempt_ordering_revision_from_ref(
                req.dest_snap,
                EventRevMapRef::Owned(rev_map),
                orig_inv_id,
                &format!("closure acceptance '{acc_id}'"),
            )?;
            if orig_order_rev <= adv_order_rev {
                return Err(CoreError::Validation(format!(
                    "native_closure_superseded_acceptance: closure reduction acceptance '{acc_id}' (rev={orig_order_rev}) on route '{route_id}' predates destination route adverse review (rev={adv_order_rev})"
                )));
            }
        }
    }
    for route_id in req.scoped_route_ids {
        let Some(&adv_order_rev) = authed_adv_route_revs.get(route_id) else {
            continue;
        };
        let Some(orig_inv_id) = req.route_approval_inv_by_id.get(route_id) else {
            return Err(CoreError::Validation(format!(
                "native_closure_superseded_acceptance: closure route '{route_id}' on adversely reviewed route lacks verified approval invocation ordering"
            )));
        };
        let rev_map = ensure_memo_attempt_event_rev_map(req.dest_snap, memo)?;
        let orig_order_rev = resolve_review_attempt_ordering_revision_from_ref(
            req.dest_snap,
            EventRevMapRef::Owned(rev_map),
            orig_inv_id,
            &format!("closure route '{route_id}'"),
        )?;
        if orig_order_rev <= adv_order_rev {
            return Err(CoreError::Validation(format!(
                "native_closure_superseded_acceptance: closure route '{route_id}' approval (rev={orig_order_rev}) predates destination route adverse review (rev={adv_order_rev})"
            )));
        }
    }
    Ok(())
}

enum DestAdverseLifecycleTarget {
    Checkpoint(String),
    Route(String),
}

fn authenticate_destination_adverse_lifecycle_record(
    ctx: &DestAdverseAuthContext<'_>,
    ex_lc: &Value,
    seen_adv_pairs: &mut BTreeSet<(String, String)>,
) -> CoreResult<Option<(DestAdverseLifecycleTarget, u64)>> {
    let Some(adv) = ex_lc.get("adverse_review").and_then(Value::as_object) else {
        return Ok(None);
    };
    let reason = ex_lc
        .get("reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let is_route_adv = reason == "route_adverse_review_supersession";
    let req_str = |k: &str| -> CoreResult<&str> {
        adv.get(k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "native_attempt_lifecycle_invalid: destination adverse_review lifecycle record missing '{k}'"
                ))
            })
    };
    let adv_asg_id = req_str("assignment_id")?;
    let adv_inv_id = req_str("invocation_id")?;
    let adv_reviewer_id = req_str("reviewer_id")?;
    let (adv_target_id, adv_ckpt_sha, adv_pkt_sha, dedupe_target_key, target_out) = if is_route_adv
    {
        let adv_route_id = req_str("route_id")?;
        let adv_pkt_sha = req_str("packet_sha256")?;
        (
            adv_route_id,
            "",
            adv_pkt_sha,
            format!("route:{adv_route_id}"),
            DestAdverseLifecycleTarget::Route(adv_route_id.to_string()),
        )
    } else {
        let adv_ckpt_id = req_str("checkpoint_id")?;
        let adv_ckpt_sha = req_str("checkpoint_sha256")?;
        (
            adv_ckpt_id,
            adv_ckpt_sha,
            adv_ckpt_sha,
            adv_ckpt_id.to_string(),
            DestAdverseLifecycleTarget::Checkpoint(adv_ckpt_id.to_string()),
        )
    };
    let adv_contract_dig = req_str("contract_digest")?;
    if adv_contract_dig != ctx.expected_contract_digest {
        return Err(CoreError::Validation(format!(
            "native_attempt_lifecycle_conflict: destination adverse_review contract_digest '{adv_contract_dig}' disagrees with attempt contract digest '{}'",
            ctx.expected_contract_digest
        )));
    }
    if !seen_adv_pairs.insert((adv_asg_id.to_string(), dedupe_target_key)) {
        return Ok(None);
    }
    let require_strict_adv = adv
        .get("strict_envelope")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let att_id = format!("review-assignment:{adv_asg_id}");
    let lookup = crate::math_search::AttestationLookup {
        attestation_id: &att_id,
        reviewer_id: adv_reviewer_id,
        role: "result",
        target_id: adv_target_id,
        objective_id: ctx.obj_id,
        checkpoint_sha256: adv_ckpt_sha,
        packet_sha256: adv_pkt_sha,
        contract_digest: ctx.expected_contract_digest,
        require_strict_envelope: require_strict_adv,
    };
    let (verified_adv, _) = crate::math_search::resolve_review_attestation_in_snapshot_with_policy(
        ctx.snap,
        ctx.art_store,
        &lookup,
        Some(ctx.review_index),
        false,
    )
    .map_err(|e| {
        CoreError::Validation(format!(
            "native_attempt_acceptance_status_unauthenticated: destination adverse review '{adv_asg_id}' failed live authentication: {e}"
        ))
    })?;
    if verified_adv.invocation_id != adv_inv_id {
        return Err(CoreError::Validation(format!(
            "native_attempt_acceptance_status_unauthenticated: destination adverse review invocation_id '{}' disagrees with lifecycle record '{adv_inv_id}'",
            verified_adv.invocation_id
        )));
    }
    if let Some(exp_odig) = adv
        .get("output_digest")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && verified_adv.output_digest.as_deref() != Some(exp_odig)
    {
        return Err(CoreError::Validation(
            "native_attempt_acceptance_status_unauthenticated: destination adverse review output_digest disagrees with lifecycle record"
                .into(),
        ));
    }
    crate::math_search::verify_attestation_output_subject_binding(
        &verified_adv,
        &lookup,
        &format!("destination adverse review '{adv_asg_id}'"),
    )
    .map_err(|e| {
        CoreError::Validation(format!(
            "native_attempt_acceptance_status_unauthenticated: destination adverse review '{adv_asg_id}' output verification failed: {e}"
        ))
    })?;
    let Some(out_dec_raw) = verified_adv.output_decision.as_deref() else {
        return Err(CoreError::Validation(format!(
            "native_attempt_acceptance_status_unauthenticated: destination adverse review '{adv_asg_id}' missing structured decision"
        )));
    };
    let Some(out_dec) = crate::math_search::MathReviewDecision::parse_strict(out_dec_raw) else {
        return Err(CoreError::Validation(format!(
            "native_attempt_acceptance_status_unauthenticated: destination adverse review '{adv_asg_id}' carries unsupported decision '{out_dec_raw}'"
        )));
    };
    let has_blocking = verified_adv
        .output_blocking_objections
        .as_ref()
        .is_some_and(|v| !v.is_empty());
    if !out_dec.is_adverse(has_blocking) {
        return Err(CoreError::Validation(format!(
            "native_attempt_acceptance_status_unauthenticated: destination adverse review '{adv_asg_id}' is an unblocked approval"
        )));
    }
    let adv_order_rev = resolve_review_record_ordering_revision_from_ref(
        ctx.snap,
        ctx.attempt_event_rev_by_id,
        verified_adv.invocation_record_kind.as_deref(),
        &verified_adv.invocation_id,
        &format!("destination adverse review '{adv_asg_id}'"),
    )?;
    Ok(Some((target_out, adv_order_rev)))
}

pub(crate) fn verify_existing_route_link_matches(
    route_link_key: &str,
    existing: &Value,
    proposed: &Value,
) -> CoreResult<()> {
    let existing_dig = compute_canonical_digest(&project_route_link_semantic_fields(existing))?;
    let proposed_dig = compute_canonical_digest(&project_route_link_semantic_fields(proposed))?;
    if existing_dig != proposed_dig {
        return Err(CoreError::Validation(format!(
            "native_route_review_conflict: destination store already contains a conflicting native_route_review record at key '{route_link_key}'"
        )));
    }
    Ok(())
}

struct LifecycleStoreEventIndexes<'a> {
    attempt_event_rev_by_id: BTreeMap<(&'a str, &'a str), u64>,
    committed_controller_invs_by_key: BTreeMap<&'a str, Vec<&'a Value>>,
}

/// Indexes BOTH first committed `StoreEvent.revision` for `review_attempt` /
/// `review_output_correction` records AND committed `native_math.deliver_attempt`
/// `controller_invalidated` lifecycle records in ONE single O(|events| + |changes|) pass charged
/// against the dedicated snapshot-index budget (Round 25 P1-4, Round 26 P1-4).
fn index_lifecycle_store_events<'a>(
    snap: &'a StoreSnapshot,
    index_budget: &mut crate::math_search::WitnessWorkBudget,
    stats: &mut LifecycleValidationStats,
) -> CoreResult<LifecycleStoreEventIndexes<'a>> {
    let mut attempt_event_rev_by_id = BTreeMap::new();
    let mut committed_controller_invs_by_key: BTreeMap<&'a str, Vec<&'a Value>> = BTreeMap::new();
    for ev in &snap.events {
        index_budget.charge(1, "native_attempt_lifecycle_resource_limit")?;
        stats.lifecycle_event_scans += 1;
        let is_deliver_attempt = ev.operation == "native_math.deliver_attempt";
        for ch in &ev.changes {
            index_budget.charge(1, "native_attempt_lifecycle_resource_limit")?;
            stats.lifecycle_event_scans += 1;
            if ch.kind == "review_attempt" || ch.kind == "review_output_correction" {
                attempt_event_rev_by_id
                    .entry((ch.kind.as_str(), ch.key.as_str()))
                    .or_insert(ev.revision);
            } else if is_deliver_attempt
                && ch.kind == "native_acceptance_lifecycle"
                && ch
                    .value
                    .get("reason")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    == Some("controller_invalidated")
            {
                committed_controller_invs_by_key
                    .entry(ch.key.as_str())
                    .or_default()
                    .push(&ch.value);
            }
        }
    }
    Ok(LifecycleStoreEventIndexes {
        attempt_event_rev_by_id,
        committed_controller_invs_by_key,
    })
}

/// Resolves an authenticated monotonic ordering revision for a `review_attempt` or
/// `review_output_correction` record. On evented stores, verifies against the committed
/// `StoreEvent.revision` (and rejects any tampered `recorded_revision`). On eventless stores,
/// requires a positive `recorded_revision` stamped by immutable review recording, refusing
/// supersession whenever ordering cannot be established (Round 24 P0-1, Round 35 P1-3).
fn resolve_review_attempt_ordering_revision_from_ref(
    snap: &StoreSnapshot,
    attempt_event_rev_by_id: EventRevMapRef<'_>,
    inv_id: &str,
    label: &str,
) -> CoreResult<u64> {
    resolve_review_record_ordering_revision_from_ref(
        snap,
        attempt_event_rev_by_id,
        None,
        inv_id,
        label,
    )
}

fn resolve_review_record_ordering_revision_from_ref(
    snap: &StoreSnapshot,
    attempt_event_rev_by_id: EventRevMapRef<'_>,
    preferred_kind_opt: Option<&str>,
    inv_id: &str,
    label: &str,
) -> CoreResult<u64> {
    let (rec_kind, att_rec) = match preferred_kind_opt {
        Some("review_output_correction") => snap
            .get_record("review_output_correction", inv_id)
            .map(|r| ("review_output_correction", r))
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "native_attempt_acceptance_status_unauthenticated: {label} review_output_correction '{inv_id}' not found in store"
                ))
            })?,
        Some("review_attempt") => snap
            .get_record("review_attempt", inv_id)
            .map(|r| ("review_attempt", r))
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "native_attempt_acceptance_status_unauthenticated: {label} review_attempt '{inv_id}' not found in store"
                ))
            })?,
        _ => match (
            snap.get_record("review_attempt", inv_id),
            snap.get_record("review_output_correction", inv_id),
        ) {
            (Some(_), Some(_)) => {
                return Err(CoreError::Validation(format!(
                    "native_attempt_acceptance_status_unauthenticated: {label} invocation '{inv_id}' is ambiguous across both review_attempt and review_output_correction"
                )));
            }
            (Some(r), None) => ("review_attempt", r),
            (None, Some(r)) => ("review_output_correction", r),
            (None, None) => {
                return Err(CoreError::Validation(format!(
                    "native_attempt_acceptance_status_unauthenticated: {label} review_attempt '{inv_id}' not found in store"
                )));
            }
        },
    };
    let recorded_rev = match att_rec.get("recorded_revision") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_u64().filter(|&r| r > 0).ok_or_else(|| {
            CoreError::Validation(format!(
                "native_attempt_acceptance_status_unauthenticated: {label} {rec_kind} '{inv_id}' has invalid recorded_revision"
            ))
        })?),
    };
    if !snap.events.is_empty() {
        let Some(ev_rev) = attempt_event_rev_by_id.get_rev(rec_kind, inv_id) else {
            return Err(CoreError::Validation(format!(
                "native_attempt_acceptance_status_unauthenticated: {label} {rec_kind} '{inv_id}' lacks a committed store event establishing supersession ordering"
            )));
        };
        if let Some(rec_r) = recorded_rev
            && rec_r != ev_rev
        {
            return Err(CoreError::Validation(format!(
                "native_attempt_acceptance_status_unauthenticated: {label} {rec_kind} '{inv_id}' recorded_revision {rec_r} disagrees with committed event revision {ev_rev}"
            )));
        }
        return Ok(ev_rev);
    }
    recorded_rev.ok_or_else(|| {
        CoreError::Validation(format!(
            "native_attempt_acceptance_status_unauthenticated: eventless store lacks recorded_revision on {label} {rec_kind} '{inv_id}' needed to establish supersession ordering"
        ))
    })
}

fn verify_causal_acceptance_subject_binding_cached(
    ctx: &LifecycleTransitionContext<'_>,
    cache: &mut LifecycleValidationCache,
    cur_id: &str,
    cur_acc: &Value,
) -> CoreResult<VerifiedCausalAcceptance> {
    if let Some(existing) = cache.verified_orig.get(cur_id) {
        return Ok(existing.clone());
    }
    cache
        .budget
        .charge(1, "native_attempt_lifecycle_resource_limit")?;
    let cur_ckpt_id = cur_acc
        .get("checkpoint_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "native_attempt_acceptance_status_unauthenticated: acceptance '{cur_id}' missing checkpoint_id"
            ))
        })?;
    let cur_ckpt_sha = cur_acc
        .get("checkpoint_sha256")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "native_attempt_acceptance_status_unauthenticated: acceptance '{cur_id}' missing checkpoint_sha256"
            ))
        })?;
    let ckpt_entry = ctx
        .subject_index
        .ckpt_by_id
        .get(cur_ckpt_id)
        .copied()
        .ok_or_else(|| {
        CoreError::Validation(format!(
            "native_attempt_acceptance_status_unauthenticated: acceptance '{cur_id}' references unknown checkpoint '{cur_ckpt_id}' in native_attempt.checkpoints"
        ))
    })?;
    let entry_ckpt_sha = ckpt_entry
        .get("checkpoint_sha256")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "native_attempt_acceptance_status_unauthenticated: checkpoint '{cur_ckpt_id}' in native_attempt.checkpoints missing checkpoint_sha256"
            ))
        })?;
    if entry_ckpt_sha != cur_ckpt_sha {
        return Err(CoreError::Validation(format!(
            "native_attempt_acceptance_status_unauthenticated: acceptance '{cur_id}' checkpoint_sha256 '{cur_ckpt_sha}' disagrees with checkpoint '{cur_ckpt_id}' digest '{entry_ckpt_sha}'"
        )));
    }
    // Determine historical v1 vs strict v2 standing BEFORE requiring v2 `result_candidate` fields
    // so genuine `0.95.0` historical closures authenticate cleanly when compared chronologically
    // against adverse checkpoint reviews (Round 28 P1-2).
    let require_strict_orig =
        !is_positively_identified_historical_v1_acceptance(ctx.native, cur_acc);
    let acc_deps =
        extract_sorted_string_list(cur_acc.get("dependency_ids"), "acceptance.dependency_ids")?;
    let cand_deps = if require_strict_orig
        || ckpt_entry
            .get("result_candidate")
            .is_some_and(Value::is_object)
    {
        let cand = ckpt_entry
            .get("result_candidate")
            .filter(|v| v.is_object())
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "native_attempt_acceptance_status_unauthenticated: checkpoint '{cur_ckpt_id}' missing result_candidate for v2 acceptance '{cur_id}'"
                ))
            })?;
        let computed_cand_dig = compute_canonical_digest(cand)?;
        let acc_cand_dig = cur_acc
            .get("result_candidate_digest")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "native_attempt_acceptance_status_unauthenticated: acceptance '{cur_id}' missing result_candidate_digest"
                ))
            })?;
        if acc_cand_dig != computed_cand_dig {
            return Err(CoreError::Validation(format!(
                "native_attempt_acceptance_status_unauthenticated: acceptance '{cur_id}' result_candidate_digest '{acc_cand_dig}' disagrees with checkpoint '{cur_ckpt_id}' candidate digest '{computed_cand_dig}'"
            )));
        }
        if let Some(entry_cand_dig) = ckpt_entry
            .get("result_candidate_digest")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && entry_cand_dig != computed_cand_dig
        {
            return Err(CoreError::Validation(format!(
                "native_attempt_acceptance_status_unauthenticated: checkpoint '{cur_ckpt_id}' result_candidate_digest disagrees with computed candidate digest"
            )));
        }
        let cand_deps = extract_sorted_string_list(
            cand.get("dependency_ids"),
            "checkpoint.result_candidate.dependency_ids",
        )?;
        if acc_deps != cand_deps {
            return Err(CoreError::Validation(format!(
                "native_attempt_acceptance_status_unauthenticated: acceptance '{cur_id}' dependency_ids disagree with checkpoint '{cur_ckpt_id}' result_candidate"
            )));
        }
        cand_deps
    } else {
        acc_deps
    };

    // Authenticate the acceptance's original approving review assignment and mathematical subject
    // against the live verified referee blind packet (`orig_verified.authenticated_native_packet`)
    // and affirmative unblocked approval output before following any causal dependency edges
    // (Round 23 P0-2, Round 24 P0-1 & P1-4).
    let prior_link_opt = ctx.authenticated_links_by_id.get(cur_id).copied();
    let Some(art_store) = ctx.artifacts_opt else {
        return Err(CoreError::Validation(format!(
            "native_attempt_acceptance_status_unauthenticated: causal acceptance '{cur_id}' requires artifact store to authenticate original subject"
        )));
    };
    let link_asg_id = prior_link_opt
        .and_then(|l| l.pointer("/review/assignment_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let acc_asg_id = cur_acc
        .get("review_assignment_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let (Some(l_asg), Some(a_asg)) = (link_asg_id, acc_asg_id)
        && l_asg != a_asg
    {
        return Err(CoreError::Validation(format!(
            "native_attempt_acceptance_status_unauthenticated: acceptance '{cur_id}' review_assignment_id '{a_asg}' disagrees with prior delivery link '{l_asg}'"
        )));
    }
    let asg_id = link_asg_id.or(acc_asg_id).ok_or_else(|| {
        CoreError::Validation(format!(
            "native_attempt_acceptance_status_unauthenticated: acceptance '{cur_id}' missing review_assignment_id"
        ))
    })?;
    let asg_rec = ctx
        .snap
        .get_record("review_assignment", asg_id)
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "native_attempt_acceptance_status_unauthenticated: acceptance '{cur_id}' references missing review_assignment '{asg_id}'"
            ))
        })?;
    let orig_reviewer = prior_link_opt
        .and_then(|l| l.pointer("/review/reviewer_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            asg_rec
                .get("reviewer_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "native_attempt_acceptance_status_unauthenticated: review_assignment '{asg_id}' for '{cur_id}' missing reviewer_id"
            ))
        })?;
    let orig_att_id = format!("review-assignment:{asg_id}");
    let orig_lookup = crate::math_search::AttestationLookup {
        attestation_id: &orig_att_id,
        reviewer_id: orig_reviewer,
        role: "result",
        target_id: cur_ckpt_id,
        objective_id: ctx.obj_id,
        checkpoint_sha256: cur_ckpt_sha,
        packet_sha256: cur_ckpt_sha,
        contract_digest: ctx.native_contract_digest,
        require_strict_envelope: require_strict_orig,
    };
    cache.stats.orig_auth_calls += 1;
    let (orig_verified, orig_scanned) =
        crate::math_search::resolve_review_attestation_in_snapshot_with_policy(
            ctx.snap,
            art_store,
            &orig_lookup,
            Some(ctx.review_index),
            false,
        )
        .map_err(|e| {
            CoreError::Validation(format!(
                "native_attempt_acceptance_status_unauthenticated: original subject authentication failed for '{cur_id}': {e}"
            ))
        })?;
    cache.stats.review_record_scans += orig_scanned;
    if orig_scanned > 0 {
        cache
            .budget
            .charge(orig_scanned, "native_attempt_lifecycle_resource_limit")?;
    }
    if !require_strict_orig && orig_verified.authenticated_native_packet.is_some() {
        return Err(CoreError::Validation(format!(
            "native_review_policy_downgrade_refused: original review_assignment '{asg_id}' for '{cur_id}' carries a v2 native_packet and cannot downgrade to historical v1"
        )));
    }
    let auth_deps = if require_strict_orig || orig_verified.authenticated_native_packet.is_some() {
        let auth_pkt = orig_verified
            .authenticated_native_packet
            .as_ref()
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "native_attempt_acceptance_status_unauthenticated: strict original review_assignment '{asg_id}' for '{cur_id}' missing canonical native_packet"
                ))
            })?;
        let _ = validate_authenticated_checkpoint_subject_indexed(
            "native_attempt.lifecycle",
            ctx.native,
            cur_acc,
            auth_pkt,
            require_strict_orig,
            ctx.native_contract_digest,
            Some(ctx.subject_index),
        )
        .map_err(|e| {
            CoreError::Validation(format!(
                "native_attempt_acceptance_status_unauthenticated: original subject authentication failed for '{cur_id}': {e}"
            ))
        })?;
        extract_sorted_string_list(
            auth_pkt.pointer("/result_candidate/dependency_ids"),
            "authenticated_native_packet.result_candidate.dependency_ids",
        )?
    } else {
        cand_deps
    };
    let orig_approval_claim = json!({
        "decision": "approve",
        "blocking_objections": [],
    });
    crate::math_search::verify_review_against_attestation_output(
        &orig_approval_claim,
        &orig_verified,
        &orig_lookup,
        &format!("original acceptance '{cur_id}' review '{asg_id}'"),
    )
    .map_err(|e| {
        CoreError::Validation(format!(
            "native_attempt_acceptance_status_unauthenticated: original review approval verification failed for '{cur_id}': {e}"
        ))
    })?;
    let orig_has_blocking = orig_verified
        .output_blocking_objections
        .as_ref()
        .is_some_and(|v| !v.is_empty());
    let orig_dec = orig_verified
        .output_decision
        .as_deref()
        .and_then(crate::math_search::MathReviewDecision::parse_strict);
    if orig_dec.is_none_or(|d| d.is_adverse(orig_has_blocking)) {
        return Err(CoreError::Validation(format!(
            "native_attempt_acceptance_status_unauthenticated: original review '{asg_id}' for '{cur_id}' is not an affirmative unblocked approval"
        )));
    }
    let exp_inv_opt = cur_acc
        .get("attestation_invocation_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            prior_link_opt
                .and_then(|l| l.pointer("/review/invocation_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });
    if require_strict_orig && exp_inv_opt.is_none() {
        return Err(CoreError::Validation(format!(
            "native_attempt_acceptance_status_unauthenticated: strict v2 acceptance '{cur_id}' missing attestation_invocation_id"
        )));
    }
    if let Some(exp_inv) = exp_inv_opt
        && orig_verified.invocation_id != exp_inv
    {
        return Err(CoreError::Validation(format!(
            "native_attempt_acceptance_status_unauthenticated: original review invocation_id '{}' disagrees with '{exp_inv}' for '{cur_id}'",
            orig_verified.invocation_id
        )));
    }
    let exp_out_opt = cur_acc
        .get("attestation_output_digest")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            prior_link_opt
                .and_then(|l| l.pointer("/review/output_digest"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });
    if require_strict_orig && exp_out_opt.is_none() {
        return Err(CoreError::Validation(format!(
            "native_attempt_acceptance_status_unauthenticated: strict v2 acceptance '{cur_id}' missing attestation_output_digest"
        )));
    }
    if let Some(exp_out) = exp_out_opt
        && orig_verified.output_digest.as_deref() != Some(exp_out)
    {
        return Err(CoreError::Validation(format!(
            "native_attempt_acceptance_status_unauthenticated: original review output_digest disagrees for '{cur_id}'"
        )));
    }
    let orig_order_rev = resolve_review_record_ordering_revision_from_ref(
        ctx.snap,
        EventRevMapRef::Borrowed(ctx.attempt_event_rev_by_id),
        orig_verified.invocation_record_kind.as_deref(),
        &orig_verified.invocation_id,
        &format!("original acceptance '{cur_id}'"),
    )?;
    // Round 35 P0-1: Derive causal route identity EXCLUSIVELY from the authenticated reduction
    // `result_candidate` (whose `route_id` and `route_implication_digest` were just verified
    // against `native.routes[]` by `validate_authenticated_checkpoint_subject_indexed`). Non-reduction
    // proofs and counterexamples NEVER acquire a route association.
    let cur_route_id = if cur_acc.get("outcome").and_then(Value::as_str) == Some("reduction") {
        orig_verified
            .authenticated_native_packet
            .as_ref()
            .and_then(|pkt| pkt.get("result_candidate"))
            .filter(|cand| {
                cand.get("outcome").and_then(Value::as_str) == Some("reduction")
                    && cand
                        .get("route_implication_digest")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .is_some_and(|s| !s.is_empty())
            })
            .and_then(|cand| cand.get("route_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    } else {
        None
    };
    let entry = VerifiedCausalAcceptance {
        checkpoint_id: cur_ckpt_id.to_string(),
        checkpoint_sha256: cur_ckpt_sha.to_string(),
        route_id: cur_route_id,
        authenticated_deps: auth_deps,
        orig_order_rev,
    };
    cache
        .verified_orig
        .insert(cur_id.to_string(), entry.clone());
    Ok(entry)
}

#[derive(Clone, Copy)]
enum CausalAdverseTarget<'a> {
    Checkpoint(&'a str),
    Route(&'a str),
}

impl CausalAdverseTarget<'_> {
    fn cache_tag(self) -> String {
        match self {
            Self::Checkpoint(cid) => cid.to_string(),
            Self::Route(rid) => format!("route:{rid}"),
        }
    }

    fn matches(self, orig: &VerifiedCausalAcceptance) -> bool {
        match self {
            Self::Checkpoint(cid) => orig.checkpoint_id == cid,
            Self::Route(rid) => orig.route_id.as_deref() == Some(rid),
        }
    }
}

/// Finds a causal acceptance matching `target` (either a checkpoint or a reduction route)
/// reachable from `start_id` using memoized post-order iterative DFS bounded by `cache.budget` so
/// each acceptance and original review assignment is authenticated at most once per validation
/// call (Round 24 P1-4, Round 34 P1-1).
fn find_authenticated_causal_acceptance<'a>(
    ctx: &LifecycleTransitionContext<'a>,
    cache: &mut LifecycleValidationCache,
    start_id: &'a str,
    start_acc: &'a Value,
    target: CausalAdverseTarget<'_>,
) -> CoreResult<Option<(&'a str, &'a Value, VerifiedCausalAcceptance)>> {
    let _start_orig =
        verify_causal_acceptance_subject_binding_cached(ctx, cache, start_id, start_acc)?;
    let target_key = target.cache_tag();
    let start_key = (start_id.to_string(), target_key.clone());
    if let Some(cached) = cache.causal_reach.get(&start_key).cloned() {
        return Ok(cached.and_then(|cid| {
            let (&acc_k, &acc_v) = ctx.acc_by_id.get_key_value(cid.as_str())?;
            let orig_v = cache.verified_orig.get(&cid).cloned()?;
            Some((acc_k, acc_v, orig_v))
        }));
    }

    enum CausalFrame<'a> {
        Enter(&'a str, &'a Value),
        Exit {
            cur_id: &'a str,
            deps: Vec<String>,
            hit_cycle: bool,
        },
    }
    let mut visited_in_call: BTreeSet<&str> = BTreeSet::new();
    let mut stack: Vec<CausalFrame<'a>> = vec![CausalFrame::Enter(start_id, start_acc)];
    while let Some(frame) = stack.pop() {
        match frame {
            CausalFrame::Exit {
                cur_id,
                deps,
                hit_cycle,
            } => {
                let found = deps.iter().find_map(|dep_id| {
                    cache
                        .causal_reach
                        .get(&(dep_id.clone(), target_key.clone()))
                        .and_then(Clone::clone)
                });
                let child_incomplete = deps.iter().any(|dep_id| {
                    ctx.acc_by_id.contains_key(dep_id.as_str())
                        && !cache
                            .causal_reach
                            .contains_key(&(dep_id.clone(), target_key.clone()))
                });
                if found.is_some() || (!hit_cycle && !child_incomplete) {
                    cache
                        .causal_reach
                        .insert((cur_id.to_string(), target_key.clone()), found);
                }
            }
            CausalFrame::Enter(cur_id, cur_acc) => {
                let key = (cur_id.to_string(), target_key.clone());
                if cache.causal_reach.contains_key(&key) {
                    continue;
                }
                if !visited_in_call.insert(cur_id) {
                    continue;
                }
                cache
                    .budget
                    .charge(1, "native_attempt_lifecycle_resource_limit")?;
                cache.stats.causal_visits += 1;
                let verified_cur =
                    verify_causal_acceptance_subject_binding_cached(ctx, cache, cur_id, cur_acc)?;
                if target.matches(&verified_cur) {
                    cache.causal_reach.insert(key, Some(cur_id.to_string()));
                    continue;
                }
                let deps = verified_cur.authenticated_deps;
                let mut uncached_children: Vec<(&'a str, &'a Value)> = Vec::new();
                let mut hit_cycle = false;
                let mut early_found: Option<String> = None;
                for dep_id in &deps {
                    cache
                        .budget
                        .charge(1, "native_attempt_lifecycle_resource_limit")?;
                    let dep_key = (dep_id.clone(), target_key.clone());
                    if let Some(cached_dep) = cache.causal_reach.get(&dep_key) {
                        if let Some(hit) = cached_dep {
                            early_found = Some(hit.clone());
                            break;
                        }
                        continue;
                    }
                    if visited_in_call.contains(dep_id.as_str()) {
                        hit_cycle = true;
                        continue;
                    }
                    if let Some((&dep_str, &dep_acc)) = ctx.acc_by_id.get_key_value(dep_id.as_str())
                    {
                        uncached_children.push((dep_str, dep_acc));
                    }
                }
                if let Some(hit) = early_found {
                    cache.causal_reach.insert(key, Some(hit));
                    continue;
                }
                if uncached_children.is_empty() {
                    if !hit_cycle {
                        cache.causal_reach.insert(key, None);
                    }
                    continue;
                }
                stack.push(CausalFrame::Exit {
                    cur_id,
                    deps,
                    hit_cycle,
                });
                for (child_id, child_acc) in uncached_children.into_iter().rev() {
                    stack.push(CausalFrame::Enter(child_id, child_acc));
                }
            }
        }
    }
    let resolved = cache
        .causal_reach
        .get(&start_key)
        .and_then(Clone::clone)
        .and_then(|cid| {
            let (&acc_k, &acc_v) = ctx.acc_by_id.get_key_value(cid.as_str())?;
            let orig_v = cache.verified_orig.get(&cid).cloned()?;
            Some((acc_k, acc_v, orig_v))
        });
    Ok(resolved)
}

struct LifecycleTransitionContext<'a> {
    snap: &'a StoreSnapshot,
    artifacts_opt: Option<&'a ArtifactStore>,
    native: &'a Value,
    att_root: &'a str,
    obj_id: &'a str,
    native_contract_digest: &'a str,
    subject_index: &'a DeliveredNativeIndexes<'a>,
    acc_by_id: &'a BTreeMap<&'a str, &'a Value>,
    authenticated_links_by_id: &'a BTreeMap<&'a str, &'a Value>,
    attempt_event_rev_by_id: &'a BTreeMap<(&'a str, &'a str), u64>,
    committed_controller_invs_by_key: &'a BTreeMap<&'a str, Vec<&'a Value>>,
    review_index: &'a crate::review::ReviewSnapshotIndex<'a>,
    overlay_opt: Option<&'a ProposedLifecycleOverlay<'a>>,
}

fn validate_native_acceptance_lifecycle_transition(
    ctx: &LifecycleTransitionContext<'_>,
    cache: &mut LifecycleValidationCache,
    acc_id: &str,
    acc: &Value,
    current_deliv_dig: &str,
) -> CoreResult<()> {
    cache
        .budget
        .charge(1, "native_attempt_lifecycle_resource_limit")?;
    let snap = ctx.snap;
    let artifacts_opt = ctx.artifacts_opt;
    let att_root = ctx.att_root;
    let obj_id = ctx.obj_id;
    let acc_status = acc
        .get("status")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if !matches!(acc_status, "superseded" | "invalidated") {
        return Err(CoreError::Validation(format!(
            "native_attempt_acceptance_status_unauthenticated: v2 acceptance '{acc_id}' carries unsupported status '{acc_status}'"
        )));
    }
    let lc_key = compute_canonical_digest(&json!({
        "attack_root": att_root,
        "objective_id": obj_id,
        "acceptance_id": acc_id,
        "delivered_acceptance_digest": current_deliv_dig,
    }))?;
    // Round 25 P1-1: Existing immutable destination records ALWAYS take precedence over proposed
    // overlay entries (which are restricted strictly to keys not already present in `snap`).
    let existing_lc = snap.get_record("native_acceptance_lifecycle", &lc_key);
    let lc = existing_lc
        .or_else(|| {
            ctx.overlay_opt
                .and_then(|ov| ov.new_lifecycles_by_key.get(&lc_key))
        })
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "native_attempt_acceptance_status_unauthenticated: v2 acceptance '{acc_id}' status '{acc_status}' lacks matching native_acceptance_lifecycle record"
            ))
        })?;
    if lc.get("attack_root").and_then(Value::as_str) != Some(att_root)
        || lc.get("objective_id").and_then(Value::as_str) != Some(obj_id)
        || lc
            .get("acceptance_id")
            .and_then(Value::as_str)
            .map(str::trim)
            != Some(acc_id)
        || lc.get("status").and_then(Value::as_str).map(str::trim) != Some(acc_status)
        || lc
            .get("delivered_acceptance_digest")
            .and_then(Value::as_str)
            .map(str::trim)
            != Some(current_deliv_dig)
    {
        return Err(CoreError::Validation(format!(
            "native_attempt_acceptance_status_unauthenticated: native_acceptance_lifecycle record for '{acc_id}' disagrees with delivered acceptance identity"
        )));
    }
    let reason = lc
        .get("reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    match reason {
        "adverse_review_supersession" => {
            let Some(art_store) = artifacts_opt else {
                return Err(CoreError::Validation(format!(
                    "native_attempt_acceptance_status_unauthenticated: adverse_review_supersession for '{acc_id}' requires artifact store for live adverse review authentication"
                )));
            };
            let adv = lc
                .get("adverse_review")
                .and_then(Value::as_object)
                .ok_or_else(|| {
                    CoreError::Validation(format!(
                        "native_attempt_acceptance_status_unauthenticated: lifecycle record for '{acc_id}' missing adverse_review metadata"
                    ))
                })?;
            let req_adv_str = |key: &str| -> CoreResult<&str> {
                adv.get(key)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        CoreError::Validation(format!(
                            "native_attempt_acceptance_status_unauthenticated: lifecycle record for '{acc_id}' missing adverse_review.{key}"
                        ))
                    })
            };
            let adv_asg_id = req_adv_str("assignment_id")?;
            let adv_inv_id = req_adv_str("invocation_id")?;
            let adv_reviewer_id = req_adv_str("reviewer_id")?;
            let adv_ckpt_id = req_adv_str("checkpoint_id")?;
            let adv_ckpt_sha = req_adv_str("checkpoint_sha256")?;
            let adv_contract_dig = req_adv_str("contract_digest")?;
            let require_strict_adv =
                !is_positively_identified_historical_v1_acceptance(ctx.native, acc);
            if let Some(raw_strict) = adv.get("strict_envelope") {
                let Some(flag) = raw_strict.as_bool() else {
                    return Err(CoreError::Validation(format!(
                        "native_attempt_acceptance_status_unauthenticated: adverse_review.strict_envelope for '{acc_id}' must be a boolean"
                    )));
                };
                if require_strict_adv && !flag {
                    return Err(CoreError::Validation(format!(
                        "native_review_policy_downgrade_refused: strict v2 adverse review lifecycle record for '{acc_id}' cannot weaken strict_envelope to false"
                    )));
                }
            }
            let adv_out_dig = adv
                .get("output_digest")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if require_strict_adv && adv_out_dig.is_none() {
                return Err(CoreError::Validation(format!(
                    "native_attempt_acceptance_status_unauthenticated: strict adverse review for '{acc_id}' missing adverse_review.output_digest"
                )));
            }
            if adv_contract_dig != ctx.native_contract_digest {
                return Err(CoreError::Validation(format!(
                    "native_attempt_acceptance_status_unauthenticated: adverse review contract_digest '{adv_contract_dig}' for '{acc_id}' disagrees with native_attempt contract digest '{}'",
                    ctx.native_contract_digest
                )));
            }
            let adv_ckpt_entry = ctx
                .subject_index
                .ckpt_by_id
                .get(adv_ckpt_id)
                .copied()
                .ok_or_else(|| {
                CoreError::Validation(format!(
                    "native_attempt_acceptance_status_unauthenticated: adverse review checkpoint '{adv_ckpt_id}' is missing from native_attempt.checkpoints"
                ))
            })?;
            let live_ckpt_sha = adv_ckpt_entry
                .get("checkpoint_sha256")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    CoreError::Validation(format!(
                        "native_attempt_acceptance_status_unauthenticated: checkpoint '{adv_ckpt_id}' in native_attempt.checkpoints missing checkpoint_sha256"
                    ))
                })?;
            if live_ckpt_sha != adv_ckpt_sha {
                return Err(CoreError::Validation(format!(
                    "native_attempt_acceptance_status_unauthenticated: adverse review checkpoint_sha256 '{adv_ckpt_sha}' for '{acc_id}' disagrees with checkpoint '{adv_ckpt_id}' digest '{live_ckpt_sha}'"
                )));
            }
            let Some((causal_acc_id, causal_acc, causal_orig)) =
                find_authenticated_causal_acceptance(
                    ctx,
                    cache,
                    acc_id,
                    acc,
                    CausalAdverseTarget::Checkpoint(adv_ckpt_id),
                )?
            else {
                return Err(CoreError::Validation(format!(
                    "native_attempt_acceptance_status_unauthenticated: adverse review checkpoint '{adv_ckpt_id}' is not causally linked to acceptance '{acc_id}'"
                )));
            };
            if causal_orig.checkpoint_sha256 != adv_ckpt_sha {
                return Err(CoreError::Validation(format!(
                    "native_attempt_acceptance_status_unauthenticated: adverse review checkpoint_sha256 '{adv_ckpt_sha}' disagrees with causal acceptance checkpoint_sha256 '{}' for '{acc_id}'",
                    causal_orig.checkpoint_sha256
                )));
            }
            let att_id = format!("review-assignment:{adv_asg_id}");
            let lookup = crate::math_search::AttestationLookup {
                attestation_id: &att_id,
                reviewer_id: adv_reviewer_id,
                role: "result",
                target_id: adv_ckpt_id,
                objective_id: obj_id,
                checkpoint_sha256: adv_ckpt_sha,
                packet_sha256: adv_ckpt_sha,
                contract_digest: ctx.native_contract_digest,
                require_strict_envelope: require_strict_adv,
            };
            let adv_cache_key = (
                adv_asg_id.to_string(),
                adv_ckpt_id.to_string(),
                causal_acc_id.to_string(),
                require_strict_adv,
            );
            let can_use_cached_adv = cache.verified_adv.get(&adv_cache_key).is_some_and(|e| {
                e.lookup_reviewer_id == adv_reviewer_id
                    && e.lookup_ckpt_sha == adv_ckpt_sha
                    && e.require_strict == require_strict_adv
            });
            if !can_use_cached_adv {
                cache
                    .budget
                    .charge(1, "native_attempt_lifecycle_resource_limit")?;
                cache.stats.adv_auth_calls += 1;
                let (verified_adv, adv_scanned) =
                    crate::math_search::resolve_review_attestation_in_snapshot_with_policy(
                        snap,
                        art_store,
                        &lookup,
                        Some(ctx.review_index),
                        false,
                    )
                    .map_err(|e| {
                        CoreError::Validation(format!(
                            "native_attempt_acceptance_status_unauthenticated: live adverse review authentication failed for acceptance '{acc_id}': {e}"
                        ))
                    })?;
                cache.stats.review_record_scans += adv_scanned;
                if adv_scanned > 0 {
                    cache
                        .budget
                        .charge(adv_scanned, "native_attempt_lifecycle_resource_limit")?;
                }
                if !require_strict_adv && verified_adv.authenticated_native_packet.is_some() {
                    return Err(CoreError::Validation(format!(
                        "native_review_policy_downgrade_refused: adverse review '{adv_asg_id}' for '{acc_id}' carries a v2 native_packet and cannot downgrade to historical v1"
                    )));
                }
                if require_strict_adv || verified_adv.authenticated_native_packet.is_some() {
                    let adv_auth_pkt = verified_adv
                        .authenticated_native_packet
                        .as_ref()
                        .ok_or_else(|| {
                            CoreError::Validation(format!(
                                "native_attempt_acceptance_status_unauthenticated: strict adverse review '{adv_asg_id}' for '{acc_id}' missing canonical native_packet"
                            ))
                        })?;
                    let _ = validate_authenticated_checkpoint_subject_indexed(
                        "native_attempt.lifecycle.adverse",
                        ctx.native,
                        causal_acc,
                        adv_auth_pkt,
                        require_strict_adv,
                        ctx.native_contract_digest,
                        Some(ctx.subject_index),
                    )
                    .map_err(|e| {
                        CoreError::Validation(format!(
                            "native_attempt_acceptance_status_unauthenticated: adverse review subject authentication failed for '{acc_id}': {e}"
                        ))
                    })?;
                }
                let adv_order_rev = resolve_review_record_ordering_revision_from_ref(
                    snap,
                    EventRevMapRef::Borrowed(ctx.attempt_event_rev_by_id),
                    verified_adv.invocation_record_kind.as_deref(),
                    &verified_adv.invocation_id,
                    &format!("adverse review '{adv_asg_id}' superseding '{acc_id}'"),
                )?;
                cache.verified_adv.insert(
                    adv_cache_key.clone(),
                    VerifiedAdverseReviewCacheEntry {
                        verified: verified_adv,
                        adv_order_rev,
                        lookup_reviewer_id: adv_reviewer_id.to_string(),
                        lookup_ckpt_sha: adv_ckpt_sha.to_string(),
                        require_strict: require_strict_adv,
                    },
                );
            }
            let cached_adv = cache.verified_adv.get(&adv_cache_key).ok_or_else(|| {
                CoreError::Validation(format!(
                    "native_attempt_acceptance_status_unauthenticated: missing cached adverse review '{adv_asg_id}'"
                ))
            })?;
            let verified_adv = &cached_adv.verified;
            if verified_adv.invocation_id != adv_inv_id {
                return Err(CoreError::Validation(format!(
                    "native_attempt_acceptance_status_unauthenticated: adverse review invocation_id '{}' disagrees with lifecycle record '{adv_inv_id}' for '{acc_id}'",
                    verified_adv.invocation_id
                )));
            }
            if let Some(exp_odig) = adv_out_dig
                && verified_adv.output_digest.as_deref() != Some(exp_odig)
            {
                return Err(CoreError::Validation(format!(
                    "native_attempt_acceptance_status_unauthenticated: adverse review output_digest disagrees with lifecycle record for '{acc_id}'"
                )));
            }
            // Enforce authenticated temporal ordering: the superseding adverse review MUST
            // strictly postdate the causal checkpoint's original approval (Round 24 P0-1).
            if cached_adv.adv_order_rev <= causal_orig.orig_order_rev {
                return Err(CoreError::Validation(format!(
                    "native_attempt_acceptance_status_unauthenticated: adverse review '{adv_asg_id}' (rev={}) does not postdate original approval (causal_rev={}) for '{acc_id}'",
                    cached_adv.adv_order_rev, causal_orig.orig_order_rev
                )));
            }
            let claimed_decision = match adv.get("decision") {
                Some(v) => v
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        CoreError::Validation(format!(
                            "native_attempt_acceptance_status_unauthenticated: adverse_review.decision for '{acc_id}' must be a non-empty string"
                        ))
                    })?
                    .to_string(),
                None => verified_adv
                    .output_decision
                    .clone()
                    .ok_or_else(|| {
                        CoreError::Validation(format!(
                            "native_attempt_acceptance_status_unauthenticated: adverse review for '{acc_id}' is missing structured decision"
                        ))
                    })?,
            };
            let claimed_blocking: Vec<Value> = match adv.get("blocking_objections") {
                Some(v) => v
                    .as_array()
                    .cloned()
                    .ok_or_else(|| {
                        CoreError::Validation(format!(
                            "native_attempt_acceptance_status_unauthenticated: adverse_review.blocking_objections for '{acc_id}' must be an array"
                        ))
                    })?,
                None => verified_adv
                    .output_blocking_objections
                    .iter()
                    .flatten()
                    .cloned()
                    .map(Value::String)
                    .collect(),
            };
            let adv_review_claim = json!({
                "decision": claimed_decision,
                "blocking_objections": claimed_blocking,
            });
            crate::math_search::verify_adverse_review_against_attestation_output(
                &adv_review_claim,
                verified_adv,
                &lookup,
                &format!("adverse review '{adv_asg_id}' superseding acceptance '{acc_id}'"),
            )
            .map_err(|e| {
                CoreError::Validation(format!(
                    "native_attempt_acceptance_status_unauthenticated: adverse review output verification failed for '{acc_id}': {e}"
                ))
            })?;
            let Some(out_dec_raw) = verified_adv.output_decision.as_deref() else {
                return Err(CoreError::Validation(format!(
                    "native_attempt_acceptance_status_unauthenticated: adverse review for '{acc_id}' is missing structured decision"
                )));
            };
            let Some(out_dec) = crate::math_search::MathReviewDecision::parse_strict(out_dec_raw)
            else {
                return Err(CoreError::Validation(format!(
                    "native_attempt_acceptance_status_unauthenticated: adverse review '{adv_asg_id}' for '{acc_id}' carries unsupported decision '{out_dec_raw}'"
                )));
            };
            let has_blocking = verified_adv
                .output_blocking_objections
                .as_ref()
                .is_some_and(|v| !v.is_empty());
            if !out_dec.is_adverse(has_blocking) {
                return Err(CoreError::Validation(format!(
                    "native_attempt_acceptance_status_unauthenticated: review '{adv_asg_id}' cited for superseding '{acc_id}' is an unblocked approval"
                )));
            }
            cache.adverse_causes.push((
                causal_acc_id.to_string(),
                adv_ckpt_id.to_string(),
                cached_adv.adv_order_rev,
            ));
            Ok(())
        }
        "route_adverse_review_supersession" => {
            let Some(art_store) = artifacts_opt else {
                return Err(CoreError::Validation(format!(
                    "native_attempt_acceptance_status_unauthenticated: route_adverse_review_supersession for '{acc_id}' requires artifact store for live adverse review authentication"
                )));
            };
            let adv = lc
                .get("adverse_review")
                .and_then(Value::as_object)
                .ok_or_else(|| {
                    CoreError::Validation(format!(
                        "native_attempt_acceptance_status_unauthenticated: lifecycle record for '{acc_id}' missing adverse_review metadata"
                    ))
                })?;
            let req_adv_str = |key: &str| -> CoreResult<&str> {
                adv.get(key)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        CoreError::Validation(format!(
                            "native_attempt_acceptance_status_unauthenticated: lifecycle record for '{acc_id}' missing adverse_review.{key}"
                        ))
                    })
            };
            let adv_asg_id = req_adv_str("assignment_id")?;
            let adv_inv_id = req_adv_str("invocation_id")?;
            let adv_reviewer_id = req_adv_str("reviewer_id")?;
            let adv_route_id = req_adv_str("route_id")?;
            let adv_pkt_sha = req_adv_str("packet_sha256")?;
            let adv_contract_dig = req_adv_str("contract_digest")?;
            let require_strict_adv =
                !is_positively_identified_historical_v1_acceptance(ctx.native, acc);
            if let Some(raw_strict) = adv.get("strict_envelope") {
                let Some(flag) = raw_strict.as_bool() else {
                    return Err(CoreError::Validation(format!(
                        "native_attempt_acceptance_status_unauthenticated: adverse_review.strict_envelope for '{acc_id}' must be a boolean"
                    )));
                };
                if require_strict_adv && !flag {
                    return Err(CoreError::Validation(format!(
                        "native_review_policy_downgrade_refused: strict v2 route adverse review lifecycle record for '{acc_id}' cannot weaken strict_envelope to false"
                    )));
                }
            }
            let adv_out_dig = adv
                .get("output_digest")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if require_strict_adv && adv_out_dig.is_none() {
                return Err(CoreError::Validation(format!(
                    "native_attempt_acceptance_status_unauthenticated: strict route adverse review for '{acc_id}' missing adverse_review.output_digest"
                )));
            }
            if adv_contract_dig != ctx.native_contract_digest {
                return Err(CoreError::Validation(format!(
                    "native_attempt_acceptance_status_unauthenticated: route adverse review contract_digest '{adv_contract_dig}' for '{acc_id}' disagrees with native_attempt contract digest '{}'",
                    ctx.native_contract_digest
                )));
            }
            let route_entry = ctx
                .subject_index
                .route_by_id
                .get(adv_route_id)
                .copied()
                .ok_or_else(|| {
                    CoreError::Validation(format!(
                        "native_attempt_acceptance_status_unauthenticated: adverse review route '{adv_route_id}' is missing from native_attempt.routes"
                    ))
                })?;
            let (live_route_pkt_sha, reconstructed_route_pkt) =
                build_canonical_route_review_packet_and_digest(
                    obj_id,
                    ctx.native_contract_digest,
                    adv_route_id,
                    route_entry,
                    |oid| {
                        ctx.subject_index
                            .ob_by_id
                            .get(oid)
                            .and_then(|o| o.get("claim"))
                            .map(compute_claim_identity)
                            .transpose()
                    },
                )?;
            if live_route_pkt_sha != adv_pkt_sha {
                return Err(CoreError::Validation(format!(
                    "native_attempt_acceptance_status_unauthenticated: route adverse review packet_sha256 '{adv_pkt_sha}' for '{acc_id}' disagrees with route '{adv_route_id}' digest '{live_route_pkt_sha}'"
                )));
            }
            let Some((causal_acc_id, _causal_acc, causal_orig)) =
                find_authenticated_causal_acceptance(
                    ctx,
                    cache,
                    acc_id,
                    acc,
                    CausalAdverseTarget::Route(adv_route_id),
                )?
            else {
                return Err(CoreError::Validation(format!(
                    "native_attempt_acceptance_status_unauthenticated: adverse review route '{adv_route_id}' is not causally linked to acceptance '{acc_id}'"
                )));
            };
            let att_id = format!("review-assignment:{adv_asg_id}");
            let lookup = crate::math_search::AttestationLookup {
                attestation_id: &att_id,
                reviewer_id: adv_reviewer_id,
                role: "result",
                target_id: adv_route_id,
                objective_id: obj_id,
                checkpoint_sha256: "",
                packet_sha256: adv_pkt_sha,
                contract_digest: ctx.native_contract_digest,
                require_strict_envelope: require_strict_adv,
            };
            let adv_cache_key = (
                adv_asg_id.to_string(),
                format!("route:{adv_route_id}"),
                causal_acc_id.to_string(),
                require_strict_adv,
            );
            let can_use_cached_adv = cache.verified_adv.get(&adv_cache_key).is_some_and(|e| {
                e.lookup_reviewer_id == adv_reviewer_id
                    && e.lookup_ckpt_sha == adv_pkt_sha
                    && e.require_strict == require_strict_adv
            });
            if !can_use_cached_adv {
                cache
                    .budget
                    .charge(1, "native_attempt_lifecycle_resource_limit")?;
                cache.stats.adv_auth_calls += 1;
                let (verified_adv, adv_scanned) =
                    crate::math_search::resolve_review_attestation_in_snapshot_with_policy(
                        snap,
                        art_store,
                        &lookup,
                        Some(ctx.review_index),
                        false,
                    )
                    .map_err(|e| {
                        CoreError::Validation(format!(
                            "native_attempt_acceptance_status_unauthenticated: live route adverse review authentication failed for acceptance '{acc_id}': {e}"
                        ))
                    })?;
                cache.stats.review_record_scans += adv_scanned;
                if adv_scanned > 0 {
                    cache
                        .budget
                        .charge(adv_scanned, "native_attempt_lifecycle_resource_limit")?;
                }
                if require_strict_adv || verified_adv.authenticated_native_packet.is_some() {
                    let adv_auth_pkt = verified_adv
                        .authenticated_native_packet
                        .as_ref()
                        .ok_or_else(|| {
                            CoreError::Validation(format!(
                                "native_attempt_acceptance_status_unauthenticated: strict route adverse review '{adv_asg_id}' for '{acc_id}' missing canonical native_packet"
                            ))
                        })?;
                    if encode_canonical_json(adv_auth_pkt)?
                        != encode_canonical_json(&reconstructed_route_pkt)?
                    {
                        return Err(CoreError::Validation(format!(
                            "native_attempt_acceptance_status_unauthenticated: route adverse review '{adv_asg_id}' canonical packet disagrees with route '{adv_route_id}'"
                        )));
                    }
                }
                let adv_order_rev = resolve_review_record_ordering_revision_from_ref(
                    snap,
                    EventRevMapRef::Borrowed(ctx.attempt_event_rev_by_id),
                    verified_adv.invocation_record_kind.as_deref(),
                    &verified_adv.invocation_id,
                    &format!("route adverse review '{adv_asg_id}' superseding '{acc_id}'"),
                )?;
                cache.verified_adv.insert(
                    adv_cache_key.clone(),
                    VerifiedAdverseReviewCacheEntry {
                        verified: verified_adv,
                        adv_order_rev,
                        lookup_reviewer_id: adv_reviewer_id.to_string(),
                        lookup_ckpt_sha: adv_pkt_sha.to_string(),
                        require_strict: require_strict_adv,
                    },
                );
            }
            let cached_adv = cache.verified_adv.get(&adv_cache_key).ok_or_else(|| {
                CoreError::Validation(format!(
                    "native_attempt_acceptance_status_unauthenticated: missing cached route adverse review '{adv_asg_id}'"
                ))
            })?;
            let verified_adv = &cached_adv.verified;
            if verified_adv.invocation_id != adv_inv_id {
                return Err(CoreError::Validation(format!(
                    "native_attempt_acceptance_status_unauthenticated: route adverse review invocation_id '{}' disagrees with lifecycle record '{adv_inv_id}' for '{acc_id}'",
                    verified_adv.invocation_id
                )));
            }
            if let Some(exp_odig) = adv_out_dig
                && verified_adv.output_digest.as_deref() != Some(exp_odig)
            {
                return Err(CoreError::Validation(format!(
                    "native_attempt_acceptance_status_unauthenticated: route adverse review output_digest disagrees with lifecycle record for '{acc_id}'"
                )));
            }
            if cached_adv.adv_order_rev <= causal_orig.orig_order_rev {
                return Err(CoreError::Validation(format!(
                    "native_attempt_acceptance_status_unauthenticated: route adverse review '{adv_asg_id}' (rev={}) does not postdate original reduction approval (causal_rev={}) for '{acc_id}'",
                    cached_adv.adv_order_rev, causal_orig.orig_order_rev
                )));
            }
            let claimed_decision = match adv.get("decision") {
                Some(v) => v
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        CoreError::Validation(format!(
                            "native_attempt_acceptance_status_unauthenticated: adverse_review.decision for '{acc_id}' must be a non-empty string"
                        ))
                    })?
                    .to_string(),
                None => verified_adv
                    .output_decision
                    .clone()
                    .ok_or_else(|| {
                        CoreError::Validation(format!(
                            "native_attempt_acceptance_status_unauthenticated: route adverse review for '{acc_id}' is missing structured decision"
                        ))
                    })?,
            };
            let claimed_blocking: Vec<Value> = match adv.get("blocking_objections") {
                Some(v) => v
                    .as_array()
                    .cloned()
                    .ok_or_else(|| {
                        CoreError::Validation(format!(
                            "native_attempt_acceptance_status_unauthenticated: adverse_review.blocking_objections for '{acc_id}' must be an array"
                        ))
                    })?,
                None => verified_adv
                    .output_blocking_objections
                    .iter()
                    .flatten()
                    .cloned()
                    .map(Value::String)
                    .collect(),
            };
            let adv_review_claim = json!({
                "decision": claimed_decision,
                "blocking_objections": claimed_blocking,
            });
            crate::math_search::verify_adverse_review_against_attestation_output(
                &adv_review_claim,
                verified_adv,
                &lookup,
                &format!("route adverse review '{adv_asg_id}' superseding acceptance '{acc_id}'"),
            )
            .map_err(|e| {
                CoreError::Validation(format!(
                    "native_attempt_acceptance_status_unauthenticated: route adverse review output verification failed for '{acc_id}': {e}"
                ))
            })?;
            let Some(out_dec_raw) = verified_adv.output_decision.as_deref() else {
                return Err(CoreError::Validation(format!(
                    "native_attempt_acceptance_status_unauthenticated: route adverse review for '{acc_id}' is missing structured decision"
                )));
            };
            let Some(out_dec) = crate::math_search::MathReviewDecision::parse_strict(out_dec_raw)
            else {
                return Err(CoreError::Validation(format!(
                    "native_attempt_acceptance_status_unauthenticated: route adverse review '{adv_asg_id}' for '{acc_id}' carries unsupported decision '{out_dec_raw}'"
                )));
            };
            let has_blocking = verified_adv
                .output_blocking_objections
                .as_ref()
                .is_some_and(|v| !v.is_empty());
            if !out_dec.is_adverse(has_blocking) {
                return Err(CoreError::Validation(format!(
                    "native_attempt_acceptance_status_unauthenticated: review '{adv_asg_id}' cited for superseding '{acc_id}' is an unblocked approval"
                )));
            }
            cache.route_adverse_causes.push((
                causal_acc_id.to_string(),
                adv_route_id.to_string(),
                cached_adv.adv_order_rev,
            ));
            Ok(())
        }
        "controller_invalidated" => {
            cache
                .budget
                .charge(1, "native_attempt_lifecycle_resource_limit")?;
            // Round 25 P1-1: Only records genuinely inserted by the upcoming transaction (absent
            // from `dest_snap`) receive the uncommitted controller-invalidation exemption.
            if existing_lc.is_none()
                && ctx.overlay_opt.is_some_and(|ov| {
                    ov.allow_uncommitted_controller_invalidation
                        && ov.new_lifecycles_by_key.contains_key(&lc_key)
                })
            {
                return Ok(());
            }
            let has_committed_event = ctx
                .committed_controller_invs_by_key
                .get(lc_key.as_str())
                .is_some_and(|entries| {
                    entries.iter().any(|val| {
                        val.get("acceptance_id")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            == Some(acc_id)
                            && val.get("status").and_then(Value::as_str).map(str::trim)
                                == Some(acc_status)
                            && val
                                .get("delivered_acceptance_digest")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                == Some(current_deliv_dig)
                    })
                });
            if !has_committed_event {
                return Err(CoreError::Validation(format!(
                    "native_attempt_acceptance_status_unauthenticated: controller_invalidated transition for acceptance '{acc_id}' requires committed native_math.deliver_attempt event provenance"
                )));
            }
            Ok(())
        }
        other => Err(CoreError::Validation(format!(
            "native_attempt_acceptance_status_unauthenticated: unsupported lifecycle transition reason '{other}' for acceptance '{acc_id}'"
        ))),
    }
}

/// Validates proposed v2 acceptance links, route links, and non-accepted lifecycle transitions
/// against a pinned destination snapshot BEFORE `deliver-attempt` commits `native_attempt` or
/// advances `native_attempt_current` (Round 24 P1-1, Round 25 P1-1, Round 26 P0-1/P1-2/P1-4/P1-5).
/// Enforces exact semantic agreement with every pre-existing immutable record, projects the exact
/// post-transaction event cost against the snapshot index budget, and refuses restoring any
/// previously superseded or invalidated acceptance.
pub(crate) fn validate_proposed_native_attempt_lifecycle_before_publish(
    dest_snap: &StoreSnapshot,
    artifacts: &ArtifactStore,
    proposed_summary: &Value,
    proposed_links: &[(String, Value)],
    proposed_lifecycles: &[(String, Value)],
    proposed_route_links: &[(String, Value)],
    projected_extra_tx_changes: usize,
) -> CoreResult<()> {
    let (att_root, obj_id) = extract_required_v2_native_identity(proposed_summary)?;
    let mut new_links_map: BTreeMap<String, Value> = BTreeMap::new();
    for (link_key, proposed_link) in proposed_links {
        if let Some(existing) = dest_snap.get_record("native_acceptance_review", link_key) {
            verify_existing_acceptance_link_matches(link_key, existing, proposed_link)?;
        } else {
            new_links_map.insert(link_key.clone(), proposed_link.clone());
        }
    }
    let mut lc_index_budget =
        crate::math_search::WitnessWorkBudget::new(MAX_SNAPSHOT_INDEX_SCAN_UNITS);
    let mut lc_index = NativeLifecycleLogicalIndex::build_from_records(
        dest_snap.records.get("native_acceptance_lifecycle"),
        att_root,
        obj_id,
        &mut lc_index_budget,
    )?;
    let mut new_lc_map: BTreeMap<String, Value> = BTreeMap::new();
    for (lc_key, proposed_lc) in proposed_lifecycles {
        lc_index.verify_and_record(lc_key, proposed_lc, &mut lc_index_budget)?;
        if dest_snap
            .get_record("native_acceptance_lifecycle", lc_key)
            .is_none()
        {
            new_lc_map.insert(lc_key.clone(), proposed_lc.clone());
        }
    }
    let mut new_route_links_count = 0usize;
    for (route_link_key, proposed_route_link) in proposed_route_links {
        if let Some(existing) = dest_snap.get_record("native_route_review", route_link_key) {
            verify_existing_route_link_matches(route_link_key, existing, proposed_route_link)?;
        } else {
            new_route_links_count += 1;
        }
    }
    let projected_tx_changes = projected_extra_tx_changes
        .saturating_add(new_links_map.len())
        .saturating_add(new_lc_map.len())
        .saturating_add(new_route_links_count);
    let overlay = ProposedLifecycleOverlay {
        new_links_by_key: &new_links_map,
        new_lifecycles_by_key: &new_lc_map,
        allow_uncommitted_controller_invalidation: true,
        projected_tx_changes,
    };
    let mut local_review_index: Option<crate::review::ReviewSnapshotIndex<'_>> = None;
    let subject_index = DeliveredNativeIndexes::build_from_native(proposed_summary);
    let mut shared_chronology_memo = PinnedChronologyMemo::new();
    shared_chronology_memo.projected_event_units = 1usize.saturating_add(projected_tx_changes);
    let _ = validate_v2_native_attempt_links_and_lifecycles(
        V2LifecycleValidationInput {
            snap: dest_snap,
            artifacts_opt: Some(artifacts),
            native: proposed_summary,
            att_root,
            obj_id,
            overlay_opt: Some(&overlay),
            shared_subject_index: Some(&subject_index),
        },
        &mut local_review_index,
        Some(&mut shared_chronology_memo),
    )?;
    // Round 34 P1-3: Enforce the exact same aggregate chronology budget AND projected
    // post-transaction snapshot-index budget across every established route (both `route_review`
    // and `reduction_acceptance`) before publishing `native_attempt` or advancing
    // `native_attempt_current`, matching post-commit parent validation to the exact unit.
    let proposed_routes = proposed_summary
        .get("routes")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let has_established_route = proposed_routes.iter().any(|r| {
        matches!(
            r.get("status").and_then(Value::as_str),
            Some("established" | "accepted")
        )
    });
    if has_established_route {
        let effective_contract_digest = proposed_summary
            .get("contract")
            .filter(|v| v.is_object())
            .and_then(|c| compute_canonical_digest(c).ok())
            .unwrap_or_default();
        let review_index = local_review_index.get_or_insert_with(|| {
            crate::review::ReviewSnapshotIndex::build_from_snapshot(dest_snap)
        });
        fn insert_route_link<'a>(
            map: &mut BTreeMap<&'a str, (&'a str, &'a str, &'a str)>,
            rl: &'a Value,
        ) {
            if let (Some(rid), Some(asg_id), Some(inv_id)) = (
                rl.get("route_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
                rl.pointer("/review/assignment_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
                rl.pointer("/review/invocation_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
            ) {
                let pkt = rl
                    .pointer("/review/packet_sha256")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                map.insert(rid, (asg_id, inv_id, pkt));
            }
        }
        fn insert_acc_link<'a>(map: &mut BTreeMap<&'a str, (&'a str, &'a str)>, al: &'a Value) {
            if let (Some(aid), Some(asg_id), Some(inv_id)) = (
                al.get("acceptance_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
                al.pointer("/review/assignment_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
                al.pointer("/review/invocation_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
            ) {
                map.insert(aid, (asg_id, inv_id));
            }
        }
        let mut route_link_auth_by_id: BTreeMap<&str, (&str, &str, &str)> = BTreeMap::new();
        if let Some(existing_rls) = dest_snap.records.get("native_route_review") {
            for stored in existing_rls.values() {
                if stored.value.get("attack_root").and_then(Value::as_str) == Some(att_root)
                    && stored.value.get("objective_id").and_then(Value::as_str) == Some(obj_id)
                {
                    insert_route_link(&mut route_link_auth_by_id, &stored.value);
                }
            }
        }
        for (_, rl) in proposed_route_links {
            insert_route_link(&mut route_link_auth_by_id, rl);
        }
        let mut acc_link_auth_by_id: BTreeMap<&str, (&str, &str)> = BTreeMap::new();
        if let Some(existing_als) = dest_snap.records.get("native_acceptance_review") {
            for stored in existing_als.values() {
                if stored.value.get("attack_root").and_then(Value::as_str) == Some(att_root)
                    && stored.value.get("objective_id").and_then(Value::as_str) == Some(obj_id)
                {
                    insert_acc_link(&mut acc_link_auth_by_id, &stored.value);
                }
            }
        }
        for (_, al) in proposed_links {
            insert_acc_link(&mut acc_link_auth_by_id, al);
        }
        for route in proposed_routes {
            if !matches!(
                route.get("status").and_then(Value::as_str),
                Some("established" | "accepted")
            ) {
                continue;
            }
            let Some(route_id) = route
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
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
            let (asg_id, inv_id, pkt_sha) = if est_kind == Some("route_review") {
                if let Some(&(aid, iid, psha)) = route_link_auth_by_id.get(route_id) {
                    let resolved_pkt = if !psha.is_empty() {
                        psha.to_string()
                    } else {
                        build_canonical_route_review_packet_and_digest(
                            obj_id,
                            &effective_contract_digest,
                            route_id,
                            route,
                            |oid| {
                                subject_index
                                    .ob_by_id
                                    .get(oid)
                                    .and_then(|o| o.get("claim"))
                                    .map(compute_claim_identity)
                                    .transpose()
                            },
                        )?
                        .0
                    };
                    (aid, iid, resolved_pkt)
                } else {
                    continue;
                }
            } else if est_kind == Some("reduction_acceptance") {
                let Some(est_acc_id) = route
                    .pointer("/establishment/acceptance_id")
                    .or_else(|| route.get("acceptance_id"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let Some(&(aid, iid)) = acc_link_auth_by_id.get(est_acc_id) else {
                    continue;
                };
                let (resolved_pkt, _) = build_canonical_route_review_packet_and_digest(
                    obj_id,
                    &effective_contract_digest,
                    route_id,
                    route,
                    |oid| {
                        subject_index
                            .ob_by_id
                            .get(oid)
                            .and_then(|o| o.get("claim"))
                            .map(compute_claim_identity)
                            .transpose()
                    },
                )?;
                (aid, iid, resolved_pkt)
            } else {
                continue;
            };
            verify_target_result_approval_postdates_store_adverse_reviews_cached(
                &TargetResultChronologyCheckRequest {
                    snap: dest_snap,
                    artifacts,
                    review_index,
                    obj_id,
                    contract_digest: &effective_contract_digest,
                    target_id: route_id,
                    packet_sha256: &pkt_sha,
                    approving_assignment_id: asg_id,
                    approving_inv_id: inv_id,
                    context_label: &format!("proposed route '{route_id}'"),
                    err_prefix: "native_route_review_superseded",
                },
                &mut shared_chronology_memo,
            )?;
        }
    }
    Ok(())
}

pub(crate) fn validate_native_attempt_delivery_event_and_omissions(
    snap: &StoreSnapshot,
    artifacts_opt: Option<&ArtifactStore>,
    native_key_opt: Option<&str>,
    native: &Value,
    is_v2: bool,
) -> CoreResult<()> {
    let _ = validate_native_attempt_delivery_event_and_omissions_with_stats(
        snap,
        artifacts_opt,
        native_key_opt,
        native,
        is_v2,
    )?;
    Ok(())
}

pub(crate) struct NativeDeliveryValidationInput<'a, 'b> {
    pub(crate) snap: &'a StoreSnapshot,
    pub(crate) artifacts_opt: Option<&'b ArtifactStore>,
    pub(crate) native_key_opt: Option<&'b str>,
    pub(crate) native: &'a Value,
    pub(crate) is_v2: bool,
    pub(crate) shared_subject_index: Option<&'b DeliveredNativeIndexes<'a>>,
}

pub fn validate_native_attempt_delivery_event_and_omissions_with_stats(
    snap: &StoreSnapshot,
    artifacts_opt: Option<&ArtifactStore>,
    native_key_opt: Option<&str>,
    native: &Value,
    is_v2: bool,
) -> CoreResult<LifecycleValidationStats> {
    let mut local_review_index = None;
    validate_native_attempt_delivery_event_and_omissions_with_shared_indexes(
        NativeDeliveryValidationInput {
            snap,
            artifacts_opt,
            native_key_opt,
            native,
            is_v2,
            shared_subject_index: None,
        },
        &mut local_review_index,
        None,
    )
}

pub(crate) fn validate_native_attempt_delivery_event_and_omissions_with_shared_indexes<'a, 'b>(
    input: NativeDeliveryValidationInput<'a, 'b>,
    shared_review_index: &mut Option<crate::review::ReviewSnapshotIndex<'a>>,
    shared_chronology_memo: Option<&mut PinnedChronologyMemo>,
) -> CoreResult<LifecycleValidationStats> {
    let snap = input.snap;
    let artifacts_opt = input.artifacts_opt;
    let native_key_opt = input.native_key_opt;
    let native = input.native;
    let is_v2 = input.is_v2;
    let shared_subject_index = input.shared_subject_index;
    let (att_root, obj_id) = if is_v2 {
        extract_required_v2_native_identity(native)?
    } else {
        (
            native
                .get("attack_root")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or(""),
            native
                .get("objective_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or(""),
        )
    };
    let valid_hex_key = native_key_opt.filter(|k| is_canonical_sha256_hex(k));
    if is_v2 && valid_hex_key.is_none() {
        return Err(CoreError::Validation(format!(
            "native_attempt_digest_mismatch: v2 native_attempt requires a 64-character canonical lowercase hex SHA-256 store key, got {:?}",
            native_key_opt
        )));
    }
    if let Some(expected_dig) = valid_hex_key
        && let Some(mut body_obj) = native.as_object().cloned()
    {
        body_obj.remove("provenance");
        body_obj.remove("recorded_at");
        body_obj.remove("recorded_revision");
        let actual_dig = compute_canonical_digest(&Value::Object(body_obj))?;
        if actual_dig != expected_dig {
            return Err(CoreError::Validation(format!(
                "native_attempt_digest_mismatch: stored native_attempt body digest '{actual_dig}' disagrees with store key '{expected_dig}'"
            )));
        }
        // P0-1 / P0-2: Bind the delivered native summary to the latest committed
        // `native_math.deliver_attempt` event for `(attack_root, objective_id)` whenever the
        // store holds any controller delivery event for this objective.
        if !att_root.is_empty() && !obj_id.is_empty() {
            let latest_delivery_digest = snap.events.iter().rev().find_map(|ev| {
                if ev.operation != "native_math.deliver_attempt" {
                    return None;
                }
                for ch in &ev.changes {
                    if ch.kind == "native_attempt_current"
                        && ch.value.get("attack_root").and_then(Value::as_str) == Some(att_root)
                        && ch.value.get("objective_id").and_then(Value::as_str) == Some(obj_id)
                    {
                        return ch
                            .value
                            .get("native_attempt_digest")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty());
                    }
                }
                None
            });
            if let Some(committed_dig) = latest_delivery_digest
                && committed_dig != expected_dig
            {
                return Err(CoreError::Validation(format!(
                    "native_attempt_delivery_event_mismatch: native_attempt digest '{expected_dig}' disagrees with latest committed native_math.deliver_attempt event digest '{committed_dig}'"
                )));
            }
        }
    }
    if !is_v2 {
        return Ok(LifecycleValidationStats::default());
    }
    validate_v2_native_attempt_links_and_lifecycles(
        V2LifecycleValidationInput {
            snap,
            artifacts_opt,
            native,
            att_root,
            obj_id,
            overlay_opt: None,
            shared_subject_index,
        },
        shared_review_index,
        shared_chronology_memo,
    )
}

struct V2LifecycleValidationInput<'a, 'b> {
    snap: &'a StoreSnapshot,
    artifacts_opt: Option<&'b ArtifactStore>,
    native: &'a Value,
    att_root: &'b str,
    obj_id: &'b str,
    overlay_opt: Option<&'b ProposedLifecycleOverlay<'b>>,
    shared_subject_index: Option<&'b DeliveredNativeIndexes<'a>>,
}

fn validate_v2_native_attempt_links_and_lifecycles<'a, 'b>(
    input: V2LifecycleValidationInput<'a, 'b>,
    shared_review_index: &mut Option<crate::review::ReviewSnapshotIndex<'a>>,
    mut shared_chronology_memo: Option<&mut PinnedChronologyMemo>,
) -> CoreResult<LifecycleValidationStats> {
    let snap = input.snap;
    let artifacts_opt = input.artifacts_opt;
    let native = input.native;
    let att_root = input.att_root;
    let obj_id = input.obj_id;
    let overlay_opt = input.overlay_opt;
    let acceptances = native
        .get("acceptances")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let present_acc_by_id: BTreeMap<&str, &Value> = acceptances
        .iter()
        .filter_map(|a| {
            a.get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|id| (id, a))
        })
        .collect();
    let mut owned_subject_index: Option<DeliveredNativeIndexes<'a>> = None;
    let mut historical_acc_by_id: BTreeMap<&str, &Value> = BTreeMap::new();
    // Round 27 P1-3: Validate any unmigrated historical v1 acceptances preserved in
    // `historical_acceptances` so they can reconcile historical v1 terminal lifecycles under
    // `StrictV2` without allowing v2 acceptances to hide there or gain witness eligibility.
    if let Some(raw_hist) = native
        .get("historical_acceptances")
        .filter(|v| !v.is_null())
    {
        let hist_arr = raw_hist.as_array().ok_or_else(|| {
            CoreError::Validation(
                "native_attempt_historical_v2_refused: historical_acceptances must be an array"
                    .into(),
            )
        })?;
        let subject_idx = if let Some(pre) = input.shared_subject_index {
            pre
        } else {
            owned_subject_index
                .get_or_insert_with(|| DeliveredNativeIndexes::build_from_native(native))
        };
        for h in hist_arr {
            let hid = h
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    CoreError::Validation(
                        "native_attempt_historical_v2_refused: historical_acceptances entry is missing id"
                            .into(),
                    )
                })?;
            if present_acc_by_id.contains_key(hid) || historical_acc_by_id.contains_key(hid) {
                return Err(CoreError::Validation(format!(
                    "native_attempt_historical_v2_refused: duplicate acceptance id '{hid}' in historical_acceptances"
                )));
            }
            if h.get("acceptance_policy_version").and_then(Value::as_u64) != Some(1) {
                return Err(CoreError::Validation(format!(
                    "native_attempt_historical_v2_refused: historical_acceptances entry '{hid}' must have acceptance_policy_version == 1"
                )));
            }
            if h.get("witness_eligible").and_then(Value::as_bool) != Some(false) {
                return Err(CoreError::Validation(format!(
                    "native_attempt_historical_v2_refused: historical_acceptances entry '{hid}' must have witness_eligible == false"
                )));
            }
            if h.get("result_candidate_digest")
                .is_some_and(|v| !v.is_null())
            {
                return Err(CoreError::Validation(format!(
                    "native_attempt_historical_v2_refused: historical_acceptances entry '{hid}' cannot carry v2 result_candidate_digest"
                )));
            }
            let h_ckpt_id = h
                .get("checkpoint_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    CoreError::Validation(format!(
                        "native_attempt_historical_v2_refused: historical_acceptances entry '{hid}' missing checkpoint_id"
                    ))
                })?;
            let h_ckpt = subject_idx.ckpt_by_id.get(h_ckpt_id).copied().ok_or_else(|| {
                CoreError::Validation(format!(
                    "native_attempt_historical_v2_refused: historical_acceptances entry '{hid}' references missing checkpoint '{h_ckpt_id}'"
                ))
            })?;
            if h_ckpt.get("result_candidate").is_some_and(Value::is_object) {
                return Err(CoreError::Validation(format!(
                    "native_attempt_historical_v2_refused: historical_acceptances entry '{hid}' references v2 checkpoint '{h_ckpt_id}' with result_candidate"
                )));
            }
            historical_acc_by_id.insert(hid, h);
        }
    }
    let mut authenticated_links_by_id: BTreeMap<&str, &Value> = BTreeMap::new();
    let mut all_links: Vec<&Value> = Vec::new();
    if let Some(acc_links) = snap.records.get("native_acceptance_review") {
        for stored in acc_links.values() {
            all_links.push(&stored.value);
        }
    }
    if let Some(ov) = overlay_opt {
        for (k, v) in ov.new_links_by_key {
            if snap.get_record("native_acceptance_review", k).is_none() {
                all_links.push(v);
            }
        }
    }
    for link in all_links {
        if link.get("attack_root").and_then(Value::as_str) != Some(att_root)
            || link.get("objective_id").and_then(Value::as_str) != Some(obj_id)
        {
            continue;
        }
        let link_acc_policy_ver = link
            .pointer("/review/acceptance_policy_version")
            .and_then(Value::as_u64);
        let is_v2_link = link
            .pointer("/review/strict_envelope")
            .and_then(Value::as_bool)
            == Some(true)
            || link_acc_policy_ver.is_some_and(|v| v >= 2)
            || (link_acc_policy_ver.is_none()
                && link
                    .pointer("/review/summary_policy_version")
                    .and_then(Value::as_u64)
                    .is_some_and(|v| v >= 2));
        if !is_v2_link {
            continue;
        }
        let link_acc_id = link
            .get("acceptance_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CoreError::Validation(
                    "native_review_link_invalid: v2 native_acceptance_review record is missing acceptance_id"
                        .into(),
                )
            })?;
        let Some(acc) = present_acc_by_id.get(link_acc_id).copied() else {
            return Err(CoreError::Validation(format!(
                "native_attempt_acceptance_omitted: previously delivered acceptance '{link_acc_id}' in native_acceptance_review is missing from native_attempt.acceptances"
            )));
        };
        let acc_status = acc
            .get("status")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let link_dig = link
            .get("delivered_acceptance_digest")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "native_review_acceptance_digest_missing: v2 native_acceptance_review link for acceptance '{link_acc_id}' is missing delivered_acceptance_digest"
                ))
            })?;
        let expected_proj_dig = if acc_status == ACCEPTED_STATUS_VALUE {
            crate::math_search::compute_delivered_acceptance_canonical_digest(acc)?
        } else {
            crate::math_search::compute_delivered_acceptance_as_accepted_digest(acc)?
        };
        if link_dig != expected_proj_dig {
            return Err(CoreError::Validation(format!(
                "native_review_acceptance_digest_mismatch: delivered acceptance '{link_acc_id}' canonical mathematical projection digest '{expected_proj_dig}' disagrees with native_acceptance_review digest '{link_dig}'"
            )));
        }
        authenticated_links_by_id.insert(link_acc_id, link);
    }
    let dest_terminal_lcs: Vec<&Value> = snap
        .records
        .get("native_acceptance_lifecycle")
        .into_iter()
        .flat_map(BTreeMap::values)
        .map(|s| &s.value)
        .filter(|ex_lc| {
            ex_lc.get("attack_root").and_then(Value::as_str) == Some(att_root)
                && ex_lc.get("objective_id").and_then(Value::as_str) == Some(obj_id)
                && matches!(
                    ex_lc.get("status").and_then(Value::as_str).map(str::trim),
                    Some("superseded" | "invalidated")
                )
        })
        .collect();
    let has_dest_adverse_lcs = dest_terminal_lcs.iter().any(|ex_lc| {
        matches!(
            ex_lc.get("reason").and_then(Value::as_str).map(str::trim),
            Some("adverse_review_supersession" | "route_adverse_review_supersession")
        )
    });
    let has_non_accepted = acceptances.iter().any(|acc| {
        acc.get("status").and_then(Value::as_str).map(str::trim) != Some(ACCEPTED_STATUS_VALUE)
    });
    let mut cache = LifecycleValidationCache::new();
    let mut authed_adv_pairs: BTreeSet<(String, String)> = BTreeSet::new();
    let mut accepted_by_ckpt: BTreeMap<&str, Vec<(&str, &Value)>> = BTreeMap::new();
    let mut accepted_by_route: BTreeMap<&str, Vec<(&str, &Value)>> = BTreeMap::new();
    let mut cached_contract_digest: Option<String> = None;
    // Round 26 P1-4, Round 28 P1-4 & Round 33 P1-3: Centralize ONE snapshot-index budget, ONE
    // review index, ONE subject index, ONE event index, and ONE shared `PinnedChronologyMemo`
    // (resolved packet index + aggregate budget + latest adverse cache) across BOTH lifecycle
    // validation and downstream parent route chronology validation.
    let mut index_budget =
        crate::math_search::WitnessWorkBudget::new(MAX_SNAPSHOT_INDEX_SCAN_UNITS);
    let mut review_index_charged = false;
    if let Some(memo) = shared_chronology_memo.as_deref_mut() {
        cache.resolved_packet_index = memo.resolved_packet_index.take();
        cache.latest_adverse_by_ckpt = std::mem::take(&mut memo.latest_adverse_by_ckpt);
        cache.budget = memo.budget.clone();
        index_budget = memo.index_budget.clone();
        review_index_charged = memo.review_index_charged;
    }
    let mut event_indexes_opt: Option<LifecycleStoreEventIndexes<'a>> = None;
    let ensure_event_indexes = |ev_slot: &mut Option<LifecycleStoreEventIndexes<'a>>,
                                idx_budget: &mut crate::math_search::WitnessWorkBudget,
                                stats: &mut LifecycleValidationStats|
     -> CoreResult<()> {
        if ev_slot.is_none() {
            let built = index_lifecycle_store_events(snap, idx_budget, stats)?;
            if let Some(ov) = overlay_opt {
                let projected_event_units = 1usize.saturating_add(ov.projected_tx_changes);
                idx_budget.charge(
                    projected_event_units,
                    "native_attempt_lifecycle_resource_limit",
                )?;
                stats.lifecycle_event_scans += projected_event_units;
            }
            *ev_slot = Some(built);
        }
        Ok(())
    };
    if has_non_accepted {
        let contract_obj = native
            .get("contract")
            .filter(|v| v.is_object())
            .ok_or_else(|| {
                CoreError::Validation(
                    "native_attempt_acceptance_status_unauthenticated: v2 native_attempt missing contract object"
                        .into(),
                )
            })?;
        let native_contract_digest = compute_canonical_digest(contract_obj)?;
        let _checkpoints_arr = native
            .get("checkpoints")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                CoreError::Validation(
                    "native_attempt_acceptance_status_unauthenticated: v2 native_attempt missing checkpoints array"
                        .into(),
                )
            })?;
        let subject_index = if let Some(pre) = input.shared_subject_index {
            pre
        } else {
            owned_subject_index
                .get_or_insert_with(|| DeliveredNativeIndexes::build_from_native(native))
        };
        ensure_event_indexes(&mut event_indexes_opt, &mut index_budget, &mut cache.stats)?;
        let event_indexes = event_indexes_opt
            .as_ref()
            .ok_or_else(|| CoreError::Validation("missing lifecycle event index".into()))?;
        let review_index = shared_review_index
            .get_or_insert_with(|| crate::review::ReviewSnapshotIndex::build_from_snapshot(snap));
        if !review_index_charged {
            review_index_charged = true;
            cache.stats.review_record_scans += review_index.indexed_record_count;
            if review_index.indexed_record_count > 0 {
                index_budget.charge(
                    review_index.indexed_record_count,
                    "native_attempt_lifecycle_resource_limit",
                )?;
            }
        }
        let lc_ctx = LifecycleTransitionContext {
            snap,
            artifacts_opt,
            native,
            att_root,
            obj_id,
            native_contract_digest: &native_contract_digest,
            subject_index,
            acc_by_id: &present_acc_by_id,
            authenticated_links_by_id: &authenticated_links_by_id,
            attempt_event_rev_by_id: &event_indexes.attempt_event_rev_by_id,
            committed_controller_invs_by_key: &event_indexes.committed_controller_invs_by_key,
            review_index,
            overlay_opt,
        };
        let mut non_accepted_ids: Vec<&str> = Vec::new();
        for acc in acceptances {
            let status = acc
                .get("status")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if status == ACCEPTED_STATUS_VALUE {
                continue;
            }
            let acc_id = acc
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    CoreError::Validation(
                        "native_attempt_acceptance_status_unauthenticated: non-accepted entry in v2 native_attempt is missing id"
                            .into(),
                    )
                })?;
            non_accepted_ids.push(acc_id);
            let current_deliv_dig =
                crate::math_search::compute_delivered_acceptance_canonical_digest(acc)?;
            validate_native_acceptance_lifecycle_transition(
                &lc_ctx,
                &mut cache,
                acc_id,
                acc,
                &current_deliv_dig,
            )?;
        }

        // Round 25 P0-1: Enforce consistent transitive supersession across the full affected
        // acceptance set and reverse-dependency closure so selective suppression of one branch
        // (e.g., marking a counterexample superseded while keeping its shared dependency or a
        // competing proof accepted) fails closed, while genuine later re-approvals (distinct
        // acceptance ID with `orig_order_rev > adv_order_rev` not depending on superseded entries)
        // remain permitted.
        let mut rev_deps: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for acc in acceptances {
            cache
                .budget
                .charge(1, "native_attempt_lifecycle_resource_limit")?;
            let Some(aid) = acc
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let status = acc
                .get("status")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if status == ACCEPTED_STATUS_VALUE
                && let Some(cid) = acc
                    .get("checkpoint_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            {
                accepted_by_ckpt.entry(cid).or_default().push((aid, acc));
                if acc.get("outcome").and_then(Value::as_str) == Some("reduction")
                    && let Some(rid) = acc
                        .get("route_id")
                        .and_then(Value::as_str)
                        .or_else(|| {
                            subject_index
                                .ckpt_by_id
                                .get(cid)
                                .and_then(|c| c.get("route_id"))
                                .and_then(Value::as_str)
                        })
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                {
                    accepted_by_route.entry(rid).or_default().push((aid, acc));
                }
            }
            let deps =
                extract_sorted_string_list(acc.get("dependency_ids"), "acceptance.dependency_ids")?;
            for dep in deps {
                cache
                    .budget
                    .charge(1, "native_attempt_lifecycle_resource_limit")?;
                if let Some((&dep_str, _)) = present_acc_by_id.get_key_value(dep.as_str()) {
                    rev_deps.entry(dep_str).or_default().push(aid);
                }
            }
        }
        let mut checked_adv_ckpts: BTreeSet<(String, u64)> = BTreeSet::new();
        let mut cascade_queue: std::collections::VecDeque<&str> = std::collections::VecDeque::new();
        let mut cascade_seen: BTreeSet<&str> = BTreeSet::new();
        for &na_id in &non_accepted_ids {
            if cascade_seen.insert(na_id) {
                cascade_queue.push_back(na_id);
            }
        }
        let adverse_causes = std::mem::take(&mut cache.adverse_causes);
        for (causal_acc_id, adv_ckpt_id, adv_order_rev) in &adverse_causes {
            if let Some(causal_acc) = present_acc_by_id.get(causal_acc_id.as_str()).copied() {
                let c_status = causal_acc
                    .get("status")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                if c_status == ACCEPTED_STATUS_VALUE {
                    return Err(CoreError::Validation(format!(
                        "native_attempt_selective_supersession_refused: causal acceptance '{causal_acc_id}' on adversely reviewed checkpoint '{adv_ckpt_id}' cannot remain accepted"
                    )));
                }
                if let Some((&causal_str, _)) =
                    present_acc_by_id.get_key_value(causal_acc_id.as_str())
                    && cascade_seen.insert(causal_str)
                {
                    cascade_queue.push_back(causal_str);
                }
            }
            if checked_adv_ckpts.insert((adv_ckpt_id.clone(), *adv_order_rev))
                && let Some(surviving_on_ckpt) = accepted_by_ckpt.get(adv_ckpt_id.as_str())
            {
                for &(surv_id, surv_acc) in surviving_on_ckpt {
                    cache
                        .budget
                        .charge(1, "native_attempt_lifecycle_resource_limit")?;
                    let surv_orig = verify_causal_acceptance_subject_binding_cached(
                        &lc_ctx, &mut cache, surv_id, surv_acc,
                    )
                    .map_err(|e| {
                        CoreError::Validation(format!(
                            "native_attempt_selective_supersession_refused: surviving accepted '{surv_id}' on adversely reviewed checkpoint '{adv_ckpt_id}' failed post-adverse re-approval authentication: {e}"
                        ))
                    })?;
                    if surv_orig.orig_order_rev <= *adv_order_rev {
                        return Err(CoreError::Validation(format!(
                            "native_attempt_selective_supersession_refused: surviving acceptance '{surv_id}' (rev={}) on checkpoint '{adv_ckpt_id}' predates adverse review (rev={adv_order_rev}) and cannot remain accepted",
                            surv_orig.orig_order_rev
                        )));
                    }
                }
            }
        }
        let mut checked_adv_routes: BTreeSet<(String, u64)> = BTreeSet::new();
        let route_adverse_causes = std::mem::take(&mut cache.route_adverse_causes);
        for (causal_acc_id, adv_route_id, adv_order_rev) in &route_adverse_causes {
            if let Some(causal_acc) = present_acc_by_id.get(causal_acc_id.as_str()).copied() {
                let c_status = causal_acc
                    .get("status")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                if c_status == ACCEPTED_STATUS_VALUE {
                    return Err(CoreError::Validation(format!(
                        "native_attempt_selective_supersession_refused: causal reduction acceptance '{causal_acc_id}' on adversely reviewed route '{adv_route_id}' cannot remain accepted"
                    )));
                }
                if let Some((&causal_str, _)) =
                    present_acc_by_id.get_key_value(causal_acc_id.as_str())
                    && cascade_seen.insert(causal_str)
                {
                    cascade_queue.push_back(causal_str);
                }
            }
            if checked_adv_routes.insert((adv_route_id.clone(), *adv_order_rev))
                && let Some(surviving_on_route) = accepted_by_route.get(adv_route_id.as_str())
            {
                for &(surv_id, surv_acc) in surviving_on_route {
                    cache
                        .budget
                        .charge(1, "native_attempt_lifecycle_resource_limit")?;
                    let surv_orig = verify_causal_acceptance_subject_binding_cached(
                        &lc_ctx, &mut cache, surv_id, surv_acc,
                    )
                    .map_err(|e| {
                        CoreError::Validation(format!(
                            "native_attempt_selective_supersession_refused: surviving accepted reduction '{surv_id}' on adversely reviewed route '{adv_route_id}' failed post-adverse re-approval authentication: {e}"
                        ))
                    })?;
                    if surv_orig.orig_order_rev <= *adv_order_rev {
                        return Err(CoreError::Validation(format!(
                            "native_attempt_selective_supersession_refused: surviving reduction acceptance '{surv_id}' (rev={}) on route '{adv_route_id}' predates route adverse review (rev={adv_order_rev}) and cannot remain accepted",
                            surv_orig.orig_order_rev
                        )));
                    }
                }
            }
        }
        while let Some(cur_id) = cascade_queue.pop_front() {
            cache
                .budget
                .charge(1, "native_attempt_lifecycle_resource_limit")?;
            if let Some(dependents) = rev_deps.get(cur_id) {
                for &dep_id in dependents {
                    cache
                        .budget
                        .charge(1, "native_attempt_lifecycle_resource_limit")?;
                    if let Some(dep_acc) = present_acc_by_id.get(dep_id).copied()
                        && dep_acc.get("status").and_then(Value::as_str).map(str::trim)
                            == Some(ACCEPTED_STATUS_VALUE)
                    {
                        return Err(CoreError::Validation(format!(
                            "native_attempt_selective_supersession_refused: acceptance '{dep_id}' depends on non-accepted acceptance '{cur_id}' and cannot remain accepted"
                        )));
                    }
                    if cascade_seen.insert(dep_id) {
                        cascade_queue.push_back(dep_id);
                    }
                }
            }
        }
        authed_adv_pairs.extend(
            cache
                .verified_adv
                .keys()
                .map(|(asg_id, ckpt_id, _, _)| (asg_id.clone(), ckpt_id.clone())),
        );
        cached_contract_digest = Some(native_contract_digest);
    }
    // Round 26 P0-1 & Round 27 P1-3: Unconditionally enforce terminal destination lifecycle
    // immutability by logical acceptance identity across all destination
    // `native_acceptance_lifecycle` records, refusing omission, restoration as `accepted`,
    // terminal-status substitution (e.g., `superseded` -> `invalidated`), and delivered acceptance
    // digest drift, while reconciling positively identified historical v1 entries preserved in
    // `historical_acceptances` under `StrictV2`.
    for &ex_lc in &dest_terminal_lcs {
        let ex_status = ex_lc
            .get("status")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let Some(ex_acc_id) = ex_lc
            .get("acceptance_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Err(CoreError::Validation(
                "native_attempt_lifecycle_invalid: destination native_acceptance_lifecycle record is missing acceptance_id"
                    .into(),
            ));
        };
        let is_strict_v2_lc = ex_lc
            .pointer("/adverse_review/strict_envelope")
            .and_then(Value::as_bool)
            == Some(true)
            || authenticated_links_by_id.contains_key(ex_acc_id);
        let Some(cur_acc) = present_acc_by_id.get(ex_acc_id).copied().or_else(|| {
            (!is_strict_v2_lc)
                .then(|| historical_acc_by_id.get(ex_acc_id).copied())
                .flatten()
        }) else {
            return Err(CoreError::Validation(format!(
                "native_attempt_acceptance_omitted: previously {ex_status} acceptance '{ex_acc_id}' in native_acceptance_lifecycle is missing from native_attempt.acceptances"
            )));
        };
        let cur_status = cur_acc
            .get("status")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if cur_status == ACCEPTED_STATUS_VALUE {
            return Err(CoreError::Validation(format!(
                "native_attempt_superseded_acceptance_resurrected: acceptance '{ex_acc_id}' already has terminal lifecycle status '{ex_status}' in destination store and cannot be restored as accepted"
            )));
        }
        if cur_status != ex_status {
            return Err(CoreError::Validation(format!(
                "native_attempt_lifecycle_conflict: acceptance '{ex_acc_id}' already has immutable terminal status '{ex_status}' in destination store and cannot transition to '{cur_status}'"
            )));
        }
        if let Some(ex_deliv_dig) = ex_lc
            .get("delivered_acceptance_digest")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let cur_deliv_dig =
                crate::math_search::compute_delivered_acceptance_canonical_digest(cur_acc)?;
            if cur_deliv_dig != ex_deliv_dig {
                return Err(CoreError::Validation(format!(
                    "native_attempt_lifecycle_conflict: acceptance '{ex_acc_id}' delivered digest '{cur_deliv_dig}' disagrees with immutable destination terminal lifecycle digest '{ex_deliv_dig}'"
                )));
            }
        }
    }
    if !has_non_accepted {
        let route_subj_idx = if has_dest_adverse_lcs {
            Some(if let Some(pre) = input.shared_subject_index {
                pre
            } else {
                owned_subject_index
                    .get_or_insert_with(|| DeliveredNativeIndexes::build_from_native(native))
            })
        } else {
            None
        };
        for acc in acceptances {
            let status = acc
                .get("status")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if status == ACCEPTED_STATUS_VALUE
                && let Some(aid) = acc
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                && let Some(cid) = acc
                    .get("checkpoint_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            {
                accepted_by_ckpt.entry(cid).or_default().push((aid, acc));
                if acc.get("outcome").and_then(Value::as_str) == Some("reduction")
                    && let Some(rid) = acc
                        .get("route_id")
                        .and_then(Value::as_str)
                        .or_else(|| {
                            route_subj_idx
                                .and_then(|sidx| sidx.ckpt_by_id.get(cid))
                                .and_then(|c| c.get("route_id"))
                                .and_then(Value::as_str)
                        })
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                {
                    accepted_by_route.entry(rid).or_default().push((aid, acc));
                }
            }
        }
    }
    // Round 26 P0-1, Round 27 P0-1, Round 28 P0-1/P1-1/P1-2/P1-4/P2-1:
    // Preserve authenticated destination adverse-review constraints AND checkpoint-level store
    // adverse-review chronology independently of acceptance lifecycle transitions. Authenticate
    // candidate store adverse reviews AT MOST ONCE per `(ckpt_id, ckpt_sha)` BEFORE requiring
    // event-index construction or original-acceptance authentication so pending or benign secondary
    // assignments never break historical v1 closures and repeated acceptances on one checkpoint
    // share one cached adverse revision and one projected snapshot-index budget.
    if has_dest_adverse_lcs || (!accepted_by_ckpt.is_empty() && artifacts_opt.is_some()) {
        let Some(art_store) = artifacts_opt else {
            return Err(CoreError::Validation(
                "native_attempt_acceptance_status_unauthenticated: destination adverse_review lifecycle verification requires artifact store"
                    .into(),
            ));
        };
        let native_contract_digest = match cached_contract_digest {
            Some(d) => d,
            None => {
                let contract_obj = native
                    .get("contract")
                    .filter(|v| v.is_object())
                    .ok_or_else(|| {
                        CoreError::Validation(
                            "native_attempt_acceptance_status_unauthenticated: v2 native_attempt missing contract object"
                                .into(),
                        )
                    })?;
                compute_canonical_digest(contract_obj)?
            }
        };
        let review_index: &crate::review::ReviewSnapshotIndex<'a> = shared_review_index
            .get_or_insert_with(|| crate::review::ReviewSnapshotIndex::build_from_snapshot(snap));
        if !review_index_charged {
            review_index_charged = true;
            cache.stats.review_record_scans += review_index.indexed_record_count;
            if review_index.indexed_record_count > 0 {
                index_budget.charge(
                    review_index.indexed_record_count,
                    "native_attempt_lifecycle_resource_limit",
                )?;
            }
        }
        let subject_index: &DeliveredNativeIndexes<'a> =
            if let Some(pre) = input.shared_subject_index {
                pre
            } else {
                owned_subject_index
                    .get_or_insert_with(|| DeliveredNativeIndexes::build_from_native(native))
            };

        // Phase A: Discover and authenticate store-level checkpoint adverse reviews ONCE per
        // unique `(cid, ckpt_sha)` before authenticating any original acceptance or building the
        // lifecycle event index.
        let mut ckpt_adverse_invs: Vec<PendingCkptAdverseInvs<'_>> = Vec::new();
        for (&cid, acc_list) in &accepted_by_ckpt {
            let ckpt_sha_opt = subject_index
                .ckpt_by_id
                .get(cid)
                .and_then(|c| c.get("checkpoint_sha256"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    acc_list.iter().find_map(|(_, acc)| {
                        acc.get("checkpoint_sha256")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    })
                });
            let Some(ckpt_sha) = ckpt_sha_opt else {
                continue;
            };
            let ckpt_cache_key = (
                obj_id.to_string(),
                native_contract_digest.clone(),
                cid.to_string(),
                ckpt_sha.to_string(),
            );
            if cache.latest_adverse_by_ckpt.contains_key(&ckpt_cache_key) {
                continue;
            }
            let authed_invs = {
                let mut scan_state = ChronologyScanState {
                    resolved_index: &mut cache.resolved_packet_index,
                    budget: &mut cache.budget,
                    candidate_scans: &mut cache.stats.chronology_candidate_scans,
                    adv_auth_calls: &mut cache.stats.chronology_adv_auth_calls,
                    review_record_scans: &mut cache.stats.review_record_scans,
                    scope_resolutions: &mut cache.stats.chronology_scope_resolutions,
                    scope_index_membership_checks: &mut cache
                        .stats
                        .chronology_scope_index_membership_checks,
                };
                collect_authenticated_checkpoint_adverse_invocations(
                    &CheckpointAdverseScanInput {
                        snap,
                        artifacts: art_store,
                        review_index,
                        obj_id,
                        contract_digest: &native_contract_digest,
                        ckpt_id: cid,
                        ckpt_sha,
                        err_prefix: "native_attempt_selective_supersession_refused",
                    },
                    &mut scan_state,
                )?
            };
            if authed_invs.is_empty() {
                cache.latest_adverse_by_ckpt.insert(ckpt_cache_key, None);
            } else {
                ckpt_adverse_invs.push(PendingCkptAdverseInvs {
                    cid,
                    ckpt_sha: ckpt_sha.to_string(),
                    invs: authed_invs,
                });
            }
        }

        if has_dest_adverse_lcs || !ckpt_adverse_invs.is_empty() {
            ensure_event_indexes(&mut event_indexes_opt, &mut index_budget, &mut cache.stats)?;
            let event_indexes = event_indexes_opt
                .as_ref()
                .ok_or_else(|| CoreError::Validation("missing lifecycle event index".into()))?;
            let lc_ctx = LifecycleTransitionContext {
                snap,
                artifacts_opt,
                native,
                att_root,
                obj_id,
                native_contract_digest: &native_contract_digest,
                subject_index,
                acc_by_id: &present_acc_by_id,
                authenticated_links_by_id: &authenticated_links_by_id,
                attempt_event_rev_by_id: &event_indexes.attempt_event_rev_by_id,
                committed_controller_invs_by_key: &event_indexes.committed_controller_invs_by_key,
                review_index,
                overlay_opt,
            };
            if has_dest_adverse_lcs {
                let auth_ctx = DestAdverseAuthContext {
                    snap,
                    art_store,
                    review_index,
                    attempt_event_rev_by_id: EventRevMapRef::Borrowed(
                        &event_indexes.attempt_event_rev_by_id,
                    ),
                    obj_id,
                    expected_contract_digest: &native_contract_digest,
                };
                let mut dest_adv_ckpt_revs: BTreeMap<String, u64> = BTreeMap::new();
                let mut dest_adv_route_revs: BTreeMap<String, u64> = BTreeMap::new();
                for &ex_lc in &dest_terminal_lcs {
                    if !matches!(
                        ex_lc.get("reason").and_then(Value::as_str).map(str::trim),
                        Some("adverse_review_supersession" | "route_adverse_review_supersession")
                    ) {
                        continue;
                    }
                    if let Some((adv_target, adv_order_rev)) =
                        authenticate_destination_adverse_lifecycle_record(
                            &auth_ctx,
                            ex_lc,
                            &mut authed_adv_pairs,
                        )?
                    {
                        match adv_target {
                            DestAdverseLifecycleTarget::Checkpoint(adv_ckpt_id) => {
                                let entry = dest_adv_ckpt_revs.entry(adv_ckpt_id).or_insert(0);
                                if adv_order_rev > *entry {
                                    *entry = adv_order_rev;
                                }
                            }
                            DestAdverseLifecycleTarget::Route(adv_route_id) => {
                                let entry = dest_adv_route_revs.entry(adv_route_id).or_insert(0);
                                if adv_order_rev > *entry {
                                    *entry = adv_order_rev;
                                }
                            }
                        }
                    }
                }
                for (adv_ckpt_id, adv_order_rev) in dest_adv_ckpt_revs {
                    if let Some(surviving_on_ckpt) = accepted_by_ckpt.get(adv_ckpt_id.as_str()) {
                        for &(surv_id, surv_acc) in surviving_on_ckpt {
                            cache
                                .budget
                                .charge(1, "native_attempt_lifecycle_resource_limit")?;
                            let surv_orig = verify_causal_acceptance_subject_binding_cached(
                                &lc_ctx, &mut cache, surv_id, surv_acc,
                            )
                            .map_err(|e| {
                                CoreError::Validation(format!(
                                    "native_attempt_selective_supersession_refused: surviving accepted '{surv_id}' on adversely reviewed checkpoint '{adv_ckpt_id}' failed post-adverse re-approval authentication: {e}"
                                ))
                            })?;
                            if surv_orig.orig_order_rev <= adv_order_rev {
                                return Err(CoreError::Validation(format!(
                                    "native_attempt_selective_supersession_refused: surviving acceptance '{surv_id}' (rev={}) on checkpoint '{adv_ckpt_id}' predates destination adverse review (rev={adv_order_rev}) and cannot remain accepted",
                                    surv_orig.orig_order_rev
                                )));
                            }
                        }
                    }
                }
                for (adv_route_id, adv_order_rev) in dest_adv_route_revs {
                    if let Some(surviving_on_route) = accepted_by_route.get(adv_route_id.as_str()) {
                        for &(surv_id, surv_acc) in surviving_on_route {
                            cache
                                .budget
                                .charge(1, "native_attempt_lifecycle_resource_limit")?;
                            let surv_orig = verify_causal_acceptance_subject_binding_cached(
                                &lc_ctx, &mut cache, surv_id, surv_acc,
                            )
                            .map_err(|e| {
                                CoreError::Validation(format!(
                                    "native_attempt_selective_supersession_refused: surviving accepted reduction '{surv_id}' on adversely reviewed route '{adv_route_id}' failed post-adverse re-approval authentication: {e}"
                                ))
                            })?;
                            if surv_orig.orig_order_rev <= adv_order_rev {
                                return Err(CoreError::Validation(format!(
                                    "native_attempt_selective_supersession_refused: surviving reduction acceptance '{surv_id}' (rev={}) on route '{adv_route_id}' predates destination route adverse review (rev={adv_order_rev}) and cannot remain accepted",
                                    surv_orig.orig_order_rev
                                )));
                            }
                        }
                    }
                }
            }
            for PendingCkptAdverseInvs {
                cid,
                ckpt_sha,
                invs: authed_invs,
            } in ckpt_adverse_invs
            {
                let mut latest: Option<(String, u64)> = None;
                for (adv_asg_id, adv_inv_id, adv_rec_kind) in authed_invs {
                    let adv_order_rev = resolve_review_record_ordering_revision_from_ref(
                        snap,
                        EventRevMapRef::Borrowed(&event_indexes.attempt_event_rev_by_id),
                        adv_rec_kind.as_deref(),
                        &adv_inv_id,
                        &format!("checkpoint '{cid}' adverse review '{adv_asg_id}'"),
                    )?;
                    if latest.as_ref().is_none_or(|(_, r)| adv_order_rev > *r) {
                        latest = Some((adv_asg_id, adv_order_rev));
                    }
                }
                let ckpt_cache_key = (
                    obj_id.to_string(),
                    native_contract_digest.clone(),
                    cid.to_string(),
                    ckpt_sha,
                );
                cache
                    .latest_adverse_by_ckpt
                    .insert(ckpt_cache_key, latest.clone());
                if let Some((adv_asg_id, adv_order_rev)) = latest
                    && let Some(acc_list) = accepted_by_ckpt.get(cid)
                {
                    for &(aid, acc) in acc_list {
                        cache
                            .budget
                            .charge(1, "native_attempt_lifecycle_resource_limit")?;
                        let orig = verify_causal_acceptance_subject_binding_cached(
                            &lc_ctx, &mut cache, aid, acc,
                        )
                        .map_err(|e| {
                            CoreError::Validation(format!(
                                "native_attempt_selective_supersession_refused: accepted '{aid}' on checkpoint '{cid}' failed checkpoint chronology authentication: {e}"
                            ))
                        })?;
                        if orig.orig_order_rev <= adv_order_rev {
                            return Err(CoreError::Validation(format!(
                                "native_attempt_selective_supersession_refused: acceptance '{aid}' approval (rev={}) on checkpoint '{cid}' predates authenticated adverse review '{adv_asg_id}' (rev={adv_order_rev})",
                                orig.orig_order_rev
                            )));
                        }
                    }
                }
            }
        }
    }
    if let Some(memo) = shared_chronology_memo {
        memo.resolved_packet_index = cache.resolved_packet_index;
        memo.latest_adverse_by_ckpt = cache.latest_adverse_by_ckpt;
        memo.budget = cache.budget;
        memo.index_budget = index_budget;
        memo.review_index_charged = review_index_charged;
        if memo.attempt_event_rev_by_id.is_none()
            && let Some(ev_idx) = event_indexes_opt
        {
            memo.attempt_event_rev_by_id = Some(
                ev_idx
                    .attempt_event_rev_by_id
                    .into_iter()
                    .map(|((k, id), rev)| ((k.to_string(), id.to_string()), rev))
                    .collect(),
            );
        }
    }
    Ok(cache.stats)
}

#[derive(Clone, Copy)]
pub(crate) struct ParentReviewIndexes<'a> {
    pub(crate) review: &'a crate::review::ReviewSnapshotIndex<'a>,
    pub(crate) links: &'a NativeLinkIndex<'a>,
    pub(crate) subjects: &'a DeliveredNativeIndexes<'a>,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct ParentLinkAndReviewScanDelta {
    pub link_scans: usize,
    pub review_record_scans: usize,
    pub assignment_supersession_scans: usize,
    pub subject_record_scans: usize,
}

pub(crate) struct LiveAcceptanceReviewResult {
    pub(crate) assignment_id: String,
    pub(crate) invocation_id: String,
    pub(crate) parsed_output: Option<(serde_json::Map<String, Value>, String)>,
    pub(crate) scan_delta: ParentLinkAndReviewScanDelta,
}

pub(crate) fn validate_live_native_acceptance_review_standing_indexed(
    field_prefix: &str,
    snap: &StoreSnapshot,
    artifacts: &ArtifactStore,
    native: &Value,
    acc: &Value,
    require_cross_family: bool,
    indexes_opt: Option<ParentReviewIndexes<'_>>,
) -> CoreResult<LiveAcceptanceReviewResult> {
    let review_index_opt = indexes_opt.map(|i| i.review);
    let link_index_opt = indexes_opt.map(|i| i.links);
    let mut scan_delta = ParentLinkAndReviewScanDelta::default();
    let (matching_links, link_scans) =
        collect_native_acceptance_review_links_indexed(snap, native, acc, link_index_opt);
    scan_delta.link_scans += link_scans;
    let expected_invocation_id = acc
        .get("attestation_invocation_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let acc_id = acc
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("<unknown>");
    if matching_links.is_empty() {
        return Err(CoreError::Validation(format!(
            "native_review_link_missing: {field_prefix} delivered native acceptance '{acc_id}' has no native_acceptance_review assignment link in workspace store"
        )));
    }
    let mut assignment_ids = BTreeSet::new();
    for link in &matching_links {
        let asg_id = link
            .pointer("/review/assignment_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "native_review_link_invalid: {field_prefix} native_acceptance_review link for acceptance '{acc_id}' is missing review.assignment_id"
                ))
            })?;
        assignment_ids.insert(asg_id);
    }
    if assignment_ids.len() != 1 {
        return Err(CoreError::Validation(format!(
            "native_review_link_ambiguous: {field_prefix} native acceptance '{acc_id}' links to conflicting review assignments"
        )));
    }
    let assignment_id = assignment_ids.into_iter().next().unwrap_or("");
    if let Some(exp_asg) = acc
        .get("review_assignment_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && exp_asg != assignment_id
    {
        return Err(CoreError::Validation(format!(
            "native_review_link_mismatch: {field_prefix} native acceptance '{acc_id}' review_assignment_id '{exp_asg}' disagrees with delivery link '{assignment_id}'"
        )));
    }
    let assignment = snap
        .get_record("review_assignment", assignment_id)
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "native_review_assignment_missing: {field_prefix} native acceptance '{acc_id}' links to missing review_assignment '{assignment_id}'"
            ))
        })?;
    let (is_superseded, sup_scans) = crate::review::is_review_assignment_superseded_in_snapshot(
        snap,
        review_index_opt,
        assignment_id,
    );
    scan_delta.assignment_supersession_scans += sup_scans;
    if is_superseded {
        return Err(CoreError::Validation(format!(
            "native_review_assignment_superseded: {field_prefix} review_assignment '{assignment_id}' for native acceptance '{acc_id}' has been superseded"
        )));
    }
    let link_invocation_id = collect_unique_link_str(
        field_prefix,
        acc_id,
        &matching_links,
        "/review/invocation_id",
        "review.invocation_id",
    )?;
    let link_output_digest = collect_unique_link_str(
        field_prefix,
        acc_id,
        &matching_links,
        "/review/output_digest",
        "review.output_digest",
    )?;
    let link_reviewer_id = collect_unique_link_str(
        field_prefix,
        acc_id,
        &matching_links,
        "/review/reviewer_id",
        "review.reviewer_id",
    )?;
    let link_checkpoint_sha = collect_unique_link_str(
        field_prefix,
        acc_id,
        &matching_links,
        "/review/checkpoint_sha256",
        "review.checkpoint_sha256",
    )?;
    let link_contract_digest = collect_unique_link_str(
        field_prefix,
        acc_id,
        &matching_links,
        "/review/contract_digest",
        "review.contract_digest",
    )?;
    let link_strict_envelope = collect_unique_link_bool(
        field_prefix,
        acc_id,
        &matching_links,
        "/review/strict_envelope",
        "review.strict_envelope",
    )?;
    let link_acc_policy_ver = collect_unique_link_u64(
        field_prefix,
        acc_id,
        &matching_links,
        "/review/acceptance_policy_version",
        "review.acceptance_policy_version",
    )?;
    let link_summary_policy_ver = collect_unique_link_u64(
        field_prefix,
        acc_id,
        &matching_links,
        "/review/summary_policy_version",
        "review.summary_policy_version",
    )?;
    let link_delivered_acc_digest = collect_unique_link_str(
        field_prefix,
        acc_id,
        &matching_links,
        "/delivered_acceptance_digest",
        "delivered_acceptance_digest",
    )?;
    let acc_policy_ver = acc.get("acceptance_policy_version").and_then(Value::as_u64);
    if let (Some(l_ver), Some(a_ver)) = (link_acc_policy_ver, acc_policy_ver)
        && l_ver != a_ver
    {
        return Err(CoreError::Validation(format!(
            "native_review_policy_mismatch: {field_prefix} acceptance '{acc_id}' acceptance_policy_version {a_ver} disagrees with delivery link {l_ver}"
        )));
    }
    let summary_is_strict_v2 = is_v2_delivered_native_summary(native)
        && native
            .pointer("/state/witness_mode")
            .and_then(Value::as_str)
            != Some("historical_v1_closure");
    let is_strict_link = match (link_strict_envelope, link_acc_policy_ver) {
        (Some(true), _) | (_, Some(2..)) => {
            if acc_policy_ver == Some(1) {
                return Err(CoreError::Validation(format!(
                    "native_review_policy_downgrade_refused: {field_prefix} strict v2 acceptance '{acc_id}' cannot downgrade to acceptance_policy_version 1"
                )));
            }
            true
        }
        (Some(false), _) | (_, Some(1)) => {
            if acc_policy_ver.is_some_and(|v| v >= 2) {
                return Err(CoreError::Validation(format!(
                    "native_review_policy_mismatch: {field_prefix} historical v1 delivery link for acceptance '{acc_id}' disagrees with acceptance_policy_version {:?}",
                    acc_policy_ver
                )));
            }
            if summary_is_strict_v2 {
                return Err(CoreError::Validation(format!(
                    "native_review_policy_downgrade_refused: {field_prefix} strict v2 summary acceptance '{acc_id}' cannot downgrade to historical v1 review link"
                )));
            }
            false
        }
        (None, Some(0)) => {
            return Err(CoreError::Validation(format!(
                "native_review_policy_invalid: {field_prefix} delivery link for acceptance '{acc_id}' has unsupported acceptance_policy_version 0"
            )));
        }
        (None, None) => match acc_policy_ver {
            Some(v) => v >= 2,
            None => summary_is_strict_v2,
        },
    };
    let acc_checkpoint_sha = acc
        .get("checkpoint_sha256")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let (Some(l_sha), Some(a_sha)) = (link_checkpoint_sha, acc_checkpoint_sha)
        && l_sha != a_sha
    {
        return Err(CoreError::Validation(format!(
            "native_review_checkpoint_mismatch: {field_prefix} native acceptance '{acc_id}' checkpoint_sha256 '{a_sha}' disagrees with delivery link '{l_sha}'"
        )));
    }
    let effective_checkpoint_sha = link_checkpoint_sha
        .or(acc_checkpoint_sha)
        .or_else(|| {
            (!is_strict_link)
                .then(|| {
                    assignment
                        .pointer("/context/checkpoint_sha256")
                        .or_else(|| assignment.get("checkpoint_sha256"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                })
                .flatten()
        })
        .unwrap_or("");
    // P1-3: Derive strict-envelope requirements solely from the acceptance's authenticated
    // policy provenance, never flipping historical v1 acceptances to strict v2 merely because
    // a fresh 0.95.1 delivery exported checkpoint_sha256 in a v2 summary.
    let require_strict_envelope = is_strict_link;
    if is_strict_link && effective_checkpoint_sha.is_empty() {
        return Err(CoreError::Validation(format!(
            "native_review_checkpoint_missing: {field_prefix} strict v2 native acceptance '{acc_id}' is missing checkpoint_sha256 binding"
        )));
    }
    let computed_contract_digest = native
        .get("contract")
        .filter(|v| v.is_object())
        .and_then(|c| compute_canonical_digest(c).ok());
    if let (Some(l_cd), Some(c_cd)) = (link_contract_digest, &computed_contract_digest)
        && l_cd != c_cd.as_str()
    {
        return Err(CoreError::Validation(format!(
            "native_review_contract_mismatch: {field_prefix} native acceptance '{acc_id}' delivery link contract_digest '{l_cd}' disagrees with native attempt contract '{c_cd}'"
        )));
    }
    let effective_contract_digest = link_contract_digest
        .or(computed_contract_digest.as_deref())
        .unwrap_or("");
    let effective_reviewer_id = link_reviewer_id
        .or_else(|| {
            assignment
                .get("reviewer_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "native_review_reviewer_missing: {field_prefix} review_assignment '{assignment_id}' for native acceptance '{acc_id}' lacks reviewer_id"
            ))
        })?;
    let checkpoint_id = acc
        .get("checkpoint_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let objective_id = native
        .get("objective_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let asg_state = if let Some(idx) = review_index_opt {
        let (st, scanned) = crate::review::assess_assignment_state_indexed(idx, assignment_id)?;
        scan_delta.review_record_scans += scanned;
        st
    } else {
        assess_assignment_state(snap, assignment_id)?
    };
    if !asg_state
        .get("ready")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return Err(CoreError::Validation(format!(
            "native_review_assignment_unready: {field_prefix} review_assignment '{assignment_id}' for native acceptance '{acc_id}' is no longer ready (obligations: {})",
            asg_state["obligations"]
        )));
    }
    let attestation_id = format!("review-assignment:{assignment_id}");
    // Reuse the strict native attestation resolver directly so live auxiliary standing
    // re-verifies the blind-packet CAS artifact, canonical native_packet digest,
    // versioned subject_envelope, route verification, context evidence, and output CAS artifact (P1-3).
    let lookup = AttestationLookup {
        attestation_id: &attestation_id,
        reviewer_id: effective_reviewer_id,
        role: "result",
        target_id: checkpoint_id,
        objective_id,
        checkpoint_sha256: effective_checkpoint_sha,
        packet_sha256: effective_checkpoint_sha,
        contract_digest: effective_contract_digest,
        require_strict_envelope,
    };
    let (verified, att_scanned) =
        crate::math_search::resolve_review_attestation_in_snapshot_with_policy(
            snap,
            artifacts,
            &lookup,
            review_index_opt,
            true,
        )
        .map_err(|e| {
            CoreError::Validation(format!(
                "native_review_attestation_invalid: {field_prefix} live attestation revalidation failed for native acceptance '{acc_id}': {e}"
            ))
        })?;
    scan_delta.review_record_scans += att_scanned;
    // P0-1 / P1-3: Never allow a review assignment carrying a v2 canonical `native_packet` to
    // downgrade to historical v1 semantics, and authenticate the complete delivered mathematical
    // subject against that canonical `native_packet`.
    if !require_strict_envelope && verified.authenticated_native_packet.is_some() {
        return Err(CoreError::Validation(format!(
            "native_review_policy_downgrade_refused: {field_prefix} review_assignment '{assignment_id}' for acceptance '{acc_id}' carries a v2 native_packet and cannot downgrade to historical v1"
        )));
    }
    if require_strict_envelope || verified.authenticated_native_packet.is_some() {
        let auth_pkt = verified
            .authenticated_native_packet
            .as_ref()
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "native_review_subject_missing: {field_prefix} strict review_assignment '{assignment_id}' for acceptance '{acc_id}' did not return canonical native_packet"
                ))
            })?;
        let subject_scans = validate_authenticated_checkpoint_subject_indexed(
            field_prefix,
            native,
            acc,
            auth_pkt,
            require_strict_envelope,
            effective_contract_digest,
            indexes_opt.map(|ix| ix.subjects),
        )?;
        scan_delta.subject_record_scans += subject_scans;
    }
    if let Some(exp_inv) = expected_invocation_id
        && verified.invocation_id != exp_inv
    {
        return Err(CoreError::Validation(format!(
            "native_review_attempt_mismatch: {field_prefix} native acceptance '{acc_id}' bound attempt '{exp_inv}', but review_assignment '{assignment_id}' now resolves '{}'",
            verified.invocation_id
        )));
    }
    if let Some(link_inv) = link_invocation_id
        && verified.invocation_id != link_inv
    {
        return Err(CoreError::Validation(format!(
            "native_review_attempt_mismatch: {field_prefix} delivery link for native acceptance '{acc_id}' bound attempt '{link_inv}', but review_assignment '{assignment_id}' now resolves '{}'",
            verified.invocation_id
        )));
    }
    let acc_out_digest = acc
        .get("attestation_output_digest")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let (Some(a_out), Some(l_out)) = (acc_out_digest, link_output_digest)
        && a_out != l_out
    {
        return Err(CoreError::Validation(format!(
            "native_review_output_mismatch: {field_prefix} native acceptance '{acc_id}' attestation_output_digest '{a_out}' disagrees with delivery link '{l_out}'"
        )));
    }
    let expected_out_digest = acc_out_digest.or(link_output_digest);
    if let Some(exp_out_dig) = expected_out_digest
        && verified.output_digest.as_deref() != Some(exp_out_dig)
    {
        return Err(CoreError::Validation(format!(
            "native_review_output_mismatch: {field_prefix} output artifact digest {:?} differs from delivered '{exp_out_dig}'",
            verified.output_digest
        )));
    }
    let selected_attempt_id = asg_state
        .get("attempt_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "native_review_attempt_missing: {field_prefix} review_assignment '{assignment_id}' has no selected attempt"
            ))
        })?;
    let selected_record_kind = match asg_state
        .get("attempt_record_kind")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some("review_output_correction") => "review_output_correction",
        _ => "review_attempt",
    };
    let selected_rec = snap
        .get_record(selected_record_kind, selected_attempt_id)
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "native_review_attempt_missing: {field_prefix} selected {selected_record_kind} '{selected_attempt_id}' for review_assignment '{assignment_id}' is missing"
            ))
        })?;
    let route_id = selected_rec
        .get("route_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            assignment
                .get("route_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "native_review_route_unverified: {field_prefix} review_assignment '{assignment_id}' is missing route_id"
            ))
        })?;
    let (_adapter, route_family) = resolve_active_verified_route(snap, route_id).ok_or_else(|| {
        CoreError::Validation(format!(
            "native_review_route_unverified: {field_prefix} route '{route_id}' for native acceptance '{acc_id}' is no longer verified"
        ))
    })?;
    let output_val = asg_state
        .get("output")
        .filter(|v| !v.is_null())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "native_review_output_missing: {field_prefix} review_assignment '{assignment_id}' has no verified output artifact"
            ))
        })?;
    let output_ref: ArtifactRef = serde_json::from_value(output_val.clone()).map_err(|e| {
        CoreError::Validation(format!(
            "native_review_output_invalid: {field_prefix} invalid output artifact reference on review_assignment '{assignment_id}': {e}"
        ))
    })?;
    if let Some(exp_out_dig) = expected_out_digest
        && output_ref.sha256 != exp_out_dig
    {
        return Err(CoreError::Validation(format!(
            "native_review_output_mismatch: {field_prefix} selected output artifact digest '{}' differs from delivered '{exp_out_dig}'",
            output_ref.sha256
        )));
    }
    let output_bytes = artifacts.read_verified(&output_ref).map_err(|e| {
        CoreError::Validation(format!(
            "native_review_output_invalid: {field_prefix} failed to verify output CAS artifact for review_assignment '{assignment_id}': {e}"
        ))
    })?;
    let parsed_output_opt = std::str::from_utf8(&output_bytes)
        .ok()
        .and_then(|s| parse_strict_json(s.trim(), DEFAULT_JSON_MAX_DEPTH).ok());
    if (expected_invocation_id.is_some() || is_strict_link)
        && parsed_output_opt
            .as_ref()
            .and_then(Value::as_object)
            .is_none()
    {
        return Err(CoreError::Validation(format!(
            "native_review_output_invalid: {field_prefix} verified output for v2 native acceptance '{acc_id}' must be a structured JSON object"
        )));
    }
    if let Some(out_obj) = parsed_output_opt.as_ref().and_then(Value::as_object) {
        if (expected_invocation_id.is_some()
            || is_strict_link
            || out_obj.contains_key("decision")
            || out_obj.contains_key("verdict"))
            && !has_consistent_affirmative_claim_decision(out_obj)
        {
            return Err(CoreError::Validation(format!(
                "native_review_output_rejected: {field_prefix} verified output for native acceptance '{acc_id}' does not affirmatively approve the target"
            )));
        }
        if let Some(raw_obj) = out_obj.get("blocking_objections") {
            match raw_obj {
                Value::Array(items) if items.is_empty() => {}
                _ => {
                    return Err(CoreError::Validation(format!(
                        "native_review_output_rejected: {field_prefix} verified output for native acceptance '{acc_id}' contains blocking objections"
                    )));
                }
            }
        }
        if let Some(out_target) = out_obj
            .get("target_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && !checkpoint_id.is_empty()
            && out_target != checkpoint_id
        {
            return Err(CoreError::Validation(format!(
                "native_review_target_mismatch: {field_prefix} verified output target_id '{out_target}' disagrees with checkpoint '{checkpoint_id}'"
            )));
        }
    }
    if require_cross_family {
        let norm_route_family = route_family.trim().to_ascii_lowercase();
        if norm_route_family.is_empty() || norm_route_family == "unknown" {
            return Err(CoreError::Validation(format!(
                "cross_family_standing_conflict: {field_prefix} live route '{route_id}' for native acceptance '{acc_id}' lacks a known model family"
            )));
        }
        let mut combined_author_families =
            resolve_current_subject_author_families(snap).ok_or_else(|| {
                CoreError::Validation(format!(
                    "cross_family_standing_conflict: {field_prefix} current workspace subject is missing complete authoring_provenance for live cross-family verification"
                ))
            })?;
        for prov_val in [
            native.get("authoring_provenance"),
            native.pointer("/contract/authoring_provenance"),
        ]
        .into_iter()
        .flatten()
        .filter(|v| !v.is_null())
        {
            let native_families = parse_strict_author_families(prov_val).ok_or_else(|| {
                CoreError::Validation(format!(
                    "cross_family_standing_conflict: {field_prefix} delivered native attempt has incomplete authoring_provenance"
                ))
            })?;
            combined_author_families.extend(native_families);
        }
        if combined_author_families.contains(&norm_route_family) {
            return Err(CoreError::Validation(format!(
                "cross_family_standing_conflict: {field_prefix} live review route family '{norm_route_family}' for native acceptance '{acc_id}' overlaps author families"
            )));
        }
    }
    let actual_delivered_acc_digest = compute_delivered_acceptance_canonical_digest(acc)?;
    if let Some(l_deliv) = link_delivered_acc_digest {
        if l_deliv != actual_delivered_acc_digest {
            return Err(CoreError::Validation(format!(
                "native_review_acceptance_digest_mismatch: {field_prefix} delivered acceptance '{acc_id}' canonical projection '{actual_delivered_acc_digest}' disagrees with immutable delivery link '{l_deliv}'"
            )));
        }
    } else if link_summary_policy_ver.is_some_and(|v| v >= 2) {
        return Err(CoreError::Validation(format!(
            "native_review_acceptance_digest_missing: {field_prefix} v2 delivery link for acceptance '{acc_id}' is missing delivered_acceptance_digest"
        )));
    }
    Ok(LiveAcceptanceReviewResult {
        assignment_id: assignment_id.to_string(),
        invocation_id: verified.invocation_id,
        parsed_output: parsed_output_opt
            .and_then(|v| v.as_object().cloned())
            .map(|obj| (obj, output_ref.sha256)),
        scan_delta,
    })
}

fn collect_native_route_review_links_indexed<'a>(
    snap: &'a StoreSnapshot,
    native: &Value,
    route_id: &str,
    review_id: &str,
    link_index_opt: Option<&NativeLinkIndex<'a>>,
) -> (Vec<&'a Value>, usize) {
    let is_v2 = crate::math_search::is_v2_delivered_native_summary(native);
    let (attack_root, objective_id) = if is_v2 {
        match extract_required_v2_native_identity(native) {
            Ok((r, o)) => (Some(r), Some(o)),
            Err(_) => return (Vec::new(), 0),
        }
    } else {
        (
            native
                .get("attack_root")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty()),
            native
                .get("objective_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty()),
        )
    };
    let matches_link = |link: &&Value| -> bool {
        if link.get("route_id").and_then(Value::as_str).map(str::trim) != Some(route_id) {
            return false;
        }
        if link.get("review_id").and_then(Value::as_str).map(str::trim) != Some(review_id) {
            return false;
        }
        if is_v2 {
            if link.get("attack_root").and_then(Value::as_str) != attack_root
                || link.get("objective_id").and_then(Value::as_str) != objective_id
            {
                return false;
            }
        } else {
            if let Some(root) = attack_root
                && link
                    .get("attack_root")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    != Some(root)
            {
                return false;
            }
            if let Some(obj_id) = objective_id
                && link
                    .get("objective_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    != Some(obj_id)
            {
                return false;
            }
        }
        true
    };
    if let Some(idx) = link_index_opt {
        let bucket = idx
            .route_links_by_key
            .get(&(route_id, review_id))
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let scanned = bucket.len();
        let matched = bucket.iter().copied().filter(matches_link).collect();
        return (matched, scanned);
    }
    let Some(links) = snap.records.get("native_route_review") else {
        return (Vec::new(), 0);
    };
    let scanned = links.len();
    let matched = links
        .values()
        .map(|stored| &stored.value)
        .filter(matches_link)
        .collect();
    (matched, scanned)
}

pub(crate) struct LiveNativeRouteStandingRequest<'a> {
    pub(crate) field_prefix: &'a str,
    pub(crate) snap: &'a StoreSnapshot,
    pub(crate) artifacts: &'a ArtifactStore,
    pub(crate) native: &'a Value,
    pub(crate) route: &'a Value,
    pub(crate) required_policy: &'a str,
    pub(crate) indexes_opt: Option<ParentReviewIndexes<'a>>,
}

pub(crate) fn validate_live_native_route_review_standing_indexed(
    req: &LiveNativeRouteStandingRequest<'_>,
    shared_chronology_memo: Option<&mut PinnedChronologyMemo>,
) -> CoreResult<ParentLinkAndReviewScanDelta> {
    let field_prefix = req.field_prefix;
    let snap = req.snap;
    let artifacts = req.artifacts;
    let native = req.native;
    let route = req.route;
    let required_policy = req.required_policy;
    let indexes_opt = req.indexes_opt;
    let review_index_opt = indexes_opt.map(|i| i.review);
    let link_index_opt = indexes_opt.map(|i| i.links);
    let mut scan_delta = ParentLinkAndReviewScanDelta::default();
    let route_id = route
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "native_route_review_invalid: {field_prefix} route missing id"
            ))
        })?;
    let est = route
        .get("establishment")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "native_route_review_invalid: {field_prefix} route '{route_id}' missing establishment object"
            ))
        })?;
    if est.get("kind").and_then(Value::as_str) != Some("route_review") {
        return Ok(scan_delta);
    }
    let review_id = est
        .get("review_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "native_route_review_invalid: {field_prefix} route_review '{route_id}' missing establishment.review_id"
            ))
        })?;
    let (matching_links, link_scans) = collect_native_route_review_links_indexed(
        snap,
        native,
        route_id,
        review_id,
        link_index_opt,
    );
    scan_delta.link_scans += link_scans;
    if matching_links.is_empty() {
        return Err(CoreError::Validation(format!(
            "native_route_review_link_missing: {field_prefix} delivered route '{route_id}' review '{review_id}' has no native_route_review assignment link in workspace store"
        )));
    }
    let assignment_id = collect_unique_link_str(
        field_prefix,
        route_id,
        &matching_links,
        "/review/assignment_id",
        "review.assignment_id",
    )?
    .ok_or_else(|| {
        CoreError::Validation(format!(
            "native_route_review_link_invalid: {field_prefix} native_route_review link for route '{route_id}' is missing review.assignment_id"
        ))
    })?;
    if let Some(exp_asg) = est
        .get("review_assignment_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && exp_asg != assignment_id
    {
        return Err(CoreError::Validation(format!(
            "native_route_review_link_mismatch: {field_prefix} route '{route_id}' review_assignment_id '{exp_asg}' disagrees with delivery link '{assignment_id}'"
        )));
    }
    let assignment = snap
        .get_record("review_assignment", assignment_id)
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "native_route_review_assignment_missing: {field_prefix} route '{route_id}' links to missing review_assignment '{assignment_id}'"
            ))
        })?;
    let (is_superseded, sup_scans) = crate::review::is_review_assignment_superseded_in_snapshot(
        snap,
        review_index_opt,
        assignment_id,
    );
    scan_delta.assignment_supersession_scans += sup_scans;
    if is_superseded {
        return Err(CoreError::Validation(format!(
            "native_route_review_assignment_superseded: {field_prefix} review_assignment '{assignment_id}' for route '{route_id}' has been superseded"
        )));
    }
    let link_invocation_id = collect_unique_link_str(
        field_prefix,
        route_id,
        &matching_links,
        "/review/invocation_id",
        "review.invocation_id",
    )?;
    let link_output_digest = collect_unique_link_str(
        field_prefix,
        route_id,
        &matching_links,
        "/review/output_digest",
        "review.output_digest",
    )?;
    let link_reviewer_id = collect_unique_link_str(
        field_prefix,
        route_id,
        &matching_links,
        "/review/reviewer_id",
        "review.reviewer_id",
    )?;
    let link_packet_sha = collect_unique_link_str(
        field_prefix,
        route_id,
        &matching_links,
        "/review/packet_sha256",
        "review.packet_sha256",
    )?;
    let link_contract_digest = collect_unique_link_str(
        field_prefix,
        route_id,
        &matching_links,
        "/review/contract_digest",
        "review.contract_digest",
    )?;
    let link_classification = collect_unique_link_str(
        field_prefix,
        route_id,
        &matching_links,
        "/review/classification",
        "review.classification",
    )?;
    let link_delivered_route_digest = collect_unique_link_str(
        field_prefix,
        route_id,
        &matching_links,
        "/delivered_route_digest",
        "delivered_route_digest",
    )?;
    let actual_delivered_route_digest = compute_delivered_route_canonical_digest(route)?;
    match link_delivered_route_digest {
        Some(l_deliv) if l_deliv == actual_delivered_route_digest => {}
        Some(l_deliv) => {
            return Err(CoreError::Validation(format!(
                "native_route_review_digest_mismatch: {field_prefix} delivered route '{route_id}' canonical projection '{actual_delivered_route_digest}' disagrees with immutable delivery link '{l_deliv}'"
            )));
        }
        None => {
            return Err(CoreError::Validation(format!(
                "native_route_review_digest_missing: {field_prefix} delivery link for route '{route_id}' is missing delivered_route_digest"
            )));
        }
    }
    let is_strict_link = collect_unique_link_bool(
        field_prefix,
        route_id,
        &matching_links,
        "/review/strict_envelope",
        "review.strict_envelope",
    )?
    .unwrap_or(true);
    let est_packet_sha = est
        .get("packet_sha256")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let (Some(l_sha), Some(e_sha)) = (link_packet_sha, est_packet_sha)
        && l_sha != e_sha
    {
        return Err(CoreError::Validation(format!(
            "native_route_review_packet_mismatch: {field_prefix} route '{route_id}' packet_sha256 '{e_sha}' disagrees with delivery link '{l_sha}'"
        )));
    }
    let effective_packet_sha = link_packet_sha.or(est_packet_sha).unwrap_or("");
    if effective_packet_sha.is_empty() {
        return Err(CoreError::Validation(format!(
            "native_route_review_packet_missing: {field_prefix} route '{route_id}' is missing packet_sha256 binding"
        )));
    }
    let computed_contract_digest = native
        .get("contract")
        .filter(|v| v.is_object())
        .and_then(|c| compute_canonical_digest(c).ok());
    if let (Some(l_cd), Some(c_cd)) = (link_contract_digest, &computed_contract_digest)
        && l_cd != c_cd.as_str()
    {
        return Err(CoreError::Validation(format!(
            "native_route_review_contract_mismatch: {field_prefix} route '{route_id}' delivery link contract_digest '{l_cd}' disagrees with native attempt contract '{c_cd}'"
        )));
    }
    let effective_contract_digest = link_contract_digest
        .or(computed_contract_digest.as_deref())
        .unwrap_or("");
    let effective_reviewer_id = link_reviewer_id
        .or_else(|| {
            assignment
                .get("reviewer_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "native_route_review_reviewer_missing: {field_prefix} review_assignment '{assignment_id}' for route '{route_id}' lacks reviewer_id"
            ))
        })?;
    let objective_id = native
        .get("objective_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    // P0-1 / Round 26 P2-1: Reconstruct the exact canonical route review packet from the delivered
    // route and delivered obligations using the shared builder and prebuilt `DeliveredNativeIndexes`
    // (avoiding per-route obligation table rebuilds).
    let owned_obs;
    let obs_by_id: &BTreeMap<&str, &Value> = if let Some(ix) = indexes_opt {
        &ix.subjects.ob_by_id
    } else {
        owned_obs = native
            .get("obligations")
            .and_then(Value::as_array)
            .map(|arr| {
                scan_delta.subject_record_scans += arr.len();
                arr.iter()
                    .filter_map(|o| {
                        o.get("id")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .map(|id| (id, o))
                    })
                    .collect()
            })
            .unwrap_or_default();
        &owned_obs
    };
    let concl_id = route
        .get("conclusion")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "native_route_review_subject_mismatch: {field_prefix} delivered route '{route_id}' missing conclusion"
            ))
        })?;
    scan_delta.subject_record_scans += 1;
    if !obs_by_id.contains_key(concl_id) {
        return Err(CoreError::Validation(format!(
            "native_route_review_subject_mismatch: {field_prefix} delivered route '{route_id}' conclusion '{concl_id}' missing from native_attempt.obligations"
        )));
    }
    let route_prems = route
        .get("premises")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "native_route_review_subject_mismatch: {field_prefix} delivered route '{route_id}' missing non-empty premises"
            ))
        })?;
    for pv in route_prems {
        let Some(pid) = pv.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
            return Err(CoreError::Validation(format!(
                "native_route_review_subject_mismatch: {field_prefix} delivered route '{route_id}' has invalid premise id"
            )));
        };
        scan_delta.subject_record_scans += 1;
        if !obs_by_id.contains_key(pid) {
            return Err(CoreError::Validation(format!(
                "native_route_review_subject_mismatch: {field_prefix} delivered route '{route_id}' premise '{pid}' missing from native_attempt.obligations"
            )));
        }
    }
    let (reconstructed_route_pkt_sha, reconstructed_route_pkt) =
        build_canonical_route_review_packet_and_digest(
            objective_id,
            effective_contract_digest,
            route_id,
            route,
            |oid| {
                obs_by_id
                    .get(oid)
                    .and_then(|o| o.get("claim"))
                    .map(compute_claim_identity)
                    .transpose()
            },
        )?;
    if reconstructed_route_pkt_sha != effective_packet_sha {
        return Err(CoreError::Validation(format!(
            "native_route_review_subject_mismatch: {field_prefix} reconstructed route packet digest '{reconstructed_route_pkt_sha}' for route '{route_id}' disagrees with authenticated packet '{effective_packet_sha}'"
        )));
    }
    let asg_state = if let Some(idx) = review_index_opt {
        let (st, scanned) = crate::review::assess_assignment_state_indexed(idx, assignment_id)?;
        scan_delta.review_record_scans += scanned;
        st
    } else {
        assess_assignment_state(snap, assignment_id)?
    };
    if !asg_state
        .get("ready")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return Err(CoreError::Validation(format!(
            "native_route_review_assignment_unready: {field_prefix} review_assignment '{assignment_id}' for route '{route_id}' is no longer ready (obligations: {})",
            asg_state["obligations"]
        )));
    }
    let attestation_id = format!("review-assignment:{assignment_id}");
    let lookup = AttestationLookup {
        attestation_id: &attestation_id,
        reviewer_id: effective_reviewer_id,
        role: "result",
        target_id: route_id,
        objective_id,
        checkpoint_sha256: "",
        packet_sha256: effective_packet_sha,
        contract_digest: effective_contract_digest,
        require_strict_envelope: is_strict_link,
    };
    let (verified, att_scanned) =
        crate::math_search::resolve_review_attestation_in_snapshot_with_policy(
            snap,
            artifacts,
            &lookup,
            review_index_opt,
            true,
        )
        .map_err(|e| {
            CoreError::Validation(format!(
                "native_route_review_attestation_invalid: {field_prefix} live attestation revalidation failed for route '{route_id}': {e}"
            ))
        })?;
    scan_delta.review_record_scans += att_scanned;
    if is_strict_link || verified.authenticated_native_packet.is_some() {
        let auth_pkt = verified
            .authenticated_native_packet
            .as_ref()
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "native_route_review_subject_missing: {field_prefix} strict review_assignment '{assignment_id}' for route '{route_id}' did not return canonical native_packet"
                ))
            })?;
        if encode_canonical_json(auth_pkt)? != encode_canonical_json(&reconstructed_route_pkt)? {
            return Err(CoreError::Validation(format!(
                "native_route_review_subject_mismatch: {field_prefix} delivered route '{route_id}' canonical packet disagrees with authenticated review subject"
            )));
        }
    }
    if let Some(exp_inv) = est
        .get("attestation_invocation_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && verified.invocation_id != exp_inv
    {
        return Err(CoreError::Validation(format!(
            "native_route_review_attempt_mismatch: {field_prefix} route '{route_id}' bound attempt '{exp_inv}', but review_assignment '{assignment_id}' now resolves '{}'",
            verified.invocation_id
        )));
    }
    if let Some(link_inv) = link_invocation_id
        && verified.invocation_id != link_inv
    {
        return Err(CoreError::Validation(format!(
            "native_route_review_attempt_mismatch: {field_prefix} delivery link for route '{route_id}' bound attempt '{link_inv}', but review_assignment '{assignment_id}' now resolves '{}'",
            verified.invocation_id
        )));
    }
    let est_out_dig = est
        .get("attestation_output_digest")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let (Some(e_out), Some(l_out)) = (est_out_dig, link_output_digest)
        && e_out != l_out
    {
        return Err(CoreError::Validation(format!(
            "native_route_review_output_mismatch: {field_prefix} route '{route_id}' attestation_output_digest '{e_out}' disagrees with delivery link '{l_out}'"
        )));
    }
    let expected_out_dig = est_out_dig.or(link_output_digest);
    if let Some(exp_out) = expected_out_dig
        && verified.output_digest.as_deref() != Some(exp_out)
    {
        return Err(CoreError::Validation(format!(
            "native_route_review_output_mismatch: {field_prefix} output artifact digest {:?} differs from delivered '{exp_out}'",
            verified.output_digest
        )));
    }
    let output_val = asg_state
        .get("output")
        .filter(|v| !v.is_null())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "native_route_review_output_missing: {field_prefix} review_assignment '{assignment_id}' for route '{route_id}' has no verified output artifact"
            ))
        })?;
    let output_ref: ArtifactRef = serde_json::from_value(output_val.clone()).map_err(|e| {
        CoreError::Validation(format!(
            "native_route_review_output_invalid: {field_prefix} invalid output artifact reference on review_assignment '{assignment_id}': {e}"
        ))
    })?;
    if let Some(exp_out) = expected_out_dig
        && output_ref.sha256 != exp_out
    {
        return Err(CoreError::Validation(format!(
            "native_route_review_output_mismatch: {field_prefix} selected output artifact digest '{}' differs from delivered '{exp_out}'",
            output_ref.sha256
        )));
    }
    let output_bytes = artifacts.read_verified(&output_ref).map_err(|e| {
        CoreError::Validation(format!(
            "native_route_review_output_invalid: {field_prefix} failed to verify output CAS artifact for route '{route_id}': {e}"
        ))
    })?;
    let parsed_output = std::str::from_utf8(&output_bytes)
        .ok()
        .and_then(|s| parse_strict_json(s.trim(), DEFAULT_JSON_MAX_DEPTH).ok())
        .and_then(|v| v.as_object().cloned())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "native_route_review_output_invalid: {field_prefix} verified output for route '{route_id}' must be a structured JSON object"
            ))
        })?;
    if !has_consistent_affirmative_claim_decision(&parsed_output) {
        return Err(CoreError::Validation(format!(
            "native_route_review_output_rejected: {field_prefix} verified output for route '{route_id}' does not affirmatively approve the route"
        )));
    }
    if let Some(raw_obj) = parsed_output.get("blocking_objections") {
        match raw_obj {
            Value::Array(items) if items.is_empty() => {}
            _ => {
                return Err(CoreError::Validation(format!(
                    "native_route_review_output_rejected: {field_prefix} verified output for route '{route_id}' contains blocking objections"
                )));
            }
        }
    }
    if let Some(out_target) = parsed_output
        .get("target_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && out_target != route_id
    {
        return Err(CoreError::Validation(format!(
            "native_route_review_target_mismatch: {field_prefix} verified output target_id '{out_target}' disagrees with route '{route_id}'"
        )));
    }
    let out_cls = crate::math_search::extract_review_classification_strict(
        &Value::Object(parsed_output),
        &format!("{field_prefix} route '{route_id}' verified output"),
    )?;
    let est_cls = est
        .get("classification")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let (Some(l_cls), Some(e_cls)) = (link_classification, est_cls)
        && l_cls != e_cls
    {
        return Err(CoreError::Validation(format!(
            "native_route_review_classification_mismatch: {field_prefix} route '{route_id}' classification '{e_cls}' disagrees with delivery link '{l_cls}'"
        )));
    }
    if let Some(o_cls) = out_cls.as_deref() {
        if let Some(e_cls) = est_cls
            && o_cls != e_cls
        {
            return Err(CoreError::Validation(format!(
                "native_route_review_classification_mismatch: {field_prefix} verified output classification '{o_cls}' disagrees with route '{route_id}' classification '{e_cls}'"
            )));
        }
        if let Some(l_cls) = link_classification
            && o_cls != l_cls
        {
            return Err(CoreError::Validation(format!(
                "native_route_review_classification_mismatch: {field_prefix} verified output classification '{o_cls}' disagrees with delivery link '{l_cls}'"
            )));
        }
    }
    if required_policy == "certificate" {
        let effective_cls = link_classification.or(est_cls);
        if effective_cls != Some("analytical") || out_cls.as_deref() != Some("analytical") {
            return Err(CoreError::Validation(format!(
                "native_route_review_policy_violation: {field_prefix} route '{route_id}' under certificate policy requires analytical classification in link, establishment, and verified output, got effective={effective_cls:?} output={out_cls:?}"
            )));
        }
    }
    let mut fallback_memo = if shared_chronology_memo.is_none() {
        Some(PinnedChronologyMemo::new())
    } else {
        None
    };
    let active_memo = shared_chronology_memo
        .or(fallback_memo.as_mut())
        .ok_or_else(|| CoreError::Validation("missing chronology memo".into()))?;
    let owned_review_index;
    let effective_review_index = if let Some(idx) = review_index_opt {
        idx
    } else {
        owned_review_index = crate::review::ReviewSnapshotIndex::build_from_snapshot(snap);
        &owned_review_index
    };
    let before_review_scans = active_memo.review_record_scans;
    verify_target_result_approval_postdates_store_adverse_reviews_cached(
        &TargetResultChronologyCheckRequest {
            snap,
            artifacts,
            review_index: effective_review_index,
            obj_id: objective_id,
            contract_digest: effective_contract_digest,
            target_id: route_id,
            packet_sha256: effective_packet_sha,
            approving_assignment_id: assignment_id,
            approving_inv_id: &verified.invocation_id,
            context_label: &format!("{field_prefix} route '{route_id}'"),
            err_prefix: "native_route_review_superseded",
        },
        active_memo,
    )?;
    scan_delta.review_record_scans += active_memo
        .review_record_scans
        .saturating_sub(before_review_scans);
    Ok(scan_delta)
}

pub(crate) struct LiveNativeReductionRouteChronologyRequest<'a> {
    pub(crate) field_prefix: &'a str,
    pub(crate) snap: &'a StoreSnapshot,
    pub(crate) artifacts: &'a ArtifactStore,
    pub(crate) native: &'a Value,
    pub(crate) route: &'a Value,
    pub(crate) acceptance_id: &'a str,
    pub(crate) approving_assignment_id: &'a str,
    pub(crate) approving_invocation_id: &'a str,
    pub(crate) indexes: ParentReviewIndexes<'a>,
}

/// Enforces store-backed route adverse-review precedence on a parent-validated route established
/// by `reduction_acceptance`, reconstructing the route's canonical implication digest and sharing
/// ONE `PinnedChronologyMemo` across the entire parent validation (Round 33 P0-1 & P1-3).
pub(crate) fn validate_live_native_reduction_route_chronology_indexed(
    req: &LiveNativeReductionRouteChronologyRequest<'_>,
    shared_chronology_memo: &mut PinnedChronologyMemo,
) -> CoreResult<ParentLinkAndReviewScanDelta> {
    let field_prefix = req.field_prefix;
    let route = req.route;
    let mut scan_delta = ParentLinkAndReviewScanDelta::default();
    let route_id = route
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "native_route_review_invalid: {field_prefix} route missing id"
            ))
        })?;
    let objective_id = req
        .native
        .get("objective_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let effective_contract_digest = req
        .native
        .get("contract")
        .filter(|v| v.is_object())
        .and_then(|c| compute_canonical_digest(c).ok())
        .unwrap_or_default();
    let obs_by_id = &req.indexes.subjects.ob_by_id;
    let concl_id = route
        .get("conclusion")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "native_route_review_subject_mismatch: {field_prefix} delivered route '{route_id}' missing conclusion"
            ))
        })?;
    scan_delta.subject_record_scans += 1;
    if !obs_by_id.contains_key(concl_id) {
        return Err(CoreError::Validation(format!(
            "native_route_review_subject_mismatch: {field_prefix} delivered route '{route_id}' conclusion '{concl_id}' missing from native_attempt.obligations"
        )));
    }
    let route_prems = route
        .get("premises")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "native_route_review_subject_mismatch: {field_prefix} delivered route '{route_id}' missing non-empty premises"
            ))
        })?;
    for pv in route_prems {
        let Some(pid) = pv.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
            return Err(CoreError::Validation(format!(
                "native_route_review_subject_mismatch: {field_prefix} delivered route '{route_id}' has invalid premise id"
            )));
        };
        scan_delta.subject_record_scans += 1;
        if !obs_by_id.contains_key(pid) {
            return Err(CoreError::Validation(format!(
                "native_route_review_subject_mismatch: {field_prefix} delivered route '{route_id}' premise '{pid}' missing from native_attempt.obligations"
            )));
        }
    }
    let (reconstructed_route_pkt_sha, _) = build_canonical_route_review_packet_and_digest(
        objective_id,
        &effective_contract_digest,
        route_id,
        route,
        |oid| {
            obs_by_id
                .get(oid)
                .and_then(|o| o.get("claim"))
                .map(compute_claim_identity)
                .transpose()
        },
    )?;
    let before_review_scans = shared_chronology_memo.review_record_scans;
    verify_target_result_approval_postdates_store_adverse_reviews_cached(
        &TargetResultChronologyCheckRequest {
            snap: req.snap,
            artifacts: req.artifacts,
            review_index: req.indexes.review,
            obj_id: objective_id,
            contract_digest: &effective_contract_digest,
            target_id: route_id,
            packet_sha256: &reconstructed_route_pkt_sha,
            approving_assignment_id: req.approving_assignment_id,
            approving_inv_id: req.approving_invocation_id,
            context_label: &format!(
                "{field_prefix} route '{route_id}' reduction acceptance '{}'",
                req.acceptance_id
            ),
            err_prefix: "native_route_review_superseded",
        },
        shared_chronology_memo,
    )?;
    scan_delta.review_record_scans += shared_chronology_memo
        .review_record_scans
        .saturating_sub(before_review_scans);
    Ok(scan_delta)
}

pub(crate) struct AuthenticatedLeanAcceptanceCheck<'a> {
    pub(crate) field: &'a str,
    pub(crate) entry: &'a Value,
    pub(crate) parent: &'a Value,
    pub(crate) expected_claim_statement: Option<&'a str>,
    pub(crate) expected_assumptions: Option<&'a BTreeSet<String>>,
    pub(crate) expected_outcome: &'a str,
    pub(crate) expected_route_premises: Option<&'a [ExpectedReductionPremise]>,
    pub(crate) require_settled_correspondence: bool,
    pub(crate) require_live_review: bool,
    pub(crate) require_production: bool,
    pub(crate) verifier_dir_opt: Option<&'a Path>,
    pub(crate) indexes_opt: Option<ParentReviewIndexes<'a>>,
}

/// Shared authenticated Lean acceptance validator used across auxiliary-claim formal checks
/// (`problem_v7.rs`) and parent solver attempt / readiness validation (`problem.rs`, P1-1, P0-2).
pub(crate) fn validate_authenticated_lean_acceptance_in_snapshot(
    snap: &StoreSnapshot,
    artifacts: Option<&ArtifactStore>,
    check: &AuthenticatedLeanAcceptanceCheck<'_>,
) -> CoreResult<Value> {
    validate_authenticated_lean_acceptance_in_snapshot_with_stats(snap, artifacts, check)
        .map(|(target, _)| target)
}

pub(crate) fn validate_authenticated_lean_acceptance_in_snapshot_with_stats(
    snap: &StoreSnapshot,
    artifacts: Option<&ArtifactStore>,
    check: &AuthenticatedLeanAcceptanceCheck<'_>,
) -> CoreResult<(Value, ParentLinkAndReviewScanDelta)> {
    let field = check.field;
    let entry = check.entry;
    let parent = check.parent;
    let acc_standard = entry.get("standard").and_then(Value::as_str).unwrap_or("");
    if acc_standard != "lean-kernel" {
        return Err(CoreError::Validation(format!(
            "evidence_formal_lean_required: {field} formally_checked standing requires a 'lean-kernel' acceptance (got standard '{acc_standard}')"
        )));
    }
    let raw_axiom = entry
        .get("axiom_check_status")
        .filter(|value| !value.is_null())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "{field}: formally_checked solver entry is missing axiom_check_status"
            ))
        })?;
    let parsed_axiom = parse_axiom_check_status_value(field, raw_axiom)?;
    let raw_acc_ft = entry
        .get("formal_target")
        .filter(|value| !value.is_null())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "evidence_formal_target_missing: {field} lean-kernel entry is missing formal_target binding declaration and proposition"
            ))
        })?;
    let acc_formal_target = canonicalize_formal_target_with_options(
        raw_acc_ft,
        FormalTargetCheckOptions {
            expected_claim_statement: check.expected_claim_statement,
            expected_assumptions: check.expected_assumptions,
            expected_outcome: Some(check.expected_outcome),
            expected_route_premises: check.expected_route_premises,
            allow_promoted_correspondence: true,
        },
    )?;
    let acc_ft_digest = acc_formal_target
        .get("formal_target_digest")
        .and_then(Value::as_str)
        .unwrap_or("");
    let acc_ft_assumptions: Vec<String> = acc_formal_target
        .get("assumption_ids")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "evidence_formal_target_invalid: {field} canonical formal_target.assumption_ids must be an array"
            ))
        })?
        .iter()
        .map(|v| {
            v.as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .ok_or_else(|| {
                    CoreError::Validation(format!(
                        "evidence_formal_target_invalid: {field} formal_target.assumption_ids contains invalid element"
                    ))
                })
        })
        .collect::<CoreResult<Vec<String>>>()?;
    let acc_ft_decl = acc_formal_target
        .get("declaration")
        .and_then(Value::as_str)
        .unwrap_or("");
    let acc_corr = acc_formal_target
        .get("correspondence_standing")
        .and_then(Value::as_str)
        .unwrap_or("");
    if check.require_settled_correspondence {
        if acc_corr == FORMAL_CORRESPONDENCE_REQUIRES_REVIEW {
            return Err(CoreError::Validation(format!(
                "evidence_formal_correspondence_unattested: {field} formally_checked entry still has correspondence_standing '{FORMAL_CORRESPONDENCE_REQUIRES_REVIEW}' and requires explicit referee formal_correspondence approval"
            )));
        }
        if !matches!(
            acc_corr,
            FORMAL_CORRESPONDENCE_DIRECT | FORMAL_CORRESPONDENCE_REVIEW_ATTESTED
        ) {
            return Err(CoreError::Validation(format!(
                "evidence_formal_target_invalid: {field} formally_checked entry has invalid correspondence_standing '{acc_corr}'"
            )));
        }
    }
    if let Some(declared_corr) = entry
        .get("formal_correspondence_standing")
        .and_then(Value::as_str)
        && declared_corr != acc_corr
    {
        return Err(CoreError::Validation(format!(
            "evidence_formal_target_mismatch: {field} formal_correspondence_standing '{declared_corr}' disagrees with formal_target '{acc_corr}'"
        )));
    }
    let vse = entry
        .get("verified_step_evidence")
        .filter(|value| !value.is_null())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "evidence_receipt_missing: {field} lean-kernel solver entry is missing verified_step_evidence"
            ))
        })?;
    let entries = vse
        .get("entries")
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "evidence_receipt_missing: {field} lean-kernel solver entry has missing or empty verified_step_evidence.entries"
            ))
        })?;
    let attack_root = parent
        .get("attack_root")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "evidence_verifier_record_missing: {field} parent native_attempt missing attack_root"
            ))
        })?;
    let objective_id = parent
        .get("objective_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "evidence_verifier_record_missing: {field} parent native_attempt missing objective_id"
            ))
        })?;
    let mut has_verified_lean = false;
    let mut saw_non_production = false;
    let mut saw_missing_record = false;
    let mut saw_formal_target_mismatch = false;
    let mut saw_unauthenticated: Option<String> = None;
    for item in entries {
        let Some(receipt_sha) = item
            .get("receipt_sha256")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|sha| validate_sha256_hex(sha).is_ok())
        else {
            continue;
        };
        let Some(result_sha) = item
            .get("result_sha256")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|sha| validate_sha256_hex(sha).is_ok())
        else {
            continue;
        };
        let step_key =
            compute_native_step_verification_key(attack_root, objective_id, receipt_sha)?;
        let Some(step_rec) = snap.get_record("native_step_verification", &step_key) else {
            saw_missing_record = true;
            continue;
        };
        let standing = step_rec
            .get("verifier_standing")
            .and_then(Value::as_str)
            .unwrap_or("");
        if check.require_production && standing != STEP_VERIFIER_STANDING_PRODUCTION {
            saw_non_production = true;
            continue;
        }
        // P0-2, P1-1: Authenticate issuance MAC, OS sandbox isolation, production Lean toolchain,
        // immutable generated target check digest, and authoritative host verifier ledger.
        if let Err(err) = verify_authenticated_step_verification_record_in_verifier_dir(
            step_rec,
            Some(attack_root),
            check.require_production,
            check.verifier_dir_opt,
        ) {
            let msg = err.to_string();
            if msg.contains("evidence_verifier_non_production") {
                saw_non_production = true;
            } else {
                saw_unauthenticated = Some(msg);
            }
            continue;
        }
        let exec_id_ok = step_rec
            .get("execution_id")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
        let matches_lean_base = exec_id_ok
            && step_rec.get("kind").and_then(Value::as_str) == Some("lean")
            && step_rec.get("status").and_then(Value::as_str) == Some("pass")
            && step_rec.get("exit_code").and_then(Value::as_i64) == Some(0)
            && step_rec.get("receipt_sha256").and_then(Value::as_str) == Some(receipt_sha)
            && step_rec.get("result_sha256").and_then(Value::as_str) == Some(result_sha)
            && step_rec
                .get("axiom_check_status")
                .and_then(Value::as_str)
                .is_some_and(|ax| {
                    matches!(ax, "passed_zero_axioms" | "passed_standard")
                        && ax == parsed_axiom.as_str()
                });
        if !matches_lean_base {
            continue;
        }
        // P0-1 / P0-3 / P1-1 / P1-2 / P1-3: Require exact outcome-bound formal_target_digest
        // AND authenticated formal_semantics agreement between acceptance and Lean step record.
        let step_ft_matches = step_rec
            .get("formal_target")
            .and_then(|ft| {
                canonicalize_formal_target_with_options(
                    ft,
                    FormalTargetCheckOptions {
                        expected_claim_statement: check.expected_claim_statement,
                        expected_assumptions: check.expected_assumptions,
                        expected_outcome: Some(check.expected_outcome),
                        expected_route_premises: check.expected_route_premises,
                        allow_promoted_correspondence: false,
                    },
                )
                .ok()
            })
            .and_then(|canon| {
                canon
                    .get("formal_target_digest")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .is_some_and(|dig| dig == acc_ft_digest);
        let decl_present = step_rec
            .get("checked_declarations")
            .and_then(Value::as_array)
            .is_some_and(|arr| arr.iter().any(|d| d.as_str() == Some(acc_ft_decl)));
        let exp_prem_count = acc_formal_target
            .get("premise_targets")
            .and_then(Value::as_array)
            .map(Vec::len)
            .unwrap_or(0);
        let exp_lean_sha = step_rec
            .pointer("/toolchain/lean_program_sha256")
            .and_then(Value::as_str);
        let step_sem_ok = step_rec
            .get("formal_semantics")
            .filter(|v| !v.is_null())
            .and_then(|sem| {
                validate_formal_semantics_value(sem, exp_lean_sha, Some(exp_prem_count)).ok()
            })
            .is_some_and(|valid_step_sem| {
                // P0-2: Acceptance-level formal_semantics is mandatory on every authenticated Lean
                // acceptance and must match the verified step record exactly.
                entry
                    .get("formal_semantics")
                    .filter(|v| !v.is_null())
                    .is_some_and(|acc_sem| *acc_sem == valid_step_sem)
            });
        if !step_ft_matches || !decl_present || !step_sem_ok {
            saw_formal_target_mismatch = true;
            continue;
        }
        has_verified_lean = true;
        break;
    }
    if !has_verified_lean {
        if saw_formal_target_mismatch {
            return Err(CoreError::Validation(format!(
                "evidence_formal_target_mismatch: {field} authenticated Lean step verification record disagrees with acceptance formal_target"
            )));
        }
        if saw_non_production {
            return Err(CoreError::Validation(format!(
                "evidence_verifier_non_production: {field} lean-kernel standing refuses non-production/simulated verifier step records"
            )));
        }
        if let Some(auth_err) = saw_unauthenticated {
            return Err(CoreError::Validation(format!(
                "evidence_verifier_unauthenticated: {field} lean-kernel standing requires an authenticated production verifier record ({auth_err})"
            )));
        }
        if saw_missing_record {
            return Err(CoreError::Validation(format!(
                "evidence_verifier_record_missing: {field} lean-kernel standing requires a store-pinned native_step_verification record for verified_step_evidence"
            )));
        }
        return Err(CoreError::Validation(format!(
            "evidence_formal_lean_required: {field} lean-kernel standing requires at least one production-verified Lean step verification record"
        )));
    }
    let mut scan_delta = ParentLinkAndReviewScanDelta::default();
    let need_review_output =
        check.require_live_review || acc_corr == FORMAL_CORRESPONDENCE_REVIEW_ATTESTED;
    if need_review_output {
        let Some(art_store) = artifacts else {
            return Err(CoreError::Validation(format!(
                "evidence_formal_correspondence_unattested: {field} requires artifact store to verify live review correspondence standing"
            )));
        };
        let live_review_res = validate_live_native_acceptance_review_standing_indexed(
            field,
            snap,
            art_store,
            parent,
            entry,
            false,
            check.indexes_opt,
        )?;
        scan_delta = live_review_res.scan_delta;
        let live_review_output = live_review_res.parsed_output;
        if acc_corr == FORMAL_CORRESPONDENCE_REVIEW_ATTESTED {
            let (out_obj, out_sha) = live_review_output.ok_or_else(|| {
                CoreError::Validation(format!(
                    "evidence_formal_correspondence_unattested: {field} correspondence_standing '{FORMAL_CORRESPONDENCE_REVIEW_ATTESTED}' requires a live verified structured review output"
                ))
            })?;
            let fc = parse_optional_formal_correspondence(
                &out_obj,
                "evidence_formal_correspondence",
                field,
            )?
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "evidence_formal_correspondence_unattested: {field} verified review output is missing explicit formal_correspondence approval"
                ))
            })?;
            if !fc.approved
                || fc.formal_target_digest != acc_ft_digest
                || fc.assumption_ids != acc_ft_assumptions
            {
                return Err(CoreError::Validation(format!(
                    "evidence_formal_correspondence_unattested: {field} verified review formal_correspondence does not approve formal_target_digest '{acc_ft_digest}' with matching assumptions"
                )));
            }
            if let Some(att_dig) = entry
                .get("formal_correspondence_attestation_digest")
                .and_then(Value::as_str)
                && att_dig != out_sha
            {
                return Err(CoreError::Validation(format!(
                    "evidence_formal_correspondence_unattested: {field} formal_correspondence_attestation_digest '{att_dig}' disagrees with live verified review output '{out_sha}'"
                )));
            }
        }
    }
    Ok((acc_formal_target, scan_delta))
}

#[derive(Clone, Copy)]
enum AuxWalkMode {
    Formal,
    CrossFamily,
}

struct AuxValidationCtx<'a> {
    snap: &'a StoreSnapshot,
    artifacts: &'a ArtifactStore,
    verifier_dir_opt: Option<&'a Path>,
    review_index: crate::review::ReviewSnapshotIndex<'a>,
    link_index: NativeLinkIndex<'a>,
    subject_indexes_by_attempt: BTreeMap<String, DeliveredNativeIndexes<'a>>,
    budget: WitnessWorkBudget,
    // Maps (attempt_id, acceptance_id) -> cross_family_verified for this single validation call.
    authenticated_review_standing: BTreeMap<(String, String), bool>,
    validated_closures: BTreeSet<(String, String)>,
    validated_formal_standing: BTreeSet<(String, String)>,
    validated_formal_subgraphs: BTreeSet<(String, String)>,
    validated_cross_family_subgraphs: BTreeSet<(String, String)>,
    cached_assumptions: BTreeMap<(String, String), Option<BTreeSet<String>>>,
}

impl<'a> AuxValidationCtx<'a> {
    fn new(
        snap: &'a StoreSnapshot,
        artifacts: &'a ArtifactStore,
        verifier_dir_opt: Option<&'a Path>,
    ) -> Self {
        Self {
            snap,
            artifacts,
            verifier_dir_opt,
            review_index: crate::review::ReviewSnapshotIndex::build_from_snapshot(snap),
            link_index: NativeLinkIndex::build_from_snapshot(snap),
            subject_indexes_by_attempt: BTreeMap::new(),
            budget: WitnessWorkBudget::new(MAX_WITNESS_WORK_UNITS),
            authenticated_review_standing: BTreeMap::new(),
            validated_closures: BTreeSet::new(),
            validated_formal_standing: BTreeSet::new(),
            validated_formal_subgraphs: BTreeSet::new(),
            validated_cross_family_subgraphs: BTreeSet::new(),
            cached_assumptions: BTreeMap::new(),
        }
    }

    fn is_subgraph_validated(&self, mode: AuxWalkMode, attempt_id: &str, acc_id: &str) -> bool {
        let key = (attempt_id.to_string(), acc_id.to_string());
        match mode {
            AuxWalkMode::Formal => self.validated_formal_subgraphs.contains(&key),
            AuxWalkMode::CrossFamily => self.validated_cross_family_subgraphs.contains(&key),
        }
    }

    fn mark_subgraph_validated(&mut self, mode: AuxWalkMode, attempt_id: &str, acc_id: &str) {
        if acc_id.is_empty() {
            return;
        }
        let key = (attempt_id.to_string(), acc_id.to_string());
        match mode {
            AuxWalkMode::Formal => {
                self.validated_formal_subgraphs.insert(key);
            }
            AuxWalkMode::CrossFamily => {
                self.validated_cross_family_subgraphs.insert(key);
            }
        }
    }

    fn ensure_cached_subject_index(&mut self, attempt_id: &str) {
        if !self.subject_indexes_by_attempt.contains_key(attempt_id)
            && let Some(stored_native) = self.snap.get_record("native_attempt", attempt_id)
        {
            self.subject_indexes_by_attempt.insert(
                attempt_id.to_string(),
                DeliveredNativeIndexes::build_from_native(stored_native),
            );
        }
    }

    fn resolve_cached_proved_claim(
        &mut self,
        attempt_id: &str,
        parent: &Value,
        acc: &Value,
    ) -> CoreResult<Option<ResolvedNativeProvedClaim>> {
        self.ensure_cached_subject_index(attempt_id);
        let subject_idx_opt = self.subject_indexes_by_attempt.get(attempt_id);
        resolve_native_acceptance_proved_claim_indexed(parent, acc, subject_idx_opt)
    }

    fn resolve_cached_assumptions(
        &mut self,
        attempt_id: &str,
        parent: &Value,
        acc_id: &str,
        acc: &Value,
    ) -> CoreResult<Option<BTreeSet<String>>> {
        self.ensure_cached_subject_index(attempt_id);
        let subject_idx_opt = self.subject_indexes_by_attempt.get(attempt_id);
        if !acc_id.is_empty() {
            let key = (attempt_id.to_string(), acc_id.to_string());
            if let Some(cached) = self.cached_assumptions.get(&key) {
                return Ok(cached.clone());
            }
            let parsed =
                resolve_native_acceptance_assumptions_indexed(parent, acc, subject_idx_opt)?;
            self.cached_assumptions.insert(key, parsed.clone());
            return Ok(parsed);
        }
        resolve_native_acceptance_assumptions_indexed(parent, acc, subject_idx_opt)
    }

    fn ensure_review_standing(
        &mut self,
        field_prefix: &str,
        attempt_id: &str,
        native: &Value,
        acc_id: &str,
        acc: &Value,
        require_cross_family: bool,
    ) -> CoreResult<()> {
        let key = (attempt_id.to_string(), acc_id.to_string());
        if let Some(&already_cf) = self.authenticated_review_standing.get(&key)
            && (!require_cross_family || already_cf)
        {
            return Ok(());
        }
        self.budget.charge(1, "auxiliary_review_standing")?;
        if !self.subject_indexes_by_attempt.contains_key(attempt_id)
            && let Some(stored_native) = self.snap.get_record("native_attempt", attempt_id)
        {
            self.subject_indexes_by_attempt.insert(
                attempt_id.to_string(),
                DeliveredNativeIndexes::build_from_native(stored_native),
            );
        }
        let owned_fallback;
        let subject_idx = if let Some(cached) = self.subject_indexes_by_attempt.get(attempt_id) {
            cached
        } else {
            owned_fallback = DeliveredNativeIndexes::build_from_native(native);
            &owned_fallback
        };
        let parent_indexes = ParentReviewIndexes {
            review: &self.review_index,
            links: &self.link_index,
            subjects: subject_idx,
        };
        let _ = validate_live_native_acceptance_review_standing_indexed(
            field_prefix,
            self.snap,
            self.artifacts,
            native,
            acc,
            require_cross_family,
            Some(parent_indexes),
        )?;
        let prev = self
            .authenticated_review_standing
            .get(&key)
            .copied()
            .unwrap_or(false);
        self.authenticated_review_standing
            .insert(key, prev || require_cross_family);
        Ok(())
    }
}

fn validate_formal_acceptance_standing(
    field: &str,
    attempt_id: &str,
    entry: &Value,
    parent: &Value,
    ctx: &mut AuxValidationCtx<'_>,
    authenticate_closure: bool,
) -> CoreResult<Value> {
    ctx.budget.charge(1, "formal_acceptance_standing")?;
    let acc_id = entry
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "formal_proof_ineligible: {field} solver proof entry is missing id"
            ))
        })?;
    if entry.get("status").and_then(Value::as_str).map(str::trim) != Some(ACCEPTED_STATUS_VALUE) {
        return Err(CoreError::Validation(format!(
            "{field}: formally_checked solver proof entry must have status '{ACCEPTED_STATUS_VALUE}'"
        )));
    }
    if has_disallowed_standing(parent) || has_disallowed_standing(entry) {
        return Err(CoreError::Validation(format!(
            "{field}: solver proof entry has disallowed standing for formally_checked claim"
        )));
    }
    if entry.get("standard").and_then(Value::as_str).map(str::trim)
        != Some(LEAN_KERNEL_STANDARD_VALUE)
    {
        return Err(CoreError::Validation(format!(
            "{field}: formally_checked solver proof entry requires standard '{LEAN_KERNEL_STANDARD_VALUE}'"
        )));
    }
    if entry.get("outcome").and_then(Value::as_str).map(str::trim) != Some("proof") {
        return Err(CoreError::Validation(format!(
            "{field}: formally_checked solver proof entry requires outcome 'proof'"
        )));
    }
    let raw_tier = entry
        .get("isolation_assurance_tier")
        .filter(|value| !value.is_null())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "{field}: formally_checked solver proof entry is missing isolation_assurance_tier"
            ))
        })?;
    let _ = parse_isolation_assurance_tier_value(field, raw_tier)?;
    let raw_standing = entry
        .get("independence_standing")
        .filter(|value| !value.is_null())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "{field}: formally_checked solver proof entry is missing independence_standing"
            ))
        })?;
    let _ = parse_independence_standing_value(field, raw_standing)?;
    let raw_axiom = entry
        .get("axiom_check_status")
        .filter(|value| !value.is_null())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "{field}: formally_checked solver proof entry is missing axiom_check_status"
            ))
        })?;
    let _ = parse_axiom_check_status_value(field, raw_axiom)?;
    let proved_claim = ctx
        .resolve_cached_proved_claim(attempt_id, parent, entry)?
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "formal_claim_mismatch: {field} formally_checked solver proof entry lacks a canonical proved claim statement"
            ))
        })?;
    if !ctx.subject_indexes_by_attempt.contains_key(attempt_id)
        && let Some(stored_native) = ctx.snap.get_record("native_attempt", attempt_id)
    {
        ctx.subject_indexes_by_attempt.insert(
            attempt_id.to_string(),
            DeliveredNativeIndexes::build_from_native(stored_native),
        );
    }
    let owned_fallback;
    let subject_idx = if let Some(cached) = ctx.subject_indexes_by_attempt.get(attempt_id) {
        cached
    } else {
        owned_fallback = DeliveredNativeIndexes::build_from_native(parent);
        &owned_fallback
    };
    let parent_indexes = ParentReviewIndexes {
        review: &ctx.review_index,
        links: &ctx.link_index,
        subjects: subject_idx,
    };
    let acc_formal_target = validate_authenticated_lean_acceptance_in_snapshot(
        ctx.snap,
        Some(ctx.artifacts),
        &AuthenticatedLeanAcceptanceCheck {
            field,
            entry,
            parent,
            expected_claim_statement: Some(&proved_claim.statement),
            expected_assumptions: proved_claim.assumption_ids.as_ref(),
            expected_outcome: "proof",
            expected_route_premises: None,
            require_settled_correspondence: true,
            require_live_review: true,
            require_production: true,
            verifier_dir_opt: ctx.verifier_dir_opt,
            indexes_opt: Some(parent_indexes),
        },
    )?;
    if authenticate_closure {
        authenticate_delivered_native_acceptance_closure_in_ctx(
            field,
            ctx,
            attempt_id,
            parent,
            acc_id,
            false,
        )
        .map_err(|e| {
            CoreError::Validation(format!(
                "formal_proof_ineligible: {field} solver proof entry failed strict closure/review authentication: {e}"
            ))
        })?;
    } else {
        ctx.ensure_review_standing(field, attempt_id, parent, acc_id, entry, false)
            .map_err(|e| {
                CoreError::Validation(format!(
                    "formal_proof_ineligible: {field} solver proof dependency failed review authentication: {e}"
                ))
            })?;
    }
    ctx.validated_formal_standing
        .insert((attempt_id.to_string(), acc_id.to_string()));
    Ok(acc_formal_target)
}

fn build_native_acceptance_index(parent: &Value) -> BTreeMap<&str, &Value> {
    parent
        .get("acceptances")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|a| {
                    a.get("id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|id| (id, a))
                })
                .collect()
        })
        .unwrap_or_default()
}

struct DepWalkInput<'a> {
    field: &'a str,
    attempt_id: &'a str,
    entry: &'a Value,
    parent: &'a Value,
    acc_by_id: &'a BTreeMap<&'a str, &'a Value>,
    mode: AuxWalkMode,
    err_prefix: &'a str,
}

fn walk_native_acceptance_dependencies<F>(
    input: &DepWalkInput<'_>,
    ctx: &mut AuxValidationCtx<'_>,
    mut validate_dep: F,
) -> CoreResult<()>
where
    F: FnMut(&str, &Value, &Value, &mut AuxValidationCtx<'_>) -> CoreResult<()>,
{
    let field = input.field;
    let attempt_id = input.attempt_id;
    let entry = input.entry;
    let parent = input.parent;
    let acc_by_id = input.acc_by_id;
    let mode = input.mode;
    let err_prefix = input.err_prefix;
    enum DepWalkFrame<'a> {
        Visit {
            dep_id: &'a str,
            consumer_id: Option<&'a str>,
        },
        Finish {
            dep_id: &'a str,
        },
    }

    let self_id = entry
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if !self_id.is_empty() && ctx.is_subgraph_validated(mode, attempt_id, self_id) {
        return Ok(());
    }
    let root_assumptions = ctx.resolve_cached_assumptions(attempt_id, parent, self_id, entry)?;
    let mut visiting: BTreeSet<&str> = BTreeSet::new();
    let mut visited: BTreeSet<&str> = BTreeSet::new();
    if !self_id.is_empty() {
        visiting.insert(self_id);
    }
    let mut stack: Vec<DepWalkFrame<'_>> = Vec::new();
    if let Some(raw_deps) = entry.get("dependency_ids").filter(|v| !v.is_null()) {
        let arr = raw_deps.as_array().ok_or_else(|| {
            CoreError::Validation(format!(
                "{err_prefix}: {field} solver proof entry has non-array dependency_ids"
            ))
        })?;
        let mut initial_deps: Vec<&str> = Vec::with_capacity(arr.len());
        for item in arr {
            let dep_id = item
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    CoreError::Validation(format!(
                        "{err_prefix}: {field} solver proof entry has invalid dependency_ids entry"
                    ))
                })?;
            initial_deps.push(dep_id);
        }
        for dep_id in initial_deps.into_iter().rev() {
            stack.push(DepWalkFrame::Visit {
                dep_id,
                consumer_id: None,
            });
        }
    }

    let empty_fallback = BTreeSet::new();
    while let Some(frame) = stack.pop() {
        match frame {
            DepWalkFrame::Finish { dep_id } => {
                visiting.remove(dep_id);
                visited.insert(dep_id);
                ctx.mark_subgraph_validated(mode, attempt_id, dep_id);
            }
            DepWalkFrame::Visit {
                dep_id,
                consumer_id,
            } => {
                ctx.budget.charge(1, "auxiliary_dependency_walk")?;
                if visiting.contains(dep_id) {
                    return Err(CoreError::Validation(format!(
                        "{err_prefix}: {field} dependency cycle involving acceptance '{dep_id}'"
                    )));
                }
                let dep = acc_by_id.get(dep_id).copied().ok_or_else(|| {
                    CoreError::Validation(format!(
                        "{err_prefix}: {field} references unknown dependency acceptance '{dep_id}'"
                    ))
                })?;
                let dep_assumptions =
                    ctx.resolve_cached_assumptions(attempt_id, parent, dep_id, dep)?;
                let consumer_assumptions = match consumer_id {
                    Some(cid) => ctx
                        .cached_assumptions
                        .get(&(attempt_id.to_string(), cid.to_string()))
                        .and_then(Option::as_ref),
                    None => root_assumptions.as_ref(),
                };
                if let Some(ref dep_set) = dep_assumptions {
                    let allowed = consumer_assumptions.unwrap_or(&empty_fallback);
                    let extra: Vec<String> = dep_set.difference(allowed).cloned().collect();
                    if !extra.is_empty() {
                        return Err(CoreError::Validation(format!(
                            "dependency_assumption_leak: {field} dependency acceptance '{dep_id}' requires undisclosed assumptions {extra:?} absent from consuming proof context"
                        )));
                    }
                }
                if visited.contains(dep_id) || ctx.is_subgraph_validated(mode, attempt_id, dep_id) {
                    continue;
                }
                validate_dep(field, dep, parent, ctx)?;
                visiting.insert(dep_id);
                stack.push(DepWalkFrame::Finish { dep_id });
                if let Some(raw_deps) = dep.get("dependency_ids").filter(|v| !v.is_null()) {
                    let arr = raw_deps.as_array().ok_or_else(|| {
                        CoreError::Validation(format!(
                            "{err_prefix}: {field} acceptance '{dep_id}' has non-array dependency_ids"
                        ))
                    })?;
                    let mut next_ids: Vec<&str> = Vec::with_capacity(arr.len());
                    for item in arr {
                        let next_id = item
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .ok_or_else(|| {
                                CoreError::Validation(format!(
                                    "{err_prefix}: {field} acceptance '{dep_id}' has invalid dependency_ids entry"
                                ))
                            })?;
                        next_ids.push(next_id);
                    }
                    for next_id in next_ids.into_iter().rev() {
                        stack.push(DepWalkFrame::Visit {
                            dep_id: next_id,
                            consumer_id: Some(dep_id),
                        });
                    }
                }
            }
        }
    }
    ctx.mark_subgraph_validated(mode, attempt_id, self_id);
    Ok(())
}

fn validate_formal_acceptance(
    field: &str,
    attempt_id: &str,
    entry: &Value,
    parent: &Value,
    claim: &AuxiliaryClaim,
    ctx: &mut AuxValidationCtx<'_>,
) -> CoreResult<()> {
    let proved = ctx
        .resolve_cached_proved_claim(attempt_id, parent, entry)?
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "formal_claim_mismatch: {field} solver proof entry does not establish a canonical proved claim statement"
            ))
        })?;
    let expected_stmt = collapse_whitespace(&claim.statement);
    if proved.statement != expected_stmt {
        return Err(CoreError::Validation(format!(
            "formal_claim_mismatch: {field} solver proof statement does not match auxiliary claim statement"
        )));
    }
    let acc_formal_target =
        validate_formal_acceptance_standing(field, attempt_id, entry, parent, ctx, true)?;
    validate_auxiliary_claim_assumptions(field, claim, proved.assumption_ids.as_ref())?;
    if let Some(ref raw_claim_ft) = claim.formal_target {
        let claim_assumps_opt: Option<BTreeSet<String>> =
            claim.assumption_ids.as_ref().map(|ids| {
                ids.iter()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            });
        let expected_assumps = claim_assumps_opt
            .as_ref()
            .or(proved.assumption_ids.as_ref());
        let claim_ft = canonicalize_formal_target_with_options(
            raw_claim_ft,
            FormalTargetCheckOptions {
                expected_claim_statement: Some(&claim.statement),
                expected_assumptions: expected_assumps,
                expected_outcome: Some("proof"),
                expected_route_premises: None,
                allow_promoted_correspondence: true,
            },
        )?;
        if claim_ft.get("formal_target_digest") != acc_formal_target.get("formal_target_digest") {
            return Err(CoreError::Validation(format!(
                "evidence_formal_target_mismatch: {field} auxiliary claim formal_target disagrees with verified solver acceptance formal_target"
            )));
        }
    }
    let acc_by_id = build_native_acceptance_index(parent);
    walk_native_acceptance_dependencies(
        &DepWalkInput {
            field,
            attempt_id,
            entry,
            parent,
            acc_by_id: &acc_by_id,
            mode: AuxWalkMode::Formal,
            err_prefix: "formal_proof_ineligible",
        },
        ctx,
        |f, dep, par, walk_ctx| {
            let dep_id = dep
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if !dep_id.is_empty()
                && walk_ctx
                    .validated_formal_standing
                    .contains(&(attempt_id.to_string(), dep_id.to_string()))
            {
                return Ok(());
            }
            let _ = validate_formal_acceptance_standing(f, attempt_id, dep, par, walk_ctx, false)?;
            Ok(())
        },
    )
}

fn is_native_attempt_superseded(
    snap: &StoreSnapshot,
    attempt_id: &str,
    native: &Value,
) -> CoreResult<bool> {
    if crate::math_search::is_v2_delivered_native_summary(native) {
        let (standing, _, _) =
            inspect_v2_native_attempt_current_standing(snap, attempt_id, native)?;
        return Ok(standing == NativeAttemptCurrentStanding::Superseded);
    }
    let attack_root = native
        .get("attack_root")
        .and_then(Value::as_str)
        .unwrap_or("");
    let objective_id = native
        .get("objective_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    let Some(current_records) = snap.records.get("native_attempt_current") else {
        return Ok(false);
    };
    let current_key = compute_canonical_digest(&json!({
        "attack_root": attack_root,
        "objective_id": objective_id,
    }))?;
    let Some(current_record) = current_records.get(&current_key) else {
        return Ok(false);
    };
    let current_ptr = current_record
        .value
        .get("native_attempt_digest")
        .and_then(Value::as_str);
    Ok(current_ptr != Some(attempt_id))
}

fn validate_formally_checked_result(
    field: &str,
    claim: &AuxiliaryClaim,
    ctx: &mut AuxValidationCtx<'_>,
) -> CoreResult<()> {
    let ClaimRef::Result { id } = &claim.support_ref else {
        return Err(CoreError::Validation(format!(
            "{field}: formally_checked standing requires a result support_ref referencing a native_attempt"
        )));
    };
    let target_id = require_non_empty_trimmed(&format!("{field}.id"), id)?;
    if let Some(native) = ctx.snap.get_record("native_attempt", target_id) {
        if is_native_attempt_superseded(ctx.snap, target_id, native)? {
            return Err(CoreError::Validation(format!(
                "problem_attempt_superseded: native_attempt '{target_id}' is not the latest delivered snapshot"
            )));
        }
        validate_optional_formal_guards(field, native)?;
        let acceptances = native
            .get("acceptances")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        let accepted: Vec<&Value> = acceptances
            .iter()
            .filter(|acc| {
                acc.get("status").and_then(Value::as_str).map(str::trim)
                    == Some(ACCEPTED_STATUS_VALUE)
            })
            .collect();
        if accepted.is_empty() {
            return Err(CoreError::Validation(format!(
                "{field}: native_attempt '{target_id}' has no accepted solver proof entry"
            )));
        }
        // Whole-attempt formal citation requires every accepted entry (and its transitive
        // dependency chain) to hold full formal standing, preventing partial proof trees.
        // Build the acceptance index once, verify per-entry formal/Lean standing, authenticate the
        // whole-attempt credit closure in one O(V + E) batch pass, and reuse memoized subgraph
        // standing across seeds (P1-6).
        let acc_by_id = build_native_acceptance_index(native);
        let accepted_ids: Vec<&str> = accepted
            .iter()
            .map(|acc| {
                acc.get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        CoreError::Validation(format!(
                            "formal_proof_ineligible: {field} accepted solver entry missing id"
                        ))
                    })
            })
            .collect::<CoreResult<Vec<&str>>>()?;
        // Validate the first entry's own Lean/outcome standing before batch closure checks so
        // per-entry outcome/verifier errors surface directly, then authenticate all accepted
        // credit closures in one O(V + E) batch pass before finishing the remaining entries (P1-6).
        let first_acc = accepted[0];
        let first_acc_id = accepted_ids[0];
        if !ctx
            .validated_formal_standing
            .contains(&(target_id.to_string(), first_acc_id.to_string()))
        {
            let _ = validate_formal_acceptance_standing(
                field, target_id, first_acc, native, ctx, false,
            )?;
        }
        authenticate_delivered_native_acceptance_closures_batch_in_ctx(
            field,
            ctx,
            target_id,
            native,
            &acc_by_id,
            &accepted_ids,
            false,
        )
        .map_err(|e| {
            CoreError::Validation(format!(
                "formal_proof_ineligible: {field} solver proof entries failed strict closure/review authentication: {e}"
            ))
        })?;
        for acc in &accepted {
            let acc_id = acc
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if acc_id.is_empty()
                || !ctx
                    .validated_formal_standing
                    .contains(&(target_id.to_string(), acc_id.to_string()))
            {
                let _ =
                    validate_formal_acceptance_standing(field, target_id, acc, native, ctx, false)?;
            }
            walk_native_acceptance_dependencies(
                &DepWalkInput {
                    field,
                    attempt_id: target_id,
                    entry: acc,
                    parent: native,
                    acc_by_id: &acc_by_id,
                    mode: AuxWalkMode::Formal,
                    err_prefix: "formal_proof_ineligible",
                },
                ctx,
                |f, dep, par, walk_ctx| {
                    let dep_id = dep
                        .get("id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .unwrap_or("");
                    if !dep_id.is_empty()
                        && walk_ctx
                            .validated_formal_standing
                            .contains(&(target_id.to_string(), dep_id.to_string()))
                    {
                        return Ok(());
                    }
                    let _ = validate_formal_acceptance_standing(
                        f, target_id, dep, par, walk_ctx, false,
                    )?;
                    Ok(())
                },
            )?;
        }
        let expected_stmt = collapse_whitespace(&claim.statement);
        let mut matched = false;
        let mut first_matching_err: Option<CoreError> = None;
        for acc in &accepted {
            match ctx.resolve_cached_proved_claim(target_id, native, acc) {
                Ok(Some(proved)) if proved.statement == expected_stmt => {
                    validate_formal_acceptance(field, target_id, acc, native, claim, ctx)?;
                    matched = true;
                    break;
                }
                Ok(_) => {}
                Err(err) => {
                    if first_matching_err.is_none() {
                        first_matching_err = Some(err);
                    }
                }
            }
        }
        if matched {
            validate_native_attempt_delivery_event_and_omissions(
                ctx.snap,
                Some(ctx.artifacts),
                Some(target_id),
                native,
                is_v2_delivered_native_summary(native),
            )?;
            return Ok(());
        }
        if let Some(err) = first_matching_err {
            return Err(err);
        }
        return Err(CoreError::Validation(format!(
            "formal_claim_mismatch: {field} native_attempt '{target_id}' has no formally checked proof matching auxiliary claim statement"
        )));
    }

    let matches = collect_native_attempt_acceptances(ctx.snap, target_id);
    if matches.is_empty() {
        return Err(CoreError::Validation(format!(
            "{field}: result '{target_id}' does not match any native_attempt record or acceptance"
        )));
    }
    let mut current_matches = Vec::new();
    for (attempt_id, native, acc) in matches {
        if !is_native_attempt_superseded(ctx.snap, attempt_id, native)? {
            current_matches.push((attempt_id, native, acc));
        }
    }
    if current_matches.is_empty() {
        return Err(CoreError::Validation(format!(
            "problem_attempt_superseded: acceptance '{target_id}' belongs only to a superseded native_attempt"
        )));
    }
    let distinct_attempts: BTreeSet<&str> = current_matches
        .iter()
        .map(|(attempt_id, _, _)| *attempt_id)
        .collect();
    if distinct_attempts.len() > 1 {
        return Err(CoreError::Validation(format!(
            "{field}: acceptance '{target_id}' is ambiguous across multiple current native_attempt records"
        )));
    }
    let &[(attempt_id, native, acc)] = current_matches.as_slice() else {
        return Err(CoreError::Validation(format!(
            "{field}: acceptance '{target_id}' appears multiple times in current native_attempt"
        )));
    };
    validate_optional_formal_guards(field, native)?;
    validate_formal_acceptance(field, attempt_id, acc, native, claim, ctx)?;
    validate_native_attempt_delivery_event_and_omissions(
        ctx.snap,
        Some(ctx.artifacts),
        Some(attempt_id),
        native,
        is_v2_delivered_native_summary(native),
    )
}

fn read_strict_json_file(path: &Path, max_bytes: u64) -> CoreResult<Value> {
    let bytes = read_regular_file_capped(path, max_bytes)?;
    let text = String::from_utf8(bytes).map_err(|err| {
        CoreError::Validation(format!("{} is not valid UTF-8: {err}", path.display()))
    })?;
    parse_strict_json(&text, DEFAULT_JSON_MAX_DEPTH)
}

fn is_github_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("github.com") || host.eq_ignore_ascii_case("www.github.com")
}

fn has_github_host(raw_url: &str) -> bool {
    Url::parse(raw_url)
        .ok()
        .and_then(|parsed| parsed.host_str().map(is_github_host))
        .unwrap_or(false)
}

fn is_github_line_anchor(anchor: &str) -> bool {
    let mut parts = anchor.split("-L");
    let Some(start) = parts.next() else {
        return false;
    };
    if start.is_empty() || !start.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    match (parts.next(), parts.next()) {
        (None, None) => true,
        (Some(end), None) => !end.is_empty() && end.bytes().all(|byte| byte.is_ascii_digit()),
        _ => false,
    }
}

fn strip_github_line_anchor(locator: &str) -> &str {
    locator
        .split_once("#L")
        .filter(|(_, anchor)| is_github_line_anchor(anchor))
        .map_or(locator, |(base, _)| base)
}

fn parse_raw_github_base_url(raw_github_base: Option<&str>) -> CoreResult<Url> {
    let candidate = raw_github_base.unwrap_or(DEFAULT_RAW_GITHUB_BASE_URL);
    let trimmed = candidate.trim_end_matches('/');
    let parsed = Url::parse(trimmed).map_err(|err| {
        CoreError::Validation(format!("invalid raw_github_base '{candidate}': {err}"))
    })?;
    if !matches!(parsed.scheme(), "http" | "https")
        || parsed.host_str().is_none_or(str::is_empty)
        || parsed.port() == Some(0)
    {
        return Err(CoreError::Validation(format!(
            "raw_github_base '{candidate}' must be an http:// or https:// URL with a host"
        )));
    }
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(CoreError::Validation(format!(
            "raw_github_base '{candidate}' must not contain userinfo, query, or fragment"
        )));
    }
    Ok(parsed)
}

fn validate_https_posted_link(field: &str, raw: &str) -> CoreResult<()> {
    if count_utf16_units(raw) > POSTED_LINK_MAX_UTF16_LEN {
        return Err(CoreError::Validation(format!(
            "{field} exceeds {POSTED_LINK_MAX_UTF16_LEN} UTF-16 code units"
        )));
    }
    if raw
        .chars()
        .any(|ch| ch.is_whitespace() || ch.is_control() || is_format_char(ch))
    {
        return Err(CoreError::Validation(format!(
            "{field} contains disallowed whitespace or control character"
        )));
    }
    if !raw.starts_with("https://") || raw.starts_with("https:///") {
        return Err(CoreError::Validation(format!(
            "{field} must be a valid https:// URL"
        )));
    }
    let parsed = Url::parse(raw)
        .map_err(|err| CoreError::Validation(format!("{field} is not a valid URL: {err}")))?;
    let host = parsed
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| CoreError::Validation(format!("{field} must include a host")))?;
    if parsed.scheme() != "https" || parsed.port() == Some(0) {
        return Err(CoreError::Validation(format!(
            "{field} must be a valid https:// URL"
        )));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(CoreError::Validation(format!(
            "{field} must not include embedded userinfo"
        )));
    }
    if is_github_host(host) {
        let _ = validate_pinned_github_url(field, raw, true)?;
    }
    Ok(())
}

fn parse_github_locator(locator: &str) -> ParsedGithubLocator<'_> {
    let Some(without_prefix) = locator.strip_prefix("https://github.com/") else {
        return ParsedGithubLocator::Other;
    };
    let without_fragment = without_prefix.split('#').next().unwrap_or("");
    let mut parts = without_fragment.splitn(5, '/');
    let (Some(owner), Some(repo), Some(kind), Some(commit_sha), Some(file_path)) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return ParsedGithubLocator::Other;
    };
    match kind {
        "blob" if !file_path.is_empty() => ParsedGithubLocator::Blob(PinnedGithubBlobLocator {
            owner,
            repo,
            commit_sha,
            file_path,
        }),
        "tree" => ParsedGithubLocator::Tree,
        _ => ParsedGithubLocator::Other,
    }
}

fn resolve_github_blob_for_remote_verify(locator: &str) -> CoreResult<PinnedGithubBlobLocator<'_>> {
    match parse_github_locator(locator) {
        ParsedGithubLocator::Blob(blob) => Ok(blob),
        ParsedGithubLocator::Tree => Err(CoreError::Usage(format!(
            "cannot verify raw bytes for GitHub tree URL '{locator}'; supply a pinned /blob/ URL"
        ))),
        ParsedGithubLocator::Other => Err(CoreError::Usage(format!(
            "cannot verify raw bytes for non-blob GitHub URL '{locator}'; supply a pinned /blob/ URL"
        ))),
    }
}

async fn verify_remote_raw_github_bytes(
    http_client: &mut Option<Client>,
    raw_base_url: &Url,
    blob: &PinnedGithubBlobLocator<'_>,
    local_bytes: &[u8],
    claim_id: &str,
) -> CoreResult<()> {
    let base_str = raw_base_url.as_str().trim_end_matches('/');
    let raw_url_str = format!(
        "{base_str}/{}/{}/{}/{}",
        blob.owner, blob.repo, blob.commit_sha, blob.file_path
    );
    let raw_url = Url::parse(&raw_url_str).map_err(|err| {
        CoreError::Validation(format!(
            "invalid raw GitHub URL '{raw_url_str}' for claim '{claim_id}': {err}"
        ))
    })?;
    if !has_matching_origin(raw_base_url, &raw_url) {
        return Err(CoreError::Validation(format!(
            "raw GitHub URL for claim '{claim_id}' does not match configured raw_github_base origin"
        )));
    }
    if http_client.is_none() {
        let user_agent = format!("exactory-cli/{CLI_VERSION_STR}");
        *http_client = Some(build_no_redirect_client(
            &user_agent,
            Duration::from_secs(RAW_FETCH_TIMEOUT_SECS),
        )?);
    }
    let Some(client) = http_client.as_ref() else {
        return Err(CoreError::Network("HTTP client unavailable".into()));
    };
    let mut response =
        send_same_origin_request(client, Method::GET, &raw_url, HeaderMap::new(), None).await?;
    if response.status() != StatusCode::OK {
        return Err(CoreError::Validation(format!(
            "claim_link_remote_status: raw GitHub fetch for claim '{claim_id}' returned HTTP {}",
            response.status().as_u16()
        )));
    }
    if let Some(content_len) = response.content_length()
        && content_len > MAX_CLAIM_ARTIFACT_BYTES
    {
        return Err(CoreError::Validation(format!(
            "claim_link_remote_too_large: remote artifact for claim '{claim_id}' exceeds {MAX_CLAIM_ARTIFACT_BYTES} bytes"
        )));
    }
    let mut remote_bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|err| {
        CoreError::Network(format!(
            "failed reading raw GitHub response body for claim '{claim_id}': {}",
            truncate_error_body(&err.without_url().to_string(), REMOTE_ERROR_MAX_CHARS)
        ))
    })? {
        let next_len = (remote_bytes.len() as u64)
            .checked_add(chunk.len() as u64)
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "remote artifact size overflow for claim '{claim_id}'"
                ))
            })?;
        if next_len > MAX_CLAIM_ARTIFACT_BYTES {
            return Err(CoreError::Validation(format!(
                "claim_link_remote_too_large: remote artifact for claim '{claim_id}' exceeds {MAX_CLAIM_ARTIFACT_BYTES} bytes"
            )));
        }
        remote_bytes.extend_from_slice(&chunk);
    }
    if remote_bytes != local_bytes {
        return Err(CoreError::Validation(format!(
            "claim_link_remote_mismatch: remote raw bytes for claim '{claim_id}' do not match local file"
        )));
    }
    Ok(())
}

#[must_use]
pub fn compute_audit_outcome(checks: &[FalsificationProbe]) -> AuditOutcome {
    if checks
        .iter()
        .any(|probe| probe.result == AuditOutcome::Refuted)
    {
        AuditOutcome::Refuted
    } else if !checks.is_empty()
        && checks
            .iter()
            .all(|probe| probe.result == AuditOutcome::Survived)
    {
        AuditOutcome::Survived
    } else {
        AuditOutcome::Inconclusive
    }
}

fn resolve_active_verified_route(snap: &StoreSnapshot, route_id: &str) -> Option<(String, String)> {
    let route = snap.get_record("review_route", route_id)?;
    let state = assess_route_state(snap, route_id).ok()?;
    if state.get("context_status").and_then(Value::as_str) != Some("verified_for_route")
        || state.get("retired").and_then(Value::as_bool) == Some(true)
    {
        return None;
    }
    let adapter = route
        .get("adapter")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let model = route
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let endpoint = route.get("endpoint").and_then(Value::as_str);
    let lineage = resolve_model_lineage(&adapter, model, endpoint);
    Some((adapter, lineage.model_family))
}

fn parse_strict_author_families(raw: &Value) -> Option<BTreeSet<String>> {
    let lineages = validate_authoring_provenance(raw).ok()?;
    if lineages.is_empty() {
        return None;
    }
    let mut families = BTreeSet::new();
    for entry in lineages {
        let family = entry.model_family.trim().to_ascii_lowercase();
        if family.is_empty() || family == "unknown" {
            // Incomplete or unknown lineage fails closed so known co-authors never mask unknown ones (P0-6).
            return None;
        }
        families.insert(family);
    }
    if families.is_empty() {
        None
    } else {
        Some(families)
    }
}

fn resolve_current_subject_author_families(snap: &StoreSnapshot) -> Option<BTreeSet<String>> {
    // Resolve authors strictly for the current subject (selected/latest statement, or workspace meta only
    // when no statement exists) so historical statements can never mask missing current provenance (P0-6).
    let current_subject = if let Some(sel) = snap.get_record("problem_selection", "current") {
        let sid = sel
            .get("statement_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        snap.get_record("problem_statement", sid)?
    } else if snap
        .records
        .get("problem_statement")
        .is_some_and(|m| !m.is_empty())
    {
        snap.find_latest_record("problem_statement")?
    } else {
        snap.get_record("problem_meta", "workspace")?
    };
    let raw = current_subject
        .get("authoring_provenance")
        .filter(|v| !v.is_null())?;
    parse_strict_author_families(raw)
}

const AFFIRMATIVE_CLAIM_DECISIONS: &[&str] = &[
    "approve",
    "approved",
    "verified",
    "supported",
    "sufficient",
    "pass",
];

fn has_consistent_affirmative_claim_decision(obj: &serde_json::Map<String, Value>) -> bool {
    let parse_opt = |key: &str| -> Result<Option<String>, ()> {
        match obj.get(key) {
            None => Ok(None),
            Some(Value::String(s)) => {
                let norm = s.trim().to_ascii_lowercase();
                if norm.is_empty() {
                    Err(())
                } else {
                    Ok(Some(norm))
                }
            }
            Some(_) => Err(()),
        }
    };
    let Ok(dec) = parse_opt("decision") else {
        return false;
    };
    let Ok(ver) = parse_opt("verdict") else {
        return false;
    };
    match (dec, ver) {
        (Some(d), Some(v)) => d == v && AFFIRMATIVE_CLAIM_DECISIONS.contains(&d.as_str()),
        (Some(d), None) | (None, Some(d)) => AFFIRMATIVE_CLAIM_DECISIONS.contains(&d.as_str()),
        (None, None) => false,
    }
}

fn has_explicit_empty_blocking_objections(obj: &serde_json::Map<String, Value>) -> bool {
    matches!(
        obj.get("blocking_objections"),
        Some(Value::Array(items)) if items.is_empty()
    )
}

fn normalize_auxiliary_claim_assumptions(raw: Option<&[String]>) -> Vec<String> {
    let mut set = BTreeSet::new();
    if let Some(items) = raw {
        for item in items {
            let trimmed = item.trim();
            if !trimmed.is_empty() {
                set.insert(trimmed.to_string());
            }
        }
    }
    set.into_iter().collect()
}

pub fn compute_auxiliary_claim_digest(claim: &AuxiliaryClaim) -> CoreResult<String> {
    let normalized_assumptions =
        normalize_auxiliary_claim_assumptions(claim.assumption_ids.as_deref());
    compute_canonical_digest(&json!({
        "schema_version": 2,
        "id": claim.id.trim(),
        "statement": collapse_whitespace(&claim.statement),
        "assumption_ids": normalized_assumptions,
        "support_ref": claim.support_ref,
    }))
}

fn compute_auxiliary_claim_digest_v1_unconditional(claim: &AuxiliaryClaim) -> CoreResult<String> {
    compute_canonical_digest(&json!({
        "id": claim.id.trim(),
        "statement": collapse_whitespace(&claim.statement),
        "support_ref": claim.support_ref,
    }))
}

enum ParsedReviewSupportRef<'a> {
    Reading {
        reading_id: &'a str,
        version_id: &'a str,
        locator: Option<&'a str>,
    },
    CasArtifact {
        sha256: &'a str,
    },
    Computation {
        id: &'a str,
    },
    Result {
        id: &'a str,
    },
}

fn parse_review_entry_support_ref<'a>(
    entry: &'a serde_json::Map<String, Value>,
) -> Result<ParsedReviewSupportRef<'a>, ()> {
    let support_obj = match entry.get("support_ref") {
        None | Some(Value::Null) => None,
        Some(Value::Object(m)) => Some(m),
        Some(_) => return Err(()),
    };
    let parse_strict_opt_str = |val: Option<&'a Value>| -> Result<Option<&'a str>, ()> {
        match val {
            None => Ok(None),
            Some(v) => v
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(Some)
                .ok_or(()),
        }
    };
    let parse_nullable_opt_str = |val: Option<&'a Value>| -> Result<Option<&'a str>, ()> {
        match val {
            None | Some(Value::Null) => Ok(None),
            Some(v) => v
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(Some)
                .ok_or(()),
        }
    };
    let read_consistent = |key: &str| -> Result<Option<&'a str>, ()> {
        let from_obj = parse_strict_opt_str(support_obj.and_then(|o| o.get(key)))?;
        let from_top = parse_strict_opt_str(entry.get(key))?;
        match (from_obj, from_top) {
            (Some(a), Some(b)) if a != b => Err(()),
            (Some(a), _) => Ok(Some(a)),
            (None, Some(b)) => Ok(Some(b)),
            (None, None) => Ok(None),
        }
    };
    let read_consistent_nullable = |key: &str| -> Result<Option<&'a str>, ()> {
        let from_obj = parse_nullable_opt_str(support_obj.and_then(|o| o.get(key)))?;
        let from_top = parse_nullable_opt_str(entry.get(key))?;
        match (from_obj, from_top) {
            (Some(a), Some(b)) if a != b => Err(()),
            (Some(a), _) => Ok(Some(a)),
            (None, Some(b)) => Ok(Some(b)),
            (None, None) => Ok(None),
        }
    };
    let kind_opt = parse_strict_opt_str(support_obj.and_then(|o| o.get("kind")))?;
    if let Some(k) = kind_opt
        && !matches!(k, "reading" | "cas_artifact" | "computation" | "result")
    {
        return Err(());
    }
    let reading_id = read_consistent("reading_id")?;
    let version_id = read_consistent("version_id")?;
    let locator = read_consistent_nullable("locator")?;
    let sha256 = read_consistent("sha256")?;
    let artifact_sha256 = read_consistent("artifact_sha256")?;
    let resolved_sha = match (sha256, artifact_sha256) {
        (Some(a), Some(b)) if a != b => return Err(()),
        (Some(a), _) | (None, Some(a)) => Some(a),
        (None, None) => None,
    };
    let computation_id = read_consistent("computation_id")?;
    let result_id = read_consistent("result_id")?;
    let support_generic_id = parse_strict_opt_str(support_obj.and_then(|o| o.get("id")))?;

    let inferred_kind = match kind_opt {
        Some(k) => k,
        None => {
            if support_generic_id.is_some() {
                return Err(());
            }
            let present_kinds =
                usize::from(reading_id.is_some() || version_id.is_some() || locator.is_some())
                    + usize::from(resolved_sha.is_some())
                    + usize::from(computation_id.is_some())
                    + usize::from(result_id.is_some());
            if present_kinds != 1 {
                return Err(());
            }
            if reading_id.is_some() || version_id.is_some() || locator.is_some() {
                "reading"
            } else if resolved_sha.is_some() {
                "cas_artifact"
            } else if computation_id.is_some() {
                "computation"
            } else {
                "result"
            }
        }
    };

    match inferred_kind {
        "reading" => {
            if resolved_sha.is_some()
                || computation_id.is_some()
                || result_id.is_some()
                || support_generic_id.is_some()
            {
                return Err(());
            }
            let (Some(rid), Some(vid)) = (reading_id, version_id) else {
                return Err(());
            };
            Ok(ParsedReviewSupportRef::Reading {
                reading_id: rid,
                version_id: vid,
                locator,
            })
        }
        "cas_artifact" => {
            if reading_id.is_some()
                || version_id.is_some()
                || locator.is_some()
                || computation_id.is_some()
                || result_id.is_some()
                || support_generic_id.is_some()
            {
                return Err(());
            }
            let Some(sha) = resolved_sha else {
                return Err(());
            };
            Ok(ParsedReviewSupportRef::CasArtifact { sha256: sha })
        }
        "computation" => {
            if reading_id.is_some()
                || version_id.is_some()
                || locator.is_some()
                || resolved_sha.is_some()
                || result_id.is_some()
            {
                return Err(());
            }
            let id = match (computation_id, support_generic_id) {
                (Some(a), Some(b)) if a != b => return Err(()),
                (Some(a), _) | (None, Some(a)) => a,
                (None, None) => return Err(()),
            };
            Ok(ParsedReviewSupportRef::Computation { id })
        }
        "result" => {
            if reading_id.is_some()
                || version_id.is_some()
                || locator.is_some()
                || resolved_sha.is_some()
                || computation_id.is_some()
            {
                return Err(());
            }
            let id = match (result_id, support_generic_id) {
                (Some(a), Some(b)) if a != b => return Err(()),
                (Some(a), _) | (None, Some(a)) => a,
                (None, None) => return Err(()),
            };
            Ok(ParsedReviewSupportRef::Result { id })
        }
        _ => Err(()),
    }
}

fn review_entry_matches_claim_support(
    entry: &serde_json::Map<String, Value>,
    support_ref: &ClaimRef,
) -> bool {
    let Ok(parsed) = parse_review_entry_support_ref(entry) else {
        return false;
    };
    match (parsed, support_ref) {
        (
            ParsedReviewSupportRef::Reading {
                reading_id: got_rid,
                version_id: got_vid,
                locator: got_loc,
            },
            ClaimRef::Reading {
                reading_id,
                version_id,
                locator,
            },
        ) => {
            if got_rid != reading_id.trim() || got_vid != version_id.trim() {
                return false;
            }
            let expected_loc = locator.trim();
            if expected_loc.is_empty() {
                got_loc.is_none()
            } else {
                got_loc == Some(expected_loc)
            }
        }
        (
            ParsedReviewSupportRef::CasArtifact { sha256: got_sha },
            ClaimRef::CasArtifact { sha256, .. },
        ) => got_sha == sha256.trim(),
        (ParsedReviewSupportRef::Computation { id: got_id }, ClaimRef::Computation { id }) => {
            got_id == id.trim()
        }
        (ParsedReviewSupportRef::Result { id: got_id }, ClaimRef::Result { id }) => {
            got_id == id.trim()
        }
        _ => false,
    }
}

fn parse_entry_claim_id(entry: &serde_json::Map<String, Value>) -> Result<Option<&str>, ()> {
    let parse_opt = |key: &str| -> Result<Option<&str>, ()> {
        match entry.get(key) {
            None => Ok(None),
            Some(v) => v
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(Some)
                .ok_or(()),
        }
    };
    let primary = parse_opt("claim_id")?;
    let alias = parse_opt("auxiliary_claim_id")?;
    match (primary, alias) {
        (Some(a), Some(b)) if a != b => Err(()),
        (Some(a), _) => Ok(Some(a)),
        (None, Some(b)) => Ok(Some(b)),
        (None, None) => Ok(None),
    }
}

fn parse_optional_entry_assumptions(
    entry: &serde_json::Map<String, Value>,
) -> Result<Option<Vec<String>>, ()> {
    let Some(raw) = entry.get("assumption_ids") else {
        return Ok(None);
    };
    let Some(arr) = raw.as_array() else {
        return Err(());
    };
    let mut set = BTreeSet::new();
    for item in arr {
        let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
            return Err(());
        };
        set.insert(s.to_string());
    }
    Ok(Some(set.into_iter().collect()))
}

fn parse_optional_entry_claim_digest<'a>(
    entry: &'a serde_json::Map<String, Value>,
) -> Result<Option<&'a str>, ()> {
    let parse_opt = |key: &str| -> Result<Option<&'a str>, ()> {
        match entry.get(key) {
            None => Ok(None),
            Some(val) => val
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(Some)
                .ok_or(()),
        }
    };
    let primary = parse_opt("claim_digest")?;
    let alias = parse_opt("auxiliary_claim_digest")?;
    match (primary, alias) {
        (Some(a), Some(b)) if a != b => Err(()),
        (Some(a), _) => Ok(Some(a)),
        (None, Some(b)) => Ok(Some(b)),
        (None, None) => Ok(None),
    }
}

fn review_entry_affirmatively_approves_claim(
    entry: &serde_json::Map<String, Value>,
    claim: &AuxiliaryClaim,
    expected_claim_digest_v2: &str,
    expected_claim_digest_v1: &str,
    expected_assumptions: &[String],
    expected_stmt_norm: &str,
    expected_stmt_sha: &str,
) -> bool {
    if !has_explicit_empty_blocking_objections(entry) {
        return false;
    }
    if !has_consistent_affirmative_claim_decision(entry) {
        return false;
    }
    let Ok(Some(entry_claim_id)) = parse_entry_claim_id(entry) else {
        return false;
    };
    if entry_claim_id != claim.id.trim() {
        return false;
    }
    let Ok(entry_assumptions) = parse_optional_entry_assumptions(entry) else {
        return false;
    };
    let Ok(entry_claim_digest) = parse_optional_entry_claim_digest(entry) else {
        return false;
    };

    let mut has_statement_binding = false;
    let mut has_v2_assumption_bound_digest = false;
    if let Some(raw_stmt) = entry.get("statement") {
        let Some(stmt_str) = raw_stmt.as_str() else {
            return false;
        };
        if collapse_whitespace(stmt_str) != expected_stmt_norm {
            return false;
        }
        has_statement_binding = true;
    }
    if let Some(raw_stmt_dig) = entry.get("statement_digest") {
        let Some(dig_str) = raw_stmt_dig.as_str().map(str::trim) else {
            return false;
        };
        if dig_str != expected_stmt_sha {
            return false;
        }
        has_statement_binding = true;
    }
    if let Some(dig_str) = entry_claim_digest {
        if dig_str == expected_claim_digest_v2 {
            has_statement_binding = true;
            has_v2_assumption_bound_digest = true;
        } else if expected_assumptions.is_empty() && dig_str == expected_claim_digest_v1 {
            // Legacy v1 claim_digest (prior to assumption_ids) is admitted ONLY for unconditional claims.
            has_statement_binding = true;
        } else {
            return false;
        }
    }
    if !has_statement_binding {
        return false;
    }
    // Enforce exact assumption-context agreement across both digest-bound and statement-bound reviews (P0-2).
    if expected_assumptions.is_empty() {
        if entry_assumptions.as_ref().is_some_and(|ea| !ea.is_empty()) {
            return false;
        }
    } else if has_v2_assumption_bound_digest {
        if let Some(ref ea) = entry_assumptions
            && ea.as_slice() != expected_assumptions
        {
            return false;
        }
    } else if entry_assumptions.as_deref() != Some(expected_assumptions) {
        return false;
    }
    review_entry_matches_claim_support(entry, &claim.support_ref)
}

fn has_verified_claim_bound_review(
    snap: &StoreSnapshot,
    artifacts: &ArtifactStore,
    claim: &AuxiliaryClaim,
) -> bool {
    let trimmed_id = claim.id.trim();
    if trimmed_id.is_empty() {
        return false;
    }
    // Fail closed when current subject author lineage is missing or incomplete (P0-6).
    let Some(author_families) = resolve_current_subject_author_families(snap) else {
        return false;
    };
    let Ok(expected_claim_digest_v2) = compute_auxiliary_claim_digest(claim) else {
        return false;
    };
    let Ok(expected_claim_digest_v1) = compute_auxiliary_claim_digest_v1_unconditional(claim)
    else {
        return false;
    };
    let expected_assumptions =
        normalize_auxiliary_claim_assumptions(claim.assumption_ids.as_deref());
    let expected_stmt_norm = collapse_whitespace(&claim.statement);
    let expected_stmt_sha = compute_sha256_hex(expected_stmt_norm.as_bytes());

    let Some(assignments) = snap.records.get("review_assignment") else {
        return false;
    };
    let review_index = crate::review::ReviewSnapshotIndex::build_from_snapshot(snap);
    assignments.iter().any(|(asg_id, stored_asg)| {
        let assignment = &stored_asg.value;
        if review_index.is_assignment_superseded(asg_id) {
            return false;
        }
        let Ok((asg_state, _)) =
            crate::review::assess_assignment_state_indexed(&review_index, asg_id)
        else {
            return false;
        };
        if asg_state.get("ready").and_then(Value::as_bool) != Some(true) {
            return false;
        }
        let Some(selected_attempt_id) = asg_state
            .get("attempt_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return false;
        };
        let selected_record_kind = match asg_state
            .get("attempt_record_kind")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some("review_output_correction") => "review_output_correction",
            _ => "review_attempt",
        };
        let selected_record = snap.get_record(selected_record_kind, selected_attempt_id);
        let Some(selected_rec) = selected_record else {
            return false;
        };
        let route_id = selected_rec
            .get("route_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                assignment
                    .get("route_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            });
        let Some(route_id) = route_id else {
            return false;
        };
        let Some((adapter, route_family)) = resolve_active_verified_route(snap, route_id) else {
            return false;
        };
        if route_family.is_empty()
            || route_family == "unknown"
            || author_families.contains(&route_family)
        {
            return false;
        }
        if !is_context_evidence_verified(selected_rec, Some(&adapter), false) {
            return false;
        }
        let Some(output_val) = asg_state.get("output").filter(|v| !v.is_null()) else {
            return false;
        };
        let Ok(output_ref) = serde_json::from_value::<ArtifactRef>(output_val.clone()) else {
            return false;
        };
        let Ok(output_bytes) = artifacts.read_verified(&output_ref) else {
            return false;
        };
        let Ok(output_str) = std::str::from_utf8(&output_bytes) else {
            return false;
        };
        let Ok(parsed) = parse_strict_json(output_str.trim(), DEFAULT_JSON_MAX_DEPTH) else {
            return false;
        };
        let Some(output_obj) = parsed.as_object() else {
            return false;
        };
        if !has_explicit_empty_blocking_objections(output_obj) {
            return false;
        }
        if !has_consistent_affirmative_claim_decision(output_obj) {
            return false;
        }
        // Scan ALL entries addressing this claim across top-level, claims, and claim_reviews;
        // strictly reject malformed or contradictory claim_id/auxiliary_claim_id aliases before
        // filtering, and require exactly one unambiguous affirmative entry (P0-6, P1-C).
        let mut matching_entries: Vec<&serde_json::Map<String, Value>> = Vec::new();
        let Ok(top_claim_id) = parse_entry_claim_id(output_obj) else {
            return false;
        };
        if top_claim_id == Some(trimmed_id) {
            matching_entries.push(output_obj);
        }
        for list_key in ["claims", "claim_reviews"] {
            if let Some(raw_list) = output_obj.get(list_key).filter(|v| !v.is_null()) {
                let Some(items) = raw_list.as_array() else {
                    return false;
                };
                for item in items {
                    let Some(entry) = item.as_object() else {
                        return false;
                    };
                    let Ok(item_claim_id) = parse_entry_claim_id(entry) else {
                        return false;
                    };
                    if item_claim_id == Some(trimmed_id) {
                        matching_entries.push(entry);
                    }
                }
            }
        }
        matching_entries.len() == 1
            && review_entry_affirmatively_approves_claim(
                matching_entries[0],
                claim,
                &expected_claim_digest_v2,
                &expected_claim_digest_v1,
                &expected_assumptions,
                &expected_stmt_norm,
                &expected_stmt_sha,
            )
    })
}

struct ResolvedNativeProvedClaim {
    statement: String,
    assumption_ids: Option<BTreeSet<String>>,
}

fn extract_claim_statement_text(val: &Value) -> Option<String> {
    val.as_str()
        .or_else(|| val.get("statement").and_then(Value::as_str))
        .map(collapse_whitespace)
        .filter(|s| !s.is_empty())
}

fn extract_optional_assumption_set(val: &Value) -> CoreResult<Option<BTreeSet<String>>> {
    let Some(raw) = val.get("assumption_ids").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let arr = raw.as_array().ok_or_else(|| {
        CoreError::Validation(
            "native_claim_conflict: claim assumption_ids must be an array of strings".into(),
        )
    })?;
    let mut set = BTreeSet::new();
    for item in arr {
        let s = item
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CoreError::Validation(
                    "native_claim_conflict: claim assumption_ids entries must be non-empty strings"
                        .into(),
                )
            })?;
        set.insert(s.to_string());
    }
    Ok(Some(set))
}

fn resolve_native_acceptance_assumptions_indexed(
    native: &Value,
    acc: &Value,
    subject_idx_opt: Option<&DeliveredNativeIndexes<'_>>,
) -> CoreResult<Option<BTreeSet<String>>> {
    let mut collected: Vec<BTreeSet<String>> = Vec::new();
    if let Some(claim_val) = acc.get("claim")
        && let Some(set) = extract_optional_assumption_set(claim_val)?
    {
        collected.push(set);
    }
    let summary_opt = native.get("summary").filter(|v| v.is_object());
    let scopes: Vec<(&Value, bool)> = summary_opt
        .into_iter()
        .map(|s| (s, true))
        .chain(std::iter::once((native, false)))
        .collect();
    if let Some(oid) = acc
        .get("obligation_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        for &(scope, is_summary) in &scopes {
            let ob_opt = if let Some(idx) = subject_idx_opt {
                if is_summary {
                    idx.summary_ob_by_id.get(oid).copied()
                } else {
                    idx.ob_by_id.get(oid).copied()
                }
            } else {
                scope
                    .get("obligations")
                    .and_then(Value::as_array)
                    .and_then(|arr| {
                        arr.iter().find(|o| {
                            o.get("id").and_then(Value::as_str).map(str::trim) == Some(oid)
                        })
                    })
            };
            if let Some(ob_claim) = ob_opt.and_then(|o| o.get("claim"))
                && let Some(set) = extract_optional_assumption_set(ob_claim)?
            {
                collected.push(set);
            }
            let root_ob = scope
                .pointer("/contract/root_obligation")
                .and_then(Value::as_str)
                .map(str::trim);
            if oid == "root" || Some(oid) == root_ob {
                if let Some(root_claim) = scope
                    .pointer("/contract/original_claim")
                    .or_else(|| scope.pointer("/contract/claim"))
                    && let Some(set) = extract_optional_assumption_set(root_claim)?
                {
                    collected.push(set);
                }
                if let Some(contract) = scope.get("contract")
                    && let Some(set) = extract_optional_assumption_set(contract)?
                {
                    collected.push(set);
                }
            }
        }
    }
    if let Some(cid) = acc
        .get("checkpoint_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        for &(scope, is_summary) in &scopes {
            let ck_opt = if let Some(idx) = subject_idx_opt {
                if is_summary {
                    idx.summary_ckpt_by_id.get(cid).copied()
                } else {
                    idx.ckpt_by_id.get(cid).copied()
                }
            } else {
                scope
                    .get("checkpoints")
                    .and_then(Value::as_array)
                    .and_then(|arr| {
                        arr.iter().find(|c| {
                            c.get("id").and_then(Value::as_str).map(str::trim) == Some(cid)
                        })
                    })
            };
            if let Some(ck_claim) = ck_opt.and_then(|c| c.get("claim"))
                && let Some(set) = extract_optional_assumption_set(ck_claim)?
            {
                collected.push(set);
            }
        }
    }
    let Some(first) = collected.first() else {
        return Ok(None);
    };
    if collected.iter().any(|other| other != first) {
        return Err(CoreError::Validation(
            "native_claim_conflict: acceptance, checkpoint, obligation, and contract assumption_ids disagree".into(),
        ));
    }
    Ok(Some(first.clone()))
}

fn validate_auxiliary_claim_assumptions(
    field: &str,
    claim: &AuxiliaryClaim,
    proved_assumptions: Option<&BTreeSet<String>>,
) -> CoreResult<()> {
    let mut allowed = BTreeSet::new();
    if let Some(ref declared) = claim.assumption_ids {
        for raw in declared {
            let trimmed = require_non_empty_trimmed(&format!("{field}.assumption_ids"), raw)?;
            allowed.insert(trimmed.to_string());
        }
    }
    if let Some(actual) = proved_assumptions {
        let extra: Vec<String> = actual.difference(&allowed).cloned().collect();
        if !extra.is_empty() {
            return Err(CoreError::Validation(format!(
                "dependency_assumption_leak: {field} native solver proof requires undisclosed assumptions {extra:?} absent from auxiliary claim '{}'",
                claim.id
            )));
        }
    }
    Ok(())
}

fn resolve_native_acceptance_proved_claim_indexed(
    native: &Value,
    acc: &Value,
    subject_idx_opt: Option<&DeliveredNativeIndexes<'_>>,
) -> CoreResult<Option<ResolvedNativeProvedClaim>> {
    if acc.get("outcome").and_then(Value::as_str).map(str::trim) != Some("proof") {
        return Ok(None);
    }
    let mut collected: BTreeSet<String> = BTreeSet::new();
    if let Some(s) = acc.get("claim").and_then(extract_claim_statement_text) {
        collected.insert(s);
    }
    if let Some(s) = acc.get("statement").and_then(extract_claim_statement_text) {
        collected.insert(s);
    }
    let summary_opt = native.get("summary").filter(|v| v.is_object());
    let scopes: Vec<(&Value, bool)> = summary_opt
        .into_iter()
        .map(|s| (s, true))
        .chain(std::iter::once((native, false)))
        .collect();
    if let Some(oid) = acc
        .get("obligation_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        for &(scope, is_summary) in &scopes {
            let ob_opt = if let Some(idx) = subject_idx_opt {
                if is_summary {
                    idx.summary_ob_by_id.get(oid).copied()
                } else {
                    idx.ob_by_id.get(oid).copied()
                }
            } else {
                scope
                    .get("obligations")
                    .and_then(Value::as_array)
                    .and_then(|arr| {
                        arr.iter().find(|o| {
                            o.get("id").and_then(Value::as_str).map(str::trim) == Some(oid)
                        })
                    })
            };
            if let Some(ob_claim) = ob_opt
                .and_then(|o| o.get("claim"))
                .and_then(extract_claim_statement_text)
            {
                collected.insert(ob_claim);
            }
            let root_ob = scope
                .pointer("/contract/root_obligation")
                .and_then(Value::as_str)
                .map(str::trim);
            if (oid == "root" || Some(oid) == root_ob)
                && let Some(root_claim) = scope
                    .pointer("/contract/original_claim")
                    .and_then(extract_claim_statement_text)
                    .or_else(|| {
                        scope
                            .pointer("/contract/claim")
                            .and_then(extract_claim_statement_text)
                    })
            {
                collected.insert(root_claim);
            }
        }
    }
    if let Some(cid) = acc
        .get("checkpoint_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        for &(scope, is_summary) in &scopes {
            let ck_opt = if let Some(idx) = subject_idx_opt {
                if is_summary {
                    idx.summary_ckpt_by_id.get(cid).copied()
                } else {
                    idx.ckpt_by_id.get(cid).copied()
                }
            } else {
                scope
                    .get("checkpoints")
                    .and_then(Value::as_array)
                    .and_then(|arr| {
                        arr.iter().find(|c| {
                            c.get("id").and_then(Value::as_str).map(str::trim) == Some(cid)
                        })
                    })
            };
            if let Some(ck_claim) = ck_opt
                .and_then(|c| c.get("claim"))
                .and_then(extract_claim_statement_text)
            {
                collected.insert(ck_claim);
            }
        }
    }
    if collected.len() > 1 {
        return Err(CoreError::Validation(
            "native_claim_conflict: acceptance, checkpoint, obligation, and contract claims disagree"
                .into(),
        ));
    }
    let Some(statement) = collected.into_iter().next() else {
        return Ok(None);
    };
    let assumption_ids =
        resolve_native_acceptance_assumptions_indexed(native, acc, subject_idx_opt)?;
    Ok(Some(ResolvedNativeProvedClaim {
        statement,
        assumption_ids,
    }))
}

/// Validates a delivered acceptance's full transitive credit closure via the unified strict
/// well-founded validator and authenticates live review lineage and canonical review subjects for
/// the acceptance and EVERY contributing dependency under a shared work budget (P0-1, P1-5).
pub(crate) fn authenticate_delivered_native_acceptance_closure_with_budget(
    field_prefix: &str,
    snap: &StoreSnapshot,
    artifacts: &ArtifactStore,
    native: &Value,
    acceptance_id: &str,
    require_cross_family: bool,
    budget: &mut WitnessWorkBudget,
) -> CoreResult<BTreeMap<String, String>> {
    let closure = validate_delivered_native_acceptance_credit_closure_with_budget(
        native,
        acceptance_id,
        Some(snap),
        budget,
    )?;
    let acc_by_id: BTreeMap<&str, &Value> = native
        .get("acceptances")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|a| {
                    a.get("id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|id| (id, a))
                })
                .collect()
        })
        .unwrap_or_default();
    let review_index = crate::review::ReviewSnapshotIndex::build_from_snapshot(snap);
    let link_index = NativeLinkIndex::build_from_snapshot(snap);
    let subject_index = DeliveredNativeIndexes::build_from_native(native);
    let parent_indexes = ParentReviewIndexes {
        review: &review_index,
        links: &link_index,
        subjects: &subject_index,
    };
    for dep_id in closure.keys() {
        budget.charge(1, "native_acceptance_closure_auth")?;
        let dep_acc = acc_by_id.get(dep_id.as_str()).copied().ok_or_else(|| {
            CoreError::Validation(format!(
                "native_acceptance_ineligible: {field_prefix} contributing acceptance '{dep_id}' missing from native_attempt.acceptances"
            ))
        })?;
        let dep_field = format!("{field_prefix} ({dep_id})");
        let _ = validate_live_native_acceptance_review_standing_indexed(
            &dep_field,
            snap,
            artifacts,
            native,
            dep_acc,
            require_cross_family,
            Some(parent_indexes),
        )?;
    }
    Ok(closure)
}

fn authenticate_delivered_native_acceptance_closure_in_ctx(
    field_prefix: &str,
    ctx: &mut AuxValidationCtx<'_>,
    attempt_id: &str,
    native: &Value,
    acceptance_id: &str,
    require_cross_family: bool,
) -> CoreResult<()> {
    let closure_key = (attempt_id.to_string(), acceptance_id.to_string());
    if ctx.validated_closures.contains(&closure_key)
        && ctx
            .authenticated_review_standing
            .get(&closure_key)
            .copied()
            .is_some_and(|cf| !require_cross_family || cf)
    {
        return Ok(());
    }
    let closure = validate_delivered_native_acceptance_credit_closure_with_budget(
        native,
        acceptance_id,
        Some(ctx.snap),
        &mut ctx.budget,
    )?;
    let acc_by_id: BTreeMap<&str, &Value> = native
        .get("acceptances")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|a| {
                    a.get("id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|id| (id, a))
                })
                .collect()
        })
        .unwrap_or_default();
    for dep_id in closure.keys() {
        let dep_acc = acc_by_id.get(dep_id.as_str()).copied().ok_or_else(|| {
            CoreError::Validation(format!(
                "native_acceptance_ineligible: {field_prefix} contributing acceptance '{dep_id}' missing from native_attempt.acceptances"
            ))
        })?;
        let dep_field = format!("{field_prefix} ({dep_id})");
        ctx.ensure_review_standing(
            &dep_field,
            attempt_id,
            native,
            dep_id,
            dep_acc,
            require_cross_family,
        )?;
    }
    ctx.validated_closures.insert(closure_key);
    Ok(())
}

fn authenticate_delivered_native_acceptance_closures_batch_in_ctx(
    field_prefix: &str,
    ctx: &mut AuxValidationCtx<'_>,
    attempt_id: &str,
    native: &Value,
    acc_by_id: &BTreeMap<&str, &Value>,
    acceptance_ids: &[&str],
    require_cross_family: bool,
) -> CoreResult<()> {
    let closure = validate_delivered_native_acceptance_credit_closures_batch_with_budget(
        native,
        acceptance_ids,
        Some(ctx.snap),
        &mut ctx.budget,
    )?;
    for dep_id in closure.keys() {
        let dep_acc = acc_by_id.get(dep_id.as_str()).copied().ok_or_else(|| {
            CoreError::Validation(format!(
                "native_acceptance_ineligible: {field_prefix} contributing acceptance '{dep_id}' missing from native_attempt.acceptances"
            ))
        })?;
        let dep_field = format!("{field_prefix} ({dep_id})");
        ctx.ensure_review_standing(
            &dep_field,
            attempt_id,
            native,
            dep_id,
            dep_acc,
            require_cross_family,
        )?;
        ctx.validated_closures
            .insert((attempt_id.to_string(), dep_id.clone()));
    }
    Ok(())
}

fn validate_cross_family_native_acceptance_standing(
    field_prefix: &str,
    attempt_id: &str,
    acc: &Value,
    native: &Value,
    ctx: &mut AuxValidationCtx<'_>,
    authenticate_closure: bool,
) -> CoreResult<()> {
    ctx.budget.charge(1, "cross_family_acceptance_standing")?;
    if has_disallowed_standing(native) || has_disallowed_standing(acc) {
        return Err(CoreError::Validation(format!(
            "cross_family_standing_conflict: {field_prefix} references local unattested or disallowed native proof standing"
        )));
    }
    if acc.get("status").and_then(Value::as_str).map(str::trim) != Some(ACCEPTED_STATUS_VALUE) {
        return Err(CoreError::Validation(format!(
            "cross_family_standing_conflict: {field_prefix} references a non-accepted solver proof entry"
        )));
    }
    let acc_id = acc
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "cross_family_proof_ineligible: {field_prefix} solver proof entry is missing id"
            ))
        })?;
    let raw_standing = acc
        .get("independence_standing")
        .filter(|v| !v.is_null())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "cross_family_standing_conflict: {field_prefix} solver proof entry is missing explicit independence_standing"
            ))
        })?;
    let standing = parse_independence_standing_value(field_prefix, raw_standing)?;
    if standing != IndependenceStanding::CrossFamilyAttested {
        return Err(CoreError::Validation(format!(
            "cross_family_standing_conflict: {field_prefix} solver proof entry has standing '{}', not 'cross_family_attested'",
            standing.as_str()
        )));
    }
    let raw_tier = acc
        .get("isolation_assurance_tier")
        .filter(|v| !v.is_null())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "cross_family_standing_conflict: {field_prefix} solver proof entry is missing isolation_assurance_tier"
            ))
        })?;
    let _ = parse_isolation_assurance_tier_value(field_prefix, raw_tier)?;
    if authenticate_closure {
        authenticate_delivered_native_acceptance_closure_in_ctx(
            field_prefix,
            ctx,
            attempt_id,
            native,
            acc_id,
            true,
        )
        .map_err(|e| {
            CoreError::Validation(format!(
                "cross_family_proof_ineligible: {field_prefix} native solver proof entry failed strict closure/review authentication: {e}"
            ))
        })?;
    } else {
        ctx.ensure_review_standing(field_prefix, attempt_id, native, acc_id, acc, true)
            .map_err(|e| {
                CoreError::Validation(format!(
                    "cross_family_proof_ineligible: {field_prefix} native solver dependency failed review authentication: {e}"
                ))
            })?;
    }
    Ok(())
}

fn validate_cross_family_native_acceptance(
    field_prefix: &str,
    attempt_id: &str,
    native: &Value,
    acc: &Value,
    claim: &AuxiliaryClaim,
    ctx: &mut AuxValidationCtx<'_>,
) -> CoreResult<()> {
    validate_cross_family_native_acceptance_standing(
        field_prefix,
        attempt_id,
        acc,
        native,
        ctx,
        true,
    )?;
    // Bind native proof support to the exact canonical claim statement, assumption context, and positive proof outcome (P0-2, P0-6).
    let expected_stmt = collapse_whitespace(&claim.statement);
    let proved = ctx
        .resolve_cached_proved_claim(attempt_id, native, acc)?
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "cross_family_claim_mismatch: {field_prefix} native solver entry is not an accepted proof bound to a canonical claim statement"
            ))
        })?;
    if proved.statement != expected_stmt {
        return Err(CoreError::Validation(format!(
            "cross_family_claim_mismatch: {field_prefix} native solver proof statement does not match auxiliary claim '{}'",
            claim.id
        )));
    }
    validate_auxiliary_claim_assumptions(field_prefix, claim, proved.assumption_ids.as_ref())?;
    let acc_by_id = build_native_acceptance_index(native);
    walk_native_acceptance_dependencies(
        &DepWalkInput {
            field: field_prefix,
            attempt_id,
            entry: acc,
            parent: native,
            acc_by_id: &acc_by_id,
            mode: AuxWalkMode::CrossFamily,
            err_prefix: "cross_family_proof_ineligible",
        },
        ctx,
        |f, dep, par, walk_ctx| {
            validate_cross_family_native_acceptance_standing(
                f, attempt_id, dep, par, walk_ctx, false,
            )
        },
    )
}

fn validate_cross_family_attested_claim(
    field_prefix: &str,
    claim: &AuxiliaryClaim,
    ctx: &mut AuxValidationCtx<'_>,
) -> CoreResult<()> {
    match &claim.support_ref {
        ClaimRef::Result { id } => {
            let target_id =
                require_non_empty_trimmed(&format!("{field_prefix}.support_ref.id"), id)?;
            if let Some(native_attempt) = ctx.snap.get_record("native_attempt", target_id) {
                if is_native_attempt_superseded(ctx.snap, target_id, native_attempt)? {
                    return Err(CoreError::Validation(format!(
                        "problem_attempt_superseded: {field_prefix} references superseded native_attempt '{target_id}'"
                    )));
                }
                let acceptances = native_attempt
                    .get("acceptances")
                    .and_then(Value::as_array)
                    .map_or(&[][..], Vec::as_slice);
                let expected_stmt = collapse_whitespace(&claim.statement);
                let mut matching_proofs = Vec::new();
                for acc in acceptances {
                    if acc.get("status").and_then(Value::as_str).map(str::trim)
                        == Some(ACCEPTED_STATUS_VALUE)
                    {
                        if has_disallowed_standing(acc) {
                            return Err(CoreError::Validation(format!(
                                "cross_family_standing_conflict: {field_prefix} native_attempt '{target_id}' contains disallowed local standing"
                            )));
                        }
                        if ctx
                            .resolve_cached_proved_claim(target_id, native_attempt, acc)?
                            .is_some_and(|proved| proved.statement == expected_stmt)
                        {
                            matching_proofs.push(acc);
                        }
                    }
                }
                if matching_proofs.is_empty() {
                    return Err(CoreError::Validation(format!(
                        "cross_family_claim_mismatch: {field_prefix} native_attempt '{target_id}' has no accepted proof matching auxiliary claim '{}'",
                        claim.id
                    )));
                }
                for acc in matching_proofs {
                    validate_cross_family_native_acceptance(
                        field_prefix,
                        target_id,
                        native_attempt,
                        acc,
                        claim,
                        ctx,
                    )?;
                }
                validate_native_attempt_delivery_event_and_omissions(
                    ctx.snap,
                    Some(ctx.artifacts),
                    Some(target_id),
                    native_attempt,
                    is_v2_delivered_native_summary(native_attempt),
                )?;
                return Ok(());
            }
            let matches = collect_native_attempt_acceptances(ctx.snap, target_id);
            if !matches.is_empty() {
                let mut current_matches = Vec::new();
                for (attempt_id, native, acc) in matches {
                    if !is_native_attempt_superseded(ctx.snap, attempt_id, native)? {
                        current_matches.push((attempt_id, native, acc));
                    }
                }
                if current_matches.is_empty() {
                    return Err(CoreError::Validation(format!(
                        "problem_attempt_superseded: {field_prefix} acceptance '{target_id}' belongs only to a superseded native_attempt"
                    )));
                }
                let distinct_attempts: BTreeSet<&str> = current_matches
                    .iter()
                    .map(|(attempt_id, _, _)| *attempt_id)
                    .collect();
                if distinct_attempts.len() > 1 || current_matches.len() != 1 {
                    return Err(CoreError::Validation(format!(
                        "cross_family_standing_conflict: {field_prefix} acceptance '{target_id}' is ambiguous across current native_attempt records"
                    )));
                }
                let (attempt_id, native, acc) = current_matches[0];
                validate_cross_family_native_acceptance(
                    field_prefix,
                    attempt_id,
                    native,
                    acc,
                    claim,
                    ctx,
                )?;
                return validate_native_attempt_delivery_event_and_omissions(
                    ctx.snap,
                    Some(ctx.artifacts),
                    Some(attempt_id),
                    native,
                    is_v2_delivered_native_summary(native),
                );
            }
            if !has_verified_claim_bound_review(ctx.snap, ctx.artifacts, claim) {
                return Err(CoreError::Validation(format!(
                    "cross_family_route_unverified: {field_prefix} declares 'cross_family_attested' standing for result '{target_id}' without an affirmative cross-family claim review"
                )));
            }
            Ok(())
        }
        ClaimRef::CasArtifact { sha256, .. } => {
            if !has_verified_claim_bound_review(ctx.snap, ctx.artifacts, claim) {
                return Err(CoreError::Validation(format!(
                    "cross_family_route_unverified: {field_prefix} declares 'cross_family_attested' standing without an affirmative cross-family claim review bound to claim '{}' and artifact '{sha256}'",
                    claim.id
                )));
            }
            Ok(())
        }
        ClaimRef::Computation { id } => {
            if !has_verified_claim_bound_review(ctx.snap, ctx.artifacts, claim) {
                return Err(CoreError::Validation(format!(
                    "cross_family_route_unverified: {field_prefix} declares 'cross_family_attested' standing without an affirmative cross-family claim review bound to claim '{}' and computation '{id}'",
                    claim.id
                )));
            }
            Ok(())
        }
        ClaimRef::Reading { reading_id, .. } => {
            if !has_verified_claim_bound_review(ctx.snap, ctx.artifacts, claim) {
                return Err(CoreError::Validation(format!(
                    "cross_family_route_unverified: {field_prefix} declares 'cross_family_attested' standing without an affirmative cross-family claim review bound to claim '{}' and reading '{reading_id}'",
                    claim.id
                )));
            }
            Ok(())
        }
    }
}

pub fn validate_auxiliary_claims(
    raw: &Value,
    snap: &StoreSnapshot,
    artifacts: &ArtifactStore,
) -> CoreResult<Vec<AuxiliaryClaim>> {
    validate_auxiliary_claims_in_verifier_dir(raw, snap, artifacts, None)
}

pub fn validate_auxiliary_claims_in_verifier_dir(
    raw: &Value,
    snap: &StoreSnapshot,
    artifacts: &ArtifactStore,
    verifier_dir_opt: Option<&Path>,
) -> CoreResult<Vec<AuxiliaryClaim>> {
    let items = raw
        .as_array()
        .ok_or_else(|| CoreError::Validation("auxiliary_claims must be a JSON array".into()))?;
    let mut seen_ids = BTreeSet::new();
    let mut claims = Vec::with_capacity(items.len());
    let mut aux_ctx = AuxValidationCtx::new(snap, artifacts, verifier_dir_opt);

    for (idx, item) in items.iter().enumerate() {
        let field_prefix = format!("auxiliary_claims[{idx}]");
        let claim: AuxiliaryClaim = serde_json::from_value(item.clone())
            .map_err(|err| CoreError::Validation(format!("{field_prefix} is invalid: {err}")))?;
        let trimmed_id = require_non_empty_trimmed(&format!("{field_prefix}.id"), &claim.id)?;
        if !seen_ids.insert(trimmed_id.to_string()) {
            return Err(CoreError::Validation(format!(
                "auxiliary_claims contains duplicate id '{trimmed_id}'"
            )));
        }
        let _ = require_non_empty_trimmed(&format!("{field_prefix}.statement"), &claim.statement)?;
        if let Some(ref assump_ids) = claim.assumption_ids {
            for (a_idx, raw_a) in assump_ids.iter().enumerate() {
                let _ = require_non_empty_trimmed(
                    &format!("{field_prefix}.assumption_ids[{a_idx}]"),
                    raw_a,
                )?;
            }
        }

        let is_external = claim.strength_class == ClaimStrengthClass::ExternalTheorem;
        if !is_external && claim.verification_standing == VerificationStanding::ExternalFulltext {
            return Err(CoreError::Validation(
                "auxiliary_claim_standing_invalid: 'external_fulltext' is permitted only for 'external_theorem' claims".into(),
            ));
        }
        if is_external {
            if !matches!(claim.support_ref, ClaimRef::Reading { .. }) {
                return Err(CoreError::Validation(format!(
                    "{field_prefix}: external_theorem claims require a reading support_ref"
                )));
            }
            if claim.verification_standing != VerificationStanding::ExternalFulltext {
                return Err(CoreError::Validation(format!(
                    "{field_prefix}: external_theorem claims require verification_standing 'external_fulltext'"
                )));
            }
        }

        let support_field = format!("{field_prefix}.support_ref");
        validate_claim_ref(
            &support_field,
            &claim.support_ref,
            snap,
            artifacts,
            is_external,
        )?;

        if claim.verification_standing == VerificationStanding::FormallyChecked {
            validate_formally_checked_result(&support_field, &claim, &mut aux_ctx)?;
        }

        if claim.strength_class == ClaimStrengthClass::StrongLocal
            && claim.weakest_sufficient.is_none()
        {
            return Err(CoreError::Validation(format!(
                "{field_prefix}: strong_local claims require weakest_sufficient"
            )));
        }
        if let Some(ws) = &claim.weakest_sufficient {
            let _ = require_non_empty_trimmed(
                &format!("{field_prefix}.weakest_sufficient.statement"),
                &ws.statement,
            )?;
            if collapse_whitespace(&ws.statement) != collapse_whitespace(&claim.statement)
                && ws
                    .surplus_justification
                    .as_deref()
                    .is_none_or(|text| text.trim().is_empty())
            {
                return Err(CoreError::Validation(format!(
                    "{field_prefix}.weakest_sufficient.surplus_justification is required when weakest_sufficient.statement differs from statement"
                )));
            }
        }

        if is_unformalized_strong_local(&claim) && claim.falsification_audit.is_none() {
            return Err(CoreError::Validation(format!(
                "{field_prefix}: strong_local claim without formally_checked standing requires falsification_audit"
            )));
        }
        if let Some(audit) = &claim.falsification_audit {
            let audit_field = format!("{field_prefix}.falsification_audit");
            let _ = require_non_empty_trimmed(
                &format!("{audit_field}.reverse_direction_check"),
                &audit.reverse_direction_check,
            )?;
            if audit.checks.is_empty() {
                return Err(CoreError::Validation(format!(
                    "{audit_field}.checks must not be empty"
                )));
            }
            for (probe_idx, probe) in audit.checks.iter().enumerate() {
                let probe_field = format!("{audit_field}.checks[{probe_idx}]");
                let _ = require_non_empty_trimmed(
                    &format!("{probe_field}.description"),
                    &probe.description,
                )?;
                if !matches!(probe.artifact_ref, ClaimRef::CasArtifact { .. }) {
                    return Err(CoreError::Validation(format!(
                        "{probe_field}.artifact_ref must have kind 'cas_artifact'"
                    )));
                }
                validate_claim_ref(
                    &format!("{probe_field}.artifact_ref"),
                    &probe.artifact_ref,
                    snap,
                    artifacts,
                    false,
                )?;
            }
            if claim.verification_standing == VerificationStanding::CrossFamilyAttested
                && audit.performer_independence != PerformerIndependence::IndependentRoute
            {
                return Err(CoreError::Validation(format!(
                    "{audit_field}.performer_independence must be 'independent_route' when verification_standing is 'cross_family_attested'"
                )));
            }
            let expected_outcome = compute_audit_outcome(&audit.checks);
            if audit.outcome != expected_outcome {
                return Err(CoreError::Validation(format!(
                    "falsification_audit_outcome_mismatch: {audit_field}.outcome ({:?}) differs from computed outcome ({expected_outcome:?})",
                    audit.outcome
                )));
            }
        }

        if claim.verification_standing == VerificationStanding::CrossFamilyAttested {
            validate_cross_family_attested_claim(&field_prefix, &claim, &mut aux_ctx)?;
        }

        claims.push(claim);
    }

    Ok(claims)
}

pub fn validate_classical_contrast(
    raw: &Value,
    account_ids: &BTreeSet<String>,
    snap: &StoreSnapshot,
    artifacts: &ArtifactStore,
) -> CoreResult<ClassicalContrast> {
    let contrast: ClassicalContrast = serde_json::from_value(raw.clone())
        .map_err(|err| CoreError::Validation(format!("classical_contrast is invalid: {err}")))?;
    let account_id =
        require_non_empty_trimmed("classical_contrast.account_id", &contrast.account_id)?;
    if !account_ids.contains(account_id) {
        return Err(CoreError::Validation(format!(
            "classical_contrast.account_id '{account_id}' is not in declared account_ids"
        )));
    }
    let _ = require_non_empty_trimmed(
        "classical_contrast.difference_and_instance",
        &contrast.difference_and_instance,
    )?;
    validate_claim_ref(
        "classical_contrast.witness_ref",
        &contrast.witness_ref,
        snap,
        artifacts,
        false,
    )?;
    let rendered = require_non_empty_trimmed(
        "classical_contrast.rendered_sentence",
        &contrast.rendered_sentence,
    )?;
    if rendered.contains(['\n', '\r']) {
        return Err(CoreError::Validation(
            "classical_contrast.rendered_sentence must be a single line".into(),
        ));
    }
    Ok(contrast)
}

pub fn validate_scarcity_ground(
    raw: &Value,
    admissible_account_ids: &BTreeSet<String>,
) -> CoreResult<ScarcityGround> {
    validate_scarcity_ground_with_known(raw, admissible_account_ids, None)
}

pub fn validate_scarcity_ground_with_known(
    raw: &Value,
    admissible_account_ids: &BTreeSet<String>,
    known_account_ids: Option<&BTreeSet<String>>,
) -> CoreResult<ScarcityGround> {
    let ground: ScarcityGround = serde_json::from_value(raw.clone())
        .map_err(|err| CoreError::Validation(format!("scarcity is invalid: {err}")))?;
    if ground.evidence_ids.is_empty() {
        return Err(CoreError::Validation(
            "scarcity.evidence_ids must not be empty".into(),
        ));
    }
    let mut seen_ids = BTreeSet::new();
    for (idx, raw_id) in ground.evidence_ids.iter().enumerate() {
        let evidence_id =
            require_non_empty_trimmed(&format!("scarcity.evidence_ids[{idx}]"), raw_id)?;
        if !seen_ids.insert(evidence_id.to_string()) {
            return Err(CoreError::Validation(format!(
                "scarcity.evidence_ids contains duplicate id '{evidence_id}'"
            )));
        }
        if !admissible_account_ids.contains(evidence_id) {
            let reason = match known_account_ids {
                Some(known) if known.contains(evidence_id) => {
                    "account exists but its 'evidence' array is missing, empty, or contains entries outside admissible kinds [reading, computation, result]"
                }
                Some(_) => {
                    "no account array entry has this id; supply an account entry backed by non-empty admissible 'evidence' of kind [reading, computation, result]"
                }
                None => {
                    "account must be an array entry backed by non-empty admissible 'evidence' of kind [reading, computation, result]"
                }
            };
            let sample: Vec<&str> = admissible_account_ids
                .iter()
                .take(10)
                .map(String::as_str)
                .collect();
            let sample_hint = if sample.is_empty() {
                "none currently admissible".to_string()
            } else {
                sample.join(", ")
            };
            return Err(CoreError::Validation(format!(
                "scarcity.evidence_ids[{idx}] references inadmissible account id '{evidence_id}' ({reason}; admissible ids: {sample_hint})"
            )));
        }
    }
    Ok(ground)
}

pub fn validate_community_size(raw: &Value, field_path: &str) -> CoreResult<CommunitySize> {
    let size: CommunitySize = serde_json::from_value(raw.clone())
        .map_err(|err| CoreError::Validation(format!("{field_path} is invalid: {err}")))?;
    let _ = require_non_empty_trimmed(&format!("{field_path}.basis"), &size.basis)?;
    Ok(size)
}

pub fn validate_optional_origin_mode(raw: Option<&Value>) -> CoreResult<Option<OriginMode>> {
    match raw {
        None | Some(Value::Null) => Ok(None),
        Some(value) => serde_json::from_value::<OriginMode>(value.clone())
            .map(Some)
            .map_err(|err| CoreError::Validation(format!("origin_mode is invalid: {err}"))),
    }
}

#[must_use]
pub fn inspect_v7_auxiliary_standing(claims: &[AuxiliaryClaim]) -> AuxiliaryReadinessFlags {
    let mut flags = AuxiliaryReadinessFlags::default();
    for claim in claims {
        if claim
            .falsification_audit
            .as_ref()
            .is_some_and(|audit| audit.outcome == AuditOutcome::Refuted)
        {
            flags.has_unsurvived = true;
        }
        if !is_unformalized_strong_local(claim) {
            continue;
        }
        let Some(audit) = claim.falsification_audit.as_ref() else {
            flags.has_unsurvived = true;
            continue;
        };
        if audit.outcome != AuditOutcome::Survived {
            flags.has_unsurvived = true;
        }
        match audit.performer_independence {
            PerformerIndependence::SessionOnly => flags.has_session_only = true,
            PerformerIndependence::IsolatedSameFamily => flags.has_isolated_same_family = true,
            PerformerIndependence::IndependentRoute => {}
        }
    }
    flags
}

#[must_use]
pub fn inspect_v7_auxiliary_readiness(claims: &[AuxiliaryClaim]) -> (bool, bool) {
    let flags = inspect_v7_auxiliary_standing(claims);
    (flags.has_unsurvived, flags.has_session_only)
}

pub fn parse_stored_v7_auxiliary_claims(value_rec: &Value) -> CoreResult<Vec<AuxiliaryClaim>> {
    let raw_claims = value_rec.get("auxiliary_claims").ok_or_else(|| {
        CoreError::Validation("v7 value record is missing required field 'auxiliary_claims'".into())
    })?;
    if !raw_claims.is_array() {
        return Err(CoreError::Validation(
            "v7 value record field 'auxiliary_claims' must be a JSON array".into(),
        ));
    }
    serde_json::from_value(raw_claims.clone()).map_err(|err| {
        CoreError::Validation(format!(
            "v7 value record 'auxiliary_claims' is invalid: {err}"
        ))
    })
}

pub async fn stage_claim_links(
    export_dir: &Path,
    links_file: &Path,
    out_path: Option<&Path>,
    verify_remote_raw: bool,
    raw_github_base: Option<&str>,
) -> CoreResult<Value> {
    let dir_meta =
        fs::symlink_metadata(export_dir).map_err(|err| CoreError::format_io(export_dir, err))?;
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return Err(CoreError::Validation(format!(
            "export directory must be an existing non-symlink directory: {}",
            export_dir.display()
        )));
    }
    let value_path = export_dir.join(VALUE_EXPORT_FILE_NAME);
    let value_json = read_strict_json_file(&value_path, MAX_JSON_FILE_BYTES)?;
    let declared_entries = value_json
        .get("auxiliary_claims")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "{} is missing array field 'auxiliary_claims'",
                value_path.display()
            ))
        })?;
    let mut declared_ids = BTreeSet::new();
    for (idx, entry) in declared_entries.iter().enumerate() {
        let raw_id = entry.get("id").and_then(Value::as_str).ok_or_else(|| {
            CoreError::Validation(format!(
                "{}: auxiliary_claims[{idx}].id must be a string",
                value_path.display()
            ))
        })?;
        let trimmed_id = require_non_empty_trimmed(
            &format!("{}: auxiliary_claims[{idx}].id", value_path.display()),
            raw_id,
        )?;
        if !declared_ids.insert(trimmed_id.to_string()) {
            return Err(CoreError::Validation(format!(
                "{}: duplicate auxiliary_claims id '{trimmed_id}'",
                value_path.display()
            )));
        }
    }

    let raw_links = read_strict_json_file(links_file, MAX_JSON_FILE_BYTES)?;
    let inputs: Vec<ClaimLinkInput> = serde_json::from_value(raw_links)
        .map_err(|err| CoreError::Validation(format!("claim links file is invalid: {err}")))?;
    let raw_base_url = parse_raw_github_base_url(raw_github_base)?;
    let mut http_client: Option<Client> = None;
    let mut seen_claim_ids = BTreeSet::new();
    let mut staged = Vec::with_capacity(inputs.len());

    for (idx, entry) in inputs.into_iter().enumerate() {
        let field_prefix = format!("claim_links[{idx}]");
        let claim_id =
            require_non_empty_trimmed(&format!("{field_prefix}.claim_id"), &entry.claim_id)?
                .to_string();
        if !seen_claim_ids.insert(claim_id.clone()) {
            return Err(CoreError::Validation(format!(
                "duplicate claim_id '{claim_id}' in claim links"
            )));
        }
        if !declared_ids.contains(&claim_id) {
            return Err(CoreError::Validation(format!(
                "claim_id '{claim_id}' is not declared in export {VALUE_EXPORT_FILE_NAME} auxiliary_claims"
            )));
        }
        match entry.publication_mode {
            PublicationMode::Omitted | PublicationMode::DowngradedUnproved => {
                if entry.public_locator.is_some() || entry.local_path.is_some() {
                    return Err(CoreError::Validation(format!(
                        "{field_prefix}: omitted and downgraded_unproved links must leave public_locator and local_path unset"
                    )));
                }
                staged.push(StagedClaimLink {
                    claim_id,
                    publication_mode: entry.publication_mode,
                    public_locator: None,
                    sha256: None,
                });
            }
            PublicationMode::LinkedGithub => {
                let locator = entry.public_locator.ok_or_else(|| {
                    CoreError::Validation(format!(
                        "{field_prefix}: linked_github requires public_locator"
                    ))
                })?;
                let validated_locator =
                    validate_pinned_github_url("claim link public_locator", &locator, true)?;
                let local_path = entry.local_path.ok_or_else(|| {
                    CoreError::Validation(format!(
                        "{field_prefix}: linked_github requires local_path"
                    ))
                })?;
                let local_bytes = read_regular_file_capped(&local_path, MAX_CLAIM_ARTIFACT_BYTES)?;
                let sha256 = compute_sha256_hex(&local_bytes);
                if verify_remote_raw {
                    let blob = resolve_github_blob_for_remote_verify(&validated_locator)?;
                    verify_remote_raw_github_bytes(
                        &mut http_client,
                        &raw_base_url,
                        &blob,
                        &local_bytes,
                        &claim_id,
                    )
                    .await?;
                }
                staged.push(StagedClaimLink {
                    claim_id,
                    publication_mode: PublicationMode::LinkedGithub,
                    public_locator: Some(validated_locator),
                    sha256: Some(sha256),
                });
            }
            PublicationMode::LinkedPartialProof => {
                let locator = entry.public_locator.ok_or_else(|| {
                    CoreError::Validation(format!(
                        "{field_prefix}: linked_partial_proof requires public_locator"
                    ))
                })?;
                validate_https_posted_link("claim link public_locator", &locator)?;
                let sha256 = if let Some(local_path) = entry.local_path {
                    let local_bytes =
                        read_regular_file_capped(&local_path, MAX_CLAIM_ARTIFACT_BYTES)?;
                    let digest = compute_sha256_hex(&local_bytes);
                    if verify_remote_raw && has_github_host(&locator) {
                        let blob = resolve_github_blob_for_remote_verify(&locator)?;
                        verify_remote_raw_github_bytes(
                            &mut http_client,
                            &raw_base_url,
                            &blob,
                            &local_bytes,
                            &claim_id,
                        )
                        .await?;
                    }
                    Some(digest)
                } else {
                    None
                };
                staged.push(StagedClaimLink {
                    claim_id,
                    publication_mode: PublicationMode::LinkedPartialProof,
                    public_locator: Some(locator),
                    sha256,
                });
            }
        }
    }

    let dest = out_path.map_or_else(
        || export_dir.join(PUBLIC_CLAIM_LINKS_FILE_NAME),
        Path::to_path_buf,
    );
    let mut encoded = serde_json::to_string_pretty(&staged)
        .map_err(|err| CoreError::Json(format!("failed serializing staged claim links: {err}")))?;
    encoded.push('\n');
    write_atomic_bytes(&dest, encoded.as_bytes(), true)?;
    Ok(json!({
        "output_path": dest.display().to_string(),
        "count": staged.len(),
        "links": staged,
    }))
}

pub fn verify_claim_links_against_github_links(
    claim_links_path: &Path,
    github_links: &[Value],
) -> CoreResult<usize> {
    let raw_staged = read_strict_json_file(claim_links_path, MAX_JSON_FILE_BYTES)?;
    let staged: Vec<StagedClaimLink> = serde_json::from_value(raw_staged).map_err(|err| {
        CoreError::Validation(format!("staged claim links file is invalid: {err}"))
    })?;
    let posted_urls: BTreeSet<&str> = github_links
        .iter()
        .filter_map(|entry| entry.get("url").and_then(Value::as_str))
        .map(strip_github_line_anchor)
        .collect();
    let mut seen_claim_ids = BTreeSet::new();
    for (idx, entry) in staged.iter().enumerate() {
        let field_prefix = format!("claim_links[{idx}]");
        let claim_id =
            require_non_empty_trimmed(&format!("{field_prefix}.claim_id"), &entry.claim_id)?;
        if !seen_claim_ids.insert(claim_id.to_string()) {
            return Err(CoreError::Validation(format!(
                "duplicate claim_id '{claim_id}' in staged claim links"
            )));
        }
        match entry.publication_mode {
            PublicationMode::Omitted | PublicationMode::DowngradedUnproved => {
                if entry.public_locator.is_some() || entry.sha256.is_some() {
                    return Err(CoreError::Validation(format!(
                        "{field_prefix}: omitted and downgraded_unproved entry '{claim_id}' must leave public_locator and sha256 unset"
                    )));
                }
            }
            PublicationMode::LinkedGithub => {
                let locator = entry.public_locator.as_deref().ok_or_else(|| {
                    CoreError::Validation(format!(
                        "{field_prefix}: linked_github entry '{claim_id}' is missing public_locator"
                    ))
                })?;
                let _ = validate_pinned_github_url("claim link public_locator", locator, true)?;
                let sha256 = entry.sha256.as_deref().ok_or_else(|| {
                    CoreError::Validation(format!(
                        "{field_prefix}: linked_github entry '{claim_id}' is missing sha256"
                    ))
                })?;
                validate_sha256_hex(sha256)?;
                if !posted_urls.contains(strip_github_line_anchor(locator)) {
                    return Err(CoreError::Validation(format!(
                        "{field_prefix}: linked_github locator '{locator}' for claim '{claim_id}' is missing from github_links"
                    )));
                }
            }
            PublicationMode::LinkedPartialProof => {
                let locator = entry.public_locator.as_deref().ok_or_else(|| {
                    CoreError::Validation(format!(
                        "{field_prefix}: linked_partial_proof entry '{claim_id}' is missing public_locator"
                    ))
                })?;
                validate_https_posted_link("claim link public_locator", locator)?;
                if let Some(sha256) = entry.sha256.as_deref() {
                    validate_sha256_hex(sha256)?;
                }
                if has_github_host(locator)
                    && !posted_urls.contains(strip_github_line_anchor(locator))
                {
                    return Err(CoreError::Validation(format!(
                        "{field_prefix}: linked_partial_proof GitHub locator '{locator}' for claim '{claim_id}' is missing from github_links"
                    )));
                }
            }
        }
    }
    Ok(staged.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{ResearchStore, StoredRecord};
    use tempfile::tempdir;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const SAMPLE_COMMIT_SHA: &str = "0123456789abcdef0123456789abcdef01234567";
    const SAMPLE_DIGEST_HEX: &str =
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn make_probe(result: AuditOutcome) -> FalsificationProbe {
        FalsificationProbe {
            probe_kind: ProbeKind::Boundary,
            description: "boundary check".into(),
            artifact_ref: ClaimRef::CasArtifact {
                sha256: SAMPLE_DIGEST_HEX.into(),
                path: format!("research/sources/objects/{SAMPLE_DIGEST_HEX}"),
                size: 12,
                media_type: "application/json".into(),
            },
            result,
        }
    }

    #[test]
    fn maps_all_independence_standings_to_verification_standing() {
        assert_eq!(
            VerificationStanding::from(IndependenceStanding::CrossFamilyAttested),
            VerificationStanding::CrossFamilyAttested
        );
        assert_eq!(
            VerificationStanding::from(IndependenceStanding::SingleFamilyDegraded),
            VerificationStanding::SingleFamilyDegraded
        );
        assert_eq!(
            VerificationStanding::from(IndependenceStanding::Bypassed),
            VerificationStanding::Bypassed
        );
        assert_eq!(
            VerificationStanding::from(IndependenceStanding::UnknownIsolation),
            VerificationStanding::UnknownIsolation
        );
        assert_eq!(
            VerificationStanding::from(IndependenceStanding::Contaminated),
            VerificationStanding::Contaminated
        );
        assert_eq!(
            &PROBLEM_CHECKS_V7[..crate::problem::PROBLEM_CHECKS.len()],
            crate::problem::PROBLEM_CHECKS
        );
        assert_eq!(PROBLEM_CHECKS_V7.last(), Some(&"problem_auxiliary_claims"));
    }

    #[test]
    fn computes_audit_outcome_from_probe_results() {
        assert_eq!(compute_audit_outcome(&[]), AuditOutcome::Inconclusive);
        assert_eq!(
            compute_audit_outcome(&[make_probe(AuditOutcome::Survived)]),
            AuditOutcome::Survived
        );
        assert_eq!(
            compute_audit_outcome(&[
                make_probe(AuditOutcome::Survived),
                make_probe(AuditOutcome::Inconclusive),
            ]),
            AuditOutcome::Inconclusive
        );
        assert_eq!(
            compute_audit_outcome(&[
                make_probe(AuditOutcome::Survived),
                make_probe(AuditOutcome::Inconclusive),
                make_probe(AuditOutcome::Refuted),
            ]),
            AuditOutcome::Refuted
        );
    }

    #[test]
    fn round_trips_claim_ref_with_exact_artifact_ref_keys() -> Result<(), Box<dyn std::error::Error>>
    {
        let cas_ref = ClaimRef::CasArtifact {
            sha256: SAMPLE_DIGEST_HEX.into(),
            path: format!("research/sources/objects/{SAMPLE_DIGEST_HEX}"),
            size: 42,
            media_type: "application/json".into(),
        };
        let encoded = serde_json::to_value(&cas_ref)?;
        let obj = encoded
            .as_object()
            .ok_or("expected serialized ClaimRef to be an object")?;
        let keys: BTreeSet<&str> = obj.keys().map(String::as_str).collect();
        let artifact = ArtifactRef {
            sha256: SAMPLE_DIGEST_HEX.into(),
            path: format!("research/sources/objects/{SAMPLE_DIGEST_HEX}"),
            size: 42,
            media_type: "application/json".into(),
        };
        let artifact_val = serde_json::to_value(&artifact)?;
        let mut expected_keys: BTreeSet<&str> = artifact_val
            .as_object()
            .ok_or("expected serialized ArtifactRef to be an object")?
            .keys()
            .map(String::as_str)
            .collect();
        expected_keys.insert("kind");
        assert_eq!(keys, expected_keys);
        assert_eq!(
            encoded.get("kind").and_then(Value::as_str),
            Some("cas_artifact")
        );

        let decoded: ClaimRef = serde_json::from_value(encoded)?;
        assert_eq!(decoded, cas_ref);

        let with_extra = json!({
            "kind": "cas_artifact",
            "sha256": SAMPLE_DIGEST_HEX,
            "path": format!("research/sources/objects/{SAMPLE_DIGEST_HEX}"),
            "size": 42,
            "media_type": "application/json",
            "extra": true
        });
        assert!(serde_json::from_value::<ClaimRef>(with_extra).is_err());

        for sample in [
            ClaimRef::Reading {
                reading_id: "rd-1".into(),
                version_id: "arxiv:2501.00001v1".into(),
                locator: "Theorem 2.1".into(),
            },
            ClaimRef::Computation {
                id: "exec-1".into(),
            },
            ClaimRef::Result { id: "acc-1".into() },
        ] {
            let val = serde_json::to_value(&sample)?;
            assert_eq!(serde_json::from_value::<ClaimRef>(val)?, sample);
        }
        Ok(())
    }

    #[tokio::test]
    async fn stages_claim_links_with_nulls_sha256_and_mock_raw_verify()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;
        let export_dir = dir.path().join("export");
        fs::create_dir(&export_dir)?;
        fs::write(
            export_dir.join(VALUE_EXPORT_FILE_NAME),
            serde_json::to_vec(&json!({
                "auxiliary_claims": [
                    {"id": "c-omit"},
                    {"id": "c-down"},
                    {"id": "c-gh"}
                ]
            }))?,
        )?;
        let proof_bytes = b"theorem helper : True := trivial\n";
        let proof_path = dir.path().join("lemma.lean");
        fs::write(&proof_path, proof_bytes)?;
        let pinned_url = format!(
            "https://github.com/example-org/proof-repo/blob/{SAMPLE_COMMIT_SHA}/proofs/lemma.lean#L1-L1"
        );
        let links_path = dir.path().join("links.json");
        fs::write(
            &links_path,
            serde_json::to_vec(&json!([
                {"claim_id": "c-omit", "publication_mode": "omitted"},
                {
                    "claim_id": "c-down",
                    "publication_mode": "downgraded_unproved",
                    "public_locator": null,
                    "local_path": null
                },
                {
                    "claim_id": "c-gh",
                    "publication_mode": "linked_github",
                    "public_locator": pinned_url,
                    "local_path": proof_path
                }
            ]))?,
        )?;

        let server = MockServer::start().await;
        let raw_path = format!("/example-org/proof-repo/{SAMPLE_COMMIT_SHA}/proofs/lemma.lean");
        Mock::given(method("GET"))
            .and(path(raw_path.as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(proof_bytes.to_vec()))
            .mount(&server)
            .await;

        let server_uri = server.uri();
        let summary = stage_claim_links(
            &export_dir,
            &links_path,
            None,
            true,
            Some(server_uri.as_str()),
        )
        .await?;
        assert_eq!(summary.get("count").and_then(Value::as_u64), Some(3));
        let staged_path = export_dir.join(PUBLIC_CLAIM_LINKS_FILE_NAME);
        let staged_text = fs::read_to_string(&staged_path)?;
        assert!(staged_text.ends_with('\n'));
        let staged_val: Value = serde_json::from_str(&staged_text)?;
        let expected_sha = compute_sha256_hex(proof_bytes);
        assert_eq!(staged_val[0]["public_locator"], Value::Null);
        assert_eq!(staged_val[0]["sha256"], Value::Null);
        assert_eq!(staged_val[1]["public_locator"], Value::Null);
        assert_eq!(staged_val[1]["sha256"], Value::Null);
        assert_eq!(staged_val[2]["public_locator"], json!(pinned_url));
        assert_eq!(staged_val[2]["sha256"], json!(expected_sha));

        let mismatch_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(raw_path.as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(b"tampered\n".to_vec()))
            .mount(&mismatch_server)
            .await;
        let mismatch_uri = mismatch_server.uri();
        let err = stage_claim_links(
            &export_dir,
            &links_path,
            None,
            true,
            Some(mismatch_uri.as_str()),
        )
        .await;
        assert!(err.is_err_and(|e| e.to_string().contains("claim_link_remote_mismatch")));

        let bad_omit_path = dir.path().join("bad_omit.json");
        fs::write(
            &bad_omit_path,
            serde_json::to_vec(&json!([
                {
                    "claim_id": "c-omit",
                    "publication_mode": "omitted",
                    "public_locator": "https://example.org/proof"
                }
            ]))?,
        )?;
        assert!(
            stage_claim_links(&export_dir, &bad_omit_path, None, false, None)
                .await
                .is_err()
        );

        let tree_links_path = dir.path().join("tree.json");
        fs::write(
            &tree_links_path,
            serde_json::to_vec(&json!([
                {
                    "claim_id": "c-gh",
                    "publication_mode": "linked_github",
                    "public_locator": format!(
                        "https://github.com/example-org/proof-repo/tree/{SAMPLE_COMMIT_SHA}/proofs"
                    ),
                    "local_path": proof_path
                }
            ]))?,
        )?;
        let tree_err = stage_claim_links(
            &export_dir,
            &tree_links_path,
            None,
            true,
            Some(server_uri.as_str()),
        )
        .await;
        assert!(matches!(tree_err, Err(CoreError::Usage(_))));
        Ok(())
    }

    #[test]
    fn verifies_staged_claim_links_against_posted_github_links()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;
        let staged_path = dir.path().join(PUBLIC_CLAIM_LINKS_FILE_NAME);
        let pinned_url = format!(
            "https://github.com/example-org/proof-repo/blob/{SAMPLE_COMMIT_SHA}/proofs/lemma.lean"
        );
        fs::write(
            &staged_path,
            serde_json::to_vec(&json!([
                {
                    "claim_id": "c-gh",
                    "publication_mode": "linked_github",
                    "public_locator": pinned_url,
                    "sha256": SAMPLE_DIGEST_HEX
                },
                {
                    "claim_id": "c-omit",
                    "publication_mode": "omitted",
                    "public_locator": null,
                    "sha256": null
                }
            ]))?,
        )?;
        let count = verify_claim_links_against_github_links(
            &staged_path,
            &[json!({"url": pinned_url, "label": "proof"})],
        )?;
        assert_eq!(count, 2);

        assert!(verify_claim_links_against_github_links(&staged_path, &[]).is_err());

        let dup_path = dir.path().join("dup.json");
        fs::write(
            &dup_path,
            serde_json::to_vec(&json!([
                {
                    "claim_id": "c-omit",
                    "publication_mode": "omitted",
                    "public_locator": null,
                    "sha256": null
                },
                {
                    "claim_id": "c-omit",
                    "publication_mode": "downgraded_unproved",
                    "public_locator": null,
                    "sha256": null
                }
            ]))?,
        )?;
        assert!(verify_claim_links_against_github_links(&dup_path, &[]).is_err());

        let bad_sha_path = dir.path().join("bad_sha.json");
        fs::write(
            &bad_sha_path,
            serde_json::to_vec(&json!([
                {
                    "claim_id": "c-gh",
                    "publication_mode": "linked_github",
                    "public_locator": pinned_url,
                    "sha256": "NOT_HEX"
                }
            ]))?,
        )?;
        assert!(
            verify_claim_links_against_github_links(&bad_sha_path, &[json!({"url": pinned_url})],)
                .is_err()
        );

        let anchored_path = dir.path().join("anchored.json");
        let anchored_url = format!("{pinned_url}#L1-L10");
        let other_anchor_url = format!("{pinned_url}#L20-L30");
        fs::write(
            &anchored_path,
            serde_json::to_vec(&json!([
                {
                    "claim_id": "c-gh",
                    "publication_mode": "linked_github",
                    "public_locator": anchored_url,
                    "sha256": SAMPLE_DIGEST_HEX
                },
                {
                    "claim_id": "c-partial-gh",
                    "publication_mode": "linked_partial_proof",
                    "public_locator": format!("{pinned_url}#L3"),
                    "sha256": null
                },
                {
                    "claim_id": "c-partial-ext",
                    "publication_mode": "linked_partial_proof",
                    "public_locator": "https://zenodo.org/records/12345",
                    "sha256": SAMPLE_DIGEST_HEX
                }
            ]))?,
        )?;
        assert_eq!(
            verify_claim_links_against_github_links(&anchored_path, &[json!({"url": pinned_url})])?,
            3
        );
        assert_eq!(
            verify_claim_links_against_github_links(
                &anchored_path,
                &[json!({"url": other_anchor_url})],
            )?,
            3
        );

        let edited_omit_path = dir.path().join("edited_omit.json");
        fs::write(
            &edited_omit_path,
            serde_json::to_vec(&json!([
                {
                    "claim_id": "c-omit",
                    "publication_mode": "omitted",
                    "public_locator": "https://example.org/extra",
                    "sha256": null
                }
            ]))?,
        )?;
        assert!(verify_claim_links_against_github_links(&edited_omit_path, &[]).is_err());

        let edited_down_path = dir.path().join("edited_down.json");
        fs::write(
            &edited_down_path,
            serde_json::to_vec(&json!([
                {
                    "claim_id": "c-down",
                    "publication_mode": "downgraded_unproved",
                    "public_locator": null,
                    "sha256": SAMPLE_DIGEST_HEX
                }
            ]))?,
        )?;
        assert!(verify_claim_links_against_github_links(&edited_down_path, &[]).is_err());

        let missing_partial_gh = dir.path().join("missing_partial_gh.json");
        fs::write(
            &missing_partial_gh,
            serde_json::to_vec(&json!([
                {
                    "claim_id": "c-partial-gh",
                    "publication_mode": "linked_partial_proof",
                    "public_locator": anchored_url,
                    "sha256": null
                }
            ]))?,
        )?;
        assert!(verify_claim_links_against_github_links(&missing_partial_gh, &[]).is_err());
        Ok(())
    }

    fn insert_snapshot_record(snap: &mut StoreSnapshot, kind: &str, key: &str, value: Value) {
        snap.records.entry(kind.to_string()).or_default().insert(
            key.to_string(),
            StoredRecord {
                value,
                digest: SAMPLE_DIGEST_HEX.into(),
            },
        );
    }

    fn make_attested_v2_attempt(
        canon_attack_root: &str,
        objective_id: &str,
        acc_id: &str,
        result_sha: &str,
        receipt_sha: &str,
        res_doc: &Value,
    ) -> Result<Value, Box<dyn std::error::Error>> {
        let claim_obj = json!({
            "statement": "∀ n : Nat, n ≥ 1 → n + 0 = n",
            "quantifiers": [],
            "assumption_ids": [],
            "proof_policy": "lean-kernel",
            "scope": {"kind": "named", "name": "unit_lean"}
        });
        let claim_id = crate::math_search::compute_claim_identity(&claim_obj)?;
        let formal_target = res_doc["formal_target"].clone();
        let formal_semantics = res_doc["formal_semantics"].clone();
        let ax_status = res_doc["axiom_check_status"]
            .as_str()
            .unwrap_or("passed_standard");
        let cand = json!({
            "outcome": "proof",
            "claim_identity": claim_id,
            "classification": "analytical",
            "standard": "lean-kernel",
            "dependency_ids": [],
            "formal_target": formal_target
        });
        let cdig = compute_canonical_digest(&cand)?;
        let ck_id = format!("checkpoint-{acc_id}");
        let ck_sha = compute_canonical_digest(&json!({"id": ck_id, "cdig": cdig}))?;
        let main_acc = json!({
            "id": acc_id,
            "obligation_id": "obligation-000001",
            "checkpoint_id": ck_id,
            "status": "accepted",
            "standard": "lean-kernel",
            "classification": "analytical",
            "outcome": "proof",
            "witness_eligible": true,
            "dependency_ids": [],
            "claim": claim_obj,
            "claim_identity": claim_id,
            "checkpoint_sha256": ck_sha,
            "result_candidate_digest": cdig,
            "isolation_assurance_tier": "observed_runtime_rollout",
            "independence_standing": "cross_family_attested",
            "axiom_check_status": ax_status,
            "formal_target": formal_target,
            "formal_semantics": formal_semantics,
            "verified_step_evidence": {
                "schema_version": 1,
                "entries": [{
                    "step": "step-lean-unit",
                    "kind": "lean",
                    "status": "pass",
                    "exit_code": 0,
                    "result_sha256": result_sha,
                    "receipt_sha256": receipt_sha,
                    "axiom_check_status": ax_status
                }]
            }
        });
        let acceptances = vec![main_acc];
        Ok(json!({
            "schema_version": 1,
            "summary_policy_version": 2,
            "attack_root": canon_attack_root,
            "objective_id": objective_id,
            "contract": {
                "root_obligation": "obligation-000001",
                "proof_policy": "lean-kernel",
                "original_claim": claim_obj
            },
            "state": {
                "proof_status": "proved",
                "execution_status": "resolved",
                "witness_mode": "strict_v2",
                "root_resolution_eligible": true,
                "root_resolution_outcome": "proof",
                "root_witness_kind": "direct_proof",
                "root_witness_acceptance_ids": [acc_id],
                "root_witness_route_ids": []
            },
            "obligations": [{
                "id": "obligation-000001",
                "status": "accepted",
                "proof_policy": "lean-kernel",
                "claim": claim_obj
            }],
            "routes": [],
            "checkpoints": [{
                "id": ck_id,
                "obligation_id": "obligation-000001",
                "kind": "proof",
                "claim": claim_obj,
                "claim_identity": claim_id,
                "checkpoint_sha256": ck_sha,
                "result_candidate": cand,
                "result_candidate_digest": cdig
            }],
            "isolation_assurance_tier": "observed_runtime_rollout",
            "independence_standing": "cross_family_attested",
            "axiom_check_status": ax_status,
            "acceptances": acceptances
        }))
    }

    fn make_formal_claim_json(result_id: &str) -> Value {
        json!([{
            "id": "c-formal",
            "statement": "∀ n : Nat, n ≥ 1 → n + 0 = n",
            "strength_class": "strong_local",
            "weakest_sufficient": {
                "statement": "∀ n : Nat, n ≥ 1 → n + 0 = n",
                "surplus_justification": null
            },
            "support_ref": {"kind": "result", "id": result_id},
            "verification_standing": "formally_checked",
            "falsification_audit": null
        }])
    }

    #[test]
    fn rejects_external_fulltext_standing_on_non_external_claims()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;
        let store = ResearchStore::open(dir.path(), true)?;
        let mut snap = store.load_snapshot()?;
        insert_snapshot_record(
            &mut snap,
            "reading",
            "rd-1",
            json!({"id": "rd-1", "version_id": "arxiv:2501.00001v1", "depth": "fulltext"}),
        );
        let artifacts = ArtifactStore::new(dir.path().to_path_buf());
        for strength_class in [
            "strong_local",
            "directional_or_witness_local",
            "computational_observation",
        ] {
            let raw = json!([{
                "id": "c-bypass",
                "statement": "Claim attempting external_fulltext standing.",
                "strength_class": strength_class,
                "weakest_sufficient": {
                    "statement": "Claim attempting external_fulltext standing.",
                    "surplus_justification": null
                },
                "support_ref": {
                    "kind": "reading",
                    "reading_id": "rd-1",
                    "version_id": "arxiv:2501.00001v1",
                    "locator": "Theorem 1"
                },
                "verification_standing": "external_fulltext",
                "falsification_audit": null
            }]);
            let err = validate_auxiliary_claims(&raw, &snap, &artifacts);
            assert!(err.is_err_and(|e| e.to_string().contains("auxiliary_claim_standing_invalid")));
        }

        let strong_external = AuxiliaryClaim {
            id: "c-stored".into(),
            statement: "Stored strong local claim.".into(),
            strength_class: ClaimStrengthClass::StrongLocal,
            weakest_sufficient: Some(WeakestSufficientForm {
                statement: "Stored strong local claim.".into(),
                surplus_justification: None,
            }),
            support_ref: ClaimRef::Computation {
                id: "exec-1".into(),
            },
            verification_standing: VerificationStanding::ExternalFulltext,
            falsification_audit: None,
            assumption_ids: None,
            formal_target: None,
        };
        assert_eq!(
            inspect_v7_auxiliary_readiness(&[strong_external]),
            (true, false)
        );
        Ok(())
    }

    #[test]
    fn enforces_strict_formally_checked_acceptance_rules() -> Result<(), Box<dyn std::error::Error>>
    {
        let dir = tempdir()?;
        let verifier_td = tempdir()?;
        let verifier_dir = verifier_td.path().join("verifier");
        let att_dir = dir.path().join("attack-a");
        let step_dir = att_dir.join("main-attack/deterministic/step-lean-unit");
        fs::create_dir_all(att_dir.join(".search"))?;
        fs::create_dir_all(&step_dir)?;
        fs::write(
            step_dir.join("lakefile.toml"),
            "name = \"step_check\"\ndefaultTargets = [\"Main\"]\n\n[[lean_lib]]\nname = \"Main\"\n",
        )?;
        fs::write(
            step_dir.join("Main.lean"),
            "theorem verified_prop : ∀ n : Nat, n ≥ 1 → n + 0 = n := by\n  intro n _\n  exact Nat.add_zero n\n",
        )?;
        fs::write(
            step_dir.join("axioms-check.lean"),
            "import Main\n#print axioms verified_prop\n",
        )?;
        fs::write(
            step_dir.join(crate::math_search::LEAN_FORMAL_TARGET_FILE_NAME),
            serde_json::to_vec(&json!({
                "outcome": "proof",
                "module": "Main",
                "declaration": "verified_prop",
                "proposition": "∀ n : Nat, n ≥ 1 → n + 0 = n",
                "claim_statement": "∀ n : Nat, n ≥ 1 → n + 0 = n",
                "assumption_ids": []
            }))?,
        )?;
        let att_owned = att_dir.clone();
        let vdir_owned = verifier_dir.clone();
        let run_res: Result<(), String> = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| e.to_string())?;
            rt.block_on(crate::math_search::verify_attack_step_in_verifier_dir(
                &att_owned,
                "main-attack",
                "step-lean-unit",
                crate::math_search::StepVerifyKind::Lean,
                Some(&vdir_owned),
            ))
            .map(|_| ())
            .map_err(|e| e.to_string())
        })
        .join()
        .map_err(|_| "verifier thread panicked".to_string())?;
        run_res.map_err(std::io::Error::other)?;
        let canon_attack_root = fs::canonicalize(&att_dir)?.to_string_lossy().into_owned();
        let res_bytes = fs::read(step_dir.join("result.json"))?;
        let res_sha = compute_sha256_hex(&res_bytes);
        let res_doc: Value = serde_json::from_slice(&res_bytes)?;
        let receipt_sha = res_doc["receipt_sha256"]
            .as_str()
            .ok_or("receipt_sha256")?
            .to_string();
        let mut step_rec: Value = serde_json::from_slice(&fs::read(
            att_dir
                .join(".search/verified-steps")
                .join(format!("{receipt_sha}.json")),
        )?)?;
        if let Some(obj) = step_rec.as_object_mut() {
            obj.insert("attack_root".into(), json!(canon_attack_root));
            obj.insert("objective_id".into(), json!("obj-a"));
        }

        let store = ResearchStore::open(dir.path(), true)?;
        let artifacts = ArtifactStore::new(dir.path().to_path_buf());
        let mut ws_rev = store.load_snapshot()?.revision;
        ws_rev = crate::review::register_review_route(
            dir.path(),
            json!({
                "id": "route-openai",
                "adapter": "openai_responses_v1",
                "model": "gpt-6.3-astra",
                "endpoint": "https://api.openai.com/v1/responses",
                "configuration": {}
            }),
            ws_rev,
            "unit-route",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        ws_rev = crate::review::set_review_budget(
            dir.path(),
            Some(32),
            "unit budget",
            ws_rev,
            "unit-bud",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        ws_rev = crate::review::record_route_probe(
            dir.path(),
            json!({
                "id": "probe-openai",
                "route_id": "route-openai",
                "status": "completed",
                "allowed_control": "allow-unit",
                "evidence_control": "evid-unit",
                "observed_text": "allow-unit evid-unit",
                "excluded_sources_checked": crate::review::EXCLUDED_SOURCES,
                "excluded_controls": [],
                "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                "context_evidence": {
                    "input_verified": true,
                    "context_provenance": "harness_constructed_http_wire",
                    "excluded_sources": crate::review::EXCLUDED_SOURCES,
                    "tool_calls_count": 0,
                    "compaction_detected": false,
                    "canary_clean": true,
                    "email_leak_clean": true,
                    "isolation_assurance_tier": "harness_constructed_http_wire"
                }
            }),
            ws_rev,
            "unit-probe",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let current_key = compute_canonical_digest(&json!({
            "attack_root": canon_attack_root,
            "objective_id": "obj-a"
        }))?;

        let mut att_current = make_attested_v2_attempt(
            &canon_attack_root,
            "obj-a",
            "acc-lean",
            &res_sha,
            &receipt_sha,
            &res_doc,
        )?;
        let cdig = compute_canonical_digest(&att_current["contract"])?;
        let ck_id = att_current["checkpoints"][0]["id"]
            .as_str()
            .ok_or("ck_id")?
            .to_string();
        let pkt_obj = json!({
            "id": ck_id,
            "obligation_id": "obligation-000001",
            "kind": "proof",
            "claim": att_current["checkpoints"][0]["claim"],
            "result_candidate": att_current["checkpoints"][0]["result_candidate"]
        });
        let ck_sha = compute_canonical_digest(&pkt_obj)?;
        let out_doc = json!({
            "decision": "approve",
            "objective_id": "obj-a",
            "contract_digest": cdig,
            "target_id": ck_id,
            "packet_sha256": ck_sha,
            "checkpoint_sha256": ck_sha,
            "reviewer_id": "rev-unit-acc-lean",
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open"}}
        });
        let out_ref = artifacts.put_bytes(
            encode_canonical_json(&out_doc)?.as_bytes(),
            "application/json",
        )?;
        ws_rev = crate::review::create_review_assignment(
            dir.path(),
            json!({
                "id": "asg-unit-acc-lean",
                "dossier_id": ck_id,
                "role": "result",
                "route_id": "route-openai",
                "reviewer_id": "rev-unit-acc-lean",
                "author_id": "author-1",
                "context": {
                    "objective_id": "obj-a",
                    "contract_digest": cdig,
                    "target_id": ck_id,
                    "packet_sha256": ck_sha,
                    "checkpoint_sha256": ck_sha,
                    "native_packet": pkt_obj
                }
            }),
            ws_rev,
            "unit-asg",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let _ = crate::review::record_review_run(
            dir.path(),
            json!({
                "id": "run-unit-acc-lean",
                "assignment_id": "asg-unit-acc-lean",
                "route_id": "route-openai",
                "status": "completed",
                "output": out_ref,
                "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                "context_evidence": {
                    "input_verified": true,
                    "context_provenance": "harness_constructed_http_wire",
                    "excluded_sources": crate::review::EXCLUDED_SOURCES,
                    "tool_calls_count": 0,
                    "compaction_detected": false,
                    "canary_clean": true,
                    "email_leak_clean": true,
                    "isolation_assurance_tier": "harness_constructed_http_wire"
                }
            }),
            ws_rev,
            "unit-run",
        )?;
        att_current["checkpoints"][0]["checkpoint_sha256"] = json!(ck_sha);
        att_current["acceptances"][0]["checkpoint_sha256"] = json!(ck_sha);
        att_current["acceptances"][0]["review_assignment_id"] = json!("asg-unit-acc-lean");
        att_current["acceptances"][0]["acceptance_policy_version"] = json!(2);
        att_current["acceptances"][0]["attestation_invocation_id"] = json!("run-unit-acc-lean");
        att_current["acceptances"][0]["attestation_output_digest"] = json!(out_ref.sha256);
        let deliv_dig =
            compute_delivered_acceptance_canonical_digest(&att_current["acceptances"][0])?;
        let link_key = compute_canonical_digest(&json!({
            "attack_root": canon_attack_root,
            "objective_id": "obj-a",
            "acceptance_id": "acc-lean"
        }))?;
        let mut snap = store.load_snapshot()?;
        insert_snapshot_record(
            &mut snap,
            "native_acceptance_review",
            &link_key,
            json!({
                "attack_root": canon_attack_root,
                "objective_id": "obj-a",
                "acceptance_id": "acc-lean",
                "checkpoint_id": ck_id,
                "delivered_acceptance_digest": deliv_dig,
                "review": {
                    "assignment_id": "asg-unit-acc-lean",
                    "invocation_id": "run-unit-acc-lean",
                    "output_digest": out_ref.sha256,
                    "reviewer_id": "rev-unit-acc-lean",
                    "checkpoint_sha256": ck_sha,
                    "contract_digest": cdig,
                    "strict_envelope": true,
                    "acceptance_policy_version": 2,
                    "summary_policy_version": 2
                }
            }),
        );
        let att_current_dig = compute_canonical_digest(&att_current)?;
        insert_snapshot_record(&mut snap, "native_attempt", &att_current_dig, att_current);
        insert_snapshot_record(
            &mut snap,
            "native_attempt_current",
            &current_key,
            json!({
                "attack_root": canon_attack_root,
                "objective_id": "obj-a",
                "native_attempt_digest": att_current_dig,
                "summary_policy_version": 2
            }),
        );
        let step_ver_key =
            compute_native_step_verification_key(&canon_attack_root, "obj-a", &receipt_sha)?;
        insert_snapshot_record(
            &mut snap,
            "native_step_verification",
            &step_ver_key,
            step_rec,
        );
        validate_auxiliary_claims_in_verifier_dir(
            &make_formal_claim_json(&att_current_dig),
            &snap,
            &artifacts,
            Some(&verifier_dir),
        )?;
        validate_auxiliary_claims_in_verifier_dir(
            &make_formal_claim_json("acc-lean"),
            &snap,
            &artifacts,
            Some(&verifier_dir),
        )?;

        let mut mixed_snap = snap.clone();
        let mut mixed_att = make_attested_v2_attempt(
            &canon_attack_root,
            "obj-a",
            "acc-lean",
            &res_sha,
            &receipt_sha,
            &res_doc["formal_semantics"],
        )?;
        if let Some(accs) = mixed_att["acceptances"].as_array_mut() {
            accs.push(json!({
                "id": "acc-informal",
                "status": "accepted",
                "standard": "reviewed",
                "outcome": "proof",
                "isolation_assurance_tier": "observed_runtime_rollout",
                "independence_standing": "cross_family_attested"
            }));
        }
        insert_snapshot_record(
            &mut mixed_snap,
            "native_attempt",
            &att_current_dig,
            mixed_att,
        );
        assert!(
            validate_auxiliary_claims_in_verifier_dir(
                &make_formal_claim_json(&att_current_dig),
                &mixed_snap,
                &artifacts,
                Some(&verifier_dir),
            )
            .is_err()
        );
        assert!(
            validate_auxiliary_claims_in_verifier_dir(
                &make_formal_claim_json("acc-informal"),
                &mixed_snap,
                &artifacts,
                Some(&verifier_dir),
            )
            .is_err()
        );

        let mut inherit_snap = snap.clone();
        insert_snapshot_record(
            &mut inherit_snap,
            "native_attempt",
            &att_current_dig,
            json!({
                "schema_version": 1,
                "summary_policy_version": 2,
                "attack_root": canon_attack_root,
                "objective_id": "obj-a",
                "isolation_assurance_tier": "observed_runtime_rollout",
                "independence_standing": "cross_family_attested",
                "axiom_check_status": "passed_zero_axioms",
                "acceptances": [{
                    "id": "acc-missing-axiom",
                    "status": "accepted",
                    "standard": "lean-kernel",
                    "outcome": "proof",
                    "isolation_assurance_tier": "observed_runtime_rollout",
                    "independence_standing": "cross_family_attested"
                }]
            }),
        );
        assert!(
            validate_auxiliary_claims_in_verifier_dir(
                &make_formal_claim_json("acc-missing-axiom"),
                &inherit_snap,
                &artifacts,
                Some(&verifier_dir),
            )
            .is_err()
        );

        let mut bad_parent_tier_snap = snap.clone();
        let mut bad_tier_att = make_attested_v2_attempt(
            &canon_attack_root,
            "obj-a",
            "acc-lean",
            &res_sha,
            &receipt_sha,
            &res_doc["formal_semantics"],
        )?;
        bad_tier_att["isolation_assurance_tier"] = json!("bogus_tier");
        insert_snapshot_record(
            &mut bad_parent_tier_snap,
            "native_attempt",
            &att_current_dig,
            bad_tier_att,
        );
        assert!(
            validate_auxiliary_claims_in_verifier_dir(
                &make_formal_claim_json(&att_current_dig),
                &bad_parent_tier_snap,
                &artifacts,
                Some(&verifier_dir),
            )
            .is_err()
        );
        assert!(
            validate_auxiliary_claims_in_verifier_dir(
                &make_formal_claim_json("acc-lean"),
                &bad_parent_tier_snap,
                &artifacts,
                Some(&verifier_dir),
            )
            .is_err()
        );

        let mut superseded_snap = snap.clone();
        let old_att = make_attested_v2_attempt(
            &canon_attack_root,
            "obj-a",
            "acc-old-only",
            &res_sha,
            &receipt_sha,
            &res_doc["formal_semantics"],
        )?;
        let old_att_dig = compute_canonical_digest(&old_att)?;
        insert_snapshot_record(
            &mut superseded_snap,
            "native_attempt",
            &old_att_dig,
            old_att,
        );
        let old_attempt_err = validate_auxiliary_claims_in_verifier_dir(
            &make_formal_claim_json(&old_att_dig),
            &superseded_snap,
            &artifacts,
            Some(&verifier_dir),
        );
        assert!(
            old_attempt_err.is_err_and(|e| e.to_string().contains("problem_attempt_superseded"))
        );
        let old_acc_err = validate_auxiliary_claims_in_verifier_dir(
            &make_formal_claim_json("acc-old-only"),
            &superseded_snap,
            &artifacts,
            Some(&verifier_dir),
        );
        assert!(old_acc_err.is_err_and(|e| e.to_string().contains("problem_attempt_superseded")));

        let mut ambiguous_snap = snap;
        let other_att = make_attested_v2_attempt(
            "/tmp/attack-b",
            "obj-b",
            "acc-lean",
            &res_sha,
            &receipt_sha,
            &res_doc["formal_semantics"],
        )?;
        let other_att_dig = compute_canonical_digest(&other_att)?;
        insert_snapshot_record(
            &mut ambiguous_snap,
            "native_attempt",
            &other_att_dig,
            other_att,
        );
        let other_cur_key = compute_canonical_digest(&json!({
            "attack_root": "/tmp/attack-b",
            "objective_id": "obj-b",
        }))?;
        insert_snapshot_record(
            &mut ambiguous_snap,
            "native_attempt_current",
            &other_cur_key,
            json!({
                "attack_root": "/tmp/attack-b",
                "objective_id": "obj-b",
                "native_attempt_digest": other_att_dig,
                "summary_policy_version": 2,
            }),
        );
        assert!(
            validate_auxiliary_claims_in_verifier_dir(
                &make_formal_claim_json("acc-lean"),
                &ambiguous_snap,
                &artifacts,
                Some(&verifier_dir),
            )
            .is_err()
        );
        Ok(())
    }

    #[tokio::test]
    async fn rejects_partial_proof_tree_bad_raw_base_userinfo_dup_claims_and_refuted_audit()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;
        let export_dir = dir.path().join("export");
        fs::create_dir(&export_dir)?;
        fs::write(
            export_dir.join(VALUE_EXPORT_FILE_NAME),
            serde_json::to_vec(&json!({
                "auxiliary_claims": [{"id": "c-1"}]
            }))?,
        )?;
        let proof_path = dir.path().join("partial.lean");
        fs::write(&proof_path, b"lemma x : True := trivial\n")?;

        let tree_links = dir.path().join("partial_tree.json");
        fs::write(
            &tree_links,
            serde_json::to_vec(&json!([{
                "claim_id": "c-1",
                "publication_mode": "linked_partial_proof",
                "public_locator": format!(
                    "https://github.com/example-org/proof-repo/tree/{SAMPLE_COMMIT_SHA}/proofs"
                ),
                "local_path": proof_path
            }]))?,
        )?;
        let tree_err = stage_claim_links(&export_dir, &tree_links, None, true, None).await;
        assert!(matches!(tree_err, Err(CoreError::Usage(_))));

        let userinfo_links = dir.path().join("userinfo.json");
        fs::write(
            &userinfo_links,
            serde_json::to_vec(&json!([{
                "claim_id": "c-1",
                "publication_mode": "linked_partial_proof",
                "public_locator": "https://user:secret@example.org/proof.pdf"
            }]))?,
        )?;
        assert!(
            stage_claim_links(&export_dir, &userinfo_links, None, false, None)
                .await
                .is_err()
        );

        let omit_links = dir.path().join("omit.json");
        fs::write(
            &omit_links,
            serde_json::to_vec(&json!([{
                "claim_id": "c-1",
                "publication_mode": "omitted"
            }]))?,
        )?;
        for bad_base in [
            "file:///etc",
            "https://user:pass@raw.githubusercontent.com",
            "https://raw.githubusercontent.com?q=1",
            "https://raw.githubusercontent.com#frag",
        ] {
            assert!(
                stage_claim_links(&export_dir, &omit_links, None, false, Some(bad_base))
                    .await
                    .is_err()
            );
        }

        let dup_export = dir.path().join("dup_export");
        fs::create_dir(&dup_export)?;
        fs::write(
            dup_export.join(VALUE_EXPORT_FILE_NAME),
            serde_json::to_vec(&json!({
                "auxiliary_claims": [{"id": "c-1"}, {"id": "c-1"}]
            }))?,
        )?;
        assert!(
            stage_claim_links(&dup_export, &omit_links, None, false, None)
                .await
                .is_err()
        );

        let refuted_audit = FalsificationAudit {
            reverse_direction_check: "counterexample search".into(),
            checks: vec![make_probe(AuditOutcome::Refuted)],
            performer_independence: PerformerIndependence::IndependentRoute,
            outcome: AuditOutcome::Refuted,
        };
        let refuted_comp = AuxiliaryClaim {
            id: "c-comp".into(),
            statement: "Empirical threshold observation.".into(),
            strength_class: ClaimStrengthClass::ComputationalObservation,
            weakest_sufficient: None,
            support_ref: ClaimRef::Computation {
                id: "exec-1".into(),
            },
            verification_standing: VerificationStanding::UnrefereedSessionOnly,
            falsification_audit: Some(refuted_audit.clone()),
            assumption_ids: None,
            formal_target: None,
        };
        let refuted_formal = AuxiliaryClaim {
            id: "c-formal".into(),
            statement: "Claim with voluntary refuted audit.".into(),
            strength_class: ClaimStrengthClass::StrongLocal,
            weakest_sufficient: Some(WeakestSufficientForm {
                statement: "Claim with voluntary refuted audit.".into(),
                surplus_justification: None,
            }),
            support_ref: ClaimRef::Result { id: "acc-1".into() },
            verification_standing: VerificationStanding::FormallyChecked,
            falsification_audit: Some(refuted_audit),
            assumption_ids: None,
            formal_target: None,
        };
        assert_eq!(
            inspect_v7_auxiliary_readiness(&[refuted_comp]),
            (true, false)
        );
        assert_eq!(
            inspect_v7_auxiliary_readiness(&[refuted_formal]),
            (true, false)
        );
        Ok(())
    }

    #[test]
    fn round26_p1_4_prepublish_projected_index_budget_matches_post_commit()
    -> Result<(), Box<dyn std::error::Error>> {
        let td = tempfile::tempdir()?;
        let store = crate::store::ResearchStore::open(td.path(), true)?;
        let arts = store.build_artifact_store();
        let mut snap = store.load_snapshot()?;

        let att_root = "/tmp/r26-p14-boundary";
        let obj_id = "objective-000001";
        let claim = json!({
            "statement": "Boundary parity claim.",
            "quantifiers": [],
            "assumption_ids": [],
            "proof_policy": "reviewed",
            "scope": {"kind": "named", "name": "b"}
        });
        let cid = compute_claim_identity(&claim)?;
        let cand = json!({
            "outcome": "proof",
            "claim_identity": cid,
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": []
        });
        let cand_dig = compute_canonical_digest(&cand)?;
        let ck_rec = json!({
            "id": "checkpoint-000001",
            "obligation_id": "obligation-000001",
            "kind": "proof",
            "node_id": "node-000001",
            "claim": claim,
            "origin": {"kind": "journal_move", "move": 1},
            "origin_kind": "journal_move",
            "evidence_digests": ["a".repeat(64)],
            "result_candidate": cand
        });
        let ck_sha = crate::math_search::compute_checkpoint_canonical_digest(&ck_rec)?;
        let mut ck_entry = ck_rec;
        ck_entry["checkpoint_sha256"] = json!(ck_sha);
        ck_entry["result_candidate_digest"] = json!(cand_dig);
        let acc = json!({
            "id": "acceptance-000001",
            "checkpoint_id": "checkpoint-000001",
            "obligation_id": "obligation-000001",
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "status": "invalidated",
            "claims_openness": true,
            "evidence_digests": ["a".repeat(64)],
            "dependency_ids": [],
            "claim_identity": cid,
            "checkpoint_sha256": ck_sha,
            "result_candidate_digest": cand_dig,
            "acceptance_policy_version": 2,
            "review_id": "review-000001"
        });
        let deliv_dig = compute_delivered_acceptance_canonical_digest(&acc)?;
        let lc_key = compute_canonical_digest(&json!({
            "attack_root": att_root,
            "objective_id": obj_id,
            "acceptance_id": "acceptance-000001",
            "delivered_acceptance_digest": deliv_dig
        }))?;
        let lc_val = json!({
            "attack_root": att_root,
            "objective_id": obj_id,
            "acceptance_id": "acceptance-000001",
            "status": "invalidated",
            "delivered_acceptance_digest": deliv_dig,
            "checkpoint_id": "checkpoint-000001",
            "reason": "controller_invalidated"
        });
        let summary = json!({
            "summary_policy_version": 2,
            "attack_root": att_root,
            "objective_id": obj_id,
            "contract": {
                "schema_version": 1,
                "original_claim": claim,
                "assumption_ids": [],
                "root_obligation": "obligation-000001",
                "root_attack_slug": "main-b",
                "requested_outcome": "proof",
                "proof_policy": "reviewed",
                "required_deliverables": ["proof.tex"]
            },
            "obligations": [{"id": "obligation-000001", "claim": claim, "proof_policy": "reviewed", "status": "open"}],
            "checkpoints": [ck_entry],
            "acceptances": [acc],
            "routes": [],
            "state": {
                "proof_status": "open",
                "execution_status": "open",
                "witness_mode": "strict_v2",
                "root_resolution_eligible": false,
                "root_resolution_outcome": null,
                "root_witness_kind": null,
                "root_witness_acceptance_ids": [],
                "root_witness_route_ids": []
            }
        });
        let summary_dig = compute_canonical_digest(&summary)?;

        // Each empty event costs 1 index unit. The projected transaction writes 3 records
        // (`native_attempt`, `native_attempt_current`, `native_acceptance_lifecycle`), so the new
        // delivery event costs `1 + 3 = 4` index units!
        // Place the pre-publish snapshot at `MAX_SNAPSHOT_INDEX_SCAN_UNITS - 4` events:
        //   - Pre-publish MUST PASS (total = MAX_SNAPSHOT_INDEX_SCAN_UNITS), AND
        //   - Immediate post-commit snapshot (with that exact 3-change delivery event appended)
        //     MUST ALSO PASS!
        let make_empty_ev = |rev: u64| crate::store::StoreEvent {
            revision: rev,
            request_id: format!("e-{rev}"),
            operation: "test.nop".into(),
            payload: json!({}),
            changes: Vec::new(),
            result: json!({}),
            digest: "0".repeat(64),
        };
        let exact_fit_count = MAX_SNAPSHOT_INDEX_SCAN_UNITS - 4;
        snap.events = (1..=exact_fit_count as u64).map(make_empty_ev).collect();
        validate_proposed_native_attempt_lifecycle_before_publish(
            &snap,
            &arts,
            &summary,
            &[],
            &[(lc_key.clone(), lc_val.clone())],
            &[],
            2, // native_attempt + native_attempt_current
        )?;
        let mut post_snap = snap.clone();
        post_snap
            .records
            .entry("native_acceptance_lifecycle".into())
            .or_default()
            .insert(
                lc_key.clone(),
                crate::store::StoredRecord {
                    value: lc_val.clone(),
                    digest: compute_canonical_digest(&lc_val)?,
                },
            );
        post_snap.events.push(crate::store::StoreEvent {
            revision: (exact_fit_count + 1) as u64,
            request_id: "deliver-exact-fit".into(),
            operation: "native_math.deliver_attempt".into(),
            payload: json!({"digest": summary_dig}),
            changes: vec![
                crate::store::StoreChange {
                    kind: "native_attempt".into(),
                    key: summary_dig.clone(),
                    value: summary.clone(),
                },
                crate::store::StoreChange {
                    kind: "native_attempt_current".into(),
                    key: "cur".into(),
                    value: json!({
                        "attack_root": att_root,
                        "objective_id": obj_id,
                        "native_attempt_digest": summary_dig
                    }),
                },
                crate::store::StoreChange {
                    kind: "native_acceptance_lifecycle".into(),
                    key: lc_key.clone(),
                    value: lc_val.clone(),
                },
            ],
            result: json!({}),
            digest: "1".repeat(64),
        });
        let post_stats = validate_native_attempt_delivery_event_and_omissions_with_stats(
            &post_snap,
            Some(&arts),
            Some(&summary_dig),
            &summary,
            true,
        )?;
        assert_eq!(
            post_stats.lifecycle_event_scans,
            MAX_SNAPSHOT_INDEX_SCAN_UNITS
        );

        // One single extra existing event pushes the projected post-commit cost to
        // `MAX_SNAPSHOT_INDEX_SCAN_UNITS + 1`: pre-publish MUST REFUSE BEFORE COMMIT!
        snap.events
            .push(make_empty_ev((exact_fit_count + 1) as u64));
        let err = validate_proposed_native_attempt_lifecycle_before_publish(
            &snap,
            &arts,
            &summary,
            &[],
            &[(lc_key, lc_val)],
            &[],
            2,
        )
        .err()
        .ok_or("pre-publish must refuse when projected post-commit event exceeds budget")?;
        assert!(
            err.to_string()
                .contains("native_attempt_lifecycle_resource_limit"),
            "expected native_attempt_lifecycle_resource_limit, got: {err}"
        );
        Ok(())
    }

    #[test]
    fn round29_p1_4_all_accepted_chronology_projected_budget_parity_and_lifecycle_index_work()
    -> Result<(), Box<dyn std::error::Error>> {
        // Part A (Round 28 P2-1 / P2-2): Verify `NativeLifecycleLogicalIndex` validates N=1,000
        // existing + N=1,000 proposed lifecycles in O(N log N) work (tight budget 3*N+10, where
        // quadratic O(N^2) = 1,000,000 would immediately exhaust budget) and rejects logical-
        // identity status substitution.
        const BULK_N: usize = 1_000;
        let att_root = "/tmp/r29-p14-budget";
        let obj_id = "objective-000001";
        let mut existing_lcs: BTreeMap<String, crate::store::StoredRecord> = BTreeMap::new();
        let mut proposed_lcs: Vec<(String, Value)> = Vec::with_capacity(BULK_N);
        for i in 0..BULK_N {
            let aid = format!("acceptance-{i:06}");
            let dig = crate::fs_atomic::compute_sha256_hex(format!("deliv-{i}").as_bytes());
            let lc_key = compute_canonical_digest(&json!({
                "attack_root": att_root,
                "objective_id": obj_id,
                "acceptance_id": aid,
                "delivered_acceptance_digest": dig
            }))?;
            let lc_val = json!({
                "attack_root": att_root,
                "objective_id": obj_id,
                "acceptance_id": aid,
                "status": "invalidated",
                "delivered_acceptance_digest": dig,
                "checkpoint_id": "checkpoint-000001",
                "reason": "controller_invalidated"
            });
            existing_lcs.insert(
                lc_key.clone(),
                crate::store::StoredRecord {
                    value: lc_val.clone(),
                    digest: compute_canonical_digest(&lc_val)?,
                },
            );
            proposed_lcs.push((lc_key, lc_val));
        }
        let mut tight_budget = crate::math_search::WitnessWorkBudget::new(3 * BULK_N + 10);
        let mut lc_idx = NativeLifecycleLogicalIndex::build_from_records(
            Some(&existing_lcs),
            att_root,
            obj_id,
            &mut tight_budget,
        )?;
        for (k, v) in &proposed_lcs {
            lc_idx.verify_and_record(k, v, &mut tight_budget)?;
        }
        let mut sub_lc = proposed_lcs[0].1.clone();
        sub_lc["status"] = json!("superseded");
        let sub_key = compute_canonical_digest(&json!({
            "attack_root": att_root,
            "objective_id": obj_id,
            "acceptance_id": "acceptance-000000",
            "delivered_acceptance_digest": "f".repeat(64)
        }))?;
        let mut conflict_budget = crate::math_search::WitnessWorkBudget::new(64);
        let sub_err = lc_idx
            .verify_and_record(&sub_key, &sub_lc, &mut conflict_budget)
            .err()
            .ok_or("logical-identity status substitution must fail")?;
        assert!(
            sub_err
                .to_string()
                .contains("native_attempt_lifecycle_conflict"),
            "expected native_attempt_lifecycle_conflict, got: {sub_err}"
        );

        // Part B (Round 28 P1-4 / Section 3 #6): Exact projected snapshot-index budget parity for
        // an ENTIRELY ACCEPTED summary whose checkpoint has an earlier authenticated store adverse
        // review (forcing BOTH review_index AND event_indexes construction in the all-accepted
        // chronology path!).
        let td = tempfile::tempdir()?;
        let ws = td.path().join("ws-r29-p14-all-acc");
        let mut ws_rev = crate::problem::init_problem_workspace(
            &ws,
            json!({
                "slug": "r29-p14-all-acc",
                "area": "math.NT",
                "field": "Number Theory",
                "authors": ["author-1"],
                "statement": "All-accepted chronology projected budget parity theorem.",
                "review_protocol": "exactory-problem-review-v7"
            }),
            0,
            "init-r29-p14",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        ws_rev = crate::review::register_review_route(
            &ws,
            json!({
                "id": "route-openai",
                "adapter": "openai_responses_v1",
                "model": "gpt-6.3-astra",
                "endpoint": "https://api.openai.com/v1/responses",
                "configuration": {}
            }),
            ws_rev,
            "reg-r29-p14",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        ws_rev = crate::review::set_review_budget(
            &ws,
            Some(2048),
            "r29 budget",
            ws_rev,
            "bud-r29",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        ws_rev = crate::review::record_route_probe(
            &ws,
            json!({
                "id": "probe-r29-p14",
                "route_id": "route-openai",
                "status": "completed",
                "allowed_control": "allow-r29",
                "evidence_control": "evid-r29",
                "observed_text": "allow-r29 evid-r29",
                "excluded_sources_checked": crate::review::EXCLUDED_SOURCES,
                "excluded_controls": [],
                "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                "context_evidence": {
                    "input_verified": true,
                    "context_provenance": "harness_constructed_http_wire",
                    "excluded_sources": crate::review::EXCLUDED_SOURCES,
                    "tool_calls_count": 0,
                    "compaction_detected": false,
                    "canary_clean": true,
                    "email_leak_clean": true,
                    "isolation_assurance_tier": "harness_constructed_http_wire"
                }
            }),
            ws_rev,
            "probe-r29-p14",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let store = crate::store::ResearchStore::open(&ws, false)?;
        let arts = store.build_artifact_store();

        let claim = json!({
            "statement": "All-accepted chronology projected budget parity theorem.",
            "quantifiers": [],
            "assumption_ids": [],
            "proof_policy": "reviewed",
            "scope": {"kind": "named", "name": "r29p14"}
        });
        let contract = json!({
            "schema_version": 1,
            "original_claim": claim,
            "assumption_ids": [],
            "root_obligation": "obligation-000001",
            "root_attack_slug": "main-r29p14",
            "requested_outcome": "proof",
            "proof_policy": "reviewed",
            "required_deliverables": ["proof.tex"]
        });
        let cdig = compute_canonical_digest(&contract)?;
        let cid = crate::math_search::compute_claim_identity(&claim)?;
        let cand = json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "claim_identity": cid,
            "dependency_ids": []
        });
        let cand_dig = compute_canonical_digest(&cand)?;
        let ck_rec = json!({
            "id": "checkpoint-000001",
            "node_id": "node-000001",
            "obligation_id": "obligation-000001",
            "kind": "proof",
            "claim": claim,
            "origin": {"kind": "journal_move", "move": 1},
            "evidence_digests": [],
            "result_candidate": cand
        });
        let ck_sha = crate::math_search::compute_checkpoint_canonical_digest(&ck_rec)?;

        // 1. Earlier adverse review (rev < approval) so chronology branch builds event index!
        let adv_out = arts.put_bytes(
            crate::store::encode_canonical_json(&json!({
                "objective_id": obj_id,
                "contract_digest": cdig,
                "target_id": "checkpoint-000001",
                "packet_sha256": ck_sha,
                "checkpoint_sha256": ck_sha,
                "reviewer_id": "rev-adv-early",
                "decision": "reject",
                "classification": "analytical",
                "blocking_objections": ["earlier gap"],
                "findings": {"openness": {"outcome": "supported_open"}}
            }))?
            .as_bytes(),
            "application/json",
        )?;
        ws_rev = crate::review::create_review_assignment(
            &ws,
            json!({
                "id": "asg-adv-early",
                "dossier_id": "checkpoint-000001",
                "role": "native_math",
                "route_id": "route-openai",
                "reviewer_id": "rev-adv-early",
                "author_id": "author-1",
                "context": {
                    "objective_id": obj_id,
                    "contract_digest": cdig,
                    "target_id": "checkpoint-000001",
                    "checkpoint_sha256": ck_sha,
                    "packet_sha256": ck_sha,
                    "native_packet": ck_rec
                }
            }),
            ws_rev,
            "ca-adv-early",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        ws_rev = crate::review::record_review_run(
            &ws,
            json!({
                "id": "run-adv-early",
                "assignment_id": "asg-adv-early",
                "route_id": "route-openai",
                "status": "completed",
                "output": adv_out,
                "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                "context_evidence": {
                    "input_verified": true,
                    "context_provenance": "harness_constructed_http_wire",
                    "excluded_sources": crate::review::EXCLUDED_SOURCES,
                    "tool_calls_count": 0,
                    "compaction_detected": false,
                    "canary_clean": true,
                    "email_leak_clean": true,
                    "isolation_assurance_tier": "harness_constructed_http_wire"
                }
            }),
            ws_rev,
            "rr-adv-early",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;

        // 2. Later approving review (rev > adverse) for the all-accepted summary!
        let app_out = arts.put_bytes(
            crate::store::encode_canonical_json(&json!({
                "objective_id": obj_id,
                "contract_digest": cdig,
                "target_id": "checkpoint-000001",
                "packet_sha256": ck_sha,
                "checkpoint_sha256": ck_sha,
                "reviewer_id": "rev-app-late",
                "decision": "approve",
                "classification": "analytical",
                "blocking_objections": [],
                "findings": {"openness": {"outcome": "supported_open"}}
            }))?
            .as_bytes(),
            "application/json",
        )?;
        let app_out_dig = app_out.sha256.clone();
        ws_rev = crate::review::create_review_assignment(
            &ws,
            json!({
                "id": "asg-app-late",
                "dossier_id": "checkpoint-000001",
                "role": "native_math",
                "route_id": "route-openai",
                "reviewer_id": "rev-app-late",
                "author_id": "author-1",
                "context": {
                    "objective_id": obj_id,
                    "contract_digest": cdig,
                    "target_id": "checkpoint-000001",
                    "checkpoint_sha256": ck_sha,
                    "packet_sha256": ck_sha,
                    "native_packet": ck_rec
                }
            }),
            ws_rev,
            "ca-app-late",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let _ = crate::review::record_review_run(
            &ws,
            json!({
                "id": "run-app-late",
                "assignment_id": "asg-app-late",
                "route_id": "route-openai",
                "status": "completed",
                "output": app_out,
                "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                "context_evidence": {
                    "input_verified": true,
                    "context_provenance": "harness_constructed_http_wire",
                    "excluded_sources": crate::review::EXCLUDED_SOURCES,
                    "tool_calls_count": 0,
                    "compaction_detected": false,
                    "canary_clean": true,
                    "email_leak_clean": true,
                    "isolation_assurance_tier": "harness_constructed_http_wire"
                }
            }),
            ws_rev,
            "rr-app-late",
        )?;

        let mut ck_entry = ck_rec;
        ck_entry["checkpoint_sha256"] = json!(ck_sha);
        ck_entry["result_candidate_digest"] = json!(cand_dig);
        let acc = json!({
            "id": "acceptance-000001",
            "checkpoint_id": "checkpoint-000001",
            "obligation_id": "obligation-000001",
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "status": "accepted",
            "claims_openness": true,
            "evidence_digests": [],
            "dependency_ids": [],
            "claim_identity": cid,
            "checkpoint_sha256": ck_sha,
            "result_candidate_digest": cand_dig,
            "acceptance_policy_version": 2,
            "witness_eligible": true,
            "review_id": "review-000002",
            "review_assignment_id": "asg-app-late",
            "attestation_invocation_id": "run-app-late",
            "attestation_output_digest": app_out_dig
        });
        let deliv_dig = compute_delivered_acceptance_canonical_digest(&acc)?;
        let link_key = compute_canonical_digest(&json!({
            "attack_root": att_root,
            "objective_id": obj_id,
            "acceptance_digest": deliv_dig
        }))?;
        let link_val = json!({
            "attack_root": att_root,
            "objective_id": obj_id,
            "acceptance_digest": deliv_dig,
            "delivered_acceptance_digest": deliv_dig,
            "acceptance_id": "acceptance-000001",
            "checkpoint_id": "checkpoint-000001",
            "evidence_digests": [],
            "review": {
                "assignment_id": "asg-app-late",
                "invocation_id": "run-app-late",
                "output_digest": app_out_dig,
                "reviewer_id": "rev-app-late",
                "checkpoint_sha256": ck_sha,
                "contract_digest": cdig,
                "strict_envelope": true,
                "acceptance_policy_version": 2,
                "summary_policy_version": 2
            }
        });
        let summary = json!({
            "summary_policy_version": 2,
            "attack_root": att_root,
            "objective_id": obj_id,
            "contract": contract,
            "obligations": [{"id": "obligation-000001", "claim": claim, "proof_policy": "reviewed", "status": "accepted"}],
            "checkpoints": [ck_entry],
            "acceptances": [acc],
            "routes": [],
            "state": {
                "proof_status": "proved",
                "execution_status": "resolved",
                "witness_mode": "strict_v2",
                "root_resolution_eligible": true,
                "root_resolution_outcome": "proof",
                "root_witness_kind": "direct_proof",
                "root_witness_acceptance_ids": ["acceptance-000001"],
                "root_witness_route_ids": []
            }
        });
        let summary_dig = compute_canonical_digest(&summary)?;

        let mut snap = store.load_snapshot()?;
        let ridx_units =
            crate::review::ReviewSnapshotIndex::build_from_snapshot(&snap).indexed_record_count;
        let existing_ev_units: usize = snap.events.iter().map(|e| 1 + e.changes.len()).sum();
        // Projected tx changes = 2 (native_attempt + native_attempt_current) + 1 (new link) = 3 ->
        // new delivery event costs 1 + 3 = 4 units.
        let projected_ev_units = 4usize;
        let pad_empty_events =
            MAX_SNAPSHOT_INDEX_SCAN_UNITS - ridx_units - existing_ev_units - projected_ev_units;
        let base_rev = snap.events.last().map_or(0, |e| e.revision);
        let make_empty_ev = |rev: u64| crate::store::StoreEvent {
            revision: rev,
            request_id: format!("pad-{rev}"),
            operation: "test.nop".into(),
            payload: json!({}),
            changes: Vec::new(),
            result: json!({}),
            digest: "0".repeat(64),
        };
        snap.events
            .extend((1..=pad_empty_events as u64).map(|k| make_empty_ev(base_rev + k)));
        validate_proposed_native_attempt_lifecycle_before_publish(
            &snap,
            &arts,
            &summary,
            &[(link_key.clone(), link_val.clone())],
            &[],
            &[],
            2,
        )?;
        let mut post_snap = snap.clone();
        post_snap
            .records
            .entry("native_acceptance_review".into())
            .or_default()
            .insert(
                link_key.clone(),
                crate::store::StoredRecord {
                    value: link_val.clone(),
                    digest: compute_canonical_digest(&link_val)?,
                },
            );
        post_snap.events.push(crate::store::StoreEvent {
            revision: base_rev + pad_empty_events as u64 + 1,
            request_id: "deliver-all-acc-exact-fit".into(),
            operation: "native_math.deliver_attempt".into(),
            payload: json!({"digest": summary_dig}),
            changes: vec![
                crate::store::StoreChange {
                    kind: "native_attempt".into(),
                    key: summary_dig.clone(),
                    value: summary.clone(),
                },
                crate::store::StoreChange {
                    kind: "native_attempt_current".into(),
                    key: "cur".into(),
                    value: json!({
                        "attack_root": att_root,
                        "objective_id": obj_id,
                        "native_attempt_digest": summary_dig
                    }),
                },
                crate::store::StoreChange {
                    kind: "native_acceptance_review".into(),
                    key: link_key.clone(),
                    value: link_val.clone(),
                },
            ],
            result: json!({}),
            digest: "2".repeat(64),
        });
        let post_stats = validate_native_attempt_delivery_event_and_omissions_with_stats(
            &post_snap,
            Some(&arts),
            Some(&summary_dig),
            &summary,
            true,
        )?;
        assert_eq!(
            post_stats.lifecycle_event_scans + ridx_units,
            MAX_SNAPSHOT_INDEX_SCAN_UNITS
        );
        // +1 single extra event on post_snap ALSO exceeds MAX_SNAPSHOT_INDEX_SCAN_UNITS, proving
        // exact 1-to-1 unit parity between pre-publication and post-commit snapshot-index budgets.
        post_snap
            .events
            .push(make_empty_ev(base_rev + pad_empty_events as u64 + 2));
        let post_over_err = validate_native_attempt_delivery_event_and_omissions_with_stats(
            &post_snap,
            Some(&arts),
            Some(&summary_dig),
            &summary,
            true,
        )
        .err()
        .ok_or("post-commit must refuse when event+review index cost exceeds budget")?;
        assert!(
            post_over_err
                .to_string()
                .contains("native_attempt_lifecycle_resource_limit"),
            "expected native_attempt_lifecycle_resource_limit on post_snap, got: {post_over_err}"
        );

        // +1 single extra event pushes projected post-commit cost to MAX + 1 -> pre-publish MUST
        // REFUSE BEFORE COMMIT!
        snap.events
            .push(make_empty_ev(base_rev + pad_empty_events as u64 + 1));
        let over_err = validate_proposed_native_attempt_lifecycle_before_publish(
            &snap,
            &arts,
            &summary,
            &[(link_key, link_val)],
            &[],
            &[],
            2,
        )
        .err()
        .ok_or(
            "all-accepted chronology pre-publish must refuse when projected cost exceeds budget",
        )?;
        assert!(
            over_err
                .to_string()
                .contains("native_attempt_lifecycle_resource_limit"),
            "expected native_attempt_lifecycle_resource_limit, got: {over_err}"
        );
        Ok(())
    }

    #[test]
    fn round30_p1_3_and_p2_1_many_distinct_checkpoints_scope_cache_and_shared_closure_memo()
    -> Result<(), Box<dyn std::error::Error>> {
        // Part A (Round 29 P1-3): 400 distinct checkpoints with 400 packet-derived CAS-ref
        // `role: "result"` assignments in ONE `(obj_id, cdig)` scope (omitted `context.target_id`
        // and omitted `context.checkpoint_sha256`, `dossier_id: "stmt-1"`). Without per-scope
        // caching, 400 * 400 = 160,000 candidate visits would exceed MAX_WITNESS_WORK_UNITS
        // (100,000); with `ResolvedPacketDerivedScope`, scope resolution runs ONCE and all 400
        // checkpoints succeed in O(N log N) work while a 401st adversely reviewed checkpoint is
        // still refused and a corrupted blind packet still fails closed.
        const DISTINCT_N: usize = 400;
        let td = tempfile::tempdir()?;
        let ws = td.path().join("ws-r30-p13-p21");
        let mut ws_rev = crate::problem::init_problem_workspace(
            &ws,
            json!({
                "slug": "r30-p13-p21",
                "area": "math.NT",
                "field": "Number Theory",
                "authors": ["author-1"],
                "statement": "Many distinct checkpoints scope cache and shared closure memo theorem.",
                "review_protocol": "exactory-problem-review-v7"
            }),
            0,
            "init-r30",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        ws_rev = crate::review::register_review_route(
            &ws,
            json!({
                "id": "route-openai",
                "adapter": "openai_responses_v1",
                "model": "gpt-6.3-astra",
                "endpoint": "https://api.openai.com/v1/responses",
                "configuration": {}
            }),
            ws_rev,
            "reg-r30",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        ws_rev = crate::review::set_review_budget(
            &ws,
            Some(2048),
            "r30 budget",
            ws_rev,
            "bud-r30",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        ws_rev = crate::review::record_route_probe(
            &ws,
            json!({
                "id": "probe-r30",
                "route_id": "route-openai",
                "status": "completed",
                "allowed_control": "allow-r30",
                "evidence_control": "evid-r30",
                "observed_text": "allow-r30 evid-r30",
                "excluded_sources_checked": crate::review::EXCLUDED_SOURCES,
                "excluded_controls": [],
                "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                "context_evidence": {
                    "input_verified": true,
                    "context_provenance": "harness_constructed_http_wire",
                    "excluded_sources": crate::review::EXCLUDED_SOURCES,
                    "tool_calls_count": 0,
                    "compaction_detected": false,
                    "canary_clean": true,
                    "email_leak_clean": true,
                    "isolation_assurance_tier": "harness_constructed_http_wire"
                }
            }),
            ws_rev,
            "probe-r30",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;

        let store = crate::store::ResearchStore::open(&ws, false)?;
        let arts = store.build_artifact_store();
        let obj_id = "objective-000001";
        let cdig = crate::fs_atomic::compute_sha256_hex(b"r30-p13-contract");
        let init_snap = store.load_snapshot()?;
        let route_digest = crate::review::ReviewSnapshotIndex::build_from_snapshot(&init_snap)
            .route_states_by_id
            .get("route-openai")
            .and_then(|st| st.get("route_digest"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or("route_digest")?;

        let mut ckpts: Vec<(String, String)> = Vec::with_capacity(DISTINCT_N + 1);
        let mut first_pkt_path = std::path::PathBuf::new();
        let mut adv_ck_id = String::new();
        let mut adv_ck_sha = String::new();
        let mut adv_asg_id_for_p21 = String::new();
        let mut post_adv_app_inv_id = String::new();

        // Batch-seed 400 benign completed packet-derived `role: "result"` assignments in ONE
        // `(obj_id, cdig)` scope, plus checkpoint #401 with an earlier adverse review and a later
        // approval (exercising BOTH Part A adverse detection AND Part B shared closure memo!).
        let _ = store.mutate_serialized("test.seed_r30_many", json!({}), "seed-r30-many", |tx, rev| {
            for i in 1..=(DISTINCT_N + 1) {
                let cid = format!("checkpoint-{i:06}");
                let np = json!({
                    "id": cid,
                    "kind": "proof",
                    "claim": {
                        "statement": format!("Distinct checkpoint lemma {i}."),
                        "quantifiers": [],
                        "assumption_ids": [],
                        "proof_policy": "reviewed",
                        "scope": {"kind": "named", "name": format!("s{i}")}
                    },
                    "evidence_digests": []
                });
                let np_sha = compute_canonical_digest(&np)?;
                let blind_pkt = arts.put_bytes(
                    crate::store::encode_canonical_json(&json!({
                        "protocol": "exactory-independent-review-v1",
                        "dossier_id": "stmt-1",
                        "role": "result",
                        "reviewer_id": format!("rev-{i:04}"),
                        "context": {
                            "objective_id": obj_id,
                            "contract_digest": cdig
                        },
                        "review_subject": {
                            "objective_id": obj_id,
                            "contract_digest": cdig,
                            "target_id": cid,
                            "packet_sha256": np_sha,
                            "checkpoint_sha256": np_sha,
                            "native_packet": np,
                            "subject_envelope": {
                                "schema_version": 2,
                                "objective_id": obj_id,
                                "contract_digest": cdig,
                                "target_id": cid,
                                "packet_sha256": np_sha,
                                "checkpoint_sha256": np_sha
                            }
                        }
                    }))?
                    .as_bytes(),
                    "application/json",
                )?;
                if i == 1 {
                    first_pkt_path = ws.join(&blind_pkt.path);
                }
                let is_adv = i == DISTINCT_N + 1;
                let out_ref = arts.put_bytes(
                    crate::store::encode_canonical_json(&json!({
                        "objective_id": obj_id,
                        "contract_digest": cdig,
                        "target_id": cid,
                        "packet_sha256": np_sha,
                        "checkpoint_sha256": np_sha,
                        "reviewer_id": format!("rev-{i:04}"),
                        "decision": if is_adv { "reject" } else { "approve" },
                        "classification": "analytical",
                        "blocking_objections": if is_adv { json!(["gap on 401"]) } else { json!([]) },
                        "findings": {"openness": {"outcome": "supported_open"}}
                    }))?
                    .as_bytes(),
                    "application/json",
                )?;
                let aid = format!("asg-dist-{i:04}");
                let rid = format!("run-dist-{i:04}");
                tx.put_record(
                    "review_assignment",
                    &aid,
                    json!({
                        "id": aid,
                        "slot_id": aid,
                        "dossier_id": "stmt-1",
                        "role": "result",
                        "route_id": "route-openai",
                        "route_digest": route_digest,
                        "reviewer_id": format!("rev-{i:04}"),
                        "author_id": "author-1",
                        "origin": "instrumented",
                        "packet": blind_pkt,
                        "context": {
                            "objective_id": obj_id,
                            "contract_digest": cdig
                        },
                        "recorded_revision": rev
                    }),
                )?;
                tx.put_record(
                    "review_attempt",
                    &rid,
                    json!({
                        "id": rid,
                        "assignment_id": aid,
                        "route_id": "route-openai",
                        "origin": "instrumented",
                        "status": "completed",
                        "output": out_ref,
                        "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                        "context_evidence": {
                            "input_verified": true,
                            "context_provenance": "harness_constructed_http_wire",
                            "excluded_sources": crate::review::EXCLUDED_SOURCES,
                            "tool_calls_count": 0,
                            "compaction_detected": false,
                            "canary_clean": true,
                            "email_leak_clean": true,
                            "isolation_assurance_tier": "harness_constructed_http_wire"
                        },
                        "recorded_revision": rev
                    }),
                )?;
                ckpts.push((cid.clone(), np_sha.clone()));
                if is_adv {
                    adv_ck_id = cid;
                    adv_ck_sha = np_sha;
                    adv_asg_id_for_p21 = aid;
                }
            }
            Ok(json!({}))
        })?;
        // Record an earlier-revision approval attempt `run-pre-adv-401` (at rev < adv? Wait: the
        // adverse review above was committed at `rev_adv`; now record a LATER approval at
        // `rev_adv + 1` for Part B, and use a pre-adverse attempt at `rev = 1` for Part A refusal!).
        let _ = store.mutate_serialized("test.seed_r30_post_app", json!({}), "seed-r30-app", |tx, rev| {
            let aid = "asg-post-adv-401";
            let rid = "run-post-adv-401";
            let out_ref = arts.put_bytes(
                crate::store::encode_canonical_json(&json!({
                    "objective_id": obj_id,
                    "contract_digest": cdig,
                    "target_id": adv_ck_id,
                    "packet_sha256": adv_ck_sha,
                    "checkpoint_sha256": adv_ck_sha,
                    "reviewer_id": "rev-post-401",
                    "decision": "approve",
                    "classification": "analytical",
                    "blocking_objections": [],
                    "findings": {"openness": {"outcome": "supported_open"}}
                }))?
                .as_bytes(),
                "application/json",
            )?;
            tx.put_record(
                "review_assignment",
                aid,
                json!({
                    "id": aid,
                    "slot_id": aid,
                    "dossier_id": adv_ck_id,
                    "role": "native_math",
                    "route_id": "route-openai",
                    "route_digest": route_digest,
                    "reviewer_id": "rev-post-401",
                    "author_id": "author-1",
                    "origin": "instrumented",
                    "context": {
                        "objective_id": obj_id,
                        "contract_digest": cdig,
                        "target_id": adv_ck_id,
                        "checkpoint_sha256": adv_ck_sha
                    },
                    "recorded_revision": rev
                }),
            )?;
            tx.put_record(
                "review_attempt",
                rid,
                json!({
                    "id": rid,
                    "assignment_id": aid,
                    "route_id": "route-openai",
                    "origin": "instrumented",
                    "status": "completed",
                    "output": out_ref,
                    "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                    "context_evidence": {
                        "input_verified": true,
                        "context_provenance": "harness_constructed_http_wire",
                        "excluded_sources": crate::review::EXCLUDED_SOURCES,
                        "tool_calls_count": 0,
                        "compaction_detected": false,
                        "canary_clean": true,
                        "email_leak_clean": true,
                        "isolation_assurance_tier": "harness_constructed_http_wire"
                    },
                    "recorded_revision": rev
                }),
            )?;
            post_adv_app_inv_id = rid.to_string();
            Ok(json!({}))
        })?;
        let _ = ws_rev;

        let snap = store.load_snapshot()?;
        let ridx = crate::review::ReviewSnapshotIndex::build_from_snapshot(&snap);
        let mut memo = PinnedChronologyMemo::new();
        for (cid, csha) in &ckpts[..DISTINCT_N] {
            verify_checkpoint_approval_postdates_store_adverse_reviews_cached(
                &CheckpointChronologyCheckRequest {
                    snap: &snap,
                    artifacts: &arts,
                    review_index: &ridx,
                    obj_id,
                    contract_digest: &cdig,
                    ckpt_id: cid,
                    ckpt_sha: csha,
                    approving_inv_id: &post_adv_app_inv_id,
                    context_label: cid,
                    err_prefix: "test_r30_p13",
                },
                &mut memo,
            )?;
        }
        assert_eq!(
            memo.scope_resolutions, 1,
            "packet-derived scope must be resolved ONCE across all {DISTINCT_N} distinct checkpoints, got {}",
            memo.scope_resolutions
        );
        assert!(
            memo.candidate_scans <= 3 * (DISTINCT_N + 1),
            "distinct-checkpoint candidate scans must stay linear O(N), got {}",
            memo.candidate_scans
        );
        // Checkpoint #401 has an adverse review (`rev == run-dist-0401`) and `run-dist-0401` does
        // NOT postdate itself -> MUST refuse!
        let pre_adv_err = verify_checkpoint_approval_postdates_store_adverse_reviews_cached(
            &CheckpointChronologyCheckRequest {
                snap: &snap,
                artifacts: &arts,
                review_index: &ridx,
                obj_id,
                contract_digest: &cdig,
                ckpt_id: &adv_ck_id,
                ckpt_sha: &adv_ck_sha,
                approving_inv_id: "run-dist-0401",
                context_label: "pre-adv-401",
                err_prefix: "test_r30_p13",
            },
            &mut memo,
        )
        .err()
        .ok_or("adverse checkpoint #401 must refuse equal/earlier revision")?;
        assert!(
            pre_adv_err.to_string().contains(&adv_asg_id_for_p21),
            "expected refusal naming {adv_asg_id_for_p21}, got: {pre_adv_err}"
        );

        // Part B (Round 29 P2-1): Share ONE `ReviewSnapshotIndex` and ONE `PinnedChronologyMemo`
        // across BOTH closure verification phases (`verify_checkpoint_approval_postdates...` in
        // `verify_accepted_attestations` followed by `validate_closure_acceptances_against_destination_lifecycles`)
        // on checkpoint #401 with post-adverse approval `run-post-adv-401`:
        //   - `adv_auth_calls == 1` (NOT 2!)
        //   - `event_index_builds == 1` (NOT 2!)
        //   - `scope_resolutions == 1` (NOT 2!)
        let mut closure_memo = PinnedChronologyMemo::new();
        verify_checkpoint_approval_postdates_store_adverse_reviews_cached(
            &CheckpointChronologyCheckRequest {
                snap: &snap,
                artifacts: &arts,
                review_index: &ridx,
                obj_id,
                contract_digest: &cdig,
                ckpt_id: &adv_ck_id,
                ckpt_sha: &adv_ck_sha,
                approving_inv_id: &post_adv_app_inv_id,
                context_label: "closure-phase-1",
                err_prefix: "native_closure_superseded_acceptance",
            },
            &mut closure_memo,
        )?;
        let scoped_ids: BTreeSet<String> = ["acceptance-401".to_string()].into_iter().collect();
        let acc_ckpt: BTreeMap<String, String> =
            [("acceptance-401".to_string(), adv_ck_id.clone())]
                .into_iter()
                .collect();
        let acc_sha: BTreeMap<String, String> =
            [("acceptance-401".to_string(), adv_ck_sha.clone())]
                .into_iter()
                .collect();
        let acc_inv: BTreeMap<String, String> =
            [("acceptance-401".to_string(), post_adv_app_inv_id.clone())]
                .into_iter()
                .collect();
        let empty_routes = BTreeSet::new();
        let empty_route_map = BTreeMap::new();
        validate_closure_acceptances_against_destination_lifecycles(
            &ClosureLifecycleCheckRequest {
                dest_snap: &snap,
                artifacts: &arts,
                shared_review_index: Some(&ridx),
                att_root: "/tmp/r30-p21",
                obj_id,
                contract_digest: &cdig,
                scoped_acceptance_ids: &scoped_ids,
                acc_ckpt_by_id: &acc_ckpt,
                acc_ckpt_sha_by_id: &acc_sha,
                verified_acc_inv_by_id: &acc_inv,
                scoped_route_ids: &empty_routes,
                acc_route_by_id: &empty_route_map,
                route_approval_inv_by_id: &empty_route_map,
            },
            Some(&mut closure_memo),
        )?;
        assert_eq!(
            closure_memo.adv_auth_calls, 1,
            "shared closure memo must authenticate checkpoint adverse review ONCE across both phases, got {}",
            closure_memo.adv_auth_calls
        );
        assert_eq!(
            closure_memo.event_index_builds, 1,
            "shared closure memo must build lifecycle event index ONCE across both phases, got {}",
            closure_memo.event_index_builds
        );
        assert_eq!(
            closure_memo.scope_resolutions, 1,
            "shared closure memo must resolve packet-derived scope ONCE across both phases, got {}",
            closure_memo.scope_resolutions
        );

        // Corrupting one blind packet in the scope MUST still fail closed!
        std::fs::remove_file(&first_pkt_path)?;
        let mut corrupt_memo = PinnedChronologyMemo::new();
        let corrupt_err = verify_checkpoint_approval_postdates_store_adverse_reviews_cached(
            &CheckpointChronologyCheckRequest {
                snap: &snap,
                artifacts: &arts,
                review_index: &ridx,
                obj_id,
                contract_digest: &cdig,
                ckpt_id: &ckpts[0].0,
                ckpt_sha: &ckpts[0].1,
                approving_inv_id: &post_adv_app_inv_id,
                context_label: "corrupt-pkt",
                err_prefix: "test_r30_corrupt",
            },
            &mut corrupt_memo,
        )
        .err()
        .ok_or("corrupt blind packet in packet-derived scope must fail closed")?;
        assert!(
            corrupt_err
                .to_string()
                .contains("blind packet integrity check failed"),
            "expected blind packet integrity failure, got: {corrupt_err}"
        );
        Ok(())
    }

    #[test]
    fn round31_p1_2_p1_3_p2_1_packet_ref_integrity_ordinary_isolation_and_shared_hist_digest()
    -> Result<(), Box<dyn std::error::Error>> {
        let td = tempfile::tempdir()?;
        let ws = td.path().join("ws-r31-controls");
        let mut ws_rev = crate::problem::init_problem_workspace(
            &ws,
            json!({
                "slug": "r31-controls",
                "area": "math.NT",
                "field": "Number Theory",
                "authors": ["author-1"],
                "statement": "Packet provenance, ordinary result isolation, and shared historical digest theorem.",
                "review_protocol": "exactory-problem-review-v7"
            }),
            0,
            "init-r31",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        ws_rev = crate::problem::record_problem_statement(
            &ws,
            json!({
                "id": "stmt-1",
                "title": "Round 31 theorem",
                "area": "math.NT",
                "statement": "Packet provenance, ordinary result isolation, and shared historical digest theorem.",
                "resolution_criteria": "Prove the stated mathematical property rigorously or construct an explicit counterexample.",
                "neighbours": [],
                "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
            }),
            ws_rev,
            "stmt-r31",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        ws_rev = crate::review::register_review_route(
            &ws,
            json!({
                "id": "route-openai",
                "adapter": "openai_responses_v1",
                "model": "gpt-6.3-astra",
                "endpoint": "https://api.openai.com/v1/responses",
                "configuration": {}
            }),
            ws_rev,
            "reg-r31",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        ws_rev = crate::review::set_review_budget(
            &ws,
            Some(2048),
            "r31 budget",
            ws_rev,
            "bud-r31",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        ws_rev = crate::review::record_route_probe(
            &ws,
            json!({
                "id": "probe-r31",
                "route_id": "route-openai",
                "status": "completed",
                "allowed_control": "allow-r31",
                "evidence_control": "evid-r31",
                "observed_text": "allow-r31 evid-r31",
                "excluded_sources_checked": crate::review::EXCLUDED_SOURCES,
                "excluded_controls": [],
                "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                "context_evidence": {
                    "input_verified": true,
                    "context_provenance": "harness_constructed_http_wire",
                    "excluded_sources": crate::review::EXCLUDED_SOURCES,
                    "tool_calls_count": 0,
                    "compaction_detected": false,
                    "canary_clean": true,
                    "email_leak_clean": true,
                    "isolation_assurance_tier": "harness_constructed_http_wire"
                }
            }),
            ws_rev,
            "probe-r31",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;

        let store = crate::store::ResearchStore::open(&ws, false)?;
        let arts = store.build_artifact_store();
        let init_snap = store.load_snapshot()?;
        let route_digest = crate::review::ReviewSnapshotIndex::build_from_snapshot(&init_snap)
            .route_states_by_id
            .get("route-openai")
            .and_then(|st| st.get("route_digest"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or("route_digest")?;

        // ---- Part A (Round 30 P1-3): Disjoint ordinary problem-level `role: "result"` reviews ----
        // 1. Newly created ordinary problem `role: "result"` assignment via real `create_review_assignment`
        //    persists `subject_kind: "ordinary"`.
        let ord_out = arts.put_bytes(
            crate::store::encode_canonical_json(&json!({
                "decision": "approve",
                "blocking_objections": []
            }))?
            .as_bytes(),
            "application/json",
        )?;
        let ord_asg_res = crate::review::create_review_assignment(
            &ws,
            json!({
                "id": "asg-ord-new",
                "dossier_id": "stmt-1",
                "role": "result",
                "route_id": "route-openai",
                "reviewer_id": "rev-ord-new",
                "author_id": "author-1",
                "context": { "problem_evidence": {} }
            }),
            ws_rev,
            "ca-ord-new",
        )?;
        assert_eq!(
            ord_asg_res["result"]["subject_kind"],
            json!("ordinary"),
            "ordinary problem result assignment must persist subject_kind='ordinary'"
        );
        let ord_new_pkt_path = ws.join(
            ord_asg_res["result"]["packet"]["path"]
                .as_str()
                .ok_or("ord_new_pkt_path")?,
        );
        ws_rev = ord_asg_res["revision"].as_u64().ok_or("rev")?;
        ws_rev = crate::review::record_review_run(
            &ws,
            json!({
                "id": "run-ord-new",
                "assignment_id": "asg-ord-new",
                "route_id": "route-openai",
                "status": "completed",
                "output": ord_out,
                "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                "context_evidence": {
                    "input_verified": true,
                    "context_provenance": "harness_constructed_http_wire",
                    "excluded_sources": crate::review::EXCLUDED_SOURCES,
                    "tool_calls_count": 0,
                    "compaction_detected": false,
                    "canary_clean": true,
                    "email_leak_clean": true,
                    "isolation_assurance_tier": "harness_constructed_http_wire"
                }
            }),
            ws_rev,
            "rr-ord-new",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        // 1b (Round 31 P1-3 & Round 32 P1-3): Real `create_review_assignment` calls with
        // reading-bound AND claim-bound auxiliary contexts, BOTH bare AND carrying enclosing
        // `objective_id` + `contract_digest` metadata, MUST persist `subject_kind: "ordinary"`,
        // classify as `AuthoritativeOrdinary`, and stay isolated from native checkpoint chronology
        // even if their blind packets are deleted!
        let obj_id = "objective-000001";
        let cdig = crate::fs_atomic::compute_sha256_hex(b"r31-contract");
        let mut aux_pkt_paths = Vec::new();
        for (aux_id, aux_run_id, aux_ctx) in [
            (
                "asg-aux-reading",
                "run-aux-reading",
                json!({
                    "reading_id": "reading-0001",
                    "version_id": "v1",
                    "locator": "Theorem 2.1"
                }),
            ),
            (
                "asg-aux-claim",
                "run-aux-claim",
                json!({
                    "claim_id": "aux-claim-0001",
                    "claim_digest": crate::fs_atomic::compute_sha256_hex(b"aux-claim-0001"),
                    "claim_statement": "External reading establishes bounded variance.",
                    "support_ref": {
                        "kind": "reading",
                        "reading_id": "reading-0001",
                        "version_id": "v1",
                        "locator": "Theorem 2.1"
                    }
                }),
            ),
            (
                "asg-aux-reading-scoped",
                "run-aux-reading-scoped",
                json!({
                    "objective_id": obj_id,
                    "contract_digest": cdig,
                    "reading_id": "reading-0002",
                    "version_id": "v2",
                    "locator": "Lemma 3.4"
                }),
            ),
            (
                "asg-aux-claim-scoped",
                "run-aux-claim-scoped",
                json!({
                    "objective_id": obj_id,
                    "contract_digest": cdig,
                    "claim_id": "aux-claim-0002",
                    "claim_digest": crate::fs_atomic::compute_sha256_hex(b"aux-claim-0002"),
                    "claim_statement": "Scoped reading establishes uniform convergence.",
                    "support_ref": {
                        "kind": "reading",
                        "reading_id": "reading-0002",
                        "version_id": "v2",
                        "locator": "Lemma 3.4"
                    }
                }),
            ),
        ] {
            let aux_res = crate::review::create_review_assignment(
                &ws,
                json!({
                    "id": aux_id,
                    "dossier_id": "stmt-1",
                    "role": "result",
                    "route_id": "route-openai",
                    "reviewer_id": format!("rev-{aux_id}"),
                    "author_id": "author-1",
                    "context": aux_ctx
                }),
                ws_rev,
                &format!("ca-{aux_id}"),
            )?;
            assert_eq!(
                aux_res["result"]["subject_kind"],
                json!("ordinary"),
                "auxiliary reading/claim assignment '{aux_id}' must persist subject_kind='ordinary'"
            );
            assert_eq!(
                crate::review::classify_assignment_native_math_provenance(&aux_res["result"]),
                crate::review::AssignmentNativeMathProvenance::AuthoritativeOrdinary,
                "writer and provenance classifier must agree that '{aux_id}' is AuthoritativeOrdinary"
            );
            let pkt_p = ws.join(
                aux_res["result"]["packet"]["path"]
                    .as_str()
                    .ok_or("aux pkt path")?,
            );
            // Confirm `build_verified_review_subject` really wrote a non-empty `review_subject`!
            let pkt_val: Value = serde_json::from_slice(&std::fs::read(&pkt_p)?)?;
            assert!(
                pkt_val.get("review_subject").is_some_and(Value::is_object),
                "auxiliary assignment '{aux_id}' blind packet must actually carry review_subject"
            );
            aux_pkt_paths.push(pkt_p);
            ws_rev = aux_res["revision"].as_u64().ok_or("rev")?;
            ws_rev = crate::review::record_review_run(
                &ws,
                json!({
                    "id": aux_run_id,
                    "assignment_id": aux_id,
                    "route_id": "route-openai",
                    "status": "completed",
                    "output": ord_out,
                    "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                    "context_evidence": {
                        "input_verified": true,
                        "context_provenance": "harness_constructed_http_wire",
                        "excluded_sources": crate::review::EXCLUDED_SOURCES,
                        "tool_calls_count": 0,
                        "compaction_detected": false,
                        "canary_clean": true,
                        "email_leak_clean": true,
                        "isolation_assurance_tier": "harness_constructed_http_wire"
                    }
                }),
                ws_rev,
                &format!("rr-{aux_id}"),
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
        }
        let _ = ws_rev;
        // 2. Legacy ordinary `role: "result"` assignment (no `subject_kind`, empty `context`,
        //    pointing to a missing CAS packet artifact).
        let legacy_ord_pkt = arts.put_bytes(
            crate::store::encode_canonical_json(&json!({
                "protocol": "exactory-problem-review-v7",
                "role": "result",
                "dossier_id": "stmt-1"
            }))?
            .as_bytes(),
            "application/json",
        )?;
        let legacy_ord_pkt_path = ws.join(&legacy_ord_pkt.path);
        let _ = store.mutate_serialized(
            "test.seed_legacy_ord",
            json!({}),
            "seed-leg-ord",
            |tx, rev| {
                tx.put_record(
                    "review_assignment",
                    "asg-ord-legacy",
                    json!({
                        "id": "asg-ord-legacy",
                        "slot_id": "asg-ord-legacy",
                        "dossier_id": "stmt-1",
                        "role": "result",
                        "route_id": "route-openai",
                        "route_digest": route_digest,
                        "reviewer_id": "rev-ord-legacy",
                        "author_id": "author-1",
                        "origin": "instrumented",
                        "packet": legacy_ord_pkt,
                        "context": {},
                        "recorded_revision": rev
                    }),
                )?;
                tx.put_record(
                    "review_attempt",
                    "run-ord-legacy",
                    json!({
                        "id": "run-ord-legacy",
                        "assignment_id": "asg-ord-legacy",
                        "route_id": "route-openai",
                        "origin": "instrumented",
                        "status": "completed",
                        "output": ord_out,
                        "context_evidence": {
                            "input_verified": true,
                            "context_provenance": "harness_constructed_http_wire",
                            "excluded_sources": crate::review::EXCLUDED_SOURCES,
                            "tool_calls_count": 0,
                            "compaction_detected": false,
                            "canary_clean": true,
                            "email_leak_clean": true,
                            "isolation_assurance_tier": "harness_constructed_http_wire"
                        },
                        "recorded_revision": rev
                    }),
                )?;
                Ok(json!({}))
            },
        )?;
        // Delete ALL SIX disjoint ordinary & auxiliary (bare + objective/contract-scoped) blind packets!
        std::fs::remove_file(&ord_new_pkt_path)?;
        std::fs::remove_file(&legacy_ord_pkt_path)?;
        for aux_p in &aux_pkt_paths {
            std::fs::remove_file(aux_p)?;
        }

        let np_doc = json!({
            "id": "checkpoint-000001",
            "kind": "proof",
            "claim": {"statement": "T", "quantifiers": [], "assumption_ids": [], "proof_policy": "reviewed", "scope": {"kind": "named", "name": "s"}}
        });
        let ck_sha = compute_canonical_digest(&np_doc)?;
        let snap_ord = store.load_snapshot()?;
        let ridx_ord = crate::review::ReviewSnapshotIndex::build_from_snapshot(&snap_ord);
        let mut memo_ord = PinnedChronologyMemo::new();
        verify_checkpoint_approval_postdates_store_adverse_reviews_cached(
            &CheckpointChronologyCheckRequest {
                snap: &snap_ord,
                artifacts: &arts,
                review_index: &ridx_ord,
                obj_id,
                contract_digest: &cdig,
                ckpt_id: "checkpoint-000001",
                ckpt_sha: &ck_sha,
                approving_inv_id: "run-ord-new",
                context_label: "disjoint-ordinary-check",
                err_prefix: "test_r31_p13",
            },
            &mut memo_ord,
        )?;

        // ---- Part B (Round 30/31/32 P1-2): Missing/malformed references, valid-CAS structurally
        //      invalid blind packets, AND missing/malformed mandatory modern `subject_envelope`
        //      with an intact matching `native_packet` across BOTH scope and explicit paths! ----
        let cas_np = arts.put_bytes(
            crate::store::encode_canonical_json(&np_doc)?.as_bytes(),
            "application/json",
        )?;
        let adv_reject_out = arts.put_bytes(
            crate::store::encode_canonical_json(&json!({
                "objective_id": obj_id,
                "contract_digest": cdig,
                "target_id": "checkpoint-000001",
                "packet_sha256": ck_sha,
                "checkpoint_sha256": ck_sha,
                "reviewer_id": "rev-modern-bad",
                "decision": "reject",
                "blocking_objections": ["malformed envelope adverse test"],
                "findings": {"openness": {"outcome": "supported_open"}}
            }))?
            .as_bytes(),
            "application/json",
        )?;
        let empty_obj_pkt = arts.put_bytes(b"{}", "application/json")?;
        let non_obj_json_pkt = arts.put_bytes(b"[1,2,3]", "application/json")?;
        let raw_ckpt_pkt = arts.put_bytes(
            crate::store::encode_canonical_json(&np_doc)?.as_bytes(),
            "application/json",
        )?;
        let stripped_native_subject_pkt = arts.put_bytes(
            crate::store::encode_canonical_json(&json!({
                "protocol": "exactory-independent-review-v1",
                "dossier_id": "stmt-1",
                "role": "result",
                "reviewer_id": "rev-modern-bad",
                "context": {
                    "objective_id": obj_id,
                    "contract_digest": cdig,
                    "target_id": "checkpoint-000001",
                    "checkpoint_sha256": ck_sha
                },
                "review_subject": {
                    "objective_id": obj_id,
                    "contract_digest": cdig,
                    "target_id": "checkpoint-000001",
                    "checkpoint_sha256": ck_sha
                }
            }))?
            .as_bytes(),
            "application/json",
        )?;
        let missing_envelope_pkt = arts.put_bytes(
            crate::store::encode_canonical_json(&json!({
                "protocol": "exactory-independent-review-v1",
                "dossier_id": "stmt-1",
                "role": "result",
                "reviewer_id": "rev-modern-bad",
                "review_subject": {
                    "objective_id": obj_id,
                    "contract_digest": cdig,
                    "target_id": "checkpoint-000001",
                    "packet_sha256": ck_sha,
                    "checkpoint_sha256": ck_sha,
                    "native_packet": np_doc
                }
            }))?
            .as_bytes(),
            "application/json",
        )?;
        let non_object_envelope_pkt = arts.put_bytes(
            crate::store::encode_canonical_json(&json!({
                "protocol": "exactory-independent-review-v1",
                "dossier_id": "stmt-1",
                "role": "result",
                "reviewer_id": "rev-modern-bad",
                "review_subject": {
                    "objective_id": obj_id,
                    "contract_digest": cdig,
                    "target_id": "checkpoint-000001",
                    "packet_sha256": ck_sha,
                    "checkpoint_sha256": ck_sha,
                    "native_packet": np_doc,
                    "subject_envelope": "corrupt-envelope"
                }
            }))?
            .as_bytes(),
            "application/json",
        )?;
        let bad_version_envelope_pkt = arts.put_bytes(
            crate::store::encode_canonical_json(&json!({
                "protocol": "exactory-independent-review-v1",
                "dossier_id": "stmt-1",
                "role": "result",
                "reviewer_id": "rev-modern-bad",
                "review_subject": {
                    "objective_id": obj_id,
                    "contract_digest": cdig,
                    "target_id": "checkpoint-000001",
                    "packet_sha256": ck_sha,
                    "checkpoint_sha256": ck_sha,
                    "native_packet": np_doc,
                    "subject_envelope": {
                        "schema_version": 1,
                        "objective_id": obj_id,
                        "contract_digest": cdig,
                        "target_id": "checkpoint-000001",
                        "packet_sha256": ck_sha,
                        "checkpoint_sha256": ck_sha
                    }
                }
            }))?
            .as_bytes(),
            "application/json",
        )?;
        let missing_env_obj_pkt = arts.put_bytes(
            crate::store::encode_canonical_json(&json!({
                "protocol": "exactory-independent-review-v1",
                "dossier_id": "stmt-1",
                "role": "result",
                "reviewer_id": "rev-modern-bad",
                "review_subject": {
                    "objective_id": obj_id,
                    "contract_digest": cdig,
                    "target_id": "checkpoint-000001",
                    "packet_sha256": ck_sha,
                    "checkpoint_sha256": ck_sha,
                    "native_packet": np_doc,
                    "subject_envelope": {
                        "schema_version": 2,
                        "contract_digest": cdig,
                        "target_id": "checkpoint-000001",
                        "packet_sha256": ck_sha,
                        "checkpoint_sha256": ck_sha
                    }
                }
            }))?
            .as_bytes(),
            "application/json",
        )?;
        let mismatched_env_digest_pkt = arts.put_bytes(
            crate::store::encode_canonical_json(&json!({
                "protocol": "exactory-independent-review-v1",
                "dossier_id": "stmt-1",
                "role": "result",
                "reviewer_id": "rev-modern-bad",
                "review_subject": {
                    "objective_id": obj_id,
                    "contract_digest": cdig,
                    "target_id": "checkpoint-000001",
                    "packet_sha256": ck_sha,
                    "checkpoint_sha256": ck_sha,
                    "native_packet": np_doc,
                    "subject_envelope": {
                        "schema_version": 2,
                        "objective_id": obj_id,
                        "contract_digest": cdig,
                        "target_id": "checkpoint-000001",
                        "packet_sha256": ck_sha,
                        "checkpoint_sha256": "f".repeat(64)
                    }
                }
            }))?
            .as_bytes(),
            "application/json",
        )?;
        for (path_label, explicit_target) in [("scope_path", false), ("explicit_path", true)] {
            for (mut_label, pkt_mutation, expected_substr) in [
                ("missing_key", None, "blind packet reference"),
                ("null_val", Some(Value::Null), "blind packet reference"),
                (
                    "non_object_str",
                    Some(json!("corrupt-packet-ref")),
                    "blind packet reference",
                ),
                (
                    "cas_empty_object",
                    Some(json!(empty_obj_pkt)),
                    "attestation_subject_missing",
                ),
                (
                    "cas_non_object_json",
                    Some(json!(non_obj_json_pkt)),
                    "blind packet must be a JSON object",
                ),
                (
                    "cas_raw_checkpoint_doc",
                    Some(json!(raw_ckpt_pkt)),
                    "attestation_subject_missing",
                ),
                (
                    "cas_stripped_native_subject",
                    Some(json!(stripped_native_subject_pkt)),
                    "attestation_subject_missing",
                ),
                (
                    "cas_missing_subject_envelope",
                    Some(json!(missing_envelope_pkt)),
                    "attestation_envelope_missing",
                ),
                (
                    "cas_non_object_subject_envelope",
                    Some(json!(non_object_envelope_pkt)),
                    "attestation_envelope_invalid",
                ),
                (
                    "cas_wrong_envelope_schema_version",
                    Some(json!(bad_version_envelope_pkt)),
                    "attestation_envelope_invalid",
                ),
                (
                    "cas_missing_envelope_objective_id",
                    Some(json!(missing_env_obj_pkt)),
                    "attestation_objective_missing",
                ),
                (
                    "cas_mismatched_envelope_digest",
                    Some(json!(mismatched_env_digest_pkt)),
                    "attestation_envelope_invalid",
                ),
            ] {
                let mut mutated_snap = snap_ord.clone();
                let mut asg_val = json!({
                    "id": "asg-modern-bad-pkt",
                    "slot_id": "asg-modern-bad-pkt",
                    "dossier_id": "stmt-1",
                    "role": "result",
                    "subject_kind": "native_math",
                    "route_id": "route-openai",
                    "route_digest": route_digest,
                    "reviewer_id": "rev-modern-bad",
                    "author_id": "author-1",
                    "origin": "instrumented",
                    "context": if explicit_target {
                        json!({
                            "objective_id": obj_id,
                            "contract_digest": cdig,
                            "target_id": "checkpoint-000001",
                            "native_packet": cas_np
                        })
                    } else {
                        json!({
                            "objective_id": obj_id,
                            "contract_digest": cdig,
                            "native_packet": cas_np
                        })
                    },
                    "recorded_revision": 100
                });
                if let Some(pv) = pkt_mutation {
                    asg_val["packet"] = pv;
                }
                mutated_snap
                    .records
                    .entry("review_assignment".into())
                    .or_default()
                    .insert(
                        "asg-modern-bad-pkt".into(),
                        crate::store::StoredRecord {
                            digest: compute_canonical_digest(&asg_val)?,
                            value: asg_val,
                        },
                    );
                let run_val = json!({
                    "id": "run-modern-bad-pkt",
                    "assignment_id": "asg-modern-bad-pkt",
                    "route_id": "route-openai",
                    "origin": "instrumented",
                    "status": "completed",
                    "output": adv_reject_out,
                    "context_evidence": {
                        "input_verified": true,
                        "context_provenance": "harness_constructed_http_wire",
                        "excluded_sources": crate::review::EXCLUDED_SOURCES,
                        "tool_calls_count": 0,
                        "compaction_detected": false,
                        "canary_clean": true,
                        "email_leak_clean": true,
                        "isolation_assurance_tier": "harness_constructed_http_wire"
                    },
                    "recorded_revision": 100
                });
                mutated_snap
                    .records
                    .entry("review_attempt".into())
                    .or_default()
                    .insert(
                        "run-modern-bad-pkt".into(),
                        crate::store::StoredRecord {
                            digest: compute_canonical_digest(&run_val)?,
                            value: run_val,
                        },
                    );
                let ridx_m = crate::review::ReviewSnapshotIndex::build_from_snapshot(&mutated_snap);
                let mut memo_m = PinnedChronologyMemo::new();
                let err = verify_checkpoint_approval_postdates_store_adverse_reviews_cached(
                    &CheckpointChronologyCheckRequest {
                        snap: &mutated_snap,
                        artifacts: &arts,
                        review_index: &ridx_m,
                        obj_id,
                        contract_digest: &cdig,
                        ckpt_id: "checkpoint-000001",
                        ckpt_sha: &ck_sha,
                        approving_inv_id: "run-ord-new",
                        context_label: path_label,
                        err_prefix: "test_r31_p12",
                    },
                    &mut memo_m,
                )
                .err()
                .ok_or_else(|| {
                    format!("modern native assignment with {mut_label} packet on {path_label} must fail closed")
                })?;
                assert!(
                    err.to_string().contains(expected_substr),
                    "({path_label}/{mut_label}) expected '{expected_substr}', got: {err}"
                );
            }
        }

        // ---- Part C (Round 30/31/32 P2-1): Real destination-bucket equality comparisons across
        //      10x scale (`N = 100` vs `N = 1,000`) sharing ONE digest across 2 duplicate alias
        //      pointers per assignment — proves O(1) per-assignment duplicate-search work and
        //      would explode ~100x if growing-vector `Vec::contains` were ever reintroduced! ----
        const SMALL_HIST_N: usize = 100;
        const SHARED_HIST_N: usize = 1_000;
        let shared_hist_sha = crate::fs_atomic::compute_sha256_hex(b"r31-shared-hist-ckpt");
        let shared_hist_pkt = arts.put_bytes(
            crate::store::encode_canonical_json(&json!({
                "protocol": "exactory-independent-review-v1",
                "dossier_id": "stmt-1",
                "role": "result",
                "checkpoint_sha256": shared_hist_sha,
                "context": {
                    "contract_digest": cdig,
                    "checkpoint_sha256": shared_hist_sha
                }
            }))?
            .as_bytes(),
            "application/json",
        )?;
        let measure_shared_hist =
            |count: usize| -> Result<(PinnedChronologyMemo, usize), Box<dyn std::error::Error>> {
                let mut hsnap = snap_ord.clone();
                for i in 0..count {
                    let aid = format!("asg-hist-shared-{i:04}");
                    let rid = format!("run-hist-shared-{i:04}");
                    let asg_v = json!({
                        "id": aid,
                        "slot_id": aid,
                        "dossier_id": "stmt-1",
                        "role": "result",
                        "route_id": "route-openai",
                        "route_digest": route_digest,
                        "reviewer_id": format!("rev-hist-{i:04}"),
                        "author_id": "author-1",
                        "origin": "instrumented",
                        "packet": shared_hist_pkt,
                        "context": {
                            "contract_digest": cdig
                        },
                        "recorded_revision": 200
                    });
                    let run_v = json!({
                        "id": rid,
                        "assignment_id": aid,
                        "route_id": "route-openai",
                        "origin": "instrumented",
                        "status": "completed",
                        "output": ord_out,
                        "context_evidence": {
                            "input_verified": true,
                            "context_provenance": "harness_constructed_http_wire",
                            "excluded_sources": crate::review::EXCLUDED_SOURCES,
                            "tool_calls_count": 0,
                            "compaction_detected": false,
                            "canary_clean": true,
                            "email_leak_clean": true,
                            "isolation_assurance_tier": "harness_constructed_http_wire"
                        },
                        "recorded_revision": 200
                    });
                    hsnap
                        .records
                        .entry("review_assignment".into())
                        .or_default()
                        .insert(
                            aid,
                            crate::store::StoredRecord {
                                digest: compute_canonical_digest(&asg_v)?,
                                value: asg_v,
                            },
                        );
                    hsnap
                        .records
                        .entry("review_attempt".into())
                        .or_default()
                        .insert(
                            rid,
                            crate::store::StoredRecord {
                                digest: compute_canonical_digest(&run_v)?,
                                value: run_v,
                            },
                        );
                }
                let ridx_h = crate::review::ReviewSnapshotIndex::build_from_snapshot(&hsnap);
                let mut memo_h = PinnedChronologyMemo::new();
                verify_checkpoint_approval_postdates_store_adverse_reviews_cached(
                    &CheckpointChronologyCheckRequest {
                        snap: &hsnap,
                        artifacts: &arts,
                        review_index: &ridx_h,
                        obj_id,
                        contract_digest: &cdig,
                        ckpt_id: "checkpoint-000001",
                        ckpt_sha: &shared_hist_sha,
                        approving_inv_id: "run-ord-new",
                        context_label: "shared-hist-digest",
                        err_prefix: "test_r31_p21",
                    },
                    &mut memo_h,
                )?;
                assert_eq!(memo_h.scope_resolutions, 1);
                verify_checkpoint_approval_postdates_store_adverse_reviews_cached(
                    &CheckpointChronologyCheckRequest {
                        snap: &hsnap,
                        artifacts: &arts,
                        review_index: &ridx_h,
                        obj_id,
                        contract_digest: &cdig,
                        ckpt_id: "checkpoint-000002",
                        ckpt_sha: &ck_sha,
                        approving_inv_id: "run-ord-new",
                        context_label: "shared-hist-digest-second",
                        err_prefix: "test_r31_p21",
                    },
                    &mut memo_h,
                )?;
                assert_eq!(memo_h.scope_resolutions, 1);
                let indexed_len = memo_h
                    .resolved_packet_index
                    .as_ref()
                    .and_then(|idx| idx.by_digest.get(&shared_hist_sha))
                    .map(Vec::len)
                    .ok_or("indexed shared_hist_sha")?;
                Ok((memo_h, indexed_len))
            };
        let (memo_small, len_small) = measure_shared_hist(SMALL_HIST_N)?;
        let (memo_large, len_large) = measure_shared_hist(SHARED_HIST_N)?;
        assert_eq!(len_small, SMALL_HIST_N);
        assert_eq!(
            len_large, SHARED_HIST_N,
            "every assignment must be indexed exactly once without alias duplicates"
        );
        // Real `HashSet<TrackedAssignmentKey>` `PartialEq::eq` comparisons on the destination
        // bucket: each assignment has 2 identical digest pointers -> 1 real `Eq` hit per
        // assignment (`~1.0 * N`). Growing-vector `Vec::contains` would perform `~0.5 * N^2`
        // (`~500,000` at N=1,000, scaling 100x from N=100 to N=1,000).
        let eq_small = memo_small.scope_index_membership_checks;
        let eq_large = memo_large.scope_index_membership_checks;
        assert!(
            (SMALL_HIST_N..=3 * SMALL_HIST_N).contains(&eq_small),
            "small-N bucket equality comparisons must stay O(N) (expected {}..={}, got {})",
            SMALL_HIST_N,
            3 * SMALL_HIST_N,
            eq_small
        );
        assert!(
            (SHARED_HIST_N..=3 * SHARED_HIST_N).contains(&eq_large),
            "large-N bucket equality comparisons must stay O(N) (expected {}..={}, got {})",
            SHARED_HIST_N,
            3 * SHARED_HIST_N,
            eq_large
        );
        assert!(
            eq_large * SMALL_HIST_N <= eq_small * SHARED_HIST_N + SHARED_HIST_N * SMALL_HIST_N,
            "per-assignment destination-bucket comparisons grew super-linearly across 10x scale: small={eq_small}/{SMALL_HIST_N}, large={eq_large}/{SHARED_HIST_N}"
        );
        Ok(())
    }

    #[test]
    fn round34_p1_1_p1_2_p2_1_whitespace_drift_and_historical_packet_controls()
    -> Result<(), Box<dyn std::error::Error>> {
        let td = tempfile::tempdir()?;
        let ws = td.path().join("ws-r34-unit");
        let mut ws_rev = crate::problem::init_problem_workspace(
            &ws,
            json!({
                "slug": "r34-unit",
                "area": "math.NT",
                "field": "Number Theory",
                "authors": ["author-1"],
                "statement": "Round 34 whitespace, drift, and historical packet controls.",
                "review_protocol": "exactory-problem-review-v7"
            }),
            0,
            "init-r34",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        ws_rev = crate::problem::record_problem_statement(
            &ws,
            json!({
                "id": "stmt-1",
                "title": "Round 34 theorem",
                "area": "math.NT",
                "statement": "Round 34 whitespace, drift, and historical packet controls.",
                "resolution_criteria": "Prove the stated mathematical property rigorously or construct an explicit counterexample.",
                "neighbours": [],
                "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
            }),
            ws_rev,
            "stmt-r34",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        ws_rev = crate::review::register_review_route(
            &ws,
            json!({
                "id": "route-openai",
                "adapter": "openai_responses_v1",
                "model": "gpt-6.3-astra",
                "endpoint": "https://api.openai.com/v1/responses",
                "configuration": {}
            }),
            ws_rev,
            "route-r34",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        ws_rev = crate::review::set_review_budget(
            &ws,
            Some(2048),
            "r34 budget",
            ws_rev,
            "bud-r34",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let store = crate::store::ResearchStore::open(&ws, false)?;
        ws_rev = crate::review::record_route_probe(
            &ws,
            json!({
                "id": "probe-r34",
                "route_id": "route-openai",
                "status": "completed",
                "allowed_control": "allow-r34",
                "evidence_control": "evid-r34",
                "observed_text": "allow-r34 evid-r34",
                "excluded_sources_checked": crate::review::EXCLUDED_SOURCES,
                "excluded_controls": [],
                "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                "context_evidence": {
                    "input_verified": true,
                    "context_provenance": "harness_constructed_http_wire",
                    "excluded_sources": crate::review::EXCLUDED_SOURCES,
                    "tool_calls_count": 0,
                    "compaction_detected": false,
                    "canary_clean": true,
                    "email_leak_clean": true,
                    "isolation_assurance_tier": "harness_constructed_http_wire"
                }
            }),
            ws_rev,
            "probe-r34",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;

        let arts = store.build_artifact_store();
        let obj_id = "objective-000001";
        let cdig = crate::fs_atomic::compute_sha256_hex(b"r34-contract");
        let ck_pkt_1 = json!({
            "id": "checkpoint-000001",
            "kind": "proof",
            "claim": {"statement": "Main theorem.", "assumption_ids": [], "proof_policy": "reviewed"},
            "evidence_digests": []
        });
        let ck_sha_1 = compute_canonical_digest(&ck_pkt_1)?;
        let ck_pkt_2 = json!({
            "id": "checkpoint-000002",
            "kind": "proof",
            "claim": {"statement": "Unrelated lemma.", "assumption_ids": [], "proof_policy": "reviewed"},
            "evidence_digests": []
        });
        let ck_sha_2 = compute_canonical_digest(&ck_pkt_2)?;
        let rt_pkt = json!({
            "target_id": "route-000001",
            "objective_id": obj_id,
            "contract_digest": cdig,
            "conclusion": "obligation-000001",
            "premises": ["obligation-000002"]
        });
        let rt_sha = compute_canonical_digest(&rt_pkt)?;

        // ---- Part A (Round 33 P1-1): Whitespace rejection at creation, whitespace normalization on
        //      stored records, and `EvidenceIntegrity` for contradictory redundant bindings ----
        for (bad_key, bad_val) in [
            ("contract_digest", format!("  {cdig}  ")),
            ("target_id", " checkpoint-000001 ".to_string()),
            ("objective_id", format!(" {obj_id}")),
            ("checkpoint_sha256", format!("{ck_sha_1}\n")),
            ("packet_sha256", format!(" {ck_sha_1}")),
            ("blind_packet_sha256", format!("{ck_sha_1} ")),
        ] {
            let mut ctx = json!({
                "objective_id": obj_id,
                "contract_digest": cdig,
                "target_id": "checkpoint-000001",
                "checkpoint_sha256": ck_sha_1,
                "packet_sha256": ck_sha_1,
                "native_packet": ck_pkt_1
            });
            ctx[bad_key] = Value::String(bad_val);
            let err = crate::review::create_review_assignment(
                &ws,
                json!({
                    "id": format!("asg-ws-bad-{bad_key}"),
                    "dossier_id": "checkpoint-000001",
                    "role": "native_math",
                    "route_id": "route-openai",
                    "reviewer_id": "rev-ws-bad",
                    "author_id": "author-1",
                    "context": ctx
                }),
                ws_rev,
                &format!("ca-ws-bad-{bad_key}"),
            )
            .err()
            .ok_or_else(|| {
                format!("context.{bad_key} with surrounding whitespace must be refused")
            })?;
            assert!(
                err.to_string().contains("leading or trailing whitespace"),
                "expected whitespace refusal on context.{bad_key}, got: {err}"
            );
        }

        // Record an earlier approving checkpoint review (T1) and an earlier approving route review (T1r).
        let ctx_ev = json!({
            "input_verified": true,
            "context_provenance": "harness_constructed_http_wire",
            "excluded_sources": crate::review::EXCLUDED_SOURCES,
            "tool_calls_count": 0,
            "compaction_detected": false,
            "canary_clean": true,
            "email_leak_clean": true,
            "isolation_assurance_tier": "harness_constructed_http_wire"
        });
        let make_run = |ws_path: &Path,
                        rev_cur: &mut u64,
                        asg_id: &str,
                        run_id: &str,
                        reviewer_id: &str,
                        target_id: &str,
                        ctx: Value,
                        out_doc: Value|
         -> Result<(), Box<dyn std::error::Error>> {
            let out_ref = arts.put_bytes(
                crate::store::encode_canonical_json(&out_doc)?.as_bytes(),
                "application/json",
            )?;
            *rev_cur = crate::review::create_review_assignment(
                ws_path,
                json!({
                    "id": asg_id,
                    "dossier_id": target_id,
                    "role": "native_math",
                    "route_id": "route-openai",
                    "reviewer_id": reviewer_id,
                    "author_id": "author-1",
                    "context": ctx
                }),
                *rev_cur,
                &format!("ca-{asg_id}"),
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
            *rev_cur = crate::review::record_review_run(
                ws_path,
                json!({
                    "id": run_id,
                    "assignment_id": asg_id,
                    "route_id": "route-openai",
                    "status": "completed",
                    "output": out_ref,
                    "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                    "context_evidence": ctx_ev
                }),
                *rev_cur,
                &format!("rr-{asg_id}"),
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
            Ok(())
        };

        make_run(
            &ws,
            &mut ws_rev,
            "asg-ck-t1-app",
            "run-ck-t1-app",
            "rev-ck-1",
            "checkpoint-000001",
            json!({
                "objective_id": obj_id,
                "contract_digest": cdig,
                "target_id": "checkpoint-000001",
                "checkpoint_sha256": ck_sha_1,
                "packet_sha256": ck_sha_1,
                "native_packet": ck_pkt_1
            }),
            json!({
                "objective_id": obj_id,
                "contract_digest": cdig,
                "target_id": "checkpoint-000001",
                "checkpoint_sha256": ck_sha_1,
                "packet_sha256": ck_sha_1,
                "reviewer_id": "rev-ck-1",
                "decision": "approve",
                "blocking_objections": []
            }),
        )?;
        make_run(
            &ws,
            &mut ws_rev,
            "asg-rt-t1-app",
            "run-rt-t1-app",
            "rev-rt-1",
            "route-000001",
            json!({
                "objective_id": obj_id,
                "contract_digest": cdig,
                "target_id": "route-000001",
                "packet_sha256": rt_sha,
                "native_packet": rt_pkt
            }),
            json!({
                "objective_id": obj_id,
                "contract_digest": cdig,
                "target_id": "route-000001",
                "packet_sha256": rt_sha,
                "reviewer_id": "rev-rt-1",
                "decision": "approve",
                "blocking_objections": []
            }),
        )?;
        // Record an internally consistent UNRELATED checkpoint adverse review (checkpoint-000002)
        // as our Part B positive control!
        make_run(
            &ws,
            &mut ws_rev,
            "asg-ck2-unrel-rej",
            "run-ck2-unrel-rej",
            "rev-ck-2",
            "checkpoint-000002",
            json!({
                "objective_id": obj_id,
                "contract_digest": cdig,
                "target_id": "checkpoint-000002",
                "checkpoint_sha256": ck_sha_2,
                "packet_sha256": ck_sha_2,
                "native_packet": ck_pkt_2
            }),
            json!({
                "objective_id": obj_id,
                "contract_digest": cdig,
                "target_id": "checkpoint-000002",
                "checkpoint_sha256": ck_sha_2,
                "packet_sha256": ck_sha_2,
                "reviewer_id": "rev-ck-2",
                "decision": "reject",
                "blocking_objections": ["unrelated checkpoint-2 objection"]
            }),
        )?;

        let clean_snap = store.load_snapshot()?;
        let route_digest = crate::review::ReviewSnapshotIndex::build_from_snapshot(&clean_snap)
            .route_states_by_id
            .get("route-openai")
            .and_then(|st| st.get("route_digest"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or("route_digest")?;
        // Positive control (Part B): unrelated internally-consistent checkpoint-000002 rejection
        // MUST NOT block checkpoint-000001!
        {
            let ridx = crate::review::ReviewSnapshotIndex::build_from_snapshot(&clean_snap);
            let mut memo = PinnedChronologyMemo::new();
            verify_checkpoint_approval_postdates_store_adverse_reviews_cached(
                &CheckpointChronologyCheckRequest {
                    snap: &clean_snap,
                    artifacts: &arts,
                    review_index: &ridx,
                    obj_id,
                    contract_digest: &cdig,
                    ckpt_id: "checkpoint-000001",
                    ckpt_sha: &ck_sha_1,
                    approving_inv_id: "run-ck-t1-app",
                    context_label: "r34-unrel-pos",
                    err_prefix: "test_r34_p12",
                },
                &mut memo,
            )?;
        }

        // Now record later adverse reviews T2 on checkpoint-000001 and route-000001, then mutate
        // their stored `context.contract_digest` to carry surrounding whitespace (simulating a
        // pre-fix stored record) -> chronology MUST STILL CATCH BOTH (never silently drop)!
        make_run(
            &ws,
            &mut ws_rev,
            "asg-ck-t2-rej",
            "run-ck-t2-rej",
            "rev-ck-2-adv",
            "checkpoint-000001",
            json!({
                "objective_id": obj_id,
                "contract_digest": cdig,
                "target_id": "checkpoint-000001",
                "checkpoint_sha256": ck_sha_1,
                "packet_sha256": ck_sha_1,
                "native_packet": ck_pkt_1
            }),
            json!({
                "objective_id": obj_id,
                "contract_digest": cdig,
                "target_id": "checkpoint-000001",
                "checkpoint_sha256": ck_sha_1,
                "packet_sha256": ck_sha_1,
                "reviewer_id": "rev-ck-2-adv",
                "decision": "reject",
                "blocking_objections": ["later ckpt rejection with whitespace alias"]
            }),
        )?;
        make_run(
            &ws,
            &mut ws_rev,
            "asg-rt-t2-rej",
            "run-rt-t2-rej",
            "rev-rt-2-adv",
            "route-000001",
            json!({
                "objective_id": obj_id,
                "contract_digest": cdig,
                "target_id": "route-000001",
                "packet_sha256": rt_sha,
                "native_packet": rt_pkt
            }),
            json!({
                "objective_id": obj_id,
                "contract_digest": cdig,
                "target_id": "route-000001",
                "packet_sha256": rt_sha,
                "reviewer_id": "rev-rt-2-adv",
                "decision": "reject",
                "blocking_objections": ["later route rejection with whitespace alias"]
            }),
        )?;
        let adv_snap_base = store.load_snapshot()?;
        {
            let mut ws_snap = adv_snap_base.clone();
            for aid in ["asg-ck-t2-rej", "asg-rt-t2-rej"] {
                let mut rec = ws_snap
                    .get_record("review_assignment", aid)
                    .cloned()
                    .ok_or("asg")?;
                rec["context"]["contract_digest"] = json!(format!("  {cdig}  "));
                ws_snap
                    .records
                    .entry("review_assignment".into())
                    .or_default()
                    .insert(
                        aid.to_string(),
                        crate::store::StoredRecord {
                            digest: compute_canonical_digest(&rec)?,
                            value: rec,
                        },
                    );
            }
            let ridx = crate::review::ReviewSnapshotIndex::build_from_snapshot(&ws_snap);
            let mut memo = PinnedChronologyMemo::new();
            let ck_err = verify_checkpoint_approval_postdates_store_adverse_reviews_cached(
                &CheckpointChronologyCheckRequest {
                    snap: &ws_snap,
                    artifacts: &arts,
                    review_index: &ridx,
                    obj_id,
                    contract_digest: &cdig,
                    ckpt_id: "checkpoint-000001",
                    ckpt_sha: &ck_sha_1,
                    approving_inv_id: "run-ck-t1-app",
                    context_label: "r34-ws-ckpt",
                    err_prefix: "test_r34_p11_ckpt",
                },
                &mut memo,
            )
            .err()
            .ok_or(
                "checkpoint adverse review with whitespace contract_digest must NOT be dropped",
            )?;
            assert!(
                ck_err
                    .to_string()
                    .contains("predates authenticated adverse review"),
                "expected chronology refusal, got: {ck_err}"
            );
            let rt_err = verify_target_result_approval_postdates_store_adverse_reviews_cached(
                &TargetResultChronologyCheckRequest {
                    snap: &ws_snap,
                    artifacts: &arts,
                    review_index: &ridx,
                    obj_id,
                    contract_digest: &cdig,
                    target_id: "route-000001",
                    packet_sha256: &rt_sha,
                    approving_assignment_id: "asg-rt-t1-app",
                    approving_inv_id: "run-rt-t1-app",
                    context_label: "r34-ws-route",
                    err_prefix: "test_r34_p11_route",
                },
                &mut memo,
            )
            .err()
            .ok_or("route adverse review with whitespace contract_digest must NOT be dropped")?;
            assert!(
                rt_err
                    .to_string()
                    .contains("predates authenticated adverse review"),
                "expected route chronology refusal, got: {rt_err}"
            );
        }

        // Contradictory redundant binding on an already-matched strict review MUST produce
        // `AttestationResolutionFailureKind::EvidenceIntegrity` (never `SubjectNotApplicable`).
        {
            let mut contra_snap = adv_snap_base.clone();
            let mut rec = contra_snap
                .get_record("review_assignment", "asg-ck-t2-rej")
                .cloned()
                .ok_or("asg")?;
            let orig_pkt_ref: ArtifactRef = serde_json::from_value(rec["packet"].clone())?;
            let mut pkt_doc: Value = serde_json::from_slice(&arts.read_verified(&orig_pkt_ref)?)?;
            pkt_doc["contract_digest"] = json!("f".repeat(64));
            let bad_pkt_ref = arts.put_bytes(
                crate::store::encode_canonical_json(&pkt_doc)?.as_bytes(),
                "application/json",
            )?;
            rec["packet"] = serde_json::to_value(&bad_pkt_ref)?;
            contra_snap
                .records
                .entry("review_assignment".into())
                .or_default()
                .insert(
                    "asg-ck-t2-rej".into(),
                    crate::store::StoredRecord {
                        digest: compute_canonical_digest(&rec)?,
                        value: rec,
                    },
                );
            let ridx = crate::review::ReviewSnapshotIndex::build_from_snapshot(&contra_snap);
            let lookup = crate::math_search::AttestationLookup {
                attestation_id: "review-assignment:asg-ck-t2-rej",
                reviewer_id: "rev-ck-2-adv",
                role: "result",
                target_id: "checkpoint-000001",
                objective_id: obj_id,
                checkpoint_sha256: &ck_sha_1,
                packet_sha256: &ck_sha_1,
                contract_digest: &cdig,
                require_strict_envelope: true,
            };
            let typed_err = crate::math_search::resolve_review_attestation_in_snapshot_typed(
                &contra_snap,
                &arts,
                &lookup,
                Some(&ridx),
                false,
            )
            .err()
            .ok_or("contradictory redundant contract_digest must fail")?;
            assert_eq!(
                typed_err.kind,
                crate::math_search::AttestationResolutionFailureKind::EvidenceIntegrity,
                "contradictory redundant binding on matched strict review must be EvidenceIntegrity, got: {:?}",
                typed_err
            );
        }

        // ---- Part B (Round 33 P1-2): Embedded checkpoint-content drift with unchanged `id` and
        //      unchanged `subject_envelope.checkpoint_sha256` MUST fail closed BEFORE subject
        //      filtering! ----
        {
            let mut drift_snap = clean_snap.clone();
            let mut drifted_np = ck_pkt_1.clone();
            drifted_np["claim"]["statement"] = json!("TAMPERED embedded checkpoint statement.");
            let drifted_pkt_ref = arts.put_bytes(
                crate::store::encode_canonical_json(&json!({
                    "protocol": "exactory-independent-review-v1",
                    "dossier_id": "checkpoint-000001",
                    "role": "native_math",
                    "reviewer_id": "rev-drift",
                    "review_subject": {
                        "native_packet": drifted_np,
                        "target_id": "checkpoint-000001",
                        "objective_id": obj_id,
                        "contract_digest": cdig,
                        "checkpoint_sha256": ck_sha_1,
                        "packet_sha256": ck_sha_1,
                        "subject_envelope": {
                            "schema_version": 2,
                            "objective_id": obj_id,
                            "contract_digest": cdig,
                            "target_id": "checkpoint-000001",
                            "checkpoint_sha256": ck_sha_1,
                            "packet_sha256": ck_sha_1
                        }
                    }
                }))?
                .as_bytes(),
                "application/json",
            )?;
            let drift_out = arts.put_bytes(
                crate::store::encode_canonical_json(&json!({
                    "objective_id": obj_id,
                    "contract_digest": cdig,
                    "target_id": "checkpoint-000001",
                    "checkpoint_sha256": ck_sha_1,
                    "packet_sha256": ck_sha_1,
                    "reviewer_id": "rev-drift",
                    "decision": "reject",
                    "blocking_objections": ["drifted packet rejection"]
                }))?
                .as_bytes(),
                "application/json",
            )?;
            let drift_asg = json!({
                "id": "asg-ck-drift",
                "slot_id": "asg-ck-drift",
                "dossier_id": "checkpoint-000001",
                "role": "native_math",
                "subject_kind": "native_math",
                "route_id": "route-openai",
                "route_digest": route_digest,
                "reviewer_id": "rev-drift",
                "author_id": "author-1",
                "origin": "instrumented",
                "packet": drifted_pkt_ref,
                "context": {
                    "objective_id": obj_id,
                    "contract_digest": cdig,
                    "target_id": "checkpoint-000001",
                    "checkpoint_sha256": ck_sha_1,
                    "packet_sha256": ck_sha_1
                },
                "recorded_revision": 150
            });
            let drift_run = json!({
                "id": "run-ck-drift",
                "assignment_id": "asg-ck-drift",
                "route_id": "route-openai",
                "origin": "instrumented",
                "status": "completed",
                "output": drift_out,
                "context_evidence": ctx_ev,
                "recorded_revision": 150
            });
            drift_snap
                .records
                .entry("review_assignment".into())
                .or_default()
                .insert(
                    "asg-ck-drift".into(),
                    crate::store::StoredRecord {
                        digest: compute_canonical_digest(&drift_asg)?,
                        value: drift_asg,
                    },
                );
            drift_snap
                .records
                .entry("review_attempt".into())
                .or_default()
                .insert(
                    "run-ck-drift".into(),
                    crate::store::StoredRecord {
                        digest: compute_canonical_digest(&drift_run)?,
                        value: drift_run,
                    },
                );
            let ridx = crate::review::ReviewSnapshotIndex::build_from_snapshot(&drift_snap);
            let mut memo = PinnedChronologyMemo::new();
            let drift_err = verify_checkpoint_approval_postdates_store_adverse_reviews_cached(
                &CheckpointChronologyCheckRequest {
                    snap: &drift_snap,
                    artifacts: &arts,
                    review_index: &ridx,
                    obj_id,
                    contract_digest: &cdig,
                    ckpt_id: "checkpoint-000001",
                    ckpt_sha: &ck_sha_1,
                    approving_inv_id: "run-ck-t1-app",
                    context_label: "r34-drift",
                    err_prefix: "test_r34_p12_drift",
                },
                &mut memo,
            )
            .err()
            .ok_or("embedded checkpoint content drift with unchanged subject_envelope must fail closed")?;
            assert!(
                drift_err
                    .to_string()
                    .contains("attestation_envelope_invalid"),
                "expected attestation_envelope_invalid for embedded checkpoint drift, got: {drift_err}"
            );
        }

        // ---- Part C (Round 33 P2-1): Historical non-checkpoint reviews with the same target_id
        //      but a DIFFERENT explicit packet_sha256 MUST NOT conflate packets, while genuinely
        //      packetless historical reviews AND 0.95.0 contract-digest placeholder reviews still
        //      apply! ----
        let other_pkt_sha = crate::fs_atomic::compute_sha256_hex(b"r34-different-route-packet");
        let add_hist_route_adverse = |base_snap: &StoreSnapshot,
                                      asg_id: &str,
                                      run_id: &str,
                                      explicit_pkt_opt: Option<&str>,
                                      rev_num: u64|
         -> Result<StoreSnapshot, Box<dyn std::error::Error>> {
            let mut hsnap = base_snap.clone();
            let mut pkt_ctx = json!({
                "objective_id": obj_id,
                "contract_digest": cdig,
                "target_id": "route-000001"
            });
            let mut out_doc = json!({
                "objective_id": obj_id,
                "contract_digest": cdig,
                "target_id": "route-000001",
                "reviewer_id": "rev-hist-rt",
                "decision": "reject",
                "blocking_objections": ["historical route objection"]
            });
            if let Some(psha) = explicit_pkt_opt {
                pkt_ctx["packet_sha256"] = json!(psha);
                out_doc["packet_sha256"] = json!(psha);
            }
            let hpkt_ref = arts.put_bytes(
                crate::store::encode_canonical_json(&json!({
                    "protocol": "exactory-independent-review-v1",
                    "dossier_id": "stmt-1",
                    "role": "native_math",
                    "reviewer_id": "rev-hist-rt",
                    "context": pkt_ctx
                }))?
                .as_bytes(),
                "application/json",
            )?;
            let hout_ref = arts.put_bytes(
                crate::store::encode_canonical_json(&out_doc)?.as_bytes(),
                "application/json",
            )?;
            let hasg = json!({
                "id": asg_id,
                "slot_id": asg_id,
                "dossier_id": "stmt-1",
                "role": "native_math",
                "route_id": "route-openai",
                "route_digest": route_digest,
                "reviewer_id": "rev-hist-rt",
                "author_id": "author-1",
                "origin": "instrumented",
                "packet": hpkt_ref,
                "context": pkt_ctx,
                "recorded_revision": rev_num
            });
            let hrun = json!({
                "id": run_id,
                "assignment_id": asg_id,
                "route_id": "route-openai",
                "origin": "instrumented",
                "status": "completed",
                "output": hout_ref,
                "context_evidence": ctx_ev,
                "recorded_revision": rev_num
            });
            hsnap
                .records
                .entry("review_assignment".into())
                .or_default()
                .insert(
                    asg_id.to_string(),
                    crate::store::StoredRecord {
                        digest: compute_canonical_digest(&hasg)?,
                        value: hasg,
                    },
                );
            hsnap
                .records
                .entry("review_attempt".into())
                .or_default()
                .insert(
                    run_id.to_string(),
                    crate::store::StoredRecord {
                        digest: compute_canonical_digest(&hrun)?,
                        value: hrun.clone(),
                    },
                );
            hsnap.events.push(crate::store::StoreEvent {
                revision: rev_num,
                request_id: format!("rr-{asg_id}"),
                operation: "review.run".into(),
                payload: json!({}),
                changes: vec![crate::store::StoreChange {
                    kind: "review_attempt".into(),
                    key: run_id.to_string(),
                    value: hrun,
                }],
                result: Value::Null,
                digest: crate::fs_atomic::compute_sha256_hex(run_id.as_bytes()),
            });
            Ok(hsnap)
        };

        // 1. Different explicit packet_sha256 on same target_id -> MUST NOT supersede `rt_sha`!
        {
            let hsnap = add_hist_route_adverse(
                &clean_snap,
                "asg-hist-other-pkt",
                "run-hist-other-pkt",
                Some(&other_pkt_sha),
                200,
            )?;
            let ridx = crate::review::ReviewSnapshotIndex::build_from_snapshot(&hsnap);
            let mut memo = PinnedChronologyMemo::new();
            verify_target_result_approval_postdates_store_adverse_reviews_cached(
                &TargetResultChronologyCheckRequest {
                    snap: &hsnap,
                    artifacts: &arts,
                    review_index: &ridx,
                    obj_id,
                    contract_digest: &cdig,
                    target_id: "route-000001",
                    packet_sha256: &rt_sha,
                    approving_assignment_id: "asg-rt-t1-app",
                    approving_inv_id: "run-rt-t1-app",
                    context_label: "r34-hist-other-pkt",
                    err_prefix: "test_r34_p21_other",
                },
                &mut memo,
            )?;
            // Also confirm non-strict `resolve_review_attestation_in_snapshot_typed` rejects the
            // contradictory explicit packet_sha256 as `SubjectNotApplicable`.
            let lookup = crate::math_search::AttestationLookup {
                attestation_id: "review-assignment:asg-hist-other-pkt",
                reviewer_id: "rev-hist-rt",
                role: "result",
                target_id: "route-000001",
                objective_id: obj_id,
                checkpoint_sha256: "",
                packet_sha256: &rt_sha,
                contract_digest: &cdig,
                require_strict_envelope: false,
            };
            let res_err = crate::math_search::resolve_review_attestation_in_snapshot_typed(
                &hsnap,
                &arts,
                &lookup,
                Some(&ridx),
                false,
            )
            .err()
            .ok_or("historical resolver must reject contradictory explicit packet_sha256")?;
            assert_eq!(
                res_err.kind,
                crate::math_search::AttestationResolutionFailureKind::SubjectNotApplicable
            );
            assert!(
                res_err
                    .error
                    .to_string()
                    .contains("attestation_packet_mismatch")
            );
        }
        // 2. Packetless historical adverse review on same target_id -> MUST still supersede!
        {
            let hsnap = add_hist_route_adverse(
                &clean_snap,
                "asg-hist-packetless",
                "run-hist-packetless",
                None,
                210,
            )?;
            let ridx = crate::review::ReviewSnapshotIndex::build_from_snapshot(&hsnap);
            let mut memo = PinnedChronologyMemo::new();
            let err = verify_target_result_approval_postdates_store_adverse_reviews_cached(
                &TargetResultChronologyCheckRequest {
                    snap: &hsnap,
                    artifacts: &arts,
                    review_index: &ridx,
                    obj_id,
                    contract_digest: &cdig,
                    target_id: "route-000001",
                    packet_sha256: &rt_sha,
                    approving_assignment_id: "asg-rt-t1-app",
                    approving_inv_id: "run-rt-t1-app",
                    context_label: "r34-hist-packetless",
                    err_prefix: "test_r34_p21_packetless",
                },
                &mut memo,
            )
            .err()
            .ok_or("packetless historical adverse review on same target must still supersede")?;
            assert!(
                err.to_string()
                    .contains("predates authenticated adverse review"),
                "expected packetless historical chronology refusal, got: {err}"
            );
        }
        // 3. Genuine 0.95.0 contract-digest placeholder historical adverse review -> MUST apply!
        {
            let hsnap = add_hist_route_adverse(
                &clean_snap,
                "asg-hist-0950-cdig",
                "run-hist-0950-cdig",
                Some(&cdig),
                220,
            )?;
            let ridx = crate::review::ReviewSnapshotIndex::build_from_snapshot(&hsnap);
            let mut memo = PinnedChronologyMemo::new();
            let err = verify_target_result_approval_postdates_store_adverse_reviews_cached(
                &TargetResultChronologyCheckRequest {
                    snap: &hsnap,
                    artifacts: &arts,
                    review_index: &ridx,
                    obj_id,
                    contract_digest: &cdig,
                    target_id: "route-000001",
                    packet_sha256: &rt_sha,
                    approving_assignment_id: "asg-rt-t1-app",
                    approving_inv_id: "run-rt-t1-app",
                    context_label: "r34-hist-0950",
                    err_prefix: "test_r34_p21_0950",
                },
                &mut memo,
            )
            .err()
            .ok_or("0.95.0 contract_digest placeholder historical adverse review must apply")?;
            assert!(
                err.to_string()
                    .contains("predates authenticated adverse review"),
                "expected 0.95.0 contract_digest placeholder chronology refusal, got: {err}"
            );
        }
        Ok(())
    }

    #[test]
    fn round35_p0_1_p1_2_p1_3_historical_objective_packet_ref_and_route_budget_controls()
    -> Result<(), Box<dyn std::error::Error>> {
        let td = tempfile::tempdir()?;
        let ws = td.path().join("ws-r35");
        let stmt =
            "Round 35 historical objective closure, original packet ref, and route budget theorem.";
        let mut ws_rev = crate::problem::init_problem_workspace(
            &ws,
            json!({
                "slug": "r35-unit",
                "area": "math.CO",
                "field": "Combinatorics",
                "authors": ["author-1"],
                "statement": stmt,
                "review_protocol": "exactory-problem-review-v7"
            }),
            0,
            "init-r35",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        ws_rev = crate::problem::record_problem_statement(
            &ws,
            json!({
                "id": "stmt-1",
                "title": "Round 35 theorem",
                "area": "math.CO",
                "statement": stmt,
                "resolution_criteria": "Prove the stated mathematical property rigorously or construct an explicit counterexample.",
                "neighbours": [],
                "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
            }),
            ws_rev,
            "stmt-r35",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        ws_rev = crate::review::register_review_route(
            &ws,
            json!({
                "id": "route-openai",
                "adapter": "openai_responses_v1",
                "model": "gpt-6.3-astra",
                "endpoint": "https://api.openai.com/v1/responses",
                "configuration": {}
            }),
            ws_rev,
            "reg-r35",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        ws_rev = crate::review::set_review_budget(
            &ws,
            Some(2048),
            "r35 budget",
            ws_rev,
            "bud-r35",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        ws_rev = crate::review::record_route_probe(
            &ws,
            json!({
                "id": "probe-r35",
                "route_id": "route-openai",
                "status": "completed",
                "allowed_control": "allow-r35",
                "evidence_control": "evid-r35",
                "observed_text": "allow-r35 evid-r35",
                "excluded_sources_checked": crate::review::EXCLUDED_SOURCES,
                "excluded_controls": [],
                "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                "context_evidence": {
                    "input_verified": true,
                    "context_provenance": "harness_constructed_http_wire",
                    "excluded_sources": crate::review::EXCLUDED_SOURCES,
                    "tool_calls_count": 0,
                    "compaction_detected": false,
                    "canary_clean": true,
                    "email_leak_clean": true,
                    "isolation_assurance_tier": "harness_constructed_http_wire"
                }
            }),
            ws_rev,
            "probe-r35",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let store = crate::store::ResearchStore::open(&ws, false)?;
        let arts = store.build_artifact_store();
        let obj_id = "objective-000001";
        let att_root = "/tmp/att-r35";
        let claim = json!({
            "statement": stmt,
            "quantifiers": [],
            "assumption_ids": [],
            "proof_policy": "reviewed",
            "scope": {"kind": "named", "name": "r35-root"}
        });
        let lemma_claim = json!({
            "statement": "Round 35 auxiliary lemma.",
            "quantifiers": [],
            "assumption_ids": [],
            "proof_policy": "reviewed",
            "scope": {"kind": "named", "name": "r35-lemma"}
        });
        let contract = json!({
            "objective_id": obj_id,
            "original_claim": claim,
            "assumption_ids": [],
            "root_obligation": "obligation-000001",
            "requested_outcome": "proof",
            "proof_policy": "reviewed",
            "required_deliverables": ["proof.tex"]
        });
        let cdig = compute_canonical_digest(&contract)?;
        let lemma_cid = compute_claim_identity(&lemma_claim)?;
        let root_cid = compute_claim_identity(&claim)?;

        let ctx_ev = json!({
            "input_verified": true,
            "context_provenance": "harness_constructed_http_wire",
            "excluded_sources": crate::review::EXCLUDED_SOURCES,
            "tool_calls_count": 0,
            "compaction_detected": false,
            "canary_clean": true,
            "email_leak_clean": true,
            "isolation_assurance_tier": "harness_constructed_http_wire"
        });

        let ck_pkt_1 = json!({
            "id": "checkpoint-000001",
            "kind": "proof",
            "outcome": "proof",
            "classification": "analytical",
            "obligation_id": "obligation-000002",
            "claim": lemma_claim,
            "claim_identity": lemma_cid,
            "standard": "reviewed",
            "dependency_ids": [],
            "evidence_digests": [],
            "result_candidate": {
                "kind": "proof",
                "outcome": "proof",
                "classification": "analytical",
                "obligation_id": "obligation-000002",
                "claim": lemma_claim,
                "claim_identity": lemma_cid,
                "standard": "reviewed",
                "dependency_ids": [],
                "evidence_digests": []
            }
        });
        let ck_sha_1 = compute_canonical_digest(&ck_pkt_1)?;
        let ck_cand_dig_1 = compute_canonical_digest(&ck_pkt_1["result_candidate"])?;

        let mut ck_pkt_2 = ck_pkt_1.clone();
        ck_pkt_2["id"] = json!("checkpoint-000002");
        ck_pkt_2["claim"]["statement"] = json!("Round 35 second checkpoint lemma.");
        ck_pkt_2["result_candidate"]["claim"]["statement"] =
            json!("Round 35 second checkpoint lemma.");
        let ck_sha_2 = compute_canonical_digest(&ck_pkt_2)?;

        let route_rec = json!({
            "id": "route-000001",
            "conclusion": "obligation-000001",
            "premises": ["obligation-000002"],
            "classification": "analytical",
            "status": "established",
            "establishment": {
                "kind": "route_review",
                "review_id": "review-rt-t2"
            }
        });
        let (rt_sha, rt_pkt) = build_canonical_route_review_packet_and_digest(
            obj_id,
            &cdig,
            "route-000001",
            &route_rec,
            |oid| match oid {
                "obligation-000001" => Ok(Some(root_cid.clone())),
                "obligation-000002" => Ok(Some(lemma_cid.clone())),
                _ => Ok(None),
            },
        )?;

        let cls_pkt = json!({
            "objective_id": obj_id,
            "contract_digest": cdig,
            "target_id": obj_id,
            "root_obligation": "obligation-000001",
            "outcome": "proof",
            "acceptance_ids": ["acceptance-000001"]
        });
        let cls_sha = compute_canonical_digest(&cls_pkt)?;

        // Record:
        // 1. Checkpoint approval (no adverse reviews on checkpoint-000001)
        // 2. Closure approval (asg-cls-t1-app)
        // 3. Earlier route rejection T1 (asg-rt-t1-rej)
        // 4. Later route approval T2 (asg-rt-t2-app)
        let record_strict = |ws_rev: &mut u64,
                             asg_id: &str,
                             run_id: &str,
                             reviewer_id: &str,
                             target_id: &str,
                             pkt: &Value,
                             pkt_sha: &str,
                             is_ckpt: bool,
                             decision: &str,
                             blocking: Vec<&str>|
         -> Result<String, Box<dyn std::error::Error>> {
            let mut out_doc = json!({
                "objective_id": obj_id,
                "contract_digest": cdig,
                "target_id": target_id,
                "packet_sha256": pkt_sha,
                "reviewer_id": reviewer_id,
                "decision": decision,
                "classification": "analytical",
                "blocking_objections": blocking,
                "findings": {"openness": {"outcome": "supported_open"}}
            });
            let mut ctx = json!({
                "objective_id": obj_id,
                "contract_digest": cdig,
                "target_id": target_id,
                "packet_sha256": pkt_sha,
                "native_packet": pkt
            });
            if is_ckpt {
                out_doc["checkpoint_sha256"] = json!(pkt_sha);
                ctx["checkpoint_sha256"] = json!(pkt_sha);
            }
            let out_ref = arts.put_bytes(
                crate::store::encode_canonical_json(&out_doc)?.as_bytes(),
                "application/json",
            )?;
            let out_sha = out_ref.sha256.clone();
            *ws_rev = crate::review::create_review_assignment(
                &ws,
                json!({
                    "id": asg_id,
                    "dossier_id": target_id,
                    "role": "native_math",
                    "route_id": "route-openai",
                    "reviewer_id": reviewer_id,
                    "author_id": "author-1",
                    "context": ctx
                }),
                *ws_rev,
                &format!("ca-{asg_id}"),
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
            *ws_rev = crate::review::record_review_run(
                &ws,
                json!({
                    "id": run_id,
                    "assignment_id": asg_id,
                    "route_id": "route-openai",
                    "status": "completed",
                    "output": out_ref,
                    "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                    "context_evidence": ctx_ev
                }),
                *ws_rev,
                &format!("rr-{asg_id}"),
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
            Ok(out_sha)
        };

        let ck1_out_dig = record_strict(
            &mut ws_rev,
            "asg-ck1-app",
            "run-ck1-app",
            "rev-ck1-app",
            "checkpoint-000001",
            &ck_pkt_1,
            &ck_sha_1,
            true,
            "approve",
            vec![],
        )?;
        let _cls_out_dig = record_strict(
            &mut ws_rev,
            "asg-cls-t1-app",
            "run-cls-t1-app",
            "rev-cls-t1-app",
            obj_id,
            &cls_pkt,
            &cls_sha,
            false,
            "approve",
            vec![],
        )?;
        let _rt_rej_out_dig = record_strict(
            &mut ws_rev,
            "asg-rt-t1-rej",
            "run-rt-t1-rej",
            "rev-rt-t1-rej",
            "route-000001",
            &rt_pkt,
            &rt_sha,
            false,
            "reject",
            vec!["earlier route objection T1"],
        )?;
        let rt_app_out_dig = record_strict(
            &mut ws_rev,
            "asg-rt-t2-app",
            "run-rt-t2-app",
            "rev-rt-t2-app",
            "route-000001",
            &rt_pkt,
            &rt_sha,
            false,
            "approve",
            vec![],
        )?;
        let base_snap = store.load_snapshot()?;
        let route_digest = base_snap
            .get_record("review_assignment", "asg-ck1-app")
            .and_then(|v| v.get("route_digest"))
            .and_then(Value::as_str)
            .ok_or("route_digest")?
            .to_string();

        // ---- Control #1 (Round 34 P0-1): Historical objective-bound adverse closure reviews
        //      with unrelated `dossier_id: "stmt-1"` and NO `target_id` MUST be discovered and
        //      refuse an earlier closure approval! ----
        let add_hist_obj_closure_adverse =
            |asg_id: &str,
             run_id: &str,
             include_obj_in_asg_ctx: bool,
             explicit_pkt_opt: Option<&str>,
             explicit_target_opt: Option<&str>,
             rev_num: u64|
             -> Result<StoreSnapshot, Box<dyn std::error::Error>> {
                let mut hsnap = base_snap.clone();
                let mut pkt_ctx = json!({
                    "objective_id": obj_id,
                    "contract_digest": cdig
                });
                let mut asg_ctx = json!({
                    "contract_digest": cdig
                });
                if include_obj_in_asg_ctx {
                    asg_ctx["objective_id"] = json!(obj_id);
                }
                let mut out_doc = json!({
                    "objective_id": obj_id,
                    "contract_digest": cdig,
                    "reviewer_id": "rev-hist-cls",
                    "decision": "reject",
                    "blocking_objections": ["historical objective closure rejection"]
                });
                if let Some(tid) = explicit_target_opt {
                    pkt_ctx["target_id"] = json!(tid);
                    asg_ctx["target_id"] = json!(tid);
                    out_doc["target_id"] = json!(tid);
                }
                if let Some(psha) = explicit_pkt_opt {
                    pkt_ctx["packet_sha256"] = json!(psha);
                    asg_ctx["packet_sha256"] = json!(psha);
                    out_doc["packet_sha256"] = json!(psha);
                }
                let hpkt_ref = arts.put_bytes(
                    crate::store::encode_canonical_json(&json!({
                        "protocol": "exactory-independent-review-v1",
                        "dossier_id": "stmt-1",
                        "role": "native_math",
                        "reviewer_id": "rev-hist-cls",
                        "context": pkt_ctx
                    }))?
                    .as_bytes(),
                    "application/json",
                )?;
                let hout_ref = arts.put_bytes(
                    crate::store::encode_canonical_json(&out_doc)?.as_bytes(),
                    "application/json",
                )?;
                let hasg = json!({
                    "id": asg_id,
                    "slot_id": asg_id,
                    "dossier_id": "stmt-1",
                    "role": "native_math",
                    "route_id": "route-openai",
                    "route_digest": route_digest,
                    "reviewer_id": "rev-hist-cls",
                    "author_id": "author-1",
                    "origin": "instrumented",
                    "packet": hpkt_ref,
                    "context": asg_ctx,
                    "recorded_revision": rev_num
                });
                let hrun = json!({
                    "id": run_id,
                    "assignment_id": asg_id,
                    "route_id": "route-openai",
                    "origin": "instrumented",
                    "status": "completed",
                    "output": hout_ref,
                    "context_evidence": ctx_ev,
                    "recorded_revision": rev_num
                });
                hsnap
                    .records
                    .entry("review_assignment".into())
                    .or_default()
                    .insert(
                        asg_id.to_string(),
                        crate::store::StoredRecord {
                            digest: compute_canonical_digest(&hasg)?,
                            value: hasg,
                        },
                    );
                hsnap
                    .records
                    .entry("review_attempt".into())
                    .or_default()
                    .insert(
                        run_id.to_string(),
                        crate::store::StoredRecord {
                            digest: compute_canonical_digest(&hrun)?,
                            value: hrun.clone(),
                        },
                    );
                hsnap.events.push(crate::store::StoreEvent {
                    revision: rev_num,
                    request_id: format!("rr-{asg_id}"),
                    operation: "review.run".into(),
                    payload: json!({}),
                    changes: vec![crate::store::StoreChange {
                        kind: "review_attempt".into(),
                        key: run_id.to_string(),
                        value: hrun,
                    }],
                    result: Value::Null,
                    digest: crate::fs_atomic::compute_sha256_hex(run_id.as_bytes()),
                });
                Ok(hsnap)
            };

        // 1a. Packetless objective-only adverse closure review (dossier_id = "stmt-1", no target_id)
        for (case_label, inc_asg_obj, pkt_opt, rev_num) in [
            ("packetless", true, None, 200u64),
            ("0950-cdig-placeholder", true, Some(cdig.as_str()), 210u64),
            ("packet-only-objective-id", false, None, 220u64),
        ] {
            let hsnap = add_hist_obj_closure_adverse(
                &format!("asg-hist-obj-{case_label}"),
                &format!("run-hist-obj-{case_label}"),
                inc_asg_obj,
                pkt_opt,
                None,
                rev_num,
            )?;
            let ridx = crate::review::ReviewSnapshotIndex::build_from_snapshot(&hsnap);
            let mut memo = PinnedChronologyMemo::new();
            let err = verify_target_result_approval_postdates_store_adverse_reviews_cached(
                &TargetResultChronologyCheckRequest {
                    snap: &hsnap,
                    artifacts: &arts,
                    review_index: &ridx,
                    obj_id,
                    contract_digest: &cdig,
                    target_id: obj_id,
                    packet_sha256: &cls_sha,
                    approving_assignment_id: "asg-cls-t1-app",
                    approving_inv_id: "run-cls-t1-app",
                    context_label: case_label,
                    err_prefix: "test_r35_p01",
                },
                &mut memo,
            )
            .err()
            .ok_or_else(|| {
                format!(
                    "historical objective-only adverse closure review ({case_label}) must refuse earlier approval"
                )
            })?;
            assert!(
                err.to_string()
                    .contains("predates authenticated adverse review"),
                "case {case_label}: expected chronology refusal, got: {err}"
            );
        }
        // 1b. Negative controls: contradictory explicit packet_sha256 OR contradictory target_id
        //     must NOT conflate with objective closure!
        let other_cls_sha = crate::fs_atomic::compute_sha256_hex(b"r35-other-closure-packet");
        for (case_label, pkt_opt, target_opt, rev_num) in [
            ("other-pkt-sha", Some(other_cls_sha.as_str()), None, 230u64),
            ("other-target-id", None, Some("route-000001"), 240u64),
        ] {
            let hsnap = add_hist_obj_closure_adverse(
                &format!("asg-hist-obj-neg-{case_label}"),
                &format!("run-hist-obj-neg-{case_label}"),
                true,
                pkt_opt,
                target_opt,
                rev_num,
            )?;
            let ridx = crate::review::ReviewSnapshotIndex::build_from_snapshot(&hsnap);
            let mut memo = PinnedChronologyMemo::new();
            verify_target_result_approval_postdates_store_adverse_reviews_cached(
                &TargetResultChronologyCheckRequest {
                    snap: &hsnap,
                    artifacts: &arts,
                    review_index: &ridx,
                    obj_id,
                    contract_digest: &cdig,
                    target_id: obj_id,
                    packet_sha256: &cls_sha,
                    approving_assignment_id: "asg-cls-t1-app",
                    approving_inv_id: "run-cls-t1-app",
                    context_label: case_label,
                    err_prefix: "test_r35_p01_neg",
                },
                &mut memo,
            )?;
        }

        // ---- Control #3 (Round 34 P1-2): Modern blind packet consistent for `checkpoint-000002`
        //      whose original assignment `context.native_packet` (inline or CAS ArtifactRef) or
        //      `context.native_packet_ref` (CAS ArtifactRef) holds `checkpoint-000001` MUST fail
        //      closed with `attestation_subject_mismatch` (`EvidenceIntegrity`) BEFORE applicability
        //      filtering, while a consistent CAS `context.native_packet_ref` passes! ----
        let ck1_cas_ref = arts.put_bytes(
            crate::store::encode_canonical_json(&ck_pkt_1)?.as_bytes(),
            "application/json",
        )?;
        let ck2_cas_ref = arts.put_bytes(
            crate::store::encode_canonical_json(&ck_pkt_2)?.as_bytes(),
            "application/json",
        )?;
        let ck2_blind_pkt_ref = arts.put_bytes(
            crate::store::encode_canonical_json(&json!({
                "protocol": "exactory-independent-review-v1",
                "dossier_id": "checkpoint-000002",
                "role": "native_math",
                "reviewer_id": "rev-p12",
                "review_subject": {
                    "native_packet": ck_pkt_2,
                    "target_id": "checkpoint-000002",
                    "objective_id": obj_id,
                    "contract_digest": cdig,
                    "checkpoint_sha256": ck_sha_2,
                    "packet_sha256": ck_sha_2,
                    "subject_envelope": {
                        "schema_version": 2,
                        "objective_id": obj_id,
                        "contract_digest": cdig,
                        "target_id": "checkpoint-000002",
                        "checkpoint_sha256": ck_sha_2,
                        "packet_sha256": ck_sha_2
                    }
                }
            }))?
            .as_bytes(),
            "application/json",
        )?;
        let ck2_out_ref = arts.put_bytes(
            crate::store::encode_canonical_json(&json!({
                "objective_id": obj_id,
                "contract_digest": cdig,
                "target_id": "checkpoint-000002",
                "checkpoint_sha256": ck_sha_2,
                "packet_sha256": ck_sha_2,
                "reviewer_id": "rev-p12",
                "decision": "reject",
                "blocking_objections": ["mismatched original packet"]
            }))?
            .as_bytes(),
            "application/json",
        )?;
        let build_p12_snap = |asg_id: &str,
                              run_id: &str,
                              ctx_val: Value|
         -> Result<StoreSnapshot, Box<dyn std::error::Error>> {
            let mut msnap = base_snap.clone();
            let masg = json!({
                "id": asg_id,
                "slot_id": asg_id,
                "dossier_id": "checkpoint-000002",
                "role": "native_math",
                "subject_kind": "native_math",
                "route_id": "route-openai",
                "route_digest": route_digest,
                "reviewer_id": "rev-p12",
                "author_id": "author-1",
                "origin": "instrumented",
                "packet": ck2_blind_pkt_ref,
                "context": ctx_val,
                "recorded_revision": 260
            });
            let mrun = json!({
                "id": run_id,
                "assignment_id": asg_id,
                "route_id": "route-openai",
                "origin": "instrumented",
                "status": "completed",
                "output": ck2_out_ref,
                "context_evidence": ctx_ev,
                "recorded_revision": 260
            });
            msnap
                .records
                .entry("review_assignment".into())
                .or_default()
                .insert(
                    asg_id.to_string(),
                    crate::store::StoredRecord {
                        digest: compute_canonical_digest(&masg)?,
                        value: masg,
                    },
                );
            msnap
                .records
                .entry("review_attempt".into())
                .or_default()
                .insert(
                    run_id.to_string(),
                    crate::store::StoredRecord {
                        digest: compute_canonical_digest(&mrun)?,
                        value: mrun,
                    },
                );
            Ok(msnap)
        };
        for (case_label, bad_ctx) in [
            (
                "inline-native-packet",
                json!({
                    "objective_id": obj_id,
                    "contract_digest": cdig,
                    "native_packet": ck_pkt_1
                }),
            ),
            (
                "cas-native-packet-ref",
                json!({
                    "objective_id": obj_id,
                    "contract_digest": cdig,
                    "native_packet_ref": ck1_cas_ref
                }),
            ),
            (
                "cas-native-packet-field",
                json!({
                    "objective_id": obj_id,
                    "contract_digest": cdig,
                    "native_packet": ck1_cas_ref
                }),
            ),
        ] {
            let asg_id = format!("asg-p12-{case_label}");
            let msnap = build_p12_snap(&asg_id, &format!("run-p12-{case_label}"), bad_ctx)?;
            let ridx = crate::review::ReviewSnapshotIndex::build_from_snapshot(&msnap);
            let mut memo = PinnedChronologyMemo::new();
            // Even when querying checkpoint-000001, the corrupted modern assignment on
            // checkpoint-000002 in the same objective+contract scope MUST fail closed BEFORE
            // applicability filtering!
            let chron_err = verify_checkpoint_approval_postdates_store_adverse_reviews_cached(
                &CheckpointChronologyCheckRequest {
                    snap: &msnap,
                    artifacts: &arts,
                    review_index: &ridx,
                    obj_id,
                    contract_digest: &cdig,
                    ckpt_id: "checkpoint-000001",
                    ckpt_sha: &ck_sha_1,
                    approving_inv_id: "run-ck1-app",
                    context_label: case_label,
                    err_prefix: "test_r35_p12",
                },
                &mut memo,
            )
            .err()
            .ok_or_else(|| {
                format!("mismatched original packet ({case_label}) must fail closed in chronology")
            })?;
            assert!(
                chron_err
                    .to_string()
                    .contains("attestation_subject_mismatch"),
                "case {case_label}: expected attestation_subject_mismatch, got: {chron_err}"
            );
            let lookup = crate::math_search::AttestationLookup {
                attestation_id: &format!("review-assignment:{asg_id}"),
                reviewer_id: "rev-p12",
                role: "result",
                target_id: "checkpoint-000002",
                objective_id: obj_id,
                checkpoint_sha256: &ck_sha_2,
                packet_sha256: &ck_sha_2,
                contract_digest: &cdig,
                require_strict_envelope: true,
            };
            let typed_err = crate::math_search::resolve_review_attestation_in_snapshot_typed(
                &msnap,
                &arts,
                &lookup,
                Some(&ridx),
                false,
            )
            .err()
            .ok_or_else(|| format!("typed resolver must reject {case_label}"))?;
            assert_eq!(
                typed_err.kind,
                crate::math_search::AttestationResolutionFailureKind::EvidenceIntegrity,
                "case {case_label}: expected EvidenceIntegrity, got {:?}",
                typed_err
            );
        }
        // Positive control: consistent CAS `context.native_packet_ref` matching `ck_pkt_2` passes!
        {
            let msnap = build_p12_snap(
                "asg-p12-cas-ok",
                "run-p12-cas-ok",
                json!({
                    "objective_id": obj_id,
                    "contract_digest": cdig,
                    "native_packet_ref": ck2_cas_ref
                }),
            )?;
            let ridx = crate::review::ReviewSnapshotIndex::build_from_snapshot(&msnap);
            let mut memo = PinnedChronologyMemo::new();
            verify_checkpoint_approval_postdates_store_adverse_reviews_cached(
                &CheckpointChronologyCheckRequest {
                    snap: &msnap,
                    artifacts: &arts,
                    review_index: &ridx,
                    obj_id,
                    contract_digest: &cdig,
                    ckpt_id: "checkpoint-000001",
                    ckpt_sha: &ck_sha_1,
                    approving_inv_id: "run-ck1-app",
                    context_label: "cas-ok",
                    err_prefix: "test_r35_p12_ok",
                },
                &mut memo,
            )?;
        }

        // ---- Control #4 (Round 34 P1-3): All-accepted attempt with ZERO adverse checkpoint
        //      reviews and ONE established route having earlier T1 rejection + newer T2 approval
        //      enforces exact projected snapshot-index budget parity at the boundary and +1 beyond! ----
        let mut ck1_entry = ck_pkt_1;
        ck1_entry["checkpoint_sha256"] = json!(ck_sha_1);
        ck1_entry["result_candidate_digest"] = json!(ck_cand_dig_1);
        let acc1 = json!({
            "id": "acceptance-000001",
            "checkpoint_id": "checkpoint-000001",
            "obligation_id": "obligation-000002",
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "status": "accepted",
            "claims_openness": true,
            "evidence_digests": [],
            "dependency_ids": [],
            "claim_identity": lemma_cid,
            "checkpoint_sha256": ck_sha_1,
            "result_candidate_digest": ck_cand_dig_1,
            "acceptance_policy_version": 2,
            "witness_eligible": true,
            "review_id": "review-ck1",
            "review_assignment_id": "asg-ck1-app",
            "attestation_invocation_id": "run-ck1-app",
            "attestation_output_digest": ck1_out_dig
        });
        let deliv_acc1_dig = compute_delivered_acceptance_canonical_digest(&acc1)?;
        let acc_link_key = compute_canonical_digest(&json!({
            "attack_root": att_root,
            "objective_id": obj_id,
            "acceptance_digest": deliv_acc1_dig
        }))?;
        let acc_link_val = json!({
            "attack_root": att_root,
            "objective_id": obj_id,
            "acceptance_digest": deliv_acc1_dig,
            "delivered_acceptance_digest": deliv_acc1_dig,
            "acceptance_id": "acceptance-000001",
            "checkpoint_id": "checkpoint-000001",
            "evidence_digests": [],
            "review": {
                "assignment_id": "asg-ck1-app",
                "invocation_id": "run-ck1-app",
                "output_digest": ck1_out_dig,
                "reviewer_id": "rev-ck1-app",
                "checkpoint_sha256": ck_sha_1,
                "contract_digest": cdig,
                "strict_envelope": true,
                "acceptance_policy_version": 2,
                "summary_policy_version": 2
            }
        });
        let deliv_rt_dig = compute_delivered_route_canonical_digest(&route_rec)?;
        let rt_link_key = compute_canonical_digest(&json!({
            "attack_root": att_root,
            "objective_id": obj_id,
            "route_id": "route-000001",
            "route_digest": rt_sha
        }))?;
        let rt_link_val = json!({
            "attack_root": att_root,
            "objective_id": obj_id,
            "route_id": "route-000001",
            "review_id": "review-rt-t2",
            "route_digest": rt_sha,
            "delivered_route_digest": deliv_rt_dig,
            "review": {
                "assignment_id": "asg-rt-t2-app",
                "invocation_id": "run-rt-t2-app",
                "output_digest": rt_app_out_dig,
                "reviewer_id": "rev-rt-t2-app",
                "packet_sha256": rt_sha,
                "contract_digest": cdig,
                "strict_envelope": true,
                "summary_policy_version": 2
            }
        });
        let summary = json!({
            "summary_policy_version": 2,
            "attack_root": att_root,
            "objective_id": obj_id,
            "contract": contract,
            "obligations": [
                {"id": "obligation-000001", "claim": claim, "proof_policy": "reviewed", "status": "resolved"},
                {"id": "obligation-000002", "claim": lemma_claim, "proof_policy": "reviewed", "status": "accepted"}
            ],
            "checkpoints": [ck1_entry],
            "acceptances": [acc1],
            "routes": [route_rec],
            "state": {
                "proof_status": "proved",
                "execution_status": "resolved",
                "witness_mode": "strict_v2",
                "root_resolution_eligible": true,
                "root_resolution_outcome": "proof",
                "root_witness_kind": "reduction_proof",
                "root_witness_acceptance_ids": ["acceptance-000001"],
                "root_witness_route_ids": ["route-000001"]
            }
        });
        let summary_dig = compute_canonical_digest(&summary)?;

        let mut boundary_snap = base_snap;
        let ridx_units = crate::review::ReviewSnapshotIndex::build_from_snapshot(&boundary_snap)
            .indexed_record_count;
        let existing_ev_units: usize = boundary_snap
            .events
            .iter()
            .map(|e| 1 + e.changes.len())
            .sum();
        // Projected tx changes: 2 (`native_attempt` + `native_attempt_current`) + 1 (`acc_link`) +
        // 1 (`rt_link`) = 4 -> new delivery event costs `1 + 4 = 5` snapshot-index units.
        let projected_ev_units = 5usize;
        let pad_empty_events =
            MAX_SNAPSHOT_INDEX_SCAN_UNITS - ridx_units - existing_ev_units - projected_ev_units;
        let base_rev = boundary_snap.events.last().map_or(0, |e| e.revision);
        let make_empty_ev = |rev: u64| crate::store::StoreEvent {
            revision: rev,
            request_id: format!("pad-r35-{rev}"),
            operation: "test.nop".into(),
            payload: json!({}),
            changes: Vec::new(),
            result: json!({}),
            digest: "0".repeat(64),
        };
        boundary_snap
            .events
            .extend((1..=pad_empty_events as u64).map(|k| make_empty_ev(base_rev + k)));

        // Exact boundary: pre-publish validation MUST succeed!
        validate_proposed_native_attempt_lifecycle_before_publish(
            &boundary_snap,
            &arts,
            &summary,
            &[(acc_link_key.clone(), acc_link_val.clone())],
            &[],
            &[(rt_link_key.clone(), rt_link_val.clone())],
            2,
        )?;
        // And simulating the exact 4-change commit immediately succeeds under post-commit parent
        // validation (`validate_delivered_native_attempt_full_with_stats`)!
        let mut committed_snap = boundary_snap.clone();
        let commit_rev = base_rev + pad_empty_events as u64 + 1;
        let current_key = compute_canonical_digest(&json!({
            "attack_root": att_root,
            "objective_id": obj_id
        }))?;
        let current_val = json!({
            "attack_root": att_root,
            "objective_id": obj_id,
            "native_attempt_digest": summary_dig,
            "summary_policy_version": 2,
            "recorded_revision": commit_rev
        });
        committed_snap
            .records
            .entry("native_attempt".into())
            .or_default()
            .insert(
                summary_dig.clone(),
                crate::store::StoredRecord {
                    digest: summary_dig.clone(),
                    value: summary.clone(),
                },
            );
        committed_snap
            .records
            .entry("native_attempt_current".into())
            .or_default()
            .insert(
                current_key.clone(),
                crate::store::StoredRecord {
                    digest: compute_canonical_digest(&current_val)?,
                    value: current_val.clone(),
                },
            );
        committed_snap
            .records
            .entry("native_acceptance_review".into())
            .or_default()
            .insert(
                acc_link_key.clone(),
                crate::store::StoredRecord {
                    digest: compute_canonical_digest(&acc_link_val)?,
                    value: acc_link_val.clone(),
                },
            );
        committed_snap
            .records
            .entry("native_route_review".into())
            .or_default()
            .insert(
                rt_link_key.clone(),
                crate::store::StoredRecord {
                    digest: compute_canonical_digest(&rt_link_val)?,
                    value: rt_link_val.clone(),
                },
            );
        committed_snap.events.push(crate::store::StoreEvent {
            revision: commit_rev,
            request_id: format!("native-attempt:{summary_dig}"),
            operation: "native_math.deliver_attempt".into(),
            payload: json!({"digest": summary_dig}),
            changes: vec![
                crate::store::StoreChange {
                    kind: "native_attempt".into(),
                    key: summary_dig.clone(),
                    value: summary.clone(),
                },
                crate::store::StoreChange {
                    kind: "native_attempt_current".into(),
                    key: current_key,
                    value: current_val,
                },
                crate::store::StoreChange {
                    kind: "native_acceptance_review".into(),
                    key: acc_link_key.clone(),
                    value: acc_link_val.clone(),
                },
                crate::store::StoreChange {
                    kind: "native_route_review".into(),
                    key: rt_link_key.clone(),
                    value: rt_link_val.clone(),
                },
            ],
            result: json!({}),
            digest: "1".repeat(64),
        });
        let _ = crate::problem::validate_delivered_native_attempt_full_with_stats(
            &committed_snap,
            Some(&arts),
            Some(&summary_dig),
            &summary,
            None,
        )?;

        // +1 unit beyond exact boundary: pre-publish validation MUST fail closed with
        // `native_attempt_lifecycle_resource_limit`!
        let mut over_snap = boundary_snap;
        over_snap.events.push(make_empty_ev(commit_rev));
        let over_err = validate_proposed_native_attempt_lifecycle_before_publish(
            &over_snap,
            &arts,
            &summary,
            &[(acc_link_key, acc_link_val)],
            &[],
            &[(rt_link_key, rt_link_val)],
            2,
        )
        .err()
        .ok_or("route-only chronology 1 unit over projected snapshot-index budget must fail")?;
        assert!(
            over_err
                .to_string()
                .contains("native_attempt_lifecycle_resource_limit"),
            "expected native_attempt_lifecycle_resource_limit, got: {over_err}"
        );
        Ok(())
    }

    #[test]
    fn round36_p0_1_p1_2_p1_3_causal_route_closure_and_output_correction_controls()
    -> Result<(), Box<dyn std::error::Error>> {
        let td = tempfile::tempdir()?;
        let ws = td.path().join("ws-r36");
        let stmt = "Round 36 causal route binding, closure route-adverse lifecycle, and output correction chronology theorem.";
        let mut ws_rev = crate::problem::init_problem_workspace(
            &ws,
            json!({
                "slug": "r36-unit",
                "area": "math.CO",
                "field": "Combinatorics",
                "authors": ["author-1"],
                "statement": stmt,
                "review_protocol": "exactory-problem-review-v7"
            }),
            0,
            "init-r36",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        ws_rev = crate::problem::record_problem_statement(
            &ws,
            json!({
                "id": "stmt-1",
                "title": "Round 36 theorem",
                "area": "math.CO",
                "statement": stmt,
                "resolution_criteria": "Prove the stated mathematical property rigorously or construct an explicit counterexample.",
                "neighbours": [],
                "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
            }),
            ws_rev,
            "stmt-r36",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        ws_rev = crate::review::register_review_route(
            &ws,
            json!({
                "id": "route-openai",
                "adapter": "openai_responses_v1",
                "model": "gpt-6.3-astra",
                "endpoint": "https://api.openai.com/v1/responses",
                "configuration": {}
            }),
            ws_rev,
            "reg-r36",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        ws_rev = crate::review::set_review_budget(
            &ws,
            Some(4096),
            "r36 budget",
            ws_rev,
            "bud-r36",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        ws_rev = crate::review::record_route_probe(
            &ws,
            json!({
                "id": "probe-r36",
                "route_id": "route-openai",
                "status": "completed",
                "allowed_control": "allow-r36",
                "evidence_control": "evid-r36",
                "observed_text": "allow-r36 evid-r36",
                "excluded_sources_checked": crate::review::EXCLUDED_SOURCES,
                "excluded_controls": [],
                "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                "context_evidence": {
                    "input_verified": true,
                    "context_provenance": "harness_constructed_http_wire",
                    "excluded_sources": crate::review::EXCLUDED_SOURCES,
                    "tool_calls_count": 0,
                    "compaction_detected": false,
                    "canary_clean": true,
                    "email_leak_clean": true,
                    "isolation_assurance_tier": "harness_constructed_http_wire"
                }
            }),
            ws_rev,
            "probe-r36",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;

        let store = crate::store::ResearchStore::open(&ws, false)?;
        let arts = store.build_artifact_store();
        let obj_id = "objective-000001";
        let att_root = "/tmp/att-r36";
        let claim = json!({
            "statement": stmt,
            "quantifiers": [],
            "assumption_ids": [],
            "proof_policy": "reviewed",
            "scope": {"kind": "named", "name": "r36-root"}
        });
        let lemma_claim = json!({
            "statement": "Round 36 auxiliary lemma.",
            "quantifiers": [],
            "assumption_ids": [],
            "proof_policy": "reviewed",
            "scope": {"kind": "named", "name": "r36-lemma"}
        });
        let contract = json!({
            "objective_id": obj_id,
            "original_claim": claim,
            "assumption_ids": [],
            "root_obligation": "obligation-000001",
            "requested_outcome": "proof",
            "proof_policy": "reviewed",
            "required_deliverables": ["proof.tex"]
        });
        let cdig = compute_canonical_digest(&contract)?;
        let root_cid = compute_claim_identity(&claim)?;
        let lemma_cid = compute_claim_identity(&lemma_claim)?;
        let ctx_ev = json!({
            "input_verified": true,
            "context_provenance": "harness_constructed_http_wire",
            "excluded_sources": crate::review::EXCLUDED_SOURCES,
            "tool_calls_count": 0,
            "compaction_detected": false,
            "canary_clean": true,
            "email_leak_clean": true,
            "isolation_assurance_tier": "harness_constructed_http_wire"
        });

        let route_rec = json!({
            "id": "route-000001",
            "conclusion": "obligation-000001",
            "premises": ["obligation-000002"],
            "classification": "analytical",
            "status": "proposed"
        });
        let (rt_sha, rt_pkt) = build_canonical_route_review_packet_and_digest(
            obj_id,
            &cdig,
            "route-000001",
            &route_rec,
            |oid| match oid {
                "obligation-000001" => Ok(Some(root_cid.clone())),
                "obligation-000002" => Ok(Some(lemma_cid.clone())),
                _ => Ok(None),
            },
        )?;

        let make_non_red_ckpt =
            |ckpt_id: &str,
             outcome: &str|
             -> Result<(Value, String, String), Box<dyn std::error::Error>> {
                let ck = json!({
                    "id": ckpt_id,
                    "kind": "proof",
                    "outcome": outcome,
                    "classification": "analytical",
                    "obligation_id": "obligation-000001",
                    "claim": claim,
                    "claim_identity": root_cid,
                    "standard": "reviewed",
                    "dependency_ids": [],
                    "evidence_digests": [],
                    "result_candidate": {
                        "kind": "proof",
                        "outcome": outcome,
                        "classification": "analytical",
                        "obligation_id": "obligation-000001",
                        "claim": claim,
                        "claim_identity": root_cid,
                        "standard": "reviewed",
                        "dependency_ids": [],
                        "evidence_digests": []
                    }
                });
                let sha = compute_canonical_digest(&ck)?;
                let cand = compute_canonical_digest(&ck["result_candidate"])?;
                Ok((ck, sha, cand))
            };
        let (pf_ck_pkt, pf_ck_sha, pf_cand_dig) = make_non_red_ckpt("checkpoint-000001", "proof")?;
        let (ce_ck_pkt, ce_ck_sha, ce_cand_dig) =
            make_non_red_ckpt("checkpoint-000002", "counterexample")?;
        let red_ck_pkt = json!({
            "id": "checkpoint-000003",
            "kind": "reduction",
            "outcome": "reduction",
            "classification": "analytical",
            "obligation_id": "obligation-000001",
            "route_id": "route-000001",
            "claim": claim,
            "claim_identity": root_cid,
            "standard": "reviewed",
            "dependency_ids": [],
            "evidence_digests": [],
            "result_candidate": {
                "kind": "reduction",
                "outcome": "reduction",
                "classification": "analytical",
                "obligation_id": "obligation-000001",
                "route_id": "route-000001",
                "premise_obligation_ids": ["obligation-000002"],
                "route_implication_digest": rt_sha,
                "claim": claim,
                "claim_identity": root_cid,
                "standard": "reviewed",
                "dependency_ids": [],
                "evidence_digests": []
            }
        });
        let red_ck_sha = compute_canonical_digest(&red_ck_pkt)?;
        let cls_pkt = json!({
            "objective_id": obj_id,
            "contract_digest": cdig,
            "target_id": obj_id,
            "root_obligation": "obligation-000001",
            "outcome": "proof",
            "acceptance_ids": ["acceptance-000001"]
        });
        let cls_sha = compute_canonical_digest(&cls_pkt)?;

        let record_strict = |ws_rev: &mut u64,
                             asg_id: &str,
                             run_id: &str,
                             reviewer_id: &str,
                             target_id: &str,
                             pkt: &Value,
                             pkt_sha: &str,
                             is_ckpt: bool,
                             decision: &str,
                             blocking: Vec<&str>|
         -> Result<String, Box<dyn std::error::Error>> {
            let mut out_doc = json!({
                "objective_id": obj_id,
                "contract_digest": cdig,
                "target_id": target_id,
                "packet_sha256": pkt_sha,
                "reviewer_id": reviewer_id,
                "decision": decision,
                "classification": "analytical",
                "blocking_objections": blocking,
                "findings": {"openness": {"outcome": "supported_open"}}
            });
            let mut ctx = json!({
                "objective_id": obj_id,
                "contract_digest": cdig,
                "target_id": target_id,
                "packet_sha256": pkt_sha,
                "native_packet": pkt
            });
            if is_ckpt {
                out_doc["checkpoint_sha256"] = json!(pkt_sha);
                ctx["checkpoint_sha256"] = json!(pkt_sha);
            }
            let out_ref = arts.put_bytes(
                crate::store::encode_canonical_json(&out_doc)?.as_bytes(),
                "application/json",
            )?;
            let out_sha = out_ref.sha256.clone();
            *ws_rev = crate::review::create_review_assignment(
                &ws,
                json!({
                    "id": asg_id,
                    "dossier_id": target_id,
                    "role": "native_math",
                    "route_id": "route-openai",
                    "reviewer_id": reviewer_id,
                    "author_id": "author-1",
                    "context": ctx
                }),
                *ws_rev,
                &format!("ca-{asg_id}"),
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
            *ws_rev = crate::review::record_review_run(
                &ws,
                json!({
                    "id": run_id,
                    "assignment_id": asg_id,
                    "route_id": "route-openai",
                    "status": "completed",
                    "output": out_ref,
                    "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                    "context_evidence": ctx_ev
                }),
                *ws_rev,
                &format!("rr-{asg_id}"),
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
            Ok(out_sha)
        };

        // T1 approvals for proof, counterexample, reduction, route, and closure.
        let pf_out_dig = record_strict(
            &mut ws_rev,
            "asg-pf-t1",
            "run-pf-t1",
            "rev-pf-t1",
            "checkpoint-000001",
            &pf_ck_pkt,
            &pf_ck_sha,
            true,
            "approve",
            vec![],
        )?;
        let ce_out_dig = record_strict(
            &mut ws_rev,
            "asg-ce-t1",
            "run-ce-t1",
            "rev-ce-t1",
            "checkpoint-000002",
            &ce_ck_pkt,
            &ce_ck_sha,
            true,
            "approve",
            vec![],
        )?;
        let _red_t1_out = record_strict(
            &mut ws_rev,
            "asg-red-t1",
            "run-red-t1",
            "rev-red-t1",
            "checkpoint-000003",
            &red_ck_pkt,
            &red_ck_sha,
            true,
            "approve",
            vec![],
        )?;
        let _rt_t1_out = record_strict(
            &mut ws_rev,
            "asg-rt-t1",
            "run-rt-t1",
            "rev-rt-t1",
            "route-000001",
            &rt_pkt,
            &rt_sha,
            false,
            "approve",
            vec![],
        )?;
        let _cls_t1_out = record_strict(
            &mut ws_rev,
            "asg-cls-t1",
            "run-cls-t1",
            "rev-cls-t1",
            obj_id,
            &cls_pkt,
            &cls_sha,
            false,
            "approve",
            vec![],
        )?;

        // T2 adverse review on `route-000001`.
        let rt_adv_out_dig = record_strict(
            &mut ws_rev,
            "asg-rt-t2-adv",
            "run-rt-t2-adv",
            "rev-rt-t2-adv",
            "route-000001",
            &rt_pkt,
            &rt_sha,
            false,
            "reject",
            vec!["route implication defect T2"],
        )?;

        // T3 genuinely newer replacement reduction approval (> T2).
        let _red_t3_out = record_strict(
            &mut ws_rev,
            "asg-red-t3",
            "run-red-t3",
            "rev-red-t3",
            "checkpoint-000003",
            &red_ck_pkt,
            &red_ck_sha,
            true,
            "approve",
            vec![],
        )?;
        let snap_after_t3 = store.load_snapshot()?;

        // ---- Control #1 (Round 35 P0-1): Authenticated non-reduction proof AND counterexample
        //      MUST refuse an unrelated `route_adverse_review_supersession` lifecycle association,
        //      including when checkpoint-only or acceptance `route_id` metadata is planted! ----
        for (label, outcome, ckpt_id, ck_pkt, ck_sha, cand_dig, asg_id, run_id, rev_id, out_dig) in [
            (
                "proof",
                "proof",
                "checkpoint-000001",
                &pf_ck_pkt,
                &pf_ck_sha,
                &pf_cand_dig,
                "asg-pf-t1",
                "run-pf-t1",
                "rev-pf-t1",
                &pf_out_dig,
            ),
            (
                "counterexample",
                "counterexample",
                "checkpoint-000002",
                &ce_ck_pkt,
                &ce_ck_sha,
                &ce_cand_dig,
                "asg-ce-t1",
                "run-ce-t1",
                "rev-ce-t1",
                &ce_out_dig,
            ),
        ] {
            for plant_mode in ["plain", "checkpoint_only_route_id", "acceptance_route_id"] {
                let mut ck_entry = ck_pkt.clone();
                ck_entry["checkpoint_sha256"] = json!(ck_sha);
                ck_entry["result_candidate_digest"] = json!(cand_dig);
                if plant_mode == "checkpoint_only_route_id" {
                    ck_entry["route_id"] = json!("route-000001");
                }
                let mut acc_entry = json!({
                    "id": "acceptance-000001",
                    "checkpoint_id": ckpt_id,
                    "obligation_id": "obligation-000001",
                    "outcome": outcome,
                    "classification": "analytical",
                    "standard": "reviewed",
                    "status": "superseded",
                    "claims_openness": true,
                    "evidence_digests": [],
                    "dependency_ids": [],
                    "claim_identity": root_cid,
                    "checkpoint_sha256": ck_sha,
                    "result_candidate_digest": cand_dig,
                    "acceptance_policy_version": 2,
                    "witness_eligible": false,
                    "review_id": "review-000001",
                    "review_assignment_id": asg_id,
                    "attestation_invocation_id": run_id,
                    "attestation_output_digest": out_dig
                });
                if plant_mode == "acceptance_route_id" {
                    acc_entry["route_id"] = json!("route-000001");
                }
                let deliv_dig = compute_delivered_acceptance_canonical_digest(&acc_entry)?;
                let as_acc_dig =
                    crate::math_search::compute_delivered_acceptance_as_accepted_digest(
                        &acc_entry,
                    )?;
                let link_key = compute_canonical_digest(&json!({
                    "attack_root": att_root,
                    "objective_id": obj_id,
                    "acceptance_digest": as_acc_dig
                }))?;
                let link_val = json!({
                    "attack_root": att_root,
                    "objective_id": obj_id,
                    "acceptance_digest": as_acc_dig,
                    "delivered_acceptance_digest": as_acc_dig,
                    "acceptance_id": "acceptance-000001",
                    "checkpoint_id": ckpt_id,
                    "evidence_digests": [],
                    "review": {
                        "assignment_id": asg_id,
                        "invocation_id": run_id,
                        "output_digest": out_dig,
                        "reviewer_id": rev_id,
                        "checkpoint_sha256": ck_sha,
                        "contract_digest": cdig,
                        "strict_envelope": true,
                        "acceptance_policy_version": 2,
                        "summary_policy_version": 2
                    }
                });
                let lc_key = compute_canonical_digest(&json!({
                    "attack_root": att_root,
                    "objective_id": obj_id,
                    "acceptance_id": "acceptance-000001",
                    "delivered_acceptance_digest": deliv_dig
                }))?;
                let lc_val = json!({
                    "attack_root": att_root,
                    "objective_id": obj_id,
                    "acceptance_id": "acceptance-000001",
                    "status": "superseded",
                    "delivered_acceptance_digest": deliv_dig,
                    "reason": "route_adverse_review_supersession",
                    "adverse_review": {
                        "assignment_id": "asg-rt-t2-adv",
                        "invocation_id": "run-rt-t2-adv",
                        "output_digest": rt_adv_out_dig,
                        "reviewer_id": "rev-rt-t2-adv",
                        "decision": "reject",
                        "blocking_objections": ["route implication defect T2"],
                        "route_id": "route-000001",
                        "packet_sha256": rt_sha,
                        "contract_digest": cdig,
                        "strict_envelope": true
                    }
                });
                let summary = json!({
                    "summary_policy_version": 2,
                    "attack_root": att_root,
                    "objective_id": obj_id,
                    "contract": contract,
                    "obligations": [
                        {"id": "obligation-000001", "claim": claim, "proof_policy": "reviewed", "status": "open"},
                        {"id": "obligation-000002", "claim": lemma_claim, "proof_policy": "reviewed", "status": "open"}
                    ],
                    "checkpoints": [ck_entry],
                    "acceptances": [acc_entry],
                    "routes": [route_rec],
                    "state": {
                        "proof_status": "open",
                        "execution_status": "active",
                        "witness_mode": "strict_v2",
                        "root_resolution_eligible": false,
                        "root_resolution_outcome": null,
                        "root_witness_kind": null,
                        "root_witness_acceptance_ids": [],
                        "root_witness_route_ids": []
                    }
                });
                let err = validate_proposed_native_attempt_lifecycle_before_publish(
                    &snap_after_t3,
                    &arts,
                    &summary,
                    &[(link_key, link_val)],
                    &[(lc_key, lc_val)],
                    &[],
                    2,
                )
                .err()
                .ok_or_else(|| {
                    format!(
                        "non-reduction {label} ({plant_mode}) must refuse route_adverse_review_supersession"
                    )
                })?;
                let msg = err.to_string();
                if plant_mode == "plain" {
                    assert!(
                        msg.contains("not causally linked to acceptance"),
                        "{label} ({plant_mode}): expected causal-link refusal, got: {msg}"
                    );
                } else {
                    assert!(
                        msg.contains("cannot carry route_id metadata")
                            || msg.contains("native_review_subject_mismatch"),
                        "{label} ({plant_mode}): expected route_id rejection on non-reduction, got: {msg}"
                    );
                }
            }
        }

        // ---- Controls #4 & #5 (Round 35 P1-2): Closure delivery MUST enforce a destination
        //      `route_adverse_review_supersession` lifecycle against distinct replacement
        //      acceptances (including when the original adverse assignment is no longer ready),
        //      while still permitting a genuinely newer replacement approval! ----
        let dest_route_adv_lc = json!({
            "attack_root": att_root,
            "objective_id": obj_id,
            "acceptance_id": "acceptance-000001",
            "status": "superseded",
            "delivered_acceptance_digest": "a".repeat(64),
            "reason": "route_adverse_review_supersession",
            "adverse_review": {
                "assignment_id": "asg-rt-t2-adv",
                "invocation_id": "run-rt-t2-adv",
                "output_digest": rt_adv_out_dig,
                "reviewer_id": "rev-rt-t2-adv",
                "decision": "reject",
                "blocking_objections": ["route implication defect T2"],
                "route_id": "route-000001",
                "packet_sha256": rt_sha,
                "contract_digest": cdig,
                "strict_envelope": true
            }
        });
        let mut snap_with_dest_rt_lc = snap_after_t3.clone();
        snap_with_dest_rt_lc
            .records
            .entry("native_acceptance_lifecycle".into())
            .or_default()
            .insert(
                "lc-rt-adv-r36".into(),
                crate::store::StoredRecord {
                    digest: compute_canonical_digest(&dest_route_adv_lc)?,
                    value: dest_route_adv_lc,
                },
            );
        let scoped_rep_ids: BTreeSet<String> =
            ["acceptance-000002".to_string()].into_iter().collect();
        let rep_ckpts: BTreeMap<String, String> = [(
            "acceptance-000002".to_string(),
            "checkpoint-000003".to_string(),
        )]
        .into_iter()
        .collect();
        let rep_ck_shas: BTreeMap<String, String> =
            [("acceptance-000002".to_string(), red_ck_sha.clone())]
                .into_iter()
                .collect();
        let scoped_routes: BTreeSet<String> = ["route-000001".to_string()].into_iter().collect();
        let acc_routes: BTreeMap<String, String> =
            [("acceptance-000002".to_string(), "route-000001".to_string())]
                .into_iter()
                .collect();

        // 4a: Original adverse assignment is NO LONGER READY (contaminated -> live chronology skips
        //     it!) -> closure validation MUST fail closed on the destination route-adverse lifecycle!
        {
            let mut snap_unready = snap_with_dest_rt_lc.clone();
            let contam_ev = json!({
                "id": "ce-contam-r36",
                "assignment_id": "asg-rt-t2-adv",
                "route_id": "route-openai",
                "kind": "contamination",
                "reason": "later contamination",
                "recorded_revision": 999
            });
            snap_unready
                .records
                .entry("review_context_event".into())
                .or_default()
                .insert(
                    "ce-contam-r36".into(),
                    crate::store::StoredRecord {
                        digest: compute_canonical_digest(&contam_ev)?,
                        value: contam_ev,
                    },
                );
            let ridx_unready =
                crate::review::ReviewSnapshotIndex::build_from_snapshot(&snap_unready);
            let (st_unready, _) =
                crate::review::assess_assignment_state_indexed(&ridx_unready, "asg-rt-t2-adv")?;
            assert_eq!(st_unready["ready"], json!(false));
            let old_acc_invs: BTreeMap<String, String> =
                [("acceptance-000002".to_string(), "run-red-t1".to_string())]
                    .into_iter()
                    .collect();
            let old_rt_invs: BTreeMap<String, String> =
                [("route-000001".to_string(), "run-red-t1".to_string())]
                    .into_iter()
                    .collect();
            let unready_err = validate_closure_acceptances_against_destination_lifecycles(
                &ClosureLifecycleCheckRequest {
                    dest_snap: &snap_unready,
                    artifacts: &arts,
                    shared_review_index: Some(&ridx_unready),
                    att_root,
                    obj_id,
                    contract_digest: &cdig,
                    scoped_acceptance_ids: &scoped_rep_ids,
                    acc_ckpt_by_id: &rep_ckpts,
                    acc_ckpt_sha_by_id: &rep_ck_shas,
                    verified_acc_inv_by_id: &old_acc_invs,
                    scoped_route_ids: &scoped_routes,
                    acc_route_by_id: &acc_routes,
                    route_approval_inv_by_id: &old_rt_invs,
                },
                None,
            )
            .err()
            .ok_or(
                "unready destination route-adverse assignment must fail closed in closure check",
            )?;
            assert!(
                unready_err
                    .to_string()
                    .contains("native_attempt_acceptance_status_unauthenticated"),
                "expected unauthenticated refusal for unready route-adverse lifecycle, got: {unready_err}"
            );
        }
        // 4b: Original adverse assignment IS ready -> distinct older replacement acceptance (`run-red-t1`
        //     predating T2) MUST fail closed with `native_closure_superseded_acceptance`!
        {
            let ridx_dest =
                crate::review::ReviewSnapshotIndex::build_from_snapshot(&snap_with_dest_rt_lc);
            let old_acc_invs: BTreeMap<String, String> =
                [("acceptance-000002".to_string(), "run-red-t1".to_string())]
                    .into_iter()
                    .collect();
            let old_rt_invs: BTreeMap<String, String> =
                [("route-000001".to_string(), "run-red-t1".to_string())]
                    .into_iter()
                    .collect();
            let older_err = validate_closure_acceptances_against_destination_lifecycles(
                &ClosureLifecycleCheckRequest {
                    dest_snap: &snap_with_dest_rt_lc,
                    artifacts: &arts,
                    shared_review_index: Some(&ridx_dest),
                    att_root,
                    obj_id,
                    contract_digest: &cdig,
                    scoped_acceptance_ids: &scoped_rep_ids,
                    acc_ckpt_by_id: &rep_ckpts,
                    acc_ckpt_sha_by_id: &rep_ck_shas,
                    verified_acc_inv_by_id: &old_acc_invs,
                    scoped_route_ids: &scoped_routes,
                    acc_route_by_id: &acc_routes,
                    route_approval_inv_by_id: &old_rt_invs,
                },
                None,
            )
            .err()
            .ok_or("distinct replacement acceptance predating destination route-adverse lifecycle must fail")?;
            assert!(
                older_err
                    .to_string()
                    .contains("native_closure_superseded_acceptance"),
                "expected native_closure_superseded_acceptance, got: {older_err}"
            );
            // 5: Genuinely newer replacement approval (`run-red-t3` > T2) MUST succeed!
            let new_acc_invs: BTreeMap<String, String> =
                [("acceptance-000002".to_string(), "run-red-t3".to_string())]
                    .into_iter()
                    .collect();
            let new_rt_invs: BTreeMap<String, String> =
                [("route-000001".to_string(), "run-red-t3".to_string())]
                    .into_iter()
                    .collect();
            validate_closure_acceptances_against_destination_lifecycles(
                &ClosureLifecycleCheckRequest {
                    dest_snap: &snap_with_dest_rt_lc,
                    artifacts: &arts,
                    shared_review_index: Some(&ridx_dest),
                    att_root,
                    obj_id,
                    contract_digest: &cdig,
                    scoped_acceptance_ids: &scoped_rep_ids,
                    acc_ckpt_by_id: &rep_ckpts,
                    acc_ckpt_sha_by_id: &rep_ck_shas,
                    verified_acc_inv_by_id: &new_acc_invs,
                    scoped_route_ids: &scoped_routes,
                    acc_route_by_id: &acc_routes,
                    route_approval_inv_by_id: &new_rt_invs,
                },
                None,
            )?;
        }

        // ---- Control #6 (Round 35 P1-3): A selected instrumented `review_output_correction`
        //      carrying a matching adverse decision MUST be authenticated and enforced across
        //      checkpoint, route, AND objective-closure chronology (while genuinely newer
        //      post-correction approvals pass)! ----
        let record_adverse_correction = |ws_rev: &mut u64,
                                         asg_id: &str,
                                         refused_run_id: &str,
                                         cor_id: &str,
                                         reviewer_id: &str,
                                         target_id: &str,
                                         pkt: &Value,
                                         pkt_sha: &str,
                                         is_ckpt: bool|
         -> Result<(), Box<dyn std::error::Error>> {
            let bad_out = arts.put_bytes(b"malformed initial review output", "text/plain")?;
            let mut adv_doc = json!({
                "objective_id": obj_id,
                "contract_digest": cdig,
                "target_id": target_id,
                "packet_sha256": pkt_sha,
                "reviewer_id": reviewer_id,
                "decision": "reject",
                "classification": "analytical",
                "blocking_objections": [format!("adverse output correction on {target_id}")],
                "findings": {"openness": {"outcome": "supported_open"}}
            });
            let mut ctx = json!({
                "objective_id": obj_id,
                "contract_digest": cdig,
                "target_id": target_id,
                "packet_sha256": pkt_sha,
                "native_packet": pkt
            });
            if is_ckpt {
                adv_doc["checkpoint_sha256"] = json!(pkt_sha);
                ctx["checkpoint_sha256"] = json!(pkt_sha);
            }
            let adv_out = arts.put_bytes(
                crate::store::encode_canonical_json(&adv_doc)?.as_bytes(),
                "application/json",
            )?;
            *ws_rev = crate::review::create_review_assignment(
                &ws,
                json!({
                    "id": asg_id,
                    "dossier_id": target_id,
                    "role": "native_math",
                    "route_id": "route-openai",
                    "reviewer_id": reviewer_id,
                    "author_id": "author-1",
                    "context": ctx
                }),
                *ws_rev,
                &format!("ca-{asg_id}"),
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
            *ws_rev = crate::review::record_review_run(
                &ws,
                json!({
                    "id": refused_run_id,
                    "assignment_id": asg_id,
                    "route_id": "route-openai",
                    "status": "completed",
                    "output": bad_out,
                    "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                    "context_evidence": ctx_ev
                }),
                *ws_rev,
                &format!("rr-{refused_run_id}"),
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
            *ws_rev = crate::review::record_output_refusal(
                &ws,
                json!({
                    "id": format!("ref-{refused_run_id}"),
                    "assignment_id": asg_id,
                    "attempt_id": refused_run_id,
                    "code": "invalid_json",
                    "check": "review.shape",
                    "details": "initial attempt was malformed"
                }),
                *ws_rev,
                &format!("ref-{refused_run_id}"),
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
            *ws_rev = crate::review::record_output_correction(
                &ws,
                json!({
                    "id": cor_id,
                    "assignment_id": asg_id,
                    "route_id": "route-openai",
                    "output": adv_out,
                    "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                    "context_evidence": ctx_ev
                }),
                *ws_rev,
                &format!("cor-{cor_id}"),
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
            Ok(())
        };

        record_adverse_correction(
            &mut ws_rev,
            "asg-cor-ck",
            "run-cor-ck-bad",
            "cor-ck-adv",
            "rev-cor-ck",
            "checkpoint-000001",
            &pf_ck_pkt,
            &pf_ck_sha,
            true,
        )?;
        record_adverse_correction(
            &mut ws_rev,
            "asg-cor-rt",
            "run-cor-rt-bad",
            "cor-rt-adv",
            "rev-cor-rt",
            "route-000001",
            &rt_pkt,
            &rt_sha,
            false,
        )?;
        record_adverse_correction(
            &mut ws_rev,
            "asg-cor-cls",
            "run-cor-cls-bad",
            "cor-cls-adv",
            "rev-cor-cls",
            obj_id,
            &cls_pkt,
            &cls_sha,
            false,
        )?;
        // Record genuinely newer post-correction approvals (T4 > correction revisions).
        let _ = record_strict(
            &mut ws_rev,
            "asg-pf-t4",
            "run-pf-t4",
            "rev-pf-t4",
            "checkpoint-000001",
            &pf_ck_pkt,
            &pf_ck_sha,
            true,
            "approve",
            vec![],
        )?;
        let _ = record_strict(
            &mut ws_rev,
            "asg-rt-t4",
            "run-rt-t4",
            "rev-rt-t4",
            "route-000001",
            &rt_pkt,
            &rt_sha,
            false,
            "approve",
            vec![],
        )?;
        let _ = record_strict(
            &mut ws_rev,
            "asg-cls-t4",
            "run-cls-t4",
            "rev-cls-t4",
            obj_id,
            &cls_pkt,
            &cls_sha,
            false,
            "approve",
            vec![],
        )?;

        let snap_cor = store.load_snapshot()?;
        let ridx_cor = crate::review::ReviewSnapshotIndex::build_from_snapshot(&snap_cor);
        let mut memo_cor = PinnedChronologyMemo::new();

        // Confirm `assess_assignment_state_indexed` preserves `attempt_record_kind == "review_output_correction"`.
        let (st_cor_ck, _) =
            crate::review::assess_assignment_state_indexed(&ridx_cor, "asg-cor-ck")?;
        assert_eq!(st_cor_ck["ready"], json!(true));
        assert_eq!(
            st_cor_ck["attempt_record_kind"],
            json!("review_output_correction")
        );

        // 6a. Checkpoint chronology catches adverse output correction `asg-cor-ck`!
        let ck_cor_err = verify_checkpoint_approval_postdates_store_adverse_reviews_cached(
            &CheckpointChronologyCheckRequest {
                snap: &snap_cor,
                artifacts: &arts,
                review_index: &ridx_cor,
                obj_id,
                contract_digest: &cdig,
                ckpt_id: "checkpoint-000001",
                ckpt_sha: &pf_ck_sha,
                approving_inv_id: "run-pf-t1",
                context_label: "r36-cor-ck",
                err_prefix: "test_r36_p13_ck",
            },
            &mut memo_cor,
        )
        .err()
        .ok_or("adverse output correction on checkpoint must refuse earlier T1 approval")?;
        assert!(
            ck_cor_err.to_string().contains("asg-cor-ck"),
            "expected checkpoint chronology to cite 'asg-cor-ck', got: {ck_cor_err}"
        );
        verify_checkpoint_approval_postdates_store_adverse_reviews_cached(
            &CheckpointChronologyCheckRequest {
                snap: &snap_cor,
                artifacts: &arts,
                review_index: &ridx_cor,
                obj_id,
                contract_digest: &cdig,
                ckpt_id: "checkpoint-000001",
                ckpt_sha: &pf_ck_sha,
                approving_inv_id: "run-pf-t4",
                context_label: "r36-cor-ck-t4",
                err_prefix: "test_r36_p13_ck_ok",
            },
            &mut memo_cor,
        )?;

        // 6b. Route chronology catches adverse output correction `asg-cor-rt`!
        let rt_cor_err = verify_target_result_approval_postdates_store_adverse_reviews_cached(
            &TargetResultChronologyCheckRequest {
                snap: &snap_cor,
                artifacts: &arts,
                review_index: &ridx_cor,
                obj_id,
                contract_digest: &cdig,
                target_id: "route-000001",
                packet_sha256: &rt_sha,
                approving_assignment_id: "asg-rt-t1",
                approving_inv_id: "run-rt-t1",
                context_label: "r36-cor-rt",
                err_prefix: "test_r36_p13_rt",
            },
            &mut memo_cor,
        )
        .err()
        .ok_or("adverse output correction on route must refuse earlier T1 approval")?;
        assert!(
            rt_cor_err.to_string().contains("asg-cor-rt"),
            "expected route chronology to cite 'asg-cor-rt', got: {rt_cor_err}"
        );
        verify_target_result_approval_postdates_store_adverse_reviews_cached(
            &TargetResultChronologyCheckRequest {
                snap: &snap_cor,
                artifacts: &arts,
                review_index: &ridx_cor,
                obj_id,
                contract_digest: &cdig,
                target_id: "route-000001",
                packet_sha256: &rt_sha,
                approving_assignment_id: "asg-rt-t4",
                approving_inv_id: "run-rt-t4",
                context_label: "r36-cor-rt-t4",
                err_prefix: "test_r36_p13_rt_ok",
            },
            &mut memo_cor,
        )?;

        // 6c. Objective-closure chronology catches adverse output correction `asg-cor-cls`!
        let cls_cor_err = verify_target_result_approval_postdates_store_adverse_reviews_cached(
            &TargetResultChronologyCheckRequest {
                snap: &snap_cor,
                artifacts: &arts,
                review_index: &ridx_cor,
                obj_id,
                contract_digest: &cdig,
                target_id: obj_id,
                packet_sha256: &cls_sha,
                approving_assignment_id: "asg-cls-t1",
                approving_inv_id: "run-cls-t1",
                context_label: "r36-cor-cls",
                err_prefix: "test_r36_p13_cls",
            },
            &mut memo_cor,
        )
        .err()
        .ok_or("adverse output correction on objective closure must refuse earlier T1 approval")?;
        assert!(
            cls_cor_err.to_string().contains("asg-cor-cls"),
            "expected closure chronology to cite 'asg-cor-cls', got: {cls_cor_err}"
        );
        verify_target_result_approval_postdates_store_adverse_reviews_cached(
            &TargetResultChronologyCheckRequest {
                snap: &snap_cor,
                artifacts: &arts,
                review_index: &ridx_cor,
                obj_id,
                contract_digest: &cdig,
                target_id: obj_id,
                packet_sha256: &cls_sha,
                approving_assignment_id: "asg-cls-t4",
                approving_inv_id: "run-cls-t4",
                context_label: "r36-cor-cls-t4",
                err_prefix: "test_r36_p13_cls_ok",
            },
            &mut memo_cor,
        )?;
        Ok(())
    }
}
