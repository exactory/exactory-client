use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::error::{CoreError, CoreResult};
use crate::problem::{
    compute_candidate_set_digest, compute_statement_digest, find_active_problem_value,
    find_current_candidates, find_current_statement, validate_problem_evidence_entries,
};
use crate::problem_v7::PROBLEM_REVIEW_PROTOCOL_V7;
use crate::review::{
    PROBLEM_REVIEW_PROTOCOL, PROBLEM_REVIEW_PROTOCOL_V6, assess_assignment_state,
    compute_carry_set_digest, normalize_actor_id, put_immutable_record,
};
use crate::store::{
    ArtifactStore, ResearchStore, StoreEvent, StoreSnapshot, compute_canonical_digest,
    validate_sha256_hex,
};

pub const PROBLEM_REVIEW_PROTOCOL_V8: &str = "exactory-problem-review-v8";
pub const ADMISSION_PROJECTION_SCHEMA_V1: &str = "exactory-problem-admission-projection-v1";
pub const PROBLEM_LINEAGE_PROTOCOL_V1: &str = "exactory-problem-lineage-v1";
pub const PROBLEM_CLAIM_CORRECTION_PROTOCOL_V1: &str = "exactory-problem-claim-correction-v1";
pub const TERMINAL_OUTCOME_CLOSED_NO_OPEN_PROBLEM: &str = "closed_without_open_problem";

pub const PROBLEM_CHECKS_V8: &[&str] = &[
    "problem_statement",
    "problem_openness",
    "problem_value",
    "problem_citations",
    "stop",
    "problem_auxiliary_claims",
    "problem_formulation_value",
];

pub const RUBRIC_CONTRACTS_V8: &[&str] = &[
    "accounts",
    "areas",
    "replacement",
    "changes_if_resolved",
    "auxiliary_claims",
    "scarcity",
    "classical_contrast",
    "formulation_choices",
    "gain_accounting",
    "non_posting_alternatives",
    "lineage",
];

pub const SLATE_BLINDED_V8_CANDIDATE_FIELDS: &[&str] = &[
    "non_posting_alternatives",
    "formulation_choices",
    "gain_accounting",
    "comparative_priority",
    "absence_of_substantive_alternative_reason",
];

pub const NON_POSTING_ALTERNATIVE_KINDS: &[&str] = &[
    "direct_pursuit",
    "cleaner_formulation",
    "ordinary_specialist_followup",
    "different_consequential_problem",
    "consolidation",
    "terminate_no_post",
];

pub const TERMINATION_REASONS: &[&str] = &[
    "resolved",
    "refuted",
    "synthesized",
    "rejected",
    "resource_exhausted",
];

pub const POST_FACT_EFFECTS: &[&str] = &[
    "calibration_note",
    "factual_correction",
    "prior_work_found",
    "counterexample_found",
    "solved",
];

const MAX_FORMULATION_VALUE_GRADE: u64 = 3;

#[must_use]
pub fn is_problem_review_v8(protocol: Option<&str>) -> bool {
    matches!(protocol, Some(PROBLEM_REVIEW_PROTOCOL_V8))
}

#[must_use]
pub fn has_problem_review_v7_contracts(protocol: Option<&str>) -> bool {
    matches!(
        protocol,
        Some(PROBLEM_REVIEW_PROTOCOL_V7 | PROBLEM_REVIEW_PROTOCOL_V8)
    )
}

#[must_use]
pub fn is_problem_review_v6_or_later_protocol(protocol: Option<&str>) -> bool {
    matches!(
        protocol,
        Some(PROBLEM_REVIEW_PROTOCOL_V6 | PROBLEM_REVIEW_PROTOCOL_V7 | PROBLEM_REVIEW_PROTOCOL_V8)
    )
}

#[must_use]
pub fn is_supported_problem_review_protocol(protocol: &str) -> bool {
    matches!(
        protocol,
        PROBLEM_REVIEW_PROTOCOL
            | PROBLEM_REVIEW_PROTOCOL_V6
            | PROBLEM_REVIEW_PROTOCOL_V7
            | PROBLEM_REVIEW_PROTOCOL_V8
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FormulationComponent {
    Definition,
    Object,
    Parameterization,
    Normalization,
    JointHypothesis,
    Quantifier,
    ConstantOrExponent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FormulationChoiceClassification {
    Forced,
    Conventional,
    SubstantiveDiscretionary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormulationChoice {
    pub choice_id: String,
    pub component: FormulationComponent,
    pub target_refs: Vec<String>,
    pub description: String,
    pub classification: FormulationChoiceClassification,
    pub justification: String,
    #[serde(default)]
    pub change_consequence: Option<String>,
    #[serde(default)]
    pub evidence_ids: Vec<String>,
    #[serde(default)]
    pub alternative_convention: Option<String>,
    #[serde(default)]
    pub preserving_transformation: Option<String>,
    #[serde(default)]
    pub comparative_alternative_id: Option<String>,
    #[serde(default)]
    pub exploratory_standing: bool,
    #[serde(default)]
    pub joint_relaxation_reviewed: bool,
    #[serde(default)]
    pub distinguishes_quantity_from_boundary: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GainStanding {
    None,
    Established,
    Conditional,
    Forecast,
}

impl GainStanding {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Established => "established",
            Self::Conditional => "conditional",
            Self::Forecast => "forecast",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GainEntry {
    pub standing: GainStanding,
    pub summary: String,
    #[serde(default)]
    pub evidence_ids: Vec<String>,
    #[serde(default)]
    pub assumptions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormulationGainEntry {
    pub standing: GainStanding,
    pub summary: String,
    #[serde(default)]
    pub named_alternative_id: Option<String>,
    #[serde(default)]
    pub pre_resolution_advantage: Option<String>,
    #[serde(default)]
    pub evidence_ids: Vec<String>,
    #[serde(default)]
    pub assumptions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InseparableJointContribution {
    pub reduction_ref: String,
    pub enabled_formulation_summary: String,
    pub inseparability_reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GainAccounting {
    pub investigation_gain: GainEntry,
    pub formulation_gain: FormulationGainEntry,
    pub resolution_gain: GainEntry,
    #[serde(default)]
    pub inseparable_joint: Option<InseparableJointContribution>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NonPostingAlternativeKind {
    DirectPursuit,
    CleanerFormulation,
    OrdinarySpecialistFollowup,
    DifferentConsequentialProblem,
    Consolidation,
    TerminateNoPost,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlternativeStanding {
    Preferred,
    Inferior,
    Incomparable,
    Unresolved,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NonPostingAlternative {
    pub id: String,
    pub kind: NonPostingAlternativeKind,
    pub description: String,
    pub standing: AlternativeStanding,
    pub comparison_rationale: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OriginStanding {
    EstablishedGround,
    ExploratoryNovelConcept,
}

impl OriginStanding {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::EstablishedGround => "established_ground",
            Self::ExploratoryNovelConcept => "exploratory_novel_concept",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OriginOrder {
    MotivationPrecedesFormulation,
    FormulationPrecedesMotivation,
}

impl OriginOrder {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MotivationPrecedesFormulation => "motivation_precedes_formulation",
            Self::FormulationPrecedesMotivation => "formulation_precedes_motivation",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LineageTransitionKind {
    Initial,
    MaterialReformulation,
    ResolvedPredecessor,
    RefutedPredecessor,
    ObjectionRepair,
    CrossWorkspaceTransfer,
    ExternalRediscovery,
}

impl LineageTransitionKind {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Initial => "initial",
            Self::MaterialReformulation => "material_reformulation",
            Self::ResolvedPredecessor => "resolved_predecessor",
            Self::RefutedPredecessor => "refuted_predecessor",
            Self::ObjectionRepair => "objection_repair",
            Self::CrossWorkspaceTransfer => "cross_workspace_transfer",
            Self::ExternalRediscovery => "external_rediscovery",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LineageParentRef {
    pub origin_workspace_slug: String,
    pub record_kind: String,
    pub record_id: String,
    pub digest: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LineageEventRef {
    pub event_id: String,
    pub kind: String,
    pub summary: String,
    #[serde(default)]
    pub amount: Option<f64>,
    #[serde(default)]
    pub unit: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProblemLineageInput {
    #[serde(alias = "lineage_id")]
    pub id: String,
    pub origin_standing: OriginStanding,
    pub current_standing: OriginStanding,
    pub origin_order: OriginOrder,
    #[serde(default)]
    pub parents: Vec<LineageParentRef>,
    pub transition_kind: LineageTransitionKind,
    #[serde(default)]
    pub reopened_motivation: Option<String>,
    #[serde(default)]
    pub self_generated_ancestry: bool,
    #[serde(default)]
    pub external_relationship: Option<String>,
    #[serde(default)]
    pub expenditure_events: Vec<LineageEventRef>,
    #[serde(default)]
    pub exposure_events: Vec<LineageEventRef>,
    #[serde(default)]
    pub reopen_from_report_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PostFactEffect {
    CalibrationNote,
    FactualCorrection,
    PriorWorkFound,
    CounterexampleFound,
    Solved,
}

impl PostFactEffect {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CalibrationNote => "calibration_note",
            Self::FactualCorrection => "factual_correction",
            Self::PriorWorkFound => "prior_work_found",
            Self::CounterexampleFound => "counterexample_found",
            Self::Solved => "solved",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CorrectionStandingStatus {
    Clean,
    ReassessmentRequired,
    OpennessSuspended,
    OpenStandingSuspended,
    AssertionSuspended,
    SolvedConfirmed,
    RefutedConfirmed,
}

impl CorrectionStandingStatus {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Clean => "clean",
            Self::ReassessmentRequired => "reassessment_required",
            Self::OpennessSuspended => "openness_suspended",
            Self::AssertionSuspended => "assertion_suspended",
            Self::OpenStandingSuspended => "open_standing_suspended",
            Self::RefutedConfirmed => "refuted_confirmed",
            Self::SolvedConfirmed => "solved_confirmed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CorrectionStanding {
    pub status: CorrectionStandingStatus,
    pub active_fact_ids: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdmissionStanding {
    AdmittedEstablished,
    AdmittedExploratory,
    Pending,
    Rejected,
    ClosedWithoutOpenProblem,
    SuspendedFactualCorrection,
    Superseded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpennessStanding {
    SupportedOpen,
    BetaVenueDeferred,
    AlreadySolved,
    Unresolved,
    Suspended,
    Missing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObjectionKind {
    Rubric,
    Substantive,
    NaturalnessZero,
    Carried,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdmissionSubject {
    pub candidate_id: Option<String>,
    pub statement_id: Option<String>,
    pub value_id: Option<String>,
    pub lineage_id: Option<String>,
    pub origin_standing: Option<OriginStanding>,
    pub origin_order: Option<OriginOrder>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdmissionDigests {
    pub statement_digest: Option<String>,
    pub value_digest: Option<String>,
    pub lineage_digest: Option<String>,
    pub review_set_digest: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdmissionGainStanding {
    pub investigation: Option<GainStanding>,
    pub formulation: Option<GainStanding>,
    pub resolution: Option<GainStanding>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormulationJudgment {
    pub self_formulation_value: Option<u8>,
    pub reviewer_formulation_values: Vec<u8>,
    pub reviewer_naturalness_grades: Vec<u8>,
    pub has_naturalness_zero_objection: bool,
    pub gain_standing: AdmissionGainStanding,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnresolvedObjectionItem {
    pub id: String,
    pub origin_review_id: Option<String>,
    pub kind: ObjectionKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewIndependenceProjection {
    pub standing: String,
    pub is_author_family_disjoint: bool,
    pub auxiliary_claim_standing: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublicationProjection {
    pub eligible_for_external_release: bool,
    pub already_posted: bool,
    pub post_id: Option<String>,
    pub blocking_codes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalReportProjection {
    pub report_id: Option<String>,
    pub outcome: Option<String>,
    pub termination_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdmissionProjection {
    pub schema_version: String,
    pub review_protocol: String,
    pub workspace_slug: String,
    pub source_revision: u64,
    pub subject: AdmissionSubject,
    pub digests: AdmissionDigests,
    pub admission_standing: AdmissionStanding,
    pub openness_standing: OpennessStanding,
    pub correction_standing: CorrectionStanding,
    pub formulation_judgment: FormulationJudgment,
    pub unresolved_objections: Vec<UnresolvedObjectionItem>,
    pub review_independence: ReviewIndependenceProjection,
    pub publication: PublicationProjection,
    pub terminal_report: TerminalReportProjection,
}

#[derive(Debug, Clone)]
pub(crate) struct ValidatedV8ValueFields {
    pub formulation_choices: Value,
    pub gain_accounting: Value,
    pub non_posting_alternatives: Value,
    pub absence_of_substantive_alternative_reason: Option<Value>,
    pub lineage_id: Option<Value>,
}

#[derive(Debug, Clone)]
pub(crate) struct AdmissionProjectionInput<'a> {
    pub snap: &'a StoreSnapshot,
    pub readiness: &'a Value,
    pub review_protocol: &'a str,
    pub active_result_ids: &'a [String],
    pub active_result_reviews: &'a [(&'a str, &'a Value)],
    pub unresolved_objections: Vec<UnresolvedObjectionItem>,
    pub openness_standing: OpennessStanding,
    pub correction_standing: CorrectionStanding,
    pub min_obs_excluding_beta: bool,
    pub rev_obs_empty: bool,
    pub active_closed_report: Option<(&'a str, &'a Value)>,
    pub post_id: Option<String>,
    pub posted_statement_id: Option<String>,
    pub auxiliary_claim_standing: Option<String>,
}

fn require_non_empty_trimmed<'a>(raw: &'a str, field_path: &str) -> CoreResult<&'a str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CoreError::Validation(format!(
            "{field_path} must be a non-empty string"
        )));
    }
    Ok(trimmed)
}

fn validate_optional_non_empty_str<'a>(
    raw: Option<&'a str>,
    field_path: &str,
) -> CoreResult<Option<&'a str>> {
    match raw {
        None => Ok(None),
        Some(text) => require_non_empty_trimmed(text, field_path).map(Some),
    }
}

fn validate_evidence_id_list(
    ids: &[String],
    admissible_entry_ids: &BTreeSet<String>,
    field_path: &str,
    required: bool,
) -> CoreResult<()> {
    if required && ids.is_empty() {
        return Err(CoreError::Validation(format!(
            "{field_path} must contain at least one admissible account evidence id"
        )));
    }
    let mut seen = BTreeSet::new();
    for (idx, raw) in ids.iter().enumerate() {
        let id = require_non_empty_trimmed(raw, &format!("{field_path}[{idx}]"))?;
        if !seen.insert(id) {
            return Err(CoreError::Validation(format!(
                "{field_path}[{idx}] duplicates evidence id '{id}'"
            )));
        }
        if !admissible_entry_ids.contains(id) {
            return Err(CoreError::Validation(format!(
                "{field_path}[{idx}] '{id}' does not resolve to an admissible account entry"
            )));
        }
    }
    Ok(())
}

pub(crate) fn validate_v8_formulation_value_grade(
    grades: &Map<String, Value>,
    field_prefix: &str,
) -> CoreResult<u8> {
    let raw = grades.get("formulation_value").ok_or_else(|| {
        CoreError::Validation(format!(
            "missing required integer field '{field_prefix}.formulation_value' (expected 0..={MAX_FORMULATION_VALUE_GRADE})"
        ))
    })?;
    let val = raw.as_u64().ok_or_else(|| {
        CoreError::Validation(format!(
            "field '{field_prefix}.formulation_value' must be an integer in 0..={MAX_FORMULATION_VALUE_GRADE}"
        ))
    })?;
    if val > MAX_FORMULATION_VALUE_GRADE {
        return Err(CoreError::Validation(format!(
            "field '{field_prefix}.formulation_value' must be in 0..={MAX_FORMULATION_VALUE_GRADE} (got {val})"
        )));
    }
    u8::try_from(val).map_err(|_| {
        CoreError::Validation(format!(
            "field '{field_prefix}.formulation_value' out of range"
        ))
    })
}

pub fn validate_non_posting_alternatives(
    raw: &Value,
    absence_reason_raw: Option<&Value>,
    accounts_alternative_ids: &BTreeSet<String>,
) -> CoreResult<(Vec<NonPostingAlternative>, Option<String>)> {
    let items: Vec<NonPostingAlternative> = serde_json::from_value(raw.clone()).map_err(|err| {
        CoreError::Validation(format!(
            "problem_v8_non_posting_alternatives_invalid: {err}"
        ))
    })?;
    if items.is_empty() {
        return Err(CoreError::Validation(
            "problem_v8_non_posting_alternatives_invalid: non_posting_alternatives must be non-empty"
                .into(),
        ));
    }
    let mut seen_ids = BTreeSet::new();
    let mut has_terminate_no_post = false;
    let mut has_substantive = false;
    for (idx, item) in items.iter().enumerate() {
        let prefix = format!("non_posting_alternatives[{idx}]");
        let id = require_non_empty_trimmed(&item.id, &format!("{prefix}.id"))?;
        if accounts_alternative_ids.contains(id) {
            return Err(CoreError::Validation(format!(
                "problem_v8_non_posting_alternatives_invalid: {prefix}.id '{id}' collides with accounts.alternatives"
            )));
        }
        if !seen_ids.insert(id.to_string()) {
            return Err(CoreError::Validation(format!(
                "problem_v8_non_posting_alternatives_invalid: duplicate alternative id '{id}'"
            )));
        }
        let _ = require_non_empty_trimmed(&item.description, &format!("{prefix}.description"))?;
        let _ = require_non_empty_trimmed(
            &item.comparison_rationale,
            &format!("{prefix}.comparison_rationale"),
        )?;
        if item.kind == NonPostingAlternativeKind::TerminateNoPost {
            has_terminate_no_post = true;
        } else {
            has_substantive = true;
        }
    }
    if !has_terminate_no_post {
        return Err(CoreError::Validation(
            "problem_v8_non_posting_alternatives_invalid: non_posting_alternatives must include 'terminate_no_post'"
                .into(),
        ));
    }
    let absence_reason = match absence_reason_raw.filter(|v| !v.is_null()) {
        Some(val) => {
            let text = val.as_str().ok_or_else(|| {
                CoreError::Validation(
                    "absence_of_substantive_alternative_reason must be a string".into(),
                )
            })?;
            Some(
                require_non_empty_trimmed(text, "absence_of_substantive_alternative_reason")?
                    .to_string(),
            )
        }
        None => None,
    };
    if !has_substantive && absence_reason.is_none() {
        return Err(CoreError::Validation(
            "problem_v8_non_posting_alternatives_invalid: provide at least one substantive non-posting alternative or non-empty 'absence_of_substantive_alternative_reason'"
                .into(),
        ));
    }
    Ok((items, absence_reason))
}

pub fn validate_formulation_choices(
    raw: &Value,
    known_target_refs: &BTreeSet<String>,
    admissible_entry_ids: &BTreeSet<String>,
    known_alternative_ids: &BTreeSet<String>,
) -> CoreResult<Vec<FormulationChoice>> {
    let choices: Vec<FormulationChoice> = serde_json::from_value(raw.clone()).map_err(|err| {
        CoreError::Validation(format!("problem_v8_formulation_choices_invalid: {err}"))
    })?;
    if choices.is_empty() {
        return Err(CoreError::Validation(
            "problem_v8_formulation_choices_invalid: formulation_choices must be a non-empty array"
                .into(),
        ));
    }
    let mut seen_ids = BTreeSet::new();
    for (idx, choice) in choices.iter().enumerate() {
        let prefix = format!("formulation_choices[{idx}]");
        let cid = require_non_empty_trimmed(&choice.choice_id, &format!("{prefix}.choice_id"))?;
        if !seen_ids.insert(cid.to_string()) {
            return Err(CoreError::Validation(format!(
                "problem_v8_formulation_choices_invalid: duplicate choice_id '{cid}'"
            )));
        }
        let _ = require_non_empty_trimmed(&choice.description, &format!("{prefix}.description"))?;
        let _ =
            require_non_empty_trimmed(&choice.justification, &format!("{prefix}.justification"))?;
        if choice.target_refs.is_empty() {
            return Err(CoreError::Validation(format!(
                "problem_v8_formulation_choices_invalid: {prefix}.target_refs must be non-empty"
            )));
        }
        for (ridx, raw_ref) in choice.target_refs.iter().enumerate() {
            let ref_id =
                require_non_empty_trimmed(raw_ref, &format!("{prefix}.target_refs[{ridx}]"))?;
            if !known_target_refs.contains(ref_id) {
                return Err(CoreError::Validation(format!(
                    "problem_v8_formulation_choices_invalid: {prefix}.target_refs[{ridx}] '{ref_id}' does not match any declared statement, definition, or account id"
                )));
            }
        }
        match choice.classification {
            FormulationChoiceClassification::Forced => {
                if validate_optional_non_empty_str(
                    choice.change_consequence.as_deref(),
                    &format!("{prefix}.change_consequence"),
                )?
                .is_none()
                {
                    return Err(CoreError::Validation(format!(
                        "problem_v8_formulation_choices_invalid: forced choice '{cid}' requires non-empty change_consequence"
                    )));
                }
                validate_evidence_id_list(
                    &choice.evidence_ids,
                    admissible_entry_ids,
                    &format!("{prefix}.evidence_ids"),
                    true,
                )?;
            }
            FormulationChoiceClassification::Conventional => {
                if validate_optional_non_empty_str(
                    choice.alternative_convention.as_deref(),
                    &format!("{prefix}.alternative_convention"),
                )?
                .is_none()
                {
                    return Err(CoreError::Validation(format!(
                        "problem_v8_formulation_choices_invalid: conventional choice '{cid}' requires non-empty alternative_convention"
                    )));
                }
                if validate_optional_non_empty_str(
                    choice.preserving_transformation.as_deref(),
                    &format!("{prefix}.preserving_transformation"),
                )?
                .is_none()
                {
                    return Err(CoreError::Validation(format!(
                        "problem_v8_formulation_choices_invalid: conventional choice '{cid}' requires non-empty preserving_transformation"
                    )));
                }
                validate_evidence_id_list(
                    &choice.evidence_ids,
                    admissible_entry_ids,
                    &format!("{prefix}.evidence_ids"),
                    false,
                )?;
            }
            FormulationChoiceClassification::SubstantiveDiscretionary => {
                let comp_id = validate_optional_non_empty_str(
                    choice.comparative_alternative_id.as_deref(),
                    &format!("{prefix}.comparative_alternative_id"),
                )?;
                if let Some(alt_id) = comp_id
                    && !known_alternative_ids.contains(alt_id)
                {
                    return Err(CoreError::Validation(format!(
                        "problem_v8_formulation_choices_invalid: {prefix}.comparative_alternative_id '{alt_id}' does not resolve in accounts.alternatives or non_posting_alternatives"
                    )));
                }
                if comp_id.is_none() && !choice.exploratory_standing {
                    return Err(CoreError::Validation(format!(
                        "problem_v8_formulation_choices_invalid: substantive_discretionary choice '{cid}' requires comparative_alternative_id or exploratory_standing=true"
                    )));
                }
                validate_evidence_id_list(
                    &choice.evidence_ids,
                    admissible_entry_ids,
                    &format!("{prefix}.evidence_ids"),
                    false,
                )?;
            }
        }
        if choice.component == FormulationComponent::JointHypothesis
            && !choice.joint_relaxation_reviewed
        {
            return Err(CoreError::Validation(format!(
                "problem_v8_formulation_choices_invalid: joint_hypothesis choice '{cid}' requires joint_relaxation_reviewed=true"
            )));
        }
        if matches!(
            choice.component,
            FormulationComponent::ConstantOrExponent | FormulationComponent::Normalization
        ) && choice.distinguishes_quantity_from_boundary != Some(true)
        {
            return Err(CoreError::Validation(format!(
                "problem_v8_formulation_choices_invalid: choice '{cid}' requires distinguishes_quantity_from_boundary=true"
            )));
        }
    }
    Ok(choices)
}

fn validate_gain_entry(
    entry: &GainEntry,
    admissible_entry_ids: &BTreeSet<String>,
    field_path: &str,
) -> CoreResult<()> {
    let _ = require_non_empty_trimmed(&entry.summary, &format!("{field_path}.summary"))?;
    validate_evidence_id_list(
        &entry.evidence_ids,
        admissible_entry_ids,
        &format!("{field_path}.evidence_ids"),
        entry.standing == GainStanding::Established,
    )?;
    if entry.standing == GainStanding::Conditional && entry.assumptions.is_empty() {
        return Err(CoreError::Validation(format!(
            "problem_v8_gain_accounting_invalid: conditional {field_path} requires non-empty assumptions"
        )));
    }
    for (idx, assumption) in entry.assumptions.iter().enumerate() {
        let _ = require_non_empty_trimmed(assumption, &format!("{field_path}.assumptions[{idx}]"))?;
    }
    Ok(())
}

pub fn validate_gain_accounting(
    raw: &Value,
    admissible_entry_ids: &BTreeSet<String>,
    known_alternative_ids: &BTreeSet<String>,
) -> CoreResult<GainAccounting> {
    let ga: GainAccounting = serde_json::from_value(raw.clone()).map_err(|err| {
        CoreError::Validation(format!("problem_v8_gain_accounting_invalid: {err}"))
    })?;
    validate_gain_entry(
        &ga.investigation_gain,
        admissible_entry_ids,
        "gain_accounting.investigation_gain",
    )?;
    validate_gain_entry(
        &ga.resolution_gain,
        admissible_entry_ids,
        "gain_accounting.resolution_gain",
    )?;

    let fg = &ga.formulation_gain;
    let _ = require_non_empty_trimmed(&fg.summary, "gain_accounting.formulation_gain.summary")?;
    let named_alt = validate_optional_non_empty_str(
        fg.named_alternative_id.as_deref(),
        "gain_accounting.formulation_gain.named_alternative_id",
    )?;
    if let Some(alt_id) = named_alt
        && !known_alternative_ids.contains(alt_id)
    {
        return Err(CoreError::Validation(format!(
            "problem_v8_gain_accounting_invalid: formulation_gain.named_alternative_id '{alt_id}' does not resolve in accounts.alternatives or non_posting_alternatives"
        )));
    }
    let pre_adv = validate_optional_non_empty_str(
        fg.pre_resolution_advantage.as_deref(),
        "gain_accounting.formulation_gain.pre_resolution_advantage",
    )?;
    if fg.standing != GainStanding::None {
        if named_alt.is_none() {
            return Err(CoreError::Validation(
                "problem_v8_gain_accounting_invalid: formulation_gain requires named_alternative_id when standing != none"
                    .into(),
            ));
        }
        if pre_adv.is_none() {
            return Err(CoreError::Validation(
                "problem_v8_gain_accounting_invalid: formulation_gain requires non-empty pre_resolution_advantage when standing != none"
                    .into(),
            ));
        }
    }
    validate_evidence_id_list(
        &fg.evidence_ids,
        admissible_entry_ids,
        "gain_accounting.formulation_gain.evidence_ids",
        fg.standing == GainStanding::Established,
    )?;
    if fg.standing == GainStanding::Conditional && fg.assumptions.is_empty() {
        return Err(CoreError::Validation(
            "problem_v8_gain_accounting_invalid: conditional gain_accounting.formulation_gain requires non-empty assumptions"
                .into(),
        ));
    }
    for (idx, assumption) in fg.assumptions.iter().enumerate() {
        let _ = require_non_empty_trimmed(
            assumption,
            &format!("gain_accounting.formulation_gain.assumptions[{idx}]"),
        )?;
    }

    if let Some(joint) = &ga.inseparable_joint {
        let _ = require_non_empty_trimmed(
            &joint.reduction_ref,
            "gain_accounting.inseparable_joint.reduction_ref",
        )?;
        let _ = require_non_empty_trimmed(
            &joint.enabled_formulation_summary,
            "gain_accounting.inseparable_joint.enabled_formulation_summary",
        )?;
        let _ = require_non_empty_trimmed(
            &joint.inseparability_reason,
            "gain_accounting.inseparable_joint.inseparability_reason",
        )?;
    }
    Ok(ga)
}

pub(crate) fn validate_v8_independent_alternatives_array(
    raw: &Value,
    field_path: &str,
) -> CoreResult<()> {
    let arr = raw
        .as_array()
        .filter(|a| !a.is_empty())
        .ok_or_else(|| CoreError::Validation(format!("{field_path} must be a non-empty array")))?;
    let mut has_non_posting = false;
    for (idx, item) in arr.iter().enumerate() {
        let obj = item.as_object().ok_or_else(|| {
            CoreError::Validation(format!("{field_path}[{idx}] must be an object"))
        })?;
        let kind = obj
            .get("kind")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "{field_path}[{idx}].kind must be a non-empty string"
                ))
            })?;
        let _ = obj
            .get("description")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "{field_path}[{idx}].description must be a non-empty string"
                ))
            })?;
        if let Some(raw_standing) = obj.get("standing").filter(|v| !v.is_null()) {
            let _: AlternativeStanding =
                serde_json::from_value(raw_standing.clone()).map_err(|_| {
                    CoreError::Validation(format!(
                        "{field_path}[{idx}].standing must be one of: preferred, inferior, incomparable, unresolved"
                    ))
                })?;
        }
        if NON_POSTING_ALTERNATIVE_KINDS.contains(&kind) {
            has_non_posting = true;
        }
    }
    if !has_non_posting {
        return Err(CoreError::Validation(format!(
            "{field_path} must include at least one non-posting alternative ({})",
            NON_POSTING_ALTERNATIVE_KINDS.join(", ")
        )));
    }
    Ok(())
}

pub(crate) fn validate_v8_opportunity_abundance_assessment(
    raw: Option<&Value>,
    field_path: &str,
) -> CoreResult<()> {
    raw.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|_| ())
        .ok_or_else(|| CoreError::Validation(format!("{field_path} must be a non-empty string")))
}

pub(crate) fn validate_v8_omitted_formulation_choices(
    raw: Option<&Value>,
    field_path: &str,
) -> CoreResult<()> {
    let arr = raw
        .and_then(Value::as_array)
        .ok_or_else(|| CoreError::Validation(format!("{field_path} must be an array")))?;
    for (idx, item) in arr.iter().enumerate() {
        let valid = match item {
            Value::String(s) => !s.trim().is_empty(),
            Value::Object(m) => !m.is_empty(),
            _ => false,
        };
        if !valid {
            return Err(CoreError::Validation(format!(
                "{field_path}[{idx}] must be a non-empty string or object"
            )));
        }
    }
    Ok(())
}

pub(crate) fn validate_optional_lineage_ref(
    snap: &StoreSnapshot,
    obj: &Map<String, Value>,
    field_name: &str,
) -> CoreResult<Option<String>> {
    match obj.get(field_name).filter(|v| !v.is_null()) {
        None => Ok(None),
        Some(raw) => {
            let lid = raw
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    CoreError::Validation(format!(
                        "problem_v8_lineage_invalid: field '{field_name}' must be a non-empty string"
                    ))
                })?;
            if snap.get_record("problem_lineage", lid).is_none() {
                return Err(CoreError::Validation(format!(
                    "problem_v8_lineage_missing: unknown problem_lineage '{lid}'"
                )));
            }
            Ok(Some(lid.to_string()))
        }
    }
}

pub(crate) fn validate_v8_value_fields(
    snap: &StoreSnapshot,
    obj: &Map<String, Value>,
    stmt: &Value,
    accounts: &Map<String, Value>,
    all_account_ids: &BTreeSet<String>,
    admissible_entry_ids: &BTreeSet<String>,
) -> Result<ValidatedV8ValueFields, Vec<String>> {
    let mut errors = Vec::new();
    let mut accounts_alt_ids = BTreeSet::new();
    if let Some(alts) = accounts.get("alternatives").and_then(Value::as_array) {
        for alt in alts {
            if let Some(id) = alt.get("id").and_then(Value::as_str).map(str::trim)
                && !id.is_empty()
            {
                accounts_alt_ids.insert(id.to_string());
            }
        }
    }

    let mut non_posting_ids = BTreeSet::new();
    let non_posting_res = obj
        .get("non_posting_alternatives")
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "problem_v8_field_missing: problem value requires 'non_posting_alternatives' under {PROBLEM_REVIEW_PROTOCOL_V8}"
            ))
        })
        .and_then(|raw| {
            validate_non_posting_alternatives(
                raw,
                obj.get("absence_of_substantive_alternative_reason"),
                &accounts_alt_ids,
            )
        });
    let (non_posting_val, absence_val) = match non_posting_res {
        Ok((items, absence_reason)) => {
            for item in &items {
                non_posting_ids.insert(item.id.trim().to_string());
            }
            match serde_json::to_value(items) {
                Ok(v) => (Some(v), absence_reason.map(Value::String)),
                Err(err) => {
                    errors.push(err.to_string());
                    (None, None)
                }
            }
        }
        Err(err) => {
            errors.push(err.to_string());
            (None, None)
        }
    };

    let mut known_alternative_ids = accounts_alt_ids.clone();
    known_alternative_ids.extend(non_posting_ids.iter().cloned());

    let mut known_target_refs = all_account_ids.clone();
    known_target_refs.insert("statement".into());
    if let Some(sid) = stmt.get("id").and_then(Value::as_str).map(str::trim)
        && !sid.is_empty()
    {
        known_target_refs.insert(sid.to_string());
    }
    if let Some(cid) = stmt
        .get("candidate_id")
        .and_then(Value::as_str)
        .map(str::trim)
        && !cid.is_empty()
    {
        known_target_refs.insert(cid.to_string());
    }
    if let Some(defs) = stmt.get("definitions").and_then(Value::as_array) {
        for def in defs {
            if let Some(did) = def.get("id").and_then(Value::as_str).map(str::trim)
                && !did.is_empty()
            {
                known_target_refs.insert(did.to_string());
            }
        }
    }
    known_target_refs.extend(non_posting_ids);

    let choices_val = match obj
        .get("formulation_choices")
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "problem_v8_field_missing: problem value requires 'formulation_choices' under {PROBLEM_REVIEW_PROTOCOL_V8}"
            ))
        })
        .and_then(|raw| {
            validate_formulation_choices(
                raw,
                &known_target_refs,
                admissible_entry_ids,
                &known_alternative_ids,
            )
        })
        .and_then(|items| {
            serde_json::to_value(items).map_err(|e| CoreError::Json(e.to_string()))
        }) {
        Ok(v) => Some(v),
        Err(err) => {
            errors.push(err.to_string());
            None
        }
    };

    let gain_val = match obj
        .get("gain_accounting")
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "problem_v8_field_missing: problem value requires 'gain_accounting' under {PROBLEM_REVIEW_PROTOCOL_V8}"
            ))
        })
        .and_then(|raw| {
            validate_gain_accounting(raw, admissible_entry_ids, &known_alternative_ids)
        })
        .and_then(|ga| serde_json::to_value(ga).map_err(|e| CoreError::Json(e.to_string())))
    {
        Ok(v) => Some(v),
        Err(err) => {
            errors.push(err.to_string());
            None
        }
    };

    let lineage_id_val = match validate_optional_lineage_ref(snap, obj, "lineage_id") {
        Ok(opt) => opt.map(Value::String),
        Err(err) => {
            errors.push(err.to_string());
            None
        }
    };

    if lineage_id_val.is_some()
        && let Some(lid) = lineage_id_val.as_ref().and_then(Value::as_str)
        && let Some(lin) = snap.get_record("problem_lineage", lid)
        && lin.get("transition_kind").and_then(Value::as_str) == Some("refuted_predecessor")
    {
        let has_replacement = accounts
            .get("replacement")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty());
        if !has_replacement {
            errors.push(
                "problem_v8_refuted_predecessor_a7_required: refuted_predecessor lineage requires non-empty accounts.replacement"
                    .into(),
            );
        }
    }

    if !errors.is_empty() {
        return Err(errors);
    }
    let (Some(formulation_choices), Some(gain_accounting), Some(non_posting_alternatives)) =
        (choices_val, gain_val, non_posting_val)
    else {
        return Err(vec!["invalid v8 problem value fields".into()]);
    };
    Ok(ValidatedV8ValueFields {
        formulation_choices,
        gain_accounting,
        non_posting_alternatives,
        absence_of_substantive_alternative_reason: absence_val,
        lineage_id: lineage_id_val,
    })
}

fn validate_parent_digest(record_kind: &str, rec: &Value, expected: &str) -> bool {
    if record_kind == "problem_lineage"
        && rec.get("lineage_digest").and_then(Value::as_str) == Some(expected)
    {
        return true;
    }
    if record_kind == "problem_statement"
        && rec.get("statement_digest").and_then(Value::as_str) == Some(expected)
    {
        return true;
    }
    compute_canonical_digest(rec).is_ok_and(|d| d == expected)
}

fn detect_local_lineage_cycle(
    snap: &StoreSnapshot,
    workspace_slug: &str,
    new_id: &str,
    parents: &[LineageParentRef],
) -> bool {
    let mut stack: Vec<String> = parents
        .iter()
        .filter(|p| p.origin_workspace_slug == workspace_slug && p.record_kind == "problem_lineage")
        .map(|p| p.record_id.clone())
        .collect();
    let mut visited = BTreeSet::new();
    while let Some(curr) = stack.pop() {
        if curr == new_id {
            return true;
        }
        if !visited.insert(curr.clone()) {
            continue;
        }
        if let Some(rec) = snap.get_record("problem_lineage", &curr)
            && let Some(arr) = rec.get("parents").and_then(Value::as_array)
        {
            for p in arr {
                if p.get("origin_workspace_slug").and_then(Value::as_str) == Some(workspace_slug)
                    && p.get("record_kind").and_then(Value::as_str) == Some("problem_lineage")
                    && let Some(pid) = p.get("record_id").and_then(Value::as_str)
                {
                    stack.push(pid.to_string());
                }
            }
        }
    }
    false
}

fn validate_lineage_event_refs(events: &[LineageEventRef], field_path: &str) -> CoreResult<()> {
    let mut seen = BTreeSet::new();
    for (idx, ev) in events.iter().enumerate() {
        let prefix = format!("{field_path}[{idx}]");
        let eid = require_non_empty_trimmed(&ev.event_id, &format!("{prefix}.event_id"))?;
        if !seen.insert(eid.to_string()) {
            return Err(CoreError::Validation(format!(
                "problem_v8_lineage_invalid: duplicate event_id '{eid}' in {field_path}"
            )));
        }
        let _ = require_non_empty_trimmed(&ev.kind, &format!("{prefix}.kind"))?;
        let _ = require_non_empty_trimmed(&ev.summary, &format!("{prefix}.summary"))?;
        if let Some(amount) = ev.amount
            && (!amount.is_finite() || amount < 0.0)
        {
            return Err(CoreError::Validation(format!(
                "problem_v8_lineage_invalid: {prefix}.amount must be a finite non-negative number"
            )));
        }
        let _ = validate_optional_non_empty_str(ev.unit.as_deref(), &format!("{prefix}.unit"))?;
    }
    Ok(())
}

fn workspace_has_lineage_predecessors(snap: &StoreSnapshot) -> bool {
    !snap.list_kind("problem_statement").is_empty()
        || !snap.list_kind("problem_candidate").is_empty()
        || !snap.list_kind("form_outcome").is_empty()
        || !snap.list_kind("problem_openness").is_empty()
        || !snap.list_kind("problem_post_fact").is_empty()
        || !snap.list_kind("problem_claim_correction").is_empty()
        || !snap.list_kind("problem_objection_carry").is_empty()
        || !snap.list_kind("problem_report").is_empty()
        || !snap.list_kind("problem_lineage").is_empty()
}

pub(crate) fn validate_problem_lineage_payload(
    snap: &StoreSnapshot,
    payload: &Value,
) -> CoreResult<(String, Value)> {
    let meta = snap
        .get_record("problem_meta", "workspace")
        .ok_or_else(|| {
            CoreError::Validation(
                "problem_not_initialized: run `exactory problem init` first".into(),
            )
        })?;
    let workspace_slug = meta
        .get("slug")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let input: ProblemLineageInput = serde_json::from_value(payload.clone())
        .map_err(|err| CoreError::Validation(format!("problem_v8_lineage_invalid: {err}")))?;
    let id = require_non_empty_trimmed(&input.id, "id")?.to_string();
    if snap.get_record("problem_lineage", &id).is_some() {
        return Err(CoreError::Validation(format!(
            "record_conflict: immutable record 'problem_lineage/{id}' already exists"
        )));
    }
    validate_lineage_event_refs(&input.expenditure_events, "expenditure_events")?;
    validate_lineage_event_refs(&input.exposure_events, "exposure_events")?;
    let _ = validate_optional_non_empty_str(
        input.external_relationship.as_deref(),
        "external_relationship",
    )?;
    let reopened = validate_optional_non_empty_str(
        input.reopened_motivation.as_deref(),
        "reopened_motivation",
    )?;
    let reopen_report_id = validate_optional_non_empty_str(
        input.reopen_from_report_id.as_deref(),
        "reopen_from_report_id",
    )?;
    if let Some(rid) = reopen_report_id
        && snap.get_record("problem_report", rid).is_none()
    {
        return Err(CoreError::Validation(format!(
            "problem_v8_lineage_invalid: unknown reopen_from_report_id '{rid}'"
        )));
    }

    if input.transition_kind == LineageTransitionKind::Initial {
        if !input.parents.is_empty() {
            return Err(CoreError::Validation(
                "problem_v8_lineage_invalid: transition_kind 'initial' must have empty parents"
                    .into(),
            ));
        }
        if workspace_has_lineage_predecessors(snap) {
            return Err(CoreError::Validation(
                "problem_lineage_initial_with_predecessor: cannot record transition_kind 'initial' when prior statements, form outcomes, openness records, post facts, or lineages exist"
                    .into(),
            ));
        }
    } else if input.parents.is_empty() && reopen_report_id.is_none() {
        return Err(CoreError::Validation(format!(
            "problem_v8_lineage_invalid: transition_kind '{}' requires at least one parent ref",
            input.transition_kind.as_str()
        )));
    }

    if matches!(
        input.transition_kind,
        LineageTransitionKind::MaterialReformulation
            | LineageTransitionKind::ResolvedPredecessor
            | LineageTransitionKind::RefutedPredecessor
    ) && reopened.is_none()
    {
        return Err(CoreError::Validation(format!(
            "problem_v8_lineage_invalid: transition_kind '{}' requires non-empty reopened_motivation",
            input.transition_kind.as_str()
        )));
    }

    for (idx, parent) in input.parents.iter().enumerate() {
        let prefix = format!("parents[{idx}]");
        let origin = require_non_empty_trimmed(
            &parent.origin_workspace_slug,
            &format!("{prefix}.origin_workspace_slug"),
        )?;
        let rkind =
            require_non_empty_trimmed(&parent.record_kind, &format!("{prefix}.record_kind"))?;
        let rid = require_non_empty_trimmed(&parent.record_id, &format!("{prefix}.record_id"))?;
        validate_sha256_hex(&parent.digest)?;
        if origin == workspace_slug {
            if rkind == "problem_lineage" && rid == id {
                return Err(CoreError::Validation(format!(
                    "problem_v8_lineage_cycle: lineage '{id}' cannot reference itself as a parent"
                )));
            }
            let parent_rec = snap.get_record(rkind, rid).ok_or_else(|| {
                CoreError::Validation(format!(
                    "problem_v8_lineage_missing_parent: unknown local parent '{rkind}/{rid}'"
                ))
            })?;
            if !validate_parent_digest(rkind, parent_rec, &parent.digest) {
                return Err(CoreError::Validation(format!(
                    "problem_v8_lineage_digest_mismatch: parent '{rkind}/{rid}' digest does not match stored record"
                )));
            }
            if rkind == "problem_lineage"
                && let Some(parent_origin) =
                    parent_rec.get("origin_standing").and_then(Value::as_str)
                && parent_origin != input.origin_standing.as_str()
            {
                return Err(CoreError::Validation(format!(
                    "problem_v8_origin_standing_immutable: origin_standing '{}' does not match parent lineage '{rid}' origin_standing '{parent_origin}'",
                    input.origin_standing.as_str()
                )));
            }
        }
    }
    if detect_local_lineage_cycle(snap, &workspace_slug, &id, &input.parents) {
        return Err(CoreError::Validation(format!(
            "problem_v8_lineage_cycle: adding lineage '{id}' would introduce a cycle"
        )));
    }

    let mut rec = serde_json::to_value(&input)
        .map_err(|e| CoreError::Json(e.to_string()))?
        .as_object()
        .cloned()
        .ok_or_else(|| CoreError::Json("lineage serialization must produce an object".into()))?;
    rec.insert("id".into(), Value::String(id.clone()));
    rec.insert(
        "protocol".into(),
        Value::String(PROBLEM_LINEAGE_PROTOCOL_V1.into()),
    );
    rec.insert("workspace_slug".into(), Value::String(workspace_slug));
    let digest = compute_canonical_digest(&Value::Object(rec.clone()))?;
    rec.insert("lineage_digest".into(), Value::String(digest));
    Ok((id, Value::Object(rec)))
}

pub fn preview_problem_lineage(workspace: &Path, payload: &Value) -> CoreResult<Value> {
    let store = ResearchStore::open(workspace, false)?;
    let snap = store.load_snapshot()?;
    let (id, stored) = validate_problem_lineage_payload(&snap, payload)?;
    Ok(json!({
        "valid": true,
        "id": id,
        "lineage_digest": stored["lineage_digest"],
        "record": stored,
    }))
}

pub fn record_problem_lineage(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let store = ResearchStore::open(workspace, false)?;
    let payload_for_tx = payload.clone();
    store.mutate(
        "problem.lineage",
        payload,
        expected_revision,
        request_id,
        |tx| {
            let snap = store.load_snapshot()?;
            let (id, stored) = validate_problem_lineage_payload(&snap, &payload_for_tx)?;
            put_immutable_record(tx, "problem_lineage", &id, stored.clone())?;
            Ok(stored)
        },
    )
}

fn find_event_order(events: &[StoreEvent], kind: &str, key: &str) -> (usize, usize) {
    for (event_idx, event) in events.iter().enumerate().rev() {
        for (change_idx, change) in event.changes.iter().enumerate().rev() {
            if change.kind == kind && change.key == key {
                return (event_idx, change_idx);
            }
        }
    }
    (0, 0)
}

pub(crate) fn find_active_value_from_maps<'a>(
    events: &[StoreEvent],
    problem_values: &'a BTreeMap<String, Value>,
    statement: Option<&Value>,
) -> Option<&'a Value> {
    let stmt_id = statement?.get("id").and_then(Value::as_str)?;
    events
        .iter()
        .rev()
        .flat_map(|event| event.changes.iter().rev())
        .filter(|change| change.kind == "problem_value")
        .find_map(|change| {
            problem_values
                .get(&change.key)
                .filter(|val| val.get("statement_id").and_then(Value::as_str) == Some(stmt_id))
        })
        .or_else(|| {
            problem_values
                .values()
                .rev()
                .find(|val| val.get("statement_id").and_then(Value::as_str) == Some(stmt_id))
        })
}

pub(crate) fn find_active_lineage_from_maps<'a>(
    events: &[StoreEvent],
    problem_lineages: &'a BTreeMap<String, Value>,
    statement: Option<&Value>,
    active_value: Option<&Value>,
) -> Option<(&'a str, &'a Value)> {
    let mut best: Option<((usize, usize), &str, &Value)> = None;
    for (id, rec) in problem_lineages {
        let pos = find_event_order(events, "problem_lineage", id);
        if best.is_none_or(|(bpos, bid, _)| (pos, id.as_str()) > (bpos, bid)) {
            best = Some((pos, id.as_str(), rec));
        }
    }
    if let Some(stmt) = statement
        && let Some(sid) = stmt.get("id").and_then(Value::as_str)
        && let Some(lid) = stmt.get("lineage_id").and_then(Value::as_str)
        && let Some((key_ref, lin_rec)) = problem_lineages.get_key_value(lid)
    {
        let pos = find_event_order(events, "problem_statement", sid);
        if best.is_none_or(|(bpos, _, _)| pos > bpos) {
            best = Some((pos, key_ref.as_str(), lin_rec));
        }
    }
    if let Some(val) = active_value
        && let Some(vid) = val.get("id").and_then(Value::as_str)
        && let Some(lid) = val.get("lineage_id").and_then(Value::as_str)
        && let Some((key_ref, lin_rec)) = problem_lineages.get_key_value(lid)
    {
        let pos = find_event_order(events, "problem_value", vid);
        if best.is_none_or(|(bpos, _, _)| pos > bpos) {
            best = Some((pos, key_ref.as_str(), lin_rec));
        }
    }
    best.map(|(_, id, rec)| (id, rec))
}

fn find_record_event_order(snap: &StoreSnapshot, kind: &str, key: &str) -> (usize, usize) {
    find_event_order(&snap.events, kind, key)
}

pub(crate) fn find_active_lineage(snap: &StoreSnapshot) -> Option<(&str, &Value)> {
    let mut best: Option<((usize, usize), &str, &Value)> = None;
    let lineages = snap.records.get("problem_lineage")?;
    for (id, stored) in lineages {
        let pos = find_record_event_order(snap, "problem_lineage", id);
        if best.is_none_or(|(bpos, bid, _)| (pos, id.as_str()) > (bpos, bid)) {
            best = Some((pos, id.as_str(), &stored.value));
        }
    }
    if let Some(stmt) = find_current_statement(snap)
        && let Some(sid) = stmt.get("id").and_then(Value::as_str)
        && let Some(lid) = stmt.get("lineage_id").and_then(Value::as_str)
        && let Some((key_ref, stored)) = lineages.get_key_value(lid)
    {
        let pos = find_record_event_order(snap, "problem_statement", sid);
        if best.is_none_or(|(bpos, _, _)| pos > bpos) {
            best = Some((pos, key_ref.as_str(), &stored.value));
        }
    }
    if let Some(val) = find_active_problem_value(snap)
        && let Some(vid) = val.get("id").and_then(Value::as_str)
        && let Some(lid) = val.get("lineage_id").and_then(Value::as_str)
        && let Some((key_ref, stored)) = lineages.get_key_value(lid)
    {
        let pos = find_record_event_order(snap, "problem_value", vid);
        if best.is_none_or(|(bpos, _, _)| pos > bpos) {
            best = Some((pos, key_ref.as_str(), &stored.value));
        }
    }
    best.map(|(_, id, rec)| (id, rec))
}

pub(crate) fn find_latest_event_record<'a>(
    snap: &'a StoreSnapshot,
    kind: &str,
    pred: impl Fn(&Value) -> bool,
) -> Option<(&'a str, &'a Value)> {
    let table = snap.records.get(kind)?;
    for event in snap.events.iter().rev() {
        for change in event.changes.iter().rev() {
            if change.kind == kind
                && let Some((key, stored)) = table.get_key_value(&change.key)
                && pred(&stored.value)
            {
                return Some((key.as_str(), &stored.value));
            }
        }
    }
    table
        .iter()
        .rev()
        .find(|(_, stored)| pred(&stored.value))
        .map(|(k, stored)| (k.as_str(), &stored.value))
}

pub(crate) fn collect_lineage_closure(
    snap: &StoreSnapshot,
    workspace_slug: &str,
    seed_lineage_ids: &BTreeSet<String>,
) -> BTreeSet<(String, String)> {
    let mut closure: BTreeSet<(String, String)> = BTreeSet::new();
    let mut stack: Vec<(String, String)> = seed_lineage_ids
        .iter()
        .map(|lid| (workspace_slug.to_string(), lid.clone()))
        .collect();
    while let Some((origin, curr)) = stack.pop() {
        if !closure.insert((origin.clone(), curr.clone())) {
            continue;
        }
        if origin != workspace_slug {
            continue;
        }
        if let Some(rec) = snap.get_record("problem_lineage", &curr)
            && let Some(parents) = rec.get("parents").and_then(Value::as_array)
        {
            for parent in parents {
                if parent.get("record_kind").and_then(Value::as_str) == Some("problem_lineage")
                    && let Some(parent_origin) = parent
                        .get("origin_workspace_slug")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    && let Some(pid) = parent
                        .get("record_id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                {
                    stack.push((parent_origin.to_string(), pid.to_string()));
                }
            }
        }
    }
    closure
}

pub(crate) fn collect_target_lineage_ids(snap: &StoreSnapshot) -> BTreeSet<(String, String)> {
    let workspace_slug = snap
        .get_record("problem_meta", "workspace")
        .and_then(|m| m.get("slug"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let mut seeds = BTreeSet::new();
    if let Some((lid, _)) = find_active_lineage(snap) {
        seeds.insert(lid.to_string());
    }
    if let Some(stmt) = find_current_statement(snap) {
        if let Some(lid) = stmt.get("lineage_id").and_then(Value::as_str) {
            seeds.insert(lid.to_string());
        }
        if let Some(cid) = stmt.get("candidate_id").and_then(Value::as_str)
            && let Some(cand) = snap.get_record("problem_candidate", cid)
            && let Some(lid) = cand.get("lineage_id").and_then(Value::as_str)
        {
            seeds.insert(lid.to_string());
        }
    }
    if let Some(val) = find_active_problem_value(snap)
        && let Some(lid) = val.get("lineage_id").and_then(Value::as_str)
    {
        seeds.insert(lid.to_string());
    }
    collect_lineage_closure(snap, workspace_slug, &seeds)
}

pub(crate) fn resolve_objection_lineage_id(
    snap: &StoreSnapshot,
    objection: &Value,
) -> Option<String> {
    if let Some(lid) = objection
        .get("lineage_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(lid.to_string());
    }
    let scope = objection.get("scope").and_then(Value::as_object)?;
    if let Some(lid) = scope
        .get("lineage_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(lid.to_string());
    }
    if scope.get("kind").and_then(Value::as_str) == Some("candidate")
        && let Some(cid) = scope.get("candidate_id").and_then(Value::as_str)
        && let Some(cand) = snap.get_record("problem_candidate", cid)
        && let Some(lid) = cand.get("lineage_id").and_then(Value::as_str)
    {
        return Some(lid.to_string());
    }
    None
}

pub(crate) fn resolve_active_lineage_current_standing(
    snap: &StoreSnapshot,
) -> Option<OriginStanding> {
    let (_, rec) = find_active_lineage(snap)?;
    serde_json::from_value(rec.get("current_standing")?.clone()).ok()
}

pub(crate) fn compute_lineage_digest(rec: &Value) -> CoreResult<String> {
    if let Some(existing) = rec
        .get("lineage_digest")
        .and_then(Value::as_str)
        .filter(|d| validate_sha256_hex(d).is_ok())
    {
        return Ok(existing.to_string());
    }
    compute_canonical_digest(rec)
}

pub(crate) fn compute_v8_subject_digests(
    statement: Option<&Value>,
    value_rec: Option<&Value>,
    lineage_rec: Option<&Value>,
    candidates: &BTreeMap<String, Value>,
    carried_imports: &BTreeMap<String, Value>,
) -> CoreResult<Value> {
    let statement_digest = match statement {
        Some(stmt) => Some(compute_statement_digest(stmt)?),
        None => None,
    };
    let value_digest = match value_rec {
        Some(val) => Some(compute_canonical_digest(val)?),
        None => None,
    };
    let lineage_digest = match lineage_rec {
        Some(lin) => Some(compute_lineage_digest(lin)?),
        None => None,
    };
    let candidate_set_digest = compute_candidate_set_digest(candidates)?;
    let carry_set_digest = compute_carry_set_digest(carried_imports)?;
    Ok(json!({
        "statement_digest": statement_digest,
        "value_digest": value_digest,
        "lineage_digest": lineage_digest,
        "candidate_set_digest": candidate_set_digest,
        "carry_set_digest": carry_set_digest,
    }))
}

pub(crate) fn compute_v8_subject_digests_from_snapshot(snap: &StoreSnapshot) -> CoreResult<Value> {
    let stmt = find_current_statement(snap);
    let val = find_active_problem_value(snap);
    let lin = find_active_lineage(snap).map(|(_, rec)| rec);
    let candidates = find_current_candidates(snap);
    let carried = snap.list_kind("problem_objection_carry");
    compute_v8_subject_digests(stmt.as_ref(), val, lin, &candidates, &carried)
}

pub(crate) fn find_active_closed_report(snap: &StoreSnapshot) -> Option<(&str, &Value)> {
    let reports = snap.records.get("problem_report")?;
    let mut latest_closed: Option<((usize, usize), &str, &Value)> = None;
    for (rid, stored) in reports {
        if stored.value.get("terminal_outcome").and_then(Value::as_str)
            != Some(TERMINAL_OUTCOME_CLOSED_NO_OPEN_PROBLEM)
        {
            continue;
        }
        let pos = find_record_event_order(snap, "problem_report", rid);
        if latest_closed.is_none_or(|(bpos, bid, _)| (pos, rid.as_str()) > (bpos, bid)) {
            latest_closed = Some((pos, rid.as_str(), &stored.value));
        }
    }
    let (closed_pos, closed_id, closed_rec) = latest_closed?;
    for (event_idx, event) in snap.events.iter().enumerate() {
        for (change_idx, change) in event.changes.iter().enumerate() {
            if (event_idx, change_idx) <= closed_pos {
                continue;
            }
            match change.kind.as_str() {
                "problem_statement" => return None,
                "problem_decision"
                    if change.value.get("action").and_then(Value::as_str) == Some("revise") =>
                {
                    return None;
                }
                "problem_lineage"
                    if change
                        .value
                        .get("reopen_from_report_id")
                        .and_then(Value::as_str)
                        == Some(closed_id) =>
                {
                    return None;
                }
                _ => {}
            }
        }
    }
    Some((closed_id, closed_rec))
}

pub(crate) fn compute_v8_slate_subject_digests(
    candidate_set_digest: &str,
    carry_set_digest: &str,
    lineage_digest: Option<&str>,
) -> Value {
    json!({
        "candidate_set_digest": candidate_set_digest,
        "carry_set_digest": carry_set_digest,
        "lineage_digest": lineage_digest,
    })
}

pub(crate) fn validate_correction_confirmation_ref(
    snap: &StoreSnapshot,
    obj: &Map<String, Value>,
    confirmed: bool,
) -> CoreResult<Option<String>> {
    let raw_ref = match obj.get("confirmation_review_id").filter(|v| !v.is_null()) {
        None => None,
        Some(v) => Some(
            v.as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    CoreError::Validation(
                        "correction_confirmation_required: field 'confirmation_review_id' must be a non-empty string"
                            .into(),
                    )
                })?
                .to_string(),
        ),
    };
    if !confirmed {
        return Ok(raw_ref);
    }
    let review_id = raw_ref.ok_or_else(|| {
        CoreError::Validation(
            "correction_confirmation_required: confirmed=true requires 'confirmation_review_id' referencing a ready independent value_review or review_adjudication"
                .into(),
        )
    })?;
    let review_rec = snap
        .get_record("value_review", &review_id)
        .or_else(|| snap.get_record("review_adjudication", &review_id))
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "correction_confirmation_required: unknown confirmation_review_id '{review_id}' (expected value_review or review_adjudication)"
            ))
        })?;
    let asg_id = review_rec
        .get("assignment_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "correction_confirmation_required: confirmation review '{review_id}' is missing assignment_id"
            ))
        })?;
    let st = assess_assignment_state(snap, asg_id).map_err(|e| {
        CoreError::Validation(format!(
            "correction_confirmation_required: failed to assess assignment '{asg_id}' for '{review_id}': {e}"
        ))
    })?;
    if st.get("ready").and_then(Value::as_bool) != Some(true) {
        return Err(CoreError::Validation(format!(
            "correction_confirmation_required: confirmation review '{review_id}' assignment '{asg_id}' is not ready"
        )));
    }
    let asg = snap
        .get_record("review_assignment", asg_id)
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "correction_confirmation_required: missing assignment '{asg_id}'"
            ))
        })?;
    let norm_reviewer =
        normalize_actor_id(asg.get("reviewer_id").and_then(Value::as_str).unwrap_or(""));
    if norm_reviewer.is_empty() {
        return Err(CoreError::Validation(format!(
            "correction_confirmation_required: confirmation assignment '{asg_id}' has empty reviewer_id"
        )));
    }
    let is_author = snap
        .get_record("problem_meta", "workspace")
        .and_then(|m| m.get("authors"))
        .and_then(Value::as_array)
        .is_some_and(|authors| {
            authors
                .iter()
                .filter_map(Value::as_str)
                .any(|a| normalize_actor_id(a) == norm_reviewer)
        });
    if is_author {
        return Err(CoreError::Validation(format!(
            "correction_confirmation_required: confirmation review '{review_id}' reviewer must not be a workspace author"
        )));
    }
    Ok(Some(review_id))
}

pub(crate) fn validate_problem_claim_correction_payload(
    snap: &StoreSnapshot,
    payload: &Value,
) -> CoreResult<(String, Value)> {
    let _ = snap
        .get_record("problem_meta", "workspace")
        .ok_or_else(|| {
            CoreError::Validation(
                "problem_not_initialized: run `exactory problem init` first".into(),
            )
        })?;
    let obj = payload.as_object().ok_or_else(|| {
        CoreError::Validation("problem claim correction payload must be a JSON object".into())
    })?;
    let id = obj
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CoreError::Validation("missing non-empty string 'id'".into()))?
        .to_string();
    if snap.get_record("problem_claim_correction", &id).is_some() {
        return Err(CoreError::Validation(format!(
            "record_conflict: immutable record 'problem_claim_correction/{id}' already exists"
        )));
    }
    let statement_id = obj
        .get("statement_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CoreError::Validation("missing non-empty string 'statement_id'".into()))?
        .to_string();
    if snap
        .get_record("problem_statement", &statement_id)
        .is_none()
    {
        return Err(CoreError::Validation(format!(
            "unknown problem_statement '{statement_id}'"
        )));
    }
    let effect_raw = obj
        .get("effect")
        .ok_or_else(|| CoreError::Validation("missing required field 'effect'".into()))?;
    let effect: PostFactEffect = serde_json::from_value(effect_raw.clone()).map_err(|_| {
        CoreError::Validation(format!(
            "invalid effect (expected one of: {})",
            POST_FACT_EFFECTS.join(", ")
        ))
    })?;
    let fact = obj
        .get("fact")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CoreError::Validation("missing non-empty string 'fact'".into()))?
        .to_string();
    let date = obj
        .get("date")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CoreError::Validation("missing non-empty string 'date'".into()))?
        .to_string();
    let source = obj
        .get("source")
        .ok_or_else(|| CoreError::Validation("missing 'source'".into()))?;
    validate_problem_evidence_entries(std::slice::from_ref(source))?;
    let confirmed = match obj.get("confirmed").filter(|v| !v.is_null()) {
        None => false,
        Some(v) => v
            .as_bool()
            .ok_or_else(|| CoreError::Validation("field 'confirmed' must be a boolean".into()))?,
    };
    let confirmation_review_id = validate_correction_confirmation_ref(snap, obj, confirmed)?;
    let mut stored = json!({
        "id": id,
        "protocol": PROBLEM_CLAIM_CORRECTION_PROTOCOL_V1,
        "statement_id": statement_id,
        "effect": effect.as_str(),
        "fact": fact,
        "date": date,
        "source": source,
        "confirmed": confirmed,
    });
    if let (Some(crid), Some(map)) = (confirmation_review_id, stored.as_object_mut()) {
        map.insert("confirmation_review_id".into(), Value::String(crid));
    }
    Ok((id, stored))
}

pub fn preview_problem_claim_correction(workspace: &Path, payload: &Value) -> CoreResult<Value> {
    let store = ResearchStore::open(workspace, false)?;
    let snap = store.load_snapshot()?;
    let (id, stored) = validate_problem_claim_correction_payload(&snap, payload)?;
    Ok(json!({
        "valid": true,
        "id": id,
        "record": stored,
    }))
}

pub fn record_problem_claim_correction(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let store = ResearchStore::open(workspace, false)?;
    let payload_for_tx = payload.clone();
    store.mutate(
        "problem.claim_correction",
        payload,
        expected_revision,
        request_id,
        |tx| {
            let snap = store.load_snapshot()?;
            let (id, stored) = validate_problem_claim_correction_payload(&snap, &payload_for_tx)?;
            put_immutable_record(tx, "problem_claim_correction", &id, stored.clone())?;
            Ok(stored)
        },
    )
}

pub(crate) fn effect_to_correction_status(
    effect: &str,
    confirmed: bool,
) -> CorrectionStandingStatus {
    match effect {
        "factual_correction" => CorrectionStandingStatus::ReassessmentRequired,
        "prior_work_found" => CorrectionStandingStatus::OpennessSuspended,
        "counterexample_found" => {
            if confirmed {
                CorrectionStandingStatus::RefutedConfirmed
            } else {
                CorrectionStandingStatus::AssertionSuspended
            }
        }
        "solved" => {
            if confirmed {
                CorrectionStandingStatus::SolvedConfirmed
            } else {
                CorrectionStandingStatus::OpenStandingSuspended
            }
        }
        _ => CorrectionStandingStatus::Clean,
    }
}

pub(crate) fn compute_correction_standing(
    snap: &StoreSnapshot,
    active_post_id: Option<&str>,
    current_statement_id: Option<&str>,
) -> CorrectionStanding {
    let mut worst = CorrectionStandingStatus::Clean;
    let mut active_fact_ids = BTreeSet::new();
    let mut consider = |id: &str, rec: &Value| {
        let Some(effect) = rec.get("effect").and_then(Value::as_str) else {
            return;
        };
        let confirmed = rec.get("confirmed").and_then(Value::as_bool) == Some(true);
        let st = effect_to_correction_status(effect, confirmed);
        if st != CorrectionStandingStatus::Clean {
            active_fact_ids.insert(id.to_string());
            if st > worst {
                worst = st;
            }
        }
    };
    let workspace_slug = snap
        .get_record("problem_meta", "workspace")
        .and_then(|m| m.get("slug"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let target_lineages = collect_target_lineage_ids(snap);
    let mut relevant_statement_ids = BTreeSet::new();
    if let Some(sid) = current_statement_id {
        relevant_statement_ids.insert(sid.to_string());
    }
    for (sid, srec) in snap.list_kind("problem_statement") {
        let stmt_lid = srec
            .get("lineage_id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                srec.get("candidate_id")
                    .and_then(Value::as_str)
                    .and_then(|cid| snap.get_record("problem_candidate", cid))
                    .and_then(|cand| cand.get("lineage_id"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
            });
        if let Some(lid) = stmt_lid
            && target_lineages.contains(&(workspace_slug.to_string(), lid))
        {
            relevant_statement_ids.insert(sid);
        }
    }
    let mut relevant_post_ids = BTreeSet::new();
    if let Some(pid) = active_post_id {
        relevant_post_ids.insert(pid.to_string());
    }
    for (pid, prec) in snap.list_kind("problem_post") {
        if let Some(sid) = prec.get("statement_id").and_then(Value::as_str)
            && relevant_statement_ids.contains(sid)
        {
            relevant_post_ids.insert(pid);
        }
    }
    if !relevant_post_ids.is_empty() {
        for (fid, rec) in snap.list_kind("problem_post_fact") {
            if rec
                .get("post_id")
                .and_then(Value::as_str)
                .is_some_and(|pid| relevant_post_ids.contains(pid))
            {
                consider(&fid, &rec);
            }
        }
    }
    if !relevant_statement_ids.is_empty() {
        for (cid, rec) in snap.list_kind("problem_claim_correction") {
            if rec
                .get("statement_id")
                .and_then(Value::as_str)
                .is_some_and(|sid| relevant_statement_ids.contains(sid))
            {
                consider(&cid, &rec);
            }
        }
    }
    CorrectionStanding {
        status: worst,
        active_fact_ids: active_fact_ids.into_iter().collect(),
    }
}

const HARNESS_ENVELOPE_KEYS: &[&str] = &["id", "attempt_id", "recorded_revision", "origin"];

fn sort_bar_ids_in_object(map: &mut Map<String, Value>) {
    if let Some(Value::Array(arr)) = map.get_mut("bar_ids")
        && arr.iter().all(Value::is_string)
    {
        arr.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    }
}

fn canonicalize_value_review_for_binding(
    obj: &Map<String, Value>,
    allow_role_alias: bool,
) -> CoreResult<Map<String, Value>> {
    let mut cleaned = obj.clone();
    for key in HARNESS_ENVELOPE_KEYS {
        cleaned.remove(*key);
    }
    if allow_role_alias {
        match (cleaned.get("stage"), cleaned.get("role")) {
            (Some(s), Some(r)) if s != r => {
                return Err(CoreError::Validation(
                    "review_output_mismatch: authenticated output 'role' conflicts with 'stage'"
                        .into(),
                ));
            }
            (None, Some(r)) => {
                let role_val = r.clone();
                cleaned.remove("role");
                cleaned.insert("stage".into(), role_val);
            }
            (Some(_), Some(_)) => {
                cleaned.remove("role");
            }
            _ => {}
        }
    }
    if !cleaned
        .get("stage")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
    {
        return Err(CoreError::Validation(
            "review_output_mismatch: reviewer output missing non-empty 'stage' or 'role'".into(),
        ));
    }
    sort_bar_ids_in_object(&mut cleaned);
    if let Some(Value::Object(val_map)) = cleaned.get_mut("value") {
        sort_bar_ids_in_object(val_map);
    }
    Ok(cleaned)
}

pub(crate) fn verify_v8_review_output_binding(
    authenticated_output: &Value,
    submitted: &Map<String, Value>,
) -> CoreResult<()> {
    let auth_obj = authenticated_output.as_object().ok_or_else(|| {
        CoreError::Validation(
            "review_output_mismatch: authenticated reviewer output must be a JSON object".into(),
        )
    })?;
    let auth_clean = canonicalize_value_review_for_binding(auth_obj, true)?;
    let sub_clean = canonicalize_value_review_for_binding(submitted, false)?;
    if auth_clean != sub_clean {
        let mut diff_keys = BTreeSet::new();
        for k in auth_clean.keys().chain(sub_clean.keys()) {
            if auth_clean.get(k) != sub_clean.get(k) {
                diff_keys.insert(k.clone());
            }
        }
        let keys_list: Vec<String> = diff_keys.into_iter().collect();
        return Err(CoreError::Validation(format!(
            "review_output_mismatch: authenticated reviewer output differs from submitted value_review on fields {keys_list:?}"
        )));
    }
    Ok(())
}

pub(crate) fn verify_v8_adjudication_output_binding(
    authenticated_output: &Value,
    submitted: &Map<String, Value>,
) -> CoreResult<()> {
    let auth_obj = authenticated_output.as_object().ok_or_else(|| {
        CoreError::Validation(
            "review_output_mismatch: authenticated adjudication output must be a JSON object"
                .into(),
        )
    })?;
    let mut auth_clean = auth_obj.clone();
    let mut sub_clean = submitted.clone();
    for key in HARNESS_ENVELOPE_KEYS {
        auth_clean.remove(*key);
        sub_clean.remove(*key);
    }
    for key in [
        "assignment_id",
        "objection_id",
        "disposition",
        "reason",
        "evidence",
    ] {
        if !auth_clean.contains_key(key) {
            return Err(CoreError::Validation(format!(
                "review_output_mismatch: authenticated adjudication output missing required field '{key}'"
            )));
        }
        if auth_clean.get(key) != sub_clean.get(key) {
            return Err(CoreError::Validation(format!(
                "review_output_mismatch: authenticated adjudication field '{key}' does not match submitted record"
            )));
        }
    }
    let auth_corr = auth_clean
        .get("correction_admissible")
        .unwrap_or(&Value::Null);
    let sub_corr = sub_clean
        .get("correction_admissible")
        .unwrap_or(&Value::Null);
    if auth_corr != sub_corr {
        return Err(CoreError::Validation(
            "review_output_mismatch: authenticated adjudication field 'correction_admissible' does not match submitted record"
                .into(),
        ));
    }
    auth_clean.remove("correction_admissible");
    sub_clean.remove("correction_admissible");
    if auth_clean != sub_clean {
        let mut diff_keys = BTreeSet::new();
        for k in auth_clean.keys().chain(sub_clean.keys()) {
            if auth_clean.get(k) != sub_clean.get(k) {
                diff_keys.insert(k.clone());
            }
        }
        let keys_list: Vec<String> = diff_keys.into_iter().collect();
        return Err(CoreError::Validation(format!(
            "review_output_mismatch: authenticated adjudication output differs from submitted record on fields {keys_list:?}"
        )));
    }
    Ok(())
}

pub(crate) fn derive_openness_standing(
    snap: &StoreSnapshot,
    is_beta_deferred: bool,
    correction: &CorrectionStanding,
) -> OpennessStanding {
    if matches!(
        correction.status,
        CorrectionStandingStatus::OpennessSuspended
            | CorrectionStandingStatus::SolvedConfirmed
            | CorrectionStandingStatus::OpenStandingSuspended
    ) {
        return OpennessStanding::Suspended;
    }
    if is_beta_deferred {
        return OpennessStanding::BetaVenueDeferred;
    }
    let Some(statement) = find_current_statement(snap) else {
        return OpennessStanding::Missing;
    };
    let Some(latest) = snap.find_latest_record("problem_openness") else {
        return OpennessStanding::Missing;
    };
    let Ok(stmt_digest) = compute_statement_digest(&statement) else {
        return OpennessStanding::Unresolved;
    };
    if latest.get("statement_digest").and_then(Value::as_str) != Some(stmt_digest.as_str()) {
        return OpennessStanding::Missing;
    }
    let outcome = latest
        .get("outcome")
        .or_else(|| latest.pointer("/finding/outcome"))
        .or_else(|| latest.get("verdict"))
        .and_then(Value::as_str);
    match outcome {
        Some("supported_open") => OpennessStanding::SupportedOpen,
        Some("already_solved") => OpennessStanding::AlreadySolved,
        Some("unresolved") => OpennessStanding::Unresolved,
        _ => OpennessStanding::Unresolved,
    }
}

fn parse_gain_standing(value_rec: Option<&Value>, key: &str) -> Option<GainStanding> {
    let raw = value_rec?.pointer(&format!("/gain_accounting/{key}/standing"))?;
    serde_json::from_value(raw.clone()).ok()
}

pub(crate) fn build_admission_projection_value(
    input: AdmissionProjectionInput<'_>,
) -> CoreResult<Value> {
    let meta = input
        .snap
        .get_record("problem_meta", "workspace")
        .ok_or_else(|| {
            CoreError::Validation(
                "problem_not_initialized: run `exactory problem init` first".into(),
            )
        })?;
    let workspace_slug = meta
        .get("slug")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let stmt = find_current_statement(input.snap);
    let statement_id = stmt
        .as_ref()
        .and_then(|s| s.get("id").and_then(Value::as_str))
        .map(str::to_string);
    let candidate_id = stmt
        .as_ref()
        .and_then(|s| s.get("candidate_id").and_then(Value::as_str))
        .map(str::to_string);
    let value_rec = find_active_problem_value(input.snap);
    let value_id = value_rec
        .and_then(|v| v.get("id").and_then(Value::as_str))
        .map(str::to_string);
    let active_lineage = find_active_lineage(input.snap);
    let lineage_id = active_lineage.map(|(id, _)| id.to_string());
    let origin_standing = active_lineage.and_then(|(_, rec)| {
        rec.get("origin_standing")
            .and_then(|v| serde_json::from_value::<OriginStanding>(v.clone()).ok())
    });
    let current_standing = active_lineage
        .and_then(|(_, rec)| {
            rec.get("current_standing")
                .and_then(|v| serde_json::from_value::<OriginStanding>(v.clone()).ok())
        })
        .unwrap_or(OriginStanding::EstablishedGround);
    let origin_order = active_lineage.and_then(|(_, rec)| {
        rec.get("origin_order")
            .and_then(|v| serde_json::from_value::<OriginOrder>(v.clone()).ok())
    });

    let statement_digest = match stmt.as_ref() {
        Some(s) => Some(compute_statement_digest(s)?),
        None => None,
    };
    let value_digest = match value_rec {
        Some(v) => Some(compute_canonical_digest(v)?),
        None => None,
    };
    let lineage_digest = match active_lineage {
        Some((_, rec)) => Some(compute_lineage_digest(rec)?),
        None => None,
    };
    let review_set_digest = if input.active_result_ids.is_empty() {
        None
    } else {
        let mut sorted = input.active_result_ids.to_vec();
        sorted.sort();
        Some(compute_canonical_digest(&json!(sorted))?)
    };

    let self_formulation_value = statement_id.as_deref().and_then(|sid| {
        find_latest_event_record(input.snap, "problem_assessment", |a| {
            a.get("statement_id").and_then(Value::as_str) == Some(sid)
        })
        .and_then(|(_, a)| {
            a.pointer("/grades/formulation_value")
                .and_then(Value::as_u64)
        })
        .and_then(|v| u8::try_from(v).ok())
    });
    let mut reviewer_formulation_values = Vec::new();
    let mut reviewer_naturalness_grades = Vec::new();
    for (_, rv) in input.active_result_reviews {
        if let Some(fv) = rv
            .pointer("/grades/formulation_value")
            .and_then(Value::as_u64)
        {
            if fv > MAX_FORMULATION_VALUE_GRADE {
                return Err(CoreError::Validation(format!(
                    "reviewer formulation_value {fv} exceeds 0..={MAX_FORMULATION_VALUE_GRADE}"
                )));
            }
            if let Ok(v) = u8::try_from(fv) {
                reviewer_formulation_values.push(v);
            }
        }
        if let Some(nat) = rv.pointer("/grades/naturalness").and_then(Value::as_u64) {
            if nat > MAX_FORMULATION_VALUE_GRADE {
                return Err(CoreError::Validation(format!(
                    "reviewer naturalness {nat} exceeds 0..={MAX_FORMULATION_VALUE_GRADE}"
                )));
            }
            if let Ok(v) = u8::try_from(nat) {
                reviewer_naturalness_grades.push(v);
            }
        }
    }
    let has_naturalness_zero_objection = input
        .unresolved_objections
        .iter()
        .any(|o| o.kind == ObjectionKind::NaturalnessZero);

    let latest_decision_action = input
        .snap
        .events
        .iter()
        .flat_map(|e| e.changes.iter())
        .filter(|c| c.kind == "problem_decision")
        .filter_map(|c| c.value.get("action").and_then(Value::as_str))
        .next_back();
    let already_posted = input.post_id.is_some();
    let is_superseded = input
        .posted_statement_id
        .as_deref()
        .zip(statement_id.as_deref())
        .is_some_and(|(posted_sid, curr_sid)| posted_sid != curr_sid);

    let admission_standing = if input.correction_standing.status != CorrectionStandingStatus::Clean
    {
        AdmissionStanding::SuspendedFactualCorrection
    } else if input.active_closed_report.is_some() && !already_posted {
        AdmissionStanding::ClosedWithoutOpenProblem
    } else if is_superseded {
        AdmissionStanding::Superseded
    } else if latest_decision_action == Some("withdraw")
        || input.openness_standing == OpennessStanding::AlreadySolved
    {
        AdmissionStanding::Rejected
    } else if input.min_obs_excluding_beta
        && input.rev_obs_empty
        && input.unresolved_objections.is_empty()
    {
        match current_standing {
            OriginStanding::ExploratoryNovelConcept => AdmissionStanding::AdmittedExploratory,
            OriginStanding::EstablishedGround => AdmissionStanding::AdmittedEstablished,
        }
    } else {
        AdmissionStanding::Pending
    };

    let mut blocking_codes: BTreeSet<String> = input
        .readiness
        .get("obligations")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| item.get("code").and_then(Value::as_str))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    if is_problem_review_v8(Some(input.review_protocol)) {
        if current_standing != OriginStanding::EstablishedGround {
            blocking_codes.insert("problem_exploratory_cannot_post".into());
        }
        let fv_below = self_formulation_value.is_some_and(|v| v < 2)
            || reviewer_formulation_values.iter().any(|&v| v < 2);
        if fv_below {
            blocking_codes.insert("problem_formulation_value_below_release_threshold".into());
        }
    }
    if input.correction_standing.status != CorrectionStandingStatus::Clean {
        blocking_codes.insert("problem_correction_standing_blocked".into());
    }
    if input.openness_standing != OpennessStanding::SupportedOpen {
        blocking_codes.insert("problem_openness_not_supported_open".into());
    }
    if !input.unresolved_objections.is_empty() {
        blocking_codes.insert("problem_objections_unresolved".into());
    }
    let blocking_vec: Vec<String> = blocking_codes.into_iter().collect();
    let eligible_for_external_release = admission_standing
        == AdmissionStanding::AdmittedEstablished
        && input.openness_standing == OpennessStanding::SupportedOpen
        && input.correction_standing.status == CorrectionStandingStatus::Clean
        && input.unresolved_objections.is_empty()
        && !already_posted
        && blocking_vec.is_empty();

    let terminal_report = if let Some((rid, rec)) = input.active_closed_report {
        TerminalReportProjection {
            report_id: Some(rid.to_string()),
            outcome: rec
                .get("terminal_outcome")
                .or_else(|| rec.get("outcome"))
                .and_then(Value::as_str)
                .map(str::to_string),
            termination_reason: rec
                .get("termination_reason")
                .and_then(Value::as_str)
                .map(str::to_string),
        }
    } else if let Some((rid, rec)) =
        find_latest_event_record(input.snap, "problem_report", |_| true)
    {
        TerminalReportProjection {
            report_id: Some(rid.to_string()),
            outcome: rec
                .get("terminal_outcome")
                .or_else(|| rec.get("outcome"))
                .and_then(Value::as_str)
                .map(str::to_string),
            termination_reason: rec
                .get("termination_reason")
                .and_then(Value::as_str)
                .map(str::to_string),
        }
    } else {
        TerminalReportProjection {
            report_id: None,
            outcome: None,
            termination_reason: None,
        }
    };

    let projection = AdmissionProjection {
        schema_version: ADMISSION_PROJECTION_SCHEMA_V1.into(),
        review_protocol: input.review_protocol.into(),
        workspace_slug,
        source_revision: input.snap.revision,
        subject: AdmissionSubject {
            candidate_id,
            statement_id,
            value_id,
            lineage_id,
            origin_standing,
            origin_order,
        },
        digests: AdmissionDigests {
            statement_digest,
            value_digest,
            lineage_digest,
            review_set_digest,
        },
        admission_standing,
        openness_standing: input.openness_standing,
        correction_standing: input.correction_standing,
        formulation_judgment: FormulationJudgment {
            self_formulation_value,
            reviewer_formulation_values,
            reviewer_naturalness_grades,
            has_naturalness_zero_objection,
            gain_standing: AdmissionGainStanding {
                investigation: parse_gain_standing(value_rec, "investigation_gain"),
                formulation: parse_gain_standing(value_rec, "formulation_gain"),
                resolution: parse_gain_standing(value_rec, "resolution_gain"),
            },
        },
        unresolved_objections: input.unresolved_objections,
        review_independence: ReviewIndependenceProjection {
            standing: input
                .readiness
                .get("independence_standing")
                .and_then(Value::as_str)
                .unwrap_or("unknown_isolation")
                .to_string(),
            is_author_family_disjoint: input
                .readiness
                .get("is_author_family_disjoint")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            auxiliary_claim_standing: input.auxiliary_claim_standing,
        },
        publication: PublicationProjection {
            eligible_for_external_release,
            already_posted,
            post_id: input.post_id,
            blocking_codes: blocking_vec,
        },
        terminal_report,
    };
    serde_json::to_value(projection).map_err(|e| CoreError::Json(e.to_string()))
}

pub fn build_problem_admission_projection(
    snap: &StoreSnapshot,
    artifacts: Option<&ArtifactStore>,
    verifier_dir_opt: Option<&Path>,
) -> CoreResult<Value> {
    let meta = snap
        .get_record("problem_meta", "workspace")
        .ok_or_else(|| {
            CoreError::Validation(
                "problem_not_initialized: run `exactory problem init` first".into(),
            )
        })?;
    let proto = meta
        .get("review_protocol")
        .and_then(Value::as_str)
        .unwrap_or(PROBLEM_REVIEW_PROTOCOL);
    if !is_problem_review_v8(Some(proto)) {
        return Err(CoreError::Validation(format!(
            "problem_admission_v8_required: {ADMISSION_PROJECTION_SCHEMA_V1} requires {PROBLEM_REVIEW_PROTOCOL_V8}, found '{proto}'"
        )));
    }
    crate::problem::compute_problem_admission_projection_from_snapshot(
        snap,
        artifacts,
        verifier_dir_opt,
    )
}

pub fn project_problem_admission(workspace: &Path) -> CoreResult<Value> {
    let store = ResearchStore::open(workspace, false)?;
    let artifacts = store.build_artifact_store();
    let snap = store.load_snapshot()?;
    build_problem_admission_projection(&snap, Some(&artifacts), None)
}
