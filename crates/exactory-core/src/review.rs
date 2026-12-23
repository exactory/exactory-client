use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use url::Url;

use crate::CLI_VERSION_STR;
use crate::error::{CoreError, CoreResult};
use crate::fs_atomic::{compute_sha256_hex, write_atomic_bytes};
use crate::problem::{
    PROBLEM_CHECKS, assess_rubric_grades, assess_rubric_potential, collect_latest_form_outcomes,
    compute_candidate_set_digest, find_current_candidates, find_current_statement,
    find_current_statement_in_tx,
};
use crate::problem_v7::{
    PROBLEM_CHECKS_V7, PROBLEM_REVIEW_PROTOCOL_V7, RUBRIC_CONTRACTS_V7, validate_community_size,
};
use crate::problem_v8::{
    PROBLEM_CHECKS_V8, RUBRIC_CONTRACTS_V8, SLATE_BLINDED_V8_CANDIDATE_FIELDS,
    compute_lineage_digest, compute_v8_slate_subject_digests, compute_v8_subject_digests,
    find_active_lineage_from_maps, find_active_value_from_maps, has_problem_review_v7_contracts,
    is_problem_review_v6_or_later_protocol, is_problem_review_v8,
    validate_v8_formulation_value_grade, validate_v8_independent_alternatives_array,
    validate_v8_omitted_formulation_choices, validate_v8_opportunity_abundance_assessment,
    verify_v8_adjudication_output_binding, verify_v8_review_output_binding,
};
use crate::settings::ThinkingLevel;
use crate::store::{
    ArtifactRef, ArtifactStore, OBJECTS_DIR_REL, ResearchStore, StoreEvent, StoreSnapshot, StoreTx,
    StoredRecord, compute_canonical_digest, encode_canonical_json,
    stream_regular_file_sha256_and_prefix, validate_sha256_hex,
};
use crate::update::is_executable_file;
use crate::validation::{DEFAULT_JSON_MAX_DEPTH, parse_strict_json};

pub const REVIEW_PROTOCOL: &str = "exactory-independent-review-v1";
pub const PROBLEM_REVIEW_PROTOCOL: &str = "exactory-problem-review-v5";
pub const PROBLEM_REVIEW_PROTOCOL_V6: &str = "exactory-problem-review-v6";
pub const FIRST_QUESTION_CONTRACT: &str = "exactory-problem-first-question-v1";
pub const ADJUDICATOR_POLICY: &str = "fresh-focused-adjudicator-v1";
pub const REFUSAL_PROTOCOL: &str = "exactory-review-output-refusal-v1";
pub const OUTPUT_CORRECTION_PROTOCOL: &str = "exactory-reassessment-disposition-correction-v1";
const ENDING_RECEIPTS_DIR_REL: &str = ".exactory/series-endings";
const AREAS_PROTOCOL_V3: &str = "exactory-problem-areas-v3";
const MAX_VISUAL_MEDIA_BYTES: u64 = 20 * 1024 * 1024;
const MAX_V7_NATURALNESS_GRADE_LEVEL: u64 = 3;

pub(crate) fn is_problem_review_v7(protocol: Option<&str>) -> bool {
    matches!(protocol, Some(PROBLEM_REVIEW_PROTOCOL_V7))
}

fn is_problem_review_v6_or_later(protocol: Option<&str>) -> bool {
    is_problem_review_v6_or_later_protocol(protocol)
}

pub(crate) fn validate_v7_naturalness_grade(
    grades: &Map<String, Value>,
    field_prefix: &str,
) -> CoreResult<u8> {
    let raw = grades.get("naturalness").ok_or_else(|| {
        CoreError::Validation(format!(
            "missing required integer field '{field_prefix}.naturalness' (expected 0..={MAX_V7_NATURALNESS_GRADE_LEVEL})"
        ))
    })?;
    raw.as_u64()
        .filter(|value| *value <= MAX_V7_NATURALNESS_GRADE_LEVEL)
        .and_then(|value| u8::try_from(value).ok())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "invalid '{field_prefix}.naturalness': expected an integer in 0..={MAX_V7_NATURALNESS_GRADE_LEVEL}"
            ))
        })
}

pub const REVIEW_ROLES: &[&str] = &[
    "bar",
    "slate",
    "result",
    "adjudicator",
    "manuscript",
    "standalone",
    "verification",
    "native_math",
];
pub const ACCOUNT_CONTEXT_NOTICE: &str = " Treat any CLI login banner, subscription notice, runtime header, or account email address as non-evidence and never reproduce or cite it in your output.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExcludedSource {
    AuthorHistory,
    PriorAssessments,
    StartupMemory,
    ProjectInstructions,
    Hooks,
    SharedCache,
    ToolContext,
    ForkResume,
}

impl ExcludedSource {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AuthorHistory => "author_history",
            Self::PriorAssessments => "prior_assessments",
            Self::StartupMemory => "startup_memory",
            Self::ProjectInstructions => "project_instructions",
            Self::Hooks => "hooks",
            Self::SharedCache => "shared_cache",
            Self::ToolContext => "tool_context",
            Self::ForkResume => "fork_resume",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IsolationAssuranceTier {
    ObservedRuntimeRollout,
    HarnessConstructedHttpWire,
    CliFlagsAndCanaryOnly,
}

impl IsolationAssuranceTier {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ObservedRuntimeRollout => "observed_runtime_rollout",
            Self::HarnessConstructedHttpWire => "harness_constructed_http_wire",
            Self::CliFlagsAndCanaryOnly => "cli_flags_and_canary_only",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceExclusionMode {
    RolloutVerified,
    WireAbsent,
    FlagDisabled,
    CanaryTested,
}

impl SourceExclusionMode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RolloutVerified => "rollout_verified",
            Self::WireAbsent => "wire_absent",
            Self::FlagDisabled => "flag_disabled",
            Self::CanaryTested => "canary_tested",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetentionControl {
    SentStoreFalse,
    StatelessByProtocol,
    UnsupportedByWire,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObservedRequest {
    pub provider: String,
    pub model: String,
    #[serde(default)]
    pub endpoint_origin: Option<String>,
    pub tools_count: usize,
    pub retention_control: RetentionControl,
    #[serde(default)]
    pub serialized_request_sha256: Option<String>,
    #[serde(default)]
    pub command_argv: Option<Vec<String>>,
    #[serde(default)]
    pub allowlisted_env_keys: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContextEvidence {
    pub input_verified: bool,
    pub isolation_assurance_tier: IsolationAssuranceTier,
    #[serde(default)]
    pub serialized_request_sha256: Option<String>,
    #[serde(default)]
    pub rollout_verified: Option<bool>,
    #[serde(default)]
    pub fresh_temp_dir: Option<bool>,
    #[serde(default)]
    pub canary_clean: Option<bool>,
    #[serde(default)]
    pub email_leak_clean: Option<bool>,
    #[serde(default)]
    pub details: Map<String, Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReviewAdapterSpec {
    pub adapter_id: &'static str,
    pub is_http: bool,
    pub stripped_endpoint_suffixes: &'static [&'static str],
    pub assurance_tier: IsolationAssuranceTier,
    pub exclusion_matrix: &'static [(ExcludedSource, SourceExclusionMode)],
}

const OPENAI_RESPONSES_SUFFIXES: &[&str] = &["/v1/responses", "/responses"];
const ANTHROPIC_MESSAGES_SUFFIXES: &[&str] = &["/v1/messages", "/messages"];
const GEMINI_OPENAI_COMPAT_SUFFIXES: &[&str] = &["/v1/chat/completions", "/chat/completions"];

const HTTP_WIRE_EXCLUSION_MATRIX: &[(ExcludedSource, SourceExclusionMode)] = &[
    (
        ExcludedSource::AuthorHistory,
        SourceExclusionMode::WireAbsent,
    ),
    (
        ExcludedSource::PriorAssessments,
        SourceExclusionMode::WireAbsent,
    ),
    (
        ExcludedSource::StartupMemory,
        SourceExclusionMode::WireAbsent,
    ),
    (
        ExcludedSource::ProjectInstructions,
        SourceExclusionMode::WireAbsent,
    ),
    (ExcludedSource::Hooks, SourceExclusionMode::WireAbsent),
    (ExcludedSource::SharedCache, SourceExclusionMode::WireAbsent),
    (ExcludedSource::ToolContext, SourceExclusionMode::WireAbsent),
    (ExcludedSource::ForkResume, SourceExclusionMode::WireAbsent),
];

const CLAUDE_CLI_EXCLUSION_MATRIX: &[(ExcludedSource, SourceExclusionMode)] = &[
    (
        ExcludedSource::AuthorHistory,
        SourceExclusionMode::FlagDisabled,
    ),
    (
        ExcludedSource::PriorAssessments,
        SourceExclusionMode::FlagDisabled,
    ),
    (
        ExcludedSource::StartupMemory,
        SourceExclusionMode::FlagDisabled,
    ),
    (
        ExcludedSource::ProjectInstructions,
        SourceExclusionMode::CanaryTested,
    ),
    (ExcludedSource::Hooks, SourceExclusionMode::FlagDisabled),
    (
        ExcludedSource::SharedCache,
        SourceExclusionMode::FlagDisabled,
    ),
    (
        ExcludedSource::ToolContext,
        SourceExclusionMode::FlagDisabled,
    ),
    (
        ExcludedSource::ForkResume,
        SourceExclusionMode::FlagDisabled,
    ),
];

const CODEX_ROLLOUT_EXCLUSION_MATRIX: &[(ExcludedSource, SourceExclusionMode)] = &[
    (
        ExcludedSource::AuthorHistory,
        SourceExclusionMode::RolloutVerified,
    ),
    (
        ExcludedSource::PriorAssessments,
        SourceExclusionMode::RolloutVerified,
    ),
    (
        ExcludedSource::StartupMemory,
        SourceExclusionMode::RolloutVerified,
    ),
    (
        ExcludedSource::ProjectInstructions,
        SourceExclusionMode::RolloutVerified,
    ),
    (ExcludedSource::Hooks, SourceExclusionMode::RolloutVerified),
    (
        ExcludedSource::SharedCache,
        SourceExclusionMode::RolloutVerified,
    ),
    (
        ExcludedSource::ToolContext,
        SourceExclusionMode::RolloutVerified,
    ),
    (
        ExcludedSource::ForkResume,
        SourceExclusionMode::RolloutVerified,
    ),
];

pub const REVIEW_ADAPTER_SPECS: &[ReviewAdapterSpec] = &[
    ReviewAdapterSpec {
        adapter_id: "openai_responses",
        is_http: true,
        stripped_endpoint_suffixes: OPENAI_RESPONSES_SUFFIXES,
        assurance_tier: IsolationAssuranceTier::HarnessConstructedHttpWire,
        exclusion_matrix: HTTP_WIRE_EXCLUSION_MATRIX,
    },
    ReviewAdapterSpec {
        adapter_id: "openai_responses_v1",
        is_http: true,
        stripped_endpoint_suffixes: OPENAI_RESPONSES_SUFFIXES,
        assurance_tier: IsolationAssuranceTier::HarnessConstructedHttpWire,
        exclusion_matrix: HTTP_WIRE_EXCLUSION_MATRIX,
    },
    ReviewAdapterSpec {
        adapter_id: "anthropic_messages",
        is_http: true,
        stripped_endpoint_suffixes: ANTHROPIC_MESSAGES_SUFFIXES,
        assurance_tier: IsolationAssuranceTier::HarnessConstructedHttpWire,
        exclusion_matrix: HTTP_WIRE_EXCLUSION_MATRIX,
    },
    ReviewAdapterSpec {
        adapter_id: "gemini_openai_compat",
        is_http: true,
        stripped_endpoint_suffixes: GEMINI_OPENAI_COMPAT_SUFFIXES,
        assurance_tier: IsolationAssuranceTier::HarnessConstructedHttpWire,
        exclusion_matrix: HTTP_WIRE_EXCLUSION_MATRIX,
    },
    ReviewAdapterSpec {
        adapter_id: "claude_cli_v1",
        is_http: false,
        stripped_endpoint_suffixes: &[],
        assurance_tier: IsolationAssuranceTier::CliFlagsAndCanaryOnly,
        exclusion_matrix: CLAUDE_CLI_EXCLUSION_MATRIX,
    },
    ReviewAdapterSpec {
        adapter_id: "codex_cli_v1",
        is_http: false,
        stripped_endpoint_suffixes: &[],
        assurance_tier: IsolationAssuranceTier::ObservedRuntimeRollout,
        exclusion_matrix: CODEX_ROLLOUT_EXCLUSION_MATRIX,
    },
    ReviewAdapterSpec {
        adapter_id: "codex_cli_framed_v1",
        is_http: false,
        stripped_endpoint_suffixes: &[],
        assurance_tier: IsolationAssuranceTier::ObservedRuntimeRollout,
        exclusion_matrix: CODEX_ROLLOUT_EXCLUSION_MATRIX,
    },
    ReviewAdapterSpec {
        adapter_id: "codex_cli_visual_v1",
        is_http: false,
        stripped_endpoint_suffixes: &[],
        assurance_tier: IsolationAssuranceTier::ObservedRuntimeRollout,
        exclusion_matrix: CODEX_ROLLOUT_EXCLUSION_MATRIX,
    },
];

pub const REVIEW_ADAPTERS: &[&str] = &[
    "openai_responses",
    "openai_responses_v1",
    "anthropic_messages",
    "gemini_openai_compat",
    "claude_cli_v1",
    "codex_cli_v1",
    "codex_cli_framed_v1",
    "codex_cli_visual_v1",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelLineage {
    pub model_family: String,
    pub serving_provider: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PanelReviewerLineage {
    pub reviewer_id: String,
    pub lineage: ModelLineage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PerformerIndependence {
    IndependentRoute,
    IsolatedSameFamily,
    SessionOnly,
}

impl PerformerIndependence {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::IndependentRoute => "independent_route",
            Self::IsolatedSameFamily => "isolated_same_family",
            Self::SessionOnly => "session_only",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IndependenceStanding {
    CrossFamilyAttested,
    SingleFamilyDegraded,
    Bypassed,
    UnknownIsolation,
    Contaminated,
}

impl IndependenceStanding {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CrossFamilyAttested => "cross_family_attested",
            Self::SingleFamilyDegraded => "single_family_degraded",
            Self::Bypassed => "bypassed",
            Self::UnknownIsolation => "unknown_isolation",
            Self::Contaminated => "contaminated",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PanelIndependence {
    pub standing: IndependenceStanding,
    pub is_author_family_disjoint: bool,
}

#[must_use]
pub fn find_review_adapter_spec(adapter_id: &str) -> Option<&'static ReviewAdapterSpec> {
    let trimmed = adapter_id.trim();
    REVIEW_ADAPTER_SPECS
        .iter()
        .find(|spec| spec.adapter_id == trimmed)
}

#[must_use]
pub fn format_exclusion_matrix_json(spec: &ReviewAdapterSpec) -> Value {
    let mut map = Map::with_capacity(spec.exclusion_matrix.len());
    for (source, mode) in spec.exclusion_matrix {
        map.insert(
            source.as_str().to_string(),
            Value::String(mode.as_str().to_string()),
        );
    }
    Value::Object(map)
}

pub fn validate_authoring_provenance(value: &Value) -> CoreResult<Vec<ModelLineage>> {
    let entries = value
        .as_array()
        .ok_or_else(|| CoreError::Validation("authoring_provenance must be a JSON array".into()))?;
    let mut lineages = Vec::with_capacity(entries.len());
    for (idx, item) in entries.iter().enumerate() {
        let obj = require_obj(item, &format!("authoring_provenance[{idx}]"))?;
        let model_family = require_str(obj, "model_family")?.to_ascii_lowercase();
        let serving_provider = require_str(obj, "serving_provider")?.to_ascii_lowercase();
        lineages.push(ModelLineage {
            model_family,
            serving_provider,
        });
    }
    Ok(lineages)
}

#[must_use]
pub(crate) fn format_authoring_provenance_value(lineages: &[ModelLineage]) -> Value {
    Value::Array(
        lineages
            .iter()
            .map(|entry| {
                json!({
                    "model_family": entry.model_family.trim().to_ascii_lowercase(),
                    "serving_provider": entry.serving_provider.trim().to_ascii_lowercase(),
                })
            })
            .collect(),
    )
}

#[must_use]
pub(crate) fn merge_authoring_provenance_lineages(
    primary: &[ModelLineage],
    secondary: &[ModelLineage],
) -> Vec<ModelLineage> {
    let mut seen = BTreeSet::new();
    let mut merged = Vec::with_capacity(primary.len() + secondary.len());
    for entry in primary.iter().chain(secondary.iter()) {
        let model_family = entry.model_family.trim().to_ascii_lowercase();
        let serving_provider = entry.serving_provider.trim().to_ascii_lowercase();
        if seen.insert((model_family.clone(), serving_provider.clone())) {
            merged.push(ModelLineage {
                model_family,
                serving_provider,
            });
        }
    }
    merged
}

#[must_use]
pub fn resolve_model_lineage(
    adapter_id: &str,
    model: &str,
    endpoint: Option<&str>,
) -> ModelLineage {
    let normalized_model = model.trim().to_ascii_lowercase();
    let is_openai_reasoning = ["o1", "o3", "o4"].into_iter().any(|prefix| {
        normalized_model == prefix
            || normalized_model
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with('-'))
    });
    let model_family = if normalized_model.starts_with("gpt-") || is_openai_reasoning {
        "openai"
    } else if normalized_model.starts_with("claude-") {
        "anthropic"
    } else if normalized_model.starts_with("gemini-") {
        "google"
    } else {
        "unknown"
    };

    let trimmed_adapter = adapter_id.trim();
    let default_host_and_provider = match trimmed_adapter {
        "openai_responses" | "openai_responses_v1" => Some(("api.openai.com", "openai")),
        "anthropic_messages" => Some(("api.anthropic.com", "anthropic")),
        "gemini_openai_compat" => Some(("generativelanguage.googleapis.com", "google")),
        _ => None,
    };
    let serving_provider = match default_host_and_provider {
        Some((expected_host, default_provider)) => {
            match endpoint.map(str::trim).filter(|raw| !raw.is_empty()) {
                None => default_provider.to_string(),
                Some(raw_endpoint) => match Url::parse(raw_endpoint)
                    .ok()
                    .and_then(|parsed| parsed.host_str().map(str::to_string))
                    .map(|host| host.trim_end_matches('.').to_ascii_lowercase())
                    .filter(|host| !host.is_empty())
                {
                    Some(normalized_host) if normalized_host == expected_host => {
                        default_provider.to_string()
                    }
                    Some(normalized_host) => normalized_host,
                    None => "unknown".to_string(),
                },
            }
        }
        None => match trimmed_adapter {
            "codex_cli_v1" | "codex_cli_framed_v1" | "codex_cli_visual_v1" => "codex_cli",
            "claude_cli_v1" => "claude_cli",
            _ => "unknown",
        }
        .to_string(),
    };
    ModelLineage {
        model_family: model_family.to_string(),
        serving_provider,
    }
}

#[must_use]
pub fn classify_panel_independence(
    reviewers: &[PanelReviewerLineage],
    authors: &[ModelLineage],
    is_actor_isolated: bool,
    is_bypassed: bool,
    is_contaminated: bool,
    is_route_verified: bool,
) -> PanelIndependence {
    let mut author_families = BTreeSet::new();
    let mut has_unknown_author = false;
    for author in authors {
        let family = author.model_family.trim().to_ascii_lowercase();
        if family.is_empty() || family == "unknown" {
            has_unknown_author = true;
        } else {
            author_families.insert(family);
        }
    }
    let normalized_reviewers: Vec<(String, String)> = reviewers
        .iter()
        .map(|reviewer| {
            (
                reviewer.lineage.model_family.trim().to_ascii_lowercase(),
                reviewer
                    .lineage
                    .serving_provider
                    .trim()
                    .to_ascii_lowercase(),
            )
        })
        .collect();
    let is_author_family_disjoint = !has_unknown_author
        && !author_families.is_empty()
        && !normalized_reviewers.is_empty()
        && normalized_reviewers.iter().all(|(family, _)| {
            !family.is_empty() && family != "unknown" && !author_families.contains(family)
        });

    let standing = if is_contaminated {
        IndependenceStanding::Contaminated
    } else if is_bypassed {
        IndependenceStanding::Bypassed
    } else if !is_route_verified || !is_actor_isolated {
        IndependenceStanding::UnknownIsolation
    } else {
        let distinct_families: BTreeSet<&str> = normalized_reviewers
            .iter()
            .map(|(family, _)| family.as_str())
            .filter(|family| !family.is_empty() && *family != "unknown")
            .collect();
        let distinct_providers: BTreeSet<&str> = normalized_reviewers
            .iter()
            .map(|(_, provider)| provider.as_str())
            .filter(|provider| !provider.is_empty() && *provider != "unknown")
            .collect();
        let has_non_author_family = !has_unknown_author
            && !author_families.is_empty()
            && distinct_families
                .iter()
                .any(|family| !author_families.contains(*family));
        if distinct_families.len() >= 2 && distinct_providers.len() >= 2 && has_non_author_family {
            IndependenceStanding::CrossFamilyAttested
        } else {
            IndependenceStanding::SingleFamilyDegraded
        }
    };
    PanelIndependence {
        standing,
        is_author_family_disjoint,
    }
}

const CONTAMINATION_ISSUE_CODES: &[&str] = &[
    "account_context_email_leak",
    "canary_leak",
    "excluded_control_exposed",
    "excluded_source_leak",
];
const ISOLATION_BOOLEAN_FIELDS: &[&str] = &[
    "rollout_verified",
    "fresh_temp_dir",
    "canary_clean",
    "email_leak_clean",
];
const REVIEW_RUN_PASSTHROUGH_FIELDS: &[&str] = &[
    "observed_request",
    "exclusion_matrix",
    "prompt_template_id",
    "prompt_template_sha256",
];
pub const EXCLUDED_SOURCES: &[&str] = &[
    "author_history",
    "prior_assessments",
    "startup_memory",
    "project_instructions",
    "hooks",
    "shared_cache",
    "tool_context",
    "fork_resume",
];
pub const ATTEMPT_STATUSES: &[&str] = &["failed", "incomplete", "completed"];
pub const CONTEXT_EVENT_KINDS: &[&str] = &[
    "contamination",
    "observation",
    "route_retired",
    "delivery_limit",
];
pub const VALUE_STATUSES: &[&str] = &["sufficient", "insufficient", "unresolved"];
pub const ADEQUACY_VALUES: &[&str] = &["adequate", "inadequate", "unresolved", "not_assessed"];
pub const STUDY_ASSURANCE_CHECKS: &[&str] = &[
    "impact",
    "demand",
    "novelty_risk",
    "feasibility",
    "distinctness",
    "continuity",
    "grand_challenge",
    "q1_venue",
    "stop",
];
pub const OBJECTION_FINDING_STATUSES: &[&str] = &["resolved", "continuing", "contested"];
pub const ADJUDICATION_DISPOSITIONS: &[&str] =
    &["upheld", "not_upheld", "unresolved", "not_binding"];
pub const CORRECTION_KINDS: &[&str] = &["misreading", "omission"];
pub const CONTRACT_CHECKS: &[&str] = &[
    "evidence.shape",
    "evidence.fulltext",
    "evidence.locator",
    "review.shape",
    "review.session_turn",
    "review.value",
    "review.objections",
    "review.reassessment",
    "review.support",
    "review.source_requests",
    "review.evidence_delivery",
    "review.staged_final",
    "review.staged_page",
    "review.staged_task",
    "adjudication.shape",
    "adjudication.reassessment",
    "adjudication.evidence_delivery",
    "verification.parts",
    "native.output",
    "openness.finding",
];
const FORBIDDEN_PROMPT_KEYS: &[&str] = &["prompt", "system_prompt", "raw_prompt", "instructions"];
const SLATE_BLINDED_CANDIDATE_FIELDS: &[&str] = &[
    "notes",
    "disposition",
    "potential",
    "readiness",
    "expected_tie",
    "nearest_statements",
    "source",
];
const CANDIDATE_PREDECESSOR_ID_FIELDS: &[&str] = &[
    "form_id",
    "predecessor_id",
    "parent_form_id",
    "origin_form_id",
];

pub(crate) fn put_immutable_record(
    tx: &mut StoreTx,
    kind: &str,
    key: &str,
    value: Value,
) -> CoreResult<()> {
    if tx.get_record(kind, key).is_some() {
        return Err(CoreError::Validation(format!(
            "record_conflict: immutable record '{kind}/{key}' already exists"
        )));
    }
    tx.put_record(kind, key, value)
}

pub(crate) fn normalize_actor_id(raw: &str) -> String {
    raw.trim().to_ascii_lowercase()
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

pub(crate) fn validate_evidence_entries(entries: &[Value]) -> CoreResult<()> {
    for (idx, item) in entries.iter().enumerate() {
        let obj = require_obj(item, &format!("evidence[{idx}]"))?;
        if let Some(kind) = obj.get("kind").and_then(Value::as_str) {
            match kind {
                "source" => {
                    let link = obj.get("link").and_then(Value::as_object).ok_or_else(|| {
                        CoreError::Validation(format!(
                            "evidence.shape: evidence[{idx}] source entry missing link object"
                        ))
                    })?;
                    let _ = require_str(link, "version_id")?;
                    let _ = require_str(link, "source_id")?;
                    let _ = require_str(link, "locator")?;
                    let art = link.get("artifact").ok_or_else(|| {
                        CoreError::Validation(format!(
                            "evidence.shape: evidence[{idx}] source link missing artifact"
                        ))
                    })?;
                    let aref: ArtifactRef = serde_json::from_value(art.clone()).map_err(|e| {
                        CoreError::Validation(format!(
                            "evidence.shape: evidence[{idx}] invalid artifact: {e}"
                        ))
                    })?;
                    validate_sha256_hex(&aref.sha256)?;
                }
                "record" => {
                    let _ = require_str(obj, "record_kind")?;
                    let _ = require_str(obj, "id")?;
                    if let Some(digest) = obj.get("digest").and_then(Value::as_str) {
                        validate_sha256_hex(digest)?;
                    }
                }
                _ => {
                    return Err(CoreError::Validation(format!(
                        "evidence.shape: unsupported evidence kind '{kind}' at index {idx} (expected 'source', 'record', or bare ArtifactRef)"
                    )));
                }
            }
        } else {
            let aref: ArtifactRef = serde_json::from_value(item.clone()).map_err(|e| {
                CoreError::Validation(format!(
                    "evidence.shape: evidence[{idx}] must be an ArtifactRef, source link, or record ref: {e}"
                ))
            })?;
            validate_sha256_hex(&aref.sha256)?;
        }
    }
    Ok(())
}

fn collect_charged_calls_from_maps(
    records: &BTreeMap<String, BTreeMap<String, Value>>,
) -> BTreeSet<(String, String)> {
    let mut charged = BTreeSet::new();
    let pairs = [
        ("review_invocation", "review.invoke"),
        ("review_attempt", "review.invoke"),
        ("review_probe_invocation", "review.route_probe"),
        ("review_route_probe", "review.route_probe"),
        (
            "review_output_correction_invocation",
            "review.output_correction",
        ),
        ("review_output_correction", "review.output_correction"),
    ];
    for (kind, op) in pairs {
        if let Some(entries) = records.get(kind) {
            for (key, val) in entries {
                if kind == "review_attempt"
                    && val.get("origin").and_then(Value::as_str) == Some("imported")
                {
                    continue;
                }
                if op == "review.invoke"
                    && let Some(res_id) = val.get("reservation_id").and_then(Value::as_str)
                {
                    charged.insert(("review.task_reserve".to_string(), res_id.to_string()));
                } else {
                    charged.insert((op.to_string(), key.clone()));
                }
            }
        }
    }
    if let Some(reservations) = records.get("review_reservation") {
        for key in reservations.keys() {
            charged.insert(("review.task_reserve".to_string(), key.clone()));
        }
    }
    charged
}

fn snapshot_record_map(snapshot: &StoreSnapshot) -> BTreeMap<String, BTreeMap<String, Value>> {
    snapshot
        .records
        .iter()
        .map(|(k, m)| {
            (
                k.clone(),
                m.iter()
                    .map(|(rk, rv)| (rk.clone(), rv.value.clone()))
                    .collect(),
            )
        })
        .collect()
}

fn tx_charged_calls(tx: &StoreTx) -> BTreeSet<(String, String)> {
    let mut map = BTreeMap::new();
    for kind in [
        "review_invocation",
        "review_attempt",
        "review_probe_invocation",
        "review_route_probe",
        "review_output_correction_invocation",
        "review_output_correction",
        "review_reservation",
    ] {
        map.insert(kind.to_string(), tx.list_kind(kind));
    }
    collect_charged_calls_from_maps(&map)
}

fn check_and_admit_call_budget(tx: &StoreTx, op: &str, call_id: &str) -> CoreResult<()> {
    let charged = tx_charged_calls(tx);
    let key = (op.to_string(), call_id.to_string());
    if charged.contains(&key) {
        return Err(CoreError::Validation(format!(
            "record_conflict: call ({op}, {call_id}) is already charged"
        )));
    }
    if let Some(budget) = tx.get_record("review_budget", "store")
        && let Some(max_calls) = budget.get("max_calls").and_then(Value::as_u64)
        && (charged.len() as u64) + 1 > max_calls
    {
        return Err(CoreError::Validation(format!(
            "review_budget_exhausted: charged {} calls at limit {max_calls}",
            charged.len()
        )));
    }
    Ok(())
}

pub fn compute_budget_usage(snapshot: &StoreSnapshot) -> Value {
    let charged_count =
        collect_charged_calls_from_maps(&snapshot_record_map(snapshot)).len() as u64;
    let max_calls = snapshot
        .get_record("review_budget", "store")
        .and_then(|b| b.get("max_calls"))
        .and_then(Value::as_u64);
    let remaining = max_calls.map(|m| m.saturating_sub(charged_count));
    json!({
        "max_calls": max_calls,
        "charged_calls": charged_count,
        "remaining_calls": remaining,
    })
}

pub fn set_review_budget(
    workspace: &Path,
    max_calls: Option<u64>,
    reason: &str,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    if reason.trim().is_empty() {
        return Err(CoreError::Validation(
            "budget reason must not be empty".into(),
        ));
    }
    let payload = json!({ "max_calls": max_calls, "reason": reason.trim() });
    let store = ResearchStore::open(workspace, false)?;
    store.mutate(
        "review.budget",
        payload.clone(),
        expected_revision,
        request_id,
        |tx| {
            let charged = tx_charged_calls(tx).len() as u64;
            if let Some(limit) = max_calls
                && limit < charged
            {
                return Err(CoreError::Validation(format!(
                    "review_budget_below_charged: requested max_calls {limit} is below charged_calls {charged}"
                )));
            }
            let rec = json!({
                "id": "store",
                "max_calls": max_calls,
                "reason": reason.trim(),
                "charged_calls_at_update": charged,
            });
            tx.put_record("review_budget", "store", rec.clone())?;
            Ok(rec)
        },
    )
}

pub fn validate_route_binary_path(raw: &str) -> CoreResult<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CoreError::Usage("binary path must not be empty".into()));
    }
    let path = Path::new(trimmed);
    // Check raw segments alongside Path::components because Path::components normalizes interior '.' entries.
    let has_dot_component = path
        .components()
        .any(|comp| matches!(comp, Component::ParentDir | Component::CurDir))
        || trimmed
            .split(['/', '\\'])
            .any(|segment| segment == "." || segment == "..");
    if !path.is_absolute() || has_dot_component {
        return Err(CoreError::Usage(
            "binary path must be an absolute path without '.' or '..' components".into(),
        ));
    }
    if !is_executable_file(path) {
        return Err(CoreError::Usage(
            "binary path must point to an executable file".into(),
        ));
    }
    Ok(path.to_path_buf())
}

pub fn register_review_route(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_obj(&payload, "review route payload")?;
    let id = require_str(obj, "id")?.to_string();
    let adapter = require_enum(obj, "adapter", REVIEW_ADAPTERS)?.to_string();
    let model = require_str(obj, "model")?.to_string();
    let endpoint = require_str(obj, "endpoint")?.to_string();
    let mut configuration_map = obj
        .get("configuration")
        .and_then(Value::as_object)
        .cloned()
        .ok_or_else(|| {
            CoreError::Validation("field 'configuration' must be a JSON object".into())
        })?;
    if let Some(level_val) = configuration_map
        .get("thinking_level")
        .filter(|val| !val.is_null())
    {
        let raw_level = level_val.as_str().ok_or_else(|| {
            CoreError::Validation("invalid configuration.thinking_level: must be a string".into())
        })?;
        let trimmed_level = raw_level.trim().to_string();
        ThinkingLevel::parse_label(&trimmed_level).map_err(|err| {
            CoreError::Validation(format!("invalid configuration.thinking_level: {err}"))
        })?;
        configuration_map.insert("thinking_level".into(), Value::String(trimmed_level));
    }
    if let Some(binary_val) = configuration_map
        .get("binary_path")
        .filter(|val| !val.is_null())
    {
        let raw_binary = binary_val.as_str().ok_or_else(|| {
            CoreError::Validation("invalid configuration.binary_path: must be a string".into())
        })?;
        let trimmed_binary = raw_binary.trim().to_string();
        let _ = validate_route_binary_path(&trimmed_binary).map_err(|err| {
            CoreError::Validation(format!("invalid configuration.binary_path: {err}"))
        })?;
        configuration_map.insert("binary_path".into(), Value::String(trimmed_binary));
    }
    let configuration = Value::Object(configuration_map);

    let core = json!({
        "id": id,
        "adapter": adapter,
        "model": model,
        "endpoint": endpoint,
        "configuration": configuration,
    });
    let route_digest = compute_canonical_digest(&core)?;
    let mut rec = core;
    if let Some(m) = rec.as_object_mut() {
        m.insert("route_digest".into(), Value::String(route_digest));
        m.insert(
            "runtime_version".into(),
            Value::String(CLI_VERSION_STR.into()),
        );
    }

    let store = ResearchStore::open(workspace, false)?;
    store.mutate(
        "review.route",
        payload,
        expected_revision,
        request_id,
        |tx| {
            put_immutable_record(tx, "review_route", &id, rec.clone())?;
            Ok(rec)
        },
    )
}

pub(crate) fn has_contamination_signal(record: &Value) -> bool {
    if record
        .get("leaked_excluded_tokens")
        .and_then(Value::as_array)
        .is_some_and(|items| !items.is_empty())
    {
        return true;
    }
    let Some(evidence) = record.get("context_evidence").and_then(Value::as_object) else {
        return false;
    };
    if evidence.get("canary_clean").and_then(Value::as_bool) == Some(false)
        || evidence.get("email_leak_clean").and_then(Value::as_bool) == Some(false)
    {
        return true;
    }
    let issue_arrays = [
        evidence.get("issues").and_then(Value::as_array),
        evidence
            .get("details")
            .and_then(Value::as_object)
            .and_then(|details| details.get("issues"))
            .and_then(Value::as_array),
    ];
    issue_arrays.into_iter().flatten().any(|items| {
        items
            .iter()
            .filter_map(Value::as_str)
            .any(|code| CONTAMINATION_ISSUE_CODES.contains(&code))
    })
}

fn resolve_expected_retention_control(adapter_id: &str) -> Option<RetentionControl> {
    match adapter_id {
        "openai_responses" | "openai_responses_v1" => Some(RetentionControl::SentStoreFalse),
        "anthropic_messages" => Some(RetentionControl::StatelessByProtocol),
        "gemini_openai_compat"
        | "codex_cli_v1"
        | "codex_cli_framed_v1"
        | "codex_cli_visual_v1"
        | "claude_cli_v1" => Some(RetentionControl::UnsupportedByWire),
        _ => None,
    }
}

fn is_pre_tier_record(record: &Value) -> bool {
    record.get("isolation_assurance_tier").is_none() && record.get("observed_request").is_none()
}

fn resolve_route_adapter_spec(
    route: &Value,
    route_id: &str,
) -> CoreResult<&'static ReviewAdapterSpec> {
    let adapter = route
        .get("adapter")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CoreError::Validation(format!("review_route '{route_id}' is missing adapter"))
        })?;
    find_review_adapter_spec(adapter).ok_or_else(|| {
        CoreError::Validation(format!(
            "review_route '{route_id}' uses unsupported adapter '{adapter}'"
        ))
    })
}

type BorrowedRecordTable<'a> = Option<&'a BTreeMap<String, StoredRecord>>;

fn lookup_record_value<'a>(table: BorrowedRecordTable<'a>, key: &str) -> Option<&'a Value> {
    table.and_then(|map| map.get(key)).map(|rec| &rec.value)
}

fn contains_record_key(table: BorrowedRecordTable<'_>, key: &str) -> bool {
    table.is_some_and(|map| map.contains_key(key))
}

fn iter_record_values<'a>(table: BorrowedRecordTable<'a>) -> impl Iterator<Item = &'a Value> {
    table
        .into_iter()
        .flat_map(|map| map.values().map(|rec| &rec.value))
}

fn resolve_record_route_adapter<'a>(
    routes: BorrowedRecordTable<'a>,
    record: &Value,
    fallback_route_id: Option<&str>,
) -> Option<&'a str> {
    let route_id = record
        .get("route_id")
        .and_then(Value::as_str)
        .filter(|id| !id.trim().is_empty())
        .or(fallback_route_id)?;
    lookup_record_value(routes, route_id)?
        .get("adapter")?
        .as_str()
}

fn validate_optional_array_field(obj: &Map<String, Value>, field: &str) -> CoreResult<()> {
    if let Some(val) = obj.get(field)
        && !val.is_null()
        && !val.is_array()
    {
        return Err(CoreError::Validation(format!(
            "field '{field}' must be null or an array"
        )));
    }
    Ok(())
}

fn is_legacy_replay_eligible(
    record: &Value,
    route_adapter: Option<&str>,
    is_legacy_replay: bool,
) -> bool {
    is_legacy_replay
        && is_pre_tier_record(record)
        && route_adapter
            .and_then(find_review_adapter_spec)
            .is_some_and(|spec| {
                spec.assurance_tier != IsolationAssuranceTier::ObservedRuntimeRollout
                    && spec.adapter_id != "gemini_openai_compat"
            })
}

fn is_absent_null_or_true(value: Option<&Value>) -> bool {
    matches!(value, None | Some(Value::Null) | Some(Value::Bool(true)))
}

fn is_absent_null_or_false(value: Option<&Value>) -> bool {
    matches!(value, None | Some(Value::Null) | Some(Value::Bool(false)))
}

pub(crate) fn is_context_evidence_verified(
    record: &Value,
    route_adapter: Option<&str>,
    is_legacy_replay: bool,
) -> bool {
    if record.get("origin").and_then(Value::as_str) == Some("imported") {
        return false;
    }
    if has_contamination_signal(record) {
        return false;
    }
    match record.get("context_evidence") {
        Some(evidence) => {
            let Some(ev_obj) = evidence.as_object() else {
                return false;
            };
            let is_tier_compatible = match (ev_obj.get("isolation_assurance_tier"), route_adapter) {
                (Some(tier_val), Some(adapter)) => find_review_adapter_spec(adapter)
                    .is_some_and(|spec| tier_val.as_str() == Some(spec.assurance_tier.as_str())),
                (Some(_), None) => false,
                (None, _) => is_legacy_replay_eligible(record, route_adapter, is_legacy_replay),
            };
            let is_details_verified = match ev_obj.get("details") {
                None | Some(Value::Null) => true,
                Some(Value::Object(details)) => {
                    is_absent_null_or_true(details.get("input_verified"))
                }
                Some(_) => false,
            };
            let has_valid_isolation_flags = ISOLATION_BOOLEAN_FIELDS
                .iter()
                .all(|field| is_absent_null_or_true(ev_obj.get(*field)));
            ev_obj.get("input_verified") == Some(&Value::Bool(true))
                && is_tier_compatible
                && is_details_verified
                && has_valid_isolation_flags
        }
        None => is_legacy_replay_eligible(record, route_adapter, is_legacy_replay),
    }
}

fn validate_written_observed_request(
    raw_observed: &Value,
    expected_sha256: Option<Option<&str>>,
    status: &str,
    record_label: &str,
    spec: &ReviewAdapterSpec,
) -> CoreResult<()> {
    let raw_map = raw_observed.as_object().ok_or_else(|| {
        CoreError::Validation(format!(
            "invalid_observed_request: {record_label} observed_request must be a JSON object"
        ))
    })?;
    if let Some(tools_val) = raw_map.get("tools").filter(|val| !val.is_null())
        && !tools_val.as_array().is_some_and(Vec::is_empty)
    {
        return Err(CoreError::Validation(format!(
            "invalid_observed_request: {record_label} observed_request.tools must be an empty array when present"
        )));
    }
    if raw_map
        .get("previous_response_id")
        .is_some_and(|val| !val.is_null())
    {
        return Err(CoreError::Validation(format!(
            "invalid_observed_request: {record_label} observed_request.previous_response_id must be null or absent"
        )));
    }
    let expected_retention = resolve_expected_retention_control(spec.adapter_id);
    if expected_retention == Some(RetentionControl::SentStoreFalse)
        && !is_absent_null_or_false(raw_map.get("store"))
    {
        return Err(CoreError::Validation(format!(
            "invalid_observed_request: {record_label} observed_request.store must be false, null, or absent for adapter '{}'",
            spec.adapter_id
        )));
    }
    let parsed: ObservedRequest = serde_json::from_value(raw_observed.clone()).map_err(|err| {
        CoreError::Validation(format!(
            "invalid_observed_request: {record_label} observed_request is invalid: {err}"
        ))
    })?;
    if parsed.provider.trim().is_empty() {
        return Err(CoreError::Validation(format!(
            "invalid_observed_request: {record_label} observed_request.provider must not be empty"
        )));
    }
    if parsed.model.trim().is_empty() {
        return Err(CoreError::Validation(format!(
            "invalid_observed_request: {record_label} observed_request.model must not be empty"
        )));
    }
    if parsed.tools_count != 0 {
        return Err(CoreError::Validation(format!(
            "invalid_observed_request: {record_label} observed_request.tools_count must be 0"
        )));
    }
    if expected_retention != Some(parsed.retention_control) {
        return Err(CoreError::Validation(format!(
            "invalid_observed_request: {record_label} observed_request.retention_control is invalid for adapter '{}'",
            spec.adapter_id
        )));
    }
    if let Some(ref obs_sha) = parsed.serialized_request_sha256 {
        validate_sha256_hex(obs_sha).map_err(|err| {
            CoreError::Validation(format!(
                "invalid_observed_request: {record_label} observed_request.serialized_request_sha256 is invalid: {err}"
            ))
        })?;
    } else if spec.is_http && status == "completed" {
        return Err(CoreError::Validation(format!(
            "invalid_observed_request: {record_label} completed HTTP observed_request requires serialized_request_sha256"
        )));
    }
    if let Some(evidence_sha) = expected_sha256
        && parsed.serialized_request_sha256.as_deref() != evidence_sha
    {
        return Err(CoreError::Validation(format!(
            "invalid_observed_request: {record_label} observed_request.serialized_request_sha256 must match context_evidence.serialized_request_sha256"
        )));
    }
    Ok(())
}

fn validate_written_context_evidence(
    obj: &Map<String, Value>,
    status: &str,
    record_label: &str,
    spec: &ReviewAdapterSpec,
) -> CoreResult<()> {
    let raw_evidence = obj.get("context_evidence").filter(|val| !val.is_null());
    let Some(raw_evidence) = raw_evidence else {
        if status == "failed" {
            if let Some(raw_obs) = obj.get("observed_request").filter(|val| !val.is_null()) {
                validate_written_observed_request(raw_obs, None, status, record_label, spec)?;
            }
            return Ok(());
        }
        return Err(CoreError::Validation(format!(
            "missing_context_evidence: {record_label} with status '{status}' requires context_evidence"
        )));
    };
    let parsed: ContextEvidence = serde_json::from_value(raw_evidence.clone()).map_err(|err| {
        CoreError::Validation(format!(
            "invalid_context_evidence: {record_label} context_evidence is invalid: {err}"
        ))
    })?;
    if parsed.isolation_assurance_tier != spec.assurance_tier {
        return Err(CoreError::Validation(format!(
            "invalid_context_evidence: {record_label} isolation_assurance_tier '{}' does not match adapter '{}' tier '{}'",
            parsed.isolation_assurance_tier.as_str(),
            spec.adapter_id,
            spec.assurance_tier.as_str()
        )));
    }
    if let Some(ref evidence_sha) = parsed.serialized_request_sha256 {
        validate_sha256_hex(evidence_sha).map_err(|err| {
            CoreError::Validation(format!(
                "invalid_context_evidence: {record_label} context_evidence.serialized_request_sha256 is invalid: {err}"
            ))
        })?;
    }
    if status == "completed" {
        if !parsed.input_verified {
            return Err(CoreError::Validation(format!(
                "unverified_context_evidence: {record_label} with status 'completed' requires context_evidence.input_verified == true"
            )));
        }
        if has_contamination_signal(&Value::Object(obj.clone())) {
            return Err(CoreError::Validation(format!(
                "contaminated_context_evidence: {record_label} with status 'completed' contains a contamination signal"
            )));
        }
        if !is_absent_null_or_true(parsed.details.get("input_verified")) {
            return Err(CoreError::Validation(format!(
                "unverified_context_evidence: {record_label} context_evidence.details.input_verified must be true, null, or absent"
            )));
        }
        for (field_name, field_value) in [
            ("rollout_verified", parsed.rollout_verified),
            ("fresh_temp_dir", parsed.fresh_temp_dir),
            ("canary_clean", parsed.canary_clean),
            ("email_leak_clean", parsed.email_leak_clean),
        ] {
            if field_value == Some(false) {
                return Err(CoreError::Validation(format!(
                    "unverified_context_evidence: {record_label} context_evidence.{field_name} must not be false"
                )));
            }
        }
    }
    if let Some(raw_obs) = obj.get("observed_request").filter(|val| !val.is_null()) {
        validate_written_observed_request(
            raw_obs,
            Some(parsed.serialized_request_sha256.as_deref()),
            status,
            record_label,
            spec,
        )?;
    }
    Ok(())
}

fn parse_optional_attempt_status<'a>(
    obj: &'a Map<String, Value>,
    label: &str,
) -> CoreResult<&'a str> {
    let status = match obj.get("status") {
        None | Some(Value::Null) => "completed",
        Some(Value::String(s)) => s.as_str(),
        Some(_) => {
            return Err(CoreError::Validation(format!(
                "invalid {label} status: expected a string"
            )));
        }
    };
    if !ATTEMPT_STATUSES.contains(&status) {
        return Err(CoreError::Validation(format!(
            "invalid {label} status '{status}'"
        )));
    }
    Ok(status)
}

pub(crate) fn classify_stored_route_probe(
    probe: &Value,
    route_digest: &str,
    route_adapter: Option<&str>,
) -> &'static str {
    classify_probe_status(probe, route_digest, route_adapter, true)
}

fn classify_probe_status(
    probe: &Value,
    route_digest: &str,
    route_adapter: Option<&str>,
    is_legacy_replay: bool,
) -> &'static str {
    if probe
        .get("excluded_controls")
        .and_then(Value::as_array)
        .is_some_and(|items| !items.is_empty())
    {
        return "contaminated";
    }
    let observed_text = probe
        .get("observed_text")
        .and_then(Value::as_str)
        .unwrap_or("");
    if let Some(tokens) = probe.get("excluded_tokens").and_then(Value::as_object) {
        for tok in tokens.values().filter_map(Value::as_str) {
            if !tok.is_empty() && observed_text.contains(tok) {
                return "contaminated";
            }
        }
    }
    if has_contamination_signal(probe) {
        return "contaminated";
    }
    if !probe
        .get("excluded_controls")
        .is_none_or(|val| val.is_null() || val.is_array())
        || !probe
            .get("leaked_excluded_tokens")
            .is_none_or(|val| val.is_null() || val.is_array())
    {
        return "unverified";
    }
    if probe.get("status").and_then(Value::as_str) != Some("completed") {
        return "unverified";
    }
    if probe.get("route_digest").and_then(Value::as_str) != Some(route_digest) {
        return "unverified";
    }
    let checked: BTreeSet<&str> = probe
        .get("excluded_sources_checked")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    if !EXCLUDED_SOURCES.iter().all(|src| checked.contains(src)) {
        return "unverified";
    }
    let allow = probe
        .get("allowed_control")
        .and_then(Value::as_str)
        .unwrap_or("");
    let evid = probe
        .get("evidence_control")
        .and_then(Value::as_str)
        .unwrap_or("");
    if allow.is_empty()
        || evid.is_empty()
        || !observed_text.contains(allow)
        || !observed_text.contains(evid)
    {
        return "unverified";
    }
    let raw_req = match probe.get("request") {
        None | Some(Value::Null) => None,
        Some(Value::Object(map)) => Some(map),
        Some(_) => return "unverified",
    };
    let raw_obs = match probe.get("observed_request") {
        None | Some(Value::Null) => None,
        Some(Value::Object(map)) => Some(map),
        Some(_) => return "unverified",
    };
    let req_objects: Vec<&Map<String, Value>> = [raw_req, raw_obs].into_iter().flatten().collect();
    if req_objects.is_empty() {
        return "unverified";
    }
    let mut has_zero_tools_indicator = false;
    for req_map in &req_objects {
        match req_map.get("tools") {
            None => {}
            Some(Value::Array(items)) if items.is_empty() => has_zero_tools_indicator = true,
            Some(_) => return "unverified",
        }
        match req_map.get("tools_count") {
            None => {}
            Some(count) if count.as_u64() == Some(0) => has_zero_tools_indicator = true,
            Some(_) => return "unverified",
        }
        if !req_map
            .get("previous_response_id")
            .is_none_or(Value::is_null)
        {
            return "unverified";
        }
    }
    if !has_zero_tools_indicator {
        return "unverified";
    }

    let expected_retention = route_adapter.and_then(resolve_expected_retention_control);
    let mut observed_retention: Option<RetentionControl> = None;
    for container in [probe.as_object(), raw_req, raw_obs].into_iter().flatten() {
        if let Some(raw_val) = container.get("retention_control") {
            let Ok(parsed) = serde_json::from_value::<RetentionControl>(raw_val.clone()) else {
                return "unverified";
            };
            if let Some(prev) = observed_retention
                && prev != parsed
            {
                return "unverified";
            }
            observed_retention = Some(parsed);
        }
    }
    let is_store_ok = match observed_retention {
        Some(actual) => {
            expected_retention == Some(actual)
                && (actual != RetentionControl::SentStoreFalse
                    || req_objects
                        .iter()
                        .all(|req_map| is_absent_null_or_false(req_map.get("store"))))
        }
        None => {
            is_legacy_replay
                && is_pre_tier_record(probe)
                && expected_retention == Some(RetentionControl::SentStoreFalse)
                && raw_req
                    .and_then(|req| req.get("store"))
                    .and_then(Value::as_bool)
                    == Some(false)
        }
    };
    let is_context_ok = is_context_evidence_verified(probe, route_adapter, is_legacy_replay);
    if is_store_ok && is_context_ok {
        "verified_for_route"
    } else {
        "unverified"
    }
}

#[must_use]
pub fn is_capacity_probe(probe: &Value) -> bool {
    probe.get("capacity").is_some_and(|v| !v.is_null())
        || probe.get("kind").and_then(Value::as_str) == Some("capacity")
}

fn extract_capacity_tokens(probe: &Value) -> Option<u64> {
    let cap = probe.get("capacity")?.as_object()?;
    cap.get("input_tokens")
        .and_then(Value::as_u64)
        .filter(|tokens| *tokens > 0)
}

#[must_use]
pub fn compute_capacity_stop_plan(
    tokens_upper: u64,
    margin: u64,
    shortfall: u64,
    adapter_max_input: Option<u64>,
    verified_tokens: Option<u64>,
) -> Value {
    let required_input_tokens = tokens_upper
        .saturating_add(margin)
        .saturating_add(shortfall);
    let adapter_limit_known = adapter_max_input.is_some();
    let probe_feasible = adapter_max_input.is_none_or(|cap| required_input_tokens <= cap);
    let action = if probe_feasible {
        "run_clearing_probe"
    } else {
        "switch_route_or_reduce_packet"
    };
    json!({
        "action": action,
        "requires_probe": probe_feasible,
        "target_input_tokens": probe_feasible.then_some(required_input_tokens),
        "required_input_tokens": required_input_tokens,
        "adapter_max_input": adapter_max_input,
        "adapter_limit_known": adapter_limit_known,
        "verified_tokens": verified_tokens,
    })
}

fn is_visual_adapter(adapter: &str) -> bool {
    adapter == "codex_cli_visual_v1"
        || adapter.starts_with("openai_responses")
        || adapter.starts_with("anthropic_messages")
}

fn normalize_media_base(media_type: &str) -> String {
    media_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

#[must_use]
pub fn adapter_supports_media(adapter: &str, media_type: &str) -> bool {
    let base = normalize_media_base(media_type);
    is_visual_adapter(adapter)
        && matches!(
            base.as_str(),
            "image/png" | "image/jpeg" | "image/webp" | "image/gif" | "application/pdf"
        )
}

#[must_use]
pub fn adapter_max_media_bytes(adapter: &str) -> Option<u64> {
    is_visual_adapter(adapter).then_some(MAX_VISUAL_MEDIA_BYTES)
}

fn has_valid_media_magic(media_type: &str, bytes: &[u8]) -> bool {
    match normalize_media_base(media_type).as_str() {
        "image/png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "image/jpeg" => bytes.starts_with(&[0xff, 0xd8, 0xff]),
        "image/gif" => bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
        "image/webp" => bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP",
        "application/pdf" => bytes.starts_with(b"%PDF-"),
        _ => false,
    }
}

fn classify_required_display(
    adapter: &str,
    max_bytes: Option<u64>,
    art_val: &Value,
    declared_media: Option<&str>,
    artifacts: &ArtifactStore,
) -> (&'static str, &'static str, String) {
    let ref_media = art_val
        .get("media_type")
        .and_then(Value::as_str)
        .unwrap_or("");
    let effective_media = declared_media
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(ref_media)
        .to_string();
    if !adapter_supports_media(adapter, &effective_media) {
        return (
            "omitted_by_transport",
            "adapter does not support media type",
            effective_media,
        );
    }
    let Ok(aref) = serde_json::from_value::<ArtifactRef>(art_val.clone()) else {
        return (
            "invalid_bytes",
            "invalid artifact reference",
            effective_media,
        );
    };
    if let Some(decl) = declared_media.filter(|s| !s.trim().is_empty())
        && normalize_media_base(decl) != normalize_media_base(&aref.media_type)
    {
        return (
            "invalid_bytes",
            "declared media_type disagrees with artifact media_type",
            effective_media,
        );
    }
    if validate_sha256_hex(&aref.sha256).is_err() {
        return (
            "invalid_bytes",
            "artifact integrity verification failed",
            effective_media,
        );
    }
    let expected_rel = format!("{OBJECTS_DIR_REL}/{}", aref.sha256);
    if aref.path != expected_rel {
        return (
            "invalid_bytes",
            "display artifact path must reside under objects store",
            effective_media,
        );
    }
    if let Some(limit) = max_bytes
        && aref.size > limit
    {
        return (
            "oversize_media",
            "artifact exceeds adapter maximum media size",
            effective_media,
        );
    }
    let Ok(canon_ws_root) = fs::canonicalize(artifacts.workspace_root()) else {
        return (
            "invalid_bytes",
            "artifact integrity verification failed",
            effective_media,
        );
    };
    let objects_root = canon_ws_root.join(OBJECTS_DIR_REL);
    let Ok(canon_objects_root) = fs::canonicalize(&objects_root) else {
        return (
            "invalid_bytes",
            "artifact integrity verification failed",
            effective_media,
        );
    };
    if !canon_objects_root.starts_with(&canon_ws_root) {
        return (
            "invalid_bytes",
            "artifact integrity verification failed",
            effective_media,
        );
    }
    let abs = canon_objects_root.join(&aref.sha256);
    let Ok(meta) = fs::symlink_metadata(&abs) else {
        return (
            "invalid_bytes",
            "artifact integrity verification failed",
            effective_media,
        );
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return (
            "invalid_bytes",
            "artifact integrity verification failed",
            effective_media,
        );
    }
    let Ok(canon_abs) = fs::canonicalize(&abs) else {
        return (
            "invalid_bytes",
            "artifact integrity verification failed",
            effective_media,
        );
    };
    if !canon_abs.starts_with(&canon_objects_root) {
        return (
            "invalid_bytes",
            "artifact integrity verification failed",
            effective_media,
        );
    }
    if let Some(limit) = max_bytes
        && meta.len() > limit
    {
        return (
            "oversize_media",
            "artifact exceeds adapter maximum media size",
            effective_media,
        );
    }
    let (size_bytes, sha256, prefix, prefix_len) =
        match stream_regular_file_sha256_and_prefix(&abs, max_bytes) {
            Ok(res) => res,
            Err(err) => {
                if max_bytes.is_some()
                    && let CoreError::Validation(msg) = &err
                    && msg.contains(" exceeds ")
                    && msg.ends_with(" bytes cap")
                {
                    return (
                        "oversize_media",
                        "artifact exceeds adapter maximum media size",
                        effective_media,
                    );
                }
                return (
                    "invalid_bytes",
                    "artifact integrity verification failed",
                    effective_media,
                );
            }
        };
    if let Some(limit) = max_bytes
        && size_bytes > limit
    {
        return (
            "oversize_media",
            "artifact exceeds adapter maximum media size",
            effective_media,
        );
    }
    if size_bytes != aref.size || sha256 != aref.sha256 {
        return (
            "invalid_bytes",
            "artifact integrity verification failed",
            effective_media,
        );
    }
    let safe_len = prefix_len.min(prefix.len());
    if !has_valid_media_magic(&effective_media, &prefix[..safe_len]) {
        return (
            "invalid_bytes",
            "artifact header bytes do not match media type",
            effective_media,
        );
    }
    ("deliverable", "verified media payload", effective_media)
}

#[must_use]
pub fn preflight_required_displays(
    route: &Value,
    required_displays: &[Value],
    artifacts: &ArtifactStore,
) -> Value {
    let adapter = route.get("adapter").and_then(Value::as_str).unwrap_or("");
    let route_id = route.get("id").and_then(Value::as_str);
    let max_bytes = adapter_max_media_bytes(adapter);
    let mut items = Vec::with_capacity(required_displays.len());
    let mut deliverable_count = 0usize;
    let mut omitted_count = 0usize;
    let mut invalid_count = 0usize;
    let mut oversize_count = 0usize;

    for entry in required_displays {
        let art_val = entry.get("artifact").unwrap_or(entry);
        let declared_media = entry
            .get("artifact")
            .and_then(|_| entry.get("media_type"))
            .and_then(Value::as_str);
        let (status, reason, effective_media) =
            classify_required_display(adapter, max_bytes, art_val, declared_media, artifacts);
        match status {
            "deliverable" => deliverable_count += 1,
            "omitted_by_transport" => omitted_count += 1,
            "oversize_media" => oversize_count += 1,
            _ => invalid_count += 1,
        }
        items.push(json!({
            "id": entry.get("id").cloned().unwrap_or(Value::Null),
            "media_type": effective_media,
            "path": art_val.get("path").cloned().unwrap_or(Value::Null),
            "sha256": art_val.get("sha256").cloned().unwrap_or(Value::Null),
            "size": art_val.get("size").cloned().unwrap_or(Value::Null),
            "status": status,
            "reason": reason,
        }));
    }

    json!({
        "route_id": route_id,
        "adapter": adapter,
        "max_media_bytes": max_bytes,
        "all_deliverable": deliverable_count == required_displays.len(),
        "counts": {
            "deliverable": deliverable_count,
            "omitted_by_transport": omitted_count,
            "invalid_bytes": invalid_count,
            "oversize_media": oversize_count,
        },
        "items": items,
    })
}

#[must_use]
pub fn describe_source_no_progress(depth: &str, missing_ids: &[String]) -> Value {
    let mut sorted_missing = missing_ids.to_vec();
    sorted_missing.sort();
    sorted_missing.dedup();
    match depth {
        "fulltext" => json!({
            "depth": depth,
            "missing_ids": sorted_missing,
            "commands": ["exactory research import-fulltext"],
            "guidance": "Import missing fulltext sources using `exactory research import-fulltext`.",
        }),
        _ => json!({
            "depth": depth,
            "missing_ids": sorted_missing,
            "commands": [
                "exactory research acquire",
                "exactory research availability",
            ],
            "guidance": "Retry retrieval using `exactory research acquire` or record absence using `exactory research availability`.",
        }),
    }
}

pub(crate) fn is_objection_applicable_to_target(
    objection: &Value,
    target_candidate_id: Option<&str>,
    objection_lineage_ref: Option<(&str, &str)>,
    target_lineage_ids: &BTreeSet<(String, String)>,
) -> bool {
    let Some(scope) = objection.get("scope").and_then(Value::as_object) else {
        return true;
    };
    if scope.get("kind").and_then(Value::as_str) == Some("candidate") {
        if let Some((origin, lid)) = objection_lineage_ref
            && target_lineage_ids
                .iter()
                .any(|(target_origin, target_lid)| target_origin == origin && target_lid == lid)
        {
            return true;
        }
        if let (Some(scoped), Some(target)) = (
            scope.get("candidate_id").and_then(Value::as_str),
            target_candidate_id,
        ) {
            return scoped.trim() == target.trim();
        }
    }
    true
}

pub(crate) fn is_objection_applicable_to_candidate(
    objection: &Value,
    target_candidate_id: Option<&str>,
) -> bool {
    let empty: BTreeSet<(String, String)> = BTreeSet::new();
    is_objection_applicable_to_target(objection, target_candidate_id, None, &empty)
}

pub(crate) fn collect_refusal_trace_for_assignments(
    refusals: &BTreeMap<String, Value>,
    assignment_ids: &BTreeSet<String>,
) -> Vec<Value> {
    let mut matching: Vec<&Value> = refusals
        .values()
        .filter(|rec| {
            rec.get("assignment_id")
                .and_then(Value::as_str)
                .is_some_and(|aid| assignment_ids.contains(aid))
        })
        .collect();
    matching.sort_by_key(|rec| {
        (
            rec.get("recorded_revision")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            rec.get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        )
    });
    matching
        .into_iter()
        .map(|rec| {
            json!({
                "refusal_id": rec.get("id").cloned().unwrap_or(Value::Null),
                "assignment_id": rec.get("assignment_id").cloned().unwrap_or(Value::Null),
                "attempt_id": rec.get("attempt_id").cloned().unwrap_or(Value::Null),
                "output_digest": rec.get("output_digest").cloned().unwrap_or(Value::Null),
                "code": rec.get("code").cloned().unwrap_or(Value::Null),
                "check": rec.get("check").cloned().unwrap_or(Value::Null),
                "recorded_revision": rec.get("recorded_revision").cloned().unwrap_or(Value::Null),
            })
        })
        .collect()
}

fn reject_imported_instrumented_origin(obj: &Map<String, Value>, label: &str) -> CoreResult<()> {
    if obj.get("origin").and_then(Value::as_str) == Some("instrumented") {
        return Err(CoreError::Validation(format!(
            "imported_origin_forbidden: file-mode {label} cannot assert origin 'instrumented'; use `--execute` for harness-observed provenance"
        )));
    }
    Ok(())
}

pub fn record_route_probe(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    record_route_probe_with_origin(
        workspace,
        payload,
        expected_revision,
        request_id,
        "instrumented",
    )
}

pub fn record_imported_route_probe(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_obj(&payload, "route probe payload")?;
    reject_imported_instrumented_origin(obj, "route probe")?;
    record_route_probe_with_origin(
        workspace,
        payload,
        expected_revision,
        request_id,
        "imported",
    )
}

fn record_route_probe_with_origin(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
    origin: &str,
) -> CoreResult<Value> {
    let obj = require_obj(&payload, "route probe payload")?;
    let id = require_str(obj, "id")?.to_string();
    let route_id = require_str(obj, "route_id")?.to_string();
    let status = parse_optional_attempt_status(obj, "probe")?;
    validate_optional_array_field(obj, "excluded_controls")?;
    validate_optional_array_field(obj, "leaked_excluded_tokens")?;
    if let Some(cap) = obj.get("capacity") {
        let cap_obj = require_obj(cap, "capacity")?;
        if cap_obj.contains_key("verified_input_tokens") {
            return Err(CoreError::Validation(
                "caller-supplied capacity.verified_input_tokens is forbidden".into(),
            ));
        }
        let tokens = cap_obj
            .get("input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if tokens == 0 {
            return Err(CoreError::Validation(
                "capacity.input_tokens must be an integer > 0".into(),
            ));
        }
    }

    let store = ResearchStore::open(workspace, false)?;
    store.mutate_with_revision(
        "review.route_probe",
        payload.clone(),
        Some(expected_revision),
        request_id,
        |tx, rev| {
            let route = tx.get_record("review_route", &route_id).ok_or_else(|| {
                CoreError::Validation(format!("unknown review_route '{route_id}'"))
            })?;
            let route_spec = resolve_route_adapter_spec(route, &route_id)?;
            validate_written_context_evidence(obj, status, "route probe", route_spec)?;
            let route_digest = route
                .get("route_digest")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let route_adapter = route
                .get("adapter")
                .and_then(Value::as_str)
                .map(str::to_string);
            check_and_admit_call_budget(tx, "review.route_probe", &id)?;

            let request_obj = obj.get("request").or_else(|| obj.get("observed_request"));
            let request_digest = compute_canonical_digest(request_obj.unwrap_or(&json!({})))?;
            let mut probe_rec = obj.clone();
            probe_rec.insert("status".into(), Value::String(status.to_string()));
            probe_rec.insert("route_digest".into(), Value::String(route_digest.clone()));
            probe_rec.insert(
                "isolation_assurance_tier".into(),
                Value::String(route_spec.assurance_tier.as_str().into()),
            );
            let inv_provider = request_obj
                .and_then(|r| r.get("provider"))
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| route_adapter.clone());
            let inv_model = request_obj
                .and_then(|r| r.get("model"))
                .and_then(Value::as_str)
                .or_else(|| route.get("model").and_then(Value::as_str))
                .map(str::to_string);
            probe_rec.insert(
                "request_digest".into(),
                Value::String(request_digest.clone()),
            );
            probe_rec.insert("origin".into(), Value::String(origin.into()));
            probe_rec.insert(
                "runtime_version".into(),
                Value::String(CLI_VERSION_STR.into()),
            );
            probe_rec.insert("recorded_revision".into(), json!(rev));
            let probe_snapshot = Value::Object(probe_rec.clone());
            let classification = classify_probe_status(
                &probe_snapshot,
                &route_digest,
                route_adapter.as_deref(),
                false,
            );
            let capacity_credit = if is_capacity_probe(&probe_snapshot)
                && status == "completed"
                && classification == "verified_for_route"
            {
                extract_capacity_tokens(&probe_snapshot).unwrap_or(0)
            } else {
                0
            };
            probe_rec.insert(
                "context_status".into(),
                Value::String(classification.into()),
            );
            probe_rec.insert("capacity_credit".into(), json!(capacity_credit));
            probe_rec.insert(
                "identity_arm_masking".into(),
                Value::String("not_established".into()),
            );

            let inv_rec = json!({
                "id": id,
                "route_id": route_id,
                "route_digest": route_digest,
                "provider": inv_provider,
                "model": inv_model,
                "request_digest": request_digest,
                "origin": origin,
                "recorded_revision": rev,
            });
            let probe_val = Value::Object(probe_rec);
            put_immutable_record(tx, "review_probe_invocation", &id, inv_rec)?;
            put_immutable_record(tx, "review_route_probe", &id, probe_val.clone())?;
            Ok(probe_val)
        },
    )
}

fn select_ordinary_probe<'a>(
    ordinary_probes: &[&'a Value],
    route_digest: &str,
    route_adapter: Option<&str>,
    retired: bool,
) -> Option<&'a Value> {
    let latest = ordinary_probes.last().copied()?;
    let latest_status = classify_probe_status(latest, route_digest, route_adapter, true);
    let latest_blank = latest
        .get("observed_text")
        .and_then(Value::as_str)
        .is_none_or(|s| s.trim().is_empty());
    if retired && latest_status == "unverified" && latest_blank {
        ordinary_probes
            .iter()
            .rev()
            .skip(1)
            .copied()
            .find(|p| {
                p.get("route_digest").and_then(Value::as_str) == Some(route_digest)
                    && p.get("observed_text")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.trim().is_empty())
            })
            .or(Some(latest))
    } else {
        Some(latest)
    }
}

fn summarize_capacity_state(
    capacity_probes: &[&Value],
    route_digest: &str,
    route_adapter: Option<&str>,
) -> (Option<u64>, Value) {
    let mut verified_tokens: Option<u64> = None;
    let mut verified_probe_id = Value::Null;
    let mut verified_execution_key = Value::Null;
    let mut credits = Map::new();

    for probe in capacity_probes {
        let is_verified = probe.get("route_digest").and_then(Value::as_str) == Some(route_digest)
            && classify_probe_status(probe, route_digest, route_adapter, true)
                == "verified_for_route";
        let earned_credit = if is_verified {
            let tokens = extract_capacity_tokens(probe).unwrap_or(0);
            if tokens > 0 && verified_tokens.is_none_or(|cur| tokens >= cur) {
                verified_tokens = Some(tokens);
                verified_probe_id = probe.get("id").cloned().unwrap_or(Value::Null);
                verified_execution_key = probe.get("execution_key").cloned().unwrap_or(Value::Null);
            }
            tokens
        } else {
            0
        };
        if let Some(exec_key) = probe
            .get("execution_key")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            credits
                .entry(exec_key.to_string())
                .and_modify(|cur| {
                    let prev = cur.as_u64().unwrap_or(0);
                    *cur = json!(prev.max(earned_credit));
                })
                .or_insert_with(|| json!(earned_credit));
        }
    }

    let state = json!({
        "verified_input_tokens": verified_tokens,
        "probe_id": verified_probe_id,
        "execution_key": verified_execution_key,
        "credits": Value::Object(credits),
    });
    (verified_tokens, state)
}

fn evaluate_route_state_from_slices<'a>(
    routes: BorrowedRecordTable<'a>,
    route_probes_slice: &[&'a Value],
    route_context_events: &[&'a Value],
    route_id: &str,
) -> CoreResult<Value> {
    let route = lookup_record_value(routes, route_id)
        .ok_or_else(|| CoreError::Validation(format!("unknown review_route '{route_id}'")))?;
    let route_digest = route
        .get("route_digest")
        .and_then(Value::as_str)
        .unwrap_or("");
    let route_adapter = route.get("adapter").and_then(Value::as_str);

    let mut retired_at_rev: Option<u64> = None;
    let mut has_contamination_event = false;
    for ev in route_context_events {
        match ev.get("kind").and_then(Value::as_str) {
            Some("route_retired") => {
                let r = ev
                    .get("recorded_revision")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                retired_at_rev = Some(retired_at_rev.map_or(r, |cur| cur.min(r)));
            }
            Some("contamination") => {
                has_contamination_event = true;
            }
            _ => {}
        }
    }
    let retired = retired_at_rev.is_some();

    let mut route_probes: Vec<&Value> = route_probes_slice.to_vec();
    route_probes.sort_by_key(|p| {
        (
            p.get("recorded_revision")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            p.get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        )
    });

    let mut ordinary_probes = Vec::new();
    let mut capacity_probes = Vec::new();
    for probe in &route_probes {
        if is_capacity_probe(probe) {
            capacity_probes.push(*probe);
        } else {
            ordinary_probes.push(*probe);
        }
    }
    let contaminated_probe =
        route_probes.iter().rev().copied().find(|p| {
            classify_probe_status(p, route_digest, route_adapter, true) == "contaminated"
        });
    let (chosen, status) = if let Some(bad) = contaminated_probe {
        (Some(bad), "contaminated")
    } else if has_contamination_event {
        let picked = select_ordinary_probe(&ordinary_probes, route_digest, route_adapter, retired);
        (picked, "contaminated")
    } else {
        let picked = select_ordinary_probe(&ordinary_probes, route_digest, route_adapter, retired);
        let picked_status = picked.map_or("unverified", |p| {
            classify_probe_status(p, route_digest, route_adapter, true)
        });
        (picked, picked_status)
    };
    let (verified_capacity_tokens, capacity_state) = if status == "contaminated" {
        (
            None,
            json!({
                "verified_input_tokens": null,
                "probe_id": null,
                "execution_key": null,
                "credits": {},
            }),
        )
    } else {
        summarize_capacity_state(&capacity_probes, route_digest, route_adapter)
    };
    Ok(json!({
        "route_id": route_id,
        "route_digest": route_digest,
        "context_status": status,
        "author_history_isolation": status,
        "prior_assessment_isolation": status,
        "identity_arm_masking": "not_established",
        "retired": retired,
        "retired_at_revision": retired_at_rev,
        "probe_id": chosen.and_then(|p| p.get("id")).cloned(),
        "verified_capacity_tokens": verified_capacity_tokens,
        "capacity_state": capacity_state,
    }))
}

fn evaluate_route_state_from_maps(
    routes: BorrowedRecordTable<'_>,
    probes: BorrowedRecordTable<'_>,
    context_events: BorrowedRecordTable<'_>,
    route_id: &str,
) -> CoreResult<Value> {
    let route_context_events: Vec<&Value> = iter_record_values(context_events)
        .filter(|ev| ev.get("route_id").and_then(Value::as_str) == Some(route_id))
        .collect();
    let route_probes: Vec<&Value> = iter_record_values(probes)
        .filter(|p| p.get("route_id").and_then(Value::as_str) == Some(route_id))
        .collect();
    evaluate_route_state_from_slices(routes, &route_probes, &route_context_events, route_id)
}

#[must_use]
pub(crate) fn collect_panel_independence_for_reviews(
    snap: &StoreSnapshot,
    reviews: &[(&str, &Value)],
    authors: &[ModelLineage],
    is_actor_isolated: bool,
    is_bypassed: bool,
) -> PanelIndependence {
    let routes = snap.records_of_kind("review_route");
    let probes = snap.records_of_kind("review_route_probe");
    let context_events = snap.records_of_kind("review_context_event");
    let assignments = snap.records_of_kind("review_assignment");
    let attempts = snap.records_of_kind("review_attempt");
    let corrections = snap.records_of_kind("review_output_correction");
    let build_unknown_lineage = |reviewer_id: String| PanelReviewerLineage {
        reviewer_id,
        lineage: ModelLineage {
            model_family: "unknown".into(),
            serving_provider: "unknown".into(),
        },
    };
    let has_route_contamination = |rid: &str| {
        let route_meta = lookup_record_value(routes, rid);
        let route_digest = route_meta
            .and_then(|route| route.get("route_digest"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let route_adapter = route_meta
            .and_then(|route| route.get("adapter"))
            .and_then(Value::as_str);
        iter_record_values(context_events).any(|ev| {
            ev.get("kind").and_then(Value::as_str) == Some("contamination")
                && ev.get("route_id").and_then(Value::as_str) == Some(rid)
        }) || iter_record_values(probes).any(|probe| {
            probe.get("route_id").and_then(Value::as_str) == Some(rid)
                && (has_contamination_signal(probe)
                    || classify_probe_status(probe, route_digest, route_adapter, true)
                        == "contaminated")
        })
    };

    let mut is_contaminated = false;
    let mut all_routes_verified = true;
    let mut lineages = Vec::with_capacity(reviews.len());

    for (_, rv) in reviews {
        let (attempt_record, is_correction_record) =
            match rv.get("attempt_id").and_then(Value::as_str) {
                Some(attempt_id) => {
                    if let Some(att) = lookup_record_value(attempts, attempt_id) {
                        (Some(att), false)
                    } else if let Some(cor) = lookup_record_value(corrections, attempt_id) {
                        (Some(cor), true)
                    } else {
                        (None, false)
                    }
                }
                None => (None, false),
            };
        if attempt_record.is_some_and(has_contamination_signal) {
            is_contaminated = true;
        }
        let assignment_id_opt = rv.get("assignment_id").and_then(Value::as_str);
        if let Some(assignment_id) = assignment_id_opt {
            let has_assignment_contamination = iter_record_values(context_events).any(|ev| {
                ev.get("kind").and_then(Value::as_str) == Some("contamination")
                    && ev.get("assignment_id").and_then(Value::as_str) == Some(assignment_id)
            }) || iter_record_values(attempts).any(|att| {
                att.get("assignment_id").and_then(Value::as_str) == Some(assignment_id)
                    && has_contamination_signal(att)
            }) || iter_record_values(corrections).any(|cor| {
                cor.get("assignment_id").and_then(Value::as_str) == Some(assignment_id)
                    && has_contamination_signal(cor)
            });
            if has_assignment_contamination {
                is_contaminated = true;
            }
        }
        let Some(asg) = assignment_id_opt
            .and_then(|assignment_id| lookup_record_value(assignments, assignment_id))
        else {
            all_routes_verified = false;
            lineages.push(build_unknown_lineage(String::new()));
            continue;
        };
        let reviewer_id = asg
            .get("reviewer_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let Some(route_id) = asg
            .get("route_id")
            .and_then(Value::as_str)
            .filter(|id| !id.trim().is_empty())
        else {
            all_routes_verified = false;
            lineages.push(build_unknown_lineage(reviewer_id));
            continue;
        };
        if has_route_contamination(route_id) {
            is_contaminated = true;
        }
        let asg_route_state =
            evaluate_route_state_from_maps(routes, probes, context_events, route_id).ok();
        let asg_route_status = asg_route_state.as_ref().and_then(|state| {
            state
                .get("context_status")
                .and_then(Value::as_str)
                .map(str::to_string)
        });
        let is_asg_route_retired = asg_route_state
            .as_ref()
            .and_then(|state| state.get("retired"))
            .and_then(Value::as_bool)
            == Some(true);
        if asg_route_status.as_deref() == Some("contaminated") {
            is_contaminated = true;
        }
        let Some(route) = lookup_record_value(routes, route_id) else {
            all_routes_verified = false;
            lineages.push(build_unknown_lineage(reviewer_id));
            continue;
        };
        let has_matching_route_digest = match (
            asg.get("route_digest")
                .and_then(Value::as_str)
                .filter(|digest| !digest.is_empty()),
            route
                .get("route_digest")
                .and_then(Value::as_str)
                .filter(|digest| !digest.is_empty()),
        ) {
            (Some(asg_digest), Some(route_digest)) => asg_digest == route_digest,
            _ => false,
        };
        let (effective_route_id, is_attempt_route_matching) = match attempt_record
            .and_then(|att| att.get("route_id"))
            .filter(|val| !val.is_null())
        {
            None => (route_id, true),
            Some(Value::String(att_route_id)) if att_route_id == route_id => (route_id, true),
            Some(Value::String(att_route_id)) if is_correction_record && is_asg_route_retired => {
                if has_route_contamination(att_route_id) {
                    is_contaminated = true;
                }
                (att_route_id.as_str(), true)
            }
            Some(other) => {
                if let Some(att_route_id) = other.as_str()
                    && has_route_contamination(att_route_id)
                {
                    is_contaminated = true;
                }
                (route_id, false)
            }
        };
        let Some(effective_route) = lookup_record_value(routes, effective_route_id) else {
            all_routes_verified = false;
            lineages.push(build_unknown_lineage(reviewer_id));
            continue;
        };
        let Some(adapter) = effective_route.get("adapter").and_then(Value::as_str) else {
            all_routes_verified = false;
            lineages.push(build_unknown_lineage(reviewer_id));
            continue;
        };
        let model = effective_route
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or("");
        let endpoint = effective_route.get("endpoint").and_then(Value::as_str);
        lineages.push(PanelReviewerLineage {
            reviewer_id,
            lineage: resolve_model_lineage(adapter, model, endpoint),
        });

        let effective_route_state = if effective_route_id == route_id {
            asg_route_state
        } else {
            evaluate_route_state_from_maps(routes, probes, context_events, effective_route_id).ok()
        };
        let effective_route_status = effective_route_state.as_ref().and_then(|state| {
            state
                .get("context_status")
                .and_then(Value::as_str)
                .map(str::to_string)
        });
        let effective_retired_at_rev = effective_route_state
            .as_ref()
            .and_then(|state| state.get("retired_at_revision"))
            .and_then(Value::as_u64);
        if effective_route_status.as_deref() == Some("contaminated") {
            is_contaminated = true;
        }
        let is_known_adapter = find_review_adapter_spec(adapter).is_some();
        let is_attempt_verified = attempt_record.is_some_and(|att| {
            let is_within_retirement = effective_retired_at_rev.is_none_or(|ret_rev| {
                att.get("recorded_revision")
                    .and_then(Value::as_u64)
                    .is_some_and(|att_rev| att_rev <= ret_rev)
            });
            att.get("assignment_id")
                .filter(|val| !val.is_null())
                .is_none_or(|val| val.as_str() == assignment_id_opt)
                && att.get("origin").and_then(Value::as_str) == Some("instrumented")
                && att.get("status").and_then(Value::as_str) == Some("completed")
                && is_within_retirement
                && is_context_evidence_verified(att, Some(adapter), true)
        });
        if !is_known_adapter
            || !has_matching_route_digest
            || !is_attempt_route_matching
            || effective_route_status.as_deref() != Some("verified_for_route")
            || !is_attempt_verified
        {
            all_routes_verified = false;
        }
    }

    let is_route_verified = reviews.len() >= 2 && all_routes_verified;
    classify_panel_independence(
        &lineages,
        authors,
        is_actor_isolated,
        is_bypassed,
        is_contaminated,
        is_route_verified,
    )
}

pub fn assess_route_state(snapshot: &StoreSnapshot, route_id: &str) -> CoreResult<Value> {
    evaluate_route_state_from_maps(
        snapshot.records_of_kind("review_route"),
        snapshot.records_of_kind("review_route_probe"),
        snapshot.records_of_kind("review_context_event"),
        route_id,
    )
}

fn check_no_caller_prompt(context: &Map<String, Value>) -> CoreResult<()> {
    for forbidden in FORBIDDEN_PROMPT_KEYS {
        if context.contains_key(*forbidden) {
            return Err(CoreError::Validation(format!(
                "caller_prompt_forbidden: review context must not contain '{forbidden}'"
            )));
        }
    }
    Ok(())
}

struct BlindPacketInput<'a> {
    problem_meta: Option<&'a Value>,
    problem_areas: &'a BTreeMap<String, Value>,
    candidates: &'a BTreeMap<String, Value>,
    current_statement: Option<&'a Value>,
    value_reviews: &'a BTreeMap<String, Value>,
    assignments: &'a BTreeMap<String, Value>,
    carried_imports: &'a BTreeMap<String, Value>,
    context_events: &'a BTreeMap<String, Value>,
    output_refusals: &'a BTreeMap<String, Value>,
    problem_values: &'a BTreeMap<String, Value>,
    problem_lineages: &'a BTreeMap<String, Value>,
    form_outcomes: &'a BTreeMap<String, Value>,
    events: &'a [StoreEvent],
    artifacts: Option<&'a ArtifactStore>,
    role: &'a str,
    dossier_id: Option<&'a str>,
    reviewer_id: &'a str,
    context: &'a Value,
}

fn collect_bar_delivery_limits(
    context_events: &BTreeMap<String, Value>,
    assignments: &BTreeMap<String, Value>,
) -> Vec<Value> {
    let mut events: Vec<&Value> = context_events
        .values()
        .filter(|ev| {
            let is_bar = ev
                .get("assignment_id")
                .and_then(Value::as_str)
                .and_then(|aid| assignments.get(aid))
                .and_then(|asg| asg.get("role"))
                .and_then(Value::as_str)
                == Some("bar");
            let has_limit = ev.get("kind").and_then(Value::as_str) == Some("delivery_limit")
                || ev.get("delivery_limit").is_some_and(|v| !v.is_null());
            is_bar && has_limit
        })
        .collect();
    events.sort_by_key(|ev| {
        (
            ev.get("recorded_revision")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            ev.get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        )
    });
    events.into_iter().cloned().collect()
}

fn read_objection_scope_kind(val: &Value) -> Option<&str> {
    val.get("scope")
        .and_then(Value::as_object)
        .and_then(|s| s.get("kind"))
        .and_then(Value::as_str)
}

fn is_whole_slate_objection(obj: &Map<String, Value>) -> bool {
    match obj.get("scope") {
        None | Some(Value::Null) => true,
        Some(Value::Object(scope)) => {
            scope.get("kind").and_then(Value::as_str) == Some("whole_slate")
        }
        Some(_) => false,
    }
}

fn filter_and_dedup_material_objections(
    raw: Option<&Value>,
    target_candidate_id: Option<&str>,
) -> CoreResult<Vec<Value>> {
    let Some(entries) = raw.and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    let mut seen_indices: BTreeMap<String, usize> = BTreeMap::new();
    let mut out: Vec<Value> = Vec::new();
    for entry in entries {
        if let Some(obj) = entry.as_object() {
            if !is_objection_applicable_to_candidate(entry, target_candidate_id) {
                continue;
            }
            let origin = obj
                .get("origin_review_id")
                .or_else(|| obj.get("review_id"))
                .and_then(Value::as_str)
                .map(str::to_string);
            let dedup_key = if let Some(mk) = obj
                .get("member_key")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                format!("member:{mk}")
            } else if let Some(oid) = obj.get("id").and_then(Value::as_str) {
                format!("obj:{}:{oid}", origin.as_deref().unwrap_or(""))
            } else {
                encode_canonical_json(entry)?
            };
            let mut cloned = obj.clone();
            if !cloned.contains_key("origin_review_id")
                && let Some(orig) = origin
            {
                cloned.insert("origin_review_id".into(), Value::String(orig));
            }
            let normalized = Value::Object(cloned);
            match seen_indices.entry(dedup_key) {
                Entry::Vacant(slot) => {
                    slot.insert(out.len());
                    out.push(normalized);
                }
                Entry::Occupied(slot) => {
                    let idx = *slot.get();
                    if read_objection_scope_kind(&out[idx]) == Some("candidate")
                        && is_whole_slate_objection(obj)
                    {
                        out[idx] = normalized;
                    }
                }
            }
        } else {
            let key = encode_canonical_json(entry)?;
            if let Entry::Vacant(slot) = seen_indices.entry(key) {
                slot.insert(out.len());
                out.push(entry.clone());
            }
        }
    }
    Ok(out)
}

fn collect_refuted_form_and_conjecture_ids(
    form_outcomes: &BTreeMap<String, Value>,
    events: &[StoreEvent],
    problem_values: &BTreeMap<String, Value>,
) -> BTreeSet<String> {
    let mut refuted_ids: BTreeSet<String> = collect_latest_form_outcomes(form_outcomes, events)
        .into_iter()
        .filter_map(|(form_id, record)| {
            (record.get("standing").and_then(Value::as_str) == Some("refuted")).then_some(form_id)
        })
        .collect();
    for problem_value in problem_values.values() {
        if let Some(entries) = problem_value
            .get("accounts")
            .and_then(|accounts| accounts.get("refuted_conjectures"))
            .and_then(Value::as_array)
        {
            for entry in entries {
                if let Some(id) = entry
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                {
                    refuted_ids.insert(id.to_string());
                }
            }
        }
    }
    refuted_ids
}

fn collect_candidate_refuted_predecessor_ids(
    candidate: &Map<String, Value>,
    refuted_ids: &BTreeSet<String>,
) -> BTreeSet<String> {
    let mut matched = BTreeSet::new();
    for scope in [
        Some(candidate),
        candidate.get("source").and_then(Value::as_object),
    ]
    .into_iter()
    .flatten()
    {
        if let Some(explicit) = scope
            .get("refuted_predecessor_ids")
            .and_then(Value::as_array)
        {
            for item in explicit {
                if let Some(id) = item
                    .as_str()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                {
                    matched.insert(id.to_string());
                }
            }
        }
        for field in CANDIDATE_PREDECESSOR_ID_FIELDS {
            if let Some(id) = scope
                .get(*field)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty() && refuted_ids.contains(*value))
            {
                matched.insert(id.to_string());
            }
        }
    }
    matched
}

fn stamp_problem_packet_metadata(
    packet: &mut Value,
    area_list: &[Value],
    review_protocol: Option<&str>,
) {
    let Some(map) = packet.as_object_mut() else {
        return;
    };
    map.insert("problem_areas".into(), Value::Array(area_list.to_vec()));
    if !area_list.is_empty() {
        map.insert(
            "areas_protocol".into(),
            Value::String(AREAS_PROTOCOL_V3.into()),
        );
    }
    if is_problem_review_v6_or_later(review_protocol)
        && let Some(proto) = review_protocol
    {
        map.insert("protocol".into(), Value::String(proto.to_string()));
        map.insert("review_protocol".into(), Value::String(proto.to_string()));
        map.insert(
            "first_question_contract".into(),
            Value::String(FIRST_QUESTION_CONTRACT.into()),
        );
    }
    if has_problem_review_v7_contracts(review_protocol) {
        let sci_ctx = map
            .entry("scientific_context")
            .or_insert_with(|| Value::Object(Map::new()));
        if !sci_ctx.is_object() {
            *sci_ctx = Value::Object(Map::new());
        }
        if let Some(sci_map) = sci_ctx.as_object_mut() {
            let contracts = if is_problem_review_v8(review_protocol) {
                RUBRIC_CONTRACTS_V8
            } else {
                RUBRIC_CONTRACTS_V7
            };
            sci_map.insert("rubric_contracts".into(), json!(contracts));
        }
    }
}

fn build_blind_packet_inner(input: &BlindPacketInput<'_>) -> CoreResult<Value> {
    let BlindPacketInput {
        problem_meta,
        problem_areas,
        candidates,
        current_statement,
        value_reviews,
        assignments,
        carried_imports,
        context_events,
        output_refusals,
        problem_values,
        problem_lineages,
        form_outcomes,
        events,
        artifacts,
        role,
        dossier_id,
        reviewer_id,
        context,
    } = *input;
    if !REVIEW_ROLES.contains(&role) {
        return Err(CoreError::Validation(format!(
            "invalid review role '{role}'"
        )));
    }
    let ctx_obj = require_obj(context, "review context")?;
    check_no_caller_prompt(ctx_obj)?;
    let norm_reviewer = normalize_actor_id(reviewer_id);
    if norm_reviewer.is_empty() {
        return Err(CoreError::Validation(
            "reviewer_id must not be empty".into(),
        ));
    }

    if let Some(meta) = problem_meta
        && let Some(authors) = meta.get("authors").and_then(Value::as_array)
        && authors
            .iter()
            .filter_map(Value::as_str)
            .any(|a| normalize_actor_id(a) == norm_reviewer)
    {
        return Err(CoreError::Validation(format!(
            "review_not_independent: reviewer '{reviewer_id}' is listed in workspace.problem.authors"
        )));
    }

    if role == "adjudicator" {
        let review_ids: Vec<String> = ctx_obj
            .get("review_ids")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        if review_ids.len() != 2 || review_ids[0] == review_ids[1] {
            return Err(CoreError::Validation(
                "adjudicator context.review_ids must contain 2 distinct value_review IDs".into(),
            ));
        }
        let mut reviewed_dossiers = BTreeSet::new();
        for rid in &review_ids {
            let vr = value_reviews.get(rid).ok_or_else(|| {
                CoreError::Validation(format!(
                    "unknown value_review '{rid}' in adjudicator context"
                ))
            })?;
            if let Some(did) = vr.get("dossier_id").and_then(Value::as_str) {
                reviewed_dossiers.insert(did.to_string());
            }
            if let Some(asg_id) = vr.get("assignment_id").and_then(Value::as_str)
                && let Some(asg) = assignments.get(asg_id)
                && let Some(orig_rev) = asg.get("reviewer_id").and_then(Value::as_str)
                && normalize_actor_id(orig_rev) == norm_reviewer
            {
                return Err(CoreError::Validation(format!(
                    "review_not_independent: adjudicator '{reviewer_id}' authored reviewed value_review '{rid}'"
                )));
            }
        }
        if reviewed_dossiers.len() != 1
            || dossier_id.is_some_and(|d| !reviewed_dossiers.contains(d))
        {
            return Err(CoreError::Validation(
                "adjudicator review_ids must belong to the same dossier_id".into(),
            ));
        }
        if problem_meta.is_some() {
            for asg in assignments.values() {
                let r = asg.get("role").and_then(Value::as_str).unwrap_or("");
                let same_reviewer = asg
                    .get("reviewer_id")
                    .and_then(Value::as_str)
                    .is_some_and(|rv| normalize_actor_id(rv) == norm_reviewer);
                let blocks = matches!(r, "bar" | "slate")
                    || (r == "result"
                        && asg.get("dossier_id").and_then(Value::as_str) == dossier_id);
                if same_reviewer && blocks {
                    return Err(CoreError::Validation(format!(
                        "review_not_independent: adjudicator '{reviewer_id}' participated in prior problem '{r}' review"
                    )));
                }
            }
        }
        if let Some(corr) = ctx_obj.get("correction").filter(|v| !v.is_null()) {
            let corr_obj = require_obj(corr, "context.correction")?;
            let _ = require_enum(corr_obj, "kind", CORRECTION_KINDS)?;
            let _ = require_str(corr_obj, "claim")?;
            let _ = require_str(corr_obj, "reason")?;
            let has_prior = corr_obj
                .get("prior_adjudication_id")
                .is_some_and(|v| !v.is_null());
            let has_expl = corr_obj
                .get("new_error_explanation")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            if has_prior != has_expl {
                return Err(CoreError::Validation(
                    "context.correction.new_error_explanation is required iff prior_adjudication_id is non-null".into(),
                ));
            }
        }
        return Ok(json!({
            "protocol": REVIEW_PROTOCOL,
            "policy": ADJUDICATOR_POLICY,
            "role": role,
            "dossier_id": dossier_id,
            "reviewer_id": reviewer_id,
            "context": context,
        }));
    }

    if let Some(meta) = problem_meta
        && matches!(role, "bar" | "slate" | "result")
    {
        let area_list: Vec<Value> = problem_areas.values().cloned().collect();
        let carry_digest = compute_carry_set_digest(carried_imports)?;
        let review_protocol = meta.get("review_protocol").and_then(Value::as_str);
        let has_v7_contracts = has_problem_review_v7_contracts(review_protocol);
        let is_v8 = is_problem_review_v8(review_protocol);
        let mut packet = match role {
            "bar" => json!({
                "protocol": PROBLEM_REVIEW_PROTOCOL,
                "role": "bar",
                "dossier_id": dossier_id,
                "reviewer_id": reviewer_id,
                "area": meta.get("area"),
                "field": meta.get("field"),
                "source_inventory": ctx_obj.get("source_inventory").cloned().unwrap_or_else(|| json!([])),
                "prior_context": ctx_obj.get("prior_context").cloned().unwrap_or(Value::Null),
            }),
            "slate" => {
                let refuted_ids = if has_v7_contracts {
                    collect_refuted_form_and_conjecture_ids(form_outcomes, events, problem_values)
                } else {
                    BTreeSet::new()
                };
                let mut blinded = Vec::new();
                let mut packet_refuted: BTreeSet<String> = BTreeSet::new();
                for cand in candidates.values() {
                    if let Some(mut m) = cand.as_object().cloned() {
                        let cand_refuted = if has_v7_contracts {
                            collect_candidate_refuted_predecessor_ids(&m, &refuted_ids)
                        } else {
                            BTreeSet::new()
                        };
                        for field in SLATE_BLINDED_CANDIDATE_FIELDS {
                            m.remove(*field);
                        }
                        if is_v8 {
                            for field in SLATE_BLINDED_V8_CANDIDATE_FIELDS {
                                m.remove(*field);
                            }
                        }
                        if !has_v7_contracts {
                            m.remove("refuted_predecessor_ids");
                        } else if !cand_refuted.is_empty() {
                            packet_refuted.extend(cand_refuted.iter().cloned());
                            m.insert("refuted_predecessor_ids".into(), json!(cand_refuted));
                        }
                        blinded.push(Value::Object(m));
                    }
                }
                let candidate_set_digest = compute_candidate_set_digest(candidates)?;
                let mut pkt = json!({
                    "protocol": PROBLEM_REVIEW_PROTOCOL,
                    "role": "slate",
                    "dossier_id": dossier_id,
                    "reviewer_id": reviewer_id,
                    "area": meta.get("area"),
                    "field": meta.get("field"),
                    "candidates": blinded,
                    "candidate_set_digest": candidate_set_digest,
                    "problem_objection_carry": {
                        "protocol": "exactory-problem-objection-carry-v1",
                        "import_set_digest": carry_digest,
                    },
                });
                if is_v8 && let Some(map) = pkt.as_object_mut() {
                    let active_lin =
                        find_active_lineage_from_maps(events, problem_lineages, None, None)
                            .map(|(_, rec)| rec);
                    let lineage_digest = match active_lin {
                        Some(rec) => Some(compute_lineage_digest(rec)?),
                        None => None,
                    };
                    map.insert(
                        "subject_digests".into(),
                        compute_v8_slate_subject_digests(
                            &candidate_set_digest,
                            &carry_digest,
                            lineage_digest.as_deref(),
                        ),
                    );
                }
                if !packet_refuted.is_empty()
                    && let Some(map) = pkt.as_object_mut()
                {
                    map.insert("refuted_predecessor_ids".into(), json!(packet_refuted));
                }
                if let Some(bar_ids) = ctx_obj.get("bar_review_ids").filter(|v| !v.is_null())
                    && let Some(map) = pkt.as_object_mut()
                {
                    map.insert("bar_review_ids".into(), bar_ids.clone());
                }
                pkt
            }
            _ => {
                let target_candidate_id = ctx_obj
                    .get("candidate_id")
                    .and_then(Value::as_str)
                    .or_else(|| {
                        current_statement
                            .and_then(|s| s.get("candidate_id"))
                            .and_then(Value::as_str)
                    });
                let material_objections = filter_and_dedup_material_objections(
                    ctx_obj.get("material_objections"),
                    target_candidate_id,
                )?;
                let mut pkt = json!({
                    "protocol": PROBLEM_REVIEW_PROTOCOL,
                    "role": "result",
                    "dossier_id": dossier_id,
                    "reviewer_id": reviewer_id,
                    "statement": current_statement.cloned(),
                    "problem_evidence": ctx_obj.get("problem_evidence").cloned().unwrap_or_else(|| json!({})),
                    "material_objections": material_objections,
                    "problem_objection_carry": {
                        "protocol": "exactory-problem-objection-carry-v1",
                        "import_set_digest": carry_digest,
                    },
                });
                let bar_limits = collect_bar_delivery_limits(context_events, assignments);
                let dossier_asg_ids: BTreeSet<String> = match dossier_id {
                    Some(did) => assignments
                        .iter()
                        .filter(|(_, a)| a.get("dossier_id").and_then(Value::as_str) == Some(did))
                        .map(|(aid, _)| aid.clone())
                        .collect(),
                    None => BTreeSet::new(),
                };
                let refused_trace =
                    collect_refusal_trace_for_assignments(output_refusals, &dossier_asg_ids);
                let stmt_id = current_statement.and_then(|s| s.get("id").and_then(Value::as_str));
                let forming_evidence = ctx_obj
                    .get("forming_evidence")
                    .filter(|v| !v.is_null())
                    .cloned()
                    .or_else(|| {
                        let sid = stmt_id?;
                        problem_values
                            .values()
                            .rev()
                            .find(|pv| {
                                pv.get("statement_id").and_then(Value::as_str) == Some(sid)
                                    && pv.get("forming_evidence").is_some_and(|v| !v.is_null())
                            })
                            .and_then(|pv| pv.get("forming_evidence").cloned())
                    });
                if let Some(map) = pkt.as_object_mut() {
                    if !bar_limits.is_empty() {
                        map.insert("bar_delivery_limits".into(), Value::Array(bar_limits));
                    }
                    if !refused_trace.is_empty() {
                        map.insert("refused_attempts".into(), Value::Array(refused_trace));
                    }
                    if let Some(fe) = forming_evidence {
                        map.insert("forming_evidence".into(), fe);
                    }
                    if is_v8 {
                        let active_val =
                            find_active_value_from_maps(events, problem_values, current_statement);
                        let active_lin = find_active_lineage_from_maps(
                            events,
                            problem_lineages,
                            current_statement,
                            active_val,
                        )
                        .map(|(_, rec)| rec);
                        let subject_digests = compute_v8_subject_digests(
                            current_statement,
                            active_val,
                            active_lin,
                            candidates,
                            carried_imports,
                        )?;
                        map.insert("subject_digests".into(), subject_digests);
                    }
                    if let Some(subject_map) =
                        build_verified_review_subject(role, ctx_obj, artifacts)?
                    {
                        for top_key in [
                            "target_id",
                            "objective_id",
                            "contract_digest",
                            "checkpoint_sha256",
                            "packet_sha256",
                        ] {
                            if !map.contains_key(top_key)
                                && let Some(v) = subject_map.get(top_key)
                            {
                                map.insert(top_key.to_string(), v.clone());
                            }
                        }
                        map.insert("review_subject".into(), Value::Object(subject_map));
                    }
                }
                pkt
            }
        };
        stamp_problem_packet_metadata(&mut packet, &area_list, review_protocol);
        return Ok(packet);
    }

    let mut packet = json!({
        "protocol": REVIEW_PROTOCOL,
        "role": role,
        "dossier_id": dossier_id,
        "reviewer_id": reviewer_id,
        "context": context,
    });
    if let Some(subject_map) = build_verified_review_subject(role, ctx_obj, artifacts)?
        && let Some(map) = packet.as_object_mut()
    {
        map.insert("review_subject".into(), Value::Object(subject_map));
    }
    Ok(packet)
}

const NATIVE_MATH_SUBJECT_TRIGGER_KEYS: &[&str] = &[
    "native_packet",
    "native_packet_ref",
    "target_id",
    "checkpoint_sha256",
    "packet_sha256",
    "blind_packet_sha256",
    "result_candidate",
];

const AUXILIARY_REVIEW_SUBJECT_KEYS: &[&str] = &[
    "claim_id",
    "claim_digest",
    "claim_statement",
    "support_ref",
    "reading_id",
    "version_id",
    "locator",
];

/// Single shared native-math trigger predicate used by BOTH assignment creation
/// (`build_verified_review_subject`) and provenance classification
/// (`classify_assignment_native_math_provenance`) so ordinary reading/claim reviews carrying
/// enclosing `objective_id` or `contract_digest` metadata stay consistent across write and read
/// paths (Round 32 P1-3).
fn has_native_math_context_trigger(role: &str, ctx_obj: &Map<String, Value>) -> bool {
    role == "native_math"
        || NATIVE_MATH_SUBJECT_TRIGGER_KEYS
            .iter()
            .any(|key| ctx_obj.get(*key).is_some_and(|v| !v.is_null()))
}

/// Single shared provenance classification rule for `"native_math"` / `"result"` review
/// assignments across assignment creation, snapshot indexing, and chronology validation
/// (Round 31 P0-1 & P1-3, Round 32 P1-3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AssignmentNativeMathProvenance {
    ModernNative,
    HistoricalNative,
    AuthoritativeOrdinary,
    LegacyOrdinary,
    Contradictory,
}

pub(crate) fn classify_assignment_native_math_provenance(
    asg: &Value,
) -> AssignmentNativeMathProvenance {
    let role = asg
        .get("role")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let subject_kind = asg
        .get("subject_kind")
        .and_then(Value::as_str)
        .map(str::trim);
    let has_modern_native_signal = asg
        .pointer("/review_subject/native_packet")
        .is_some_and(Value::is_object)
        || asg
            .get("context")
            .and_then(Value::as_object)
            .is_some_and(|c| {
                c.get("native_packet").is_some_and(|v| !v.is_null())
                    || c.get("native_packet_ref").is_some_and(|v| !v.is_null())
            });
    let has_native_subject_signal = role == "native_math"
        || asg
            .get("context")
            .and_then(Value::as_object)
            .is_some_and(|c| has_native_math_context_trigger(role, c))
        || asg.get("checkpoint_sha256").is_some_and(|v| !v.is_null())
        || asg.get("packet_sha256").is_some_and(|v| !v.is_null())
        || asg
            .get("review_subject")
            .and_then(Value::as_object)
            .is_some_and(|rs| {
                [
                    "target_id",
                    "checkpoint_sha256",
                    "packet_sha256",
                    "subject_envelope",
                    "native_packet",
                    "native_packet_ref",
                    "result_candidate",
                ]
                .iter()
                .any(|k| rs.get(*k).is_some_and(|v| !v.is_null()))
            });
    // Legacy records written before `subject_kind` existed (`subject_kind.is_none()`) treat
    // enclosing `objective_id` / `contract_digest` or `checkpoint-*` `dossier_id` as
    // `HistoricalNative` so corrupted blind packets in historical math scopes fail closed, while
    // modern `subject_kind == "ordinary"` records only check `has_modern_native_signal ||
    // has_native_subject_signal` to match `create_review_assignment` exactly (Round 32 P1-3).
    let has_legacy_native_scope_signal = subject_kind.is_none()
        && (asg
            .get("dossier_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .is_some_and(|s| s.starts_with("checkpoint-"))
            || asg
                .get("review_subject")
                .and_then(Value::as_object)
                .is_some_and(|rs| {
                    rs.get("objective_id").is_some_and(|v| !v.is_null())
                        || rs.get("contract_digest").is_some_and(|v| !v.is_null())
                })
            || asg
                .get("context")
                .and_then(Value::as_object)
                .is_some_and(|c| {
                    c.get("objective_id").is_some_and(|v| !v.is_null())
                        || c.get("contract_digest").is_some_and(|v| !v.is_null())
                }));

    if subject_kind == Some("ordinary") {
        if has_modern_native_signal || has_native_subject_signal {
            AssignmentNativeMathProvenance::Contradictory
        } else {
            AssignmentNativeMathProvenance::AuthoritativeOrdinary
        }
    } else if subject_kind == Some("native_math") || has_modern_native_signal {
        AssignmentNativeMathProvenance::ModernNative
    } else if has_native_subject_signal || has_legacy_native_scope_signal {
        AssignmentNativeMathProvenance::HistoricalNative
    } else {
        AssignmentNativeMathProvenance::LegacyOrdinary
    }
}

pub(crate) fn is_cas_artifact_ref_object(val: &Value) -> bool {
    let Some(obj) = val.as_object() else {
        return false;
    };
    obj.len() == 4
        && obj.get("sha256").is_some_and(Value::is_string)
        && obj.get("path").is_some_and(Value::is_string)
        && obj.get("size").is_some_and(Value::is_u64)
        && obj.get("media_type").is_some_and(Value::is_string)
}

pub(crate) fn read_cas_native_packet(
    raw_ref: &Value,
    artifacts: Option<&ArtifactStore>,
    field_name: &str,
) -> CoreResult<(Value, Value)> {
    let aref: ArtifactRef = serde_json::from_value(raw_ref.clone()).map_err(|err| {
        CoreError::Validation(format!(
            "review_subject_invalid: context.{field_name} is not a valid ArtifactRef: {err}"
        ))
    })?;
    let store = artifacts.ok_or_else(|| {
        CoreError::Validation(format!(
            "review_subject_invalid: cannot resolve CAS context.{field_name} without artifact store"
        ))
    })?;
    let bytes = store.read_verified(&aref).map_err(|err| {
        CoreError::Validation(format!(
            "review_subject_invalid: context.{field_name} failed CAS verification: {err}"
        ))
    })?;
    let text = std::str::from_utf8(&bytes).map_err(|err| {
        CoreError::Validation(format!(
            "review_subject_invalid: context.{field_name} is not valid UTF-8: {err}"
        ))
    })?;
    let parsed = parse_strict_json(text.trim(), DEFAULT_JSON_MAX_DEPTH).map_err(|err| {
        CoreError::Validation(format!(
            "review_subject_invalid: context.{field_name} is not valid JSON: {err}"
        ))
    })?;
    if !parsed.is_object() {
        return Err(CoreError::Validation(format!(
            "review_subject_invalid: context.{field_name} CAS payload must be a JSON object"
        )));
    }
    Ok((parsed, raw_ref.clone()))
}

fn build_verified_review_subject(
    role: &str,
    ctx_obj: &Map<String, Value>,
    artifacts: Option<&ArtifactStore>,
) -> CoreResult<Option<Map<String, Value>>> {
    let requires_native_subject = has_native_math_context_trigger(role, ctx_obj);

    if !requires_native_subject {
        let mut subject = Map::new();
        for key in AUXILIARY_REVIEW_SUBJECT_KEYS {
            if let Some(val) = ctx_obj.get(*key).filter(|v| !v.is_null()) {
                subject.insert((*key).to_string(), val.clone());
            }
        }
        return Ok((!subject.is_empty()).then_some(subject));
    }

    // Strict semantic binding (P0-5): native math review assignments MUST supply the complete
    // native_packet (inline object or verified CAS ArtifactRef); digest-only labels are forbidden.
    let mut cas_ref_val: Option<Value> = None;
    let inline_or_ref = match ctx_obj.get("native_packet").filter(|v| !v.is_null()) {
        Some(val) if is_cas_artifact_ref_object(val) => {
            let (parsed, ref_v) = read_cas_native_packet(val, artifacts, "native_packet")?;
            cas_ref_val = Some(ref_v);
            Some(parsed)
        }
        Some(val) => {
            let obj = val.as_object().ok_or_else(|| {
                CoreError::Validation(
                    "review_subject_invalid: context.native_packet must be a JSON object or ArtifactRef".into(),
                )
            })?;
            if obj.is_empty() {
                return Err(CoreError::Validation(
                    "review_subject_invalid: context.native_packet must not be empty".into(),
                ));
            }
            Some(val.clone())
        }
        None => None,
    };
    let ref_packet = match ctx_obj.get("native_packet_ref").filter(|v| !v.is_null()) {
        Some(val) => {
            let (parsed, ref_v) = read_cas_native_packet(val, artifacts, "native_packet_ref")?;
            cas_ref_val = Some(ref_v);
            Some(parsed)
        }
        None => None,
    };
    let native_packet = match (inline_or_ref, ref_packet) {
        (Some(p1), Some(p2)) => {
            if compute_canonical_digest(&p1)? != compute_canonical_digest(&p2)? {
                return Err(CoreError::Validation(
                    "review_subject_mismatch: context.native_packet disagrees with context.native_packet_ref".into(),
                ));
            }
            p1
        }
        (Some(p), None) | (None, Some(p)) => p,
        (None, None) => {
            return Err(CoreError::Validation(
                "review_subject_missing: native math review assignment requires full 'native_packet' or verified CAS 'native_packet_ref' (digest-only assignments are forbidden)".into(),
            ));
        }
    };

    let computed_digest = compute_canonical_digest(&native_packet)?;
    let pkt_obj = native_packet.as_object().ok_or_else(|| {
        CoreError::Validation("review_subject_invalid: native_packet must be a JSON object".into())
    })?;
    let is_checkpoint_pkt = pkt_obj
        .get("id")
        .and_then(Value::as_str)
        .is_some_and(|s| s.trim().starts_with("checkpoint-"))
        && pkt_obj.get("kind").is_some_and(Value::is_string)
        && pkt_obj.get("claim").is_some_and(Value::is_object);
    let is_closure_pkt =
        pkt_obj.get("kind").and_then(Value::as_str) == Some("objective_closure_candidate");
    let pkt_target_id: Option<&str> = if is_checkpoint_pkt {
        pkt_obj
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    } else if is_closure_pkt {
        pkt_obj
            .get("objective_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    } else {
        pkt_obj
            .get("target_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let pkt_objective_id = pkt_obj
        .get("objective_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let pkt_contract_digest = pkt_obj
        .get("contract_digest")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    // Validate EVERY caller-supplied label against the verified canonical native_packet (P0-5),
    // rejecting leading or trailing whitespace so persisted context labels stay byte-canonical
    // across creation and attestation verification (Round 33 P1-1).
    let read_canonical_ctx_str = |key: &str| -> CoreResult<Option<&str>> {
        match ctx_obj.get(key).filter(|v| !v.is_null()) {
            None => Ok(None),
            Some(v) => {
                let raw = v.as_str().ok_or_else(|| {
                    CoreError::Validation(format!(
                        "review_subject_invalid: context.{key} must be a non-empty string"
                    ))
                })?;
                if raw.trim().is_empty() {
                    return Err(CoreError::Validation(format!(
                        "review_subject_invalid: context.{key} must be a non-empty string"
                    )));
                }
                if raw != raw.trim() {
                    return Err(CoreError::Validation(format!(
                        "review_subject_invalid: context.{key} must not have leading or trailing whitespace"
                    )));
                }
                Ok(Some(raw))
            }
        }
    };
    if let Some(ctx_target) = read_canonical_ctx_str("target_id")?
        && pkt_target_id != Some(ctx_target)
    {
        return Err(CoreError::Validation(format!(
            "review_subject_mismatch: context.target_id '{ctx_target}' does not match native_packet target {:?}",
            pkt_target_id
        )));
    }
    let ctx_objective_id = read_canonical_ctx_str("objective_id")?;
    if let (Some(ctx_obj_id), Some(pkt_oid)) = (ctx_objective_id, pkt_objective_id)
        && pkt_oid != ctx_obj_id
    {
        return Err(CoreError::Validation(format!(
            "review_subject_mismatch: context.objective_id '{ctx_obj_id}' does not match native_packet objective_id '{pkt_oid}'"
        )));
    }
    let ctx_contract_digest = read_canonical_ctx_str("contract_digest")?;
    if let Some(s) = ctx_contract_digest {
        crate::store::validate_sha256_hex(s)?;
    }
    if let Some(pkt_cd) = pkt_contract_digest {
        crate::store::validate_sha256_hex(pkt_cd)?;
    }
    if let (Some(ctx_contract), Some(pkt_cd)) = (ctx_contract_digest, pkt_contract_digest)
        && pkt_cd != ctx_contract
    {
        return Err(CoreError::Validation(format!(
            "review_subject_mismatch: context.contract_digest '{ctx_contract}' does not match native_packet contract_digest '{pkt_cd}'"
        )));
    }
    let effective_objective_id = pkt_objective_id.or(ctx_objective_id);
    let effective_contract_digest = pkt_contract_digest.or(ctx_contract_digest);
    if is_checkpoint_pkt {
        if effective_objective_id.is_none() {
            return Err(CoreError::Validation(
                "review_subject_missing: checkpoint review assignment requires context.objective_id to bind the enclosing objective".into(),
            ));
        }
        if effective_contract_digest.is_none() {
            return Err(CoreError::Validation(
                "review_subject_missing: checkpoint review assignment requires context.contract_digest to bind the enclosing contract".into(),
            ));
        }
    }
    if let Some(ctx_ckpt_sha) = read_canonical_ctx_str("checkpoint_sha256")? {
        if !is_checkpoint_pkt {
            return Err(CoreError::Validation(
                "review_subject_mismatch: context.checkpoint_sha256 requires a checkpoint native_packet".into(),
            ));
        }
        if ctx_ckpt_sha != computed_digest {
            return Err(CoreError::Validation(format!(
                "review_subject_mismatch: context.checkpoint_sha256 '{ctx_ckpt_sha}' does not match native_packet canonical digest '{computed_digest}'"
            )));
        }
    }
    for pkt_key in ["packet_sha256", "blind_packet_sha256"] {
        if let Some(ctx_pkt_sha) = read_canonical_ctx_str(pkt_key)?
            && ctx_pkt_sha != computed_digest
        {
            return Err(CoreError::Validation(format!(
                "review_subject_mismatch: context.{pkt_key} '{ctx_pkt_sha}' does not match native_packet canonical digest '{computed_digest}'"
            )));
        }
    }
    if let Some(ctx_cand) = ctx_obj.get("result_candidate").filter(|v| !v.is_null()) {
        let Some(pkt_cand) = pkt_obj.get("result_candidate").filter(|v| !v.is_null()) else {
            return Err(CoreError::Validation(
                "review_subject_mismatch: context.result_candidate is absent from native_packet"
                    .into(),
            ));
        };
        if compute_canonical_digest(ctx_cand)? != compute_canonical_digest(pkt_cand)? {
            return Err(CoreError::Validation(
                "review_subject_mismatch: context.result_candidate disagrees with native_packet.result_candidate".into(),
            ));
        }
    }

    let mut subject = Map::new();
    subject.insert("native_packet".into(), native_packet.clone());
    subject.insert(
        "packet_sha256".into(),
        Value::String(computed_digest.clone()),
    );
    if is_checkpoint_pkt {
        subject.insert(
            "checkpoint_sha256".into(),
            Value::String(computed_digest.clone()),
        );
    }
    if let Some(tid) = pkt_target_id {
        subject.insert("target_id".into(), Value::String(tid.to_string()));
    }
    if let Some(oid) = effective_objective_id {
        subject.insert("objective_id".into(), Value::String(oid.to_string()));
    }
    if let Some(cd) = effective_contract_digest {
        subject.insert("contract_digest".into(), Value::String(cd.to_string()));
    }
    // Versioned review-subject envelope binding objective, contract, target, and packet digest (P1-D).
    let mut envelope = Map::new();
    envelope.insert("schema_version".into(), json!(2));
    if let Some(oid) = effective_objective_id {
        envelope.insert("objective_id".into(), Value::String(oid.to_string()));
    }
    if let Some(cd) = effective_contract_digest {
        envelope.insert("contract_digest".into(), Value::String(cd.to_string()));
    }
    if let Some(tid) = pkt_target_id {
        envelope.insert("target_id".into(), Value::String(tid.to_string()));
    }
    envelope.insert(
        "packet_sha256".into(),
        Value::String(computed_digest.clone()),
    );
    if is_checkpoint_pkt {
        envelope.insert("checkpoint_sha256".into(), Value::String(computed_digest));
    }
    subject.insert("subject_envelope".into(), Value::Object(envelope));
    if let Some(pkt_cand) = pkt_obj.get("result_candidate").filter(|v| !v.is_null()) {
        subject.insert("result_candidate".into(), pkt_cand.clone());
    }
    if let Some(ref_v) = cas_ref_val {
        subject.insert("native_packet_ref".into(), ref_v);
    }
    for key in AUXILIARY_REVIEW_SUBJECT_KEYS {
        if let Some(val) = ctx_obj.get(*key).filter(|v| !v.is_null()) {
            subject.insert((*key).to_string(), val.clone());
        }
    }
    Ok(Some(subject))
}

pub(crate) fn compute_carry_set_digest(
    carried_imports: &BTreeMap<String, Value>,
) -> CoreResult<String> {
    let mut members: Vec<String> = Vec::new();
    for rec in carried_imports.values() {
        if let Some(keys) = rec.get("member_keys").and_then(Value::as_array) {
            for k in keys.iter().filter_map(Value::as_str) {
                members.push(k.to_string());
            }
        }
    }
    members.sort();
    members.dedup();
    compute_canonical_digest(&json!(members))
}

pub fn build_strategy_packet(
    workspace: &Path,
    dossier_id: Option<&str>,
    role: &str,
    reviewer_id: &str,
    context: Value,
) -> CoreResult<Value> {
    let store = ResearchStore::open(workspace, false)?;
    let artifacts = store.build_artifact_store();
    let snap = store.load_snapshot()?;
    let candidates = find_current_candidates(&snap);
    let stmt = find_current_statement(&snap);
    let mut packet = build_blind_packet_inner(&BlindPacketInput {
        problem_meta: snap.get_record("problem_meta", "workspace"),
        problem_areas: &snap.list_kind("problem_area"),
        candidates: &candidates,
        current_statement: stmt.as_ref(),
        value_reviews: &snap.list_kind("value_review"),
        assignments: &snap.list_kind("review_assignment"),
        carried_imports: &snap.list_kind("problem_objection_carry"),
        context_events: &snap.list_kind("review_context_event"),
        output_refusals: &snap.list_kind("review_output_refusal"),
        problem_values: &snap.list_kind("problem_value"),
        problem_lineages: &snap.list_kind("problem_lineage"),
        form_outcomes: &snap.list_kind("form_outcome"),
        events: &snap.events,
        artifacts: Some(&artifacts),
        role,
        dossier_id,
        reviewer_id,
        context: &context,
    })?;
    if let Some(displays) = context
        .get("required_displays")
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty())
    {
        let fallback_route = json!({});
        let route = context
            .get("route")
            .filter(|v| v.is_object())
            .or_else(|| {
                context
                    .get("route_id")
                    .and_then(Value::as_str)
                    .and_then(|rid| snap.get_record("review_route", rid))
            })
            .unwrap_or(&fallback_route);
        let delivery = preflight_required_displays(route, displays, &store.build_artifact_store());
        if let Some(map) = packet.as_object_mut() {
            map.insert("display_delivery".into(), delivery);
        }
    }
    Ok(packet)
}

fn find_current_candidates_from_map(
    all_candidates: &BTreeMap<String, Value>,
) -> BTreeMap<String, Value> {
    let superseded: BTreeSet<String> = all_candidates
        .values()
        .filter_map(|c| {
            c.get("previous")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect();
    all_candidates
        .iter()
        .filter(|(k, _)| !superseded.contains(*k))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

struct ReplacementTarget<'a> {
    role: &'a str,
    dossier_id: Option<&'a str>,
    reviewer_id: &'a str,
    route_id: &'a str,
    packet: &'a Value,
    packet_sha256: &'a str,
}

fn compute_base_packet_digest(packet: &Value) -> CoreResult<String> {
    let mut normalized = packet.clone();
    if let Some(map) = normalized.as_object_mut() {
        map.remove("refused_attempts");
        if let Some(ctx) = map.get_mut("context").and_then(Value::as_object_mut) {
            ctx.remove("parent_assignment_id");
            ctx.remove("output_refusal");
        }
    }
    compute_canonical_digest(&normalized)
}

fn format_refusal_mismatch(detail: &str) -> CoreError {
    CoreError::Validation(format!("review_refusal_origin_mismatch: {detail}"))
}

fn parse_optional_refusal_str<'a>(
    refusal_ctx: &'a Map<String, Value>,
    field: &str,
) -> CoreResult<Option<&'a str>> {
    match refusal_ctx.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if !s.trim().is_empty() => Ok(Some(s.as_str())),
        Some(_) => Err(format_refusal_mismatch(&format!(
            "output_refusal.{field} must be a non-empty string"
        ))),
    }
}

fn resolve_stored_refusal(tx: &StoreTx, refusal_ctx: &Map<String, Value>) -> CoreResult<Value> {
    let attempt_id = parse_optional_refusal_str(refusal_ctx, "attempt_id")?;
    let id_alias = parse_optional_refusal_str(refusal_ctx, "id")?;
    let refusal_id_alias = parse_optional_refusal_str(refusal_ctx, "refusal_id")?;
    if let (Some(primary), Some(alias)) = (id_alias, refusal_id_alias)
        && primary != alias
    {
        return Err(format_refusal_mismatch(
            "output_refusal.id conflicts with output_refusal.refusal_id",
        ));
    }
    let refusal_id = id_alias.or(refusal_id_alias);
    if let Some(aid) = attempt_id {
        let rec = tx
            .get_record("review_output_refusal", aid)
            .ok_or_else(|| format_refusal_mismatch("referenced review_output_refusal not found"))?;
        if let Some(rid) = refusal_id
            && rec.get("id").and_then(Value::as_str) != Some(rid)
        {
            return Err(format_refusal_mismatch(
                "refusal id does not match review_output_refusal for attempt_id",
            ));
        }
        return Ok(rec.clone());
    }
    let Some(rid) = refusal_id else {
        return Err(format_refusal_mismatch(
            "context.output_refusal must specify attempt_id or refusal id",
        ));
    };
    tx.list_kind("review_output_refusal")
        .into_values()
        .find(|rec| rec.get("id").and_then(Value::as_str) == Some(rid))
        .ok_or_else(|| format_refusal_mismatch("referenced review_output_refusal not found"))
}

fn validate_output_refusal_replacement(
    tx: &StoreTx,
    artifacts: &ArtifactStore,
    parent_id: &str,
    parent: &Value,
    refusal_val: &Value,
    target: &ReplacementTarget<'_>,
) -> CoreResult<()> {
    let refusal_ctx = refusal_val
        .as_object()
        .ok_or_else(|| format_refusal_mismatch("context.output_refusal must be a JSON object"))?;
    if refusal_ctx
        .get("assignment_id")
        .is_some_and(|v| v.as_str() != Some(parent_id))
    {
        return Err(format_refusal_mismatch(
            "output_refusal.assignment_id differs from parent_assignment_id",
        ));
    }
    let role_matches = parent.get("role").and_then(Value::as_str) == Some(target.role)
        && refusal_ctx
            .get("role")
            .is_none_or(|v| v.as_str() == Some(target.role));
    let dossier_matches = parent.get("dossier_id").and_then(Value::as_str) == target.dossier_id
        && refusal_ctx.get("dossier_id").is_none_or(|v| {
            (v.is_null() && target.dossier_id.is_none())
                || v.as_str().is_some_and(|s| Some(s) == target.dossier_id)
        });
    let norm_reviewer = normalize_actor_id(target.reviewer_id);
    let reviewer_matches = parent
        .get("reviewer_id")
        .and_then(Value::as_str)
        .is_some_and(|r| normalize_actor_id(r) == norm_reviewer)
        && refusal_ctx.get("reviewer_id").is_none_or(|v| {
            v.as_str()
                .is_some_and(|r| normalize_actor_id(r) == norm_reviewer)
        });
    let route_matches = parent.get("route_id").and_then(Value::as_str) == Some(target.route_id)
        && refusal_ctx
            .get("route_id")
            .is_none_or(|v| v.as_str() == Some(target.route_id));
    if !(role_matches && dossier_matches && reviewer_matches && route_matches) {
        return Err(format_refusal_mismatch(
            "replacement role, dossier_id, reviewer_id, or route_id does not match predecessor",
        ));
    }

    let parent_pkt_val = parent
        .get("packet")
        .ok_or_else(|| format_refusal_mismatch("predecessor assignment missing packet artifact"))?;
    let parent_pkt_sha = parent_pkt_val
        .get("sha256")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format_refusal_mismatch("predecessor assignment packet missing sha256"))?;
    for alias_val in [
        refusal_ctx.get("packet_sha256"),
        refusal_ctx.get("packet_digest"),
    ]
    .into_iter()
    .flatten()
    {
        if !alias_val.is_null() && alias_val.as_str() != Some(parent_pkt_sha) {
            return Err(format_refusal_mismatch(
                "declared packet digest does not match predecessor packet sha256",
            ));
        }
    }
    if let Some(pkt_val) = refusal_ctx.get("packet").filter(|v| !v.is_null()) {
        let pkt_obj = pkt_val.as_object().ok_or_else(|| {
            format_refusal_mismatch("output_refusal.packet must be a JSON object")
        })?;
        if let Some(sha_val) = pkt_obj.get("sha256").filter(|v| !v.is_null())
            && sha_val.as_str() != Some(parent_pkt_sha)
        {
            return Err(format_refusal_mismatch(
                "declared packet digest does not match predecessor packet sha256",
            ));
        }
    }
    if target.packet_sha256 != parent_pkt_sha {
        let parent_pkt_ref: ArtifactRef = serde_json::from_value(parent_pkt_val.clone())
            .map_err(|_| format_refusal_mismatch("invalid predecessor packet ArtifactRef"))?;
        let parent_pkt_bytes = artifacts
            .read_verified(&parent_pkt_ref)
            .map_err(|_| format_refusal_mismatch("failed to read predecessor packet artifact"))?;
        let parent_pkt: Value = serde_json::from_slice(&parent_pkt_bytes)
            .map_err(|_| format_refusal_mismatch("invalid predecessor packet JSON"))?;
        if compute_base_packet_digest(&parent_pkt)? != compute_base_packet_digest(target.packet)? {
            return Err(format_refusal_mismatch(
                "replacement packet diverges from predecessor assignment packet",
            ));
        }
    }

    let routes = tx.records_of_kind("review_route");
    let attempts_tbl = tx.records_of_kind("review_attempt");
    let refusals = tx.records_of_kind("review_output_refusal");
    let attempts = tx.list_kind("review_attempt");
    let invocations = tx.list_kind("review_invocation");
    let corrections = tx.records_of_kind("review_output_correction");
    let parent_route_id = parent
        .get("route_id")
        .and_then(Value::as_str)
        .filter(|id| !id.trim().is_empty());
    let (accepted, _refused) =
        compute_assignment_attempts(routes, attempts_tbl, refusals, parent_id, parent_route_id);
    if !accepted.is_empty() {
        return Err(CoreError::Validation(format!(
            "review_resampling_forbidden: predecessor assignment '{parent_id}' already has an accepted attempt"
        )));
    }
    if iter_record_values(corrections)
        .any(|c| c.get("assignment_id").and_then(Value::as_str) == Some(parent_id))
    {
        return Err(CoreError::Validation(format!(
            "review_resampling_forbidden: predecessor assignment '{parent_id}' already has a review_output_correction"
        )));
    }
    if has_pending_invocation(&invocations, &attempts, parent_id) {
        return Err(format_refusal_mismatch(
            "predecessor assignment has a pending review invocation",
        ));
    }

    let stored_refusal = resolve_stored_refusal(tx, refusal_ctx)?;
    if stored_refusal.get("assignment_id").and_then(Value::as_str) != Some(parent_id) {
        return Err(format_refusal_mismatch(
            "review_output_refusal does not belong to parent_assignment_id",
        ));
    }
    for field in ["code", "check"] {
        if let Some(val) = refusal_ctx.get(field)
            && stored_refusal.get(field) != Some(val)
        {
            return Err(format_refusal_mismatch(
                "output_refusal field disagrees with stored review_output_refusal",
            ));
        }
    }
    let stored_attempt_id = stored_refusal
        .get("attempt_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            format_refusal_mismatch("stored review_output_refusal missing attempt_id")
        })?;
    let assignments = tx.list_kind("review_assignment");
    let has_existing_replacement = assignments.values().any(|asg| {
        if !is_refusal_replacement_assignment(asg) {
            return false;
        }
        if extract_assignment_parent_id(asg) == Some(parent_id) {
            return true;
        }
        asg.get("context")
            .and_then(|c| c.get("output_refusal"))
            .and_then(|r| r.get("attempt_id"))
            .and_then(Value::as_str)
            == Some(stored_attempt_id)
    });
    if has_existing_replacement {
        return Err(format_refusal_mismatch(
            "predecessor assignment or refused attempt already has a refusal-replacement assignment",
        ));
    }
    let stored_attempt = attempts
        .get(stored_attempt_id)
        .ok_or_else(|| format_refusal_mismatch("referenced review_attempt not found"))?;
    if stored_attempt.get("assignment_id").and_then(Value::as_str) != Some(parent_id) {
        return Err(format_refusal_mismatch(
            "referenced review_attempt does not belong to parent_assignment_id",
        ));
    }
    let attempt_out_digest = stored_attempt
        .get("output")
        .and_then(|o| o.get("sha256"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            format_refusal_mismatch("referenced review_attempt missing output sha256")
        })?;
    match stored_refusal.get("output_digest") {
        Some(val) if val.as_str() == Some(attempt_out_digest) => {}
        None | Some(Value::Null) => {
            return Err(format_refusal_mismatch(
                "stored review_output_refusal missing output_digest",
            ));
        }
        Some(_) => {
            return Err(format_refusal_mismatch(
                "review_output_refusal output_digest differs from review_attempt output sha256",
            ));
        }
    }
    if let Some(declared_out) = refusal_ctx.get("output_digest").filter(|v| !v.is_null())
        && declared_out.as_str() != Some(attempt_out_digest)
    {
        return Err(format_refusal_mismatch(
            "declared output_digest differs from refused review_attempt output sha256",
        ));
    }
    Ok(())
}

fn resolve_parent_assignment_id(context: &Value) -> CoreResult<Option<String>> {
    match context.get("parent_assignment_id") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.is_empty() => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(CoreError::Validation(
            "context.parent_assignment_id must be null or a string".into(),
        )),
    }
}

pub fn create_review_assignment(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_obj(&payload, "review assignment payload")?;
    let id = require_str(obj, "id")?.to_string();
    let route_id = require_str(obj, "route_id")?.to_string();
    let role = require_enum(obj, "role", REVIEW_ROLES)?.to_string();
    let reviewer_id = require_str(obj, "reviewer_id")?.to_string();
    let author_id = require_str(obj, "author_id")?.to_string();
    let dossier_id = obj
        .get("dossier_id")
        .and_then(Value::as_str)
        .map(str::to_string);
    let context = obj
        .get("context")
        .filter(|v| v.is_object())
        .cloned()
        .ok_or_else(|| CoreError::Validation("field 'context' must be a JSON object".into()))?;
    let parent_id_opt = resolve_parent_assignment_id(&context)?;

    let required_displays = context
        .get("required_displays")
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty())
        .cloned();
    let store = ResearchStore::open(workspace, false)?;
    let artifacts = store.build_artifact_store();

    store.mutate_with_revision(
        "review.assignment",
        payload,
        Some(expected_revision),
        request_id,
        |tx, rev| {
            if tx.get_record("review_assignment", &id).is_some() {
                return Err(CoreError::Validation(format!(
                    "record_conflict: immutable record 'review_assignment/{id}' already exists"
                )));
            }
            let norm_author = normalize_actor_id(&author_id);
            if !norm_author.is_empty() && normalize_actor_id(&reviewer_id) == norm_author {
                return Err(CoreError::Validation(format!(
                    "review_not_independent: reviewer '{reviewer_id}' matches author_id '{author_id}'"
                )));
            }
            if let Some(meta) = tx.get_record("problem_meta", "workspace")
                && let Some(authors) = meta.get("authors").and_then(Value::as_array)
                && !authors
                    .iter()
                    .filter_map(Value::as_str)
                    .any(|a| normalize_actor_id(a) == normalize_actor_id(&author_id))
            {
                return Err(CoreError::Validation(format!(
                    "invalid author_id '{author_id}': must be listed in workspace.problem.authors"
                )));
            }

            let problem_areas = tx.list_kind("problem_area");
            let current_candidates =
                find_current_candidates_from_map(&tx.list_kind("problem_candidate"));
            let current_statement = find_current_statement_in_tx(tx);
            let value_reviews = tx.list_kind("value_review");
            let assignments = tx.list_kind("review_assignment");
            let carried_imports = tx.list_kind("problem_objection_carry");
            let context_events = tx.list_kind("review_context_event");
            let output_refusals = tx.list_kind("review_output_refusal");
            let problem_values = tx.list_kind("problem_value");
            let problem_lineages = tx.list_kind("problem_lineage");
            let form_outcomes = tx.list_kind("form_outcome");
            let problem_meta = tx.get_record("problem_meta", "workspace");
            let problem_protocol = problem_meta
                .and_then(|meta| meta.get("review_protocol"))
                .and_then(Value::as_str);
            let snapshot_events = if (role == "slate" && has_problem_review_v7_contracts(problem_protocol))
                || (matches!(role.as_str(), "slate" | "result") && is_problem_review_v8(problem_protocol))
            {
                store.load_snapshot()?.events
            } else {
                Vec::new()
            };
            let mut packet = build_blind_packet_inner(&BlindPacketInput {
                problem_meta,
                problem_areas: &problem_areas,
                candidates: &current_candidates,
                current_statement: current_statement.as_ref(),
                value_reviews: &value_reviews,
                assignments: &assignments,
                carried_imports: &carried_imports,
                context_events: &context_events,
                output_refusals: &output_refusals,
                problem_values: &problem_values,
                problem_lineages: &problem_lineages,
                form_outcomes: &form_outcomes,
                events: &snapshot_events,
                artifacts: Some(&artifacts),
                role: &role,
                dossier_id: dossier_id.as_deref(),
                reviewer_id: &reviewer_id,
                context: &context,
            })?;

            let route_state = evaluate_route_state_from_maps(
                tx.records_of_kind("review_route"),
                tx.records_of_kind("review_route_probe"),
                tx.records_of_kind("review_context_event"),
                &route_id,
            )?;
            if route_state.get("retired").and_then(Value::as_bool) == Some(true) {
                return Err(CoreError::Validation(format!(
                    "route_retired: route '{route_id}' is retired"
                )));
            }
            if route_state.get("context_status").and_then(Value::as_str)
                != Some("verified_for_route")
            {
                return Err(CoreError::Validation(format!(
                    "review_route_unverified: route '{route_id}' status is '{}'",
                    route_state["context_status"]
                        .as_str()
                        .unwrap_or("unverified")
                )));
            }

            let display_delivery = match (&required_displays, tx.get_record("review_route", &route_id)) {
                (Some(displays), Some(route)) => {
                    let delivery = preflight_required_displays(route, displays, &artifacts);
                    if let Some(map) = packet.as_object_mut() {
                        map.insert("display_delivery".into(), delivery.clone());
                    }
                    Some(delivery)
                }
                _ => None,
            };
            let packet_bytes = encode_canonical_json(&packet)?;
            let packet_sha256 = compute_sha256_hex(packet_bytes.as_bytes());

            let parent_asg = match &parent_id_opt {
                Some(parent_id) => {
                    let found = assignments.get(parent_id).ok_or_else(|| {
                        CoreError::Validation(format!(
                            "review_record_missing: predecessor review_assignment '{parent_id}' not found"
                        ))
                    })?;
                    Some((parent_id.as_str(), found))
                }
                None => None,
            };
            let mut has_validated_refusal = false;
            if let Some(refusal_val) = context.get("output_refusal").filter(|v| !v.is_null()) {
                let Some((parent_id, parent)) = &parent_asg else {
                    return Err(format_refusal_mismatch(
                        "context.output_refusal requires context.parent_assignment_id",
                    ));
                };
                let target = ReplacementTarget {
                    role: &role,
                    dossier_id: dossier_id.as_deref(),
                    reviewer_id: &reviewer_id,
                    route_id: &route_id,
                    packet: &packet,
                    packet_sha256: &packet_sha256,
                };
                validate_output_refusal_replacement(
                    tx,
                    &artifacts,
                    parent_id,
                    parent,
                    refusal_val,
                    &target,
                )?;
                has_validated_refusal = true;
            }

            if is_problem_review_v8(problem_protocol)
                && matches!(role.as_str(), "bar" | "slate" | "result")
            {
                let norm_new_reviewer = normalize_actor_id(&reviewer_id);
                if let Some((parent_id, parent)) = &parent_asg {
                    if !has_validated_refusal {
                        let parent_role_ok =
                            parent.get("role").and_then(Value::as_str) == Some(role.as_str());
                        let parent_dossier_ok =
                            parent.get("dossier_id").and_then(Value::as_str) == dossier_id.as_deref();
                        let parent_reviewer_ok = parent
                            .get("reviewer_id")
                            .and_then(Value::as_str)
                            .is_some_and(|rv| normalize_actor_id(rv) == norm_new_reviewer);
                        let parent_route_ok =
                            parent.get("route_id").and_then(Value::as_str) == Some(route_id.as_str());
                        if !(parent_role_ok
                            && parent_dossier_ok
                            && parent_reviewer_ok
                            && parent_route_ok)
                        {
                            return Err(CoreError::Validation(format!(
                                "review_not_independent: parent_assignment_id '{parent_id}' is neither a validated output_refusal replacement nor a same-slot continuation matching (role, dossier_id, reviewer_id, route_id)"
                            )));
                        }
                    }
                } else {
                    let resolve_route_lineage_opt = |rid: &str| -> Option<ModelLineage> {
                        let route = tx.get_record("review_route", rid)?;
                        let adapter = route.get("adapter").and_then(Value::as_str)?;
                        let model = route.get("model").and_then(Value::as_str).unwrap_or("");
                        let endpoint = route.get("endpoint").and_then(Value::as_str);
                        Some(resolve_model_lineage(adapter, model, endpoint))
                    };
                    let replaced_ids: BTreeSet<String> = assignments
                        .values()
                        .filter(|asg| is_refusal_replacement_assignment(asg))
                        .filter_map(|asg| {
                            asg.get("context")
                                .and_then(|c| c.get("parent_assignment_id"))
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                        })
                        .collect();
                    let verified_routes: Vec<(String, Option<ModelLineage>)> = tx
                        .records_of_kind("review_route")
                        .into_iter()
                        .flat_map(|routes| routes.keys())
                        .filter(|rid| {
                            evaluate_route_state_from_maps(
                                tx.records_of_kind("review_route"),
                                tx.records_of_kind("review_route_probe"),
                                tx.records_of_kind("review_context_event"),
                                rid,
                            )
                            .is_ok_and(|st| {
                                st.get("context_status").and_then(Value::as_str)
                                    == Some("verified_for_route")
                                    && st.get("retired").and_then(Value::as_bool) != Some(true)
                            })
                        })
                        .map(|rid| (rid.clone(), resolve_route_lineage_opt(rid)))
                        .collect();
                    let new_lineage = resolve_route_lineage_opt(&route_id);
                    let has_other_verified_route =
                        verified_routes.iter().any(|(rid, _)| rid != &route_id);
                    let has_other_verified_lineage = new_lineage
                        .as_ref()
                        .is_some_and(|nl| nl.model_family != "unknown")
                        && verified_routes.iter().any(|(_, lin)| {
                            lin.as_ref().is_some_and(|l| {
                                l.model_family != "unknown" && Some(l) != new_lineage.as_ref()
                            })
                        });
                    let new_subject_digests = packet.get("subject_digests");
                    for (other_id, other_asg) in &assignments {
                        if replaced_ids.contains(other_id) {
                            continue;
                        }
                        if other_asg.get("role").and_then(Value::as_str) != Some(role.as_str()) {
                            continue;
                        }
                        let same_subject_or_round = if matches!(role.as_str(), "slate" | "result")
                            && let Some(new_dig) = new_subject_digests
                        {
                            let other_dig = other_asg
                                .get("packet")
                                .and_then(|pv| serde_json::from_value::<ArtifactRef>(pv.clone()).ok())
                                .and_then(|aref| artifacts.read_verified(&aref).ok())
                                .and_then(|bytes| std::str::from_utf8(&bytes).ok().map(str::to_string))
                                .and_then(|raw| parse_strict_json(&raw, DEFAULT_JSON_MAX_DEPTH).ok())
                                .and_then(|pkt| pkt.get("subject_digests").cloned());
                            if let Some(ref od) = other_dig {
                                od == new_dig
                            } else {
                                other_asg.get("dossier_id").and_then(Value::as_str)
                                    == dossier_id.as_deref()
                            }
                        } else {
                            other_asg.get("dossier_id").and_then(Value::as_str)
                                == dossier_id.as_deref()
                        };
                        if !same_subject_or_round {
                            continue;
                        }
                        let other_rev = normalize_actor_id(
                            other_asg
                                .get("reviewer_id")
                                .and_then(Value::as_str)
                                .unwrap_or(""),
                        );
                        if other_rev == norm_new_reviewer {
                            return Err(CoreError::Validation(format!(
                                "review_not_independent: reviewer '{reviewer_id}' already holds an independent slot '{other_id}' for role '{role}' on the active subject/round"
                            )));
                        }
                        let other_route_id = other_asg
                            .get("route_id")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        if has_other_verified_lineage {
                            let other_lineage = resolve_route_lineage_opt(other_route_id);
                            if other_lineage.as_ref().is_some_and(|ol| {
                                ol.model_family != "unknown" && Some(ol) == new_lineage.as_ref()
                            }) {
                                return Err(CoreError::Validation(format!(
                                    "review_not_independent: route '{route_id}' shares resolved model lineage with slot '{other_id}' (route '{other_route_id}') while a verified route with a distinct lineage is available"
                                )));
                            }
                        } else if has_other_verified_route && other_route_id == route_id {
                            return Err(CoreError::Validation(format!(
                                "review_not_independent: route '{route_id}' is already assigned to slot '{other_id}' while another verified non-retired route is available"
                            )));
                        }
                    }
                }
            }
            let slot_id = match &parent_asg {
                Some((parent_id, parent)) => parent
                    .get("slot_id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(parent_id)
                    .to_string(),
                None => id.clone(),
            };

            let packet_ref = artifacts.put_bytes(packet_bytes.as_bytes(), "application/json")?;
            // Persist `"native_math"` strictly for native mathematics subjects (`role == "native_math"`
            // or a verified `review_subject.native_packet`), keeping ordinary auxiliary reading/claim
            // reviews (`AUXILIARY_REVIEW_SUBJECT_KEYS`) as `"ordinary"` (Round 31 P1-3).
            let has_native_review_subject = packet
                .pointer("/review_subject/native_packet")
                .is_some_and(Value::is_object);
            let subject_kind = if has_native_review_subject || role == "native_math" {
                "native_math"
            } else {
                "ordinary"
            };
            let mut record = json!({
                "id": id,
                "slot_id": slot_id,
                "route_id": route_id,
                "route_digest": route_state["route_digest"],
                "dossier_id": dossier_id,
                "role": role,
                "subject_kind": subject_kind,
                "reviewer_id": reviewer_id,
                "author_id": author_id,
                "context": context,
                "packet": packet_ref,
                "origin": "instrumented",
                "recorded_revision": rev,
            });
            if let (Some(delivery), Some(map)) = (display_delivery, record.as_object_mut()) {
                map.insert("display_delivery".into(), delivery);
            }
            put_immutable_record(tx, "review_assignment", &id, record.clone())?;
            Ok(record)
        },
    )
}

fn find_active_stop<'a>(
    stops: &'a BTreeMap<String, Value>,
    assignment: &Value,
) -> Option<&'a Value> {
    let asg_id = assignment.get("id").and_then(Value::as_str).unwrap_or("");
    let slot_id = assignment
        .get("slot_id")
        .and_then(Value::as_str)
        .unwrap_or(asg_id);
    stops.values().find(|st| {
        if st.get("status").and_then(Value::as_str) != Some("active") {
            return false;
        }
        match st
            .get("scope")
            .and_then(|s| s.get("kind"))
            .and_then(Value::as_str)
        {
            Some("store") => true,
            Some("chain") => {
                let s_root = st["scope"]
                    .get("root_assignment_id")
                    .and_then(Value::as_str);
                let s_slot = st["scope"].get("slot_id").and_then(Value::as_str);
                s_root == Some(asg_id) || s_slot == Some(slot_id)
            }
            _ => false,
        }
    })
}

fn compute_assignment_attempts_from_slice(
    routes: BorrowedRecordTable<'_>,
    candidate_attempts: &[&Value],
    refusals: BorrowedRecordTable<'_>,
    assignment_id: &str,
    fallback_route_id: Option<&str>,
) -> (Vec<Value>, Vec<Value>) {
    let mut completed: Vec<Value> = candidate_attempts
        .iter()
        .copied()
        .filter(|a| {
            if a.get("assignment_id").and_then(Value::as_str) != Some(assignment_id)
                || a.get("origin").and_then(Value::as_str) != Some("instrumented")
                || a.get("status").and_then(Value::as_str) != Some("completed")
            {
                return false;
            }
            let route_adapter = resolve_record_route_adapter(routes, a, fallback_route_id);
            is_context_evidence_verified(a, route_adapter, true)
        })
        .cloned()
        .collect();
    completed.sort_by_key(|a| {
        (
            a.get("recorded_revision")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            a.get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        )
    });
    let mut accepted = Vec::new();
    let mut refused = Vec::new();
    for att in completed {
        let aid = att.get("id").and_then(Value::as_str).unwrap_or("");
        if contains_record_key(refusals, aid) {
            refused.push(att);
        } else {
            accepted.push(att);
        }
    }
    (accepted, refused)
}

fn compute_assignment_attempts(
    routes: BorrowedRecordTable<'_>,
    attempts: BorrowedRecordTable<'_>,
    refusals: BorrowedRecordTable<'_>,
    assignment_id: &str,
    fallback_route_id: Option<&str>,
) -> (Vec<Value>, Vec<Value>) {
    let matching: Vec<&Value> = iter_record_values(attempts)
        .filter(|a| a.get("assignment_id").and_then(Value::as_str) == Some(assignment_id))
        .collect();
    compute_assignment_attempts_from_slice(
        routes,
        &matching,
        refusals,
        assignment_id,
        fallback_route_id,
    )
}

fn has_pending_invocation(
    invocations: &BTreeMap<String, Value>,
    attempts: &BTreeMap<String, Value>,
    assignment_id: &str,
) -> bool {
    invocations.iter().any(|(inv_id, inv)| {
        inv.get("assignment_id").and_then(Value::as_str) == Some(assignment_id)
            && !attempts.contains_key(inv_id)
    })
}

pub fn record_review_run(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    record_review_run_with_origin(
        workspace,
        payload,
        expected_revision,
        request_id,
        "instrumented",
    )
}

pub fn record_imported_review_run(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_obj(&payload, "review run payload")?;
    reject_imported_instrumented_origin(obj, "review run")?;
    record_review_run_with_origin(
        workspace,
        payload,
        expected_revision,
        request_id,
        "imported",
    )
}

fn record_review_run_with_origin(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
    origin: &str,
) -> CoreResult<Value> {
    let obj = require_obj(&payload, "review run payload")?;
    let id = require_str(obj, "id")?.to_string();
    let assignment_id = require_str(obj, "assignment_id")?.to_string();
    let status = parse_optional_attempt_status(obj, "attempt")?.to_string();
    validate_optional_array_field(obj, "leaked_excluded_tokens")?;
    let is_pending_only = obj.get("pending").and_then(Value::as_bool) == Some(true);
    let raw_obj = obj.clone();
    let output_val = obj.get("output").cloned().unwrap_or(Value::Null);
    if !output_val.is_null() {
        let aref: ArtifactRef = serde_json::from_value(output_val.clone())
            .map_err(|e| CoreError::Validation(format!("invalid output ArtifactRef: {e}")))?;
        let store_check = ResearchStore::open(workspace, false)?;
        store_check.build_artifact_store().verify_any(&aref)?;
    }
    let usage = obj.get("usage").cloned().unwrap_or_else(|| json!({}));
    let context_evidence = obj.get("context_evidence").cloned();
    let unverified_reasons = obj.get("unverified_reasons").cloned();
    let leaked_excluded_tokens = obj
        .get("leaked_excluded_tokens")
        .and_then(Value::as_array)
        .filter(|items| !items.is_empty())
        .cloned()
        .map(Value::Array);
    let passthrough_fields: Vec<(&'static str, Value)> = REVIEW_RUN_PASSTHROUGH_FIELDS
        .iter()
        .copied()
        .filter_map(|field| {
            obj.get(field)
                .filter(|val| !val.is_null())
                .cloned()
                .map(|val| (field, val))
        })
        .collect();

    let store = ResearchStore::open(workspace, false)?;
    store.mutate_with_revision(
        "review.invoke",
        payload,
        Some(expected_revision),
        request_id,
        |tx, rev| {
            let asg = tx
                .get_record("review_assignment", &assignment_id)
                .ok_or_else(|| {
                    CoreError::Validation(format!("unknown review_assignment '{assignment_id}'"))
                })?
                .clone();
            let stops = tx.list_kind("review_stop");
            if let Some(stop) = find_active_stop(&stops, &asg) {
                return Err(CoreError::Validation(format!(
                    "review_stopped: standing stop '{}' blocks assignment '{assignment_id}'",
                    stop["id"].as_str().unwrap_or("")
                )));
            }
            let route_id = asg.get("route_id").and_then(Value::as_str).unwrap_or("");
            let route_state = evaluate_route_state_from_maps(
                tx.records_of_kind("review_route"),
                tx.records_of_kind("review_route_probe"),
                tx.records_of_kind("review_context_event"),
                route_id,
            )?;
            if route_state.get("retired").and_then(Value::as_bool) == Some(true) {
                return Err(CoreError::Validation(format!(
                    "route_retired: route '{route_id}' is retired"
                )));
            }
            if route_state.get("context_status").and_then(Value::as_str)
                != Some("verified_for_route")
            {
                return Err(CoreError::Validation(format!(
                    "review_route_unverified: route '{route_id}' is not verified"
                )));
            }
            let route = tx.get_record("review_route", route_id).ok_or_else(|| {
                CoreError::Validation(format!("unknown review_route '{route_id}'"))
            })?;
            let route_spec = resolve_route_adapter_spec(route, route_id)?;
            if !is_pending_only
                || raw_obj
                    .get("context_evidence")
                    .is_some_and(|val| !val.is_null())
            {
                let effective_status = if is_pending_only {
                    "incomplete"
                } else {
                    status.as_str()
                };
                validate_written_context_evidence(
                    &raw_obj,
                    effective_status,
                    "review attempt",
                    route_spec,
                )?;
            } else if let Some(raw_obs) = raw_obj
                .get("observed_request")
                .filter(|val| !val.is_null())
            {
                validate_written_observed_request(
                    raw_obs,
                    None,
                    "incomplete",
                    "review invocation",
                    route_spec,
                )?;
            }

            let invocations = tx.list_kind("review_invocation");
            let attempts = tx.list_kind("review_attempt");
            if has_pending_invocation(&invocations, &attempts, &assignment_id) {
                return Err(CoreError::Validation(format!(
                    "review_invocation_pending: assignment '{assignment_id}' has an unfinished invocation"
                )));
            }
            let fallback_route_id = (!route_id.trim().is_empty()).then_some(route_id);
            let (accepted, refused) = compute_assignment_attempts(
                tx.records_of_kind("review_route"),
                tx.records_of_kind("review_attempt"),
                tx.records_of_kind("review_output_refusal"),
                &assignment_id,
                fallback_route_id,
            );
            if !accepted.is_empty() {
                return Err(CoreError::Validation(format!(
                    "review_resampling_forbidden: assignment '{assignment_id}' already has a completed attempt"
                )));
            }
            let max_refused = if asg
                .get("context")
                .and_then(|c| c.get("output_refusal"))
                .is_some_and(|v| !v.is_null())
            {
                1usize
            } else {
                2usize
            };
            if refused.len() >= max_refused {
                return Err(CoreError::Validation(format!(
                    "review_slot_exhausted: assignment '{assignment_id}' reached {max_refused} refused attempts"
                )));
            }

            check_and_admit_call_budget(tx, "review.invoke", &id)?;

            let tier_str = route_spec.assurance_tier.as_str();
            let mut inv_rec = json!({
                "id": id,
                "assignment_id": assignment_id,
                "route_id": route_id,
                "isolation_assurance_tier": tier_str,
                "origin": origin,
                "recorded_revision": rev,
            });
            if let Some(inv_obj) = inv_rec.as_object_mut() {
                for (field, val) in &passthrough_fields {
                    inv_obj.insert((*field).to_string(), val.clone());
                }
            }
            put_immutable_record(tx, "review_invocation", &id, inv_rec.clone())?;
            if is_pending_only {
                return Ok(inv_rec);
            }
            let mut att_rec = json!({
                "id": id,
                "assignment_id": assignment_id,
                "route_id": route_id,
                "isolation_assurance_tier": tier_str,
                "status": status,
                "output": output_val,
                "usage": usage,
                "origin": origin,
                "recorded_revision": rev,
            });
            if let Some(att_obj) = att_rec.as_object_mut() {
                if let Some(ev) = context_evidence {
                    att_obj.insert("context_evidence".into(), ev);
                }
                if let Some(reasons) = unverified_reasons {
                    att_obj.insert("unverified_reasons".into(), reasons);
                }
                if let Some(leaked) = leaked_excluded_tokens {
                    att_obj.insert("leaked_excluded_tokens".into(), leaked);
                }
                for (field, val) in &passthrough_fields {
                    att_obj.insert((*field).to_string(), val.clone());
                }
            }
            put_immutable_record(tx, "review_attempt", &id, att_rec.clone())?;
            Ok(att_rec)
        },
    )
}

pub fn record_imported_review_attempt(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_obj(&payload, "imported review attempt payload")?;
    let id = require_str(obj, "id")?.to_string();
    let assignment_id = require_str(obj, "assignment_id")?.to_string();
    let status = require_enum(obj, "status", ATTEMPT_STATUSES)?.to_string();
    let reason = require_str(obj, "reason")?.to_string();
    let output_val = obj.get("output").cloned().unwrap_or(Value::Null);
    if !output_val.is_null() {
        let aref: ArtifactRef = serde_json::from_value(output_val.clone())
            .map_err(|e| CoreError::Validation(format!("invalid output ArtifactRef: {e}")))?;
        ResearchStore::open(workspace, false)?
            .build_artifact_store()
            .verify_any(&aref)?;
    }
    let usage = obj.get("usage").cloned().unwrap_or_else(|| json!({}));

    let store = ResearchStore::open(workspace, false)?;
    store.mutate_with_revision(
        "review.attempt",
        payload,
        Some(expected_revision),
        request_id,
        |tx, rev| {
            if tx.get_record("review_assignment", &assignment_id).is_none() {
                return Err(CoreError::Validation(format!(
                    "unknown review_assignment '{assignment_id}'"
                )));
            }
            let rec = json!({
                "id": id,
                "assignment_id": assignment_id,
                "status": status,
                "output": output_val,
                "reason": reason,
                "usage": usage,
                "origin": "imported",
                "recorded_revision": rev,
            });
            put_immutable_record(tx, "review_attempt", &id, rec.clone())?;
            Ok(rec)
        },
    )
}

pub fn record_output_refusal(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_obj(&payload, "review output refusal payload")?;
    let id = require_str(obj, "id")?.to_string();
    let assignment_id = require_str(obj, "assignment_id")?.to_string();
    let attempt_id = require_str(obj, "attempt_id")?.to_string();
    let code = require_str(obj, "code")?.to_string();
    let check = require_enum(obj, "check", CONTRACT_CHECKS)?.to_string();
    let details = obj.get("details").cloned().unwrap_or(Value::Null);
    let measurements = match obj.get("measurements") {
        None | Some(Value::Null) => None,
        Some(Value::Object(map)) => {
            for (key, val) in map {
                if val.as_u64().is_none() {
                    return Err(CoreError::Validation(format!(
                        "measurements.{key} must be a non-negative integer"
                    )));
                }
            }
            Some(Value::Object(map.clone()))
        }
        Some(_) => {
            return Err(CoreError::Validation(
                "field 'measurements' must be a JSON object of non-negative integers".into(),
            ));
        }
    };

    let store = ResearchStore::open(workspace, false)?;
    store.mutate_with_revision(
        "review.refusal",
        payload,
        Some(expected_revision),
        request_id,
        |tx, rev| {
            let attempt = tx
                .get_record("review_attempt", &attempt_id)
                .ok_or_else(|| {
                    CoreError::Validation(format!("unknown review_attempt '{attempt_id}'"))
                })?;
            if attempt.get("assignment_id").and_then(Value::as_str) != Some(assignment_id.as_str())
            {
                return Err(CoreError::Validation(format!(
                    "attempt '{attempt_id}' does not belong to assignment '{assignment_id}'"
                )));
            }
            let output_digest = attempt
                .get("output")
                .and_then(|o| o.get("sha256"))
                .cloned()
                .unwrap_or(Value::Null);
            let mut rec = json!({
                "id": id,
                "assignment_id": assignment_id,
                "attempt_id": attempt_id,
                "output_digest": output_digest,
                "protocol": REFUSAL_PROTOCOL,
                "code": code,
                "check": check,
                "details": details,
                "origin": "instrumented",
                "recorded_revision": rev,
            });
            if let (Some(m), Some(map)) = (&measurements, rec.as_object_mut()) {
                map.insert("measurements".into(), m.clone());
            }
            put_immutable_record(tx, "review_output_refusal", &attempt_id, rec.clone())?;
            Ok(rec)
        },
    )
}

pub fn record_output_correction(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    record_output_correction_with_origin(
        workspace,
        payload,
        expected_revision,
        request_id,
        "instrumented",
    )
}

pub fn record_imported_output_correction(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_obj(&payload, "review output correction payload")?;
    reject_imported_instrumented_origin(obj, "output correction")?;
    record_output_correction_with_origin(
        workspace,
        payload,
        expected_revision,
        request_id,
        "imported",
    )
}

fn record_output_correction_with_origin(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
    origin: &str,
) -> CoreResult<Value> {
    let obj = require_obj(&payload, "review output correction payload")?;
    let id = require_str(obj, "id")?.to_string();
    let assignment_id = require_str(obj, "assignment_id")?.to_string();
    let route_id = require_str(obj, "route_id")?.to_string();
    validate_optional_array_field(obj, "leaked_excluded_tokens")?;
    if obj
        .get("leaked_excluded_tokens")
        .and_then(Value::as_array)
        .is_some_and(|items| !items.is_empty())
    {
        return Err(CoreError::Validation(
            "contaminated_context_evidence: output correction must not contain leaked_excluded_tokens".into(),
        ));
    }
    let raw_obj = obj.clone();
    let context_evidence = obj
        .get("context_evidence")
        .filter(|val| !val.is_null())
        .cloned();
    let observed_request = obj
        .get("observed_request")
        .filter(|val| !val.is_null())
        .cloned();
    let output_val = obj.get("output").cloned().unwrap_or(Value::Null);
    if !output_val.is_null() {
        let aref: ArtifactRef = serde_json::from_value(output_val.clone())
            .map_err(|e| CoreError::Validation(format!("invalid output ArtifactRef: {e}")))?;
        ResearchStore::open(workspace, false)?
            .build_artifact_store()
            .verify_any(&aref)?;
    }

    let store = ResearchStore::open(workspace, false)?;
    store.mutate_with_revision(
        "review.output_correction",
        payload,
        Some(expected_revision),
        request_id,
        |tx, rev| {
            let asg = tx
                .get_record("review_assignment", &assignment_id)
                .ok_or_else(|| {
                    CoreError::Validation(format!("unknown review_assignment '{assignment_id}'"))
                })?
                .clone();
            let asg_route_id = asg.get("route_id").and_then(Value::as_str).unwrap_or("");
            if route_id != asg_route_id {
                let asg_route_state = evaluate_route_state_from_maps(
                    tx.records_of_kind("review_route"),
                    tx.records_of_kind("review_route_probe"),
                    tx.records_of_kind("review_context_event"),
                    asg_route_id,
                )?;
                if asg_route_state.get("retired").and_then(Value::as_bool) != Some(true) {
                    return Err(CoreError::Validation(format!(
                        "review_route_mismatch: correction route '{route_id}' must match assignment route '{asg_route_id}' unless that route is retired"
                    )));
                }
            }
            let route_state = evaluate_route_state_from_maps(
                tx.records_of_kind("review_route"),
                tx.records_of_kind("review_route_probe"),
                tx.records_of_kind("review_context_event"),
                &route_id,
            )?;
            if route_state.get("retired").and_then(Value::as_bool) == Some(true)
                || route_state.get("context_status").and_then(Value::as_str)
                    != Some("verified_for_route")
            {
                return Err(CoreError::Validation(format!(
                    "review_route_unverified: correction route '{route_id}' must be verified and active"
                )));
            }
            let route = tx.get_record("review_route", &route_id).ok_or_else(|| {
                CoreError::Validation(format!("unknown review_route '{route_id}'"))
            })?;
            let route_spec = resolve_route_adapter_spec(route, &route_id)?;
            validate_written_context_evidence(&raw_obj, "completed", "output correction", route_spec)?;
            let fallback_route_id = (!asg_route_id.trim().is_empty()).then_some(asg_route_id);
            let (accepted, refused) = compute_assignment_attempts(
                tx.records_of_kind("review_route"),
                tx.records_of_kind("review_attempt"),
                tx.records_of_kind("review_output_refusal"),
                &assignment_id,
                fallback_route_id,
            );
            let refusals = tx.records_of_kind("review_output_refusal");
            if !accepted.is_empty() || refused.is_empty() {
                return Err(CoreError::Validation(format!(
                    "output correction requires assignment '{assignment_id}' to have only refused completed attempts"
                )));
            }
            let refused_attempt_digests: Vec<String> = refused
                .iter()
                .filter_map(|att| {
                    att.get("output")
                        .and_then(|o| o.get("sha256"))
                        .and_then(Value::as_str)
                        .or_else(|| {
                            let aid = att.get("id").and_then(Value::as_str)?;
                            lookup_record_value(refusals, aid)
                                .and_then(|r| r.get("output_digest"))
                                .and_then(Value::as_str)
                        })
                        .map(str::to_string)
                })
                .collect();
            check_and_admit_call_budget(tx, "review.output_correction", &id)?;

            let tier_str = route_spec.assurance_tier.as_str();
            let mut inv = json!({
                "id": id,
                "assignment_id": assignment_id,
                "route_id": route_id,
                "isolation_assurance_tier": tier_str,
                "protocol": OUTPUT_CORRECTION_PROTOCOL,
                "origin": origin,
                "recorded_revision": rev,
            });
            let mut cor = json!({
                "id": id,
                "assignment_id": assignment_id,
                "route_id": route_id,
                "isolation_assurance_tier": tier_str,
                "protocol": OUTPUT_CORRECTION_PROTOCOL,
                "status": "completed",
                "output": output_val,
                "refused_attempt_digests": refused_attempt_digests,
                "origin": origin,
                "recorded_revision": rev,
            });
            if let (Some(ev), Some(cor_obj)) = (context_evidence, cor.as_object_mut()) {
                cor_obj.insert("context_evidence".into(), ev);
            }
            if let Some(obs) = observed_request {
                if let Some(inv_obj) = inv.as_object_mut() {
                    inv_obj.insert("observed_request".into(), obs.clone());
                }
                if let Some(cor_obj) = cor.as_object_mut() {
                    cor_obj.insert("observed_request".into(), obs);
                }
            }
            put_immutable_record(tx, "review_output_correction_invocation", &id, inv)?;
            put_immutable_record(tx, "review_output_correction", &id, cor.clone())?;
            Ok(cor)
        },
    )
}

pub fn record_review_context_event(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_obj(&payload, "review context event payload")?;
    let id = require_str(obj, "id")?.to_string();
    let assignment_id = require_str(obj, "assignment_id")?.to_string();
    let kind = require_enum(obj, "kind", CONTEXT_EVENT_KINDS)?.to_string();
    let source = require_str(obj, "source")?.to_string();
    let reason = require_str(obj, "reason")?.to_string();
    let evidence = obj
        .get("evidence")
        .and_then(Value::as_array)
        .cloned()
        .ok_or_else(|| CoreError::Validation("field 'evidence' must be an array".into()))?;
    validate_evidence_entries(&evidence)?;

    let delivery_limit = obj.get("delivery_limit").filter(|v| !v.is_null()).cloned();
    let store = ResearchStore::open(workspace, false)?;
    store.mutate_with_revision(
        "review.context_event",
        payload,
        Some(expected_revision),
        request_id,
        |tx, rev| {
            let asg = tx
                .get_record("review_assignment", &assignment_id)
                .ok_or_else(|| {
                    CoreError::Validation(format!("unknown review_assignment '{assignment_id}'"))
                })?;
            let route_id = asg
                .get("route_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let mut rec = json!({
                "id": id,
                "assignment_id": assignment_id,
                "route_id": route_id,
                "kind": kind,
                "source": source,
                "reason": reason,
                "evidence": evidence,
                "origin": "instrumented",
                "recorded_revision": rev,
            });
            if let (Some(limit), Some(map)) = (&delivery_limit, rec.as_object_mut()) {
                map.insert("delivery_limit".into(), limit.clone());
            }
            put_immutable_record(tx, "review_context_event", &id, rec.clone())?;
            Ok(rec)
        },
    )
}

struct AssignmentStateMaps<'a> {
    assignments: BorrowedRecordTable<'a>,
    routes: BorrowedRecordTable<'a>,
    probes: BorrowedRecordTable<'a>,
    context_events: BorrowedRecordTable<'a>,
    attempts: BorrowedRecordTable<'a>,
    refusals: BorrowedRecordTable<'a>,
    corrections: BorrowedRecordTable<'a>,
}

impl<'a> AssignmentStateMaps<'a> {
    fn from_snapshot(snapshot: &'a StoreSnapshot) -> Self {
        Self {
            assignments: snapshot.records_of_kind("review_assignment"),
            routes: snapshot.records_of_kind("review_route"),
            probes: snapshot.records_of_kind("review_route_probe"),
            context_events: snapshot.records_of_kind("review_context_event"),
            attempts: snapshot.records_of_kind("review_attempt"),
            refusals: snapshot.records_of_kind("review_output_refusal"),
            corrections: snapshot.records_of_kind("review_output_correction"),
        }
    }

    fn from_tx(tx: &'a StoreTx) -> Self {
        Self {
            assignments: tx.records_of_kind("review_assignment"),
            routes: tx.records_of_kind("review_route"),
            probes: tx.records_of_kind("review_route_probe"),
            context_events: tx.records_of_kind("review_context_event"),
            attempts: tx.records_of_kind("review_attempt"),
            refusals: tx.records_of_kind("review_output_refusal"),
            corrections: tx.records_of_kind("review_output_correction"),
        }
    }
}

fn assess_assignment_state_from_maps(
    maps: &AssignmentStateMaps<'_>,
    assignment_id: &str,
) -> CoreResult<Value> {
    let asg = lookup_record_value(maps.assignments, assignment_id).ok_or_else(|| {
        CoreError::Validation(format!("unknown review_assignment '{assignment_id}'"))
    })?;
    let route_id = asg.get("route_id").and_then(Value::as_str).unwrap_or("");
    let route_state =
        evaluate_route_state_from_maps(maps.routes, maps.probes, maps.context_events, route_id)?;
    let mut obligations: Vec<String> = Vec::new();

    let fallback_route_id = (!route_id.trim().is_empty()).then_some(route_id);
    let (accepted, refused) = compute_assignment_attempts(
        maps.routes,
        maps.attempts,
        maps.refusals,
        assignment_id,
        fallback_route_id,
    );
    let refused_ids: Vec<String> = refused
        .iter()
        .filter_map(|a| a.get("id").and_then(Value::as_str).map(str::to_string))
        .collect();

    let (selected_attempt, selected_is_correction) = if let Some(first) = accepted.first() {
        (Some(first.clone()), false)
    } else if !refused.is_empty() {
        let cor = iter_record_values(maps.corrections)
            .filter(|c| {
                if c.get("assignment_id").and_then(Value::as_str) != Some(assignment_id) {
                    return false;
                }
                let cor_adapter = resolve_record_route_adapter(maps.routes, c, fallback_route_id);
                is_context_evidence_verified(c, cor_adapter, true)
            })
            .min_by_key(|c| {
                (
                    c.get("recorded_revision")
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    c.get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                )
            })
            .cloned();
        let is_cor = cor.is_some();
        (cor, is_cor)
    } else {
        (None, false)
    };

    let eval_route_state = if selected_is_correction {
        let sel_route_id = selected_attempt
            .as_ref()
            .and_then(|s| s.get("route_id"))
            .and_then(Value::as_str)
            .filter(|id| !id.trim().is_empty())
            .unwrap_or(route_id);
        if sel_route_id != route_id {
            evaluate_route_state_from_maps(
                maps.routes,
                maps.probes,
                maps.context_events,
                sel_route_id,
            )
            .ok()
        } else {
            Some(route_state.clone())
        }
    } else {
        Some(route_state.clone())
    };

    if eval_route_state
        .as_ref()
        .and_then(|st| st.get("context_status"))
        .and_then(Value::as_str)
        != Some("verified_for_route")
    {
        obligations.push("route_unverified".into());
    }
    if asg.get("route_digest") != route_state.get("route_digest") {
        obligations.push("route_digest_mismatch".into());
    }
    for ev in iter_record_values(maps.context_events) {
        if ev.get("assignment_id").and_then(Value::as_str) == Some(assignment_id)
            && ev.get("kind").and_then(Value::as_str) == Some("contamination")
        {
            obligations.push("assignment_contaminated".into());
            break;
        }
    }

    if let Some(ref sel) = selected_attempt {
        let sel_rev = sel
            .get("recorded_revision")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if let Some(ret_rev) = eval_route_state
            .as_ref()
            .and_then(|st| st.get("retired_at_revision"))
            .and_then(Value::as_u64)
            && sel_rev > ret_rev
        {
            obligations.push("observed_after_route_retired".into());
        }
    } else {
        if route_state.get("retired").and_then(Value::as_bool) == Some(true) {
            obligations.push("route_retired".into());
        }
        obligations.push("missing_authenticated_attempt".into());
    }

    Ok(json!({
        "assignment_id": assignment_id,
        "ready": obligations.is_empty(),
        "obligations": obligations,
        "attempt_id": selected_attempt.as_ref().and_then(|a| a.get("id")).cloned(),
        "attempt_record_kind": if selected_attempt.is_some() {
            Value::String(if selected_is_correction {
                "review_output_correction"
            } else {
                "review_attempt"
            }.into())
        } else {
            Value::Null
        },
        "output": selected_attempt.as_ref().and_then(|a| a.get("output")).cloned(),
        "refused_attempt_ids": refused_ids,
        "route_state": route_state,
        "effective_route_state": eval_route_state,
    }))
}

/// Pre-indexed borrowed view over review tables in a `StoreSnapshot` so repeated assignment and
/// route evaluations run in O(log N) BTreeMap lookups instead of rescanning full tables (Round 25 P1-4).
#[derive(Debug)]
pub(crate) struct ReviewSnapshotIndex<'a> {
    pub(crate) routes: BorrowedRecordTable<'a>,
    pub(crate) assignments: BorrowedRecordTable<'a>,
    pub(crate) refusals: BorrowedRecordTable<'a>,
    pub(crate) contaminated_probe_routes: BTreeSet<&'a str>,
    pub(crate) route_states_by_id: BTreeMap<&'a str, Value>,
    pub(crate) contaminated_assignments: BTreeSet<&'a str>,
    pub(crate) superseded_assignments: BTreeSet<&'a str>,
    pub(crate) result_assignments_by_target: BTreeMap<&'a str, Vec<&'a str>>,
    pub(crate) result_assignments_by_digest: BTreeMap<&'a str, Vec<&'a str>>,
    pub(crate) packet_derived_result_assignments: Vec<&'a str>,
    pub(crate) attempts_by_assignment: BTreeMap<&'a str, Vec<&'a Value>>,
    pub(crate) corrections_by_assignment: BTreeMap<&'a str, Vec<&'a Value>>,
    pub(crate) indexed_record_count: usize,
}

impl<'a> ReviewSnapshotIndex<'a> {
    pub(crate) fn build_from_snapshot(snapshot: &'a StoreSnapshot) -> Self {
        let routes = snapshot.records_of_kind("review_route");
        let assignments = snapshot.records_of_kind("review_assignment");
        let refusals = snapshot.records_of_kind("review_output_refusal");
        let mut indexed_record_count = 0usize;

        let mut probes_by_route: BTreeMap<&'a str, Vec<&'a Value>> = BTreeMap::new();
        let mut contaminated_probe_routes: BTreeSet<&'a str> = BTreeSet::new();
        for probe in iter_record_values(snapshot.records_of_kind("review_route_probe")) {
            indexed_record_count += 1;
            if let Some(rid) = probe.get("route_id").and_then(Value::as_str) {
                if has_contamination_signal(probe) {
                    contaminated_probe_routes.insert(rid);
                }
                probes_by_route.entry(rid).or_default().push(probe);
            }
        }
        let mut context_events_by_route: BTreeMap<&'a str, Vec<&'a Value>> = BTreeMap::new();
        let mut contaminated_assignments: BTreeSet<&'a str> = BTreeSet::new();
        for ev in iter_record_values(snapshot.records_of_kind("review_context_event")) {
            indexed_record_count += 1;
            if let Some(rid) = ev.get("route_id").and_then(Value::as_str) {
                context_events_by_route.entry(rid).or_default().push(ev);
            }
            if ev.get("kind").and_then(Value::as_str) == Some("contamination")
                && let Some(aid) = ev.get("assignment_id").and_then(Value::as_str)
            {
                contaminated_assignments.insert(aid);
            }
        }
        let mut superseded_assignments: BTreeSet<&'a str> = BTreeSet::new();
        let mut result_assignments_by_target: BTreeMap<&'a str, Vec<&'a str>> = BTreeMap::new();
        let mut result_assignments_by_digest: BTreeMap<&'a str, Vec<&'a str>> = BTreeMap::new();
        let mut packet_derived_result_assignments: Vec<&'a str> = Vec::new();
        if let Some(asg_map) = assignments {
            let mut best_by_slot: BTreeMap<&'a str, (u64, Vec<&'a str>)> = BTreeMap::new();
            for (aid, stored) in asg_map {
                indexed_record_count += 1;
                let val = &stored.value;
                let role = val
                    .get("role")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                // Match the exact role policy accepted by `resolve_review_attestation_in_snapshot_typed`
                // for `lookup.role == "result"` (`"native_math"` OR `"result"`, Round 28 P0-1).
                // Never gate chronology discovery on unverified assignment `objective_id` or
                // `contract_digest` metadata (Round 32 P0-1): key target/digest lookups directly
                // by target/digest and collect every non-ordinary candidate for once-per-snapshot
                // verified blind-packet indexing so tampered scope metadata can never hide a
                // completed native adverse review.
                if matches!(role, "native_math" | "result") {
                    let prov = classify_assignment_native_math_provenance(val);
                    if prov != AssignmentNativeMathProvenance::AuthoritativeOrdinary {
                        let inline_pkt = val
                            .pointer("/context/native_packet")
                            .filter(|v| v.is_object());
                        let inline_pkt_target = inline_pkt.and_then(|pkt| {
                            let is_ckpt = pkt
                                .get("id")
                                .and_then(Value::as_str)
                                .is_some_and(|s| s.trim().starts_with("checkpoint-"))
                                && pkt.get("kind").is_some_and(Value::is_string)
                                && pkt.get("claim").is_some_and(Value::is_object);
                            let is_cls = pkt.get("kind").and_then(Value::as_str)
                                == Some("objective_closure_candidate");
                            if is_ckpt {
                                pkt.get("id")
                            } else if is_cls {
                                pkt.get("objective_id")
                            } else {
                                pkt.get("target_id")
                            }
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        });
                        let explicit_target_id = val
                            .pointer("/review_subject/target_id")
                            .or_else(|| val.pointer("/context/target_id"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .or(inline_pkt_target);
                        if let Some(target_id) = explicit_target_id {
                            result_assignments_by_target
                                .entry(target_id)
                                .or_default()
                                .push(aid.as_str());
                        } else {
                            let dossier_id_opt = val
                                .get("dossier_id")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty());
                            if let Some(dossier_id) = dossier_id_opt {
                                result_assignments_by_target
                                    .entry(dossier_id)
                                    .or_default()
                                    .push(aid.as_str());
                            }
                            // Round 34 P0-1: Mirror `verify_non_checkpoint_target_binding`
                            // objective-target semantics so historical objective-bound closure
                            // reviews without redundant `target_id` or `packet_sha256` (carrying
                            // an unrelated statement `dossier_id`) are discovered by `objective_id`.
                            let explicit_obj_id = val
                                .pointer("/review_subject/objective_id")
                                .or_else(|| val.pointer("/context/objective_id"))
                                .or_else(|| val.get("objective_id"))
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty());
                            if let Some(obj_id) = explicit_obj_id
                                && Some(obj_id) != dossier_id_opt
                            {
                                result_assignments_by_target
                                    .entry(obj_id)
                                    .or_default()
                                    .push(aid.as_str());
                            }
                        }
                        let mut seen_digests: [&str; 4] = [""; 4];
                        let mut seen_digest_len = 0usize;
                        for dig_opt in [
                            val.pointer("/review_subject/checkpoint_sha256"),
                            val.pointer("/context/checkpoint_sha256"),
                            val.get("checkpoint_sha256"),
                            val.pointer("/review_subject/packet_sha256"),
                            val.pointer("/context/packet_sha256"),
                            val.get("packet_sha256"),
                            val.pointer("/context/blind_packet_sha256"),
                        ] {
                            if let Some(dig) = dig_opt
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                && !seen_digests[..seen_digest_len].contains(&dig)
                            {
                                if seen_digest_len < seen_digests.len() {
                                    seen_digests[seen_digest_len] = dig;
                                    seen_digest_len += 1;
                                }
                                result_assignments_by_digest
                                    .entry(dig)
                                    .or_default()
                                    .push(aid.as_str());
                            }
                        }
                        let should_index_from_packet = match prov {
                            AssignmentNativeMathProvenance::ModernNative
                            | AssignmentNativeMathProvenance::HistoricalNative
                            | AssignmentNativeMathProvenance::Contradictory => true,
                            AssignmentNativeMathProvenance::LegacyOrdinary => {
                                val.get("packet").is_some_and(Value::is_object)
                            }
                            AssignmentNativeMathProvenance::AuthoritativeOrdinary => false,
                        };
                        if should_index_from_packet {
                            packet_derived_result_assignments.push(aid.as_str());
                        }
                    }
                }
                if let Some(parent_id) = val
                    .pointer("/context/parent_assignment_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && *s != aid.as_str())
                {
                    superseded_assignments.insert(parent_id);
                }
                let slot_id = val
                    .get("slot_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(aid.as_str());
                let rev = val
                    .get("recorded_revision")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                match best_by_slot.entry(slot_id) {
                    std::collections::btree_map::Entry::Vacant(e) => {
                        e.insert((rev, vec![aid.as_str()]));
                    }
                    std::collections::btree_map::Entry::Occupied(mut e) => {
                        let (best_rev, best_ids) = e.get_mut();
                        if rev > *best_rev {
                            for prev_id in best_ids.drain(..) {
                                superseded_assignments.insert(prev_id);
                            }
                            *best_rev = rev;
                            best_ids.push(aid.as_str());
                        } else if rev == *best_rev {
                            best_ids.push(aid.as_str());
                        } else {
                            superseded_assignments.insert(aid.as_str());
                        }
                    }
                }
            }
        }
        let mut route_states_by_id: BTreeMap<&'a str, Value> = BTreeMap::new();
        if let Some(route_map) = routes {
            for rid in route_map.keys() {
                indexed_record_count += 1;
                let r_probes = probes_by_route
                    .get(rid.as_str())
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let r_evs = context_events_by_route
                    .get(rid.as_str())
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                if let Ok(st) =
                    evaluate_route_state_from_slices(routes, r_probes, r_evs, rid.as_str())
                {
                    route_states_by_id.insert(rid.as_str(), st);
                }
            }
        }
        let mut attempts_by_assignment: BTreeMap<&'a str, Vec<&'a Value>> = BTreeMap::new();
        for att in iter_record_values(snapshot.records_of_kind("review_attempt")) {
            indexed_record_count += 1;
            if let Some(aid) = att.get("assignment_id").and_then(Value::as_str) {
                attempts_by_assignment.entry(aid).or_default().push(att);
            }
        }
        let mut corrections_by_assignment: BTreeMap<&'a str, Vec<&'a Value>> = BTreeMap::new();
        for cor in iter_record_values(snapshot.records_of_kind("review_output_correction")) {
            indexed_record_count += 1;
            if let Some(aid) = cor.get("assignment_id").and_then(Value::as_str) {
                corrections_by_assignment.entry(aid).or_default().push(cor);
            }
        }
        Self {
            routes,
            assignments,
            refusals,
            contaminated_probe_routes,
            route_states_by_id,
            contaminated_assignments,
            superseded_assignments,
            result_assignments_by_target,
            result_assignments_by_digest,
            packet_derived_result_assignments,
            attempts_by_assignment,
            corrections_by_assignment,
            indexed_record_count,
        }
    }

    pub(crate) fn is_assignment_superseded(&self, asg_id: &str) -> bool {
        self.superseded_assignments.contains(asg_id)
    }
}

/// Shared active-assignment supersession predicate used by both delivery attestation resolution
/// and parent review standing validation (Round 26 P1-3). Returns `(is_superseded, scan_count)`.
pub(crate) fn is_review_assignment_superseded_in_snapshot(
    snap: &StoreSnapshot,
    review_index_opt: Option<&ReviewSnapshotIndex<'_>>,
    asg_id: &str,
) -> (bool, usize) {
    if let Some(idx) = review_index_opt {
        return (idx.is_assignment_superseded(asg_id), 1);
    }
    let Some(assignments) = snap.records.get("review_assignment") else {
        return (false, 0);
    };
    let Some(assignment) = assignments.get(asg_id).map(|s| &s.value) else {
        return (false, 0);
    };
    let slot_id = assignment
        .get("slot_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(asg_id);
    let asg_rev = assignment
        .get("recorded_revision")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let superseded = assignments.iter().any(|(other_id, stored)| {
        if other_id == asg_id {
            return false;
        }
        let other = &stored.value;
        if other
            .pointer("/context/parent_assignment_id")
            .and_then(Value::as_str)
            .map(str::trim)
            == Some(asg_id)
        {
            return true;
        }
        let other_slot = other
            .get("slot_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(other_id.as_str());
        let other_rev = other
            .get("recorded_revision")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        other_slot == slot_id && other_rev > asg_rev
    });
    (superseded, assignments.len())
}

pub(crate) fn assess_assignment_state_indexed(
    index: &ReviewSnapshotIndex<'_>,
    assignment_id: &str,
) -> CoreResult<(Value, usize)> {
    let mut records_inspected = 1usize;
    let asg = lookup_record_value(index.assignments, assignment_id).ok_or_else(|| {
        CoreError::Validation(format!("unknown review_assignment '{assignment_id}'"))
    })?;
    let route_id = asg.get("route_id").and_then(Value::as_str).unwrap_or("");
    let route_state = index
        .route_states_by_id
        .get(route_id)
        .cloned()
        .ok_or_else(|| CoreError::Validation(format!("unknown review_route '{route_id}'")))?;
    let mut obligations: Vec<String> = Vec::new();

    let fallback_route_id = (!route_id.trim().is_empty()).then_some(route_id);
    let asg_attempts = index
        .attempts_by_assignment
        .get(assignment_id)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    records_inspected += asg_attempts.len();
    let (accepted, refused) = compute_assignment_attempts_from_slice(
        index.routes,
        asg_attempts,
        index.refusals,
        assignment_id,
        fallback_route_id,
    );
    let refused_ids: Vec<String> = refused
        .iter()
        .filter_map(|a| a.get("id").and_then(Value::as_str).map(str::to_string))
        .collect();

    let (selected_attempt, selected_is_correction) = if let Some(first) = accepted.first() {
        (Some(first.clone()), false)
    } else if !refused.is_empty() {
        let asg_cors = index
            .corrections_by_assignment
            .get(assignment_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        records_inspected += asg_cors.len();
        let cor = asg_cors
            .iter()
            .copied()
            .filter(|c| {
                let cor_adapter = resolve_record_route_adapter(index.routes, c, fallback_route_id);
                is_context_evidence_verified(c, cor_adapter, true)
            })
            .min_by_key(|c| {
                (
                    c.get("recorded_revision")
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    c.get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                )
            })
            .cloned();
        let is_cor = cor.is_some();
        (cor, is_cor)
    } else {
        (None, false)
    };

    let eval_route_state = if selected_is_correction {
        let sel_route_id = selected_attempt
            .as_ref()
            .and_then(|s| s.get("route_id"))
            .and_then(Value::as_str)
            .filter(|id| !id.trim().is_empty())
            .unwrap_or(route_id);
        if sel_route_id != route_id {
            index.route_states_by_id.get(sel_route_id).cloned()
        } else {
            Some(route_state.clone())
        }
    } else {
        Some(route_state.clone())
    };

    if eval_route_state
        .as_ref()
        .and_then(|st| st.get("context_status"))
        .and_then(Value::as_str)
        != Some("verified_for_route")
    {
        obligations.push("route_unverified".into());
    }
    if asg.get("route_digest") != route_state.get("route_digest") {
        obligations.push("route_digest_mismatch".into());
    }
    if index.contaminated_assignments.contains(assignment_id) {
        obligations.push("assignment_contaminated".into());
    }

    if let Some(ref sel) = selected_attempt {
        let sel_rev = sel
            .get("recorded_revision")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if let Some(ret_rev) = eval_route_state
            .as_ref()
            .and_then(|st| st.get("retired_at_revision"))
            .and_then(Value::as_u64)
            && sel_rev > ret_rev
        {
            obligations.push("observed_after_route_retired".into());
        }
    } else {
        if route_state.get("retired").and_then(Value::as_bool) == Some(true) {
            obligations.push("route_retired".into());
        }
        obligations.push("missing_authenticated_attempt".into());
    }

    Ok((
        json!({
            "assignment_id": assignment_id,
            "ready": obligations.is_empty(),
            "obligations": obligations,
            "attempt_id": selected_attempt.as_ref().and_then(|a| a.get("id")).cloned(),
            "attempt_record_kind": if selected_attempt.is_some() {
                Value::String(if selected_is_correction {
                    "review_output_correction"
                } else {
                    "review_attempt"
                }.into())
            } else {
                Value::Null
            },
            "output": selected_attempt.as_ref().and_then(|a| a.get("output")).cloned(),
            "refused_attempt_ids": refused_ids,
            "route_state": route_state,
            "effective_route_state": eval_route_state,
        }),
        records_inspected,
    ))
}

pub fn assess_assignment_state(snapshot: &StoreSnapshot, assignment_id: &str) -> CoreResult<Value> {
    assess_assignment_state_from_maps(&AssignmentStateMaps::from_snapshot(snapshot), assignment_id)
}

pub(crate) fn assess_assignment_state_tx(tx: &StoreTx, assignment_id: &str) -> CoreResult<Value> {
    assess_assignment_state_from_maps(&AssignmentStateMaps::from_tx(tx), assignment_id)
}

pub(crate) fn persist_auto_refusal(
    store: &ResearchStore,
    assignment_id: &str,
    attempt_id: &str,
    check: &str,
    detail: &str,
    request_id: &str,
) {
    let refusal_req = format!("{request_id}:refusal");
    let refusal_id = format!("refusal:{attempt_id}");
    let _ = store.mutate_with_revision(
        "review.refusal",
        json!({"assignment_id": assignment_id, "attempt_id": attempt_id, "check": check}),
        None,
        &refusal_req,
        |tx, rev| {
            if tx.get_record("review_attempt", attempt_id).is_none()
                || tx.get_record("review_output_refusal", attempt_id).is_some()
            {
                return Ok(json!({"skipped": true}));
            }
            let output_digest = tx
                .get_record("review_attempt", attempt_id)
                .and_then(|a| a.get("output"))
                .and_then(|o| o.get("sha256"))
                .cloned()
                .unwrap_or(Value::Null);
            let rec = json!({
                "id": refusal_id,
                "assignment_id": assignment_id,
                "attempt_id": attempt_id,
                "output_digest": output_digest,
                "protocol": REFUSAL_PROTOCOL,
                "code": "contract_violation",
                "check": check,
                "details": detail,
                "origin": "instrumented",
                "recorded_revision": rev,
            });
            tx.put_record("review_output_refusal", attempt_id, rec.clone())?;
            Ok(rec)
        },
    );
}

fn validate_value_review_contract(
    obj: &Map<String, Value>,
    review_id: &str,
    is_problem: bool,
    review_protocol: Option<&str>,
) -> Result<(), (&'static str, String)> {
    let has_v7_contracts = is_problem && has_problem_review_v7_contracts(review_protocol);
    let is_v8 = is_problem && is_problem_review_v8(review_protocol);
    let stage = require_str(obj, "stage").map_err(|e| ("review.shape", e.to_string()))?;
    let _ = require_str(obj, "support").map_err(|e| ("review.support", e.to_string()))?;
    let val = obj.get("value").and_then(Value::as_object).ok_or((
        "review.value",
        "field 'value' must be an object".to_string(),
    ))?;
    require_enum(val, "status", VALUE_STATUSES).map_err(|e| ("review.value", e.to_string()))?;
    let obj_ad = require_enum(val, "objective_adequacy", ADEQUACY_VALUES)
        .map_err(|e| ("review.value", e.to_string()))?;
    let met_ad = require_enum(val, "method_adequacy", ADEQUACY_VALUES)
        .map_err(|e| ("review.value", e.to_string()))?;
    let assurances = val.get("assurances").and_then(Value::as_array).ok_or((
        "review.value",
        "value.assurances must be an array".to_string(),
    ))?;

    if stage == "bar" {
        let bar_empty = obj
            .get("bar_ids")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty);
        if !bar_empty
            || obj_ad != "not_assessed"
            || met_ad != "not_assessed"
            || !assurances.is_empty()
        {
            return Err((
                "review.value",
                "bar reviews require empty bar_ids, not_assessed adequacies, and empty assurances"
                    .into(),
            ));
        }
        if has_v7_contracts {
            let has_baseline = val
                .get("area_sparsity_baseline")
                .and_then(Value::as_str)
                .is_some_and(|text| !text.trim().is_empty());
            if !has_baseline {
                let label = if is_v8 { "v8" } else { "v7" };
                return Err((
                    "review.value",
                    format!(
                        "{label} bar value_review requires non-empty string value.area_sparsity_baseline"
                    ),
                ));
            }
        }
    } else {
        let allowed_checks = if is_v8 {
            PROBLEM_CHECKS_V8
        } else if has_v7_contracts {
            PROBLEM_CHECKS_V7
        } else if is_problem {
            PROBLEM_CHECKS
        } else {
            STUDY_ASSURANCE_CHECKS
        };
        let allowed_statuses: &[&str] = if is_problem {
            if stage == "slate" {
                &["not_assessed"]
            } else {
                &["passed", "failed", "not_assessed"]
            }
        } else {
            &["passed", "failed", "unresolved"]
        };
        let mut seen_checks = BTreeSet::new();
        for item in assurances {
            let aobj = item.as_object().ok_or((
                "review.value",
                "assurance item must be an object".to_string(),
            ))?;
            let check = require_enum(aobj, "check", allowed_checks)
                .map_err(|e| ("review.value", e.to_string()))?;
            let _ = require_enum(aobj, "status", allowed_statuses)
                .map_err(|e| ("review.value", e.to_string()))?;
            if is_v8 && !seen_checks.insert(check) {
                return Err((
                    "review.value",
                    format!("v8 value.assurances contains duplicate check '{check}'"),
                ));
            }
        }
        if is_v8 && seen_checks.len() != allowed_checks.len() {
            let missing: Vec<&str> = allowed_checks
                .iter()
                .copied()
                .filter(|c| !seen_checks.contains(c))
                .collect();
            return Err((
                "review.value",
                format!(
                    "v8 value.assurances must contain exact-one entry for every check (missing: {missing:?})"
                ),
            ));
        }
        if has_v7_contracts && stage == "slate" {
            let label = if is_v8 { "v8" } else { "v7" };
            let first_question = val
                .get("first_question")
                .and_then(Value::as_object)
                .filter(|map| !map.is_empty())
                .ok_or_else(|| {
                    (
                        "review.value",
                        format!(
                            "{label} slate value_review requires non-empty object value.first_question keyed by candidate ID"
                        ),
                    )
                })?;
            for (candidate_id, entry) in first_question {
                if candidate_id.is_empty() || candidate_id.trim() != candidate_id {
                    return Err((
                        "review.value",
                        format!(
                            "{label} slate value.first_question keys must be non-empty trimmed candidate IDs"
                        ),
                    ));
                }
                if entry.as_object().is_none_or(Map::is_empty) {
                    return Err((
                        "review.value",
                        format!(
                            "{label} slate value.first_question['{candidate_id}'] must be a non-empty object"
                        ),
                    ));
                }
            }
            if is_v8 {
                let ind_map = val
                    .get("independent_alternatives")
                    .and_then(Value::as_object)
                    .filter(|map| !map.is_empty())
                    .ok_or_else(|| {
                        (
                            "review.value",
                            "v8 slate value_review requires non-empty object value.independent_alternatives keyed by candidate ID"
                                .to_string(),
                        )
                    })?;
                let fq_keys: BTreeSet<&str> = first_question.keys().map(String::as_str).collect();
                let ind_keys: BTreeSet<&str> = ind_map.keys().map(String::as_str).collect();
                if fq_keys != ind_keys {
                    return Err((
                        "review.value",
                        "v8 slate value.independent_alternatives keys must match value.first_question candidate IDs"
                            .to_string(),
                    ));
                }
                for (cid, raw_alts) in ind_map {
                    validate_v8_independent_alternatives_array(
                        raw_alts,
                        &format!("value.independent_alternatives['{cid}']"),
                    )
                    .map_err(|e| ("review.value", e.to_string()))?;
                }
                validate_v8_opportunity_abundance_assessment(
                    val.get("opportunity_abundance_assessment"),
                    "value.opportunity_abundance_assessment",
                )
                .map_err(|e| ("review.value", e.to_string()))?;
            }
        }
    }

    if let Some(findings) = val.get("objection_findings").and_then(Value::as_array) {
        for f in findings {
            let fobj = f.as_object().ok_or((
                "review.objections",
                "objection_finding entry must be an object".to_string(),
            ))?;
            let _ = require_str(fobj, "id").map_err(|e| ("review.objections", e.to_string()))?;
            let _ = require_enum(fobj, "status", OBJECTION_FINDING_STATUSES)
                .map_err(|e| ("review.objections", e.to_string()))?;
        }
    }

    let objections = obj.get("objections").and_then(Value::as_array).ok_or((
        "review.objections",
        "field 'objections' must be an array".to_string(),
    ))?;
    for o in objections {
        let oobj = o.as_object().ok_or((
            "review.objections",
            "objection must be an object".to_string(),
        ))?;
        let _ = require_str(oobj, "id").map_err(|e| ("review.objections", e.to_string()))?;
        if oobj.get("member_key").is_some_and(|v| !v.is_null()) {
            return Err((
                "review.objections",
                "caller-supplied objection.member_key is forbidden".into(),
            ));
        }
        if let Some(orig_val) = oobj.get("origin_review_id").filter(|v| !v.is_null()) {
            let Some(orig_str) = orig_val.as_str() else {
                return Err((
                    "review.objections",
                    "objection.origin_review_id must be a string matching the review id".into(),
                ));
            };
            if orig_str != review_id {
                return Err((
                    "review.objections",
                    "caller-supplied objection.origin_review_id must match the review id".into(),
                ));
            }
        }
        if let Some(scope_val) = oobj.get("scope").filter(|v| !v.is_null()) {
            let scope = scope_val.as_object().ok_or((
                "review.objections",
                "objection.scope must be an object".to_string(),
            ))?;
            let kind = require_enum(scope, "kind", &["whole_slate", "candidate"])
                .map_err(|e| ("review.objections", e.to_string()))?;
            if kind == "candidate" {
                let _ = require_str(scope, "candidate_id")
                    .map_err(|e| ("review.objections", e.to_string()))?;
            }
        }
        if let Some(ev) = oobj.get("evidence").and_then(Value::as_array) {
            validate_evidence_entries(ev).map_err(|e| ("evidence.shape", e.to_string()))?;
        }
    }

    if !obj.get("limitations").is_some_and(Value::is_array) {
        return Err((
            "review.shape",
            "field 'limitations' must be an array".into(),
        ));
    }
    if let Some(pot) = obj.get("rubric_potential") {
        let _ = assess_rubric_potential(pot, false).map_err(|e| ("review.value", e.to_string()))?;
    }
    if is_problem && is_problem_review_v6_or_later(review_protocol) && stage == "result" {
        let protocol_label = if is_v8 {
            "v8"
        } else if has_v7_contracts {
            "v7"
        } else {
            "v6"
        };
        let grades = obj.get("grades").filter(|v| !v.is_null()).ok_or_else(|| {
            (
                "review.value",
                format!("{protocol_label} result value_review requires top-level grades"),
            )
        })?;
        let _ = assess_rubric_grades(grades).map_err(|e| ("review.value", e.to_string()))?;
        if has_v7_contracts {
            let grades_obj =
                require_obj(grades, "grades").map_err(|e| ("review.value", e.to_string()))?;
            let _ = validate_v7_naturalness_grade(grades_obj, "grades")
                .map_err(|e| ("review.value", e.to_string()))?;
            let raw_community_size = val
                .get("community_size")
                .filter(|v| !v.is_null())
                .ok_or_else(|| {
                    (
                        "review.value",
                        format!(
                            "{protocol_label} result value_review requires value.community_size"
                        ),
                    )
                })?;
            let _ = validate_community_size(raw_community_size, "value.community_size")
                .map_err(|e| ("review.value", e.to_string()))?;
            if is_v8 {
                let _ = validate_v8_formulation_value_grade(grades_obj, "grades")
                    .map_err(|e| ("review.value", e.to_string()))?;
                let raw_ind_alts = val.get("independent_alternatives").ok_or_else(|| {
                    (
                        "review.value",
                        "v8 result value_review requires value.independent_alternatives"
                            .to_string(),
                    )
                })?;
                validate_v8_independent_alternatives_array(
                    raw_ind_alts,
                    "value.independent_alternatives",
                )
                .map_err(|e| ("review.value", e.to_string()))?;
                validate_v8_opportunity_abundance_assessment(
                    val.get("opportunity_abundance_assessment"),
                    "value.opportunity_abundance_assessment",
                )
                .map_err(|e| ("review.value", e.to_string()))?;
                validate_v8_omitted_formulation_choices(
                    val.get("omitted_formulation_choices"),
                    "value.omitted_formulation_choices",
                )
                .map_err(|e| ("review.value", e.to_string()))?;
            }
        }
    } else if let Some(grades) = obj.get("grades") {
        let _ = assess_rubric_grades(grades).map_err(|e| ("review.value", e.to_string()))?;
    }
    Ok(())
}

fn read_and_parse_authenticated_output_json(
    artifacts: &ArtifactStore,
    asg_state: &Value,
) -> Result<Value, String> {
    let output_val = asg_state
        .get("output")
        .filter(|v| !v.is_null())
        .ok_or_else(|| "assignment output artifact ref is missing".to_string())?;
    let output_ref: ArtifactRef = serde_json::from_value(output_val.clone())
        .map_err(|e| format!("invalid assignment output artifact ref: {e}"))?;
    let bytes = artifacts
        .read_verified(&output_ref)
        .map_err(|e| format!("failed to read authenticated output artifact: {e}"))?;
    let raw_text = std::str::from_utf8(&bytes)
        .map_err(|_| "authenticated output artifact is not valid UTF-8".to_string())?;
    parse_strict_json(raw_text, DEFAULT_JSON_MAX_DEPTH)
        .map_err(|e| format!("authenticated output artifact is not valid JSON: {e}"))
}

pub fn record_value_review(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_obj(&payload, "value review payload")?;
    let id = require_str(obj, "id")?.to_string();
    let dossier_id = require_str(obj, "dossier_id")?.to_string();
    let assignment_id = require_str(obj, "assignment_id")?.to_string();
    let base_obj = obj.clone();

    let store = ResearchStore::open(workspace, false)?;
    let mut pending_refusal: Option<(String, &'static str, String)> = None;
    let outcome = store.mutate_with_revision(
        "value.review",
        payload,
        Some(expected_revision),
        request_id,
        |tx, _rev| {
            let maps = AssignmentStateMaps::from_tx(tx);
            let asg_state = assess_assignment_state_from_maps(&maps, &assignment_id)?;
            if asg_state.get("ready").and_then(Value::as_bool) != Some(true) {
                return Err(CoreError::Validation(format!(
                    "review_context_unverified: assignment '{assignment_id}' is not ready: {}",
                    asg_state["obligations"]
                )));
            }
            let attempt_id = asg_state
                .get("attempt_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let problem_meta = tx.get_record("problem_meta", "workspace");
            let is_problem = problem_meta.is_some();
            let review_protocol = problem_meta
                .and_then(|m| m.get("review_protocol"))
                .and_then(Value::as_str);
            let store_artifacts = store.build_artifact_store();
            if is_problem && is_problem_review_v8(review_protocol) {
                let parsed_auth =
                    read_and_parse_authenticated_output_json(&store_artifacts, &asg_state)
                        .map_err(|detail| {
                            pending_refusal = Some((
                                attempt_id.clone(),
                                "review_output_mismatch",
                                detail.clone(),
                            ));
                            CoreError::Validation(format!("review_output_mismatch: {detail}"))
                        })?;
                if let Err(err) = verify_v8_review_output_binding(&parsed_auth, &base_obj) {
                    pending_refusal = Some((
                        attempt_id.clone(),
                        "review_output_mismatch",
                        err.to_string(),
                    ));
                    return Err(err);
                }
            }
            if let Err((check, detail)) =
                validate_value_review_contract(&base_obj, &id, is_problem, review_protocol)
            {
                pending_refusal = Some((attempt_id, check, detail.clone()));
                return Err(CoreError::Validation(format!("{check}: {detail}")));
            }
            let mut rec = base_obj;
            rec.insert("attempt_id".into(), Value::String(attempt_id));
            rec.insert("dossier_id".into(), Value::String(dossier_id));
            let stored = Value::Object(rec);
            put_immutable_record(tx, "value_review", &id, stored.clone())?;
            Ok(stored)
        },
    );
    if outcome.is_err()
        && let Some((attempt_id, check, detail)) = pending_refusal
        && !attempt_id.trim().is_empty()
    {
        persist_auto_refusal(
            &store,
            &assignment_id,
            &attempt_id,
            check,
            &detail,
            request_id,
        );
    }
    outcome
}

fn validate_adjudication_contract(
    obj: &Map<String, Value>,
    asg: &Value,
    objection_id: &str,
) -> Result<(), (&'static str, String)> {
    let disp = require_enum(obj, "disposition", ADJUDICATION_DISPOSITIONS)
        .map_err(|e| ("adjudication.shape", e.to_string()))?;
    if disp == "not_binding"
        && (objection_id.starts_with("rubric:") || objection_id.starts_with("naturalness_zero:"))
    {
        return Err((
            "adjudication.shape",
            "rubric shortfall and naturalness_zero objections cannot receive disposition 'not_binding'"
                .into(),
        ));
    }
    let _ = require_str(obj, "reason").map_err(|e| ("adjudication.shape", e.to_string()))?;
    let ev = obj.get("evidence").and_then(Value::as_array).ok_or((
        "adjudication.shape",
        "field 'evidence' must be an array".to_string(),
    ))?;
    validate_evidence_entries(ev).map_err(|e| ("evidence.shape", e.to_string()))?;
    let corr_val = obj.get("correction_admissible").unwrap_or(&Value::Null);
    if !corr_val.is_null() && !corr_val.is_boolean() {
        return Err((
            "adjudication.shape",
            "correction_admissible must be null or boolean".into(),
        ));
    }
    let has_corr = asg
        .get("context")
        .and_then(|c| c.get("correction"))
        .is_some_and(|v| !v.is_null());
    if !has_corr && !corr_val.is_null() {
        return Err((
            "adjudication.shape",
            "correction_admissible must be null when assignment has no correction".into(),
        ));
    }
    Ok(())
}

pub fn record_review_adjudication(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_obj(&payload, "review adjudication payload")?;
    let id = require_str(obj, "id")?.to_string();
    let assignment_id = require_str(obj, "assignment_id")?.to_string();
    let objection_id = require_str(obj, "objection_id")?.to_string();
    let base_obj = obj.clone();

    let store = ResearchStore::open(workspace, false)?;
    let mut pending_refusal: Option<(String, &'static str, String)> = None;
    let outcome = store.mutate_with_revision(
        "review.adjudication",
        payload,
        Some(expected_revision),
        request_id,
        |tx, _rev| {
            let asg = tx
                .get_record("review_assignment", &assignment_id)
                .ok_or_else(|| {
                    CoreError::Validation(format!("unknown review_assignment '{assignment_id}'"))
                })?
                .clone();
            if asg.get("role").and_then(Value::as_str) != Some("adjudicator") {
                return Err(CoreError::Validation(format!(
                    "assignment '{assignment_id}' does not have role 'adjudicator'"
                )));
            }
            let maps = AssignmentStateMaps::from_tx(tx);
            let asg_state = assess_assignment_state_from_maps(&maps, &assignment_id)?;
            if asg_state.get("ready").and_then(Value::as_bool) != Some(true) {
                return Err(CoreError::Validation(format!(
                    "review_context_unverified: assignment '{assignment_id}' is not ready"
                )));
            }
            let attempt_id = asg_state
                .get("attempt_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let problem_meta = tx.get_record("problem_meta", "workspace");
            let review_protocol = problem_meta
                .and_then(|m| m.get("review_protocol"))
                .and_then(Value::as_str);
            if problem_meta.is_some() && is_problem_review_v8(review_protocol) {
                let store_artifacts = store.build_artifact_store();
                let parsed_auth =
                    read_and_parse_authenticated_output_json(&store_artifacts, &asg_state)
                        .map_err(|detail| {
                            pending_refusal = Some((
                                attempt_id.clone(),
                                "review_output_mismatch",
                                detail.clone(),
                            ));
                            CoreError::Validation(format!("review_output_mismatch: {detail}"))
                        })?;
                if let Err(err) = verify_v8_adjudication_output_binding(&parsed_auth, &base_obj) {
                    pending_refusal = Some((
                        attempt_id.clone(),
                        "review_output_mismatch",
                        err.to_string(),
                    ));
                    return Err(err);
                }
            }
            if let Err((check, detail)) =
                validate_adjudication_contract(&base_obj, &asg, &objection_id)
            {
                pending_refusal = Some((attempt_id, check, detail.clone()));
                return Err(CoreError::Validation(format!("{check}: {detail}")));
            }
            let mut rec = base_obj;
            rec.insert("attempt_id".into(), Value::String(attempt_id));
            let stored = Value::Object(rec);
            put_immutable_record(tx, "review_adjudication", &id, stored.clone())?;
            Ok(stored)
        },
    );
    if outcome.is_err()
        && let Some((attempt_id, check, detail)) = pending_refusal
        && !attempt_id.trim().is_empty()
    {
        persist_auto_refusal(
            &store,
            &assignment_id,
            &attempt_id,
            check,
            &detail,
            request_id,
        );
    }
    outcome
}

pub fn request_or_release_review_stop(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_obj(&payload, "review stop payload")?;
    let id = require_str(obj, "id")?.to_string();
    let action = require_enum(obj, "action", &["stop", "release"])?.to_string();
    let reason = require_str(obj, "reason")?.to_string();
    let store = ResearchStore::open(workspace, false)?;

    if action == "stop" {
        let mode = require_enum(obj, "mode", &["now", "after_turn"])?.to_string();
        let asg_opt = obj
            .get("assignment_id")
            .and_then(Value::as_str)
            .map(str::to_string);
        let scope_str = obj.get("scope").and_then(Value::as_str);
        let scope_is_store = scope_str == Some("store");
        if asg_opt.is_some() == scope_is_store {
            return Err(CoreError::Validation(
                "provide exactly one of assignment_id or scope: \"store\"".into(),
            ));
        }
        return store.mutate_with_revision(
            "review.stop_request",
            payload,
            Some(expected_revision),
            request_id,
            |tx, rev| {
                let scope = if let Some(ref asg_id) = asg_opt {
                    let asg = tx.get_record("review_assignment", asg_id).ok_or_else(|| {
                        CoreError::Validation(format!("unknown review_assignment '{asg_id}'"))
                    })?;
                    json!({
                        "kind": "chain",
                        "root_assignment_id": asg_id,
                        "slot_id": asg.get("slot_id").cloned().unwrap_or_else(|| json!(asg_id)),
                        "role": asg.get("role").cloned().unwrap_or(Value::Null),
                        "dossier_id": asg.get("dossier_id").cloned().unwrap_or(Value::Null),
                    })
                } else {
                    json!({"kind": "store"})
                };

                // Upgrade an existing standing stop with matching scope from after_turn to now.
                for (existing_id, existing_val) in tx.list_kind("review_stop") {
                    if existing_val.get("status").and_then(Value::as_str) == Some("active")
                        && encode_canonical_json(&existing_val["scope"])?
                            == encode_canonical_json(&scope)?
                    {
                        let mut updated = existing_val.as_object().cloned().unwrap_or_default();
                        if mode == "now" {
                            updated.insert("mode".into(), Value::String("now".into()));
                        }
                        updated.insert("updated_by".into(), Value::String(id.clone()));
                        updated.insert("updated_reason".into(), Value::String(reason.clone()));
                        let out = Value::Object(updated);
                        tx.put_record("review_stop", &existing_id, out.clone())?;
                        return Ok(out);
                    }
                }

                let rec = json!({
                    "id": id,
                    "status": "active",
                    "mode": mode,
                    "scope": scope,
                    "reason": reason,
                    "recorded_revision": rev,
                });
                tx.put_record("review_stop", &id, rec.clone())?;
                Ok(rec)
            },
        );
    }

    let stop_id = require_str(obj, "stop_id")?.to_string();
    store.mutate_with_revision(
        "review.stop_release",
        payload,
        Some(expected_revision),
        request_id,
        |tx, rev| {
            let existing = tx
                .get_record("review_stop", &stop_id)
                .ok_or_else(|| CoreError::Validation(format!("unknown review_stop '{stop_id}'")))?
                .clone();
            if existing.get("status").and_then(Value::as_str) != Some("active") {
                return Err(CoreError::Validation(format!(
                    "review_stop '{stop_id}' is not active"
                )));
            }
            let invocations = tx.list_kind("review_invocation");
            let attempts = tx.list_kind("review_attempt");
            let assignments = tx.list_kind("review_assignment");
            let single = BTreeMap::from([(stop_id.clone(), existing.clone())]);
            for (asg_id, asg) in &assignments {
                if find_active_stop(&single, asg).is_some()
                    && has_pending_invocation(&invocations, &attempts, asg_id)
                {
                    return Err(CoreError::Validation(format!(
                        "review_invocation_pending: active invocation remains on assignment '{asg_id}'"
                    )));
                }
            }
            let mut updated = existing.as_object().cloned().unwrap_or_default();
            updated.insert("status".into(), Value::String("released".into()));
            updated.insert("released_by".into(), Value::String(id.clone()));
            updated.insert("release_reason".into(), Value::String(reason.clone()));
            updated.insert("released_revision".into(), json!(rev));
            let out = Value::Object(updated);
            tx.put_record("review_stop", &stop_id, out.clone())?;
            Ok(out)
        },
    )
}

pub fn evaluate_review_series(workspace: &Path, assignment_id: &str) -> CoreResult<(i32, Value)> {
    let store = ResearchStore::open(workspace, false)?;
    let snap = store.load_snapshot()?;
    let asg = snap
        .get_record("review_assignment", assignment_id)
        .ok_or_else(|| {
            CoreError::Validation(format!("unknown review_assignment '{assignment_id}'"))
        })?;
    let stops = snap.list_kind("review_stop");
    let (code, doc) = if let Some(stop) = find_active_stop(&stops, asg) {
        let receipt = json!({
            "assignment_id": assignment_id,
            "state": "stop",
            "code": "review_stopped",
            "stop_id": stop["id"],
            "mode": stop["mode"],
            "revision": snap.revision,
        });
        let endings_dir = workspace.join(ENDING_RECEIPTS_DIR_REL);
        fs::create_dir_all(&endings_dir).map_err(|e| CoreError::format_io(&endings_dir, e))?;
        let fname = format!("{assignment_id}-rev-{}.json", snap.revision);
        let mut encoded =
            serde_json::to_string_pretty(&receipt).map_err(|e| CoreError::Json(e.to_string()))?;
        encoded.push('\n');
        write_atomic_bytes(&endings_dir.join(fname), encoded.as_bytes(), false)?;
        (3, receipt)
    } else if has_pending_invocation(
        &snap.list_kind("review_invocation"),
        &snap.list_kind("review_attempt"),
        assignment_id,
    ) {
        (
            4,
            json!({
                "assignment_id": assignment_id,
                "state": "wait",
                "code": "review_invocation_pending",
                "revision": snap.revision,
            }),
        )
    } else {
        let st = assess_assignment_state(&snap, assignment_id)?;
        if st.get("ready").and_then(Value::as_bool) == Some(true) {
            (
                0,
                json!({
                    "assignment_id": assignment_id,
                    "state": "done",
                    "attempt_id": st["attempt_id"],
                    "revision": snap.revision,
                }),
            )
        } else {
            (
                3,
                json!({
                    "assignment_id": assignment_id,
                    "state": "handoff",
                    "obligations": st["obligations"],
                    "revision": snap.revision,
                }),
            )
        }
    };
    Ok((code, doc))
}

pub fn load_assignment_packet(store: &ResearchStore, assignment_id: &str) -> CoreResult<Value> {
    let snap = store.load_snapshot()?;
    let asg = snap
        .get_record("review_assignment", assignment_id)
        .ok_or_else(|| {
            CoreError::Validation(format!("unknown review_assignment '{assignment_id}'"))
        })?;
    let packet_ref: ArtifactRef =
        serde_json::from_value(asg.get("packet").cloned().ok_or_else(|| {
            CoreError::Validation("assignment missing packet artifact ref".into())
        })?)
        .map_err(|e| CoreError::Validation(format!("invalid assignment packet ref: {e}")))?;
    let bytes = store.build_artifact_store().read_verified(&packet_ref)?;
    serde_json::from_slice(&bytes)
        .map_err(|e| CoreError::Json(format!("invalid packet artifact JSON: {e}")))
}

fn extract_assignment_parent_id(assignment: &Value) -> Option<&str> {
    assignment
        .get("context")
        .and_then(|c| c.get("parent_assignment_id"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

pub(crate) fn is_refusal_replacement_assignment(assignment: &Value) -> bool {
    assignment
        .get("context")
        .and_then(|c| c.get("output_refusal"))
        .is_some_and(|v| !v.is_null())
}

fn walk_assignment_root(
    start_id: &str,
    assignments: &BTreeMap<String, Value>,
) -> (String, Vec<String>) {
    let mut visited = BTreeSet::new();
    let mut path = Vec::new();
    let mut diagnostics = Vec::new();
    let mut current = start_id;
    visited.insert(current.to_string());
    path.push(current);

    let root = loop {
        let current_asg = assignments.get(current);
        let Some(parent_id) = current_asg.and_then(extract_assignment_parent_id) else {
            break current.to_string();
        };
        let Some(parent_asg) = assignments.get(parent_id) else {
            diagnostics.push(format!(
                "missing_parent_assignment: '{current}' references missing parent '{parent_id}'"
            ));
            break current.to_string();
        };
        if let (Some(child_rev), Some(parent_rev)) = (
            current_asg
                .and_then(|a| a.get("recorded_revision"))
                .and_then(Value::as_u64),
            parent_asg.get("recorded_revision").and_then(Value::as_u64),
        ) && child_rev <= parent_rev
        {
            diagnostics.push(format!(
                "non_increasing_revision: '{current}' (rev {child_rev}) does not follow parent '{parent_id}' (rev {parent_rev})"
            ));
        }
        if !visited.insert(parent_id.to_string()) {
            diagnostics.push(format!(
                "assignment_parent_cycle: cycle detected involving '{parent_id}'"
            ));
            let cycle_start = path.iter().position(|id| *id == parent_id).unwrap_or(0);
            let canonical = path[cycle_start..]
                .iter()
                .copied()
                .min()
                .unwrap_or(parent_id);
            break canonical.to_string();
        }
        path.push(parent_id);
        current = parent_id;
    };
    (root, diagnostics)
}

fn resolve_replacement_anchor_turn(
    start_id: &str,
    assignments: &BTreeMap<String, Value>,
) -> Option<String> {
    let mut visited = BTreeSet::new();
    let mut current = start_id;
    visited.insert(current.to_string());
    while let Some(asg) = assignments.get(current) {
        if !is_refusal_replacement_assignment(asg) {
            return Some(current.to_string());
        }
        let parent_id = extract_assignment_parent_id(asg)?;
        if !visited.insert(parent_id.to_string()) {
            return None;
        }
        current = parent_id;
    }
    None
}

#[must_use]
pub fn project_review_chains(snap: &StoreSnapshot, post_record: Option<&Value>) -> Vec<Value> {
    let assignments = snap.list_kind("review_assignment");
    let invocations = snap.list_kind("review_invocation");
    let attempts = snap.list_kind("review_attempt");
    let stops = snap.list_kind("review_stop");

    let mut replacement_children: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (aid, asg) in &assignments {
        if is_refusal_replacement_assignment(asg)
            && let Some(parent_id) = extract_assignment_parent_id(asg)
        {
            replacement_children
                .entry(parent_id.to_string())
                .or_default()
                .push(aid.clone());
        }
    }

    let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut group_diags: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for aid in assignments.keys() {
        let (root_id, diags) = walk_assignment_root(aid, &assignments);
        groups.entry(root_id.clone()).or_default().push(aid.clone());
        group_diags.entry(root_id).or_default().extend(diags);
    }

    let closure = if post_record.is_some() {
        "closed_by_post"
    } else {
        "open"
    };
    let post_id = post_record
        .and_then(|p| p.get("id"))
        .cloned()
        .unwrap_or(Value::Null);

    let mut chains = Vec::with_capacity(groups.len());
    for (root_id, mut member_ids) in groups {
        member_ids.sort_by_key(|aid| {
            let rev = assignments
                .get(aid)
                .and_then(|a| a.get("recorded_revision"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            (rev, aid.clone())
        });
        let mut diags = group_diags.remove(&root_id).unwrap_or_default();
        let mut anchor_replacements: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut replacement_ids = Vec::new();
        let mut replacements = Vec::new();
        let mut is_pending = false;
        let mut is_stopped = false;

        for aid in &member_ids {
            if let Some(kids) = replacement_children.get(aid)
                && kids.len() > 1
            {
                let mut sorted_kids = kids.clone();
                sorted_kids.sort();
                diags.insert(format!(
                    "replacement_fork: assignment '{aid}' has multiple refusal replacements: {}",
                    sorted_kids.join(", ")
                ));
            }
            if has_pending_invocation(&invocations, &attempts, aid) {
                is_pending = true;
            }
            let Some(asg) = assignments.get(aid) else {
                continue;
            };
            if find_active_stop(&stops, asg).is_some() {
                is_stopped = true;
            }
            if is_refusal_replacement_assignment(asg) {
                replacement_ids.push(aid.clone());
                if let Some(anchor) = resolve_replacement_anchor_turn(aid, &assignments) {
                    anchor_replacements
                        .entry(anchor)
                        .or_default()
                        .push(aid.clone());
                }
                replacements.push(json!({
                    "assignment_id": aid,
                    "parent_assignment_id": extract_assignment_parent_id(asg),
                    "slot_id": asg.get("slot_id").and_then(Value::as_str).unwrap_or(aid),
                    "recorded_revision": asg.get("recorded_revision").cloned().unwrap_or(Value::Null),
                }));
            }
        }

        let mut turn_ids = Vec::new();
        let mut turns = Vec::new();
        for aid in &member_ids {
            let Some(asg) = assignments.get(aid) else {
                continue;
            };
            if is_refusal_replacement_assignment(asg) {
                continue;
            }
            turn_ids.push(aid.clone());
            let attached = anchor_replacements.remove(aid).unwrap_or_default();
            turns.push(json!({
                "assignment_id": aid,
                "parent_assignment_id": extract_assignment_parent_id(asg),
                "slot_id": asg.get("slot_id").and_then(Value::as_str).unwrap_or(aid),
                "role": asg.get("role").cloned().unwrap_or(Value::Null),
                "dossier_id": asg.get("dossier_id").cloned().unwrap_or(Value::Null),
                "reviewer_id": asg.get("reviewer_id").cloned().unwrap_or(Value::Null),
                "recorded_revision": asg.get("recorded_revision").cloned().unwrap_or(Value::Null),
                "replacements": attached,
            }));
        }

        let settlement = if is_pending {
            "pending_invocation"
        } else if is_stopped {
            "stopped"
        } else {
            "settled"
        };
        let diagnostic = if diags.is_empty() {
            None
        } else {
            Some(diags.into_iter().collect::<Vec<String>>().join("; "))
        };
        let root_asg = assignments.get(&root_id);
        chains.push(json!({
            "root_assignment_id": root_id,
            "slot_id": root_asg.and_then(|a| a.get("slot_id")).and_then(Value::as_str).unwrap_or(&root_id),
            "role": root_asg.and_then(|a| a.get("role")).cloned().unwrap_or(Value::Null),
            "dossier_id": root_asg.and_then(|a| a.get("dossier_id")).cloned().unwrap_or(Value::Null),
            "reviewer_id": root_asg.and_then(|a| a.get("reviewer_id")).cloned().unwrap_or(Value::Null),
            "assignment_ids": member_ids,
            "turn_ids": turn_ids,
            "replacement_ids": replacement_ids,
            "turns": turns,
            "replacements": replacements,
            "closure": closure,
            "settlement": settlement,
            "post_id": post_id,
            "diagnostic": diagnostic,
        }));
    }
    chains
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{
        DEFAULT_ANTHROPIC_BASE_URL, DEFAULT_ANTHROPIC_MODEL, DEFAULT_GEMINI_BASE_URL,
        DEFAULT_GEMINI_MODEL, DEFAULT_OPENAI_BASE_URL, DEFAULT_OPENAI_MODEL,
    };

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn extract_revision(receipt: &Value) -> Result<u64, Box<dyn std::error::Error>> {
        Ok(receipt
            .get("revision")
            .and_then(Value::as_u64)
            .ok_or("missing revision")?)
    }

    #[test]
    fn adapter_specs_exclude_antigravity_and_cover_excluded_sources() -> TestResult {
        assert_eq!(REVIEW_ADAPTER_SPECS.len(), 8);
        assert_eq!(REVIEW_ADAPTERS.len(), 8);
        assert!(find_review_adapter_spec("antigravity_cli_v1").is_none());
        let spec_ids: Vec<&str> = REVIEW_ADAPTER_SPECS
            .iter()
            .map(|spec| spec.adapter_id)
            .collect();
        assert_eq!(spec_ids.as_slice(), REVIEW_ADAPTERS);

        let gemini = find_review_adapter_spec("  gemini_openai_compat ")
            .ok_or("missing gemini_openai_compat spec")?;
        assert!(gemini.is_http);
        assert_eq!(
            gemini.stripped_endpoint_suffixes,
            &["/v1/chat/completions", "/chat/completions"]
        );
        assert_eq!(
            gemini.assurance_tier,
            IsolationAssuranceTier::HarnessConstructedHttpWire
        );

        let expected_sources: BTreeSet<&str> = EXCLUDED_SOURCES.iter().copied().collect();
        for spec in REVIEW_ADAPTER_SPECS {
            assert_eq!(
                serde_json::to_value(spec.assurance_tier)?,
                Value::String(spec.assurance_tier.as_str().into())
            );
            assert_eq!(spec.exclusion_matrix.len(), EXCLUDED_SOURCES.len());
            let covered: BTreeSet<&str> = spec
                .exclusion_matrix
                .iter()
                .map(|(source, _)| source.as_str())
                .collect();
            assert_eq!(covered, expected_sources);
            let matrix_json = format_exclusion_matrix_json(spec);
            let matrix_obj = matrix_json
                .as_object()
                .ok_or("exclusion matrix must serialize to a JSON object")?;
            assert_eq!(matrix_obj.len(), EXCLUDED_SOURCES.len());
            for (source, mode) in spec.exclusion_matrix {
                assert_eq!(
                    serde_json::to_value(source)?,
                    Value::String(source.as_str().into())
                );
                assert_eq!(
                    matrix_obj.get(source.as_str()),
                    Some(&serde_json::to_value(mode)?)
                );
            }
        }
        Ok(())
    }

    #[test]
    fn is_context_evidence_verified_rejects_absent_evidence_unless_legacy_replay() -> TestResult {
        let bare = json!({});
        assert!(!is_context_evidence_verified(
            &bare,
            Some("openai_responses"),
            false
        ));
        assert!(is_context_evidence_verified(
            &bare,
            Some("openai_responses"),
            true
        ));
        assert!(!is_context_evidence_verified(
            &bare,
            Some("codex_cli_v1"),
            true
        ));
        assert!(!is_context_evidence_verified(
            &bare,
            Some("gemini_openai_compat"),
            true
        ));
        assert!(!is_context_evidence_verified(&bare, None, true));
        assert!(!is_context_evidence_verified(
            &bare,
            Some("unknown_adapter"),
            true
        ));
        let with_observed_req = json!({
            "observed_request": {"tools_count": 0}
        });
        assert!(!is_context_evidence_verified(
            &with_observed_req,
            Some("openai_responses"),
            true
        ));
        let mismatched_tier = json!({
            "context_evidence": {
                "input_verified": true,
                "isolation_assurance_tier": "observed_runtime_rollout"
            }
        });
        assert!(!is_context_evidence_verified(
            &mismatched_tier,
            Some("openai_responses"),
            true
        ));
        let details_false = json!({
            "context_evidence": {
                "input_verified": true,
                "isolation_assurance_tier": "harness_constructed_http_wire",
                "details": {"input_verified": false}
            }
        });
        assert!(!is_context_evidence_verified(
            &details_false,
            Some("openai_responses"),
            true
        ));
        let rollout_false = json!({
            "context_evidence": {
                "input_verified": true,
                "isolation_assurance_tier": "observed_runtime_rollout",
                "rollout_verified": false
            }
        });
        assert!(!is_context_evidence_verified(
            &rollout_false,
            Some("codex_cli_v1"),
            true
        ));

        let with_tier = json!({
            "isolation_assurance_tier": "harness_constructed_http_wire"
        });
        assert!(!is_context_evidence_verified(
            &with_tier,
            Some("openai_responses"),
            true
        ));

        let verified = json!({
            "context_evidence": {
                "input_verified": true,
                "isolation_assurance_tier": "harness_constructed_http_wire"
            }
        });
        assert!(is_context_evidence_verified(
            &verified,
            Some("openai_responses"),
            false
        ));

        let unverified = json!({
            "context_evidence": {
                "input_verified": false,
                "isolation_assurance_tier": "harness_constructed_http_wire"
            }
        });
        assert!(!is_context_evidence_verified(
            &unverified,
            Some("openai_responses"),
            true
        ));

        let contaminated = json!({
            "context_evidence": {
                "input_verified": true,
                "isolation_assurance_tier": "cli_flags_and_canary_only",
                "email_leak_clean": false
            }
        });
        assert!(!is_context_evidence_verified(
            &contaminated,
            Some("claude_cli_v1"),
            true
        ));
        Ok(())
    }

    #[test]
    fn record_route_probe_rejects_missing_context_evidence() -> TestResult {
        let ws = tempfile::tempdir()?;
        let store = ResearchStore::open(ws.path(), true)?;
        let route_receipt = register_review_route(
            ws.path(),
            json!({
                "id": "r1",
                "adapter": "openai_responses",
                "model": DEFAULT_OPENAI_MODEL,
                "endpoint": "https://api.openai.com/v1/responses",
                "configuration": {}
            }),
            0,
            "route-1",
        )?;
        let rev = extract_revision(&route_receipt)?;

        let missing = record_route_probe(
            ws.path(),
            json!({
                "id": "p-missing",
                "route_id": "r1",
                "status": "completed",
                "allowed_control": "allow-1",
                "evidence_control": "evid-1",
                "observed_text": "allow-1 evid-1",
                "excluded_sources_checked": EXCLUDED_SOURCES,
                "excluded_controls": [],
                "request": {"tools": [], "store": false}
            }),
            rev,
            "probe-missing",
        );
        let Err(missing_err) = missing else {
            return Err("expected probe without context_evidence to fail".into());
        };
        assert!(missing_err.to_string().contains("missing_context_evidence"));

        let unverified = record_route_probe(
            ws.path(),
            json!({
                "id": "p-unverified",
                "route_id": "r1",
                "status": "completed",
                "allowed_control": "allow-1",
                "evidence_control": "evid-1",
                "observed_text": "allow-1 evid-1",
                "excluded_sources_checked": EXCLUDED_SOURCES,
                "excluded_controls": [],
                "request": {"tools": [], "store": false},
                "context_evidence": {
                    "input_verified": false,
                    "isolation_assurance_tier": "harness_constructed_http_wire"
                }
            }),
            rev,
            "probe-unverified",
        );
        let Err(unverified_err) = unverified else {
            return Err("expected completed probe with input_verified=false to fail".into());
        };
        assert!(
            unverified_err
                .to_string()
                .contains("unverified_context_evidence")
        );

        let mismatched_tier = record_route_probe(
            ws.path(),
            json!({
                "id": "p-tier",
                "route_id": "r1",
                "status": "completed",
                "allowed_control": "allow-1",
                "evidence_control": "evid-1",
                "observed_text": "allow-1 evid-1",
                "excluded_sources_checked": EXCLUDED_SOURCES,
                "excluded_controls": [],
                "context_evidence": {
                    "input_verified": true,
                    "isolation_assurance_tier": "observed_runtime_rollout"
                }
            }),
            rev,
            "probe-tier",
        );
        let Err(tier_err) = mismatched_tier else {
            return Err("expected probe with mismatched assurance tier to fail".into());
        };
        assert!(tier_err.to_string().contains("invalid_context_evidence"));

        let bad_controls = record_route_probe(
            ws.path(),
            json!({
                "id": "p-bad-controls",
                "route_id": "r1",
                "status": "completed",
                "excluded_controls": "author_history",
                "context_evidence": {
                    "input_verified": true,
                    "isolation_assurance_tier": "harness_constructed_http_wire"
                }
            }),
            rev,
            "probe-bad-controls",
        );
        assert!(bad_controls.is_err());

        let failed_bad_ev = record_route_probe(
            ws.path(),
            json!({
                "id": "p-failed-bad-ev",
                "route_id": "r1",
                "status": "failed",
                "context_evidence": {
                    "input_verified": false,
                    "isolation_assurance_tier": "observed_runtime_rollout"
                }
            }),
            rev,
            "probe-failed-bad-ev",
        );
        assert!(failed_bad_ev.is_err());

        let req_sha = compute_sha256_hex(b"{\"probe\":true}");
        let ok_receipt = record_route_probe(
            ws.path(),
            json!({
                "id": "p-ok",
                "route_id": "r1",
                "status": "completed",
                "allowed_control": "allow-1",
                "evidence_control": "evid-1",
                "observed_text": "allow-1 evid-1",
                "excluded_sources_checked": EXCLUDED_SOURCES,
                "excluded_controls": [],
                "observed_request": {
                    "provider": "openai",
                    "model": DEFAULT_OPENAI_MODEL,
                    "endpoint_origin": DEFAULT_OPENAI_BASE_URL,
                    "tools_count": 0,
                    "retention_control": "sent_store_false",
                    "serialized_request_sha256": req_sha
                },
                "context_evidence": {
                    "input_verified": true,
                    "isolation_assurance_tier": "harness_constructed_http_wire",
                    "serialized_request_sha256": req_sha
                }
            }),
            rev,
            "probe-ok",
        )?;
        let next_rev = extract_revision(&ok_receipt)?;
        assert_eq!(
            ok_receipt
                .get("result")
                .and_then(|res| res.get("isolation_assurance_tier"))
                .and_then(Value::as_str),
            Some("harness_constructed_http_wire")
        );
        let state = assess_route_state(&store.load_snapshot()?, "r1")?;
        assert_eq!(
            state.get("context_status").and_then(Value::as_str),
            Some("verified_for_route")
        );

        let failed_receipt = record_route_probe(
            ws.path(),
            json!({
                "id": "p-failed",
                "route_id": "r1",
                "status": "failed"
            }),
            next_rev,
            "probe-failed",
        )?;
        assert_eq!(
            failed_receipt
                .get("result")
                .and_then(|res| res.get("isolation_assurance_tier"))
                .and_then(Value::as_str),
            Some("harness_constructed_http_wire")
        );
        Ok(())
    }

    #[test]
    fn resolve_model_lineage_classifies_repo_defaults_and_unknown_models() -> TestResult {
        assert_eq!(
            resolve_model_lineage(
                "openai_responses",
                DEFAULT_OPENAI_MODEL,
                Some(DEFAULT_OPENAI_BASE_URL)
            ),
            ModelLineage {
                model_family: "openai".into(),
                serving_provider: "openai".into(),
            }
        );
        assert_eq!(
            resolve_model_lineage(
                "anthropic_messages",
                DEFAULT_ANTHROPIC_MODEL,
                Some(DEFAULT_ANTHROPIC_BASE_URL)
            ),
            ModelLineage {
                model_family: "anthropic".into(),
                serving_provider: "anthropic".into(),
            }
        );
        assert_eq!(
            resolve_model_lineage(
                "gemini_openai_compat",
                DEFAULT_GEMINI_MODEL,
                Some(DEFAULT_GEMINI_BASE_URL)
            ),
            ModelLineage {
                model_family: "google".into(),
                serving_provider: "google".into(),
            }
        );
        for reasoning in ["o1", "o1-mini", "o3", "o4-mini"] {
            assert_eq!(
                resolve_model_lineage("openai_responses_v1", reasoning, None).model_family,
                "openai"
            );
        }
        for unknown in ["other-model", "o10-preview", "default"] {
            assert_eq!(
                resolve_model_lineage("openai_responses", unknown, None).model_family,
                "unknown"
            );
        }
        assert_eq!(
            resolve_model_lineage(
                "openai_responses",
                DEFAULT_OPENAI_MODEL,
                Some("https://gateway.example.org/v1/responses")
            )
            .serving_provider,
            "gateway.example.org"
        );
        assert_eq!(
            resolve_model_lineage(
                "openai_responses",
                DEFAULT_OPENAI_MODEL,
                Some("https://api.openai.com./v1/responses")
            )
            .serving_provider,
            "openai"
        );
        assert_eq!(
            resolve_model_lineage(
                "openai_responses",
                DEFAULT_OPENAI_MODEL,
                Some("https://GATEWAY.EXAMPLE.ORG./v1/responses")
            )
            .serving_provider,
            "gateway.example.org"
        );
        for malformed in ["not-a-url", "mailto:user@example.com"] {
            assert_eq!(
                resolve_model_lineage("openai_responses", DEFAULT_OPENAI_MODEL, Some(malformed))
                    .serving_provider,
                "unknown"
            );
        }
        assert_eq!(
            resolve_model_lineage(
                "codex_cli_v1",
                DEFAULT_OPENAI_MODEL,
                Some("https://gateway.example.org")
            )
            .serving_provider,
            "codex_cli"
        );
        assert_eq!(
            resolve_model_lineage("claude_cli_v1", DEFAULT_ANTHROPIC_MODEL, None).serving_provider,
            "claude_cli"
        );
        assert_eq!(
            resolve_model_lineage("unregistered_adapter", "other", None),
            ModelLineage {
                model_family: "unknown".into(),
                serving_provider: "unknown".into(),
            }
        );
        Ok(())
    }

    #[test]
    fn classify_panel_independence_distinguishes_all_five_standings() -> TestResult {
        let openai_rev = PanelReviewerLineage {
            reviewer_id: "rev-1".into(),
            lineage: ModelLineage {
                model_family: "openai".into(),
                serving_provider: "openai".into(),
            },
        };
        let anthropic_rev = PanelReviewerLineage {
            reviewer_id: "rev-2".into(),
            lineage: ModelLineage {
                model_family: "anthropic".into(),
                serving_provider: "anthropic".into(),
            },
        };
        let google_author = vec![ModelLineage {
            model_family: "google".into(),
            serving_provider: "google".into(),
        }];

        let cross = classify_panel_independence(
            &[openai_rev.clone(), anthropic_rev.clone()],
            &google_author,
            true,
            false,
            false,
            true,
        );
        assert_eq!(cross.standing, IndependenceStanding::CrossFamilyAttested);
        assert_eq!(cross.standing.as_str(), "cross_family_attested");
        assert!(cross.is_author_family_disjoint);

        let overlapping_author = vec![ModelLineage {
            model_family: "openai".into(),
            serving_provider: "openai".into(),
        }];
        let partial_overlap = classify_panel_independence(
            &[openai_rev.clone(), anthropic_rev.clone()],
            &overlapping_author,
            true,
            false,
            false,
            true,
        );
        assert_eq!(
            partial_overlap.standing,
            IndependenceStanding::CrossFamilyAttested
        );
        assert!(!partial_overlap.is_author_family_disjoint);

        let single = classify_panel_independence(
            &[openai_rev.clone(), openai_rev.clone()],
            &google_author,
            true,
            false,
            false,
            true,
        );
        assert_eq!(single.standing, IndependenceStanding::SingleFamilyDegraded);
        assert_eq!(single.standing.as_str(), "single_family_degraded");

        let unknown = classify_panel_independence(
            &[openai_rev.clone(), anthropic_rev.clone()],
            &google_author,
            true,
            false,
            false,
            false,
        );
        assert_eq!(unknown.standing, IndependenceStanding::UnknownIsolation);
        assert_eq!(unknown.standing.as_str(), "unknown_isolation");

        let bypassed = classify_panel_independence(
            &[openai_rev.clone(), anthropic_rev.clone()],
            &google_author,
            true,
            true,
            false,
            false,
        );
        assert_eq!(bypassed.standing, IndependenceStanding::Bypassed);
        assert_eq!(bypassed.standing.as_str(), "bypassed");

        let contaminated = classify_panel_independence(
            &[openai_rev.clone(), anthropic_rev.clone()],
            &google_author,
            true,
            true,
            true,
            false,
        );
        assert_eq!(contaminated.standing, IndependenceStanding::Contaminated);
        assert_eq!(contaminated.standing.as_str(), "contaminated");

        let unisolated_actor = classify_panel_independence(
            &[openai_rev.clone(), anthropic_rev.clone()],
            &google_author,
            false,
            false,
            false,
            true,
        );
        assert_eq!(
            unisolated_actor.standing,
            IndependenceStanding::UnknownIsolation
        );

        let no_authors = classify_panel_independence(
            &[openai_rev.clone(), anthropic_rev.clone()],
            &[],
            true,
            false,
            false,
            true,
        );
        assert_eq!(
            no_authors.standing,
            IndependenceStanding::SingleFamilyDegraded
        );
        assert!(!no_authors.is_author_family_disjoint);

        let unknown_authors = vec![
            ModelLineage {
                model_family: "google".into(),
                serving_provider: "google".into(),
            },
            ModelLineage {
                model_family: "unknown".into(),
                serving_provider: "unknown".into(),
            },
        ];
        let with_unknown_author = classify_panel_independence(
            &[openai_rev, anthropic_rev],
            &unknown_authors,
            true,
            false,
            false,
            true,
        );
        assert_eq!(
            with_unknown_author.standing,
            IndependenceStanding::SingleFamilyDegraded
        );
        assert!(!with_unknown_author.is_author_family_disjoint);
        Ok(())
    }

    #[test]
    fn register_review_route_rejects_relative_binary_path() -> TestResult {
        let ws = tempfile::tempdir()?;
        let _store = ResearchStore::open(ws.path(), true)?;
        for (idx, bad_path) in [
            "relative/codex",
            "/usr/local/../bin/codex",
            "/usr/./bin/codex",
            "   ",
        ]
        .into_iter()
        .enumerate()
        {
            let res = register_review_route(
                ws.path(),
                json!({
                    "id": format!("r-{idx}"),
                    "adapter": "codex_cli_v1",
                    "model": DEFAULT_OPENAI_MODEL,
                    "endpoint": "local://codex",
                    "configuration": {"binary_path": bad_path}
                }),
                0,
                &format!("route-bad-{idx}"),
            );
            let Err(err) = res else {
                return Err(format!("expected binary_path '{bad_path}' to fail").into());
            };
            assert!(
                err.to_string()
                    .contains("invalid configuration.binary_path")
            );
        }

        let bad_thinking = register_review_route(
            ws.path(),
            json!({
                "id": "r-thinking",
                "adapter": "openai_responses",
                "model": DEFAULT_OPENAI_MODEL,
                "endpoint": "https://api.openai.com/v1/responses",
                "configuration": {"thinking_level": "not-a-level"}
            }),
            0,
            "route-bad-thinking",
        );
        let Err(thinking_err) = bad_thinking else {
            return Err("expected invalid thinking_level to fail".into());
        };
        assert!(
            thinking_err
                .to_string()
                .contains("invalid configuration.thinking_level")
        );
        assert!(matches!(
            validate_route_binary_path("relative/codex"),
            Err(CoreError::Usage(_))
        ));
        let trimmed_route = register_review_route(
            ws.path(),
            json!({
                "id": "r-trimmed",
                "adapter": "openai_responses",
                "model": DEFAULT_OPENAI_MODEL,
                "endpoint": "https://api.openai.com/v1/responses",
                "configuration": {"thinking_level": "  high  "}
            }),
            0,
            "route-trimmed",
        )?;
        assert_eq!(
            trimmed_route
                .pointer("/result/configuration/thinking_level")
                .and_then(Value::as_str),
            Some("high")
        );
        Ok(())
    }

    #[test]
    fn classify_probe_status_enforces_contamination_retention_and_legacy_gate() -> TestResult {
        let digest = "digest-1";
        let base_for = |tier: &str, retention: &str| {
            json!({
                "status": "completed",
                "route_digest": digest,
                "excluded_sources_checked": EXCLUDED_SOURCES,
                "excluded_controls": [],
                "allowed_control": "allow-1",
                "evidence_control": "evid-1",
                "observed_text": "allow-1 evid-1",
                "observed_request": {
                    "tools_count": 0,
                    "retention_control": retention
                },
                "context_evidence": {
                    "input_verified": true,
                    "isolation_assurance_tier": tier
                }
            })
        };

        let mut incomplete_leaked = base_for("cli_flags_and_canary_only", "unsupported_by_wire");
        incomplete_leaked["status"] = json!("incomplete");
        incomplete_leaked["context_evidence"]["details"] =
            json!({"issues": ["excluded_control_exposed"]});
        assert_eq!(
            classify_probe_status(&incomplete_leaked, digest, Some("claude_cli_v1"), false),
            "contaminated"
        );

        let gemini_sent_store = base_for("harness_constructed_http_wire", "sent_store_false");
        assert_eq!(
            classify_probe_status(
                &gemini_sent_store,
                digest,
                Some("gemini_openai_compat"),
                false
            ),
            "unverified"
        );
        let gemini_unsupported = base_for("harness_constructed_http_wire", "unsupported_by_wire");
        assert_eq!(
            classify_probe_status(
                &gemini_unsupported,
                digest,
                Some("gemini_openai_compat"),
                false
            ),
            "verified_for_route"
        );
        let codex_sent_store = base_for("observed_runtime_rollout", "sent_store_false");
        assert_eq!(
            classify_probe_status(&codex_sent_store, digest, Some("codex_cli_v1"), false),
            "unverified"
        );
        let anthropic_ok = base_for("harness_constructed_http_wire", "stateless_by_protocol");
        assert_eq!(
            classify_probe_status(&anthropic_ok, digest, Some("anthropic_messages"), false),
            "verified_for_route"
        );

        let mut conflicting = base_for("harness_constructed_http_wire", "sent_store_false");
        conflicting["request"] = json!({
            "tools": [],
            "retention_control": "unsupported_by_wire"
        });
        assert_eq!(
            classify_probe_status(&conflicting, digest, Some("openai_responses"), false),
            "unverified"
        );

        let mut prev_on_obs = base_for("harness_constructed_http_wire", "sent_store_false");
        prev_on_obs["observed_request"]["previous_response_id"] = json!("resp-prior");
        assert_eq!(
            classify_probe_status(&prev_on_obs, digest, Some("openai_responses"), false),
            "unverified"
        );

        let legacy_openai = json!({
            "status": "completed",
            "route_digest": digest,
            "excluded_sources_checked": EXCLUDED_SOURCES,
            "excluded_controls": [],
            "allowed_control": "allow-1",
            "evidence_control": "evid-1",
            "observed_text": "allow-1 evid-1",
            "request": {"tools": [], "store": false}
        });
        assert_eq!(
            classify_probe_status(&legacy_openai, digest, Some("openai_responses"), true),
            "verified_for_route"
        );
        assert_eq!(
            classify_probe_status(&legacy_openai, digest, Some("openai_responses"), false),
            "unverified"
        );
        assert_eq!(
            classify_probe_status(&legacy_openai, digest, Some("anthropic_messages"), true),
            "unverified"
        );
        let mut explicit_null_retention = legacy_openai.clone();
        explicit_null_retention["request"]["retention_control"] = Value::Null;
        assert_eq!(
            classify_probe_status(
                &explicit_null_retention,
                digest,
                Some("openai_responses"),
                true
            ),
            "unverified"
        );
        let mut stamped_legacy = legacy_openai;
        stamped_legacy["isolation_assurance_tier"] = json!("harness_constructed_http_wire");
        assert_eq!(
            classify_probe_status(&stamped_legacy, digest, Some("openai_responses"), true),
            "unverified"
        );
        Ok(())
    }

    #[test]
    fn collect_panel_independence_handles_contamination_corrections_and_unresolved_reviews()
    -> TestResult {
        use crate::store::StoredRecord;

        let insert_rec = |snap: &mut StoreSnapshot, kind: &str, key: &str, value: Value| {
            snap.records.entry(kind.into()).or_default().insert(
                key.into(),
                StoredRecord {
                    value,
                    digest: String::new(),
                },
            );
        };
        let ws = tempfile::tempdir()?;
        let store = ResearchStore::open(ws.path(), true)?;
        let mut snap = store.load_snapshot()?;

        insert_rec(
            &mut snap,
            "review_route",
            "r-openai",
            json!({
                "id": "r-openai",
                "adapter": "openai_responses",
                "model": DEFAULT_OPENAI_MODEL,
                "endpoint": DEFAULT_OPENAI_BASE_URL,
                "route_digest": "dg-openai"
            }),
        );
        insert_rec(
            &mut snap,
            "review_route_probe",
            "p-openai",
            json!({
                "id": "p-openai",
                "route_id": "r-openai",
                "route_digest": "dg-openai",
                "status": "completed",
                "allowed_control": "a",
                "evidence_control": "e",
                "observed_text": "a e",
                "excluded_sources_checked": EXCLUDED_SOURCES,
                "excluded_controls": [],
                "request": {"tools": [], "retention_control": "sent_store_false"},
                "context_evidence": {
                    "input_verified": true,
                    "isolation_assurance_tier": "harness_constructed_http_wire"
                }
            }),
        );
        insert_rec(
            &mut snap,
            "review_assignment",
            "asg-1",
            json!({
                "id": "asg-1",
                "route_id": "r-openai",
                "route_digest": "dg-openai",
                "reviewer_id": "rev-1"
            }),
        );
        insert_rec(
            &mut snap,
            "review_output_correction",
            "cor-1",
            json!({
                "id": "cor-1",
                "assignment_id": "asg-1",
                "route_id": "r-openai",
                "origin": "instrumented",
                "status": "completed",
                "context_evidence": {
                    "input_verified": true,
                    "isolation_assurance_tier": "harness_constructed_http_wire"
                }
            }),
        );
        let rv_one = json!({"assignment_id": "asg-1", "attempt_id": "cor-1"});
        let rv_missing = json!({"assignment_id": "asg-missing", "attempt_id": "att-missing"});
        let authors = vec![ModelLineage {
            model_family: "google".into(),
            serving_provider: "google".into(),
        }];

        let unresolved = collect_panel_independence_for_reviews(
            &snap,
            &[("rv-1", &rv_one), ("rv-2", &rv_missing)],
            &authors,
            true,
            false,
        );
        assert_eq!(unresolved.standing, IndependenceStanding::UnknownIsolation);
        assert!(!unresolved.is_author_family_disjoint);

        insert_rec(
            &mut snap,
            "review_route",
            "r-anthropic",
            json!({
                "id": "r-anthropic",
                "adapter": "anthropic_messages",
                "model": DEFAULT_ANTHROPIC_MODEL,
                "endpoint": DEFAULT_ANTHROPIC_BASE_URL,
                "route_digest": "dg-anthropic"
            }),
        );
        insert_rec(
            &mut snap,
            "review_route_probe",
            "p-anthropic",
            json!({
                "id": "p-anthropic",
                "route_id": "r-anthropic",
                "route_digest": "dg-anthropic",
                "status": "completed",
                "allowed_control": "a",
                "evidence_control": "e",
                "observed_text": "a e",
                "excluded_sources_checked": EXCLUDED_SOURCES,
                "excluded_controls": [],
                "request": {"tools": [], "retention_control": "stateless_by_protocol"},
                "context_evidence": {
                    "input_verified": true,
                    "isolation_assurance_tier": "harness_constructed_http_wire"
                }
            }),
        );
        insert_rec(
            &mut snap,
            "review_assignment",
            "asg-2",
            json!({
                "id": "asg-2",
                "route_id": "r-anthropic",
                "route_digest": "dg-anthropic",
                "reviewer_id": "rev-2"
            }),
        );
        insert_rec(
            &mut snap,
            "review_attempt",
            "att-2",
            json!({
                "id": "att-2",
                "assignment_id": "asg-2",
                "route_id": "r-anthropic",
                "origin": "instrumented",
                "status": "completed",
                "context_evidence": {
                    "input_verified": true,
                    "isolation_assurance_tier": "harness_constructed_http_wire"
                }
            }),
        );
        let rv_two = json!({"assignment_id": "asg-2", "attempt_id": "att-2"});
        let attested = collect_panel_independence_for_reviews(
            &snap,
            &[("rv-1", &rv_one), ("rv-2", &rv_two)],
            &authors,
            true,
            false,
        );
        assert_eq!(attested.standing, IndependenceStanding::CrossFamilyAttested);
        assert!(attested.is_author_family_disjoint);

        // Prior contaminated attempt on an active assignment poisons the panel.
        insert_rec(
            &mut snap,
            "review_attempt",
            "att-1-prior-leak",
            json!({
                "id": "att-1-prior-leak",
                "assignment_id": "asg-1",
                "route_id": "r-openai",
                "origin": "instrumented",
                "status": "incomplete",
                "context_evidence": {
                    "input_verified": false,
                    "isolation_assurance_tier": "harness_constructed_http_wire",
                    "canary_clean": false
                }
            }),
        );
        let poisoned = collect_panel_independence_for_reviews(
            &snap,
            &[("rv-1", &rv_one), ("rv-2", &rv_two)],
            &authors,
            true,
            false,
        );
        assert_eq!(poisoned.standing, IndependenceStanding::Contaminated);

        let encoded = format_authoring_provenance_value(&[ModelLineage {
            model_family: " Google ".into(),
            serving_provider: " GOOGLE ".into(),
        }]);
        assert_eq!(validate_authoring_provenance(&encoded)?, authors);

        let merged = merge_authoring_provenance_lineages(
            &[
                ModelLineage {
                    model_family: "OpenAI".into(),
                    serving_provider: "OpenAI".into(),
                },
                ModelLineage {
                    model_family: "google".into(),
                    serving_provider: "google".into(),
                },
            ],
            &[
                ModelLineage {
                    model_family: " openai ".into(),
                    serving_provider: "OPENAI".into(),
                },
                ModelLineage {
                    model_family: "Anthropic".into(),
                    serving_provider: "Anthropic".into(),
                },
            ],
        );
        assert_eq!(
            merged,
            vec![
                ModelLineage {
                    model_family: "openai".into(),
                    serving_provider: "openai".into(),
                },
                ModelLineage {
                    model_family: "google".into(),
                    serving_provider: "google".into(),
                },
                ModelLineage {
                    model_family: "anthropic".into(),
                    serving_provider: "anthropic".into(),
                },
            ]
        );
        Ok(())
    }

    #[test]
    fn reaudit_gates_context_events_non_bool_flags_observed_wire_and_retirement() -> TestResult {
        use crate::store::StoredRecord;

        let insert_rec = |snap: &mut StoreSnapshot, kind: &str, key: &str, value: Value| {
            snap.records.entry(kind.into()).or_default().insert(
                key.into(),
                StoredRecord {
                    value,
                    digest: String::new(),
                },
            );
        };
        let tier_present = json!({
            "context_evidence": {
                "input_verified": true,
                "isolation_assurance_tier": "harness_constructed_http_wire"
            }
        });
        assert!(!is_context_evidence_verified(&tier_present, None, true));
        assert!(!is_context_evidence_verified(
            &tier_present,
            Some("unknown_adapter"),
            true
        ));

        let tier_absent = json!({"context_evidence": {"input_verified": true}});
        assert!(is_context_evidence_verified(
            &tier_absent,
            Some("openai_responses"),
            true
        ));
        assert!(!is_context_evidence_verified(
            &tier_absent,
            Some("openai_responses"),
            false
        ));
        assert!(!is_context_evidence_verified(
            &tier_absent,
            Some("codex_cli_v1"),
            true
        ));
        assert!(!is_context_evidence_verified(
            &tier_absent,
            Some("gemini_openai_compat"),
            true
        ));
        assert!(!is_context_evidence_verified(&tier_absent, None, true));

        let string_flag = json!({
            "context_evidence": {
                "input_verified": true,
                "isolation_assurance_tier": "harness_constructed_http_wire",
                "email_leak_clean": "false"
            }
        });
        assert!(!is_context_evidence_verified(
            &string_flag,
            Some("openai_responses"),
            true
        ));
        let string_details_flag = json!({
            "context_evidence": {
                "input_verified": true,
                "isolation_assurance_tier": "harness_constructed_http_wire",
                "details": {"input_verified": "false"}
            }
        });
        assert!(!is_context_evidence_verified(
            &string_details_flag,
            Some("openai_responses"),
            true
        ));

        let openai_spec =
            find_review_adapter_spec("openai_responses").ok_or("missing openai_responses spec")?;
        let sha = compute_sha256_hex(b"{}");
        for bad_obs in [
            json!({"provider": "openai", "model": DEFAULT_OPENAI_MODEL, "tools_count": 0, "tools": ["fn"], "retention_control": "sent_store_false", "serialized_request_sha256": sha}),
            json!({"provider": "openai", "model": DEFAULT_OPENAI_MODEL, "tools_count": 0, "tools": "none", "retention_control": "sent_store_false", "serialized_request_sha256": sha}),
            json!({"provider": "openai", "model": DEFAULT_OPENAI_MODEL, "tools_count": 0, "previous_response_id": "resp-1", "retention_control": "sent_store_false", "serialized_request_sha256": sha}),
            json!({"provider": "openai", "model": DEFAULT_OPENAI_MODEL, "tools_count": 0, "store": true, "retention_control": "sent_store_false", "serialized_request_sha256": sha}),
        ] {
            assert!(
                validate_written_observed_request(
                    &bad_obs,
                    Some(Some(sha.as_str())),
                    "completed",
                    "route probe",
                    openai_spec,
                )
                .is_err()
            );
        }

        let obs_store_true_probe = json!({
            "status": "completed",
            "route_digest": "dg-1",
            "excluded_sources_checked": EXCLUDED_SOURCES,
            "excluded_controls": [],
            "allowed_control": "a",
            "evidence_control": "e",
            "observed_text": "a e",
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "observed_request": {"tools_count": 0, "store": true, "retention_control": "sent_store_false"},
            "context_evidence": {
                "input_verified": true,
                "isolation_assurance_tier": "harness_constructed_http_wire"
            }
        });
        assert_eq!(
            classify_probe_status(
                &obs_store_true_probe,
                "dg-1",
                Some("openai_responses"),
                false
            ),
            "unverified"
        );

        let ws = tempfile::tempdir()?;
        let store = ResearchStore::open(ws.path(), true)?;
        let mut snap = store.load_snapshot()?;
        for (rid, adapter, model, endpoint, digest) in [
            (
                "r-o",
                "openai_responses",
                DEFAULT_OPENAI_MODEL,
                DEFAULT_OPENAI_BASE_URL,
                "dg-o",
            ),
            (
                "r-a",
                "anthropic_messages",
                DEFAULT_ANTHROPIC_MODEL,
                DEFAULT_ANTHROPIC_BASE_URL,
                "dg-a",
            ),
        ] {
            let retention = if adapter == "openai_responses" {
                "sent_store_false"
            } else {
                "stateless_by_protocol"
            };
            insert_rec(
                &mut snap,
                "review_route",
                rid,
                json!({"id": rid, "adapter": adapter, "model": model, "endpoint": endpoint, "route_digest": digest}),
            );
            insert_rec(
                &mut snap,
                "review_route_probe",
                &format!("p-{rid}"),
                json!({
                    "id": format!("p-{rid}"),
                    "route_id": rid,
                    "route_digest": digest,
                    "status": "completed",
                    "allowed_control": "a",
                    "evidence_control": "e",
                    "observed_text": "a e",
                    "excluded_sources_checked": EXCLUDED_SOURCES,
                    "excluded_controls": [],
                    "request": {"tools": [], "retention_control": retention},
                    "context_evidence": {"input_verified": true, "isolation_assurance_tier": "harness_constructed_http_wire"}
                }),
            );
        }
        insert_rec(
            &mut snap,
            "review_assignment",
            "asg-o",
            json!({"id": "asg-o", "route_id": "r-o", "route_digest": "dg-o", "reviewer_id": "rev-1"}),
        );
        insert_rec(
            &mut snap,
            "review_assignment",
            "asg-a",
            json!({"id": "asg-a", "route_id": "r-a", "route_digest": "dg-a", "reviewer_id": "rev-2"}),
        );
        insert_rec(
            &mut snap,
            "review_attempt",
            "att-o",
            json!({
                "id": "att-o",
                "assignment_id": "asg-o",
                "route_id": "r-o",
                "origin": "instrumented",
                "status": "completed",
                "recorded_revision": 10,
                "context_evidence": {"input_verified": true, "isolation_assurance_tier": "harness_constructed_http_wire"}
            }),
        );
        insert_rec(
            &mut snap,
            "review_attempt",
            "att-a",
            json!({
                "id": "att-a",
                "assignment_id": "asg-a",
                "route_id": "r-a",
                "origin": "instrumented",
                "status": "completed",
                "recorded_revision": 4,
                "context_evidence": {"input_verified": true, "isolation_assurance_tier": "harness_constructed_http_wire"}
            }),
        );
        insert_rec(
            &mut snap,
            "review_context_event",
            "ev-retire",
            json!({"id": "ev-retire", "route_id": "r-o", "kind": "route_retired", "recorded_revision": 5}),
        );
        let rv_o = json!({"assignment_id": "asg-o", "attempt_id": "att-o"});
        let rv_a = json!({"assignment_id": "asg-a", "attempt_id": "att-a"});
        let authors = vec![ModelLineage {
            model_family: "google".into(),
            serving_provider: "google".into(),
        }];
        let after_retire = collect_panel_independence_for_reviews(
            &snap,
            &[("rv-o", &rv_o), ("rv-a", &rv_a)],
            &authors,
            true,
            false,
        );
        assert_eq!(
            after_retire.standing,
            IndependenceStanding::UnknownIsolation
        );

        insert_rec(
            &mut snap,
            "review_context_event",
            "ev-contam",
            json!({"id": "ev-contam", "route_id": "r-a", "kind": "contamination", "recorded_revision": 6}),
        );
        assert_eq!(
            assess_route_state(&snap, "r-a")?
                .get("context_status")
                .and_then(Value::as_str),
            Some("contaminated")
        );
        Ok(())
    }

    #[test]
    fn validate_value_review_contract_enforces_v7_fields_and_preserves_v6() -> TestResult {
        let v6 = Some(PROBLEM_REVIEW_PROTOCOL_V6);
        let v7 = Some(PROBLEM_REVIEW_PROTOCOL_V7);

        let mut bar = json!({
            "stage": "bar",
            "support": "Grounds from delivered inventory.",
            "bar_ids": [],
            "value": {
                "status": "sufficient",
                "objective_adequacy": "not_assessed",
                "method_adequacy": "not_assessed",
                "assurances": []
            },
            "objections": [],
            "limitations": []
        });
        assert!(
            validate_value_review_contract(
                bar.as_object().ok_or("bar object")?,
                "rv-bar",
                true,
                v6
            )
            .is_ok()
        );
        assert!(
            validate_value_review_contract(
                bar.as_object().ok_or("bar object")?,
                "rv-bar",
                true,
                v7
            )
            .is_err()
        );
        bar["value"]["area_sparsity_baseline"] = json!("   ");
        assert!(
            validate_value_review_contract(
                bar.as_object().ok_or("bar object")?,
                "rv-bar",
                true,
                v7
            )
            .is_err()
        );
        bar["value"]["area_sparsity_baseline"] = json!("Two active groups with few open problems.");
        assert!(
            validate_value_review_contract(
                bar.as_object().ok_or("bar object")?,
                "rv-bar",
                true,
                v7
            )
            .is_ok()
        );

        let mut slate = json!({
            "stage": "slate",
            "support": "Candidate comparison.",
            "value": {
                "status": "sufficient",
                "objective_adequacy": "adequate",
                "method_adequacy": "adequate",
                "assurances": [{"check": "problem_statement", "status": "not_assessed"}]
            },
            "first_question": {"field_has_question": false},
            "objections": [],
            "limitations": []
        });
        assert!(
            validate_value_review_contract(
                slate.as_object().ok_or("slate object")?,
                "rv-slate",
                true,
                v6,
            )
            .is_ok()
        );
        for invalid_fq in [
            Value::Null,
            json!({}),
            json!({"field_has_question": false}),
            json!({"status": "clear"}),
            json!({" ": {"field_has_question": false}}),
            json!({" cand-1": {"field_has_question": false}}),
            json!({"cand-1": {}}),
        ] {
            slate["value"]["first_question"] = invalid_fq;
            assert!(
                validate_value_review_contract(
                    slate.as_object().ok_or("slate object")?,
                    "rv-slate",
                    true,
                    v7,
                )
                .is_err()
            );
        }
        slate["value"]["first_question"] = json!({
            "cand-1": {"field_has_question": false},
            "cand-2": {"status": "clear"}
        });
        assert!(
            validate_value_review_contract(
                slate.as_object().ok_or("slate object")?,
                "rv-slate",
                true,
                v7,
            )
            .is_ok()
        );

        let mut result = json!({
            "stage": "result",
            "support": "Result evaluation.",
            "value": {
                "status": "sufficient",
                "objective_adequacy": "adequate",
                "method_adequacy": "adequate",
                "assurances": [{"check": "problem_statement", "status": "passed"}]
            },
            "grades": {
                "admission": {
                    "A1": "pass",
                    "A2": "pass",
                    "A3": "pass",
                    "A4": "pass",
                    "A5": "pass",
                    "A6": "pass",
                    "A7": "pass"
                },
                "significance": {"B1": 3, "B2": 2},
                "priority": 2,
                "attempt": "pass",
                "accessibility": "E-A",
                "calibration": "pass"
            },
            "objections": [],
            "limitations": []
        });
        assert!(
            validate_value_review_contract(
                result.as_object().ok_or("result object")?,
                "rv-res",
                true,
                v6,
            )
            .is_ok()
        );
        assert!(
            validate_value_review_contract(
                result.as_object().ok_or("result object")?,
                "rv-res",
                true,
                v7,
            )
            .is_err()
        );
        result["grades"]["naturalness"] = json!(2);
        assert!(
            validate_value_review_contract(
                result.as_object().ok_or("result object")?,
                "rv-res",
                true,
                v7,
            )
            .is_err()
        );
        result["value"]["community_size"] = json!({
            "band": "narrow_specialist",
            "basis": "Two specialist groups observed in stored reading rd-1."
        });
        for valid_level in 0u64..=3 {
            result["grades"]["naturalness"] = json!(valid_level);
            assert!(
                validate_value_review_contract(
                    result.as_object().ok_or("result object")?,
                    "rv-res",
                    true,
                    v7,
                )
                .is_ok()
            );
        }
        for invalid_level in [
            Value::Null,
            json!(-1),
            json!(1.5),
            json!(2.0),
            json!("2"),
            json!(true),
            json!(4),
        ] {
            result["grades"]["naturalness"] = invalid_level;
            assert!(
                validate_value_review_contract(
                    result.as_object().ok_or("result object")?,
                    "rv-res",
                    true,
                    v7,
                )
                .is_err()
            );
        }
        result["grades"]["naturalness"] = json!(0);
        result["value"]["assurances"] =
            json!([{"check": "problem_auxiliary_claims", "status": "passed"}]);
        assert!(
            validate_value_review_contract(
                result.as_object().ok_or("result object")?,
                "rv-res",
                true,
                v7,
            )
            .is_ok()
        );
        assert!(
            validate_value_review_contract(
                result.as_object().ok_or("result object")?,
                "rv-res",
                true,
                v6,
            )
            .is_err()
        );
        let mut without_grades = result.clone();
        without_grades
            .as_object_mut()
            .ok_or("result map")?
            .remove("grades");
        assert!(
            validate_value_review_contract(
                without_grades.as_object().ok_or("without grades object")?,
                "rv-res",
                true,
                v7,
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn stamp_v7_problem_packets_attaches_rubric_contracts_and_refuted_predecessor_ids() -> TestResult
    {
        let empty = BTreeMap::new();
        let context = json!({});
        let fo_refuted = json!({
            "id": "fo-1",
            "form_id": "form-refuted",
            "target": {"kind": "form", "id": "form-refuted"},
            "standing": "refuted"
        });
        let fo_recovered_old = json!({
            "id": "fo-z",
            "form_id": "form-recovered",
            "target": {"kind": "form", "id": "form-recovered"},
            "standing": "refuted"
        });
        let fo_recovered_new = json!({
            "id": "fo-a",
            "form_id": "form-recovered",
            "target": {"kind": "form", "id": "form-recovered"},
            "standing": "proved"
        });
        let form_outcomes = BTreeMap::from([
            ("fo-1".to_string(), fo_refuted.clone()),
            ("fo-z".to_string(), fo_recovered_old.clone()),
            ("fo-a".to_string(), fo_recovered_new.clone()),
        ]);
        let make_event = |revision: u64, key: &str, value: Value| StoreEvent {
            revision,
            request_id: format!("req-{revision}"),
            operation: "problem.form_outcome".into(),
            payload: value.clone(),
            changes: vec![crate::store::StoreChange {
                kind: "form_outcome".into(),
                key: key.into(),
                value: value.clone(),
            }],
            result: value,
            digest: "0".repeat(64),
        };
        let events = vec![
            make_event(1, "fo-1", fo_refuted),
            make_event(2, "fo-z", fo_recovered_old),
            make_event(3, "fo-a", fo_recovered_new),
        ];
        let problem_values = BTreeMap::from([(
            "pv-1".to_string(),
            json!({"accounts": {"refuted_conjectures": [{"id": "ref-conj-1"}]}}),
        )]);
        let candidates = BTreeMap::from([
            (
                "cand-1".to_string(),
                json!({
                    "id": "cand-1",
                    "statement": "Replacement question.",
                    "predecessor_id": "ref-conj-1",
                    "source": {
                        "kind": "own_record",
                        "form_id": "form-refuted",
                        "refuted_predecessor_ids": ["ref-explicit", "ref-conj-1"]
                    },
                    "notes": "private note"
                }),
            ),
            (
                "cand-2".to_string(),
                json!({
                    "id": "cand-2",
                    "statement": "Independent question.",
                    "form_id": "form-recovered"
                }),
            ),
        ]);
        let v7_meta = json!({
            "area": "algebra",
            "field": "mathematics",
            "review_protocol": PROBLEM_REVIEW_PROTOCOL_V7
        });
        let v7_packet = build_blind_packet_inner(&BlindPacketInput {
            problem_meta: Some(&v7_meta),
            problem_areas: &empty,
            candidates: &candidates,
            current_statement: None,
            value_reviews: &empty,
            assignments: &empty,
            carried_imports: &empty,
            context_events: &empty,
            output_refusals: &empty,
            problem_values: &problem_values,
            problem_lineages: &empty,
            form_outcomes: &form_outcomes,
            events: &events,
            artifacts: None,
            role: "slate",
            dossier_id: Some("dos-1"),
            reviewer_id: "rev-1",
            context: &context,
        })?;
        assert_eq!(v7_packet["protocol"], json!(PROBLEM_REVIEW_PROTOCOL_V7));
        assert_eq!(
            v7_packet["review_protocol"],
            json!(PROBLEM_REVIEW_PROTOCOL_V7)
        );
        assert_eq!(
            v7_packet["first_question_contract"],
            json!(FIRST_QUESTION_CONTRACT)
        );
        assert_eq!(
            v7_packet["scientific_context"]["rubric_contracts"],
            json!(RUBRIC_CONTRACTS_V7)
        );
        let expected_refuted = json!(["form-refuted", "ref-conj-1", "ref-explicit"]);
        assert_eq!(v7_packet["refuted_predecessor_ids"], expected_refuted);
        let emitted = v7_packet
            .get("candidates")
            .and_then(Value::as_array)
            .ok_or("candidates array")?;
        let cand_one = emitted
            .iter()
            .find(|cand| cand.get("id").and_then(Value::as_str) == Some("cand-1"))
            .ok_or("missing cand-1")?;
        assert_eq!(cand_one["refuted_predecessor_ids"], expected_refuted);
        assert!(cand_one.get("source").is_none());
        assert!(cand_one.get("notes").is_none());
        let cand_two = emitted
            .iter()
            .find(|cand| cand.get("id").and_then(Value::as_str) == Some("cand-2"))
            .ok_or("missing cand-2")?;
        assert!(cand_two.get("refuted_predecessor_ids").is_none());

        let mut existing_ctx = json!({"scientific_context": {"existing_key": true}});
        stamp_problem_packet_metadata(&mut existing_ctx, &[], Some(PROBLEM_REVIEW_PROTOCOL_V7));
        assert_eq!(
            existing_ctx["scientific_context"]["existing_key"],
            json!(true)
        );
        assert_eq!(
            existing_ctx["scientific_context"]["rubric_contracts"],
            json!(RUBRIC_CONTRACTS_V7)
        );

        let mut legacy_candidates = candidates.clone();
        if let Some(cand_one_raw) = legacy_candidates
            .get_mut("cand-1")
            .and_then(Value::as_object_mut)
        {
            cand_one_raw.insert("refuted_predecessor_ids".into(), json!(["ref-top"]));
        }
        for (meta_proto, expected_proto) in [
            (PROBLEM_REVIEW_PROTOCOL_V6, PROBLEM_REVIEW_PROTOCOL_V6),
            (PROBLEM_REVIEW_PROTOCOL, PROBLEM_REVIEW_PROTOCOL),
        ] {
            let legacy_meta = json!({
                "area": "algebra",
                "field": "mathematics",
                "review_protocol": meta_proto
            });
            let legacy_packet = build_blind_packet_inner(&BlindPacketInput {
                problem_meta: Some(&legacy_meta),
                problem_areas: &empty,
                candidates: &legacy_candidates,
                current_statement: None,
                value_reviews: &empty,
                assignments: &empty,
                carried_imports: &empty,
                context_events: &empty,
                output_refusals: &empty,
                problem_values: &problem_values,
                problem_lineages: &empty,
                form_outcomes: &form_outcomes,
                events: &events,
                artifacts: None,
                role: "slate",
                dossier_id: Some("dos-1"),
                reviewer_id: "rev-1",
                context: &context,
            })?;
            assert_eq!(legacy_packet["protocol"], json!(expected_proto));
            assert!(legacy_packet.get("scientific_context").is_none());
            assert!(legacy_packet.get("refuted_predecessor_ids").is_none());
            let legacy_emitted = legacy_packet
                .get("candidates")
                .and_then(Value::as_array)
                .ok_or("legacy candidates array")?;
            for cand in legacy_emitted {
                assert!(cand.get("refuted_predecessor_ids").is_none());
                assert!(cand.get("source").is_none());
            }
        }
        Ok(())
    }
}
