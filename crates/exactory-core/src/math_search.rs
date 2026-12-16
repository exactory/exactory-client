use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::hash::BuildHasher;
use std::io;
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::Utc;
use regex::Regex;
use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use crate::CLI_VERSION_STR;
use crate::config::resolve_home_dir;
use crate::error::{CoreError, CoreResult};
use crate::fs_atomic::{
    compute_sha256_hex, ensure_private_dir, read_regular_file, read_regular_file_capped,
    write_atomic_bytes,
};
use crate::openness::OPENNESS_OUTCOMES;
use crate::review::{
    IndependenceStanding, IsolationAssuranceTier, PanelReviewerLineage, PerformerIndependence,
    assess_assignment_state, classify_panel_independence, find_review_adapter_spec,
    format_authoring_provenance_value, has_contamination_signal, is_context_evidence_verified,
    merge_authoring_provenance_lineages, normalize_actor_id, put_immutable_record,
    resolve_model_lineage, validate_authoring_provenance,
};
use crate::store::{
    ArtifactRef, ArtifactStore, ResearchStore, StoreSnapshot, compute_canonical_digest,
    encode_canonical_json, validate_sha256_hex,
};
use crate::validation::{DEFAULT_JSON_MAX_DEPTH, parse_strict_json};

pub const MOVES_PER_PASS: usize = 8;
pub const PASS_COUNT: usize = 3;
pub const MOVE_HARD_CAP: usize = 24;
pub const STALL_AFTER_CONSECUTIVE_FAILURES: usize = 3;
pub const OUTPUT_LIMIT_BYTES: u64 = 1_048_576;
const MAX_INSTRUCTION_BYTES: usize = 64 * 1024;
const MAX_NONPROGRESS_REPLANS: u64 = 3;
const MAX_STOP_COUNT: u64 = 40;
const STEP_TIMEOUT_SECS: u64 = 300;
pub const MAX_NATIVE_NESTING_DEPTH: usize = 32;
pub const STANDING_LOCAL_UNATTESTED_REVIEW: &str = "local_unattested_review";
pub const STANDING_ISOLATED_SAME_FAMILY_REVIEW: &str = "isolated_same_family_review";
const SYNTHETIC_AUDIT_ATTESTATION_PREFIX_STR: &str = "filesystem-audit:";
const REVIEW_ASSIGNMENT_ATTESTATION_PREFIX_STR: &str = "review-assignment:";
const ISOLATED_SAME_FAMILY_ATTESTATION_PREFIX_STR: &str = "isolated-same-family:";
const PROVENANCE_OPERATOR_ISOLATED_SUBAGENT_STR: &str = "operator_reported_isolated_subagent";
const MAX_HANDOFF_ARTIFACT_BYTES: u64 = 16 * 1024 * 1024;
const MAX_HANDOFF_SCRIPTS_COUNT: usize = 64;
const MAX_REVIEW_ARTIFACT_BYTES: u64 = 16 * 1024 * 1024;
pub const HANDOFF_PROOF_STATUSES: &[&str] = &[
    "proved",
    "disproved",
    "partial",
    "conditional",
    "conjecture",
];
const SEARCH_EVENT_POLICY_VERSION_V2: u64 = 2;
const RESERVED_EXTERNAL_SPEC_KEYS: &[&str] = &[
    "_verified_step_evidence",
    "_isolation_assurance_tier",
    "_independence_standing",
    "_attestation_invocation_id",
    "_axiom_check_status",
    "_standing",
    "_provenance",
    "_isolated_subagent_verified",
    "_formal_target",
    "formal_semantics",
    "formal_correspondence_standing",
    "standing",
    "independence_standing",
    "performer_independence",
    "isolation_assurance_tier",
    "attestation_invocation_id",
    "provenance",
    "isolated_subagent_verified",
];
const DELIVERY_ATTEMPT_INTEGRITY_ID: &str = "filesystem-audit:deliver-attempt";
const DELIVERY_CLOSURE_INTEGRITY_ID: &str = "filesystem-audit:deliver-closure";
const STORE_FILE_REL_PATH: &str = ".exactory/store-v2.json";
const LEAN_AXIOMS_CHECK_FILE_NAME: &str = "axioms-check.lean";
const LEAN_AXIOMS_OUTPUT_FILE_NAME: &str = "axioms-check.stdout";
pub const LEAN_FORMAL_TARGET_FILE_NAME: &str = "formal-target.json";
pub const FORMAL_CORRESPONDENCE_DIRECT: &str = "direct_formal_proposition";
pub const FORMAL_CORRESPONDENCE_REQUIRES_REVIEW: &str = "requires_correspondence_review";
pub const FORMAL_CORRESPONDENCE_REVIEW_ATTESTED: &str = "natural_language_review_attested";
const STEP_VERIFICATION_RECEIPT_FILE_NAME: &str = "verification-receipt.json";
const STEP_VERIFICATION_RUNNER_ID: &str = "exactory-math-verify";
const STEP_VERIFICATION_RECEIPT_SCHEMA_VERSION: u64 = 1;
const STEP_VERIFICATION_REGISTRY_SCHEMA_VERSION: u64 = 2;
const VERIFIED_STEPS_DIR_NAME: &str = "verified-steps";
const VERIFIER_LEDGER_DIR_NAME: &str = "verifier";
const VERIFIER_SIMULATED_SUBDIR_NAME: &str = "simulated-non-production";
const VERIFIER_STEP_LOCKS_DIR_NAME: &str = "step-locks";
const VERIFIER_KEY_FILE_NAME: &str = "verifier-key-v1.bin";
const VERIFIER_LOCK_FILE_NAME: &str = "verifier.lock";
const VERIFIER_MAC_DOMAIN_PREFIX: &[u8] = b"exactory-verifier-record-v2\0";
const VERIFIER_SIMULATED_MAC_DOMAIN_PREFIX: &[u8] = b"exactory-verifier-simulated-v2\0";
pub const STEP_VERIFIER_STANDING_PRODUCTION: &str = "production_verified";
pub const STEP_VERIFIER_STANDING_HOST_LOCAL_UNISOLATED: &str = "host_local_unisolated";
pub const STEP_VERIFIER_STANDING_SIMULATED: &str = "simulated_non_production";
const VERIFIER_ISOLATION_OS_SANDBOX: &str = "os_filesystem_sandbox";
const VERIFIER_ISOLATION_NONE: &str = "none_unisolated";
const SANDBOX_BACKEND_MACOS: &str = "macos_sandbox_exec";
const SANDBOX_BACKEND_LINUX_BWRAP: &str = "linux_bubblewrap";

pub(crate) fn compute_native_step_verification_key(
    attack_root: &str,
    objective_id: &str,
    receipt_sha256: &str,
) -> CoreResult<String> {
    compute_canonical_digest(&json!({
        "attack_root": attack_root,
        "objective_id": objective_id,
        "receipt_sha256": receipt_sha256,
    }))
}
const LEAN_NO_AXIOMS_SUFFIX_STR: &str = " does not depend on any axioms";
const LEAN_DEPENDS_ON_AXIOMS_MARKER_STR: &str = " depends on axioms:";
const LEAN_DEPENDS_ON_AXIOMS_PHRASE_STR: &str = "depends on axioms";
const CHECKPOINT_DIGEST_EXCLUDED_KEYS: &[&str] = &[
    "created_at",
    "updated_at",
    "recorded_at",
    "timestamp",
    "verification_status",
];
const ALLOWED_STEP_KINDS: &[&str] = &["lean", "certificate"];
const REVIEW_KINDS: &[&str] = &["proposal", "result", "recovery"];
const LEGACY_ADMISSION_SPEC_PAIRS: &[(&str, &str)] = &[
    ("_verified_step_evidence", "verified_step_evidence"),
    ("_isolation_assurance_tier", "isolation_assurance_tier"),
    ("_independence_standing", "independence_standing"),
    ("_attestation_invocation_id", "attestation_invocation_id"),
    ("_axiom_check_status", "axiom_check_status"),
    ("_standing", "standing"),
];
const ACCEPT_ADMISSION_FIELD_KEYS: &[&str] = &[
    "verified_step_evidence",
    "isolation_assurance_tier",
    "independence_standing",
    "performer_independence",
    "attestation_invocation_id",
    "attestation_output_digest",
    "reviewed_packet_sha256",
    "axiom_check_status",
    "formal_target",
    "formal_semantics",
    "formal_correspondence_standing",
    "formal_correspondence_attestation_digest",
    "standing",
    "provenance",
    "isolated_subagent_verified",
];
const COMPLETE_ADMISSION_FIELD_KEYS: &[&str] = &[
    "isolation_assurance_tier",
    "independence_standing",
    "performer_independence",
    "attestation_invocation_id",
    "attestation_output_digest",
    "reviewed_packet_sha256",
    "standing",
    "provenance",
    "isolated_subagent_verified",
];
const REVIEW_ADMISSION_FIELD_KEYS: &[&str] = &[
    "standing",
    "isolation_assurance_tier",
    "independence_standing",
    "performer_independence",
    "attestation_invocation_id",
    "attestation_output_digest",
    "reviewed_packet_sha256",
    "provenance",
    "isolated_subagent_verified",
];
const HANDOFF_ADMISSION_FIELD_KEYS: &[&str] =
    &["handoff_sha256", "handoff_size", "verified_scripts"];
const ATTESTED_METADATA_FIELD_KEYS: &[&str] = &[
    "isolation_assurance_tier",
    "independence_standing",
    "attestation_invocation_id",
    "attestation_output_digest",
];

pub const POLICIES: &[&str] = &["reviewed", "certificate", "lean-kernel"];
pub const STANDARD_AXIOMS: &[&str] = &["propext", "Classical.choice", "Quot.sound"];
pub const NATIVE_EVALUATION_AXIOMS: &[&str] = &[
    "Lean.trustCompiler",
    "Lean.ofReduceBool",
    "Lean.ofReduceNat",
];
pub const DISCOVERY_HOSTS: &[&str] = &["codex", "claude", "antigravity"];
pub const VERDICTS: &[&str] = &["yes", "no", "unknown"];
pub const DIRECTIONS: &[&str] = &["true", "false", "unreachable", "undecided"];
pub const MODES: &[&str] = &[
    "existence",
    "construction",
    "computation",
    "certificate",
    "undecided",
];
pub const COSTS: &[&str] = &[
    "implication",
    "effectivity",
    "constructivity",
    "bound_quality",
    "axioms",
    "object",
    "obligations",
];
pub const CATEGORIES: &[&str] = &["main", "coverage", "standalone"];
pub const RELATIONSHIPS: &[&str] = &[
    "main",
    "coverage",
    "standalone",
    "prerequisite",
    "alternative",
    "continuation",
];
pub const CHECKPOINT_KINDS: &[&str] = &["proof", "reduction", "obstruction", "hypothesis"];
pub const ACCEPTANCE_OUTCOMES: &[&str] = &["proof", "counterexample", "reduction", "obstruction"];
pub const ACCEPTANCE_CLASSIFICATIONS: &[&str] = &["analytical", "computational"];
pub const CHECK_ALLOWED_SEARCH_COMMANDS: &[&str] = &[
    "pause",
    "side-interval",
    "retreat",
    "interpret",
    "render",
    "reconcile",
    "set-aside",
    "end-objective",
    "handoff",
];
pub const UNIT_FORMS: &[&str] = &[
    "conditional-or-special-case",
    "quantitative-improvement",
    "reduction-or-equivalence",
    "barrier",
    "counterexample-or-computational-evidence",
    "new-machinery",
    "survey-or-problem-paper",
    "counterexample",
    "algorithm",
    "formalisation",
    "formal-proof-write-up",
    "full-proof",
    "second-proof",
];
const JOURNAL_MOVE_KEYS: &[&str] = &[
    "move",
    "pass",
    "walk",
    "step_cites",
    "costs_paid",
    "strategy",
    "entry",
    "trigger_features",
    "action",
    "steps",
    "output",
    "failure_signal_fired",
    "problem_changed",
    "closes",
];
const SHAPE_KEYS: &[&str] = &[
    "size",
    "structure",
    "symmetry",
    "regularity",
    "extremality",
    "parity",
    "positivity",
    "monotonicity",
    "asymptotics",
    "algebraic",
    "topological",
    "probabilistic",
    "spectral",
    "computational",
    "obstruction",
];

#[derive(Debug, Clone)]
pub enum TaskAction {
    Add(String),
    Done(u64),
    List,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepVerifyKind {
    Lean,
    Certificate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AttestationLookup<'a> {
    pub attestation_id: &'a str,
    pub reviewer_id: &'a str,
    pub role: &'a str,
    pub target_id: &'a str,
    pub objective_id: &'a str,
    pub checkpoint_sha256: &'a str,
    pub packet_sha256: &'a str,
    pub contract_digest: &'a str,
    pub require_strict_envelope: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormalCorrespondenceApproval {
    pub approved: bool,
    pub formal_target_digest: String,
    #[serde(default)]
    pub assumption_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedReviewAttestation {
    pub assignment_id: String,
    pub invocation_id: String,
    pub isolation_assurance_tier: IsolationAssuranceTier,
    pub independence_standing: IndependenceStanding,
    #[serde(default)]
    pub output_digest: Option<String>,
    #[serde(default)]
    pub output_decision: Option<String>,
    #[serde(default)]
    pub output_blocking_objections: Option<Vec<String>>,
    #[serde(default)]
    pub output_openness_outcome: Option<String>,
    #[serde(default)]
    pub output_target_id: Option<String>,
    #[serde(default)]
    pub output_packet_sha256: Option<String>,
    #[serde(default)]
    pub output_objective_id: Option<String>,
    #[serde(default)]
    pub output_contract_digest: Option<String>,
    #[serde(default)]
    pub output_reviewer_id: Option<String>,
    #[serde(default)]
    pub output_classification: Option<String>,
    #[serde(default)]
    pub output_formal_correspondence: Option<FormalCorrespondenceApproval>,
    #[serde(default)]
    pub output_is_structured_json: bool,
}

pub trait AttestationResolver: Send + Sync {
    fn resolve_review_attestation(
        &self,
        lookup: &AttestationLookup<'_>,
    ) -> CoreResult<VerifiedReviewAttestation>;
}

#[derive(Debug, Clone, Copy)]
pub struct WorkspaceAttestationResolver<'a> {
    store: &'a ResearchStore,
    pinned_snapshot: Option<&'a StoreSnapshot>,
}

impl<'a> WorkspaceAttestationResolver<'a> {
    #[must_use]
    pub fn new(store: &'a ResearchStore) -> Self {
        Self {
            store,
            pinned_snapshot: None,
        }
    }

    #[must_use]
    pub fn with_pinned_snapshot(store: &'a ResearchStore, snapshot: &'a StoreSnapshot) -> Self {
        Self {
            store,
            pinned_snapshot: Some(snapshot),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedLeanAxioms {
    pub checked_declarations: Vec<String>,
    pub axioms: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AxiomCheckStatus {
    PassedZeroAxioms,
    PassedStandard,
    NativeEvaluationOnly,
    DisallowedAxiom,
    MissingDeclarationOutput,
    FailedExecution,
}

impl AxiomCheckStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PassedZeroAxioms => "passed_zero_axioms",
            Self::PassedStandard => "passed_standard",
            Self::NativeEvaluationOnly => "native_evaluation_only",
            Self::DisallowedAxiom => "disallowed_axiom",
            Self::MissingDeclarationOutput => "missing_declaration_output",
            Self::FailedExecution => "failed_execution",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepVerificationStatus {
    Pass,
    Evidence,
    Fail,
}

impl StepVerificationStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Evidence => "evidence",
            Self::Fail => "fail",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepEvidencePointer {
    pub step_dir: String,
    pub result_sha256: String,
    pub log_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt_sha256: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedStepEvidence {
    pub entries: Vec<StepEvidencePointer>,
}

#[derive(Debug, Clone)]
pub struct SearchCommandRequest<'a> {
    pub command: &'a str,
    pub target: Option<&'a str>,
    pub spec: Value,
    pub workspace_root: Option<&'a Path>,
    pub expected_revision: Option<u64>,
    pub request_id: Option<&'a str>,
    pub is_check: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TreeEvent {
    sequence: u64,
    request_id: String,
    kind: String,
    payload: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TreeDocument {
    schema_version: u32,
    objective_id: String,
    contract: Value,
    events: Vec<TreeEvent>,
}

#[derive(Debug, Clone)]
struct ControllerState {
    objective_id: String,
    contract: Value,
    contract_digest: String,
    proof_status: String,
    execution_status: String,
    focus: String,
    nonprogress_replans: u64,
    stop_count: u64,
    next_ids: BTreeMap<String, u64>,
    obligations: BTreeMap<String, Value>,
    routes: BTreeMap<String, Value>,
    proposals: BTreeMap<String, Value>,
    reviews: BTreeMap<String, Value>,
    accounts: BTreeMap<String, Value>,
    nodes: BTreeMap<String, Value>,
    checkpoints: BTreeMap<String, Value>,
    acceptances: BTreeMap<String, Value>,
    handoffs: BTreeMap<String, Value>,
    closure: Option<Value>,
    retreats: Vec<Value>,
    dispositions: Vec<Value>,
    used_moves: u64,
    used_runs: u64,
    max_admitted_workers: u64,
    max_admitted_timeout: u64,
    historical_usage: String,
    side_interval: Option<Value>,
    revision: u64,
    max_policy_version: u64,
    review_policy_versions: BTreeMap<String, u64>,
    replayed_review_packet_digests: BTreeMap<String, String>,
    acceptance_policy_versions: BTreeMap<String, u64>,
    closure_policy_version: Option<u64>,
}

fn validate_slug(slug: &str) -> CoreResult<()> {
    static SLUG_RE: OnceLock<Result<Regex, String>> = OnceLock::new();
    let re = SLUG_RE
        .get_or_init(|| Regex::new(r"^[a-z0-9][a-z0-9_-]*$").map_err(|e| e.to_string()))
        .as_ref()
        .map_err(|e| CoreError::Validation(e.clone()))?;
    if !re.is_match(slug) {
        return Err(CoreError::Usage(format!(
            "invalid attack slug '{slug}': expected [a-z0-9][a-z0-9_-]*"
        )));
    }
    Ok(())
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

fn read_strict_json_file(path: &Path) -> CoreResult<Value> {
    let bytes = read_regular_file(path)?;
    let raw = String::from_utf8(bytes)
        .map_err(|e| CoreError::Validation(format!("{} is invalid UTF-8: {e}", path.display())))?;
    parse_strict_json(&raw, DEFAULT_JSON_MAX_DEPTH)
}

fn write_canonical_file(path: &Path, value: &Value, is_writable: bool) -> CoreResult<String> {
    let mut encoded = encode_canonical_json(value)?;
    encoded.push('\n');
    write_atomic_bytes(path, encoded.as_bytes(), is_writable)?;
    Ok(compute_sha256_hex(encoded.as_bytes()))
}

fn acquire_lock_file(lock_path: &Path) -> CoreResult<File> {
    if let Some(parent) = lock_path.parent() {
        ensure_private_dir(parent)?;
    }
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true);
    #[cfg(unix)]
    opts.mode(0o600);
    let file = opts
        .open(lock_path)
        .map_err(|e| CoreError::format_io(lock_path, e))?;
    file.lock()
        .map_err(|e| CoreError::format_io(lock_path, e))?;
    Ok(file)
}

#[must_use]
pub fn classify_lean_axioms(axioms: &[String]) -> &'static str {
    let mut has_native = false;
    for ax in axioms {
        let trimmed = ax.trim();
        if trimmed == "sorryAx" || trimmed.ends_with(".sorryAx") {
            return "fail";
        }
        if STANDARD_AXIOMS.contains(&trimmed) {
            continue;
        }
        if NATIVE_EVALUATION_AXIOMS.contains(&trimmed)
            || trimmed.contains("._native.native_decide.ax_")
        {
            has_native = true;
            continue;
        }
        return "fail";
    }
    if has_native { "evidence" } else { "pass" }
}

fn build_empty_parsed_lean_axioms() -> ParsedLeanAxioms {
    ParsedLeanAxioms {
        checked_declarations: Vec::new(),
        axioms: Vec::new(),
    }
}

fn strip_lean_declaration_name(raw: &str) -> Option<&str> {
    let interior = raw.trim().strip_prefix('\'')?.strip_suffix('\'')?;
    if interior.is_empty() || interior.chars().any(char::is_whitespace) {
        return None;
    }
    Some(interior)
}

enum PendingLeanAxioms {
    AwaitingOpenBracket(String),
    Collecting { decl: String, buffer: String },
}

fn consume_lean_axiom_bracket_fragment(
    decl: String,
    mut buffer: String,
    fragment: &str,
    checked_declarations: &mut Vec<String>,
    axioms: &mut Vec<String>,
) -> Option<Option<PendingLeanAxioms>> {
    if let Some((before_close, after_close)) = fragment.split_once(']') {
        if !after_close.trim().is_empty() || before_close.contains('[') {
            return None;
        }
        append_spaced_fragment(&mut buffer, before_close);
        let line_axioms = parse_lean_axiom_list(&buffer)?;
        checked_declarations.push(decl);
        axioms.extend(line_axioms);
        Some(None)
    } else {
        if fragment.contains('[') {
            return None;
        }
        append_spaced_fragment(&mut buffer, fragment);
        Some(Some(PendingLeanAxioms::Collecting { decl, buffer }))
    }
}

fn append_spaced_fragment(buffer: &mut String, fragment: &str) {
    let trimmed = fragment.trim();
    if trimmed.is_empty() {
        return;
    }
    if !buffer.is_empty() {
        buffer.push(' ');
    }
    buffer.push_str(trimmed);
}

fn parse_lean_axiom_list(inner: &str) -> Option<Vec<String>> {
    let trimmed = inner.trim();
    if trimmed.is_empty() || trimmed.contains('[') {
        return None;
    }
    let mut parsed = Vec::new();
    for raw_axiom in trimmed.split(',') {
        let axiom = raw_axiom.trim();
        if axiom.is_empty() {
            return None;
        }
        parsed.push(axiom.to_string());
    }
    (!parsed.is_empty()).then_some(parsed)
}

#[must_use]
pub fn parse_lean_axiom_output(standard_output: &str) -> ParsedLeanAxioms {
    let mut checked_declarations = Vec::new();
    let mut axioms = Vec::new();
    let mut pending: Option<PendingLeanAxioms> = None;
    for raw_line in standard_output.lines() {
        let line = raw_line.trim();
        match pending.take() {
            Some(PendingLeanAxioms::AwaitingOpenBracket(decl)) => {
                if line.is_empty() {
                    pending = Some(PendingLeanAxioms::AwaitingOpenBracket(decl));
                } else if let Some(after_open) = line.strip_prefix('[') {
                    let Some(next_pending) = consume_lean_axiom_bracket_fragment(
                        decl,
                        String::new(),
                        after_open,
                        &mut checked_declarations,
                        &mut axioms,
                    ) else {
                        return build_empty_parsed_lean_axioms();
                    };
                    pending = next_pending;
                } else {
                    return build_empty_parsed_lean_axioms();
                }
            }
            Some(PendingLeanAxioms::Collecting { decl, buffer }) => {
                let Some(next_pending) = consume_lean_axiom_bracket_fragment(
                    decl,
                    buffer,
                    line,
                    &mut checked_declarations,
                    &mut axioms,
                ) else {
                    return build_empty_parsed_lean_axioms();
                };
                pending = next_pending;
            }
            None => {
                if let Some(prefix) = line.strip_suffix(LEAN_NO_AXIOMS_SUFFIX_STR) {
                    if line.contains('[') || line.contains(']') {
                        return build_empty_parsed_lean_axioms();
                    }
                    let Some(decl) = strip_lean_declaration_name(prefix) else {
                        return build_empty_parsed_lean_axioms();
                    };
                    checked_declarations.push(decl.to_string());
                } else if let Some((prefix, rest)) =
                    line.split_once(LEAN_DEPENDS_ON_AXIOMS_MARKER_STR)
                {
                    let Some(decl) = strip_lean_declaration_name(prefix) else {
                        return build_empty_parsed_lean_axioms();
                    };
                    if decl.contains('[') || decl.contains(']') {
                        return build_empty_parsed_lean_axioms();
                    }
                    let trimmed_rest = rest.trim();
                    if trimmed_rest.is_empty() {
                        pending = Some(PendingLeanAxioms::AwaitingOpenBracket(decl.to_string()));
                    } else if let Some(after_open) = trimmed_rest.strip_prefix('[') {
                        let Some(next_pending) = consume_lean_axiom_bracket_fragment(
                            decl.to_string(),
                            String::new(),
                            after_open,
                            &mut checked_declarations,
                            &mut axioms,
                        ) else {
                            return build_empty_parsed_lean_axioms();
                        };
                        pending = next_pending;
                    } else {
                        return build_empty_parsed_lean_axioms();
                    }
                } else if line.contains(LEAN_DEPENDS_ON_AXIOMS_PHRASE_STR)
                    || line.contains('[')
                    || line.contains(']')
                {
                    return build_empty_parsed_lean_axioms();
                }
            }
        }
    }
    if pending.is_some() {
        return build_empty_parsed_lean_axioms();
    }
    ParsedLeanAxioms {
        checked_declarations,
        axioms,
    }
}

fn has_lean_stderr_error(stderr: &[u8]) -> bool {
    let text = String::from_utf8_lossy(stderr);
    text.lines().any(|raw_line| {
        let line = raw_line.trim();
        !line.is_empty() && (line.starts_with("error:") || line.contains(": error:"))
    })
}

#[must_use]
pub fn classify_lean_verification(
    exit_code: i32,
    parsed: &ParsedLeanAxioms,
) -> (StepVerificationStatus, AxiomCheckStatus) {
    if exit_code != 0 {
        (
            StepVerificationStatus::Fail,
            AxiomCheckStatus::FailedExecution,
        )
    } else if parsed.checked_declarations.is_empty() {
        (
            StepVerificationStatus::Fail,
            AxiomCheckStatus::MissingDeclarationOutput,
        )
    } else if parsed.axioms.is_empty() {
        (
            StepVerificationStatus::Pass,
            AxiomCheckStatus::PassedZeroAxioms,
        )
    } else {
        match classify_lean_axioms(&parsed.axioms) {
            "pass" => (
                StepVerificationStatus::Pass,
                AxiomCheckStatus::PassedStandard,
            ),
            "evidence" => (
                StepVerificationStatus::Evidence,
                AxiomCheckStatus::NativeEvaluationOnly,
            ),
            _ => (
                StepVerificationStatus::Fail,
                AxiomCheckStatus::DisallowedAxiom,
            ),
        }
    }
}

pub fn compute_checkpoint_canonical_digest(checkpoint: &Value) -> CoreResult<String> {
    let mut normalized = checkpoint.clone();
    if let Some(obj) = normalized.as_object_mut() {
        for key in CHECKPOINT_DIGEST_EXCLUDED_KEYS {
            obj.remove(*key);
        }
    }
    compute_canonical_digest(&normalized)
}

#[must_use]
pub fn resolve_parent_research_store_root(
    start: &Path,
    explicit_workspace: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(ws) = explicit_workspace {
        if ws.as_os_str().is_empty() || ws.to_str().is_some_and(|s| s.trim().is_empty()) {
            return None;
        }
        return ws
            .join(STORE_FILE_REL_PATH)
            .is_file()
            .then(|| ws.to_path_buf());
    }
    let anchor = if start.is_absolute() {
        start.to_path_buf()
    } else {
        std::env::current_dir().map_or_else(|_| start.to_path_buf(), |cwd| cwd.join(start))
    };
    anchor
        .ancestors()
        .find(|dir| dir.join(STORE_FILE_REL_PATH).is_file())
        .map(Path::to_path_buf)
}

const fn format_isolation_assurance_tier(tier: IsolationAssuranceTier) -> &'static str {
    match tier {
        IsolationAssuranceTier::ObservedRuntimeRollout => "observed_runtime_rollout",
        IsolationAssuranceTier::HarnessConstructedHttpWire => "harness_constructed_http_wire",
        IsolationAssuranceTier::CliFlagsAndCanaryOnly => "cli_flags_and_canary_only",
    }
}

const fn resolve_isolation_tier_severity(tier: IsolationAssuranceTier) -> u8 {
    match tier {
        IsolationAssuranceTier::ObservedRuntimeRollout => 0,
        IsolationAssuranceTier::HarnessConstructedHttpWire => 1,
        IsolationAssuranceTier::CliFlagsAndCanaryOnly => 2,
    }
}

const fn resolve_independence_standing_severity(standing: IndependenceStanding) -> u8 {
    match standing {
        IndependenceStanding::CrossFamilyAttested => 0,
        IndependenceStanding::SingleFamilyDegraded => 1,
        IndependenceStanding::UnknownIsolation => 2,
        IndependenceStanding::Bypassed => 3,
        IndependenceStanding::Contaminated => 4,
    }
}

fn verify_checkpoint_binding(
    container: &Value,
    pointers: &[&str],
    expected_sha: &str,
    assignment_id: &str,
    source_label: &str,
) -> CoreResult<bool> {
    let mut has_binding = false;
    for ptr in pointers {
        if let Some(val) = container.pointer(ptr)
            && !val.is_null()
        {
            let recorded_sha = val.as_str().ok_or_else(|| {
                CoreError::Validation(format!(
                    "attestation_checkpoint_mismatch: {source_label} for review_assignment '{assignment_id}' has non-string checkpoint_sha256"
                ))
            })?;
            if recorded_sha != expected_sha {
                return Err(CoreError::Validation(format!(
                    "attestation_checkpoint_mismatch: {source_label} for review_assignment '{assignment_id}' binds checkpoint '{recorded_sha}', expected '{expected_sha}'"
                )));
            }
            has_binding = true;
        }
    }
    Ok(has_binding)
}

fn ensure_no_checkpoint_binding(
    container: &Value,
    pointers: &[&str],
    assignment_id: &str,
    source_label: &str,
) -> CoreResult<()> {
    for ptr in pointers {
        if let Some(val) = container.pointer(ptr)
            && !val.is_null()
            && val.as_str().is_none_or(|s| !s.trim().is_empty())
        {
            return Err(CoreError::Validation(format!(
                "attestation_target_mismatch: {source_label} for review_assignment '{assignment_id}' binds checkpoint_sha256 and cannot attest a non-checkpoint target"
            )));
        }
    }
    Ok(())
}

fn verify_optional_digest_binding(
    container: &Value,
    pointers: &[&str],
    expected_value: &str,
    field_name: &str,
    assignment_id: &str,
    source_label: &str,
) -> CoreResult<bool> {
    let mut matched = false;
    for ptr in pointers {
        if let Some(val) = container.pointer(ptr)
            && !val.is_null()
        {
            let recorded = val.as_str().ok_or_else(|| {
                CoreError::Validation(format!(
                    "attestation_{field_name}_mismatch: {source_label} for review_assignment '{assignment_id}' has non-string {field_name}"
                ))
            })?;
            if !expected_value.is_empty() && recorded != expected_value {
                return Err(CoreError::Validation(format!(
                    "attestation_{field_name}_mismatch: {source_label} for review_assignment '{assignment_id}' binds {field_name} '{recorded}', expected '{expected_value}'"
                )));
            }
            if !expected_value.is_empty() {
                matched = true;
            }
        }
    }
    Ok(matched)
}

fn verify_non_checkpoint_target_binding(
    container: &Value,
    expected_target_id: &str,
    expected_objective_id: &str,
    assignment_id: &str,
    source_label: &str,
) -> CoreResult<bool> {
    let is_objective_target =
        !expected_objective_id.is_empty() && expected_target_id == expected_objective_id;
    let mut has_binding = false;
    for ptr in [
        "/context/target_id",
        "/review_subject/target_id",
        "/target_id",
    ] {
        if let Some(val) = container.pointer(ptr)
            && !val.is_null()
        {
            let recorded_target = val.as_str().ok_or_else(|| {
                CoreError::Validation(format!(
                    "attestation_target_mismatch: {source_label} for review_assignment '{assignment_id}' has non-string target_id"
                ))
            })?;
            if expected_target_id.is_empty() || recorded_target != expected_target_id {
                return Err(CoreError::Validation(format!(
                    "attestation_target_mismatch: {source_label} for review_assignment '{assignment_id}' binds target_id '{recorded_target}', expected '{expected_target_id}'"
                )));
            }
            has_binding = true;
        }
    }
    for ptr in [
        "/context/objective_id",
        "/review_subject/objective_id",
        "/objective_id",
    ] {
        if let Some(val) = container.pointer(ptr)
            && !val.is_null()
        {
            let recorded_objective = val.as_str().ok_or_else(|| {
                CoreError::Validation(format!(
                    "attestation_target_mismatch: {source_label} for review_assignment '{assignment_id}' has non-string objective_id"
                ))
            })?;
            if expected_objective_id.is_empty() || recorded_objective != expected_objective_id {
                return Err(CoreError::Validation(format!(
                    "attestation_target_mismatch: {source_label} for review_assignment '{assignment_id}' binds objective_id '{recorded_objective}', expected '{expected_objective_id}'"
                )));
            }
            if is_objective_target {
                has_binding = true;
            }
        }
    }
    Ok(has_binding)
}

fn read_verified_assignment_packet(
    artifacts: &ArtifactStore,
    assignment: &Value,
    assignment_id: &str,
) -> CoreResult<Option<Value>> {
    let Some(packet_val) = assignment.get("packet").filter(|val| !val.is_null()) else {
        return Ok(None);
    };
    let packet_ref = serde_json::from_value::<ArtifactRef>(packet_val.clone()).map_err(|err| {
        CoreError::Validation(format!(
            "attestation_packet_invalid: review_assignment '{assignment_id}' has invalid packet reference: {err}"
        ))
    })?;
    let packet_bytes = artifacts.read_verified(&packet_ref).map_err(|err| {
        CoreError::Validation(format!(
            "attestation_packet_invalid: review_assignment '{assignment_id}' packet verification failed: {err}"
        ))
    })?;
    let packet_text = String::from_utf8(packet_bytes).map_err(|err| {
        CoreError::Validation(format!(
            "attestation_packet_invalid: review_assignment '{assignment_id}' packet is invalid UTF-8: {err}"
        ))
    })?;
    let parsed = parse_strict_json(&packet_text, DEFAULT_JSON_MAX_DEPTH).map_err(|err| {
        CoreError::Validation(format!(
            "attestation_packet_invalid: review_assignment '{assignment_id}' packet is invalid JSON: {err}"
        ))
    })?;
    Ok(Some(parsed))
}

pub(crate) fn resolve_review_attestation_in_snapshot(
    snap: &StoreSnapshot,
    artifacts: &ArtifactStore,
    lookup: &AttestationLookup<'_>,
) -> CoreResult<VerifiedReviewAttestation> {
    let raw_att_id = lookup.attestation_id.trim();
    if raw_att_id.is_empty() {
        return Err(CoreError::Validation(
            "attestation_invalid: attestation_id must not be empty".into(),
        ));
    }
    if raw_att_id.starts_with(SYNTHETIC_AUDIT_ATTESTATION_PREFIX_STR) {
        return Err(CoreError::Validation(
            "attestation_invalid: synthetic filesystem-audit attestation_id is forbidden".into(),
        ));
    }
    let assignment_id = raw_att_id
        .strip_prefix(REVIEW_ASSIGNMENT_ATTESTATION_PREFIX_STR)
        .filter(|id| !id.is_empty() && *id == id.trim())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "attestation_invalid: attestation_id '{raw_att_id}' must start with '{REVIEW_ASSIGNMENT_ATTESTATION_PREFIX_STR}' followed by an assignment id"
            ))
        })?;

    let assignment = snap
        .get_record("review_assignment", assignment_id)
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "attestation_not_found: unknown review_assignment '{assignment_id}'"
            ))
        })?;

    let recorded_reviewer = assignment
        .get("reviewer_id")
        .and_then(Value::as_str)
        .map(normalize_actor_id)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "attestation_reviewer_mismatch: review_assignment '{assignment_id}' lacks reviewer_id"
            ))
        })?;
    let expected_reviewer = normalize_actor_id(lookup.reviewer_id);
    if expected_reviewer.is_empty() || recorded_reviewer != expected_reviewer {
        return Err(CoreError::Validation(format!(
            "attestation_reviewer_mismatch: review_assignment '{assignment_id}' belongs to '{recorded_reviewer}', expected '{expected_reviewer}'"
        )));
    }

    let recorded_role = assignment.get("role").and_then(Value::as_str).unwrap_or("");
    let is_role_match = match lookup.role {
        "result" => matches!(recorded_role, "result" | "native_math"),
        // review::REVIEW_ROLES omits proposal and recovery, so native_math assignments cover those controller review kinds.
        "proposal" | "recovery" => recorded_role == "native_math" || recorded_role == lookup.role,
        other => recorded_role == other,
    };
    if !is_role_match {
        return Err(CoreError::Validation(format!(
            "attestation_role_mismatch: review_assignment '{assignment_id}' has role '{recorded_role}', expected '{}'",
            lookup.role
        )));
    }

    let packet_json = read_verified_assignment_packet(artifacts, assignment, assignment_id)?;
    if lookup.require_strict_envelope {
        // Strict semantic subject verification (P0-5): require verified CAS blind packet containing
        // full canonical `native_packet` whose recomputed digest and semantic identity match lookup.
        let parsed_packet = packet_json.as_ref().ok_or_else(|| {
                CoreError::Validation(format!(
                    "attestation_packet_missing: strict review_assignment '{assignment_id}' requires a verified CAS blind packet"
                ))
            })?;
        let native_packet = parsed_packet
                .pointer("/review_subject/native_packet")
                .or_else(|| parsed_packet.get("native_packet"))
                .filter(|v| v.is_object())
                .ok_or_else(|| {
                    CoreError::Validation(format!(
                        "attestation_subject_missing: review_assignment '{assignment_id}' blind packet is missing full canonical 'native_packet' subject"
                    ))
                })?;
        let actual_subject_digest = compute_canonical_digest(native_packet)?;
        let is_checkpoint_pkt = native_packet
            .get("id")
            .and_then(Value::as_str)
            .is_some_and(|s| s.trim().starts_with("checkpoint-"))
            && native_packet.get("kind").is_some_and(Value::is_string)
            && native_packet.get("claim").is_some_and(Value::is_object);
        if !lookup.checkpoint_sha256.is_empty() {
            if !is_checkpoint_pkt {
                return Err(CoreError::Validation(format!(
                    "attestation_subject_mismatch: review_assignment '{assignment_id}' native_packet is not a checkpoint subject"
                )));
            }
            let pkt_ckpt_id = native_packet
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if !lookup.target_id.is_empty() && pkt_ckpt_id != lookup.target_id.trim() {
                return Err(CoreError::Validation(format!(
                    "attestation_target_mismatch: review_assignment '{assignment_id}' native_packet checkpoint id '{pkt_ckpt_id}' does not match expected '{}'",
                    lookup.target_id
                )));
            }
            if actual_subject_digest != lookup.checkpoint_sha256 {
                return Err(CoreError::Validation(format!(
                    "attestation_checkpoint_mismatch: review_assignment '{assignment_id}' native_packet digest '{actual_subject_digest}' does not match expected checkpoint '{}'",
                    lookup.checkpoint_sha256
                )));
            }
            // Bind enclosing objective and contract via versioned subject_envelope on strict checkpoints (P1-D).
            let env = parsed_packet
                    .pointer("/review_subject/subject_envelope")
                    .and_then(Value::as_object)
                    .ok_or_else(|| {
                        CoreError::Validation(format!(
                            "attestation_envelope_missing: strict checkpoint review_assignment '{assignment_id}' blind packet is missing versioned review_subject.subject_envelope"
                        ))
                    })?;
            if env.get("schema_version").and_then(Value::as_u64) != Some(2) {
                return Err(CoreError::Validation(format!(
                    "attestation_envelope_invalid: review_assignment '{assignment_id}' subject_envelope schema_version must be 2"
                )));
            }
            let env_obj_id = env
                    .get("objective_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        CoreError::Validation(format!(
                            "attestation_objective_missing: review_assignment '{assignment_id}' checkpoint subject_envelope is missing objective_id"
                        ))
                    })?;
            if !lookup.objective_id.is_empty() && env_obj_id != lookup.objective_id.trim() {
                return Err(CoreError::Validation(format!(
                    "attestation_objective_mismatch: review_assignment '{assignment_id}' checkpoint subject_envelope objective_id '{env_obj_id}' does not match expected '{}'",
                    lookup.objective_id
                )));
            }
            let env_contract = env
                    .get("contract_digest")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        CoreError::Validation(format!(
                            "attestation_contract_missing: review_assignment '{assignment_id}' checkpoint subject_envelope is missing contract_digest"
                        ))
                    })?;
            if !lookup.contract_digest.is_empty() && env_contract != lookup.contract_digest.trim() {
                return Err(CoreError::Validation(format!(
                    "attestation_contract_mismatch: review_assignment '{assignment_id}' checkpoint subject_envelope contract_digest '{env_contract}' does not match expected '{}'",
                    lookup.contract_digest
                )));
            }
            let env_target = env
                .get("target_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if !lookup.target_id.is_empty() && env_target != lookup.target_id.trim() {
                return Err(CoreError::Validation(format!(
                    "attestation_target_mismatch: review_assignment '{assignment_id}' checkpoint subject_envelope target_id '{env_target}' does not match expected '{}'",
                    lookup.target_id
                )));
            }
            let env_ckpt = env
                .get("checkpoint_sha256")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if env_ckpt != lookup.checkpoint_sha256 {
                return Err(CoreError::Validation(format!(
                    "attestation_checkpoint_mismatch: review_assignment '{assignment_id}' checkpoint subject_envelope checkpoint_sha256 '{env_ckpt}' does not match expected '{}'",
                    lookup.checkpoint_sha256
                )));
            }
            // Enforce full digest-alias agreement across subject_envelope.packet_sha256,
            // subject_envelope.checkpoint_sha256, and review_subject.packet_sha256 (P2-1).
            let env_pkt = env
                .get("packet_sha256")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    CoreError::Validation(format!(
                        "attestation_envelope_invalid: review_assignment '{assignment_id}' checkpoint subject_envelope is missing packet_sha256"
                    ))
                })?;
            if env_pkt != lookup.checkpoint_sha256
                || (!lookup.packet_sha256.is_empty() && env_pkt != lookup.packet_sha256)
            {
                return Err(CoreError::Validation(format!(
                    "attestation_packet_mismatch: review_assignment '{assignment_id}' checkpoint subject_envelope packet_sha256 '{env_pkt}' disagrees with checkpoint '{}'",
                    lookup.checkpoint_sha256
                )));
            }
            let subj_pkt = parsed_packet
                .pointer("/review_subject/packet_sha256")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    CoreError::Validation(format!(
                        "attestation_packet_missing: review_assignment '{assignment_id}' checkpoint review_subject is missing packet_sha256"
                    ))
                })?;
            if subj_pkt != lookup.checkpoint_sha256
                || (!lookup.packet_sha256.is_empty() && subj_pkt != lookup.packet_sha256)
            {
                return Err(CoreError::Validation(format!(
                    "attestation_packet_mismatch: review_assignment '{assignment_id}' review_subject.packet_sha256 '{subj_pkt}' disagrees with checkpoint '{}'",
                    lookup.checkpoint_sha256
                )));
            }
            if !lookup.target_id.is_empty()
                && let Some(subj_target_val) = parsed_packet.pointer("/review_subject/target_id")
            {
                let subj_target = subj_target_val.as_str().map(str::trim).unwrap_or("");
                if subj_target != lookup.target_id.trim() {
                    return Err(CoreError::Validation(format!(
                        "attestation_target_mismatch: review_assignment '{assignment_id}' review_subject.target_id '{subj_target}' does not match expected '{}'",
                        lookup.target_id
                    )));
                }
            }
            let subj_obj_id = parsed_packet
                .pointer("/review_subject/objective_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if !lookup.objective_id.is_empty() && subj_obj_id != lookup.objective_id.trim() {
                return Err(CoreError::Validation(format!(
                    "attestation_objective_mismatch: review_assignment '{assignment_id}' review_subject.objective_id '{subj_obj_id}' does not match expected '{}'",
                    lookup.objective_id
                )));
            }
            let subj_contract = parsed_packet
                .pointer("/review_subject/contract_digest")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if !lookup.contract_digest.is_empty() && subj_contract != lookup.contract_digest.trim()
            {
                return Err(CoreError::Validation(format!(
                    "attestation_contract_mismatch: review_assignment '{assignment_id}' review_subject.contract_digest '{subj_contract}' does not match expected '{}'",
                    lookup.contract_digest
                )));
            }
        } else {
            let is_closure_pkt = native_packet.get("kind").and_then(Value::as_str)
                == Some("objective_closure_candidate");
            let pkt_target = if is_closure_pkt {
                native_packet.get("objective_id").and_then(Value::as_str)
            } else {
                native_packet.get("target_id").and_then(Value::as_str)
            }
            .map(str::trim)
            .unwrap_or("");
            if pkt_target != lookup.target_id.trim() {
                return Err(CoreError::Validation(format!(
                    "attestation_target_mismatch: review_assignment '{assignment_id}' native_packet target '{pkt_target}' does not match expected '{}'",
                    lookup.target_id
                )));
            }
            let pkt_obj_id = native_packet
                .get("objective_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if !lookup.objective_id.is_empty() && pkt_obj_id != lookup.objective_id.trim() {
                return Err(CoreError::Validation(format!(
                    "attestation_objective_mismatch: review_assignment '{assignment_id}' native_packet objective_id '{pkt_obj_id}' does not match expected '{}'",
                    lookup.objective_id
                )));
            }
            let pkt_contract = native_packet
                .get("contract_digest")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if !lookup.contract_digest.is_empty() && pkt_contract != lookup.contract_digest.trim() {
                return Err(CoreError::Validation(format!(
                    "attestation_contract_mismatch: review_assignment '{assignment_id}' native_packet contract_digest '{pkt_contract}' does not match expected '{}'",
                    lookup.contract_digest
                )));
            }
            if !lookup.packet_sha256.is_empty() && actual_subject_digest != lookup.packet_sha256 {
                return Err(CoreError::Validation(format!(
                    "attestation_packet_mismatch: review_assignment '{assignment_id}' native_packet digest '{actual_subject_digest}' does not match expected '{}'",
                    lookup.packet_sha256
                )));
            }
            if let Some(subj_pkt_val) = parsed_packet.pointer("/review_subject/packet_sha256") {
                let subj_pkt = subj_pkt_val.as_str().map(str::trim).unwrap_or("");
                if subj_pkt != actual_subject_digest {
                    return Err(CoreError::Validation(format!(
                        "attestation_packet_mismatch: review_assignment '{assignment_id}' review_subject.packet_sha256 '{subj_pkt}' disagrees with native_packet '{actual_subject_digest}'"
                    )));
                }
            }
            if !lookup.objective_id.is_empty()
                && let Some(subj_obj_val) = parsed_packet.pointer("/review_subject/objective_id")
            {
                let subj_obj = subj_obj_val.as_str().map(str::trim).unwrap_or("");
                if subj_obj != lookup.objective_id.trim() {
                    return Err(CoreError::Validation(format!(
                        "attestation_objective_mismatch: review_assignment '{assignment_id}' review_subject.objective_id '{subj_obj}' does not match expected '{}'",
                        lookup.objective_id
                    )));
                }
            }
            if !lookup.contract_digest.is_empty()
                && let Some(subj_cd_val) = parsed_packet.pointer("/review_subject/contract_digest")
            {
                let subj_cd = subj_cd_val.as_str().map(str::trim).unwrap_or("");
                if subj_cd != lookup.contract_digest.trim() {
                    return Err(CoreError::Validation(format!(
                        "attestation_contract_mismatch: review_assignment '{assignment_id}' review_subject.contract_digest '{subj_cd}' does not match expected '{}'",
                        lookup.contract_digest
                    )));
                }
            }
            if let Some(subj_target_val) = parsed_packet.pointer("/review_subject/target_id") {
                let subj_target = subj_target_val.as_str().map(str::trim).unwrap_or("");
                if subj_target != lookup.target_id.trim() {
                    return Err(CoreError::Validation(format!(
                        "attestation_target_mismatch: review_assignment '{assignment_id}' review_subject.target_id '{subj_target}' does not match expected '{}'",
                        lookup.target_id
                    )));
                }
            }
            let env = match parsed_packet.pointer("/review_subject/subject_envelope") {
                None | Some(Value::Null) => {
                    return Err(CoreError::Validation(format!(
                        "attestation_envelope_missing: strict review_assignment '{assignment_id}' blind packet is missing versioned review_subject.subject_envelope"
                    )));
                }
                Some(Value::Object(obj)) => obj,
                Some(_) => {
                    return Err(CoreError::Validation(format!(
                        "attestation_envelope_invalid: strict review_assignment '{assignment_id}' review_subject.subject_envelope must be a JSON object"
                    )));
                }
            };
            if env.get("schema_version").and_then(Value::as_u64) != Some(2) {
                return Err(CoreError::Validation(format!(
                    "attestation_envelope_invalid: review_assignment '{assignment_id}' subject_envelope schema_version must be 2"
                )));
            }
            let env_pkt = env
                .get("packet_sha256")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    CoreError::Validation(format!(
                        "attestation_envelope_invalid: review_assignment '{assignment_id}' subject_envelope is missing packet_sha256"
                    ))
                })?;
            if env_pkt != actual_subject_digest {
                return Err(CoreError::Validation(format!(
                    "attestation_packet_mismatch: review_assignment '{assignment_id}' subject_envelope packet_sha256 '{env_pkt}' disagrees with native_packet '{actual_subject_digest}'"
                )));
            }
            if !lookup.objective_id.is_empty()
                && env
                    .get("objective_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    != Some(lookup.objective_id.trim())
            {
                return Err(CoreError::Validation(format!(
                    "attestation_objective_mismatch: review_assignment '{assignment_id}' subject_envelope objective_id disagrees with expected '{}'",
                    lookup.objective_id
                )));
            }
            if !lookup.contract_digest.is_empty()
                && env
                    .get("contract_digest")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    != Some(lookup.contract_digest.trim())
            {
                return Err(CoreError::Validation(format!(
                    "attestation_contract_mismatch: review_assignment '{assignment_id}' subject_envelope contract_digest disagrees with expected '{}'",
                    lookup.contract_digest
                )));
            }
            if env.get("target_id").and_then(Value::as_str).map(str::trim)
                != Some(lookup.target_id.trim())
            {
                return Err(CoreError::Validation(format!(
                    "attestation_target_mismatch: review_assignment '{assignment_id}' subject_envelope target_id disagrees with expected '{}'",
                    lookup.target_id
                )));
            }
        }
    }
    if !lookup.checkpoint_sha256.is_empty() {
        let has_assignment_binding = verify_checkpoint_binding(
            assignment,
            &["/context/checkpoint_sha256", "/checkpoint_sha256"],
            lookup.checkpoint_sha256,
            assignment_id,
            "assignment",
        )?;
        let has_packet_binding = match packet_json.as_ref() {
            Some(parsed_packet) => verify_checkpoint_binding(
                parsed_packet,
                &[
                    "/checkpoint_sha256",
                    "/review_subject/checkpoint_sha256",
                    "/context/checkpoint_sha256",
                ],
                lookup.checkpoint_sha256,
                assignment_id,
                "packet",
            )?,
            None => false,
        };
        if (!has_assignment_binding && !has_packet_binding)
            || (lookup.require_strict_envelope && packet_json.is_some() && !has_packet_binding)
        {
            return Err(CoreError::Validation(format!(
                "attestation_checkpoint_missing: review_assignment '{assignment_id}' lacks matching checkpoint_sha256 binding in blind packet"
            )));
        }
    } else {
        ensure_no_checkpoint_binding(
            assignment,
            &["/context/checkpoint_sha256", "/checkpoint_sha256"],
            assignment_id,
            "assignment",
        )?;
        if let Some(parsed_packet) = packet_json.as_ref() {
            ensure_no_checkpoint_binding(
                parsed_packet,
                &[
                    "/checkpoint_sha256",
                    "/review_subject/checkpoint_sha256",
                    "/review_subject/subject_envelope/checkpoint_sha256",
                    "/context/checkpoint_sha256",
                ],
                assignment_id,
                "packet",
            )?;
        }
        let expected_target = lookup.target_id.trim();
        let expected_objective = lookup.objective_id.trim();
        let has_assignment_target = verify_non_checkpoint_target_binding(
            assignment,
            expected_target,
            expected_objective,
            assignment_id,
            "assignment",
        )?;
        let has_packet_target = match packet_json.as_ref() {
            Some(parsed_packet) => verify_non_checkpoint_target_binding(
                parsed_packet,
                expected_target,
                expected_objective,
                assignment_id,
                "packet",
            )?,
            None => false,
        };
        if (!has_assignment_target && !has_packet_target)
            || (lookup.require_strict_envelope && packet_json.is_some() && !has_packet_target)
        {
            return Err(CoreError::Validation(format!(
                "attestation_target_missing: review_assignment '{assignment_id}' lacks matching target_id '{expected_target}' binding in blind packet"
            )));
        }
        if lookup.require_strict_envelope && !lookup.packet_sha256.is_empty() {
            let has_asg_pkt = verify_optional_digest_binding(
                assignment,
                &[
                    "/context/packet_sha256",
                    "/context/blind_packet_sha256",
                    "/packet_sha256",
                ],
                lookup.packet_sha256,
                "packet",
                assignment_id,
                "assignment",
            )?;
            let has_pkt_pkt = match packet_json.as_ref() {
                Some(parsed_packet) => verify_optional_digest_binding(
                    parsed_packet,
                    &[
                        "/packet_sha256",
                        "/blind_packet_sha256",
                        "/review_subject/packet_sha256",
                        "/review_subject/blind_packet_sha256",
                        "/context/packet_sha256",
                    ],
                    lookup.packet_sha256,
                    "packet",
                    assignment_id,
                    "packet",
                )?,
                None => false,
            };
            if lookup.require_strict_envelope
                && ((!has_asg_pkt && !has_pkt_pkt) || (packet_json.is_some() && !has_pkt_pkt))
            {
                return Err(CoreError::Validation(format!(
                    "attestation_packet_missing: review_assignment '{assignment_id}' lacks immutable packet_sha256 binding for target '{expected_target}' in blind packet"
                )));
            }
        }
    }
    if !lookup.contract_digest.is_empty() {
        let _ = verify_optional_digest_binding(
            assignment,
            &["/context/contract_digest", "/contract_digest"],
            lookup.contract_digest,
            "contract",
            assignment_id,
            "assignment",
        )?;
        if let Some(parsed_packet) = packet_json.as_ref() {
            let _ = verify_optional_digest_binding(
                parsed_packet,
                &[
                    "/contract_digest",
                    "/review_subject/contract_digest",
                    "/context/contract_digest",
                ],
                lookup.contract_digest,
                "contract",
                assignment_id,
                "packet",
            )?;
        }
    }

    let route_id = assignment
        .get("route_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "attestation_route_missing: review_assignment '{assignment_id}' lacks route_id"
            ))
        })?;
    let route = snap.get_record("review_route", route_id).ok_or_else(|| {
        CoreError::Validation(format!(
            "attestation_route_missing: unknown review_route '{route_id}'"
        ))
    })?;
    let adapter = route
        .get("adapter")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "attestation_route_missing: review_route '{route_id}' lacks adapter"
            ))
        })?;
    let model = route
        .get("model")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "attestation_route_missing: review_route '{route_id}' lacks model"
            ))
        })?;
    let endpoint = route.get("endpoint").and_then(Value::as_str);

    let probes = snap.list_kind("review_route_probe");
    let is_probe_contaminated = probes.values().any(|probe| {
        probe.get("route_id").and_then(Value::as_str) == Some(route_id)
            && has_contamination_signal(probe)
    });
    if is_probe_contaminated {
        return Err(CoreError::Validation(format!(
            "attestation_contaminated: review_route '{route_id}' has a contaminated probe"
        )));
    }

    for (record_kind, label) in [
        ("review_attempt", "attempt"),
        ("review_output_correction", "output correction"),
    ] {
        let records = snap.list_kind(record_kind);
        let is_contaminated = records.values().any(|record| {
            record.get("assignment_id").and_then(Value::as_str) == Some(assignment_id)
                && has_contamination_signal(record)
        });
        if is_contaminated {
            return Err(CoreError::Validation(format!(
                "attestation_contaminated: review_assignment '{assignment_id}' has a contaminated {label}"
            )));
        }
    }

    let assignment_state = assess_assignment_state(snap, assignment_id)?;
    let obligations: Vec<&str> = assignment_state
        .get("obligations")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    if assignment_state.get("ready").and_then(Value::as_bool) != Some(true)
        || !obligations.is_empty()
    {
        let prefix = if obligations.contains(&"assignment_contaminated") {
            "attestation_contaminated"
        } else if obligations.contains(&"route_unverified") {
            "attestation_route_unverified"
        } else {
            "attestation_not_ready"
        };
        return Err(CoreError::Validation(format!(
            "{prefix}: review_assignment '{assignment_id}' has unresolved obligations: {}",
            obligations.join(", ")
        )));
    }

    let context_status = assignment_state
        .pointer("/route_state/context_status")
        .and_then(Value::as_str)
        .unwrap_or("unverified");
    if context_status != "verified_for_route" {
        return Err(CoreError::Validation(format!(
            "attestation_route_unverified: review_route '{route_id}' has context_status '{context_status}'"
        )));
    }
    let expected_route_digest = assignment_state
        .pointer("/route_state/route_digest")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "attestation_route_missing: review_route '{route_id}' lacks route_digest"
            ))
        })?;
    if assignment.get("route_digest").and_then(Value::as_str) != Some(expected_route_digest) {
        return Err(CoreError::Validation(format!(
            "attestation_route_mismatch: review_assignment '{assignment_id}' route_digest does not match route '{route_id}'"
        )));
    }

    let selected_attempt_id = assignment_state
            .get("attempt_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "attestation_attempt_missing: review_assignment '{assignment_id}' has no selected completed attempt"
                ))
            })?;
    let completed_attempt = snap
            .get_record("review_attempt", selected_attempt_id)
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "attestation_attempt_missing: selected attempt '{selected_attempt_id}' for review_assignment '{assignment_id}' is not a review_attempt"
                ))
            })?;
    if completed_attempt
        .get("assignment_id")
        .and_then(Value::as_str)
        != Some(assignment_id)
        || completed_attempt.get("origin").and_then(Value::as_str) != Some("instrumented")
        || completed_attempt.get("status").and_then(Value::as_str) != Some("completed")
    {
        return Err(CoreError::Validation(format!(
            "attestation_attempt_missing: selected attempt '{selected_attempt_id}' for review_assignment '{assignment_id}' is not a completed instrumented attempt"
        )));
    }
    if completed_attempt.get("route_id").and_then(Value::as_str) != Some(route_id) {
        return Err(CoreError::Validation(format!(
            "attestation_route_mismatch: review_attempt '{selected_attempt_id}' route_id does not match expected route '{route_id}'"
        )));
    }
    if !is_context_evidence_verified(completed_attempt, Some(adapter), false) {
        return Err(CoreError::Validation(format!(
            "attestation_unverified_context: review_attempt '{selected_attempt_id}' for review_assignment '{assignment_id}' failed context verification"
        )));
    }

    let invocation_id = completed_attempt
        .get("invocation_id")
        .and_then(Value::as_str)
        .or_else(|| completed_attempt.get("id").and_then(Value::as_str))
        .filter(|s| !s.is_empty())
        .unwrap_or(selected_attempt_id)
        .to_string();
    let isolation_assurance_tier = match completed_attempt
            .pointer("/context_evidence/isolation_assurance_tier")
            .filter(|val| !val.is_null())
        {
            Some(tier_val) => serde_json::from_value::<IsolationAssuranceTier>(tier_val.clone())
                .map_err(|err| {
                    CoreError::Validation(format!(
                        "attestation_invalid_assurance_tier: review_attempt '{invocation_id}' has invalid isolation_assurance_tier: {err}"
                    ))
                })?,
            None => find_review_adapter_spec(adapter)
                .map(|spec| spec.assurance_tier)
                .ok_or_else(|| {
                    CoreError::Validation(format!(
                        "attestation_unknown_adapter: review adapter '{adapter}' has no declared isolation assurance tier"
                    ))
                })?,
        };

    let parsed_output =
        read_and_parse_attempt_output(artifacts, completed_attempt, &invocation_id)?;

    let lineage = resolve_model_lineage(adapter, model, endpoint);
    let panel = classify_panel_independence(
        &[PanelReviewerLineage {
            reviewer_id: lookup.reviewer_id.to_string(),
            lineage,
        }],
        &[],
        true,
        false,
        false,
        true,
    );
    Ok(VerifiedReviewAttestation {
        assignment_id: assignment_id.to_string(),
        invocation_id,
        isolation_assurance_tier,
        independence_standing: panel.standing,
        output_digest: parsed_output.output_digest,
        output_decision: parsed_output.output_decision,
        output_blocking_objections: parsed_output.output_blocking_objections,
        output_openness_outcome: parsed_output.output_openness_outcome,
        output_target_id: parsed_output.output_target_id,
        output_packet_sha256: parsed_output.output_packet_sha256,
        output_objective_id: parsed_output.output_objective_id,
        output_contract_digest: parsed_output.output_contract_digest,
        output_reviewer_id: parsed_output.output_reviewer_id,
        output_classification: parsed_output.output_classification,
        output_formal_correspondence: parsed_output.output_formal_correspondence,
        output_is_structured_json: parsed_output.output_is_structured_json,
    })
}

impl AttestationResolver for WorkspaceAttestationResolver<'_> {
    fn resolve_review_attestation(
        &self,
        lookup: &AttestationLookup<'_>,
    ) -> CoreResult<VerifiedReviewAttestation> {
        let owned_snap;
        let snap: &StoreSnapshot = if let Some(pinned) = self.pinned_snapshot {
            pinned
        } else {
            owned_snap = self.store.load_snapshot()?;
            &owned_snap
        };
        let artifacts = self.store.build_artifact_store();
        resolve_review_attestation_in_snapshot(snap, &artifacts, lookup)
    }
}

struct ParsedAttemptOutput {
    output_digest: Option<String>,
    output_decision: Option<String>,
    output_blocking_objections: Option<Vec<String>>,
    output_openness_outcome: Option<String>,
    output_target_id: Option<String>,
    output_packet_sha256: Option<String>,
    output_objective_id: Option<String>,
    output_contract_digest: Option<String>,
    output_reviewer_id: Option<String>,
    output_classification: Option<String>,
    output_formal_correspondence: Option<FormalCorrespondenceApproval>,
    output_is_structured_json: bool,
}

fn extract_normalized_blocking_objections(
    obj: &Map<String, Value>,
    label: &str,
) -> CoreResult<Vec<String>> {
    match obj.get("blocking_objections") {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let s = item
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        CoreError::Validation(format!(
                            "attestation_objections_invalid: {label} blocking_objections entries must be non-empty strings"
                        ))
                    })?;
                out.push(s.to_string());
            }
            Ok(out)
        }
        Some(_) => Err(CoreError::Validation(format!(
            "attestation_objections_invalid: {label} blocking_objections must be an array of strings"
        ))),
    }
}

struct ParsedRefereeEnvelope {
    decision: Option<String>,
    blocking_objections: Vec<String>,
    openness_outcome: Option<String>,
    target_id: Option<String>,
    packet_sha256: Option<String>,
    objective_id: Option<String>,
    contract_digest: Option<String>,
    reviewer_id: Option<String>,
    subagent_id: Option<String>,
    classification: Option<String>,
    formal_correspondence: Option<FormalCorrespondenceApproval>,
}

pub(crate) fn parse_optional_formal_correspondence(
    parsed_obj: &Map<String, Value>,
    err_prefix: &str,
    label: &str,
) -> CoreResult<Option<FormalCorrespondenceApproval>> {
    let Some(raw) = parsed_obj
        .get("formal_correspondence")
        .filter(|v| !v.is_null())
    else {
        return Ok(None);
    };
    let obj = raw.as_object().ok_or_else(|| {
        CoreError::Validation(format!(
            "{err_prefix}_invalid: {label} formal_correspondence must be a JSON object"
        ))
    })?;
    let approved = obj
        .get("approved")
        .and_then(Value::as_bool)
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "{err_prefix}_invalid: {label} formal_correspondence.approved must be a boolean"
            ))
        })?;
    let digest = obj
        .get("formal_target_digest")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "{err_prefix}_invalid: {label} formal_correspondence.formal_target_digest must be a 64-hex string"
            ))
        })?;
    validate_sha256_hex(digest)?;
    let arr = obj
        .get("assumption_ids")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "{err_prefix}_invalid: {label} formal_correspondence.assumption_ids must be an array of strings"
            ))
        })?;
    let mut assumptions = BTreeSet::new();
    for item in arr {
        let aid = item
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "{err_prefix}_invalid: {label} formal_correspondence.assumption_ids entries must be non-empty strings"
                ))
            })?;
        assumptions.insert(aid.to_string());
    }
    Ok(Some(FormalCorrespondenceApproval {
        approved,
        formal_target_digest: digest.to_string(),
        assumption_ids: assumptions.into_iter().collect(),
    }))
}

fn parse_referee_envelope_object(
    parsed: &Value,
    parsed_obj: &Map<String, Value>,
    err_prefix: &str,
    label: &str,
) -> CoreResult<ParsedRefereeEnvelope> {
    let opt_str = |key: &str| -> CoreResult<Option<String>> {
        match parsed_obj.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) if !s.trim().is_empty() => Ok(Some(s.trim().to_string())),
            Some(_) => Err(CoreError::Validation(format!(
                "{err_prefix}_invalid: {label} JSON field '{key}' must be a non-empty string"
            ))),
        }
    };
    let env_obj = match parsed_obj.get("subject_envelope") {
        None | Some(Value::Null) => None,
        Some(Value::Object(m)) => Some(m),
        Some(_) => {
            return Err(CoreError::Validation(format!(
                "{err_prefix}_invalid: {label} JSON field 'subject_envelope' must be an object"
            )));
        }
    };
    let merge_envelope_str = |key: &str| -> CoreResult<Option<String>> {
        let top = opt_str(key)?;
        let from_env = match env_obj.and_then(|m| m.get(key)) {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if !s.trim().is_empty() => Some(s.trim().to_string()),
            Some(_) => {
                return Err(CoreError::Validation(format!(
                    "{err_prefix}_invalid: {label} subject_envelope.{key} must be a non-empty string"
                )));
            }
        };
        match (top, from_env) {
            (Some(a), Some(b)) if a != b => Err(CoreError::Validation(format!(
                "{err_prefix}_conflict: {label} top-level '{key}' ('{a}') disagrees with subject_envelope.{key} ('{b}')"
            ))),
            (Some(a), _) | (None, Some(a)) => Ok(Some(a)),
            (None, None) => Ok(None),
        }
    };
    let decision = opt_str("decision")?;
    let blocking_objections = extract_normalized_blocking_objections(parsed_obj, label)?;
    let openness_outcome = parsed
        .pointer("/findings/openness/outcome")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let packet_sha256 = match (
        merge_envelope_str("packet_sha256")?,
        merge_envelope_str("blind_packet_sha256")?,
        merge_envelope_str("checkpoint_sha256")?,
    ) {
        (Some(a), Some(b), _) if a != b => {
            return Err(CoreError::Validation(format!(
                "{err_prefix}_conflict: {label} packet_sha256 disagrees with blind_packet_sha256"
            )));
        }
        (Some(a), _, Some(c)) if a != c => {
            return Err(CoreError::Validation(format!(
                "{err_prefix}_conflict: {label} packet_sha256 disagrees with checkpoint_sha256"
            )));
        }
        (None, Some(b), Some(c)) if b != c => {
            return Err(CoreError::Validation(format!(
                "{err_prefix}_conflict: {label} blind_packet_sha256 disagrees with checkpoint_sha256"
            )));
        }
        (a, b, c) => a.or(b).or(c),
    };
    let classification = extract_review_classification_strict(parsed, label)?;
    let formal_correspondence =
        parse_optional_formal_correspondence(parsed_obj, err_prefix, label)?;
    Ok(ParsedRefereeEnvelope {
        decision,
        blocking_objections,
        openness_outcome,
        target_id: merge_envelope_str("target_id")?,
        packet_sha256,
        objective_id: merge_envelope_str("objective_id")?,
        contract_digest: merge_envelope_str("contract_digest")?,
        reviewer_id: opt_str("reviewer_id")?,
        subagent_id: opt_str("subagent_id")?,
        classification,
        formal_correspondence,
    })
}

fn read_and_parse_attempt_output(
    artifacts: &ArtifactStore,
    completed_attempt: &Value,
    invocation_id: &str,
) -> CoreResult<ParsedAttemptOutput> {
    let Some(output_val) = completed_attempt.get("output").filter(|v| !v.is_null()) else {
        return Err(CoreError::Validation(format!(
            "attestation_output_missing: review_attempt '{invocation_id}' is missing verified output artifact"
        )));
    };
    let output_ref = serde_json::from_value::<ArtifactRef>(output_val.clone()).map_err(|err| {
        CoreError::Validation(format!(
            "attestation_output_invalid: review_attempt '{invocation_id}' has invalid output ArtifactRef: {err}"
        ))
    })?;
    let bytes = artifacts.read_verified(&output_ref).map_err(|err| {
        CoreError::Validation(format!(
            "attestation_output_invalid: review_attempt '{invocation_id}' output verification failed: {err}"
        ))
    })?;
    let is_json_media = output_ref
        .media_type
        .split(';')
        .next()
        .is_some_and(|m| m.trim().eq_ignore_ascii_case("application/json"));
    let trimmed_text = std::str::from_utf8(&bytes).ok().map(str::trim);
    let looks_json = trimmed_text.is_some_and(|t| t.starts_with('{') && t.ends_with('}'));
    if !is_json_media && !looks_json {
        return Ok(ParsedAttemptOutput {
            output_digest: Some(output_ref.sha256),
            output_decision: None,
            output_blocking_objections: None,
            output_openness_outcome: None,
            output_target_id: None,
            output_packet_sha256: None,
            output_objective_id: None,
            output_contract_digest: None,
            output_reviewer_id: None,
            output_classification: None,
            output_formal_correspondence: None,
            output_is_structured_json: false,
        });
    }
    let text = trimmed_text.ok_or_else(|| {
        CoreError::Validation(format!(
            "attestation_output_invalid: review_attempt '{invocation_id}' JSON output is not valid UTF-8"
        ))
    })?;
    let parsed = parse_strict_json(text, DEFAULT_JSON_MAX_DEPTH).map_err(|err| {
        CoreError::Validation(format!(
            "attestation_output_invalid: review_attempt '{invocation_id}' JSON output failed strict parsing: {err}"
        ))
    })?;
    let parsed_obj = parsed.as_object().ok_or_else(|| {
        CoreError::Validation(format!(
            "attestation_output_invalid: review_attempt '{invocation_id}' JSON output must be a JSON object"
        ))
    })?;
    let env = parse_referee_envelope_object(
        &parsed,
        parsed_obj,
        "attestation_output",
        &format!("review_attempt '{invocation_id}'"),
    )?;
    if is_json_media && env.decision.is_none() {
        return Err(CoreError::Validation(format!(
            "attestation_output_invalid: review_attempt '{invocation_id}' JSON referee output is missing string field 'decision'"
        )));
    }
    Ok(ParsedAttemptOutput {
        output_digest: Some(output_ref.sha256),
        output_decision: env.decision,
        output_blocking_objections: Some(env.blocking_objections),
        output_openness_outcome: env.openness_outcome,
        output_target_id: env.target_id,
        output_packet_sha256: env.packet_sha256,
        output_objective_id: env.objective_id,
        output_contract_digest: env.contract_digest,
        output_reviewer_id: env.reviewer_id,
        output_classification: env.classification,
        output_formal_correspondence: env.formal_correspondence,
        output_is_structured_json: true,
    })
}

fn extract_review_classification_strict(review: &Value, label: &str) -> CoreResult<Option<String>> {
    let top = match review.get("classification") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.trim().to_string()),
        Some(_) => {
            return Err(CoreError::Validation(format!(
                "classification_invalid: {label} classification must be a non-empty string"
            )));
        }
    };
    let nested = match review.pointer("/findings/classification") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.trim().to_string()),
        Some(_) => {
            return Err(CoreError::Validation(format!(
                "classification_invalid: {label} findings.classification must be a non-empty string"
            )));
        }
    };
    let resolved = match (top, nested) {
        (Some(a), Some(b)) if a != b => {
            return Err(CoreError::Validation(format!(
                "classification_conflict: {label} classification '{a}' disagrees with findings.classification '{b}'"
            )));
        }
        (Some(a), _) | (None, Some(a)) => Some(a),
        (None, None) => None,
    };
    if let Some(ref cls) = resolved
        && !ACCEPTANCE_CLASSIFICATIONS.contains(&cls.as_str())
    {
        return Err(CoreError::Validation(format!(
            "classification_invalid: {label} classification '{cls}' must be one of {ACCEPTANCE_CLASSIFICATIONS:?}"
        )));
    }
    Ok(resolved)
}

struct ReviewSemanticOutput<'a> {
    decision: Option<&'a str>,
    blocking_objections: Option<&'a [String]>,
    openness_outcome: Option<&'a str>,
    classification: Option<&'a str>,
}

fn verify_review_semantic_claims(
    review: &Value,
    output: &ReviewSemanticOutput<'_>,
    require_strict: bool,
    err_prefix: &str,
    label: &str,
) -> CoreResult<()> {
    let submitted_decision = review
        .get("decision")
        .and_then(Value::as_str)
        .map(str::trim);
    if let (Some(expected_dec), Some(actual_dec)) = (output.decision, submitted_decision)
        && expected_dec != actual_dec
    {
        return Err(CoreError::Validation(format!(
            "{err_prefix}_decision_mismatch: {label} submitted decision '{actual_dec}' disagrees with verified referee output decision '{expected_dec}'"
        )));
    }
    if let Some(expected_objs) = output.blocking_objections {
        let submitted_objs = review
            .as_object()
            .map(|o| extract_normalized_blocking_objections(o, label))
            .transpose()?
            .unwrap_or_default();
        if submitted_decision == Some("approve") && !expected_objs.is_empty() {
            return Err(CoreError::Validation(format!(
                "{err_prefix}_objections_mismatch: {label} approves despite verified referee output recording blocking_objections"
            )));
        }
        if submitted_objs.as_slice() != expected_objs {
            return Err(CoreError::Validation(format!(
                "{err_prefix}_objections_mismatch: {label} submitted blocking_objections {submitted_objs:?} disagree with verified referee output {expected_objs:?}"
            )));
        }
    }
    if let Some(claimed_openness) = review
        .pointer("/findings/openness/outcome")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        match output.openness_outcome {
            Some(actual_openness) if actual_openness == claimed_openness => {}
            Some(actual_openness) => {
                return Err(CoreError::Validation(format!(
                    "{err_prefix}_findings_mismatch: {label} submitted openness outcome '{claimed_openness}' disagrees with verified referee output '{actual_openness}'"
                )));
            }
            None if require_strict => {
                return Err(CoreError::Validation(format!(
                    "{err_prefix}_findings_mismatch: {label} claims openness outcome '{claimed_openness}' not attested in verified referee output"
                )));
            }
            None => {}
        }
    }
    if let Some(actual_class) = output.classification
        && !ACCEPTANCE_CLASSIFICATIONS.contains(&actual_class)
    {
        return Err(CoreError::Validation(format!(
            "{err_prefix}_classification_invalid: {label} verified referee output classification '{actual_class}' must be one of {ACCEPTANCE_CLASSIFICATIONS:?}"
        )));
    }
    if let Some(claimed_class) = extract_review_classification_strict(review, label)? {
        match output.classification {
            Some(actual_class) if actual_class == claimed_class => {}
            Some(actual_class) => {
                return Err(CoreError::Validation(format!(
                    "{err_prefix}_classification_mismatch: {label} submitted classification '{claimed_class}' disagrees with verified referee output '{actual_class}'"
                )));
            }
            None if require_strict => {
                return Err(CoreError::Validation(format!(
                    "{err_prefix}_classification_mismatch: {label} claims classification '{claimed_class}' not attested in verified referee output"
                )));
            }
            None => {}
        }
    }
    Ok(())
}

fn verify_review_against_attestation_output(
    review: &Value,
    verified: &VerifiedReviewAttestation,
    lookup: &AttestationLookup<'_>,
    label: &str,
) -> CoreResult<()> {
    if lookup.require_strict_envelope {
        if verified.output_digest.is_none() || !verified.output_is_structured_json {
            return Err(CoreError::Validation(format!(
                "attestation_output_not_structured_json: {label} requires a verified structured JSON referee output envelope"
            )));
        }
        if verified.output_decision.is_none() {
            return Err(CoreError::Validation(format!(
                "attestation_decision_missing: {label} verified referee output lacks 'decision'"
            )));
        }
    }
    if let Some(ref out_target) = verified.output_target_id {
        if out_target != lookup.target_id {
            return Err(CoreError::Validation(format!(
                "attestation_target_mismatch: {label} verified output target_id '{out_target}' disagrees with expected '{}'",
                lookup.target_id
            )));
        }
    } else if lookup.require_strict_envelope && !lookup.target_id.is_empty() {
        return Err(CoreError::Validation(format!(
            "attestation_target_missing: {label} verified referee output must bind 'target_id'"
        )));
    }
    if lookup.require_strict_envelope || !lookup.checkpoint_sha256.is_empty() {
        if let Some(ref out_pkt) = verified.output_packet_sha256 {
            if !lookup.packet_sha256.is_empty() && out_pkt != lookup.packet_sha256 {
                return Err(CoreError::Validation(format!(
                    "attestation_packet_mismatch: {label} verified output packet_sha256 '{out_pkt}' disagrees with expected '{}'",
                    lookup.packet_sha256
                )));
            }
        } else if lookup.require_strict_envelope && !lookup.packet_sha256.is_empty() {
            return Err(CoreError::Validation(format!(
                "attestation_packet_missing: {label} verified referee output must bind 'packet_sha256'"
            )));
        }
    }
    if let Some(ref out_obj) = verified.output_objective_id {
        if !lookup.objective_id.is_empty() && out_obj != lookup.objective_id {
            return Err(CoreError::Validation(format!(
                "attestation_objective_mismatch: {label} verified output objective_id '{out_obj}' disagrees with expected '{}'",
                lookup.objective_id
            )));
        }
    } else if lookup.require_strict_envelope
        && !lookup.checkpoint_sha256.is_empty()
        && !lookup.objective_id.is_empty()
    {
        return Err(CoreError::Validation(format!(
            "attestation_objective_missing: {label} verified checkpoint referee output must bind 'objective_id'"
        )));
    }
    if let Some(ref out_contract) = verified.output_contract_digest {
        if !lookup.contract_digest.is_empty() && out_contract != lookup.contract_digest {
            return Err(CoreError::Validation(format!(
                "attestation_contract_mismatch: {label} verified output contract_digest '{out_contract}' disagrees with expected '{}'",
                lookup.contract_digest
            )));
        }
    } else if lookup.require_strict_envelope
        && !lookup.checkpoint_sha256.is_empty()
        && !lookup.contract_digest.is_empty()
    {
        return Err(CoreError::Validation(format!(
            "attestation_contract_missing: {label} verified checkpoint referee output must bind 'contract_digest'"
        )));
    }
    if let Some(ref out_rev) = verified.output_reviewer_id
        && normalize_actor_id(out_rev) != normalize_actor_id(lookup.reviewer_id)
    {
        return Err(CoreError::Validation(format!(
            "attestation_reviewer_mismatch: {label} verified output reviewer_id '{out_rev}' disagrees with expected '{}'",
            lookup.reviewer_id
        )));
    }
    verify_review_semantic_claims(
        review,
        &ReviewSemanticOutput {
            decision: verified.output_decision.as_deref(),
            blocking_objections: verified.output_blocking_objections.as_deref(),
            openness_outcome: verified.output_openness_outcome.as_deref(),
            classification: verified.output_classification.as_deref(),
        },
        lookup.require_strict_envelope,
        "attestation",
        label,
    )
}

fn is_valid_step_dir_name(step_dir: &str) -> bool {
    if step_dir.is_empty() || step_dir.contains('/') || step_dir.contains('\\') {
        return false;
    }
    let path = Path::new(step_dir);
    if path.is_absolute() {
        return false;
    }
    let mut components = path.components();
    matches!(
        (components.next(), components.next()),
        (Some(Component::Normal(_)), None)
    )
}

fn canonicalize_deterministic_root(attack_dir: &Path) -> CoreResult<PathBuf> {
    let attack_meta = fs::symlink_metadata(attack_dir).map_err(|err| {
        CoreError::Validation(format!(
            "evidence_dir_missing: attack directory '{}' does not exist: {err}",
            attack_dir.display()
        ))
    })?;
    if attack_meta.file_type().is_symlink() || !attack_meta.file_type().is_dir() {
        return Err(CoreError::Validation(format!(
            "evidence_symlink_refused: attack directory '{}' must be a regular directory",
            attack_dir.display()
        )));
    }
    let canon_attack = fs::canonicalize(attack_dir).map_err(|err| {
        CoreError::Validation(format!(
            "evidence_dir_missing: cannot canonicalize attack directory '{}': {err}",
            attack_dir.display()
        ))
    })?;
    let det_root = canon_attack.join("deterministic");
    let meta = fs::symlink_metadata(&det_root).map_err(|err| {
        CoreError::Validation(format!(
            "evidence_dir_missing: deterministic directory '{}' is missing: {err}",
            det_root.display()
        ))
    })?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return Err(CoreError::Validation(format!(
            "evidence_symlink_refused: '{}' must be a regular directory",
            det_root.display()
        )));
    }
    let canon_det = fs::canonicalize(&det_root).map_err(|err| {
        CoreError::Validation(format!(
            "evidence_dir_missing: cannot canonicalize '{}': {err}",
            det_root.display()
        ))
    })?;
    if !canon_det.starts_with(&canon_attack) {
        return Err(CoreError::Validation(format!(
            "evidence_path_escape: '{}' escapes attack directory",
            det_root.display()
        )));
    }
    Ok(canon_det)
}

fn canonicalize_confined_step_dir(canon_det_root: &Path, step_dir: &str) -> CoreResult<PathBuf> {
    if !is_valid_step_dir_name(step_dir) {
        return Err(CoreError::Validation(format!(
            "evidence_path_invalid: step_dir '{step_dir}' must be a single relative directory name"
        )));
    }
    let step_path = canon_det_root.join(step_dir);
    let step_meta = fs::symlink_metadata(&step_path).map_err(|err| {
        CoreError::Validation(format!(
            "evidence_step_missing: cannot stat step directory '{step_dir}': {err}"
        ))
    })?;
    if step_meta.file_type().is_symlink() || !step_meta.file_type().is_dir() {
        return Err(CoreError::Validation(format!(
            "evidence_symlink_refused: step directory '{step_dir}' must be a regular directory"
        )));
    }
    let canon_step = fs::canonicalize(&step_path).map_err(|err| {
        CoreError::Validation(format!(
            "evidence_path_invalid: cannot canonicalize step directory '{step_dir}': {err}"
        ))
    })?;
    if !canon_step.starts_with(canon_det_root) || canon_step == canon_det_root {
        return Err(CoreError::Validation(format!(
            "evidence_path_escape: step directory '{step_dir}' escapes deterministic root"
        )));
    }
    Ok(canon_step)
}

fn read_confined_regular_file(canon_step: &Path, path: &Path, label: &str) -> CoreResult<Vec<u8>> {
    let meta = fs::symlink_metadata(path).map_err(|err| {
        CoreError::Validation(format!(
            "evidence_file_missing: missing '{label}' in {}: {err}",
            canon_step.display()
        ))
    })?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(CoreError::Validation(format!(
            "evidence_symlink_refused: '{label}' in {} must be a regular file",
            canon_step.display()
        )));
    }
    let canon_file = fs::canonicalize(path).map_err(|err| {
        CoreError::Validation(format!(
            "evidence_path_invalid: cannot canonicalize '{label}' in {}: {err}",
            canon_step.display()
        ))
    })?;
    if !canon_file.starts_with(canon_step) {
        return Err(CoreError::Validation(format!(
            "evidence_path_escape: '{label}' escapes step directory {}",
            canon_step.display()
        )));
    }
    read_regular_file(&canon_file)
}

fn collapse_whitespace_str(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

const LEAN_PROPOSITION_FORBIDDEN_KEYWORDS: &[&str] = &[
    "sorry",
    "admit",
    "axiom",
    "def",
    "theorem",
    "lemma",
    "opaque",
    "import",
    "open",
    "namespace",
    "section",
    "end",
    "variable",
    "universe",
    "structure",
    "inductive",
    "class",
    "instance",
    "abbrev",
    "example",
    "set_option",
    "attribute",
    "macro",
    "syntax",
    "elab",
    "unsafe",
    "partial",
    "private",
    "protected",
    "noncomputable",
    "by",
    "where",
];

fn is_valid_lean_qualified_identifier(raw: &str, allow_internal_prefix: bool) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed != raw || trimmed.len() > 256 {
        return false;
    }
    if !allow_internal_prefix && trimmed.starts_with("_exactory_") {
        return false;
    }
    for segment in trimmed.split('.') {
        if segment.is_empty() {
            return false;
        }
        let mut chars = segment.chars();
        let Some(first) = chars.next() else {
            return false;
        };
        if !(first.is_ascii_alphabetic() || first == '_') {
            return false;
        }
        if !chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '\'') {
            return false;
        }
        if LEAN_PROPOSITION_FORBIDDEN_KEYWORDS.contains(&segment) {
            return false;
        }
    }
    true
}

fn validate_lean_formal_proposition_expr(prop: &str, claim_statement: &str) -> CoreResult<String> {
    let trimmed = prop.trim();
    if trimmed.is_empty() {
        return Err(CoreError::Validation(
            "evidence_formal_target_invalid: formal_target.proposition must be non-empty".into(),
        ));
    }
    if trimmed.len() > 16 * 1024 {
        return Err(CoreError::Validation(
            "evidence_formal_target_invalid: formal_target.proposition exceeds 16 KiB limit".into(),
        ));
    }
    for ch in trimmed.chars() {
        if ch == '\0' || (ch.is_control() && ch != '\n' && ch != '\t') {
            return Err(CoreError::Validation(
                "evidence_formal_target_invalid: formal_target.proposition contains forbidden control characters".into(),
            ));
        }
        if matches!(ch, '"' | '`' | ';' | '#' | '«' | '»') {
            return Err(CoreError::Validation(format!(
                "evidence_formal_target_invalid: formal_target.proposition contains forbidden character '{ch}'"
            )));
        }
    }
    for seq in [":=", "--", "/-", "-/"] {
        if trimmed.contains(seq) {
            return Err(CoreError::Validation(format!(
                "evidence_formal_target_invalid: formal_target.proposition contains forbidden Lean token '{seq}'"
            )));
        }
    }
    let mut stack: Vec<char> = Vec::new();
    for ch in trimmed.chars() {
        match ch {
            '(' | '[' | '{' => stack.push(ch),
            ')' | ']' | '}' => {
                let expected = match ch {
                    ')' => '(',
                    ']' => '[',
                    _ => '{',
                };
                if stack.pop() != Some(expected) {
                    return Err(CoreError::Validation(
                        "evidence_formal_target_invalid: formal_target.proposition has unbalanced delimiters".into(),
                    ));
                }
            }
            _ => {}
        }
    }
    if !stack.is_empty() {
        return Err(CoreError::Validation(
            "evidence_formal_target_invalid: formal_target.proposition has unclosed delimiters"
                .into(),
        ));
    }
    for token in trimmed.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) {
        if !token.is_empty() && LEAN_PROPOSITION_FORBIDDEN_KEYWORDS.contains(&token) {
            return Err(CoreError::Validation(format!(
                "evidence_formal_target_invalid: formal_target.proposition contains forbidden Lean keyword '{token}'"
            )));
        }
    }
    let collapsed_prop = collapse_whitespace_str(trimmed);
    let collapsed_claim = collapse_whitespace_str(claim_statement);
    let bare_prop = collapsed_prop
        .trim_matches(|c| matches!(c, '(' | ')' | ' '))
        .trim();
    if matches!(bare_prop, "True" | "trivial" | "Prop") && collapsed_claim != "True" {
        return Err(CoreError::Validation(format!(
            "evidence_formal_target_trivial: formal_target.proposition '{trimmed}' is trivially tautological for non-trivial claim '{collapsed_claim}'"
        )));
    }
    Ok(trimmed.to_string())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ExpectedReductionPremise {
    pub(crate) obligation_id: String,
    pub(crate) claim_statement: String,
    pub(crate) assumption_ids: BTreeSet<String>,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct FormalTargetCheckOptions<'a> {
    pub expected_claim_statement: Option<&'a str>,
    pub expected_assumptions: Option<&'a BTreeSet<String>>,
    pub expected_outcome: Option<&'a str>,
    pub expected_route_premises: Option<&'a [ExpectedReductionPremise]>,
    pub allow_promoted_correspondence: bool,
}

#[must_use]
pub(crate) fn is_formal_correspondence_standing_settled(standing: &str) -> bool {
    matches!(
        standing,
        FORMAL_CORRESPONDENCE_DIRECT | FORMAL_CORRESPONDENCE_REVIEW_ATTESTED
    )
}

/// Shared formal-correspondence eligibility predicate (P0-2): an acceptance claiming
/// `lean-kernel` standing (or used under `lean-kernel` policy) MUST carry a settled
/// correspondence standing (`direct_formal_match` or `natural_language_review_attested`).
/// Pending `requires_correspondence_review` acceptances may remain in historical records,
/// but never receive witness, reduction, dependency, conflict, closure, or parent credit.
#[must_use]
pub(crate) fn is_acceptance_formal_correspondence_settled(
    acc: &Value,
    required_policy: &str,
) -> bool {
    let standard = acc.get("standard").and_then(Value::as_str).unwrap_or("");
    let ft_opt = acc.get("formal_target").filter(|v| !v.is_null());
    let ft_standing = ft_opt
        .and_then(|ft| ft.get("correspondence_standing"))
        .and_then(Value::as_str);
    let top_standing = acc
        .get("formal_correspondence_standing")
        .and_then(Value::as_str);
    if let (Some(a), Some(b)) = (ft_standing, top_standing)
        && a != b
    {
        return false;
    }
    let effective_standing = ft_standing.or(top_standing);
    if required_policy == "lean-kernel" || standard == "lean-kernel" {
        if let Some(standing) = effective_standing {
            return is_formal_correspondence_standing_settled(standing);
        }
        // When raw uncanonicalized formal_target omits correspondence_standing, allow ONLY
        // an exact base direct_formal_match (never promoting NL claims without explicit standing).
        let Some(ft) = ft_opt else {
            return false;
        };
        return canonicalize_formal_target_with_options(
            ft,
            FormalTargetCheckOptions {
                expected_claim_statement: None,
                expected_assumptions: None,
                expected_outcome: None,
                expected_route_premises: None,
                allow_promoted_correspondence: false,
            },
        )
        .ok()
        .and_then(|canon| {
            canon
                .get("correspondence_standing")
                .and_then(Value::as_str)
                .map(|s| s == FORMAL_CORRESPONDENCE_DIRECT)
        })
        .unwrap_or(false);
    }
    true
}

/// Validates and canonicalizes a `formal_target` specification (P0-1, P0-3, P1-2), binding
/// outcome, module, declaration, Lean proposition, premise propositions (for reductions),
/// outcome-specific formal obligation expression/digest, claim statement, sorted assumptions,
/// correspondence standing, and canonical `formal_target_digest`.
pub(crate) fn canonicalize_formal_target_with_options(
    raw: &Value,
    opts: FormalTargetCheckOptions<'_>,
) -> CoreResult<Value> {
    let obj = raw.as_object().ok_or_else(|| {
        CoreError::Validation(
            "evidence_formal_target_invalid: formal_target must be a JSON object".into(),
        )
    })?;
    let outcome = match obj.get("outcome").filter(|v| !v.is_null()) {
        Some(v) => {
            let s = v.as_str().map(str::trim).ok_or_else(|| {
                CoreError::Validation(
                    "evidence_formal_target_invalid: formal_target.outcome must be a string".into(),
                )
            })?;
            if !ACCEPTANCE_OUTCOMES.contains(&s) {
                return Err(CoreError::Validation(format!(
                    "evidence_formal_target_invalid: formal_target.outcome '{s}' is unrecognized"
                )));
            }
            s.to_string()
        }
        None => "proof".to_string(),
    };
    if let Some(exp_outcome) = opts.expected_outcome
        && outcome != exp_outcome
    {
        return Err(CoreError::Validation(format!(
            "evidence_formal_target_outcome_mismatch: formal_target.outcome '{outcome}' cannot support '{exp_outcome}' standing"
        )));
    }
    let module = match obj.get("module").filter(|v| !v.is_null()) {
        Some(v) => {
            let s = v.as_str().map(str::trim).ok_or_else(|| {
                CoreError::Validation(
                    "evidence_formal_target_invalid: formal_target.module must be a string".into(),
                )
            })?;
            if !is_valid_lean_qualified_identifier(s, false) {
                return Err(CoreError::Validation(format!(
                    "evidence_formal_target_invalid: formal_target.module '{s}' is not a valid Lean module identifier"
                )));
            }
            s.to_string()
        }
        None => "Main".to_string(),
    };
    let declaration = obj
        .get("declaration")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::Validation(
                "evidence_formal_target_invalid: formal_target requires non-empty string 'declaration'"
                    .into(),
            )
        })?;
    if !is_valid_lean_qualified_identifier(declaration, false)
        || matches!(declaration, "trivial" | "True.intro" | "sorry" | "sorryAx")
    {
        return Err(CoreError::Validation(format!(
            "evidence_formal_target_invalid: formal_target.declaration '{declaration}' is not a valid user Lean declaration"
        )));
    }
    let raw_claim_stmt = obj
        .get("claim_statement")
        .filter(|v| !v.is_null())
        .map(|v| {
            v.as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    CoreError::Validation(
                        "evidence_formal_target_invalid: formal_target.claim_statement must be a non-empty string".into(),
                    )
                })
        })
        .transpose()?;
    let claim_statement = match (opts.expected_claim_statement, raw_claim_stmt) {
        (Some(exp), Some(actual)) => {
            let exp_norm = collapse_whitespace_str(exp);
            let act_norm = collapse_whitespace_str(actual);
            if exp_norm != act_norm {
                return Err(CoreError::Validation(format!(
                    "evidence_formal_target_mismatch: formal_target.claim_statement '{act_norm}' disagrees with claim statement '{exp_norm}'"
                )));
            }
            exp_norm
        }
        (Some(exp), None) => {
            let exp_norm = collapse_whitespace_str(exp);
            if exp_norm.is_empty() {
                return Err(CoreError::Validation(
                    "evidence_formal_target_invalid: claim statement must be non-empty".into(),
                ));
            }
            exp_norm
        }
        (None, Some(actual)) => collapse_whitespace_str(actual),
        (None, None) => {
            return Err(CoreError::Validation(
                "evidence_formal_target_invalid: formal_target requires non-empty string 'claim_statement'".into(),
            ));
        }
    };

    let raw_assumptions = match obj.get("assumption_ids").filter(|v| !v.is_null()) {
        Some(v) => {
            let arr = v.as_array().ok_or_else(|| {
                CoreError::Validation(
                    "evidence_formal_target_invalid: formal_target.assumption_ids must be an array of strings".into(),
                )
            })?;
            let mut set = BTreeSet::new();
            for item in arr {
                let aid = item
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        CoreError::Validation(
                            "evidence_formal_target_invalid: formal_target.assumption_ids entries must be non-empty strings".into(),
                        )
                    })?;
                set.insert(aid.to_string());
            }
            Some(set)
        }
        None => None,
    };
    let assumptions_set = match (opts.expected_assumptions, raw_assumptions) {
        (Some(exp), Some(actual)) => {
            if &actual != exp {
                return Err(CoreError::Validation(format!(
                    "evidence_formal_target_mismatch: formal_target.assumption_ids {actual:?} disagree with claim assumption_ids {exp:?}"
                )));
            }
            actual
        }
        (Some(exp), None) => exp.clone(),
        (None, Some(actual)) => actual,
        (None, None) => {
            return Err(CoreError::Validation(
                "evidence_formal_target_invalid: formal_target requires array field 'assumption_ids'".into(),
            ));
        }
    };
    let assumption_ids: Vec<String> = assumptions_set.into_iter().collect();

    let raw_prop = obj
        .get("proposition")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CoreError::Validation(
                "evidence_formal_target_invalid: formal_target requires string 'proposition'"
                    .into(),
            )
        })?;
    let proposition = validate_lean_formal_proposition_expr(raw_prop, &claim_statement)?;
    struct CanonicalPremiseTarget {
        obligation_id: String,
        claim_statement: String,
        assumption_ids: Vec<String>,
        assumption_set: BTreeSet<String>,
        proposition: String,
    }
    let raw_premise_targets = obj.get("premise_targets").filter(|v| !v.is_null());
    let mut parsed_premise_targets: Vec<CanonicalPremiseTarget> = Vec::new();
    if let Some(pt_val) = raw_premise_targets {
        let arr = pt_val.as_array().ok_or_else(|| {
            CoreError::Validation(
                "evidence_formal_target_invalid: formal_target.premise_targets must be an array of objects".into(),
            )
        })?;
        let mut seen_ob_ids = BTreeSet::new();
        for (idx, item) in arr.iter().enumerate() {
            let pt_obj = item.as_object().ok_or_else(|| {
                CoreError::Validation(format!(
                    "evidence_formal_target_invalid: formal_target.premise_targets[{idx}] must be an object"
                ))
            })?;
            let pt_ob_id = pt_obj
                .get("obligation_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    CoreError::Validation(format!(
                        "evidence_formal_target_invalid: formal_target.premise_targets[{idx}] requires non-empty string 'obligation_id'"
                    ))
                })?
                .to_string();
            if !seen_ob_ids.insert(pt_ob_id.clone()) {
                return Err(CoreError::Validation(format!(
                    "evidence_formal_target_invalid: formal_target.premise_targets contains duplicate obligation_id '{pt_ob_id}'"
                )));
            }
            let pt_stmt_raw = pt_obj
                .get("claim_statement")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    CoreError::Validation(format!(
                        "evidence_formal_target_invalid: formal_target.premise_targets[{idx}] requires non-empty string 'claim_statement'"
                    ))
                })?;
            let pt_claim_stmt = collapse_whitespace_str(pt_stmt_raw);
            let pt_assump_arr = pt_obj
                .get("assumption_ids")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    CoreError::Validation(format!(
                        "evidence_formal_target_invalid: formal_target.premise_targets[{idx}] requires array 'assumption_ids'"
                    ))
                })?;
            let mut pt_assump_set = BTreeSet::new();
            for a in pt_assump_arr {
                let aid = a
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        CoreError::Validation(format!(
                            "evidence_formal_target_invalid: formal_target.premise_targets[{idx}].assumption_ids entries must be non-empty strings"
                        ))
                    })?;
                pt_assump_set.insert(aid.to_string());
            }
            let pt_raw_prop = pt_obj
                .get("proposition")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    CoreError::Validation(format!(
                        "evidence_formal_target_invalid: formal_target.premise_targets[{idx}] requires string 'proposition'"
                    ))
                })?;
            let pt_prop = validate_lean_formal_proposition_expr(pt_raw_prop, &pt_claim_stmt)?;
            let pt_assump_vec: Vec<String> = pt_assump_set.iter().cloned().collect();
            parsed_premise_targets.push(CanonicalPremiseTarget {
                obligation_id: pt_ob_id,
                claim_statement: pt_claim_stmt,
                assumption_ids: pt_assump_vec,
                assumption_set: pt_assump_set,
                proposition: pt_prop,
            });
        }
    }
    if outcome == "reduction" && parsed_premise_targets.is_empty() {
        return Err(CoreError::Validation(
            "evidence_formal_target_invalid: reduction formal_target requires non-empty 'premise_targets' binding each route premise obligation".into(),
        ));
    }
    if outcome != "reduction" && !parsed_premise_targets.is_empty() {
        return Err(CoreError::Validation(format!(
            "evidence_formal_target_invalid: formal_target.premise_targets is only valid for outcome 'reduction', not '{outcome}'"
        )));
    }
    if let Some(expected_prems) = opts.expected_route_premises {
        if parsed_premise_targets.len() != expected_prems.len() {
            return Err(CoreError::Validation(format!(
                "evidence_formal_target_mismatch: reduction formal_target.premise_targets count ({}) disagrees with route premise count ({})",
                parsed_premise_targets.len(),
                expected_prems.len()
            )));
        }
        for (idx, (actual, expected)) in parsed_premise_targets
            .iter()
            .zip(expected_prems.iter())
            .enumerate()
        {
            let exp_stmt_norm = collapse_whitespace_str(&expected.claim_statement);
            if actual.obligation_id != expected.obligation_id
                || actual.claim_statement != exp_stmt_norm
                || actual.assumption_set != expected.assumption_ids
            {
                return Err(CoreError::Validation(format!(
                    "evidence_formal_target_mismatch: reduction formal_target.premise_targets[{idx}] ('{}') disagrees with route premise obligation '{}' (statement or assumptions mismatch)",
                    actual.obligation_id, expected.obligation_id
                )));
            }
        }
    }
    let premise_propositions: Vec<String> = parsed_premise_targets
        .iter()
        .map(|pt| pt.proposition.clone())
        .collect();
    if let Some(raw_pp) = obj.get("premise_propositions").filter(|v| !v.is_null()) {
        let arr = raw_pp.as_array().ok_or_else(|| {
            CoreError::Validation(
                "evidence_formal_target_invalid: formal_target.premise_propositions must be an array of strings".into(),
            )
        })?;
        let mut declared_pp = Vec::with_capacity(arr.len());
        for item in arr {
            let raw_p = item.as_str().ok_or_else(|| {
                CoreError::Validation(
                    "evidence_formal_target_invalid: formal_target.premise_propositions entries must be strings".into(),
                )
            })?;
            declared_pp.push(validate_lean_formal_proposition_expr(raw_p, raw_p)?);
        }
        if outcome != "reduction" && !declared_pp.is_empty() {
            return Err(CoreError::Validation(format!(
                "evidence_formal_target_invalid: formal_target.premise_propositions is only valid for outcome 'reduction', not '{outcome}'"
            )));
        }
        if outcome == "reduction" && declared_pp != premise_propositions {
            return Err(CoreError::Validation(
                "evidence_formal_target_mismatch: formal_target.premise_propositions disagrees with bound premise_targets propositions".into(),
            ));
        }
    }
    let canonical_premise_targets: Vec<Value> = parsed_premise_targets
        .iter()
        .map(|pt| {
            json!({
                "obligation_id": pt.obligation_id,
                "claim_statement": pt.claim_statement,
                "assumption_ids": pt.assumption_ids,
                "proposition": pt.proposition,
            })
        })
        .collect();
    let formal_obligation_expression = match outcome.as_str() {
        "proof" | "obstruction" => format!("({proposition})"),
        "counterexample" => format!("Not ({proposition})"),
        "reduction" => {
            let chain = premise_propositions
                .iter()
                .map(|p| format!("({p})"))
                .collect::<Vec<_>>()
                .join(" -> ");
            format!("{chain} -> ({proposition})")
        }
        _ => format!("({proposition})"),
    };
    let formal_obligation_digest = compute_canonical_digest(&json!({
        "outcome": outcome,
        "formal_obligation_expression": formal_obligation_expression,
        "premise_propositions": premise_propositions,
        "premise_targets": canonical_premise_targets,
    }))?;
    if let Some(declared_ob_dig) = obj.get("formal_obligation_digest").filter(|v| !v.is_null())
        && declared_ob_dig.as_str() != Some(formal_obligation_digest.as_str())
    {
        return Err(CoreError::Validation(format!(
            "evidence_formal_target_mismatch: formal_obligation_digest {declared_ob_dig} disagrees with computed '{formal_obligation_digest}'"
        )));
    }

    let conclusion_direct =
        collapse_whitespace_str(&proposition) == collapse_whitespace_str(&claim_statement);
    let all_premises_direct = parsed_premise_targets.iter().all(|pt| {
        collapse_whitespace_str(&pt.proposition) == collapse_whitespace_str(&pt.claim_statement)
    });
    let base_correspondence = if conclusion_direct && all_premises_direct {
        FORMAL_CORRESPONDENCE_DIRECT
    } else {
        FORMAL_CORRESPONDENCE_REQUIRES_REVIEW
    };
    let correspondence_standing = match obj.get("correspondence_standing").filter(|v| !v.is_null())
    {
        None => base_correspondence,
        Some(declared_corr) => match declared_corr.as_str() {
            Some(s) if s == base_correspondence => base_correspondence,
            Some(FORMAL_CORRESPONDENCE_REVIEW_ATTESTED)
                if opts.allow_promoted_correspondence
                    && base_correspondence == FORMAL_CORRESPONDENCE_REQUIRES_REVIEW =>
            {
                FORMAL_CORRESPONDENCE_REVIEW_ATTESTED
            }
            _ => {
                return Err(CoreError::Validation(format!(
                    "evidence_formal_target_mismatch: formal_target.correspondence_standing {declared_corr} is invalid for base standing '{base_correspondence}'"
                )));
            }
        },
    };
    let core_for_digest = json!({
        "outcome": outcome,
        "module": module,
        "declaration": declaration,
        "proposition": proposition,
        "premise_propositions": premise_propositions,
        "premise_targets": canonical_premise_targets,
        "formal_obligation_expression": formal_obligation_expression,
        "formal_obligation_digest": formal_obligation_digest,
        "claim_statement": claim_statement,
        "assumption_ids": assumption_ids,
    });
    let formal_target_digest = compute_canonical_digest(&core_for_digest)?;
    if let Some(declared_dig) = obj.get("formal_target_digest").filter(|v| !v.is_null())
        && declared_dig.as_str() != Some(formal_target_digest.as_str())
    {
        return Err(CoreError::Validation(format!(
            "evidence_formal_target_mismatch: formal_target_digest {declared_dig} disagrees with computed '{formal_target_digest}'"
        )));
    }
    Ok(json!({
        "outcome": outcome,
        "module": module,
        "declaration": declaration,
        "proposition": proposition,
        "premise_propositions": premise_propositions,
        "premise_targets": canonical_premise_targets,
        "formal_obligation_expression": formal_obligation_expression,
        "formal_obligation_digest": formal_obligation_digest,
        "claim_statement": claim_statement,
        "assumption_ids": assumption_ids,
        "correspondence_standing": correspondence_standing,
        "formal_target_digest": formal_target_digest,
    }))
}

pub(crate) fn canonicalize_formal_target(
    raw: &Value,
    expected_claim_stmt_opt: Option<&str>,
    expected_assumptions_opt: Option<&BTreeSet<String>>,
) -> CoreResult<Value> {
    canonicalize_formal_target_with_options(
        raw,
        FormalTargetCheckOptions {
            expected_claim_statement: expected_claim_stmt_opt,
            expected_assumptions: expected_assumptions_opt,
            expected_outcome: None,
            expected_route_premises: None,
            allow_promoted_correspondence: false,
        },
    )
}

fn read_and_parse_step_formal_target(
    canon_step: &Path,
    step_dir: &str,
) -> CoreResult<(Value, String)> {
    let ft_path = canon_step.join(LEAN_FORMAL_TARGET_FILE_NAME);
    let ft_bytes = read_confined_regular_file(canon_step, &ft_path, LEAN_FORMAL_TARGET_FILE_NAME)
        .map_err(|err| {
            CoreError::Validation(format!(
                "evidence_formal_target_missing: lean step '{step_dir}' requires regular file {LEAN_FORMAL_TARGET_FILE_NAME}: {err}"
            ))
        })?;
    let ft_sha = compute_sha256_hex(&ft_bytes);
    let ft_text = String::from_utf8(ft_bytes).map_err(|err| {
        CoreError::Validation(format!(
            "evidence_formal_target_invalid: lean step '{step_dir}' {LEAN_FORMAL_TARGET_FILE_NAME} invalid UTF-8: {err}"
        ))
    })?;
    let raw_ft = parse_strict_json(&ft_text, DEFAULT_JSON_MAX_DEPTH)?;
    let canonical_ft = canonicalize_formal_target(&raw_ft, None, None)?;
    Ok((canonical_ft, ft_sha))
}

fn collect_confined_lean_source_digests(canon_step: &Path) -> CoreResult<BTreeMap<String, String>> {
    fn walk_dir(
        canon_step: &Path,
        current_dir: &Path,
        rel_prefix: &str,
        out: &mut BTreeMap<String, String>,
    ) -> CoreResult<()> {
        let mut entries: Vec<_> = fs::read_dir(current_dir)
            .map_err(|e| CoreError::format_io(current_dir, e))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| CoreError::format_io(current_dir, e))?;
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let path = entry.path();
            let meta = fs::symlink_metadata(&path).map_err(|e| CoreError::format_io(&path, e))?;
            let name_os = entry.file_name();
            let Some(name) = name_os.to_str() else {
                continue;
            };
            if meta.file_type().is_symlink() {
                if name == ".git" {
                    continue;
                }
                return Err(CoreError::Validation(format!(
                    "evidence_path_escape: lean step contains symlinked entry '{name}'"
                )));
            }
            let rel_path = if rel_prefix.is_empty() {
                name.to_string()
            } else {
                format!("{rel_prefix}/{name}")
            };
            if meta.is_dir() {
                if rel_prefix.is_empty() && matches!(name, ".lake" | "build" | ".git") {
                    continue;
                }
                walk_dir(canon_step, &path, &rel_path, out)?;
                continue;
            }
            if !meta.is_file() {
                continue;
            }
            if rel_prefix.is_empty()
                && matches!(
                    name,
                    "inspection.log"
                        | "result.json"
                        | STEP_VERIFICATION_RECEIPT_FILE_NAME
                        | LEAN_AXIOMS_OUTPUT_FILE_NAME
                )
            {
                continue;
            }
            let is_tracked = name.ends_with(".lean")
                || matches!(
                    name,
                    "lakefile.lean"
                        | "lakefile.toml"
                        | "lake-manifest.json"
                        | "lean-toolchain"
                        | LEAN_FORMAL_TARGET_FILE_NAME
                );
            if !is_tracked {
                continue;
            }
            let bytes = read_confined_regular_file(canon_step, &path, &rel_path)?;
            out.insert(rel_path, compute_sha256_hex(&bytes));
        }
        Ok(())
    }
    let mut digests = BTreeMap::new();
    walk_dir(canon_step, canon_step, "", &mut digests)?;
    if digests.is_empty() {
        return Err(CoreError::Validation(
            "evidence_lean_sources_missing: lean step contains no tracked Lean source files".into(),
        ));
    }
    Ok(digests)
}

fn verify_step_verification_receipt(
    canon_step: &Path,
    step_dir: &str,
    result_val: &Value,
    log_sha256: &str,
) -> CoreResult<Option<String>> {
    let receipt_path = canon_step.join(STEP_VERIFICATION_RECEIPT_FILE_NAME);
    let receipt_file_exists = fs::symlink_metadata(&receipt_path).is_ok();
    let has_embedded_receipt = result_val
        .get("verification_receipt")
        .is_some_and(|v| !v.is_null())
        || result_val
            .get("receipt_sha256")
            .is_some_and(|v| !v.is_null());
    if !receipt_file_exists && !has_embedded_receipt {
        return Ok(None);
    }
    let receipt_bytes = read_confined_regular_file(
        canon_step,
        &receipt_path,
        STEP_VERIFICATION_RECEIPT_FILE_NAME,
    )?;
    let receipt_text = String::from_utf8(receipt_bytes).map_err(|err| {
        CoreError::Validation(format!(
            "evidence_receipt_invalid: step '{step_dir}' {STEP_VERIFICATION_RECEIPT_FILE_NAME} is invalid UTF-8: {err}"
        ))
    })?;
    let receipt_doc = parse_strict_json(&receipt_text, DEFAULT_JSON_MAX_DEPTH)?;
    let receipt_body = receipt_doc
        .get("receipt")
        .filter(|v| v.is_object())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "evidence_receipt_invalid: step '{step_dir}' {STEP_VERIFICATION_RECEIPT_FILE_NAME} missing object field 'receipt'"
            ))
        })?;
    let recorded_receipt_sha = receipt_doc
        .get("receipt_sha256")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "evidence_receipt_invalid: step '{step_dir}' {STEP_VERIFICATION_RECEIPT_FILE_NAME} missing string field 'receipt_sha256'"
            ))
        })?;
    validate_sha256_hex(recorded_receipt_sha)?;
    let computed_receipt_sha = compute_canonical_digest(receipt_body)?;
    if computed_receipt_sha != recorded_receipt_sha {
        return Err(CoreError::Validation(format!(
            "evidence_receipt_hash_mismatch: step '{step_dir}' receipt digest '{computed_receipt_sha}' does not match recorded '{recorded_receipt_sha}'"
        )));
    }
    if result_val.get("receipt_sha256").and_then(Value::as_str) != Some(recorded_receipt_sha) {
        return Err(CoreError::Validation(format!(
            "evidence_receipt_hash_mismatch: step '{step_dir}' result.json receipt_sha256 disagrees with {STEP_VERIFICATION_RECEIPT_FILE_NAME}"
        )));
    }
    if result_val.get("verification_receipt") != Some(receipt_body) {
        return Err(CoreError::Validation(format!(
            "evidence_receipt_mismatch: step '{step_dir}' result.json verification_receipt disagrees with {STEP_VERIFICATION_RECEIPT_FILE_NAME}"
        )));
    }
    if receipt_body.get("schema_version").and_then(Value::as_u64)
        != Some(STEP_VERIFICATION_RECEIPT_SCHEMA_VERSION)
    {
        return Err(CoreError::Validation(format!(
            "evidence_receipt_invalid: step '{step_dir}' receipt schema_version must be {STEP_VERIFICATION_RECEIPT_SCHEMA_VERSION}"
        )));
    }
    if receipt_body.get("runner").and_then(Value::as_str) != Some(STEP_VERIFICATION_RUNNER_ID) {
        return Err(CoreError::Validation(format!(
            "evidence_receipt_invalid: step '{step_dir}' receipt runner must be '{STEP_VERIFICATION_RUNNER_ID}'"
        )));
    }
    let kind = result_val.get("kind").and_then(Value::as_str).unwrap_or("");
    let result_exec_id = result_val
        .get("execution_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let receipt_exec_id = receipt_body
        .get("execution_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let result_standing = result_val
        .get("verifier_standing")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let receipt_standing = receipt_body
        .get("verifier_standing")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if result_exec_id.is_none()
        || result_exec_id != receipt_exec_id
        || !matches!(
            result_standing,
            Some(
                STEP_VERIFIER_STANDING_PRODUCTION
                    | STEP_VERIFIER_STANDING_HOST_LOCAL_UNISOLATED
                    | STEP_VERIFIER_STANDING_SIMULATED
            )
        )
        || result_standing != receipt_standing
    {
        return Err(CoreError::Validation(format!(
            "evidence_receipt_mismatch: step '{step_dir}' execution_id or verifier_standing missing or disagrees between result.json and {STEP_VERIFICATION_RECEIPT_FILE_NAME}"
        )));
    }
    if receipt_body.get("step") != result_val.get("step")
        || receipt_body.get("kind").and_then(Value::as_str) != Some(kind)
        || receipt_body.get("status") != result_val.get("status")
        || receipt_body.get("exit_code") != result_val.get("exit_code")
        || receipt_body.get("log_sha256").and_then(Value::as_str) != Some(log_sha256)
    {
        return Err(CoreError::Validation(format!(
            "evidence_receipt_mismatch: step '{step_dir}' receipt metadata disagrees with result.json or inspection.log"
        )));
    }
    let has_valid_command = receipt_body
        .get("command")
        .and_then(Value::as_array)
        .is_some_and(|cmds| {
            !cmds.is_empty()
                && cmds.iter().all(|entry| {
                    entry.as_array().is_some_and(|argv| {
                        !argv.is_empty()
                            && argv
                                .iter()
                                .all(|arg| arg.as_str().is_some_and(|s| !s.trim().is_empty()))
                    })
                })
        });
    if !has_valid_command {
        return Err(CoreError::Validation(format!(
            "evidence_receipt_invalid: step '{step_dir}' receipt missing valid non-empty command array"
        )));
    }
    let has_valid_toolchain = receipt_body
        .get("toolchain")
        .and_then(Value::as_object)
        .is_some_and(|tc| {
            tc.get("kind")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
        });
    if !has_valid_toolchain {
        return Err(CoreError::Validation(format!(
            "evidence_receipt_invalid: step '{step_dir}' receipt missing valid toolchain metadata"
        )));
    }
    let expected_input_name = match kind {
        "lean" => LEAN_AXIOMS_CHECK_FILE_NAME,
        "certificate" => "check.sh",
        other => {
            return Err(CoreError::Validation(format!(
                "evidence_kind_invalid: step '{step_dir}' has unsupported kind '{other}'"
            )));
        }
    };
    if receipt_body.get("checker_input").and_then(Value::as_str) != Some(expected_input_name) {
        return Err(CoreError::Validation(format!(
            "evidence_receipt_invalid: step '{step_dir}' receipt checker_input must be '{expected_input_name}'"
        )));
    }
    let recorded_input_sha = receipt_body
        .get("checker_input_sha256")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "evidence_receipt_invalid: step '{step_dir}' receipt missing string field 'checker_input_sha256'"
            ))
        })?;
    validate_sha256_hex(recorded_input_sha)?;
    let input_bytes = read_confined_regular_file(
        canon_step,
        &canon_step.join(expected_input_name),
        expected_input_name,
    )?;
    let actual_input_sha = compute_sha256_hex(&input_bytes);
    if actual_input_sha != recorded_input_sha {
        return Err(CoreError::Validation(format!(
            "evidence_checker_input_hash_mismatch: step '{step_dir}' {expected_input_name} sha256 '{actual_input_sha}' does not match receipt '{recorded_input_sha}'"
        )));
    }
    if kind == "lean" {
        if receipt_body
            .get("axioms_check_sha256")
            .and_then(Value::as_str)
            != Some(recorded_input_sha)
            || receipt_body.get("checked_declarations") != result_val.get("checked_declarations")
            || receipt_body.get("axioms") != result_val.get("axioms")
            || receipt_body.get("axiom_check_status") != result_val.get("axiom_check_status")
        {
            return Err(CoreError::Validation(format!(
                "evidence_receipt_mismatch: step '{step_dir}' lean receipt fields disagree with result.json"
            )));
        }
        let rec_out_sha = receipt_body
            .get("axioms_output_sha256")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "evidence_receipt_invalid: lean step '{step_dir}' receipt missing string field 'axioms_output_sha256'"
                ))
            })?;
        validate_sha256_hex(rec_out_sha)?;
        if result_val
            .get("axioms_output_sha256")
            .and_then(Value::as_str)
            != Some(rec_out_sha)
        {
            return Err(CoreError::Validation(format!(
                "evidence_receipt_mismatch: lean step '{step_dir}' result.json axioms_output_sha256 disagrees with receipt"
            )));
        }
        if receipt_body.get("formal_target") != result_val.get("formal_target")
            || receipt_body.get("formal_target_sha256") != result_val.get("formal_target_sha256")
            || receipt_body.get("lean_source_digests") != result_val.get("lean_source_digests")
        {
            return Err(CoreError::Validation(format!(
                "evidence_receipt_mismatch: lean step '{step_dir}' formal_target or lean_source_digests disagrees between result.json and receipt"
            )));
        }
    }
    Ok(Some(recorded_receipt_sha.to_string()))
}

#[derive(Debug, Clone)]
struct VerifiedStepOutcome {
    result: Value,
    registry_record: Option<Value>,
}

fn resolve_default_verifier_state_dir() -> CoreResult<PathBuf> {
    // P0-2: Derive default verifier authority root strictly from OS home directory,
    // never from ambient XDG_STATE_HOME which an untrusted caller/environment can redirect.
    let home = resolve_home_dir().ok_or_else(|| {
        CoreError::Validation(
            "evidence_verifier_unauthenticated: cannot determine home directory for verifier authority state".into(),
        )
    })?;
    Ok(home
        .join(".local")
        .join("state")
        .join("exactory")
        .join(VERIFIER_LEDGER_DIR_NAME))
}

fn canonicalize_best_effort(path: &Path) -> PathBuf {
    if let Ok(canon) = fs::canonicalize(path) {
        return canon;
    }
    let mut missing_tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cursor = path;
    while let Some(parent) = cursor.parent() {
        if let Some(name) = cursor.file_name() {
            missing_tail.push(name.to_os_string());
        }
        if let Ok(canon_parent) = fs::canonicalize(parent) {
            let mut out = canon_parent;
            for part in missing_tail.into_iter().rev() {
                out.push(part);
            }
            return out;
        }
        cursor = parent;
    }
    path.to_path_buf()
}

fn verify_private_owned_dir_metadata(path: &Path, label: &str) -> CoreResult<()> {
    let meta = fs::symlink_metadata(path).map_err(|e| CoreError::format_io(path, e))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(CoreError::Validation(format!(
            "evidence_verifier_untrusted_dir: {label} '{}' is not a regular non-symlink directory",
            path.display()
        )));
    }
    #[cfg(unix)]
    {
        let euid = rustix::process::geteuid().as_raw();
        if meta.uid() != euid {
            return Err(CoreError::Validation(format!(
                "evidence_verifier_untrusted_dir: {label} '{}' is owned by uid {}, expected {euid}",
                path.display(),
                meta.uid()
            )));
        }
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(CoreError::Validation(format!(
                "evidence_verifier_untrusted_dir: {label} '{}' has overly permissive mode 0o{mode:03o} (must be private 0o700)",
                path.display()
            )));
        }
    }
    Ok(())
}

fn verify_private_owned_file_metadata(path: &Path, label: &str) -> CoreResult<()> {
    let meta = fs::symlink_metadata(path).map_err(|e| CoreError::format_io(path, e))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(CoreError::Validation(format!(
            "evidence_verifier_unauthenticated: {label} '{}' is not a regular non-symlink file",
            path.display()
        )));
    }
    #[cfg(unix)]
    {
        let euid = rustix::process::geteuid().as_raw();
        if meta.uid() != euid {
            return Err(CoreError::Validation(format!(
                "evidence_verifier_unauthenticated: {label} '{}' is owned by uid {}, expected {euid}",
                path.display(),
                meta.uid()
            )));
        }
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(CoreError::Validation(format!(
                "evidence_verifier_unauthenticated: {label} '{}' has overly permissive mode 0o{mode:03o} (must not be group/world accessible)",
                path.display()
            )));
        }
    }
    Ok(())
}

fn validate_verifier_ancestors(canon_dir: &Path, is_explicit_override: bool) -> CoreResult<()> {
    if !is_explicit_override {
        let canon_temp = canonicalize_best_effort(&std::env::temp_dir());
        if canon_dir.starts_with(&canon_temp) {
            return Err(CoreError::Validation(format!(
                "evidence_verifier_untrusted_dir: default verifier state directory '{}' must not reside under system temp directory '{}'",
                canon_dir.display(),
                canon_temp.display()
            )));
        }
    }
    #[cfg(unix)]
    {
        for anc in canon_dir.ancestors() {
            if anc.as_os_str().is_empty() {
                break;
            }
            let meta = fs::symlink_metadata(anc).map_err(|e| CoreError::format_io(anc, e))?;
            let mode = meta.permissions().mode();
            if mode & 0o002 != 0 {
                let is_root_sticky_tmp =
                    is_explicit_override && (mode & 0o1000 != 0) && meta.uid() == 0;
                if !is_root_sticky_tmp {
                    return Err(CoreError::Validation(format!(
                        "evidence_verifier_untrusted_dir: verifier state ancestor '{}' is world-writable (mode 0o{:04o})",
                        anc.display(),
                        mode & 0o7777
                    )));
                }
            }
        }
    }
    Ok(())
}

fn reject_intermediate_symlinks_on_verifier_path(raw_dir: &Path) -> CoreResult<()> {
    let mut cursor = PathBuf::new();
    for comp in raw_dir.components() {
        cursor.push(comp.as_os_str());
        if matches!(comp, Component::RootDir | Component::Prefix(_)) {
            continue;
        }
        match fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    let is_allowed_os_compat_link = {
                        #[cfg(target_os = "macos")]
                        {
                            meta.uid() == 0
                                && matches!(cursor.to_str(), Some("/var" | "/tmp" | "/etc"))
                        }
                        #[cfg(not(target_os = "macos"))]
                        {
                            false
                        }
                    };
                    if !is_allowed_os_compat_link {
                        return Err(CoreError::Validation(format!(
                            "evidence_verifier_untrusted_dir: verifier state path '{}' traverses symlink component '{}'",
                            raw_dir.display(),
                            cursor.display()
                        )));
                    }
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => break,
            Err(err) => return Err(CoreError::format_io(&cursor, err)),
        }
    }
    Ok(())
}

fn find_enclosing_workspace_root(path: &Path) -> Option<PathBuf> {
    let canon = canonicalize_best_effort(path);
    for anc in canon.ancestors() {
        let store_path = anc.join(STORE_FILE_REL_PATH);
        if fs::symlink_metadata(&store_path)
            .is_ok_and(|meta| !meta.file_type().is_symlink() && meta.is_file())
        {
            return Some(anc.to_path_buf());
        }
    }
    None
}

fn validate_verifier_authority_dir(
    explicit_dir: Option<&Path>,
    forbidden_roots: &[&Path],
    create_if_missing: bool,
) -> CoreResult<Option<PathBuf>> {
    let (raw_dir, is_explicit) = match explicit_dir {
        Some(dir) => (dir.to_path_buf(), true),
        None => (resolve_default_verifier_state_dir()?, false),
    };
    if !raw_dir.is_absolute()
        || raw_dir
            .components()
            .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(CoreError::Validation(format!(
            "evidence_verifier_untrusted_dir: verifier state directory '{}' must be a clean absolute path",
            raw_dir.display()
        )));
    }
    reject_intermediate_symlinks_on_verifier_path(&raw_dir)?;
    let mut expanded_forbidden: Vec<PathBuf> = forbidden_roots
        .iter()
        .map(|p| canonicalize_best_effort(p))
        .collect();
    for root in forbidden_roots {
        if let Some(ws) = find_enclosing_workspace_root(root) {
            expanded_forbidden.push(ws);
        }
    }
    let pre_canon = canonicalize_best_effort(&raw_dir);
    for canon_forbidden in &expanded_forbidden {
        if pre_canon.starts_with(canon_forbidden) || canon_forbidden.starts_with(&pre_canon) {
            return Err(CoreError::Validation(format!(
                "evidence_verifier_untrusted_dir: verifier state directory '{}' overlaps controlled root '{}'",
                pre_canon.display(),
                canon_forbidden.display()
            )));
        }
    }
    match fs::symlink_metadata(&raw_dir) {
        Ok(_) => {
            verify_private_owned_dir_metadata(&raw_dir, "verifier state directory")?;
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            if !create_if_missing {
                return Ok(None);
            }
            if let Some(parent) = raw_dir.parent() {
                let deepest_existing = canonicalize_best_effort(parent);
                if deepest_existing.exists() {
                    validate_verifier_ancestors(&deepest_existing, is_explicit)?;
                }
            }
            ensure_private_dir(&raw_dir)?;
            verify_private_owned_dir_metadata(&raw_dir, "verifier state directory")?;
        }
        Err(err) => return Err(CoreError::format_io(&raw_dir, err)),
    }
    let canon_dir = fs::canonicalize(&raw_dir).map_err(|e| CoreError::format_io(&raw_dir, e))?;
    validate_verifier_ancestors(&canon_dir, is_explicit)?;
    for canon_forbidden in &expanded_forbidden {
        if canon_dir.starts_with(canon_forbidden) || canon_forbidden.starts_with(&canon_dir) {
            return Err(CoreError::Validation(format!(
                "evidence_verifier_untrusted_dir: canonical verifier state directory '{}' overlaps controlled root '{}'",
                canon_dir.display(),
                canon_forbidden.display()
            )));
        }
    }
    let ledger_dir = canon_dir.join(VERIFIED_STEPS_DIR_NAME);
    if fs::symlink_metadata(&ledger_dir).is_ok() {
        verify_private_owned_dir_metadata(&ledger_dir, "host verifier ledger directory")?;
    }
    Ok(Some(canon_dir))
}

fn compute_verifier_ledger_key(
    attack_root_canonical: &str,
    receipt_sha256: &str,
) -> CoreResult<String> {
    compute_canonical_digest(&json!({
        "attack_root_canonical": attack_root_canonical,
        "receipt_sha256": receipt_sha256,
    }))
}

fn load_or_init_verifier_key(
    verifier_dir: &Path,
    create_if_missing: bool,
) -> CoreResult<Option<hmac::Key>> {
    verify_private_owned_dir_metadata(verifier_dir, "verifier state directory")?;
    let key_path = verifier_dir.join(VERIFIER_KEY_FILE_NAME);
    if !create_if_missing {
        match fs::symlink_metadata(&key_path) {
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(CoreError::format_io(&key_path, err)),
        }
        verify_private_owned_file_metadata(&key_path, "verifier key")?;
        let bytes = read_regular_file_capped(&key_path, 64)?;
        if bytes.len() != 32 {
            return Err(CoreError::Validation(
                "evidence_verifier_unauthenticated: verifier key has invalid length".into(),
            ));
        }
        return Ok(Some(hmac::Key::new(hmac::HMAC_SHA256, &bytes)));
    }

    let lock_path = verifier_dir.join(VERIFIER_LOCK_FILE_NAME);
    let _lock_file = open_verifier_lock_file(&lock_path)?;
    if fs::symlink_metadata(&key_path).is_ok() {
        verify_private_owned_file_metadata(&key_path, "verifier key")?;
        let bytes = read_regular_file_capped(&key_path, 64)?;
        if bytes.len() != 32 {
            return Err(CoreError::Validation(
                "evidence_verifier_unauthenticated: verifier key has invalid length".into(),
            ));
        }
        return Ok(Some(hmac::Key::new(hmac::HMAC_SHA256, &bytes)));
    }
    let mut raw_key = [0u8; 32];
    SystemRandom::new().fill(&mut raw_key).map_err(|_| {
        CoreError::Validation(
            "evidence_verifier_unauthenticated: failed to generate verifier key entropy".into(),
        )
    })?;
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    opts.mode(0o600);
    let mut file = opts
        .open(&key_path)
        .map_err(|e| CoreError::format_io(&key_path, e))?;
    io::Write::write_all(&mut file, &raw_key).map_err(|e| CoreError::format_io(&key_path, e))?;
    file.sync_all()
        .map_err(|e| CoreError::format_io(&key_path, e))?;
    #[cfg(unix)]
    fs::set_permissions(&key_path, fs::Permissions::from_mode(0o400))
        .map_err(|e| CoreError::format_io(&key_path, e))?;
    Ok(Some(hmac::Key::new(hmac::HMAC_SHA256, &raw_key)))
}

fn open_verifier_lock_file(lock_path: &Path) -> CoreResult<File> {
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true);
    #[cfg(unix)]
    opts.mode(0o600);
    let file = opts
        .open(lock_path)
        .map_err(|e| CoreError::format_io(lock_path, e))?;
    #[cfg(unix)]
    rustix::fs::flock(&file, rustix::fs::FlockOperation::LockExclusive)
        .map_err(|e| CoreError::format_io(lock_path, io::Error::from(e)))?;
    Ok(file)
}

fn build_expected_step_verification_core(
    attack_root_canonical: &str,
    slug: &str,
    step_dir: &str,
    result_sha256: &str,
    receipt_sha256: &str,
    receipt_body: &Value,
) -> CoreResult<Value> {
    let receipt_obj = receipt_body.as_object().ok_or_else(|| {
        CoreError::Validation(
            "evidence_receipt_invalid: verification receipt body must be a JSON object".into(),
        )
    })?;
    let mut map = Map::new();
    map.insert(
        "schema_version".into(),
        json!(STEP_VERIFICATION_REGISTRY_SCHEMA_VERSION),
    );
    map.insert(
        "runner".into(),
        Value::String(STEP_VERIFICATION_RUNNER_ID.into()),
    );
    map.insert(
        "attack_root_canonical".into(),
        Value::String(attack_root_canonical.to_string()),
    );
    map.insert("slug".into(), Value::String(slug.to_string()));
    map.insert("step".into(), Value::String(step_dir.to_string()));
    map.insert(
        "receipt_sha256".into(),
        Value::String(receipt_sha256.to_string()),
    );
    map.insert(
        "result_sha256".into(),
        Value::String(result_sha256.to_string()),
    );
    for key in [
        "execution_id",
        "verifier_standing",
        "kind",
        "status",
        "exit_code",
        "log_sha256",
        "checker_input",
        "checker_input_sha256",
        "command",
        "toolchain",
    ] {
        let val = receipt_obj.get(key).ok_or_else(|| {
            CoreError::Validation(format!(
                "evidence_receipt_invalid: verification receipt missing required field '{key}'"
            ))
        })?;
        map.insert(key.into(), val.clone());
    }
    if receipt_obj.get("kind").and_then(Value::as_str) == Some("lean") {
        for key in [
            "axioms_check_sha256",
            "axioms_output_sha256",
            "checked_declarations",
            "axioms",
            "axiom_check_status",
            "formal_target",
            "formal_target_sha256",
            "target_check_decl",
            "target_check_source_sha256",
            "formal_semantics",
            "lean_source_digests",
        ] {
            let val = receipt_obj.get(key).ok_or_else(|| {
                CoreError::Validation(format!(
                    "evidence_receipt_invalid: lean verification receipt missing required field '{key}'"
                ))
            })?;
            map.insert(key.into(), val.clone());
        }
    }
    Ok(Value::Object(map))
}

fn extract_signed_step_verification_core(record: &Value) -> CoreResult<Value> {
    let obj = record.as_object().ok_or_else(|| {
        CoreError::Validation(
            "evidence_verifier_record_invalid: step verification record must be a JSON object"
                .into(),
        )
    })?;
    let mut map = Map::new();
    for key in [
        "schema_version",
        "runner",
        "attack_root_canonical",
        "slug",
        "step",
        "receipt_sha256",
        "result_sha256",
        "execution_id",
        "verifier_standing",
        "kind",
        "status",
        "exit_code",
        "log_sha256",
        "checker_input",
        "checker_input_sha256",
        "command",
        "toolchain",
    ] {
        let val = obj.get(key).ok_or_else(|| {
            CoreError::Validation(format!(
                "evidence_verifier_record_invalid: step verification record missing field '{key}'"
            ))
        })?;
        map.insert(key.into(), val.clone());
    }
    if obj.get("kind").and_then(Value::as_str) == Some("lean") {
        for key in [
            "axioms_check_sha256",
            "axioms_output_sha256",
            "checked_declarations",
            "axioms",
            "axiom_check_status",
            "formal_target",
            "formal_target_sha256",
            "target_check_decl",
            "target_check_source_sha256",
            "formal_semantics",
            "lean_source_digests",
        ] {
            let val = obj.get(key).ok_or_else(|| {
                CoreError::Validation(format!(
                    "evidence_verifier_record_invalid: lean step verification record missing field '{key}'"
                ))
            })?;
            map.insert(key.into(), val.clone());
        }
    }
    Ok(Value::Object(map))
}

fn compute_step_verification_mac_hex_with_domain(
    key: &hmac::Key,
    domain: &[u8],
    core_record: &Value,
) -> CoreResult<String> {
    let canonical = encode_canonical_json(core_record)?;
    let mut msg = Vec::with_capacity(domain.len() + canonical.len());
    msg.extend_from_slice(domain);
    msg.extend_from_slice(canonical.as_bytes());
    let tag = hmac::sign(key, &msg);
    Ok(hex::encode(tag.as_ref()))
}

fn validate_step_verification_toolchain(
    record: &Value,
    require_production: bool,
) -> CoreResult<()> {
    let tc = record
        .get("toolchain")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            CoreError::Validation(
                "evidence_verifier_record_invalid: verifier record missing toolchain object".into(),
            )
        })?;
    let kind = record.get("kind").and_then(Value::as_str).unwrap_or("");
    let prog = tc
        .get("program")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::Validation(
                "evidence_verifier_record_invalid: verifier toolchain missing program path".into(),
            )
        })?;
    let prog_sha = tc
        .get("program_sha256")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CoreError::Validation(
                "evidence_verifier_record_invalid: verifier toolchain missing program_sha256"
                    .into(),
            )
        })?;
    validate_sha256_hex(prog_sha)?;
    let verifier_bin = tc
        .get("verifier_binary")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::Validation(
                "evidence_verifier_record_invalid: verifier toolchain missing verifier_binary path"
                    .into(),
            )
        })?;
    let verifier_bin_sha = tc
        .get("verifier_binary_sha256")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CoreError::Validation(
                "evidence_verifier_record_invalid: verifier toolchain missing verifier_binary_sha256".into(),
            )
        })?;
    validate_sha256_hex(verifier_bin_sha)?;
    if !Path::new(verifier_bin).is_absolute() {
        return Err(CoreError::Validation(
            "evidence_verifier_record_invalid: verifier_binary must be an absolute canonical path"
                .into(),
        ));
    }
    if require_production {
        if !Path::new(prog).is_absolute() {
            return Err(CoreError::Validation(
                "evidence_verifier_record_invalid: production toolchain program must be an absolute canonical path".into(),
            ));
        }
        if tc.get("verifier_isolation").and_then(Value::as_str)
            != Some(VERIFIER_ISOLATION_OS_SANDBOX)
            || !matches!(
                tc.get("sandbox_backend").and_then(Value::as_str),
                Some(SANDBOX_BACKEND_MACOS | SANDBOX_BACKEND_LINUX_BWRAP)
            )
        {
            return Err(CoreError::Validation(
                "evidence_verifier_unisolated: production verifier standing requires verified OS filesystem sandbox isolation".into(),
            ));
        }
        if kind == "lean" {
            if tc.get("kind").and_then(Value::as_str) != Some("lean_lake") {
                return Err(CoreError::Validation(
                    "evidence_verifier_record_invalid: production lean toolchain kind must be 'lean_lake'".into(),
                ));
            }
            let lean_prog = tc
                .get("lean_program")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    CoreError::Validation(
                        "evidence_verifier_record_invalid: production lean toolchain missing lean_program path".into(),
                    )
                })?;
            if !Path::new(lean_prog).is_absolute() {
                return Err(CoreError::Validation(
                    "evidence_verifier_record_invalid: production lean_program must be an absolute canonical path".into(),
                ));
            }
            let lean_prog_sha = tc
                .get("lean_program_sha256")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    CoreError::Validation(
                        "evidence_verifier_record_invalid: production lean toolchain missing lean_program_sha256".into(),
                    )
                })?;
            validate_sha256_hex(lean_prog_sha)?;
            let lake_ver = tc
                .get("lake_version")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let lean_ver = tc
                .get("lean_version")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if !lake_ver.contains("Lake version ") || !lean_ver.contains("Lean (version ") {
                return Err(CoreError::Validation(
                    "evidence_verifier_record_invalid: production lean toolchain missing verified lake_version and lean_version".into(),
                ));
            }
        } else if kind == "certificate"
            && tc.get("kind").and_then(Value::as_str) != Some("posix_sh")
        {
            return Err(CoreError::Validation(
                "evidence_verifier_record_invalid: production certificate toolchain kind must be 'posix_sh'".into(),
            ));
        }
    }
    Ok(())
}

pub(crate) fn verify_authenticated_step_verification_record_in_verifier_dir(
    record: &Value,
    expected_attack_root_opt: Option<&str>,
    require_production: bool,
    verifier_dir_opt: Option<&Path>,
) -> CoreResult<()> {
    let core = extract_signed_step_verification_core(record)?;
    if core.get("schema_version").and_then(Value::as_u64)
        != Some(STEP_VERIFICATION_REGISTRY_SCHEMA_VERSION)
        || core.get("runner").and_then(Value::as_str) != Some(STEP_VERIFICATION_RUNNER_ID)
    {
        return Err(CoreError::Validation(
            "evidence_verifier_record_invalid: verifier record has invalid schema_version or runner"
                .into(),
        ));
    }
    let standing = core
        .get("verifier_standing")
        .and_then(Value::as_str)
        .unwrap_or("");
    if !matches!(
        standing,
        STEP_VERIFIER_STANDING_PRODUCTION
            | STEP_VERIFIER_STANDING_HOST_LOCAL_UNISOLATED
            | STEP_VERIFIER_STANDING_SIMULATED
    ) {
        return Err(CoreError::Validation(
            "evidence_verifier_record_invalid: verifier record has unrecognized verifier_standing"
                .into(),
        ));
    }
    if require_production && standing != STEP_VERIFIER_STANDING_PRODUCTION {
        return Err(CoreError::Validation(format!(
            "evidence_verifier_non_production: verifier standing '{standing}' is not '{STEP_VERIFIER_STANDING_PRODUCTION}'"
        )));
    }
    let exec_id = core
        .get("execution_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::Validation(
                "evidence_verifier_record_invalid: verifier record missing execution_id".into(),
            )
        })?;
    let _ = exec_id;
    let attack_root_canon = core
        .get("attack_root_canonical")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::Validation(
                "evidence_verifier_record_invalid: verifier record missing attack_root_canonical"
                    .into(),
            )
        })?;
    if let Some(expected_root) = expected_attack_root_opt
        && attack_root_canon != expected_root
    {
        return Err(CoreError::Validation(format!(
            "evidence_verifier_record_mismatch: verifier record attack_root '{attack_root_canon}' disagrees with '{expected_root}'"
        )));
    }
    let receipt_sha = core
        .get("receipt_sha256")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CoreError::Validation(
                "evidence_verifier_record_invalid: verifier record missing receipt_sha256".into(),
            )
        })?;
    validate_sha256_hex(receipt_sha)?;
    let result_sha = core
        .get("result_sha256")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CoreError::Validation(
                "evidence_verifier_record_invalid: verifier record missing result_sha256".into(),
            )
        })?;
    validate_sha256_hex(result_sha)?;
    if core.get("kind").and_then(Value::as_str) == Some("lean") {
        let ft = core.get("formal_target").ok_or_else(|| {
            CoreError::Validation(
                "evidence_formal_target_missing: lean verifier record missing formal_target".into(),
            )
        })?;
        let canonical_ft = canonicalize_formal_target(ft, None, None)?;
        if encode_canonical_json(ft)? != encode_canonical_json(&canonical_ft)? {
            return Err(CoreError::Validation(
                "evidence_formal_target_invalid: lean verifier record formal_target is not canonical".into(),
            ));
        }
        let ft_sha = core
            .get("formal_target_sha256")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                CoreError::Validation(
                    "evidence_formal_target_missing: lean verifier record missing formal_target_sha256".into(),
                )
            })?;
        validate_sha256_hex(ft_sha)?;
        let tc_decl = core
            .get("target_check_decl")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| s.starts_with("exactory_target_check_"))
            .ok_or_else(|| {
                CoreError::Validation(
                    "evidence_verifier_record_invalid: lean verifier record missing valid target_check_decl".into(),
                )
            })?;
        let _ = tc_decl;
        let tc_src_sha = core
            .get("target_check_source_sha256")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                CoreError::Validation(
                    "evidence_verifier_record_invalid: lean verifier record missing target_check_source_sha256".into(),
                )
            })?;
        validate_sha256_hex(tc_src_sha)?;
        let expected_prem_count = core
            .pointer("/formal_target/premise_targets")
            .and_then(Value::as_array)
            .map(Vec::len)
            .unwrap_or(0);
        let expected_lean_sha = core
            .pointer("/toolchain/lean_program_sha256")
            .and_then(Value::as_str);
        let is_passing_production_lean = standing == STEP_VERIFIER_STANDING_PRODUCTION
            && core.get("status").and_then(Value::as_str) == Some("pass");
        match core.get("formal_semantics") {
            Some(Value::Null) if !is_passing_production_lean => {}
            Some(fs_val) => {
                let _ = validate_formal_semantics_value(
                    fs_val,
                    expected_lean_sha,
                    Some(expected_prem_count),
                )?;
            }
            None => {
                return Err(CoreError::Validation(
                    "evidence_formal_semantics_missing: lean verifier record missing formal_semantics".into(),
                ));
            }
        }
        let src_digests = core
            .get("lean_source_digests")
            .and_then(Value::as_object)
            .filter(|m| !m.is_empty())
            .ok_or_else(|| {
                CoreError::Validation(
                    "evidence_lean_sources_missing: lean verifier record missing lean_source_digests".into(),
                )
            })?;
        for (rel, sha_val) in src_digests {
            let sha = sha_val.as_str().ok_or_else(|| {
                CoreError::Validation(format!(
                    "evidence_verifier_record_invalid: lean_source_digests['{rel}'] must be a string"
                ))
            })?;
            validate_sha256_hex(sha)?;
        }
    }
    validate_step_verification_toolchain(
        &core,
        require_production || standing == STEP_VERIFIER_STANDING_PRODUCTION,
    )?;

    let mac_hex = record
        .get("issuance_mac_sha256")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CoreError::Validation(
                "evidence_verifier_unauthenticated: step verification record missing issuance_mac_sha256".into(),
            )
        })?;
    validate_sha256_hex(mac_hex)?;
    let mac_bytes = hex::decode(mac_hex).map_err(|_| {
        CoreError::Validation(
            "evidence_verifier_unauthenticated: invalid issuance_mac_sha256 hex".into(),
        )
    })?;
    let mut forbidden_roots: Vec<&Path> = vec![Path::new(attack_root_canon)];
    if let Some(exp_root) = expected_attack_root_opt {
        forbidden_roots.push(Path::new(exp_root));
    }
    let base_verifier_dir =
        validate_verifier_authority_dir(verifier_dir_opt, &forbidden_roots, false)?.ok_or_else(
            || {
                CoreError::Validation(
                    "evidence_verifier_unauthenticated: trusted verifier state directory is absent on this host".into(),
                )
            },
        )?;
    // P0-2: Simulated/non-production records use a completely isolated authority subdirectory
    // and separate HMAC domain prefix so simulated runs never share production signing keys.
    let (authority_dir, mac_domain) = if standing == STEP_VERIFIER_STANDING_PRODUCTION {
        (base_verifier_dir, VERIFIER_MAC_DOMAIN_PREFIX)
    } else {
        let sim_dir = base_verifier_dir.join(VERIFIER_SIMULATED_SUBDIR_NAME);
        verify_private_owned_dir_metadata(&sim_dir, "simulated verifier authority directory")
            .map_err(|_| {
                CoreError::Validation(
                    "evidence_verifier_unauthenticated: simulated verifier authority directory is absent or untrusted".into(),
                )
            })?;
        (sim_dir, VERIFIER_SIMULATED_MAC_DOMAIN_PREFIX)
    };
    let key = load_or_init_verifier_key(&authority_dir, false)?.ok_or_else(|| {
        CoreError::Validation(
            "evidence_verifier_unauthenticated: trusted verifier signing key is absent on this host"
                .into(),
        )
    })?;
    let canonical_core = encode_canonical_json(&core)?;
    let mut msg = Vec::with_capacity(mac_domain.len() + canonical_core.len());
    msg.extend_from_slice(mac_domain);
    msg.extend_from_slice(canonical_core.as_bytes());
    hmac::verify(&key, &msg, &mac_bytes).map_err(|_| {
        CoreError::Validation(
            "evidence_verifier_unauthenticated: step verification issuance_mac_sha256 failed HMAC verification".into(),
        )
    })?;

    // Independently require byte-identical authoritative entry in host verifier ledger outside workspace/attack tree (P0-2).
    let ledger_dir = authority_dir.join(VERIFIED_STEPS_DIR_NAME);
    verify_private_owned_dir_metadata(&ledger_dir, "host verifier ledger directory").map_err(
        |_| {
            CoreError::Validation(
                "evidence_verifier_record_missing: authoritative host verifier ledger directory is absent or untrusted".into(),
            )
        },
    )?;
    let canon_ledger_dir =
        fs::canonicalize(&ledger_dir).map_err(|e| CoreError::format_io(&ledger_dir, e))?;
    let ledger_key = compute_verifier_ledger_key(attack_root_canon, receipt_sha)?;
    let ledger_file_name = format!("{ledger_key}.json");
    let ledger_path = canon_ledger_dir.join(&ledger_file_name);
    let entry_meta = fs::symlink_metadata(&ledger_path).map_err(|_| {
        CoreError::Validation(format!(
            "evidence_verifier_record_missing: no authoritative host verifier ledger record for receipt '{receipt_sha}'"
        ))
    })?;
    if entry_meta.file_type().is_symlink() || !entry_meta.is_file() {
        return Err(CoreError::Validation(
            "evidence_verifier_unauthenticated: host verifier ledger entry is not a regular file"
                .into(),
        ));
    }
    verify_private_owned_file_metadata(&ledger_path, "host verifier ledger entry")?;
    let ledger_bytes =
        read_confined_regular_file(&canon_ledger_dir, &ledger_path, &ledger_file_name)?;
    let ledger_text = String::from_utf8(ledger_bytes).map_err(|e| {
        CoreError::Validation(format!(
            "evidence_verifier_record_invalid: host verifier ledger entry invalid UTF-8: {e}"
        ))
    })?;
    let ledger_doc = parse_strict_json(&ledger_text, DEFAULT_JSON_MAX_DEPTH)?;
    let ledger_core = extract_signed_step_verification_core(&ledger_doc)?;
    if encode_canonical_json(&ledger_core)? != canonical_core
        || ledger_doc
            .get("issuance_mac_sha256")
            .and_then(Value::as_str)
            != Some(mac_hex)
    {
        return Err(CoreError::Validation(format!(
            "evidence_verifier_record_mismatch: step verification record disagrees with authoritative host verifier ledger for receipt '{receipt_sha}'"
        )));
    }
    Ok(())
}

fn resolve_verified_step_registry_record(
    attack_root: &Path,
    slug_opt: Option<&str>,
    step_dir: &str,
    result_sha256: &str,
    receipt_sha256: &str,
    result_val: &Value,
    verifier_dir_opt: Option<&Path>,
) -> CoreResult<Option<Value>> {
    validate_sha256_hex(receipt_sha256)?;
    let search_dir = attack_root.join(".search");
    let search_meta = match fs::symlink_metadata(&search_dir) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(CoreError::format_io(&search_dir, err)),
    };
    if search_meta.file_type().is_symlink() || !search_meta.is_dir() {
        return Err(CoreError::Validation(
            "evidence_verifier_record_invalid: .search directory is not a confined directory"
                .into(),
        ));
    }
    let reg_dir = search_dir.join(VERIFIED_STEPS_DIR_NAME);
    let reg_meta = match fs::symlink_metadata(&reg_dir) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(CoreError::format_io(&reg_dir, err)),
    };
    if reg_meta.file_type().is_symlink() || !reg_meta.is_dir() {
        return Err(CoreError::Validation(
            "evidence_verifier_record_invalid: .search/verified-steps is not a confined directory"
                .into(),
        ));
    }
    let canon_reg_dir =
        fs::canonicalize(&reg_dir).map_err(|e| CoreError::format_io(&reg_dir, e))?;
    let file_name = format!("{receipt_sha256}.json");
    let rec_path = canon_reg_dir.join(&file_name);
    let rec_meta = match fs::symlink_metadata(&rec_path) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(CoreError::format_io(&rec_path, err)),
    };
    if rec_meta.file_type().is_symlink() || !rec_meta.is_file() {
        return Err(CoreError::Validation(format!(
            "evidence_verifier_record_invalid: verifier record '{file_name}' is not a regular file"
        )));
    }
    let bytes = read_confined_regular_file(&canon_reg_dir, &rec_path, &file_name)?;
    let text = String::from_utf8(bytes).map_err(|err| {
        CoreError::Validation(format!(
            "evidence_verifier_record_invalid: verifier record '{file_name}' is invalid UTF-8: {err}"
        ))
    })?;
    let rec = parse_strict_json(&text, DEFAULT_JSON_MAX_DEPTH)?;
    let canon_attack_root = fs::canonicalize(attack_root)
        .unwrap_or_else(|_| attack_root.to_path_buf())
        .display()
        .to_string();
    let receipt_body = result_val
        .get("verification_receipt")
        .filter(|v| v.is_object())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "evidence_receipt_invalid: step '{step_dir}' result.json missing verification_receipt object"
            ))
        })?;
    let receipt_slug = receipt_body
        .get("slug")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "evidence_receipt_invalid: step '{step_dir}' verification_receipt missing slug"
            ))
        })?;
    if let Some(expected_slug) = slug_opt
        && receipt_slug != expected_slug
    {
        return Err(CoreError::Validation(format!(
            "evidence_verifier_record_mismatch: step '{step_dir}' receipt slug '{receipt_slug}' disagrees with expected '{expected_slug}'"
        )));
    }
    // P0-1: Construct exact expected registry core from verified receipt + digests and require
    // canonical equality (including execution_id, verifier_standing, slug, step, and toolchain)
    // across result.json, verification-receipt.json, local registry, and external ledger.
    let expected_core = build_expected_step_verification_core(
        &canon_attack_root,
        receipt_slug,
        step_dir,
        result_sha256,
        receipt_sha256,
        receipt_body,
    )?;
    let actual_core = extract_signed_step_verification_core(&rec)?;
    if encode_canonical_json(&actual_core)? != encode_canonical_json(&expected_core)? {
        return Err(CoreError::Validation(format!(
            "evidence_verifier_record_mismatch: verifier record '{file_name}' disagrees with verified receipt/result metadata for step '{step_dir}'"
        )));
    }
    if rec.get("execution_id") != result_val.get("execution_id")
        || rec.get("verifier_standing") != result_val.get("verifier_standing")
        || rec.get("step").and_then(Value::as_str) != Some(step_dir)
        || rec.get("slug").and_then(Value::as_str) != Some(receipt_slug)
    {
        return Err(CoreError::Validation(format!(
            "evidence_verifier_record_mismatch: verifier record '{file_name}' execution_id/standing/identity disagrees with result.json for step '{step_dir}'"
        )));
    }
    // P0-2: Authenticate issuance MAC and verify exact presence in the external host ledger.
    verify_authenticated_step_verification_record_in_verifier_dir(
        &rec,
        Some(&canon_attack_root),
        false,
        verifier_dir_opt,
    )?;
    Ok(Some(rec))
}

fn verify_single_step_dir(
    attack_root_opt: Option<&Path>,
    slug_opt: Option<&str>,
    canon_det_root: &Path,
    step_dir: &str,
    verifier_dir_opt: Option<&Path>,
) -> CoreResult<(StepEvidencePointer, VerifiedStepOutcome)> {
    let canon_step = canonicalize_confined_step_dir(canon_det_root, step_dir)?;
    let result_bytes =
        read_confined_regular_file(&canon_step, &canon_step.join("result.json"), "result.json")?;
    let log_bytes = read_confined_regular_file(
        &canon_step,
        &canon_step.join("inspection.log"),
        "inspection.log",
    )?;
    let result_sha256 = compute_sha256_hex(&result_bytes);
    let result_text = String::from_utf8(result_bytes).map_err(|err| {
        CoreError::Validation(format!(
            "evidence_invalid_json: step '{step_dir}' result.json is invalid UTF-8: {err}"
        ))
    })?;
    let result_val = parse_strict_json(&result_text, DEFAULT_JSON_MAX_DEPTH)?;
    let recorded_log_sha = result_val
        .get("log_sha256")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "evidence_log_hash_missing: step '{step_dir}' result.json missing string field 'log_sha256'"
            ))
        })?;
    let log_sha256 = compute_sha256_hex(&log_bytes);
    if log_sha256 != recorded_log_sha {
        return Err(CoreError::Validation(format!(
            "evidence_log_hash_mismatch: step '{step_dir}' inspection.log sha256 '{log_sha256}' does not match recorded '{recorded_log_sha}'"
        )));
    }
    let kind = result_val.get("kind").and_then(Value::as_str).unwrap_or("");
    let status = result_val
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("");
    if kind == "lean" {
        let recorded_axioms_sha = result_val
            .get("axioms_check_sha256")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "evidence_missing_axioms_sha: lean step '{step_dir}' result.json missing string field 'axioms_check_sha256'"
                ))
            })?;
        validate_sha256_hex(recorded_axioms_sha)?;
        let axioms_bytes = read_confined_regular_file(
            &canon_step,
            &canon_step.join(LEAN_AXIOMS_CHECK_FILE_NAME),
            LEAN_AXIOMS_CHECK_FILE_NAME,
        )?;
        let actual_axioms_sha = compute_sha256_hex(&axioms_bytes);
        if actual_axioms_sha != recorded_axioms_sha {
            return Err(CoreError::Validation(format!(
                "evidence_axioms_hash_mismatch: step '{step_dir}' {LEAN_AXIOMS_CHECK_FILE_NAME} sha256 '{actual_axioms_sha}' does not match recorded '{recorded_axioms_sha}'"
            )));
        }
        let axioms_text = String::from_utf8(axioms_bytes).map_err(|err| {
            CoreError::Validation(format!(
                "evidence_axioms_invalid: step '{step_dir}' {LEAN_AXIOMS_CHECK_FILE_NAME} is invalid UTF-8: {err}"
            ))
        })?;
        let axiom_stdout_bytes = if let Some(expected_out_sha) = result_val
            .get("axioms_output_sha256")
            .and_then(Value::as_str)
        {
            validate_sha256_hex(expected_out_sha)?;
            let out_bytes = read_confined_regular_file(
                &canon_step,
                &canon_step.join(LEAN_AXIOMS_OUTPUT_FILE_NAME),
                LEAN_AXIOMS_OUTPUT_FILE_NAME,
            )?;
            let actual_out_sha = compute_sha256_hex(&out_bytes);
            if actual_out_sha != expected_out_sha {
                return Err(CoreError::Validation(format!(
                    "evidence_axioms_output_hash_mismatch: step '{step_dir}' {LEAN_AXIOMS_OUTPUT_FILE_NAME} sha256 '{actual_out_sha}' does not match recorded '{expected_out_sha}'"
                )));
            }
            out_bytes
        } else {
            log_bytes.clone()
        };
        if matches!(status, "pass" | "evidence") {
            if !axioms_text.contains("#print axioms") {
                return Err(CoreError::Validation(format!(
                    "evidence_axioms_invalid: step '{step_dir}' {LEAN_AXIOMS_CHECK_FILE_NAME} must contain '#print axioms'"
                )));
            }
            if has_lean_stderr_error(&log_bytes) {
                return Err(CoreError::Validation(format!(
                    "evidence_lean_output_mismatch: step '{step_dir}' inspection.log contains Lean error diagnostics incompatible with status '{status}'"
                )));
            }
            let expected_decls =
                parse_required_step_string_array(&result_val, "checked_declarations", step_dir)?;
            let expected_axioms =
                parse_required_step_string_array(&result_val, "axioms", step_dir)?;
            let out_text = String::from_utf8_lossy(&axiom_stdout_bytes);
            let parsed_out = parse_lean_axiom_output(&out_text);
            if parsed_out.checked_declarations != expected_decls
                || parsed_out.axioms != expected_axioms
            {
                return Err(CoreError::Validation(format!(
                    "evidence_lean_output_mismatch: step '{step_dir}' captured Lean axiom output does not match recorded checked_declarations/axioms"
                )));
            }
            if let Some(recorded_ft) = result_val.get("formal_target").filter(|v| !v.is_null()) {
                let recorded_ft_sha = result_val
                    .get("formal_target_sha256")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        CoreError::Validation(format!(
                            "evidence_formal_target_missing: lean step '{step_dir}' result.json missing formal_target_sha256"
                        ))
                    })?;
                validate_sha256_hex(recorded_ft_sha)?;
                let (live_ft, live_ft_sha) =
                    read_and_parse_step_formal_target(&canon_step, step_dir)?;
                if live_ft_sha != recorded_ft_sha
                    || encode_canonical_json(&live_ft)? != encode_canonical_json(recorded_ft)?
                {
                    return Err(CoreError::Validation(format!(
                        "evidence_formal_target_mismatch: lean step '{step_dir}' {LEAN_FORMAL_TARGET_FILE_NAME} drifted from verified result"
                    )));
                }
                let expected_decl = live_ft
                    .get("declaration")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if !expected_decls.iter().any(|d| d == expected_decl) {
                    return Err(CoreError::Validation(format!(
                        "evidence_formal_target_mismatch: lean step '{step_dir}' checked_declarations does not include formal_target declaration '{expected_decl}'"
                    )));
                }
            }
            if let Some(recorded_sources) = result_val
                .get("lean_source_digests")
                .and_then(Value::as_object)
            {
                let live_sources = collect_confined_lean_source_digests(&canon_step)?;
                let recorded_map: BTreeMap<String, String> = recorded_sources
                    .iter()
                    .map(|(k, v)| {
                        let sha = v.as_str().ok_or_else(|| {
                            CoreError::Validation(format!(
                                "evidence_verifier_record_invalid: step '{step_dir}' lean_source_digests['{k}'] must be a string"
                            ))
                        })?;
                        validate_sha256_hex(sha)?;
                        Ok((k.clone(), sha.to_string()))
                    })
                    .collect::<CoreResult<BTreeMap<String, String>>>()?;
                if live_sources != recorded_map {
                    return Err(CoreError::Validation(format!(
                        "evidence_lean_source_drift: lean step '{step_dir}' source files changed since verification"
                    )));
                }
            }
        }
    }
    let receipt_sha256 =
        verify_step_verification_receipt(&canon_step, step_dir, &result_val, &log_sha256)?;
    let registry_record = match (attack_root_opt, receipt_sha256.as_deref()) {
        (Some(aroot), Some(rsha)) => resolve_verified_step_registry_record(
            aroot,
            slug_opt,
            step_dir,
            &result_sha256,
            rsha,
            &result_val,
            verifier_dir_opt,
        )?,
        _ => None,
    };
    Ok((
        StepEvidencePointer {
            step_dir: step_dir.to_string(),
            result_sha256,
            log_sha256,
            receipt_sha256,
        },
        VerifiedStepOutcome {
            result: result_val,
            registry_record,
        },
    ))
}

fn compute_confined_result_sha_if_regular(canon_det_root: &Path, step_dir: &str) -> Option<String> {
    let canon_step = canonicalize_confined_step_dir(canon_det_root, step_dir).ok()?;
    let bytes =
        read_confined_regular_file(&canon_step, &canon_step.join("result.json"), "result.json")
            .ok()?;
    Some(compute_sha256_hex(&bytes))
}

fn verify_confined_step_evidence_with_results(
    attack_root_opt: Option<&Path>,
    attack_dir: &Path,
    evidence_digests: &[String],
    evidence_artifacts: Option<&[StepEvidencePointer]>,
    verifier_dir_opt: Option<&Path>,
) -> CoreResult<(VerifiedStepEvidence, Vec<VerifiedStepOutcome>)> {
    if evidence_digests.is_empty() {
        return Err(CoreError::Validation(
            "evidence_missing: at least one evidence_digest is required".into(),
        ));
    }
    for digest in evidence_digests {
        validate_sha256_hex(digest)?;
    }
    let canon_det_root = canonicalize_deterministic_root(attack_dir)?;
    let derived_root = attack_root_opt.or_else(|| attack_dir.parent());
    let slug_opt = derived_root.and_then(|root| {
        if attack_dir == root {
            None
        } else {
            attack_dir.file_name().and_then(|s| s.to_str())
        }
    });
    let needed: BTreeSet<&str> = evidence_digests.iter().map(String::as_str).collect();
    let mut entries = Vec::new();
    let mut results = Vec::new();
    let mut seen_steps = BTreeSet::new();
    let mut resolved_by_digest: BTreeMap<String, (StepEvidencePointer, VerifiedStepOutcome)> =
        BTreeMap::new();

    if let Some(pointers) = evidence_artifacts {
        let mut seen_canon_steps = BTreeSet::new();
        for ptr in pointers {
            let trimmed_step = ptr.step_dir.trim();
            if trimmed_step != ptr.step_dir {
                return Err(CoreError::Validation(format!(
                    "evidence_path_invalid: step_dir '{}' must not contain leading or trailing whitespace",
                    ptr.step_dir
                )));
            }
            if !seen_steps.insert(ptr.step_dir.clone()) {
                return Err(CoreError::Validation(format!(
                    "evidence_duplicate_step_dir: duplicate step_dir '{}' in evidence_artifacts",
                    ptr.step_dir
                )));
            }
            validate_sha256_hex(&ptr.result_sha256)?;
            validate_sha256_hex(&ptr.log_sha256)?;
            let canon_step = canonicalize_confined_step_dir(&canon_det_root, &ptr.step_dir)?;
            if !seen_canon_steps.insert(canon_step) {
                return Err(CoreError::Validation(format!(
                    "evidence_duplicate_step_dir: duplicate canonical step_dir '{}' in evidence_artifacts",
                    ptr.step_dir
                )));
            }
            let (actual_ptr, outcome) = verify_single_step_dir(
                derived_root,
                slug_opt,
                &canon_det_root,
                &ptr.step_dir,
                verifier_dir_opt,
            )?;
            if actual_ptr.result_sha256 != ptr.result_sha256 {
                return Err(CoreError::Validation(format!(
                    "evidence_result_hash_mismatch: step '{}' result.json sha256 '{}' does not match declared '{}'",
                    ptr.step_dir, actual_ptr.result_sha256, ptr.result_sha256
                )));
            }
            if actual_ptr.log_sha256 != ptr.log_sha256 {
                return Err(CoreError::Validation(format!(
                    "evidence_log_hash_mismatch: step '{}' inspection.log sha256 '{}' does not match declared '{}'",
                    ptr.step_dir, actual_ptr.log_sha256, ptr.log_sha256
                )));
            }
            if let Some(ref declared_receipt_sha) = ptr.receipt_sha256 {
                validate_sha256_hex(declared_receipt_sha)?;
                if actual_ptr.receipt_sha256.as_deref() != Some(declared_receipt_sha.as_str()) {
                    return Err(CoreError::Validation(format!(
                        "evidence_receipt_hash_mismatch: step '{}' verification receipt sha256 {:?} does not match declared '{}'",
                        ptr.step_dir, actual_ptr.receipt_sha256, declared_receipt_sha
                    )));
                }
            }
            if !needed.contains(actual_ptr.result_sha256.as_str()) {
                return Err(CoreError::Validation(format!(
                    "evidence_unexpected_artifact: step '{}' digest '{}' is not referenced in evidence_digests",
                    ptr.step_dir, actual_ptr.result_sha256
                )));
            }
            entries.push(actual_ptr.clone());
            results.push(outcome.clone());
            resolved_by_digest
                .entry(actual_ptr.result_sha256.clone())
                .or_insert((actual_ptr, outcome));
        }
        for digest in evidence_digests {
            if !resolved_by_digest.contains_key(digest.as_str()) {
                return Err(CoreError::Validation(format!(
                    "evidence_digest_unverified: digest '{digest}' is not covered by evidence_artifacts"
                )));
            }
        }
        return Ok((VerifiedStepEvidence { entries }, results));
    }

    let mut step_names = Vec::new();
    let dir_entries =
        fs::read_dir(&canon_det_root).map_err(|err| CoreError::format_io(&canon_det_root, err))?;
    for entry in dir_entries {
        let entry = entry.map_err(|err| CoreError::format_io(&canon_det_root, err))?;
        let file_type = entry
            .file_type()
            .map_err(|err| CoreError::format_io(&entry.path(), err))?;
        if file_type.is_symlink() || !file_type.is_dir() {
            continue;
        }
        if let Some(name) = entry.file_name().to_str() {
            step_names.push(name.to_string());
        }
    }
    step_names.sort();

    let mut digest_errors: BTreeMap<String, CoreError> = BTreeMap::new();
    for step_name in step_names {
        match verify_single_step_dir(
            derived_root,
            slug_opt,
            &canon_det_root,
            &step_name,
            verifier_dir_opt,
        ) {
            Ok((ptr, outcome)) => {
                resolved_by_digest
                    .entry(ptr.result_sha256.clone())
                    .or_insert((ptr, outcome));
            }
            Err(err) => {
                if let Some(raw_sha) =
                    compute_confined_result_sha_if_regular(&canon_det_root, &step_name)
                    && needed.contains(raw_sha.as_str())
                {
                    digest_errors.entry(raw_sha).or_insert(err);
                }
            }
        }
    }

    for digest in evidence_digests {
        if let Some((ptr, outcome)) = resolved_by_digest.get(digest.as_str()) {
            if seen_steps.insert(ptr.step_dir.clone()) {
                entries.push(ptr.clone());
                results.push(outcome.clone());
            }
        } else if let Some(err) = digest_errors.remove(digest.as_str()) {
            return Err(err);
        } else {
            return Err(CoreError::Validation(format!(
                "evidence_digest_unverified: no verified deterministic step matches digest '{digest}'"
            )));
        }
    }
    Ok((VerifiedStepEvidence { entries }, results))
}

pub fn verify_confined_step_evidence(
    attack_dir: &Path,
    evidence_digests: &[String],
    evidence_artifacts: Option<&[StepEvidencePointer]>,
) -> CoreResult<VerifiedStepEvidence> {
    let (verified, _) = verify_confined_step_evidence_with_results(
        None,
        attack_dir,
        evidence_digests,
        evidence_artifacts,
        None,
    )?;
    Ok(verified)
}

fn is_regular_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| !meta.file_type().is_symlink() && meta.is_dir())
}

fn resolve_candidate_evidence_attack_dirs(
    attack_root: &Path,
    state: &ControllerState,
    ckpt: &Value,
) -> Vec<PathBuf> {
    let recorded_slug = ckpt
        .get("node_id")
        .and_then(Value::as_str)
        .and_then(|node_id| state.nodes.get(node_id))
        .and_then(|node| node.get("slug"))
        .and_then(Value::as_str)
        .filter(|slug| is_valid_step_dir_name(slug));
    if let Some(slug) = recorded_slug {
        // Managed node checkpoints resolve evidence exclusively inside the owning node directory (P0-2).
        return vec![attack_root.join(slug)];
    }
    let mut dirs = Vec::new();
    if is_regular_dir(&attack_root.join("deterministic")) {
        dirs.push(attack_root.to_path_buf());
    }
    dirs
}

fn parse_evidence_digests_field(raw: Option<&Value>) -> CoreResult<Vec<String>> {
    match raw {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str().map(str::to_string).ok_or_else(|| {
                    CoreError::Validation(
                        "checkpoint.evidence_digests must contain only strings".into(),
                    )
                })
            })
            .collect(),
        Some(_) => Err(CoreError::Validation(
            "checkpoint.evidence_digests must be an array of strings".into(),
        )),
    }
}

fn extract_optional_step_pointers(
    raw: Option<&Value>,
    field_label: &str,
) -> CoreResult<Option<Vec<StepEvidencePointer>>> {
    match raw {
        None | Some(Value::Null) => Ok(None),
        Some(value) => serde_json::from_value::<Vec<StepEvidencePointer>>(value.clone())
            .map(Some)
            .map_err(|err| CoreError::Validation(format!("{field_label} is invalid: {err}"))),
    }
}

fn resolve_evidence_error_priority(err: &CoreError) -> u8 {
    match err {
        CoreError::Validation(msg) if msg.starts_with("evidence_dir_missing:") => 0,
        CoreError::Validation(msg) if msg.starts_with("evidence_digest_unverified:") => 1,
        _ => 2,
    }
}

fn verify_checkpoint_step_evidence(
    attack_root: &Path,
    state: &ControllerState,
    ckpt: &Value,
    override_digests: Option<&Value>,
    override_artifacts: Option<&[StepEvidencePointer]>,
    verifier_dir_opt: Option<&Path>,
) -> CoreResult<(VerifiedStepEvidence, Vec<VerifiedStepOutcome>)> {
    let evidence_digests =
        parse_evidence_digests_field(override_digests.or_else(|| ckpt.get("evidence_digests")))?;
    let effective_artifacts = match override_artifacts {
        Some(pointers) => Some(pointers.to_vec()),
        None => extract_optional_step_pointers(
            ckpt.get("evidence_artifacts"),
            "checkpoint.evidence_artifacts",
        )?,
    };
    let candidate_dirs = resolve_candidate_evidence_attack_dirs(attack_root, state, ckpt);
    let mut deferred_err: Option<CoreError> = None;
    for attack_dir in &candidate_dirs {
        match verify_confined_step_evidence_with_results(
            Some(attack_root),
            attack_dir,
            &evidence_digests,
            effective_artifacts.as_deref(),
            verifier_dir_opt,
        ) {
            Ok(verified) => return Ok(verified),
            Err(err) => {
                let should_replace = deferred_err.as_ref().is_none_or(|prev| {
                    resolve_evidence_error_priority(&err) > resolve_evidence_error_priority(prev)
                });
                if should_replace {
                    deferred_err = Some(err);
                }
            }
        }
    }
    Err(deferred_err.unwrap_or_else(|| {
        CoreError::Validation(format!(
            "evidence_dir_missing: no deterministic directory found under '{}'",
            attack_root.display()
        ))
    }))
}

fn resolve_axiom_status_severity(status: AxiomCheckStatus) -> u8 {
    match status {
        AxiomCheckStatus::PassedZeroAxioms => 0,
        AxiomCheckStatus::PassedStandard => 1,
        AxiomCheckStatus::NativeEvaluationOnly => 2,
        AxiomCheckStatus::DisallowedAxiom => 3,
        AxiomCheckStatus::MissingDeclarationOutput => 4,
        AxiomCheckStatus::FailedExecution => 5,
    }
}

fn parse_required_step_string_array(
    record: &Value,
    field: &str,
    step_name: &str,
) -> CoreResult<Vec<String>> {
    let items = record.get(field).and_then(Value::as_array).ok_or_else(|| {
        CoreError::Validation(format!(
            "evidence_field_invalid: lean step '{step_name}' requires string array '{field}'"
        ))
    })?;
    items
        .iter()
        .map(|item| {
            item.as_str()
                .filter(|s| !s.trim().is_empty())
                .map(str::to_string)
                .ok_or_else(|| {
                    CoreError::Validation(format!(
                        "evidence_field_invalid: lean step '{step_name}' field '{field}' must contain non-empty strings"
                    ))
                })
        })
        .collect()
}

fn validate_embedded_step_verification_receipt(
    res: &Value,
    step_name: &str,
    kind: &str,
) -> CoreResult<()> {
    let receipt_body = res
        .get("verification_receipt")
        .filter(|v| v.is_object())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "evidence_receipt_missing: {kind} step '{step_name}' requires an immutable verification_receipt to grant computational or formal standing"
            ))
        })?;
    let receipt_sha = res
        .get("receipt_sha256")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "evidence_receipt_missing: {kind} step '{step_name}' missing string field 'receipt_sha256'"
            ))
        })?;
    validate_sha256_hex(receipt_sha)?;
    let computed_sha = compute_canonical_digest(receipt_body)?;
    if computed_sha != receipt_sha {
        return Err(CoreError::Validation(format!(
            "evidence_receipt_hash_mismatch: {kind} step '{step_name}' verification_receipt digest '{computed_sha}' disagrees with receipt_sha256 '{receipt_sha}'"
        )));
    }
    if receipt_body.get("schema_version").and_then(Value::as_u64)
        != Some(STEP_VERIFICATION_RECEIPT_SCHEMA_VERSION)
        || receipt_body.get("runner").and_then(Value::as_str) != Some(STEP_VERIFICATION_RUNNER_ID)
        || receipt_body.get("kind").and_then(Value::as_str) != Some(kind)
        || receipt_body.get("status") != res.get("status")
        || receipt_body.get("exit_code") != res.get("exit_code")
    {
        return Err(CoreError::Validation(format!(
            "evidence_receipt_invalid: {kind} step '{step_name}' verification_receipt metadata is invalid or inconsistent"
        )));
    }
    let checker_sha = receipt_body
        .get("checker_input_sha256")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "evidence_receipt_invalid: {kind} step '{step_name}' verification_receipt missing checker_input_sha256"
            ))
        })?;
    validate_sha256_hex(checker_sha)?;
    let has_cmd = receipt_body
        .get("command")
        .and_then(Value::as_array)
        .is_some_and(|cmds| !cmds.is_empty());
    let has_tc = receipt_body
        .get("toolchain")
        .and_then(Value::as_object)
        .is_some_and(|tc| {
            tc.get("kind")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
        });
    if !has_cmd || !has_tc {
        return Err(CoreError::Validation(format!(
            "evidence_receipt_invalid: {kind} step '{step_name}' verification_receipt missing command or toolchain"
        )));
    }
    if kind == "lean" {
        if receipt_body
            .get("axioms_check_sha256")
            .and_then(Value::as_str)
            != res.get("axioms_check_sha256").and_then(Value::as_str)
            || receipt_body.get("checked_declarations") != res.get("checked_declarations")
            || receipt_body.get("axioms") != res.get("axioms")
            || receipt_body.get("axiom_check_status") != res.get("axiom_check_status")
        {
            return Err(CoreError::Validation(format!(
                "evidence_receipt_mismatch: lean step '{step_name}' verification_receipt disagrees with step result"
            )));
        }
        let out_sha = receipt_body
            .get("axioms_output_sha256")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "evidence_receipt_invalid: lean step '{step_name}' verification_receipt missing axioms_output_sha256"
                ))
            })?;
        validate_sha256_hex(out_sha)?;
        if receipt_body.get("formal_target").is_none()
            || receipt_body.get("formal_target") != res.get("formal_target")
            || receipt_body.get("formal_target_sha256") != res.get("formal_target_sha256")
            || receipt_body.get("target_check_decl") != res.get("target_check_decl")
            || receipt_body.get("target_check_source_sha256")
                != res.get("target_check_source_sha256")
            || receipt_body.get("formal_semantics") != res.get("formal_semantics")
            || receipt_body.get("lean_source_digests") != res.get("lean_source_digests")
        {
            return Err(CoreError::Validation(format!(
                "evidence_receipt_mismatch: lean step '{step_name}' verification_receipt formal_target, target_check, formal_semantics, or lean_source_digests missing or disagrees with step result"
            )));
        }
        let ft_sha = receipt_body
            .get("formal_target_sha256")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "evidence_formal_target_missing: lean step '{step_name}' verification_receipt missing formal_target_sha256"
                ))
            })?;
        validate_sha256_hex(ft_sha)?;
    }
    Ok(())
}

fn validate_step_evidence_against_policy(
    outcomes: &[VerifiedStepOutcome],
    required_policy: &str,
    standard: &str,
    require_verification_receipt: bool,
    expected_formal_target: Option<&Value>,
) -> CoreResult<Option<AxiomCheckStatus>> {
    if !POLICIES.contains(&required_policy) {
        return Err(CoreError::Validation(format!(
            "evidence_policy_invalid: unknown required_policy '{required_policy}'"
        )));
    }
    if !POLICIES.contains(&standard) {
        return Err(CoreError::Validation(format!(
            "evidence_policy_invalid: unknown standard '{standard}'"
        )));
    }
    let requires_lean_kernel = standard == "lean-kernel" || required_policy == "lean-kernel";
    let expected_ft_canonical = expected_formal_target
        .map(|raw_ft| {
            canonicalize_formal_target_with_options(
                raw_ft,
                FormalTargetCheckOptions {
                    expected_claim_statement: None,
                    expected_assumptions: None,
                    expected_outcome: None,
                    expected_route_premises: None,
                    allow_promoted_correspondence: true,
                },
            )
        })
        .transpose()?;
    let expected_ft_digest = expected_ft_canonical
        .as_ref()
        .and_then(|ft| ft.get("formal_target_digest").and_then(Value::as_str))
        .map(str::to_string);
    let grants_computational_or_formal_standing = matches!(standard, "certificate" | "lean-kernel")
        || matches!(required_policy, "certificate" | "lean-kernel");
    let mut strictest_axiom_status: Option<AxiomCheckStatus> = None;
    let mut has_lean_step = false;
    let mut has_matching_formal_target_lean_step = false;
    let mut has_passing_certificate_or_lean_step = false;
    for outcome in outcomes {
        let res = &outcome.result;
        let step_name = res
            .get("step")
            .and_then(Value::as_str)
            .unwrap_or("<unknown>");
        let status = res.get("status").and_then(Value::as_str).unwrap_or("");
        let kind = res.get("kind").and_then(Value::as_str).unwrap_or("");
        if !ALLOWED_STEP_KINDS.contains(&kind) {
            return Err(CoreError::Validation(format!(
                "evidence_kind_invalid: deterministic step '{step_name}' has unsupported kind '{kind}'"
            )));
        }
        if status == "fail" || !matches!(status, "pass" | "evidence") {
            return Err(CoreError::Validation(format!(
                "evidence_step_failed: deterministic step '{step_name}' has status '{status}'"
            )));
        }
        if kind == "certificate" {
            if status == "pass" {
                let requires_explicit_zero_exit = grants_computational_or_formal_standing
                    || require_verification_receipt
                    || res.get("exit_code").is_some();
                if requires_explicit_zero_exit
                    && res.get("exit_code").and_then(Value::as_i64) != Some(0)
                {
                    return Err(CoreError::Validation(format!(
                        "evidence_exit_code_invalid: passing certificate step '{step_name}' requires integer exit_code 0"
                    )));
                }
                if require_verification_receipt && grants_computational_or_formal_standing {
                    validate_embedded_step_verification_receipt(res, step_name, kind)?;
                    let reg = outcome.registry_record.as_ref().ok_or_else(|| {
                        CoreError::Validation(format!(
                            "evidence_verifier_record_missing: certificate step '{step_name}' lacks an independent verifier-issued record in .search/verified-steps"
                        ))
                    })?;
                    if reg.get("verifier_standing").and_then(Value::as_str)
                        != Some(STEP_VERIFIER_STANDING_PRODUCTION)
                    {
                        return Err(CoreError::Validation(format!(
                            "evidence_verifier_non_production: certificate step '{step_name}' was produced by a non-production verifier and cannot grant certificate standing"
                        )));
                    }
                }
                has_passing_certificate_or_lean_step = true;
            }
            continue;
        }
        has_lean_step = true;
        if require_verification_receipt && grants_computational_or_formal_standing {
            validate_embedded_step_verification_receipt(res, step_name, kind)?;
            let reg = outcome.registry_record.as_ref().ok_or_else(|| {
                CoreError::Validation(format!(
                    "evidence_verifier_record_missing: lean step '{step_name}' lacks an independent verifier-issued record in .search/verified-steps"
                ))
            })?;
            if reg.get("verifier_standing").and_then(Value::as_str)
                != Some(STEP_VERIFIER_STANDING_PRODUCTION)
            {
                return Err(CoreError::Validation(format!(
                    "evidence_verifier_non_production: lean step '{step_name}' was produced by a non-production/simulated verifier and cannot grant production formal standing"
                )));
            }
        }
        let raw_ax_status = res
            .get("axiom_check_status")
            .filter(|v| !v.is_null())
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "evidence_missing_axiom_status: lean step '{step_name}' is missing axiom_check_status"
                ))
            })?;
        let ax_status = serde_json::from_value::<AxiomCheckStatus>(raw_ax_status.clone()).map_err(
            |err| {
                CoreError::Validation(format!(
                    "evidence_invalid_axiom_status: step '{step_name}' has invalid axiom_check_status: {err}"
                ))
            },
        )?;
        match ax_status {
            AxiomCheckStatus::DisallowedAxiom
            | AxiomCheckStatus::MissingDeclarationOutput
            | AxiomCheckStatus::FailedExecution => {
                return Err(CoreError::Validation(format!(
                    "evidence_axiom_check_failed: lean step '{step_name}' has disallowed axiom_check_status '{}'",
                    ax_status.as_str()
                )));
            }
            AxiomCheckStatus::PassedZeroAxioms | AxiomCheckStatus::PassedStandard => {
                if status != "pass" {
                    return Err(CoreError::Validation(format!(
                        "evidence_status_mismatch: lean step '{step_name}' with axiom_check_status '{}' must have status 'pass', got '{status}'",
                        ax_status.as_str()
                    )));
                }
                has_passing_certificate_or_lean_step = true;
            }
            AxiomCheckStatus::NativeEvaluationOnly => {
                if status != "evidence" {
                    return Err(CoreError::Validation(format!(
                        "evidence_status_mismatch: lean step '{step_name}' with axiom_check_status 'native_evaluation_only' must have status 'evidence', got '{status}'"
                    )));
                }
            }
        }
        let exit_code_i64 = res
            .get("exit_code")
            .and_then(Value::as_i64)
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "evidence_exit_code_invalid: lean step '{step_name}' requires integer exit_code"
                ))
            })?;
        let exit_code = i32::try_from(exit_code_i64).map_err(|_| {
            CoreError::Validation(format!(
                "evidence_exit_code_invalid: lean step '{step_name}' exit_code {exit_code_i64} overflows i32"
            ))
        })?;
        let axioms_check_sha = res
            .get("axioms_check_sha256")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "evidence_missing_axioms_sha: lean step '{step_name}' is missing string field 'axioms_check_sha256'"
                ))
            })?;
        validate_sha256_hex(axioms_check_sha)?;
        let checked_declarations =
            parse_required_step_string_array(res, "checked_declarations", step_name)?;
        let axioms = parse_required_step_string_array(res, "axioms", step_name)?;
        let parsed_lean = ParsedLeanAxioms {
            checked_declarations,
            axioms,
        };
        let (expected_step_status, expected_ax_status) =
            classify_lean_verification(exit_code, &parsed_lean);
        if status != expected_step_status.as_str() || ax_status != expected_ax_status {
            return Err(CoreError::Validation(format!(
                "evidence_lean_classification_mismatch: lean step '{step_name}' recorded ('{status}', '{}') but evidence classifies as ('{}', '{}')",
                ax_status.as_str(),
                expected_step_status.as_str(),
                expected_ax_status.as_str()
            )));
        }
        if let Some(ref exp_ft_dig) = expected_ft_digest
            && matches!(
                ax_status,
                AxiomCheckStatus::PassedZeroAxioms | AxiomCheckStatus::PassedStandard
            )
        {
            let step_ft_val = outcome
                .registry_record
                .as_ref()
                .and_then(|reg| reg.get("formal_target"))
                .or_else(|| res.get("formal_target"));
            if let Some(step_ft) = step_ft_val
                && let Ok(canon_step_ft) = canonicalize_formal_target(step_ft, None, None)
                && canon_step_ft
                    .get("formal_target_digest")
                    .and_then(Value::as_str)
                    == Some(exp_ft_dig.as_str())
            {
                has_matching_formal_target_lean_step = true;
            }
        }
        let should_replace = strictest_axiom_status.is_none_or(|cur| {
            resolve_axiom_status_severity(ax_status) > resolve_axiom_status_severity(cur)
        });
        if should_replace {
            strictest_axiom_status = Some(ax_status);
        }
    }
    if requires_lean_kernel
        && (!has_lean_step
            || !matches!(
                strictest_axiom_status,
                Some(AxiomCheckStatus::PassedZeroAxioms | AxiomCheckStatus::PassedStandard)
            ))
    {
        return Err(CoreError::Validation(
            "evidence_policy_mismatch: lean-kernel policy requires at least one lean step and all lean steps to have axiom_check_status 'passed_zero_axioms' or 'passed_standard'".into(),
        ));
    }
    if requires_lean_kernel && expected_ft_canonical.is_none() {
        return Err(CoreError::Validation(
            "evidence_formal_target_missing: lean-kernel policy requires an explicit formal_target binding declaration and proposition".into(),
        ));
    }
    if requires_lean_kernel && !has_matching_formal_target_lean_step {
        return Err(CoreError::Validation(
            "evidence_formal_target_mismatch: no authenticated passing Lean step matches the checkpoint/claim formal_target (declaration, proposition, claim statement, and assumption_ids)".into(),
        ));
    }
    if (standard == "certificate" || required_policy == "certificate")
        && !has_passing_certificate_or_lean_step
    {
        return Err(CoreError::Validation(
            "evidence_policy_mismatch: certificate policy requires at least one passing certificate step or passing lean step with standard or zero axioms".into(),
        ));
    }
    Ok(strictest_axiom_status)
}

pub(crate) fn validate_formal_semantics_value(
    raw: &Value,
    expected_lean_program_sha256: Option<&str>,
    expected_premise_count: Option<usize>,
) -> CoreResult<Value> {
    let obj = raw.as_object().ok_or_else(|| {
        CoreError::Validation(
            "evidence_formal_semantics_invalid: formal_semantics must be a JSON object".into(),
        )
    })?;
    if obj.get("schema_version").and_then(Value::as_u64) != Some(1) {
        return Err(CoreError::Validation(
            "evidence_formal_semantics_invalid: formal_semantics.schema_version must equal 1"
                .into(),
        ));
    }
    let lean_sha = obj
        .get("lean_program_sha256")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CoreError::Validation(
                "evidence_formal_semantics_invalid: formal_semantics missing lean_program_sha256"
                    .into(),
            )
        })?;
    validate_sha256_hex(lean_sha)?;
    if let Some(exp_lean) = expected_lean_program_sha256
        && lean_sha != exp_lean
    {
        return Err(CoreError::Validation(format!(
            "evidence_formal_semantics_mismatch: formal_semantics.lean_program_sha256 '{lean_sha}' disagrees with toolchain '{exp_lean}'"
        )));
    }
    let dep_env_dig = obj
        .get("dependency_environment_digest")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CoreError::Validation(
                "evidence_formal_semantics_invalid: formal_semantics missing dependency_environment_digest"
                    .into(),
            )
        })?;
    validate_sha256_hex(dep_env_dig)?;
    let sysroot_env_dig = obj
        .get("sysroot_environment_digest")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CoreError::Validation(
                "evidence_formal_semantics_invalid: formal_semantics missing sysroot_environment_digest"
                    .into(),
            )
        })?;
    validate_sha256_hex(sysroot_env_dig)?;
    let proj_mods_arr = obj
        .get("project_modules")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            CoreError::Validation(
                "evidence_formal_semantics_invalid: formal_semantics missing project_modules array"
                    .into(),
            )
        })?;
    type NormProjectModule = (String, String, Vec<(String, String)>);
    let mut seen_mods = BTreeSet::new();
    let mut norm_proj_mods: Vec<NormProjectModule> = Vec::with_capacity(proj_mods_arr.len());
    for (idx, item) in proj_mods_arr.iter().enumerate() {
        let Some(mobj) = item.as_object() else {
            return Err(CoreError::Validation(format!(
                "evidence_formal_semantics_invalid: formal_semantics.project_modules[{idx}] must be an object"
            )));
        };
        let mod_name = mobj
            .get("module")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "evidence_formal_semantics_invalid: formal_semantics.project_modules[{idx}] missing module name"
                ))
            })?;
        let mod_sha = mobj
            .get("olean_sha256")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "evidence_formal_semantics_invalid: formal_semantics.project_modules[{idx}] missing olean_sha256"
                ))
            })?;
        validate_sha256_hex(mod_sha)?;
        if !seen_mods.insert(mod_name.to_string()) {
            return Err(CoreError::Validation(format!(
                "evidence_formal_semantics_invalid: duplicate project module '{mod_name}' in formal_semantics"
            )));
        }
        let comp_arr = mobj
            .get("companion_digests")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "evidence_formal_semantics_invalid: formal_semantics.project_modules[{idx}] missing companion_digests array"
                ))
            })?;
        let mut seen_exts = BTreeSet::new();
        let mut comp_entries: Vec<(String, String)> = Vec::with_capacity(comp_arr.len());
        for (cidx, cval) in comp_arr.iter().enumerate() {
            let Some(cobj) = cval.as_object() else {
                return Err(CoreError::Validation(format!(
                    "evidence_formal_semantics_invalid: project_modules[{idx}].companion_digests[{cidx}] must be an object"
                )));
            };
            let ext = cobj
                .get("ext")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    CoreError::Validation(format!(
                        "evidence_formal_semantics_invalid: project_modules[{idx}].companion_digests[{cidx}] missing ext"
                    ))
                })?;
            let csha = cobj
                .get("sha256")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    CoreError::Validation(format!(
                        "evidence_formal_semantics_invalid: project_modules[{idx}].companion_digests[{cidx}] missing sha256"
                    ))
                })?;
            validate_sha256_hex(csha)?;
            if !seen_exts.insert(ext.to_string()) {
                return Err(CoreError::Validation(format!(
                    "evidence_formal_semantics_invalid: duplicate companion ext '{ext}' on project module '{mod_name}'"
                )));
            }
            comp_entries.push((ext.to_string(), csha.to_string()));
        }
        comp_entries.sort_by(|a, b| a.0.cmp(&b.0));
        norm_proj_mods.push((mod_name.to_string(), mod_sha.to_string(), comp_entries));
    }
    norm_proj_mods.sort_by(|a, b| a.0.cmp(&b.0));
    let project_modules_json: Vec<Value> = norm_proj_mods
        .into_iter()
        .map(|(m, sha, comps)| {
            let comp_json: Vec<Value> = comps
                .into_iter()
                .map(|(ext, csha)| json!({ "ext": ext, "sha256": csha }))
                .collect();
            json!({
                "module": m,
                "olean_sha256": sha,
                "companion_digests": comp_json,
            })
        })
        .collect();
    let sysroot_module_count = obj
        .get("sysroot_module_count")
        .and_then(Value::as_u64)
        .filter(|&c| c >= 1)
        .ok_or_else(|| {
            CoreError::Validation(
                "evidence_formal_semantics_invalid: formal_semantics.sysroot_module_count must be an integer >= 1"
                    .into(),
            )
        })?;
    let concl_dig = obj
        .get("conclusion_semantic_digest")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CoreError::Validation(
                "evidence_formal_semantics_invalid: formal_semantics missing conclusion_semantic_digest"
                    .into(),
            )
        })?;
    validate_sha256_hex(concl_dig)?;
    let prem_arr = obj
        .get("premise_semantic_digests")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            CoreError::Validation(
                "evidence_formal_semantics_invalid: formal_semantics missing premise_semantic_digests array"
                    .into(),
            )
        })?;
    let mut prem_digs = Vec::with_capacity(prem_arr.len());
    for (idx, item) in prem_arr.iter().enumerate() {
        let s = item.as_str().ok_or_else(|| {
            CoreError::Validation(format!(
                "evidence_formal_semantics_invalid: formal_semantics.premise_semantic_digests[{idx}] must be a SHA-256 hex string"
            ))
        })?;
        validate_sha256_hex(s)?;
        prem_digs.push(s.to_string());
    }
    if let Some(exp_count) = expected_premise_count
        && prem_digs.len() != exp_count
    {
        return Err(CoreError::Validation(format!(
            "evidence_formal_semantics_mismatch: formal_semantics.premise_semantic_digests count {} disagrees with expected premise count {exp_count}",
            prem_digs.len()
        )));
    }
    Ok(json!({
        "schema_version": 1,
        "lean_program_sha256": lean_sha,
        "dependency_environment_digest": dep_env_dig,
        "sysroot_environment_digest": sysroot_env_dig,
        "project_modules": project_modules_json,
        "sysroot_module_count": sysroot_module_count,
        "conclusion_semantic_digest": concl_dig,
        "premise_semantic_digests": prem_digs,
    }))
}

fn extract_matching_lean_step_formal_semantics(
    outcomes: &[VerifiedStepOutcome],
    expected_formal_target: Option<&Value>,
) -> CoreResult<Option<Value>> {
    let Some(raw_ft) = expected_formal_target else {
        return Ok(None);
    };
    let canon_ft = canonicalize_formal_target_with_options(
        raw_ft,
        FormalTargetCheckOptions {
            expected_claim_statement: None,
            expected_assumptions: None,
            expected_outcome: None,
            expected_route_premises: None,
            allow_promoted_correspondence: true,
        },
    )?;
    let exp_ft_dig = canon_ft
        .get("formal_target_digest")
        .and_then(Value::as_str)
        .unwrap_or("");
    let exp_prem_count = canon_ft
        .get("premise_targets")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    for outcome in outcomes {
        let res = &outcome.result;
        if res.get("kind").and_then(Value::as_str) != Some("lean")
            || res.get("status").and_then(Value::as_str) != Some("pass")
        {
            continue;
        }
        let step_ft_val = outcome
            .registry_record
            .as_ref()
            .and_then(|reg| reg.get("formal_target"))
            .or_else(|| res.get("formal_target"));
        let Some(step_ft) = step_ft_val else {
            continue;
        };
        if let Ok(canon_step_ft) = canonicalize_formal_target(step_ft, None, None)
            && canon_step_ft
                .get("formal_target_digest")
                .and_then(Value::as_str)
                == Some(exp_ft_dig)
        {
            let sem_val = outcome
                .registry_record
                .as_ref()
                .and_then(|reg| reg.get("formal_semantics"))
                .or_else(|| res.get("formal_semantics"))
                .filter(|v| !v.is_null())
                .ok_or_else(|| {
                    CoreError::Validation(
                        "evidence_formal_semantics_missing: authenticated passing Lean step lacks formal_semantics"
                            .into(),
                    )
                })?;
            let exp_lean_sha = outcome
                .registry_record
                .as_ref()
                .and_then(|reg| reg.pointer("/toolchain/lean_program_sha256"))
                .or_else(|| res.pointer("/verification_receipt/toolchain/lean_program_sha256"))
                .and_then(Value::as_str);
            return Ok(Some(validate_formal_semantics_value(
                sem_val,
                exp_lean_sha,
                Some(exp_prem_count),
            )?));
        }
    }
    Ok(None)
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct AggregatedAcceptanceStanding {
    isolation_assurance_tier: Option<IsolationAssuranceTier>,
    independence_standing: Option<IndependenceStanding>,
    axiom_check_status: Option<AxiomCheckStatus>,
}

fn parse_strict_enum_field<T: for<'de> Deserialize<'de>>(
    value: &Value,
    field: &str,
    acc_id: &str,
) -> CoreResult<T> {
    if !value.is_string() {
        return Err(CoreError::Validation(format!(
            "invalid {field} on acceptance '{acc_id}': expected string"
        )));
    }
    serde_json::from_value::<T>(value.clone()).map_err(|err| {
        CoreError::Validation(format!("invalid {field} on acceptance '{acc_id}': {err}"))
    })
}

fn aggregate_acceptance_standings(
    acceptances: &[Value],
) -> CoreResult<AggregatedAcceptanceStanding> {
    let mut weakest_tier: Option<IsolationAssuranceTier> = None;
    let mut weakest_standing: Option<IndependenceStanding> = None;
    let mut weakest_axiom: Option<AxiomCheckStatus> = None;
    let mut has_missing_tier = false;
    let mut has_missing_standing = false;
    let mut has_missing_lean_kernel_axiom = false;

    for acc in acceptances {
        if acc.get("status").and_then(Value::as_str) != Some("accepted") {
            continue;
        }
        let acc_id = acc.get("id").and_then(Value::as_str).unwrap_or("<unknown>");
        match acc.get("isolation_assurance_tier").filter(|v| !v.is_null()) {
            Some(raw) => {
                let tier: IsolationAssuranceTier =
                    parse_strict_enum_field(raw, "isolation_assurance_tier", acc_id)?;
                if weakest_tier.is_none_or(|cur| {
                    resolve_isolation_tier_severity(tier) > resolve_isolation_tier_severity(cur)
                }) {
                    weakest_tier = Some(tier);
                }
            }
            None => has_missing_tier = true,
        }
        match acc.get("independence_standing").filter(|v| !v.is_null()) {
            Some(raw) => {
                let standing: IndependenceStanding =
                    parse_strict_enum_field(raw, "independence_standing", acc_id)?;
                if weakest_standing.is_none_or(|cur| {
                    resolve_independence_standing_severity(standing)
                        > resolve_independence_standing_severity(cur)
                }) {
                    weakest_standing = Some(standing);
                }
            }
            None => has_missing_standing = true,
        }
        match acc.get("axiom_check_status").filter(|v| !v.is_null()) {
            Some(raw) => {
                let ax_status: AxiomCheckStatus =
                    parse_strict_enum_field(raw, "axiom_check_status", acc_id)?;
                if weakest_axiom.is_none_or(|cur| {
                    resolve_axiom_status_severity(ax_status) > resolve_axiom_status_severity(cur)
                }) {
                    weakest_axiom = Some(ax_status);
                }
            }
            None => {
                if acc.get("standard").and_then(Value::as_str) == Some("lean-kernel") {
                    has_missing_lean_kernel_axiom = true;
                }
            }
        }
    }

    let aggregated_standing = match weakest_standing {
        Some(standing @ (IndependenceStanding::Contaminated | IndependenceStanding::Bypassed)) => {
            Some(standing)
        }
        other if !has_missing_standing => other,
        _ => None,
    };
    let aggregated_axiom = match weakest_axiom {
        Some(
            ax_status @ (AxiomCheckStatus::NativeEvaluationOnly
            | AxiomCheckStatus::DisallowedAxiom
            | AxiomCheckStatus::MissingDeclarationOutput
            | AxiomCheckStatus::FailedExecution),
        ) => Some(ax_status),
        other if !has_missing_lean_kernel_axiom => other,
        _ => None,
    };
    Ok(AggregatedAcceptanceStanding {
        isolation_assurance_tier: if has_missing_tier { None } else { weakest_tier },
        independence_standing: aggregated_standing,
        axiom_check_status: aggregated_axiom,
    })
}

fn normalize_authoring_provenance_value(raw: &Value) -> CoreResult<Value> {
    let lineages = validate_authoring_provenance(raw)?;
    Ok(format_authoring_provenance_value(&lineages))
}

fn extract_legacy_spec_admission(spec: &Value) -> Option<Value> {
    let spec_obj = spec.as_object()?;
    let mut adm = Map::new();
    for (legacy_key, stored_key) in LEGACY_ADMISSION_SPEC_PAIRS {
        if let Some(val) = spec_obj.get(*legacy_key)
            && !val.is_null()
        {
            adm.insert((*stored_key).to_string(), val.clone());
        }
    }
    (!adm.is_empty()).then_some(Value::Object(adm))
}

fn copy_admission_fields(
    target_obj: &mut Map<String, Value>,
    admission: Option<&Value>,
    allowed_keys: &[&str],
) {
    let Some(adm_obj) = admission.and_then(Value::as_object) else {
        return;
    };
    for key in allowed_keys {
        if let Some(val) = adm_obj.get(*key)
            && !val.is_null()
        {
            target_obj.insert((*key).to_string(), val.clone());
        }
    }
}

fn find_approving_result_review_with_policy<'a>(
    state: &'a ControllerState,
    target_id: &str,
    policy_version: u64,
) -> Option<&'a Value> {
    if policy_version < SEARCH_EVENT_POLICY_VERSION_V2 {
        // Exact 0.95.0 (2a9b4dd3) semantics: reverse iteration picking latest approving result review.
        return state.reviews.values().rev().find(|review| {
            review.get("target_id").and_then(Value::as_str) == Some(target_id)
                && review.get("kind").and_then(Value::as_str) == Some("result")
                && review.get("decision").and_then(Value::as_str) == Some("approve")
        });
    }
    let latest = state.reviews.values().rev().find(|review| {
        review.get("target_id").and_then(Value::as_str) == Some(target_id)
            && review.get("kind").and_then(Value::as_str) == Some("result")
    })?;
    let is_unblocked = latest
        .get("blocking_objections")
        .and_then(Value::as_array)
        .is_none_or(Vec::is_empty);
    (latest.get("decision").and_then(Value::as_str) == Some("approve") && is_unblocked)
        .then_some(latest)
}

fn find_approving_result_review<'a>(
    state: &'a ControllerState,
    target_id: &str,
) -> Option<&'a Value> {
    find_approving_result_review_with_policy(state, target_id, SEARCH_EVENT_POLICY_VERSION_V2)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MathReviewProvenance {
    VerifiedAssignment,
    IsolatedSameFamily,
    LocalUnattested,
}

fn classify_review_provenance_inner(
    review: &Value,
    parent_record: Option<&Value>,
    has_resolver: bool,
    is_persisted_record: bool,
) -> CoreResult<MathReviewProvenance> {
    let review_standing = review.get("standing").and_then(Value::as_str);
    let parent_standing = parent_record
        .and_then(|p| p.get("standing"))
        .and_then(Value::as_str);
    if review_standing == Some(STANDING_ISOLATED_SAME_FAMILY_REVIEW)
        || parent_standing == Some(STANDING_ISOLATED_SAME_FAMILY_REVIEW)
    {
        return Ok(MathReviewProvenance::IsolatedSameFamily);
    }
    let att_id = review
        .get("reviewer")
        .and_then(|r| r.get("attestation_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if att_id.starts_with(SYNTHETIC_AUDIT_ATTESTATION_PREFIX_STR) {
        return Err(CoreError::Validation(
            "attestation_invalid: synthetic filesystem-audit attestation_id is forbidden".into(),
        ));
    }
    if att_id.starts_with(ISOLATED_SAME_FAMILY_ATTESTATION_PREFIX_STR) {
        return Ok(MathReviewProvenance::IsolatedSameFamily);
    }
    let has_non_empty = |v: &Value, key: &str| {
        v.get(key)
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
    };
    let has_persisted_verified_fields = has_non_empty(review, "attestation_invocation_id")
        || has_non_empty(review, "attestation_output_digest")
        || has_non_empty(review, "isolation_assurance_tier")
        || parent_record.is_some_and(|p| {
            has_non_empty(p, "attestation_invocation_id")
                || has_non_empty(p, "attestation_output_digest")
                || has_non_empty(p, "isolation_assurance_tier")
                || has_non_empty(p, "formal_correspondence_attestation_digest")
        });
    let is_explicitly_local = review_standing == Some(STANDING_LOCAL_UNATTESTED_REVIEW)
        || parent_standing == Some(STANDING_LOCAL_UNATTESTED_REVIEW);
    let has_assignment_ref = att_id.starts_with(REVIEW_ASSIGNMENT_ATTESTATION_PREFIX_STR);
    // P1-2: Persisted reviews carrying verified attestation metadata or an assignment reference
    // without local_unattested_review standing remain VerifiedAssignment even if the parent
    // research store is unavailable, so completion fails closed with attestation_store_missing.
    if has_persisted_verified_fields
        || (is_persisted_record && !is_explicitly_local && has_assignment_ref)
        || has_resolver
    {
        Ok(MathReviewProvenance::VerifiedAssignment)
    } else {
        Ok(MathReviewProvenance::LocalUnattested)
    }
}

fn classify_review_provenance(
    review: &Value,
    has_resolver: bool,
) -> CoreResult<MathReviewProvenance> {
    classify_review_provenance_inner(review, None, has_resolver, false)
}

fn classify_persisted_review_provenance(
    review: &Value,
    parent_record: Option<&Value>,
    has_resolver: bool,
) -> CoreResult<MathReviewProvenance> {
    classify_review_provenance_inner(review, parent_record, has_resolver, true)
}

fn reject_reserved_external_spec_fields(spec: &Value, command: &str) -> CoreResult<()> {
    let Some(obj) = spec.as_object() else {
        return Ok(());
    };
    for key in RESERVED_EXTERNAL_SPEC_KEYS {
        if obj.contains_key(*key) {
            return Err(CoreError::Validation(format!(
                "reserved_field_forbidden: external spec for '{command}' must not set derived field '{key}'"
            )));
        }
    }
    if let Some(reviewer) = obj.get("reviewer").and_then(Value::as_object) {
        for key in RESERVED_EXTERNAL_SPEC_KEYS {
            if reviewer.contains_key(*key) {
                return Err(CoreError::Validation(format!(
                    "reserved_field_forbidden: reviewer spec for '{command}' must not set derived field '{key}'"
                )));
            }
        }
    }
    Ok(())
}

fn normalize_confined_workspace_rel_path(field: &str, raw: &str) -> CoreResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') || trimmed.contains('\\') {
        return Err(CoreError::Validation(format!(
            "invalid_relative_path: {field} must be a non-empty relative path"
        )));
    }
    let path = Path::new(trimmed);
    if path.is_absolute() {
        return Err(CoreError::Validation(format!(
            "path_escape: {field} must be relative to the workspace root ('{trimmed}')"
        )));
    }
    let mut parts = Vec::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => {
                let s = seg.to_str().ok_or_else(|| {
                    CoreError::Validation(format!(
                        "invalid_relative_path: {field} contains non-UTF-8 segment"
                    ))
                })?;
                if !s.is_empty() {
                    parts.push(s.to_string());
                }
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(CoreError::Validation(format!(
                    "path_escape: {field} escapes workspace root ('{trimmed}')"
                )));
            }
        }
    }
    if parts.is_empty() {
        return Err(CoreError::Validation(format!(
            "invalid_relative_path: {field} must reference a file"
        )));
    }
    Ok(parts.join("/"))
}

fn verify_confined_workspace_file(
    workspace_root: &Path,
    raw_rel: &str,
    max_bytes: u64,
    field: &str,
) -> CoreResult<(String, Vec<u8>, String, u64)> {
    let norm_rel = normalize_confined_workspace_rel_path(field, raw_rel)?;
    let canon_root = fs::canonicalize(workspace_root).map_err(|e| {
        CoreError::Validation(format!(
            "workspace_root_invalid: cannot inspect '{}': {e}",
            workspace_root.display()
        ))
    })?;
    let mut current = canon_root.clone();
    for seg in norm_rel.split('/') {
        current.push(seg);
        let meta = fs::symlink_metadata(&current).map_err(|_| {
            CoreError::Validation(format!(
                "artifact_missing: {field} '{norm_rel}' does not exist under workspace"
            ))
        })?;
        if meta.file_type().is_symlink() {
            return Err(CoreError::Validation(format!(
                "artifact_symlink_refused: {field} '{norm_rel}' traverses a symbolic link"
            )));
        }
    }
    let final_meta = fs::symlink_metadata(&current).map_err(|_| {
        CoreError::Validation(format!(
            "artifact_missing: {field} '{norm_rel}' does not exist"
        ))
    })?;
    if !final_meta.is_file() {
        return Err(CoreError::Validation(format!(
            "artifact_not_file: {field} '{norm_rel}' must be a regular file"
        )));
    }
    let canon_file = fs::canonicalize(&current).map_err(|e| CoreError::format_io(&current, e))?;
    if !canon_file.starts_with(&canon_root) {
        return Err(CoreError::Validation(format!(
            "path_escape: {field} '{norm_rel}' escapes workspace root"
        )));
    }
    let bytes = read_regular_file_capped(&canon_file, max_bytes)?;
    let size = bytes.len() as u64;
    let sha = compute_sha256_hex(&bytes);
    Ok((norm_rel, bytes, sha, size))
}

fn validate_review_target_exists(
    state: &ControllerState,
    kind: &str,
    target_id: &str,
) -> CoreResult<()> {
    let exists = match kind {
        "proposal" => state.proposals.contains_key(target_id),
        "result" => {
            state.checkpoints.contains_key(target_id)
                || state.routes.contains_key(target_id)
                || target_id == state.objective_id
        }
        "recovery" => state.nodes.contains_key(target_id) || target_id == state.objective_id,
        _ => false,
    };
    if !exists {
        return Err(CoreError::Validation(format!(
            "unknown_review_target: target '{target_id}' is not a valid '{kind}' review target"
        )));
    }
    Ok(())
}

fn compute_closure_candidate_packet(state: &ControllerState) -> CoreResult<Value> {
    let root_claim_identity = state
        .obligations
        .get("obligation-000001")
        .and_then(|o| o.get("claim"))
        .map(compute_claim_identity)
        .transpose()?;
    let required_deliverables = state
        .contract
        .as_object()
        .and_then(|obj| normalize_string_set(obj, "required_deliverables").ok())
        .unwrap_or_default();
    let support_graph = match compute_root_proof_witness_v2(state).ok().flatten() {
        Some(witness) => {
            let mut evidence_digests = BTreeSet::new();
            for acc_id in &witness.acceptance_ids {
                if let Some(acc) = state.acceptances.get(acc_id)
                    && let Some(digs) = acc.get("evidence_digests").and_then(Value::as_array)
                {
                    for d in digs.iter().filter_map(Value::as_str) {
                        evidence_digests.insert(d.to_string());
                    }
                }
            }
            json!({
                "outcome": witness.outcome,
                "acceptance_ids": witness.acceptance_ids,
                "route_ids": witness.route_ids,
                "route_authorizations": witness.route_authorizations,
                "evidence_digests": evidence_digests.into_iter().collect::<Vec<_>>(),
            })
        }
        None => Value::Null,
    };
    Ok(json!({
        "schema_version": 2,
        "kind": "objective_closure_candidate",
        "objective_id": state.objective_id,
        "contract_digest": state.contract_digest,
        "root_claim_identity": root_claim_identity,
        "required_deliverables": required_deliverables,
        "support_graph": support_graph,
    }))
}

fn compute_target_review_packet_and_digest(
    state: &ControllerState,
    target_id: Option<&str>,
) -> CoreResult<(String, Value)> {
    match target_id {
        Some(tid) if state.checkpoints.contains_key(tid) => {
            let ckpt = &state.checkpoints[tid];
            let mut normalized = ckpt.clone();
            if let Some(obj) = normalized.as_object_mut() {
                for key in CHECKPOINT_DIGEST_EXCLUDED_KEYS {
                    obj.remove(*key);
                }
            }
            let digest = compute_canonical_digest(&normalized)?;
            Ok((digest, normalized))
        }
        Some(tid) if state.proposals.contains_key(tid) => {
            let mut immutable_proposal = state.proposals[tid].clone();
            if let Some(obj) = immutable_proposal.as_object_mut() {
                // Exclude post-review lifecycle status so admitting a proposal does not alter its reviewed digest.
                obj.remove("status");
            }
            let packet = json!({
                "objective_id": state.objective_id,
                "contract_digest": state.contract_digest,
                "target_id": tid,
                "proposal": immutable_proposal,
            });
            let digest = compute_canonical_digest(&packet)?;
            Ok((digest, packet))
        }
        Some(tid) if state.routes.contains_key(tid) => {
            let route = &state.routes[tid];
            let conclusion_id = route
                .get("conclusion")
                .and_then(Value::as_str)
                .unwrap_or("");
            let conclusion_claim_identity = state
                .obligations
                .get(conclusion_id)
                .and_then(|o| o.get("claim"))
                .map(compute_claim_identity)
                .transpose()?;
            let premise_ids: Vec<&str> = route
                .get("premises")
                .and_then(Value::as_array)
                .map(|arr| arr.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            let mut premise_claims = Vec::with_capacity(premise_ids.len());
            for pid in &premise_ids {
                let cid = state
                    .obligations
                    .get(*pid)
                    .and_then(|o| o.get("claim"))
                    .map(compute_claim_identity)
                    .transpose()?;
                premise_claims.push(json!({
                    "obligation_id": pid,
                    "claim_identity": cid,
                }));
            }
            // Explicit immutable projection: include typed route classification and exclude lifecycle fields (P1-1, P1-6).
            let mut immutable_route_map = Map::new();
            immutable_route_map
                .insert("id".into(), route.get("id").cloned().unwrap_or(Value::Null));
            immutable_route_map.insert(
                "conclusion".into(),
                Value::String(conclusion_id.to_string()),
            );
            immutable_route_map.insert(
                "conclusion_claim_identity".into(),
                json!(conclusion_claim_identity),
            );
            immutable_route_map.insert("premises".into(), json!(premise_ids));
            immutable_route_map.insert("premise_claims".into(), json!(premise_claims));
            if let Some(cls) = route
                .get("classification")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                immutable_route_map.insert("classification".into(), Value::String(cls.to_string()));
            }
            let immutable_route = Value::Object(immutable_route_map);
            let packet = json!({
                "objective_id": state.objective_id,
                "contract_digest": state.contract_digest,
                "target_id": tid,
                "route": immutable_route,
            });
            let digest = compute_canonical_digest(&packet)?;
            Ok((digest, packet))
        }
        Some(tid) if state.nodes.contains_key(tid) => {
            let node = &state.nodes[tid];
            let packet = json!({
                "objective_id": state.objective_id,
                "contract_digest": state.contract_digest,
                "target_id": tid,
                "node": {
                    "id": node.get("id").cloned().unwrap_or(Value::Null),
                    "proposal_id": node.get("proposal_id").cloned().unwrap_or(Value::Null),
                    "obligation_id": node.get("obligation_id").cloned().unwrap_or(Value::Null),
                    "slug": node.get("slug").cloned().unwrap_or(Value::Null),
                    "claim": node.get("claim").cloned().unwrap_or(Value::Null),
                },
            });
            let digest = compute_canonical_digest(&packet)?;
            Ok((digest, packet))
        }
        None => {
            let packet = compute_closure_candidate_packet(state)?;
            let digest = compute_canonical_digest(&packet)?;
            Ok((digest, packet))
        }
        Some(tid) if tid == state.objective_id => {
            let packet = compute_closure_candidate_packet(state)?;
            let digest = compute_canonical_digest(&packet)?;
            Ok((digest, packet))
        }
        Some(unknown) => Err(CoreError::Validation(format!(
            "unknown_review_target: target '{unknown}' does not exist in search tree"
        ))),
    }
}

fn compute_target_review_packet_digest(
    state: &ControllerState,
    target_id: Option<&str>,
) -> CoreResult<String> {
    Ok(compute_target_review_packet_and_digest(state, target_id)?.0)
}

fn verify_isolated_same_family_review_evidence(
    workspace_root: &Path,
    state: &ControllerState,
    review: &Value,
    expected_target_id: &str,
) -> CoreResult<Value> {
    verify_isolated_same_family_review_evidence_with_packet(
        workspace_root,
        state,
        review,
        expected_target_id,
        None,
    )
}

fn verify_isolated_same_family_review_evidence_with_packet(
    workspace_root: &Path,
    state: &ControllerState,
    review: &Value,
    expected_target_id: &str,
    expected_packet_override: Option<&str>,
) -> CoreResult<Value> {
    let reviewer = review
        .get("reviewer")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            CoreError::Validation("isolated_review_invalid: review missing 'reviewer'".into())
        })?;
    let reviewer_id = require_str(reviewer, "id")?;
    let att_id = require_str(reviewer, "attestation_id")?;
    let suffix = att_id
        .strip_prefix(ISOLATED_SAME_FAMILY_ATTESTATION_PREFIX_STR)
        .filter(|s| !s.is_empty() && *s == s.trim())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "isolated_review_invalid: attestation_id '{att_id}' must start with '{ISOLATED_SAME_FAMILY_ATTESTATION_PREFIX_STR}' followed by an identifier"
            ))
        })?;
    let iso = reviewer
        .get("isolated_subagent")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            CoreError::Validation(
                "isolated_review_invalid: isolated-same-family review requires reviewer.isolated_subagent object"
                    .into(),
            )
        })?;
    let host = require_enum(iso, "host", DISCOVERY_HOSTS)?;
    let model_family = require_str(iso, "model_family")?.to_ascii_lowercase();
    let subagent_id = require_str(iso, "subagent_id")?;
    if iso.get("author_context_excluded").and_then(Value::as_bool) != Some(true) {
        return Err(CoreError::Validation(
            "isolated_review_invalid: reviewer.isolated_subagent.author_context_excluded must be true"
                .into(),
        ));
    }
    let blind_packet_sha = require_str(iso, "blind_packet_sha256")?;
    validate_sha256_hex(blind_packet_sha)?;
    let expected_packet_sha = match expected_packet_override {
        Some(override_sha) if !override_sha.is_empty() => override_sha.to_string(),
        _ => compute_target_review_packet_digest(state, Some(expected_target_id))?,
    };
    if blind_packet_sha != expected_packet_sha {
        return Err(CoreError::Validation(format!(
            "isolated_review_packet_mismatch: blind_packet_sha256 '{blind_packet_sha}' does not match target '{expected_target_id}' digest '{expected_packet_sha}'"
        )));
    }
    let raw_artifact_path = require_str(iso, "artifact_path")?;
    let expected_artifact_sha = require_str(iso, "artifact_sha256")?;
    validate_sha256_hex(expected_artifact_sha)?;
    let (norm_path, bytes, actual_sha, size) = verify_confined_workspace_file(
        workspace_root,
        raw_artifact_path,
        MAX_REVIEW_ARTIFACT_BYTES,
        "isolated_subagent.artifact_path",
    )?;
    if bytes.is_empty() {
        return Err(CoreError::Validation(format!(
            "isolated_review_artifact_empty: review artifact '{norm_path}' must not be empty"
        )));
    }
    if actual_sha != expected_artifact_sha {
        return Err(CoreError::Validation(format!(
            "isolated_review_artifact_drift: artifact '{norm_path}' digest '{actual_sha}' does not match recorded '{expected_artifact_sha}'"
        )));
    }
    let text = std::str::from_utf8(&bytes).map_err(|err| {
        CoreError::Validation(format!(
            "isolated_review_artifact_invalid_json: review artifact '{norm_path}' must be UTF-8 JSON envelope ({err})"
        ))
    })?;
    let parsed = parse_strict_json(text.trim(), DEFAULT_JSON_MAX_DEPTH).map_err(|err| {
        CoreError::Validation(format!(
            "isolated_review_artifact_invalid_json: review artifact '{norm_path}' must be a valid JSON referee envelope ({err})"
        ))
    })?;
    let parsed_obj = parsed.as_object().ok_or_else(|| {
        CoreError::Validation(format!(
            "isolated_review_artifact_invalid_json: review artifact '{norm_path}' must be a JSON object"
        ))
    })?;
    // Reuse shared referee-envelope parser so isolated reviews enforce identical alias,
    // packet-digest, and enclosing objective/contract consistency checks as workspace reviews (P1-9).
    let env = parse_referee_envelope_object(
        &parsed,
        parsed_obj,
        "isolated_review_packet",
        &format!("isolated review artifact '{norm_path}'"),
    )?;
    let art_decision = env.decision.as_deref().ok_or_else(|| {
        CoreError::Validation(format!(
            "isolated_review_artifact_missing_decision: review artifact '{norm_path}' must include string field 'decision'"
        ))
    })?;
    if let Some(claimed_decision) = review.get("decision").and_then(Value::as_str)
        && art_decision != claimed_decision
    {
        return Err(CoreError::Validation(format!(
            "isolated_review_decision_mismatch: artifact decision '{art_decision}' disagrees with submitted decision '{claimed_decision}'"
        )));
    }
    let art_packet_sha = env.packet_sha256.as_deref().ok_or_else(|| {
        CoreError::Validation(format!(
            "isolated_review_packet_missing: review artifact '{norm_path}' must include string 'packet_sha256' or 'blind_packet_sha256'"
        ))
    })?;
    if art_packet_sha != expected_packet_sha {
        return Err(CoreError::Validation(format!(
            "isolated_review_packet_mismatch: artifact packet digest '{art_packet_sha}' disagrees with target digest '{expected_packet_sha}'"
        )));
    }
    let art_target = env.target_id.as_deref().ok_or_else(|| {
        CoreError::Validation(format!(
            "isolated_review_target_missing: review artifact '{norm_path}' must include string 'target_id'"
        ))
    })?;
    if art_target != expected_target_id {
        return Err(CoreError::Validation(format!(
            "isolated_review_target_mismatch: artifact target_id '{art_target}' disagrees with '{expected_target_id}'"
        )));
    }
    let art_reviewer = env.reviewer_id.as_deref().ok_or_else(|| {
        CoreError::Validation(format!(
            "isolated_review_reviewer_missing: review artifact '{norm_path}' must include string 'reviewer_id'"
        ))
    })?;
    if normalize_actor_id(art_reviewer) != normalize_actor_id(reviewer_id) {
        return Err(CoreError::Validation(format!(
            "isolated_review_reviewer_mismatch: artifact reviewer_id '{art_reviewer}' disagrees with '{reviewer_id}'"
        )));
    }
    let norm_subagent_id = normalize_actor_id(subagent_id);
    if norm_subagent_id.is_empty() {
        return Err(CoreError::Validation(
            "isolated_review_invalid: reviewer.isolated_subagent.subagent_id must normalize to non-empty identifier".into(),
        ));
    }
    let art_subagent = env.subagent_id.as_deref().ok_or_else(|| {
        CoreError::Validation(format!(
            "isolated_review_subagent_missing: review artifact '{norm_path}' must include string 'subagent_id'"
        ))
    })?;
    if normalize_actor_id(art_subagent) != norm_subagent_id {
        return Err(CoreError::Validation(format!(
            "isolated_review_subagent_mismatch: artifact subagent_id '{art_subagent}' disagrees with '{subagent_id}'"
        )));
    }
    let is_checkpoint_target = state.checkpoints.contains_key(expected_target_id);
    match env.objective_id.as_deref() {
        Some(art_obj_id) if art_obj_id != state.objective_id => {
            return Err(CoreError::Validation(format!(
                "isolated_review_objective_mismatch: artifact objective_id '{art_obj_id}' disagrees with '{}'",
                state.objective_id
            )));
        }
        None if is_checkpoint_target => {
            return Err(CoreError::Validation(format!(
                "isolated_review_objective_missing: isolated checkpoint review artifact '{norm_path}' must bind 'objective_id'"
            )));
        }
        _ => {}
    }
    match env.contract_digest.as_deref() {
        Some(art_contract) if art_contract != state.contract_digest => {
            return Err(CoreError::Validation(format!(
                "isolated_review_contract_mismatch: artifact contract_digest '{art_contract}' disagrees with '{}'",
                state.contract_digest
            )));
        }
        None if is_checkpoint_target => {
            return Err(CoreError::Validation(format!(
                "isolated_review_contract_missing: isolated checkpoint review artifact '{norm_path}' must bind 'contract_digest'"
            )));
        }
        _ => {}
    }
    verify_review_semantic_claims(
        review,
        &ReviewSemanticOutput {
            decision: Some(art_decision),
            blocking_objections: Some(&env.blocking_objections),
            openness_outcome: env.openness_outcome.as_deref(),
            classification: env.classification.as_deref(),
        },
        true,
        "isolated_review",
        &format!("isolated review '{norm_path}'"),
    )?;

    Ok(json!({
        "attestation_suffix": suffix,
        "reviewer_id": normalize_actor_id(reviewer_id),
        "host": host,
        "model_family": model_family,
        "subagent_id": norm_subagent_id,
        "blind_packet_sha256": blind_packet_sha,
        "artifact_path": norm_path,
        "artifact_sha256": actual_sha,
        "artifact_size": size,
        "artifact_decision": art_decision,
        "author_context_excluded": true,
    }))
}

fn extract_reviewer_credentials<'a>(
    review: &'a Value,
    context_label: &str,
) -> CoreResult<(&'a str, &'a str)> {
    let reviewer = review
        .get("reviewer")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "attestation_invalid: {context_label} is missing review.reviewer"
            ))
        })?;
    let reviewer_id = require_str(reviewer, "id")?;
    let attestation_id = require_str(reviewer, "attestation_id")?;
    Ok((reviewer_id, attestation_id))
}

fn collect_native_attempt_conflict_sets(native: &Value) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut disproved_obs = BTreeSet::new();
    let mut proved_obs = BTreeSet::new();
    let mut conflicted_obs = BTreeSet::new();
    if let Some(obs) = native.get("obligations").and_then(Value::as_array) {
        for o in obs {
            let Some(oid) = o.get("id").and_then(Value::as_str).map(str::trim) else {
                continue;
            };
            match o.get("status").and_then(Value::as_str).map(str::trim) {
                Some("conflicted") => {
                    conflicted_obs.insert(oid.to_string());
                    disproved_obs.insert(oid.to_string());
                }
                Some("disproved") => {
                    disproved_obs.insert(oid.to_string());
                }
                _ => {}
            }
        }
    }
    if let Some(accs) = native.get("acceptances").and_then(Value::as_array) {
        for a in accs {
            if a.get("status").and_then(Value::as_str).map(str::trim) != Some("accepted") {
                continue;
            }
            if !is_acceptance_formal_correspondence_settled(a, "reviewed") {
                continue;
            }
            let Some(oid) = a
                .get("obligation_id")
                .and_then(Value::as_str)
                .map(str::trim)
            else {
                continue;
            };
            match a.get("outcome").and_then(Value::as_str).map(str::trim) {
                Some("proof") => {
                    proved_obs.insert(oid.to_string());
                }
                Some("counterexample") => {
                    disproved_obs.insert(oid.to_string());
                }
                _ => {}
            }
        }
    }
    for oid in proved_obs.intersection(&disproved_obs) {
        conflicted_obs.insert(oid.clone());
    }
    (disproved_obs, conflicted_obs)
}

#[must_use]
pub fn is_native_acceptance_eligible_for_credit(native: &Value, acceptance: &Value) -> bool {
    if acceptance
        .get("status")
        .and_then(Value::as_str)
        .map(str::trim)
        != Some("accepted")
    {
        return false;
    }
    if let Some(flag_val) = acceptance.get("witness_eligible").filter(|v| !v.is_null())
        && flag_val.as_bool() != Some(true)
    {
        return false;
    }
    if !is_acceptance_formal_correspondence_settled(acceptance, "reviewed") {
        return false;
    }
    let is_v2_summary = native
        .get("summary_policy_version")
        .and_then(Value::as_u64)
        .is_some_and(|v| v >= SUMMARY_POLICY_VERSION_V2);
    let (excluded_positive_obs, conflicted_obs) = if is_v2_summary {
        let root_ob = native
            .pointer("/contract/root_obligation")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("obligation-000001");
        let Ok(graph) = parse_delivered_v2_graph(native, root_ob, true) else {
            return false;
        };
        let Ok(wf) = solve_delivered_well_founded_sets(&graph) else {
            return false;
        };
        (wf.excluded_positive_obs, wf.conflicted_obs)
    } else {
        collect_native_attempt_conflict_sets(native)
    };
    let outcome = acceptance
        .get("outcome")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let self_oid = acceptance
        .get("obligation_id")
        .and_then(Value::as_str)
        .map(str::trim);
    if let Some(oid) = self_oid {
        if conflicted_obs.contains(oid) {
            return false;
        }
        if outcome == "proof" && excluded_positive_obs.contains(oid) {
            return false;
        }
    }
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
    let self_id = acceptance
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    fn visit_native_dependency(
        dep_id: &str,
        forbidden_self_oid: Option<&str>,
        acc_by_id: &BTreeMap<&str, &Value>,
        excluded_positive_obs: &BTreeSet<String>,
        conflicted_obs: &BTreeSet<String>,
        visiting: &mut BTreeSet<String>,
        visited: &mut BTreeSet<String>,
    ) -> bool {
        if visiting.contains(dep_id) {
            return false;
        }
        if visited.contains(dep_id) {
            return true;
        }
        let Some(dep) = acc_by_id.get(dep_id).copied() else {
            return false;
        };
        if dep.get("status").and_then(Value::as_str).map(str::trim) != Some("accepted")
            || dep.get("outcome").and_then(Value::as_str).map(str::trim) != Some("proof")
        {
            return false;
        }
        if let Some(flag_val) = dep.get("witness_eligible").filter(|v| !v.is_null())
            && flag_val.as_bool() != Some(true)
        {
            return false;
        }
        if !is_acceptance_formal_correspondence_settled(dep, "reviewed") {
            return false;
        }
        if let Some(dep_oid) = dep
            .get("obligation_id")
            .and_then(Value::as_str)
            .map(str::trim)
            && (conflicted_obs.contains(dep_oid)
                || excluded_positive_obs.contains(dep_oid)
                || forbidden_self_oid == Some(dep_oid))
        {
            return false;
        }
        visiting.insert(dep_id.to_string());
        if let Some(raw_deps) = dep.get("dependency_ids").filter(|v| !v.is_null()) {
            let Some(arr) = raw_deps.as_array() else {
                return false;
            };
            for item in arr {
                let Some(next_id) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                    return false;
                };
                if !visit_native_dependency(
                    next_id,
                    forbidden_self_oid,
                    acc_by_id,
                    excluded_positive_obs,
                    conflicted_obs,
                    visiting,
                    visited,
                ) {
                    return false;
                }
            }
        }
        visiting.remove(dep_id);
        visited.insert(dep_id.to_string());
        true
    }

    let forbidden_self_oid = if outcome == "counterexample" {
        self_oid
    } else {
        None
    };
    let mut visiting: BTreeSet<String> = BTreeSet::new();
    let mut visited: BTreeSet<String> = BTreeSet::new();
    if !self_id.is_empty() {
        visiting.insert(self_id.to_string());
    }
    if let Some(raw_deps) = acceptance.get("dependency_ids").filter(|v| !v.is_null()) {
        let Some(arr) = raw_deps.as_array() else {
            return false;
        };
        for item in arr {
            let Some(dep_id) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                return false;
            };
            if !visit_native_dependency(
                dep_id,
                forbidden_self_oid,
                &acc_by_id,
                &excluded_positive_obs,
                &conflicted_obs,
                &mut visiting,
                &mut visited,
            ) {
                return false;
            }
        }
    }
    true
}

const SUMMARY_POLICY_VERSION_V2: u64 = 2;
const MAX_WITNESS_WORK_UNITS: usize = 100_000;

fn parse_strict_proof_policy(raw: &str, label: &str) -> CoreResult<&'static str> {
    match raw.trim() {
        "reviewed" => Ok("reviewed"),
        "certificate" => Ok("certificate"),
        "lean-kernel" => Ok("lean-kernel"),
        other => Err(CoreError::Validation(format!(
            "native_attempt_witness_invalid: {label} must be 'reviewed', 'certificate', or 'lean-kernel', got '{other}'"
        ))),
    }
}

struct WellFoundedDisproofBounds {
    definitely_disproved: BTreeSet<String>,
    possibly_disproved: BTreeSet<String>,
}

/// Computes the canonical Van Gelder alternating fixpoint `(L*, U*)` for an antitone
/// counterexample operator `T(E)` over a finite obligation set `O`:
///   - `L_0 = empty`, `U_0 = O`
///   - `L_{k+1} = T(U_k)` (monotonically growing definitely-disproved obligations)
///   - `U_{k+1} = T(L_{k+1})` (monotonically shrinking possibly-disproved obligations)
///
/// Guaranteed to converge in at most `|O| + 1` rounds to the unique well-founded bounds
/// independent of graph size or obligation ordering. Fails closed if monotonicity or
/// convergence is ever violated.
fn compute_well_founded_disproof_bounds<F>(
    all_obligations: &BTreeSet<String>,
    mut evaluate_counterexamples: F,
) -> CoreResult<WellFoundedDisproofBounds>
where
    F: FnMut(&BTreeSet<String>) -> CoreResult<BTreeSet<String>>,
{
    let mut lower: BTreeSet<String> = BTreeSet::new();
    let mut upper: BTreeSet<String> = all_obligations.clone();
    let max_rounds = all_obligations.len().saturating_add(2);
    for _ in 0..max_rounds {
        let next_lower = evaluate_counterexamples(&upper)?;
        let next_upper = evaluate_counterexamples(&next_lower)?;
        if !lower.is_subset(&next_lower)
            || !next_upper.is_subset(&upper)
            || !next_lower.is_subset(&next_upper)
        {
            return Err(CoreError::Validation(
                "witness_solver_non_monotone: well-founded counterexample operator violated monotone L <= U invariant".into(),
            ));
        }
        if next_lower == lower && next_upper == upper {
            return Ok(WellFoundedDisproofBounds {
                definitely_disproved: lower,
                possibly_disproved: upper,
            });
        }
        lower = next_lower;
        upper = next_upper;
    }
    Err(CoreError::Validation(
        "witness_solver_non_convergent: well-founded counterexample fixed point did not converge within |O| + 2 rounds".into(),
    ))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveredNativeRootWitness {
    pub is_v2: bool,
    pub resolved: bool,
    pub outcome: Option<&'static str>,
    pub witness_kind: Option<&'static str>,
    pub witness_acceptance_ids: Vec<String>,
    pub witness_route_ids: Vec<String>,
    pub witness_acceptance_policies: BTreeMap<String, String>,
    pub witness_route_policies: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeliveredSummaryPolicy {
    V2,
    HistoricalV1,
}

fn has_any_v2_delivered_summary_fields(native: &Value) -> bool {
    if native.pointer("/state/root_resolution_eligible").is_some()
        || native.pointer("/state/root_resolution_outcome").is_some()
        || native
            .pointer("/state/root_witness_acceptance_ids")
            .is_some()
        || native.pointer("/state/root_witness_kind").is_some()
        || native.pointer("/state/root_witness_route_ids").is_some()
        || native.pointer("/state/witness_mode").is_some()
        || native.get("routes").is_some()
    {
        return true;
    }
    if native
        .get("checkpoints")
        .and_then(Value::as_array)
        .is_some_and(|ckpts| {
            ckpts.iter().any(|c| {
                c.get("result_candidate").is_some()
                    || c.get("result_candidate_digest").is_some()
                    || c.get("checkpoint_sha256").is_some()
                    || c.get("claim_identity").is_some()
            })
        })
    {
        return true;
    }
    native
        .get("acceptances")
        .and_then(Value::as_array)
        .is_some_and(|accs| {
            accs.iter().any(|a| {
                a.get("witness_eligible").is_some()
                    || a.get("formal_semantics").is_some()
                    || a.get("dependency_ids").is_some()
                    || a.get("route_id").is_some()
                    || a.get("formal_target").is_some()
                    || a.get("formal_correspondence_standing").is_some()
                    || a.get("checkpoint_sha256").is_some()
                    || a.get("claim_identity").is_some()
                    || a.get("result_candidate_digest").is_some()
            })
        })
}

pub(crate) fn is_v2_delivered_native_summary(native: &Value) -> bool {
    native
        .get("summary_policy_version")
        .and_then(Value::as_u64)
        .is_some_and(|v| v >= SUMMARY_POLICY_VERSION_V2)
        || has_any_v2_delivered_summary_fields(native)
}

fn classify_delivered_native_summary_policy(
    native: &Value,
    snap_opt: Option<&crate::store::StoreSnapshot>,
) -> CoreResult<DeliveredSummaryPolicy> {
    if let Some(ver_val) = native.get("summary_policy_version") {
        let Some(ver) = ver_val.as_u64() else {
            return Err(CoreError::Validation(
                "native_attempt_witness_invalid: native_attempt.summary_policy_version must be an integer".into(),
            ));
        };
        if ver == SUMMARY_POLICY_VERSION_V2 {
            return Ok(DeliveredSummaryPolicy::V2);
        }
        return Err(CoreError::Validation(format!(
            "native_attempt_witness_invalid: unsupported native_attempt.summary_policy_version {ver}"
        )));
    }
    if has_any_v2_delivered_summary_fields(native) {
        return Err(CoreError::Validation(
            "native_attempt_witness_invalid: v2 native_attempt is missing explicit summary_policy_version: 2".into(),
        ));
    }
    // Positive historical v1 provenance check: never allow stripping summary_policy_version
    // and v2 fields from a modern summary to reactivate historical v1 credit semantics (P0-2).
    let has_v1_schema = native.get("schema_version").and_then(Value::as_u64) == Some(1);
    let has_controller_actor = native
        .pointer("/provenance/actor_id")
        .and_then(Value::as_str)
        == Some("search-controller");
    let has_v1_delivery_id = native
        .pointer("/provenance/delivery_integrity_id")
        .and_then(Value::as_str)
        == Some(DELIVERY_ATTEMPT_INTEGRITY_ID);
    if !has_v1_schema || !has_controller_actor || !has_v1_delivery_id {
        return Err(CoreError::Validation(
            "native_attempt_witness_invalid: native_attempt lacks explicit summary_policy_version: 2 and positive historical v1 provenance".into(),
        ));
    }
    if let Some(snap) = snap_opt {
        let attack_root = native
            .get("attack_root")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let objective_id = native
            .get("objective_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if let Ok(cur_key) = compute_canonical_digest(&json!({
            "attack_root": attack_root,
            "objective_id": objective_id,
        })) && let Some(cur_ptr) = snap.get_record("native_attempt_current", &cur_key)
            && cur_ptr
                .get("summary_policy_version")
                .and_then(Value::as_u64)
                .is_some_and(|v| v >= SUMMARY_POLICY_VERSION_V2)
        {
            return Err(CoreError::Validation(
                "native_attempt_historical_downgrade_refused: native_attempt_current records summary_policy_version >= 2; cannot downgrade to historical v1".into(),
            ));
        }
        if let Some(route_links) = snap.records.get("native_route_review") {
            let has_v2_route_link = route_links.values().any(|stored| {
                stored.value.get("attack_root").and_then(Value::as_str) == Some(attack_root)
                    && stored.value.get("objective_id").and_then(Value::as_str)
                        == Some(objective_id)
            });
            if has_v2_route_link {
                return Err(CoreError::Validation(
                    "native_attempt_historical_downgrade_refused: store holds v2 native_route_review lineage for this objective; cannot downgrade to historical v1".into(),
                ));
            }
        }
        let mut historical_link_count = 0usize;
        if let Some(acc_links) = snap.records.get("native_acceptance_review") {
            for stored in acc_links.values() {
                if stored.value.get("attack_root").and_then(Value::as_str) != Some(attack_root)
                    || stored.value.get("objective_id").and_then(Value::as_str)
                        != Some(objective_id)
                {
                    continue;
                }
                let is_strict = stored
                    .value
                    .pointer("/review/strict_envelope")
                    .and_then(Value::as_bool)
                    == Some(true);
                let link_ver = stored
                    .value
                    .pointer("/review/summary_policy_version")
                    .and_then(Value::as_u64)
                    .unwrap_or(1);
                if is_strict || link_ver >= SUMMARY_POLICY_VERSION_V2 {
                    return Err(CoreError::Validation(
                        "native_attempt_historical_downgrade_refused: store holds v2 strict native_acceptance_review lineage for this objective; cannot downgrade to historical v1".into(),
                    ));
                }
                historical_link_count += 1;
            }
        }
        let has_accepted_acc = native
            .get("acceptances")
            .and_then(Value::as_array)
            .is_some_and(|accs| {
                accs.iter()
                    .any(|a| a.get("status").and_then(Value::as_str) == Some("accepted"))
            });
        if has_accepted_acc && historical_link_count == 0 {
            return Err(CoreError::Validation(
                "native_attempt_witness_invalid: historical v1 native_attempt with accepted outcomes requires historical native_acceptance_review provenance in store".into(),
            ));
        }
    }
    Ok(DeliveredSummaryPolicy::HistoricalV1)
}

fn parse_delivered_claim_assumptions_strict(
    claim_obj: &Value,
    label: &str,
) -> CoreResult<BTreeSet<String>> {
    match claim_obj.get("assumption_ids") {
        None => Ok(BTreeSet::new()),
        Some(Value::Array(items)) => {
            let mut set = BTreeSet::new();
            for (idx, item) in items.iter().enumerate() {
                let s = item
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        CoreError::Validation(format!(
                            "native_attempt_witness_invalid: {label}.assumption_ids[{idx}] must be a non-empty string"
                        ))
                    })?;
                set.insert(s.to_string());
            }
            Ok(set)
        }
        Some(_) => Err(CoreError::Validation(format!(
            "native_attempt_witness_invalid: {label}.assumption_ids must be an array of non-empty strings"
        ))),
    }
}

struct DeliveredObligationEntry<'a> {
    raw: &'a Value,
    assumptions: BTreeSet<String>,
    policy: &'static str,
    claim_identity: Option<String>,
}

struct DeliveredGraph<'a> {
    default_policy: &'static str,
    require_strict_v2: bool,
    obligations: BTreeMap<String, DeliveredObligationEntry<'a>>,
    checkpoints: BTreeMap<String, &'a Value>,
    acceptances: BTreeMap<String, &'a Value>,
    routes: BTreeMap<String, &'a Value>,
}

#[derive(Clone)]
struct DeliveredPositiveWitness {
    acceptance_ids: BTreeSet<String>,
    acceptance_policies: BTreeMap<String, String>,
    route_ids: BTreeSet<String>,
    route_policies: BTreeMap<String, String>,
}

fn is_delivered_acceptance_individually_valid(graph: &DeliveredGraph<'_>, acc: &Value) -> bool {
    if acc.get("status").and_then(Value::as_str) != Some("accepted") {
        return false;
    }
    let Some(outcome) = acc.get("outcome").and_then(Value::as_str).map(str::trim) else {
        return false;
    };
    let Some(ob_id) = acc
        .get("obligation_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return false;
    };
    let Some(ob_entry) = graph.obligations.get(ob_id) else {
        return false;
    };
    let Some(cid) = acc
        .get("checkpoint_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return false;
    };
    let Some(ckpt) = graph.checkpoints.get(cid).copied() else {
        return false;
    };
    let expected_ckpt_kind = match outcome {
        "reduction" => "reduction",
        "proof" | "counterexample" => "proof",
        "obstruction" => "obstruction",
        _ => return false,
    };
    if ckpt.get("kind").and_then(Value::as_str) != Some(expected_ckpt_kind) {
        return false;
    }
    if let Some(ckpt_ob) = ckpt
        .get("obligation_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if ckpt_ob != ob_id {
            return false;
        }
    } else if graph.require_strict_v2 {
        return false;
    }
    let Some(ob_claim_id) = ob_entry.claim_identity.as_deref() else {
        return false;
    };
    let Some(ckpt_claim) = ckpt.get("claim").filter(|v| v.is_object()) else {
        return false;
    };
    let Ok(ckpt_claim_id) = compute_claim_identity(ckpt_claim) else {
        return false;
    };
    if matches!(expected_ckpt_kind, "proof" | "reduction") && ckpt_claim_id != ob_claim_id {
        return false;
    }
    if let Some(exported_ckpt_cid) = ckpt
        .get("claim_identity")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && exported_ckpt_cid != ckpt_claim_id
    {
        return false;
    }
    if let Some(acc_cid) = acc
        .get("claim_identity")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if acc_cid != ob_claim_id {
            return false;
        }
    } else if graph.require_strict_v2 {
        return false;
    }
    let Some(standard) = acc
        .get("standard")
        .and_then(Value::as_str)
        .and_then(|raw| parse_strict_proof_policy(raw, "acceptance.standard").ok())
    else {
        return false;
    };
    let Some(classification) = acc
        .get("classification")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return false;
    };
    if graph.require_strict_v2 {
        let Some(ckpt_sha) = ckpt
            .get("checkpoint_sha256")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| validate_sha256_hex(s).is_ok())
        else {
            return false;
        };
        let Some(acc_ckpt_sha) = acc
            .get("checkpoint_sha256")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| validate_sha256_hex(s).is_ok())
        else {
            return false;
        };
        if ckpt_sha != acc_ckpt_sha {
            return false;
        }
        let Some(cand) = ckpt.get("result_candidate").and_then(Value::as_object) else {
            return false;
        };
        let Ok(cand_digest) = compute_canonical_digest(&Value::Object(cand.clone())) else {
            return false;
        };
        if let Some(exp_c_dig) = ckpt
            .get("result_candidate_digest")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && exp_c_dig != cand_digest
        {
            return false;
        }
        if let Some(acc_c_dig) = acc
            .get("result_candidate_digest")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && acc_c_dig != cand_digest
        {
            return false;
        }
        if cand.get("outcome").and_then(Value::as_str) != Some(outcome)
            || cand.get("claim_identity").and_then(Value::as_str) != Some(ckpt_claim_id.as_str())
            || cand.get("classification").and_then(Value::as_str) != Some(classification)
            || cand.get("standard").and_then(Value::as_str) != Some(standard)
        {
            return false;
        }
        let Some(acc_obj) = acc.as_object() else {
            return false;
        };
        let Ok(mut acc_deps) = parse_strict_dependency_ids(acc_obj, "acceptance") else {
            return false;
        };
        acc_deps.sort();
        let Some(cand_dep_arr) = cand.get("dependency_ids").and_then(Value::as_array) else {
            return false;
        };
        let mut cand_deps = Vec::with_capacity(cand_dep_arr.len());
        for d in cand_dep_arr {
            let Some(s) = d.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                return false;
            };
            cand_deps.push(s.to_string());
        }
        cand_deps.sort();
        if acc_deps != cand_deps {
            return false;
        }
        if expected_ckpt_kind == "reduction" {
            let Some(rid) = acc
                .get("route_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return false;
            };
            if cand.get("route_id").and_then(Value::as_str) != Some(rid) {
                return false;
            }
            if let Some(ckpt_rid) = ckpt
                .get("route_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                && ckpt_rid != rid
            {
                return false;
            }
            let Some(route) = graph.routes.get(rid).copied() else {
                return false;
            };
            if route.get("conclusion").and_then(Value::as_str) != Some(ob_id) {
                return false;
            }
            if let Some(cand_prem) = cand.get("premise_obligation_ids").and_then(Value::as_array) {
                let Some(route_prem) = route.get("premises").and_then(Value::as_array) else {
                    return false;
                };
                if cand_prem != route_prem {
                    return false;
                }
            }
        }
    }
    if !is_acceptance_formal_correspondence_settled(acc, ob_entry.policy) {
        return false;
    }
    if standard == "lean-kernel" {
        let corr = acc
            .get("formal_correspondence_standing")
            .and_then(Value::as_str)
            .or_else(|| {
                acc.pointer("/formal_target/correspondence_standing")
                    .and_then(Value::as_str)
            });
        if !matches!(
            corr,
            Some(FORMAL_CORRESPONDENCE_DIRECT | FORMAL_CORRESPONDENCE_REVIEW_ATTESTED)
        ) {
            return false;
        }
        let Some(ft) = acc.get("formal_target").filter(|v| v.is_object()) else {
            return false;
        };
        let exp_prems = ft
            .get("premise_targets")
            .and_then(Value::as_array)
            .map(Vec::len)
            .unwrap_or(0);
        let Some(sem) = acc.get("formal_semantics").filter(|v| v.is_object()) else {
            return false;
        };
        if validate_formal_semantics_value(sem, None, Some(exp_prems)).is_err() {
            return false;
        }
    }
    true
}

fn delivered_acceptance_matches_lean_semantics(
    acc: &Value,
    req_sem: Option<&RequiredLeanSemantics>,
) -> bool {
    let Some(req) = req_sem else {
        return true;
    };
    if acc.get("standard").and_then(Value::as_str) != Some("lean-kernel") {
        return false;
    }
    let Some(prop) = acc
        .pointer("/formal_target/proposition")
        .and_then(Value::as_str)
    else {
        return false;
    };
    if collapse_whitespace_str(prop) != req.proposition_norm {
        return false;
    }
    let exp_prems = acc
        .pointer("/formal_target/premise_targets")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    let Some(sem) = acc.get("formal_semantics").filter(|v| v.is_object()) else {
        return false;
    };
    let Ok(valid_sem) = validate_formal_semantics_value(sem, None, Some(exp_prems)) else {
        return false;
    };
    valid_sem.get("lean_program_sha256").and_then(Value::as_str)
        == Some(req.lean_program_sha256.as_str())
        && valid_sem
            .get("conclusion_semantic_digest")
            .and_then(Value::as_str)
            == Some(req.conclusion_semantic_digest.as_str())
}

struct DeliveredSearchCtx<'a> {
    graph: &'a DeliveredGraph<'a>,
    excluded_obs: &'a BTreeSet<String>,
    allowed_acc_ids: Option<&'a BTreeSet<String>>,
    allowed_route_ids: Option<&'a BTreeSet<String>>,
}

struct DeliveredSolverMemo {
    visiting: BTreeSet<(String, String, Option<RequiredLeanSemantics>)>,
    memo:
        BTreeMap<(String, String, Option<RequiredLeanSemantics>), Option<DeliveredPositiveWitness>>,
    work_units: usize,
}

impl DeliveredSolverMemo {
    fn new() -> Self {
        Self {
            visiting: BTreeSet::new(),
            memo: BTreeMap::new(),
            work_units: 0,
        }
    }
}

fn check_delivered_dep_subgraph_acyclic(
    graph: &DeliveredGraph<'_>,
    seed_ids: &BTreeMap<String, &'static str>,
) -> bool {
    fn dfs(graph: &DeliveredGraph<'_>, cur: &str, color: &mut BTreeMap<String, u8>) -> bool {
        match color.get(cur).copied() {
            Some(1) => return false,
            Some(2) => return true,
            _ => {}
        }
        color.insert(cur.to_string(), 1);
        if let Some(acc) = graph.acceptances.get(cur)
            && let Some(dep_arr) = acc.get("dependency_ids").and_then(Value::as_array)
        {
            for dv in dep_arr {
                let Some(dep_id) = dv.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                    return false;
                };
                if !dfs(graph, dep_id, color) {
                    return false;
                }
            }
        }
        color.insert(cur.to_string(), 2);
        true
    }
    let mut color: BTreeMap<String, u8> = BTreeMap::new();
    for seed_id in seed_ids.keys() {
        if !dfs(graph, seed_id, &mut color) {
            return false;
        }
    }
    true
}

fn collect_delivered_acceptance_dep_closure(
    ctx: &DeliveredSearchCtx<'_>,
    seed_policies: &BTreeMap<String, &'static str>,
) -> Option<BTreeMap<String, String>> {
    if seed_policies.is_empty() || !check_delivered_dep_subgraph_acyclic(ctx.graph, seed_policies) {
        return None;
    }
    let mut seed_ce_obs: BTreeSet<&str> = BTreeSet::new();
    for sid in seed_policies.keys() {
        if let Some(acc) = ctx.graph.acceptances.get(sid)
            && acc.get("outcome").and_then(Value::as_str) == Some("counterexample")
            && let Some(oid) = acc.get("obligation_id").and_then(Value::as_str)
        {
            seed_ce_obs.insert(oid);
        }
    }
    let mut best_policy: BTreeMap<String, &'static str> = BTreeMap::new();
    let mut queue: VecDeque<(String, &'static str)> = VecDeque::new();
    for (aid, pol) in seed_policies {
        queue.push_back((aid.clone(), *pol));
    }
    while let Some((cur, incoming_policy)) = queue.pop_front() {
        if let Some(allowed) = ctx.allowed_acc_ids
            && !allowed.contains(&cur)
        {
            return None;
        }
        let acc = ctx.graph.acceptances.get(&cur).copied()?;
        if !is_delivered_acceptance_individually_valid(ctx.graph, acc) {
            return None;
        }
        let is_seed = seed_policies.contains_key(&cur);
        let outcome = acc.get("outcome").and_then(Value::as_str).unwrap_or("");
        if !is_seed && outcome != "proof" {
            return None;
        }
        let ob_id = acc.get("obligation_id").and_then(Value::as_str)?;
        let ob_entry = ctx.graph.obligations.get(ob_id)?;
        if (!is_seed || outcome != "counterexample") && ctx.excluded_obs.contains(ob_id) {
            return None;
        }
        if !is_seed && seed_ce_obs.contains(ob_id) {
            return None;
        }
        let acc_std = acc
            .get("standard")
            .and_then(Value::as_str)
            .and_then(|s| parse_strict_proof_policy(s, "acceptance.standard").ok())?;
        let eff_policy = select_stricter_proof_policy(
            select_stricter_proof_policy(incoming_policy, ob_entry.policy),
            acc_std,
        );
        if let Some(&prev) = best_policy.get(&cur)
            && resolve_proof_policy_rank(prev) >= resolve_proof_policy_rank(eff_policy)
        {
            continue;
        }
        if !acceptance_satisfies_policy(acc, eff_policy) {
            return None;
        }
        let mut deps = Vec::new();
        if let Some(raw_deps) = acc.get("dependency_ids").filter(|v| !v.is_null()) {
            let dep_arr = raw_deps.as_array()?;
            for dep_val in dep_arr {
                let dep_id = dep_val.as_str().map(str::trim).filter(|s| !s.is_empty())?;
                if dep_id == cur {
                    return None;
                }
                let dep_acc = ctx.graph.acceptances.get(dep_id).copied()?;
                let dep_ob_id = dep_acc.get("obligation_id").and_then(Value::as_str)?;
                let dep_ob = ctx.graph.obligations.get(dep_ob_id)?;
                if !dep_ob.assumptions.is_subset(&ob_entry.assumptions) {
                    return None;
                }
                deps.push(dep_id.to_string());
            }
        }
        best_policy.insert(cur, eff_policy);
        for dep_id in deps {
            queue.push_back((dep_id, eff_policy));
        }
    }
    Some(
        best_policy
            .into_iter()
            .map(|(k, v)| (k, v.to_string()))
            .collect(),
    )
}

fn extract_delivered_lean_reduction_bindings(
    graph: &DeliveredGraph<'_>,
    red_acc: &Value,
    route_premises: &[String],
) -> Option<BTreeMap<String, RequiredLeanSemantics>> {
    if red_acc.get("standard").and_then(Value::as_str) != Some("lean-kernel") {
        return None;
    }
    let ft = red_acc.get("formal_target").filter(|v| v.is_object())?;
    let prem_targets = ft.get("premise_targets").and_then(Value::as_array)?;
    if prem_targets.len() != route_premises.len() || prem_targets.is_empty() {
        return None;
    }
    let sem = red_acc.get("formal_semantics").filter(|v| v.is_object())?;
    let valid_sem = validate_formal_semantics_value(sem, None, Some(prem_targets.len())).ok()?;
    let lean_sha = valid_sem
        .get("lean_program_sha256")
        .and_then(Value::as_str)?;
    let prem_digs = valid_sem
        .get("premise_semantic_digests")
        .and_then(Value::as_array)?;
    if prem_digs.len() != route_premises.len() {
        return None;
    }
    let mut map = BTreeMap::new();
    for (idx, expected_prem_ob) in route_premises.iter().enumerate() {
        let pt = prem_targets.get(idx)?;
        let pt_ob = pt
            .get("obligation_id")
            .and_then(Value::as_str)
            .map(str::trim)?;
        if pt_ob != expected_prem_ob.as_str() {
            return None;
        }
        let prop = pt
            .get("proposition")
            .and_then(Value::as_str)
            .map(str::trim)?;
        if prop.is_empty() {
            return None;
        }
        let dig = prem_digs.get(idx)?.as_str()?;
        let ob_entry = graph.obligations.get(expected_prem_ob)?;
        let ob_stmt = ob_entry
            .raw
            .pointer("/claim/statement")
            .and_then(Value::as_str)
            .map(str::trim)?;
        let pt_stmt = pt
            .get("claim_statement")
            .and_then(Value::as_str)
            .map(str::trim)?;
        if pt_stmt != ob_stmt {
            return None;
        }
        let pt_assumps = parse_delivered_claim_assumptions_strict(pt, "premise_target").ok()?;
        if pt_assumps != ob_entry.assumptions {
            return None;
        }
        map.insert(
            expected_prem_ob.clone(),
            RequiredLeanSemantics {
                proposition_norm: collapse_whitespace_str(prop),
                lean_program_sha256: lean_sha.to_string(),
                conclusion_semantic_digest: dig.to_string(),
            },
        );
    }
    Some(map)
}

/// Memoized, cycle-safe, bounded positive witness solver over the delivered graph (P1-6).
/// Returns `(Option<DeliveredPositiveWitness>, hit_cycle)`. Never performs Cartesian product
/// enumeration or silent truncation; fails closed on exceeding `MAX_WITNESS_WORK_UNITS`.
fn solve_delivered_positive_witness(
    ctx: &DeliveredSearchCtx<'_>,
    ob_id: &str,
    required_policy: &'static str,
    required_lean_sem: Option<&RequiredLeanSemantics>,
    allow_direct: bool,
    allow_routes: bool,
    memo: &mut DeliveredSolverMemo,
) -> CoreResult<(Option<DeliveredPositiveWitness>, bool)> {
    memo.work_units = memo.work_units.saturating_add(1);
    if memo.work_units > MAX_WITNESS_WORK_UNITS {
        return Err(CoreError::Validation(format!(
            "native_attempt_witness_resource_limit: delivered witness reconstruction exceeded {MAX_WITNESS_WORK_UNITS} work units"
        )));
    }
    if ctx.excluded_obs.contains(ob_id) {
        return Ok((None, false));
    }
    let Some(ob_entry) = ctx.graph.obligations.get(ob_id) else {
        return Ok((None, false));
    };
    let effective_policy = select_stricter_proof_policy(required_policy, ob_entry.policy);
    let can_cache = allow_direct && allow_routes;
    let memo_key = (
        ob_id.to_string(),
        effective_policy.to_string(),
        required_lean_sem.cloned(),
    );
    if can_cache && let Some(cached) = memo.memo.get(&memo_key) {
        return Ok((cached.clone(), false));
    }
    if !memo.visiting.insert(memo_key.clone()) {
        return Ok((None, true));
    }

    let mut result: Option<DeliveredPositiveWitness> = None;
    let mut hit_cycle = false;

    if allow_direct {
        let mut direct_candidates: Vec<(&String, &Value)> = ctx
            .graph
            .acceptances
            .iter()
            .filter(|(aid, acc)| {
                ctx.allowed_acc_ids.is_none_or(|a| a.contains(*aid))
                    && acc.get("obligation_id").and_then(Value::as_str) == Some(ob_id)
                    && acc.get("outcome").and_then(Value::as_str) == Some("proof")
            })
            .map(|(aid, acc)| (aid, *acc))
            .collect();
        direct_candidates.sort_by(|(a_id, a_val), (b_id, b_val)| {
            let rank = |acc: &Value| {
                let std_name = acc
                    .get("standard")
                    .and_then(Value::as_str)
                    .unwrap_or("reviewed");
                let corr_rank = match acc
                    .pointer("/formal_target/correspondence_standing")
                    .and_then(Value::as_str)
                    .or_else(|| {
                        acc.get("formal_correspondence_standing")
                            .and_then(Value::as_str)
                    }) {
                    Some(FORMAL_CORRESPONDENCE_DIRECT) => 2u8,
                    Some(FORMAL_CORRESPONDENCE_REVIEW_ATTESTED) => 1u8,
                    _ => 0u8,
                };
                (resolve_proof_policy_rank(std_name), corr_rank)
            };
            rank(b_val).cmp(&rank(a_val)).then_with(|| a_id.cmp(b_id))
        });
        for (aid, acc) in direct_candidates {
            if !delivered_acceptance_matches_lean_semantics(acc, required_lean_sem) {
                continue;
            }
            let mut seed = BTreeMap::new();
            seed.insert(aid.clone(), effective_policy);
            if let Some(expanded) = collect_delivered_acceptance_dep_closure(ctx, &seed) {
                let acc_ids: BTreeSet<String> = expanded.keys().cloned().collect();
                result = Some(DeliveredPositiveWitness {
                    acceptance_ids: acc_ids,
                    acceptance_policies: expanded,
                    route_ids: BTreeSet::new(),
                    route_policies: BTreeMap::new(),
                });
                break;
            }
        }
    }

    if result.is_none() && allow_routes {
        for (rid, route) in &ctx.graph.routes {
            if let Some(allowed_r) = ctx.allowed_route_ids
                && !allowed_r.contains(rid)
            {
                continue;
            }
            if route.get("conclusion").and_then(Value::as_str) != Some(ob_id)
                || !is_route_established(route)
            {
                continue;
            }
            let Some(prem_arr) = route.get("premises").and_then(Value::as_array) else {
                continue;
            };
            if prem_arr.is_empty() {
                continue;
            }
            let mut prem_ids = Vec::with_capacity(prem_arr.len());
            let mut prems_ok = true;
            for pv in prem_arr {
                let Some(pid) = pv.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                    prems_ok = false;
                    break;
                };
                let Some(prem_ob) = ctx.graph.obligations.get(pid) else {
                    prems_ok = false;
                    break;
                };
                if !prem_ob.assumptions.is_subset(&ob_entry.assumptions) {
                    prems_ok = false;
                    break;
                }
                prem_ids.push(pid.to_string());
            }
            if !prems_ok {
                continue;
            }
            let Some(est) = route.get("establishment").and_then(Value::as_object) else {
                continue;
            };
            let est_kind = est.get("kind").and_then(Value::as_str).unwrap_or("");
            let mut base_seeds: BTreeMap<String, &'static str> = BTreeMap::new();
            let (route_eff_policy, lean_prem_map) = match est_kind {
                "reduction_acceptance" => {
                    let Some(red_aid) = est
                        .get("acceptance_id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    if let Some(allowed_a) = ctx.allowed_acc_ids
                        && !allowed_a.contains(red_aid)
                    {
                        continue;
                    }
                    let Some(red_acc) = ctx.graph.acceptances.get(red_aid).copied() else {
                        continue;
                    };
                    if red_acc.get("obligation_id").and_then(Value::as_str) != Some(ob_id)
                        || red_acc.get("outcome").and_then(Value::as_str) != Some("reduction")
                        || red_acc.get("route_id").and_then(Value::as_str) != Some(rid.as_str())
                    {
                        continue;
                    }
                    if !delivered_acceptance_matches_lean_semantics(red_acc, required_lean_sem) {
                        continue;
                    }
                    let Some(red_std) = red_acc
                        .get("standard")
                        .and_then(Value::as_str)
                        .and_then(|s| parse_strict_proof_policy(s, "acceptance.standard").ok())
                    else {
                        continue;
                    };
                    let r_eff = select_stricter_proof_policy(effective_policy, red_std);
                    base_seeds.insert(red_aid.to_string(), r_eff);
                    if collect_delivered_acceptance_dep_closure(ctx, &base_seeds).is_none() {
                        continue;
                    }
                    let lmap = if r_eff == "lean-kernel" || required_lean_sem.is_some() {
                        let Some(m) = extract_delivered_lean_reduction_bindings(
                            ctx.graph, red_acc, &prem_ids,
                        ) else {
                            continue;
                        };
                        Some(m)
                    } else {
                        None
                    };
                    (r_eff, lmap)
                }
                "route_review" => {
                    if effective_policy == "lean-kernel" || required_lean_sem.is_some() {
                        continue;
                    }
                    if est
                        .get("review_id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .is_none_or(str::is_empty)
                    {
                        continue;
                    }
                    if effective_policy == "certificate"
                        && est.get("classification").and_then(Value::as_str) != Some("analytical")
                    {
                        continue;
                    }
                    (effective_policy, None)
                }
                _ => continue,
            };

            let mut combined_seeds: BTreeMap<String, &'static str> = base_seeds;
            let mut combined_routes = BTreeSet::new();
            let mut combined_route_policies: BTreeMap<String, String> = BTreeMap::new();
            let mut all_ok = true;
            for pid in &prem_ids {
                let prem_req = lean_prem_map.as_ref().and_then(|m| m.get(pid));
                if lean_prem_map.is_some() && prem_req.is_none() {
                    all_ok = false;
                    break;
                }
                let (sub_opt, sub_cycle) = solve_delivered_positive_witness(
                    ctx,
                    pid,
                    route_eff_policy,
                    prem_req,
                    true,
                    true,
                    memo,
                )?;
                if sub_cycle {
                    hit_cycle = true;
                }
                match sub_opt {
                    Some(sw) if !sw.acceptance_ids.is_empty() => {
                        for (aid, pol_str) in &sw.acceptance_policies {
                            let pol = canonicalize_proof_policy(pol_str.as_str());
                            let entry = combined_seeds.entry(aid.clone()).or_insert(pol);
                            *entry = select_stricter_proof_policy(entry, pol);
                        }
                        combined_routes.extend(sw.route_ids);
                        for (sr_id, sr_pol) in sw.route_policies {
                            let entry = combined_route_policies
                                .entry(sr_id)
                                .or_insert_with(|| sr_pol.clone());
                            *entry = select_stricter_proof_policy(entry.as_str(), sr_pol.as_str())
                                .to_string();
                        }
                    }
                    _ => {
                        all_ok = false;
                        break;
                    }
                }
            }
            if all_ok
                && let Some(expanded) =
                    collect_delivered_acceptance_dep_closure(ctx, &combined_seeds)
                && !expanded.is_empty()
            {
                let acc_ids: BTreeSet<String> = expanded.keys().cloned().collect();
                combined_routes.insert(rid.clone());
                let r_entry = combined_route_policies
                    .entry(rid.clone())
                    .or_insert_with(|| route_eff_policy.to_string());
                *r_entry =
                    select_stricter_proof_policy(r_entry.as_str(), route_eff_policy).to_string();
                result = Some(DeliveredPositiveWitness {
                    acceptance_ids: acc_ids,
                    acceptance_policies: expanded,
                    route_ids: combined_routes,
                    route_policies: combined_route_policies,
                });
                break;
            }
        }
    }

    memo.visiting.remove(&memo_key);
    if can_cache && (result.is_some() || !hit_cycle) {
        memo.memo.insert(memo_key, result.clone());
    }
    Ok((result, hit_cycle))
}

struct DeliveredWellFoundedSets {
    disproved_obs: BTreeSet<String>,
    conflicted_obs: BTreeSet<String>,
    excluded_positive_obs: BTreeSet<String>,
}

fn solve_delivered_well_founded_sets(
    graph: &DeliveredGraph<'_>,
) -> CoreResult<DeliveredWellFoundedSets> {
    let all_obs: BTreeSet<String> = graph.obligations.keys().cloned().collect();
    let bounds = compute_well_founded_disproof_bounds(&all_obs, |excluded| {
        let dis_ctx = DeliveredSearchCtx {
            graph,
            excluded_obs: excluded,
            allowed_acc_ids: None,
            allowed_route_ids: None,
        };
        let mut next_disproved = BTreeSet::new();
        for (aid, acc) in &graph.acceptances {
            if acc.get("outcome").and_then(Value::as_str) != Some("counterexample") {
                continue;
            }
            let Some(oid) = acc.get("obligation_id").and_then(Value::as_str) else {
                continue;
            };
            let Some(ob_entry) = graph.obligations.get(oid) else {
                continue;
            };
            let mut seed = BTreeMap::new();
            seed.insert(aid.clone(), ob_entry.policy);
            if collect_delivered_acceptance_dep_closure(&dis_ctx, &seed).is_some() {
                next_disproved.insert(oid.to_string());
            }
        }
        Ok(next_disproved)
    })?;
    let mut conflicted_obs: BTreeSet<String> = bounds
        .possibly_disproved
        .difference(&bounds.definitely_disproved)
        .cloned()
        .collect();
    for oid in &bounds.definitely_disproved {
        let Some(ob_entry) = graph.obligations.get(oid) else {
            continue;
        };
        let mut pos_excluded = bounds.definitely_disproved.clone();
        pos_excluded.remove(oid);
        let conf_ctx = DeliveredSearchCtx {
            graph,
            excluded_obs: &pos_excluded,
            allowed_acc_ids: None,
            allowed_route_ids: None,
        };
        let mut memo = DeliveredSolverMemo::new();
        let (pos_opt, _) = solve_delivered_positive_witness(
            &conf_ctx,
            oid,
            ob_entry.policy,
            None,
            true,
            true,
            &mut memo,
        )?;
        if pos_opt.is_some() {
            conflicted_obs.insert(oid.clone());
        }
    }
    let disproved_obs: BTreeSet<String> = bounds
        .definitely_disproved
        .difference(&conflicted_obs)
        .cloned()
        .collect();
    Ok(DeliveredWellFoundedSets {
        disproved_obs,
        conflicted_obs,
        excluded_positive_obs: bounds.possibly_disproved,
    })
}

fn parse_delivered_v2_graph<'a>(
    native: &'a Value,
    root_ob: &str,
    require_strict_v2: bool,
) -> CoreResult<DeliveredGraph<'a>> {
    let default_policy = native
        .pointer("/contract/proof_policy")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CoreError::Validation(
                "native_attempt_witness_invalid: v2 native_attempt missing contract.proof_policy"
                    .into(),
            )
        })
        .and_then(|raw| parse_strict_proof_policy(raw, "contract.proof_policy"))?;
    let contract_orig_policy_opt = native
        .pointer("/contract/original_claim/proof_policy")
        .and_then(Value::as_str)
        .map(|raw| parse_strict_proof_policy(raw, "contract.original_claim.proof_policy"))
        .transpose()?;

    let obligations_arr = native
        .get("obligations")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            CoreError::Validation(
                "native_attempt_witness_invalid: v2 native_attempt missing obligations array"
                    .into(),
            )
        })?;
    let mut obligations_map: BTreeMap<String, DeliveredObligationEntry<'a>> = BTreeMap::new();
    for (idx, ob) in obligations_arr.iter().enumerate() {
        let oid = ob
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "native_attempt_witness_invalid: obligations[{idx}] missing id"
                ))
            })?;
        let claim = ob.get("claim").filter(|v| v.is_object()).ok_or_else(|| {
            CoreError::Validation(format!(
                "native_attempt_witness_invalid: obligations[{idx}] ('{oid}') missing claim"
            ))
        })?;
        let assumps = parse_delivered_claim_assumptions_strict(
            claim,
            &format!("obligations[{idx}] ('{oid}').claim"),
        )?;
        let claim_pol = claim
            .get("proof_policy")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "native_attempt_witness_invalid: obligations[{idx}] ('{oid}').claim missing proof_policy"
                ))
            })
            .and_then(|raw| {
                parse_strict_proof_policy(
                    raw,
                    &format!("obligations[{idx}] ('{oid}').claim.proof_policy"),
                )
            })?;
        let ob_pol = ob
            .get("proof_policy")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "native_attempt_witness_invalid: obligations[{idx}] ('{oid}') missing proof_policy"
                ))
            })
            .and_then(|raw| {
                parse_strict_proof_policy(raw, &format!("obligations[{idx}] ('{oid}').proof_policy"))
            })?;
        if ob_pol != claim_pol {
            return Err(CoreError::Validation(format!(
                "native_attempt_witness_invalid: obligations[{idx}] ('{oid}').proof_policy '{ob_pol}' contradicts claim.proof_policy '{claim_pol}'"
            )));
        }
        if oid == root_ob
            && let Some(orig_pol) = contract_orig_policy_opt
            && claim_pol != orig_pol
        {
            return Err(CoreError::Validation(format!(
                "native_attempt_witness_invalid: root obligation '{oid}'.claim.proof_policy '{claim_pol}' contradicts contract.original_claim.proof_policy '{orig_pol}'"
            )));
        }
        let claim_identity = Some(compute_claim_identity(claim)?);
        if obligations_map
            .insert(
                oid.to_string(),
                DeliveredObligationEntry {
                    raw: ob,
                    assumptions: assumps,
                    policy: claim_pol,
                    claim_identity,
                },
            )
            .is_some()
        {
            return Err(CoreError::Validation(format!(
                "native_attempt_witness_invalid: duplicate obligation id '{oid}'"
            )));
        }
    }
    if !obligations_map.contains_key(root_ob) {
        return Err(CoreError::Validation(format!(
            "native_attempt_witness_invalid: root obligation '{root_ob}' is missing from obligations"
        )));
    }

    let checkpoints_arr = native
        .get("checkpoints")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            CoreError::Validation(
                "native_attempt_witness_invalid: v2 native_attempt missing checkpoints array"
                    .into(),
            )
        })?;
    let mut checkpoints_map = BTreeMap::new();
    for (idx, c) in checkpoints_arr.iter().enumerate() {
        let cid = c
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "native_attempt_witness_invalid: checkpoints[{idx}] missing id"
                ))
            })?;
        if checkpoints_map.insert(cid.to_string(), c).is_some() {
            return Err(CoreError::Validation(format!(
                "native_attempt_witness_invalid: duplicate checkpoint id '{cid}'"
            )));
        }
    }

    let acceptances_arr = native
        .get("acceptances")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            CoreError::Validation(
                "native_attempt_witness_invalid: v2 native_attempt missing acceptances array"
                    .into(),
            )
        })?;
    let mut acceptances_map = BTreeMap::new();
    for (idx, acc) in acceptances_arr.iter().enumerate() {
        let aid = acc
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "native_attempt_witness_invalid: acceptances[{idx}] missing id"
                ))
            })?;
        if acceptances_map.insert(aid.to_string(), acc).is_some() {
            return Err(CoreError::Validation(format!(
                "native_attempt_witness_invalid: duplicate acceptance id '{aid}'"
            )));
        }
    }

    let routes_arr = native
        .get("routes")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            CoreError::Validation(
                "native_attempt_witness_invalid: v2 native_attempt missing routes array".into(),
            )
        })?;
    let mut routes_map = BTreeMap::new();
    for (idx, r) in routes_arr.iter().enumerate() {
        let rid = r
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "native_attempt_witness_invalid: routes[{idx}] missing id"
                ))
            })?;
        if routes_map.insert(rid.to_string(), r).is_some() {
            return Err(CoreError::Validation(format!(
                "native_attempt_witness_invalid: duplicate route id '{rid}'"
            )));
        }
    }

    // Validate reduction acceptances always reference a real route in native.routes.
    for (aid, acc) in &acceptances_map {
        if acc.get("status").and_then(Value::as_str) == Some("accepted")
            && acc.get("outcome").and_then(Value::as_str) == Some("reduction")
        {
            let rid = acc
                .get("route_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    CoreError::Validation(format!(
                        "native_attempt_witness_invalid: accepted reduction '{aid}' is missing route_id"
                    ))
                })?;
            let route = routes_map.get(rid).ok_or_else(|| {
                CoreError::Validation(format!(
                    "native_attempt_witness_invalid: accepted reduction '{aid}' references missing route '{rid}'"
                ))
            })?;
            if route
                .get("conclusion")
                .and_then(Value::as_str)
                .map(str::trim)
                != acc
                    .get("obligation_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
            {
                return Err(CoreError::Validation(format!(
                    "native_attempt_witness_invalid: reduction '{aid}' obligation disagrees with route '{rid}' conclusion"
                )));
            }
        }
    }

    Ok(DeliveredGraph {
        default_policy,
        require_strict_v2,
        obligations: obligations_map,
        checkpoints: checkpoints_map,
        acceptances: acceptances_map,
        routes: routes_map,
    })
}

/// Independently validates the composed root witness of a delivered `native_attempt` summary
/// (P0-1, P0-2, P1-6): requires explicit `summary_policy_version: 2` or positive historical v1
/// provenance, runs shared well-founded 3-valued conflict semantics, enforces mandatory
/// checkpoint ownership, claim identity, policy agreement, and Lean semantic edge equality,
/// and directly verifies exported witness IDs with memoized, bounded traversal.
pub(crate) fn validate_delivered_native_root_witness_in_snapshot(
    native: &Value,
    snap_opt: Option<&crate::store::StoreSnapshot>,
) -> CoreResult<DeliveredNativeRootWitness> {
    let proof_status = native
        .get("state")
        .and_then(|s| s.get("proof_status"))
        .and_then(Value::as_str);
    let root_ob = native
        .get("contract")
        .and_then(|c| c.get("root_obligation"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("obligation-000001");

    let summary_policy = classify_delivered_native_summary_policy(native, snap_opt)?;
    if summary_policy == DeliveredSummaryPolicy::HistoricalV1 {
        if proof_status == Some("invalidated") {
            return Ok(DeliveredNativeRootWitness {
                is_v2: false,
                resolved: false,
                outcome: None,
                witness_kind: None,
                witness_acceptance_ids: Vec::new(),
                witness_route_ids: Vec::new(),
                witness_acceptance_policies: BTreeMap::new(),
                witness_route_policies: BTreeMap::new(),
            });
        }
        let default_policy = native
            .pointer("/contract/proof_policy")
            .and_then(Value::as_str)
            .map(|raw| parse_strict_proof_policy(raw, "contract.proof_policy"))
            .transpose()?
            .ok_or_else(|| {
                CoreError::Validation(
                    "native_attempt_witness_invalid: historical native_attempt is missing contract.proof_policy".into(),
                )
            })?;
        let obligations_arr = native
            .get("obligations")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                CoreError::Validation(
                    "native_attempt_witness_invalid: historical native_attempt missing obligations array".into(),
                )
            })?;
        let mut obligations_map = BTreeMap::new();
        for (idx, ob) in obligations_arr.iter().enumerate() {
            let oid = ob
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    CoreError::Validation(format!(
                        "native_attempt_witness_invalid: obligations[{idx}] missing id"
                    ))
                })?;
            let claim = ob.get("claim").filter(|v| v.is_object()).ok_or_else(|| {
                CoreError::Validation(format!(
                    "native_attempt_witness_invalid: obligations[{idx}] ('{oid}') missing claim"
                ))
            })?;
            let assumps = parse_delivered_claim_assumptions_strict(
                claim,
                &format!("obligations[{idx}] ('{oid}').claim"),
            )?;
            let ob_pol = match claim.get("proof_policy").and_then(Value::as_str) {
                Some(raw) => parse_strict_proof_policy(
                    raw,
                    &format!("obligations[{idx}].claim.proof_policy"),
                )?,
                None => default_policy,
            };
            let claim_identity = compute_claim_identity(claim).ok();
            obligations_map.insert(
                oid.to_string(),
                DeliveredObligationEntry {
                    raw: ob,
                    assumptions: assumps,
                    policy: ob_pol,
                    claim_identity,
                },
            );
        }
        let mut checkpoints_map = BTreeMap::new();
        if let Some(ckpts) = native.get("checkpoints").and_then(Value::as_array) {
            for c in ckpts {
                if let Some(cid) = c.get("id").and_then(Value::as_str).map(str::trim)
                    && !cid.is_empty()
                {
                    checkpoints_map.insert(cid.to_string(), c);
                }
            }
        }
        let mut acceptances_map = BTreeMap::new();
        if let Some(accs) = native.get("acceptances").and_then(Value::as_array) {
            for a in accs {
                if let Some(aid) = a.get("id").and_then(Value::as_str).map(str::trim)
                    && !aid.is_empty()
                {
                    acceptances_map.insert(aid.to_string(), a);
                }
            }
        }
        let graph = DeliveredGraph {
            default_policy,
            require_strict_v2: false,
            obligations: obligations_map,
            checkpoints: checkpoints_map,
            acceptances: acceptances_map,
            routes: BTreeMap::new(),
        };
        let wf = solve_delivered_well_founded_sets(&graph)?;
        if wf.conflicted_obs.contains(root_ob) {
            return Ok(DeliveredNativeRootWitness {
                is_v2: false,
                resolved: false,
                outcome: None,
                witness_kind: None,
                witness_acceptance_ids: Vec::new(),
                witness_route_ids: Vec::new(),
                witness_acceptance_policies: BTreeMap::new(),
                witness_route_policies: BTreeMap::new(),
            });
        }
        let root_policy = graph
            .obligations
            .get(root_ob)
            .map(|e| e.policy)
            .unwrap_or(graph.default_policy);
        let full_ctx = DeliveredSearchCtx {
            graph: &graph,
            excluded_obs: &wf.excluded_positive_obs,
            allowed_acc_ids: None,
            allowed_route_ids: None,
        };
        let mut memo = DeliveredSolverMemo::new();
        let (proof_opt, _) = solve_delivered_positive_witness(
            &full_ctx,
            root_ob,
            root_policy,
            None,
            true,
            false,
            &mut memo,
        )?;
        if let Some(pw) = proof_opt {
            return Ok(DeliveredNativeRootWitness {
                is_v2: false,
                resolved: true,
                outcome: Some("proof"),
                witness_kind: Some("direct_proof"),
                witness_acceptance_ids: pw.acceptance_ids.into_iter().collect(),
                witness_route_ids: Vec::new(),
                witness_acceptance_policies: pw.acceptance_policies,
                witness_route_policies: BTreeMap::new(),
            });
        }
        if wf.disproved_obs.contains(root_ob) {
            for (aid, acc) in &graph.acceptances {
                if acc.get("obligation_id").and_then(Value::as_str) != Some(root_ob)
                    || acc.get("outcome").and_then(Value::as_str) != Some("counterexample")
                {
                    continue;
                }
                let mut seed = BTreeMap::new();
                seed.insert(aid.clone(), root_policy);
                if let Some(expanded) = collect_delivered_acceptance_dep_closure(&full_ctx, &seed) {
                    return Ok(DeliveredNativeRootWitness {
                        is_v2: false,
                        resolved: true,
                        outcome: Some("counterexample"),
                        witness_kind: Some("direct_counterexample"),
                        witness_acceptance_ids: expanded.keys().cloned().collect(),
                        witness_route_ids: Vec::new(),
                        witness_acceptance_policies: expanded,
                        witness_route_policies: BTreeMap::new(),
                    });
                }
            }
        }
        return Ok(DeliveredNativeRootWitness {
            is_v2: false,
            resolved: false,
            outcome: None,
            witness_kind: None,
            witness_acceptance_ids: Vec::new(),
            witness_route_ids: Vec::new(),
            witness_acceptance_policies: BTreeMap::new(),
            witness_route_policies: BTreeMap::new(),
        });
    }

    // Current v2 summary: require explicit summary_policy_version: 2, strict policies,
    // mandatory checkpoint/claim binding, well-founded conflict resolution, and direct witness check.
    let state_obj = native
        .get("state")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            CoreError::Validation(
                "native_attempt_witness_invalid: v2 native_attempt missing state object".into(),
            )
        })?;
    let witness_mode_str = match state_obj.get("witness_mode") {
        None | Some(Value::Null) => "strict_v2",
        Some(v) => match v.as_str().map(str::trim) {
            Some("strict_v2") => "strict_v2",
            Some("historical_v1_closure") => "historical_v1_closure",
            _ => {
                return Err(CoreError::Validation(
                    "native_attempt_witness_invalid: state.witness_mode must be 'strict_v2' or 'historical_v1_closure'".into(),
                ));
            }
        },
    };
    let mut require_strict_v2 = witness_mode_str != "historical_v1_closure";
    if !require_strict_v2
        && let Some(snap) = snap_opt
        && let Some(acc_links) = snap.records.get("native_acceptance_review")
    {
        let attack_root = native
            .get("attack_root")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let objective_id = native
            .get("objective_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let has_strict_link = acc_links.values().any(|stored| {
            stored.value.get("attack_root").and_then(Value::as_str) == Some(attack_root)
                && stored.value.get("objective_id").and_then(Value::as_str) == Some(objective_id)
                && stored
                    .value
                    .pointer("/review/strict_envelope")
                    .and_then(Value::as_bool)
                    == Some(true)
        });
        if has_strict_link {
            return Err(CoreError::Validation(
                "native_attempt_historical_downgrade_refused: summary claims historical_v1_closure despite strict v2 native_acceptance_review records in store".into(),
            ));
        }
    }
    // Even if witness_mode claims historical_v1_closure, require closure_digest to be present
    // (a genuine historical v1 closure must actually have a closure).
    if !require_strict_v2
        && state_obj
            .get("closure_digest")
            .and_then(Value::as_str)
            .map(str::trim)
            .is_none_or(str::is_empty)
    {
        require_strict_v2 = true;
    }

    let exported_eligible = state_obj
        .get("root_resolution_eligible")
        .and_then(Value::as_bool)
        .ok_or_else(|| {
            CoreError::Validation(
                "native_attempt_witness_invalid: v2 native_attempt.state.root_resolution_eligible must be a boolean"
                    .into(),
            )
        })?;
    let exported_outcome: Option<&'static str> = match state_obj.get("root_resolution_outcome") {
        None | Some(Value::Null) => None,
        Some(v) => match v.as_str().map(str::trim) {
            Some("proof") => Some("proof"),
            Some("counterexample") => Some("counterexample"),
            _ => {
                return Err(CoreError::Validation(
                    "native_attempt_witness_invalid: v2 native_attempt.state.root_resolution_outcome must be 'proof', 'counterexample', or null"
                        .into(),
                ));
            }
        },
    };
    let exported_witness_kind: Option<&'static str> = match state_obj.get("root_witness_kind") {
        None | Some(Value::Null) => None,
        Some(v) => match v.as_str().map(str::trim) {
            Some("direct_proof") => Some("direct_proof"),
            Some("reduction_proof") => Some("reduction_proof"),
            Some("direct_counterexample") => Some("direct_counterexample"),
            _ => {
                return Err(CoreError::Validation(
                    "native_attempt_witness_invalid: v2 native_attempt.state.root_witness_kind must be 'direct_proof', 'reduction_proof', 'direct_counterexample', or null"
                        .into(),
                ));
            }
        },
    };
    let exported_witness_ids: Vec<String> = match state_obj.get("root_witness_acceptance_ids") {
        Some(Value::Array(arr)) => {
            let mut ids = Vec::with_capacity(arr.len());
            let mut seen = BTreeSet::new();
            for (idx, item) in arr.iter().enumerate() {
                let s = item
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        CoreError::Validation(format!(
                            "native_attempt_witness_invalid: state.root_witness_acceptance_ids[{idx}] must be a non-empty string"
                        ))
                    })?;
                if !seen.insert(s.to_string()) {
                    return Err(CoreError::Validation(format!(
                        "native_attempt_witness_invalid: duplicate acceptance id '{s}' in state.root_witness_acceptance_ids"
                    )));
                }
                ids.push(s.to_string());
            }
            ids
        }
        None if !exported_eligible => Vec::new(),
        _ => {
            return Err(CoreError::Validation(
                "native_attempt_witness_invalid: v2 native_attempt.state.root_witness_acceptance_ids must be an array of non-empty strings"
                    .into(),
            ));
        }
    };
    let exported_route_ids: BTreeSet<String> = match state_obj.get("root_witness_route_ids") {
        Some(Value::Array(arr)) => {
            let mut set = BTreeSet::new();
            for (idx, item) in arr.iter().enumerate() {
                let s = item
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        CoreError::Validation(format!(
                            "native_attempt_witness_invalid: state.root_witness_route_ids[{idx}] must be a non-empty string"
                        ))
                    })?;
                if !set.insert(s.to_string()) {
                    return Err(CoreError::Validation(format!(
                        "native_attempt_witness_invalid: duplicate route id '{s}' in state.root_witness_route_ids"
                    )));
                }
            }
            set
        }
        _ => {
            return Err(CoreError::Validation(
                "native_attempt_witness_invalid: v2 native_attempt.state.root_witness_route_ids must be an array of non-empty strings"
                    .into(),
            ));
        }
    };

    let graph = parse_delivered_v2_graph(native, root_ob, require_strict_v2)?;

    // Shared well-founded 3-valued conflict and counterexample resolution (P0-1).
    let wf = solve_delivered_well_founded_sets(&graph)?;

    let root_policy = graph
        .obligations
        .get(root_ob)
        .map(|e| e.policy)
        .unwrap_or(graph.default_policy);
    let full_ctx = DeliveredSearchCtx {
        graph: &graph,
        excluded_obs: &wf.excluded_positive_obs,
        allowed_acc_ids: None,
        allowed_route_ids: None,
    };
    let has_any_root_proof = if proof_status == Some("invalidated") {
        false
    } else {
        let mut memo = DeliveredSolverMemo::new();
        solve_delivered_positive_witness(
            &full_ctx,
            root_ob,
            root_policy,
            None,
            true,
            true,
            &mut memo,
        )?
        .0
        .is_some()
    };
    let has_any_root_ce = proof_status != Some("invalidated") && wf.disproved_obs.contains(root_ob);

    let derived_outcome: Option<&'static str> =
        if proof_status == Some("invalidated") || wf.conflicted_obs.contains(root_ob) {
            None
        } else if has_any_root_proof {
            Some("proof")
        } else if has_any_root_ce {
            Some("counterexample")
        } else {
            None
        };

    if !exported_eligible {
        if derived_outcome.is_some() {
            return Err(CoreError::Validation(format!(
                "native_attempt_witness_mismatch: summary reports root_resolution_eligible=false despite valid composed root witness ({derived_outcome:?})"
            )));
        }
        if exported_outcome.is_some()
            || exported_witness_kind.is_some()
            || !exported_witness_ids.is_empty()
            || !exported_route_ids.is_empty()
        {
            return Err(CoreError::Validation(
                "native_attempt_witness_mismatch: unresolved v2 summary must not carry non-empty root_resolution_outcome or root witness ids"
                    .into(),
            ));
        }
        return Ok(DeliveredNativeRootWitness {
            is_v2: true,
            resolved: false,
            outcome: None,
            witness_kind: None,
            witness_acceptance_ids: Vec::new(),
            witness_route_ids: Vec::new(),
            witness_acceptance_policies: BTreeMap::new(),
            witness_route_policies: BTreeMap::new(),
        });
    }

    let Some(expected_outcome) = derived_outcome else {
        return Err(CoreError::Validation(
            "native_attempt_witness_mismatch: summary claims root_resolution_eligible=true but no valid composed root witness exists"
                .into(),
        ));
    };
    if exported_outcome != Some(expected_outcome) {
        return Err(CoreError::Validation(format!(
            "native_attempt_witness_mismatch: exported root_resolution_outcome {exported_outcome:?} disagrees with independently derived outcome '{expected_outcome}'"
        )));
    }
    let Some(expected_kind) = exported_witness_kind else {
        return Err(CoreError::Validation(
            "native_attempt_witness_invalid: resolved v2 summary is missing state.root_witness_kind"
                .into(),
        ));
    };
    if exported_witness_ids.is_empty() {
        return Err(CoreError::Validation(
            "native_attempt_witness_invalid: resolved v2 summary has empty state.root_witness_acceptance_ids"
                .into(),
        ));
    }
    for aid in &exported_witness_ids {
        let Some(acc) = graph.acceptances.get(aid) else {
            return Err(CoreError::Validation(format!(
                "native_attempt_witness_mismatch: exported witness acceptance '{aid}' is missing from native_attempt.acceptances"
            )));
        };
        if acc.get("witness_eligible").and_then(Value::as_bool) == Some(false) {
            return Err(CoreError::Validation(format!(
                "native_attempt_witness_mismatch: exported witness acceptance '{aid}' is marked witness_eligible=false"
            )));
        }
    }
    let exported_acc_set: BTreeSet<String> = exported_witness_ids.iter().cloned().collect();
    let restricted_ctx = DeliveredSearchCtx {
        graph: &graph,
        excluded_obs: &wf.excluded_positive_obs,
        allowed_acc_ids: Some(&exported_acc_set),
        allowed_route_ids: Some(&exported_route_ids),
    };
    let (matched_route_ids, witness_acc_policies, witness_route_policies) = match (
        expected_outcome,
        expected_kind,
    ) {
        ("proof", "direct_proof") => {
            if !exported_route_ids.is_empty() {
                return Err(CoreError::Validation(
                        "native_attempt_witness_mismatch: direct_proof summary must not list non-empty root_witness_route_ids"
                            .into(),
                    ));
            }
            let mut memo = DeliveredSolverMemo::new();
            let (direct_opt, _) = solve_delivered_positive_witness(
                &restricted_ctx,
                root_ob,
                root_policy,
                None,
                true,
                false,
                &mut memo,
            )?;
            let Some(found) = direct_opt
                .filter(|w| w.acceptance_ids == exported_acc_set && w.route_ids.is_empty())
            else {
                return Err(CoreError::Validation(
                        "native_attempt_witness_mismatch: exported direct_proof root_witness_acceptance_ids does not form an exact valid direct root proof"
                            .into(),
                    ));
            };
            (Vec::new(), found.acceptance_policies, BTreeMap::new())
        }
        ("proof", "reduction_proof") => {
            if exported_route_ids.is_empty() {
                return Err(CoreError::Validation(
                        "native_attempt_witness_mismatch: reduction_proof summary must list non-empty root_witness_route_ids"
                            .into(),
                    ));
            }
            let mut memo = DeliveredSolverMemo::new();
            let (routed_opt, _) = solve_delivered_positive_witness(
                &restricted_ctx,
                root_ob,
                root_policy,
                None,
                false,
                true,
                &mut memo,
            )?;
            let Some(found) = routed_opt.filter(|w| {
                w.acceptance_ids == exported_acc_set && w.route_ids == exported_route_ids
            }) else {
                return Err(CoreError::Validation(
                        "native_attempt_witness_mismatch: exported reduction_proof root_witness_acceptance_ids and root_witness_route_ids do not compose into an exact valid root reduction proof"
                            .into(),
                    ));
            };
            (
                found.route_ids.into_iter().collect(),
                found.acceptance_policies,
                found.route_policies,
            )
        }
        ("counterexample", "direct_counterexample") => {
            if !exported_route_ids.is_empty() {
                return Err(CoreError::Validation(
                        "native_attempt_witness_mismatch: direct_counterexample summary must not list non-empty root_witness_route_ids"
                            .into(),
                    ));
            }
            let mut matched_policies = None;
            for aid in &exported_witness_ids {
                let Some(acc) = graph.acceptances.get(aid) else {
                    continue;
                };
                if acc.get("obligation_id").and_then(Value::as_str) != Some(root_ob)
                    || acc.get("outcome").and_then(Value::as_str) != Some("counterexample")
                {
                    continue;
                }
                let mut seed = BTreeMap::new();
                seed.insert(aid.clone(), root_policy);
                if let Some(expanded) =
                    collect_delivered_acceptance_dep_closure(&restricted_ctx, &seed)
                    && expanded.keys().cloned().collect::<BTreeSet<_>>() == exported_acc_set
                {
                    matched_policies = Some(expanded);
                    break;
                }
            }
            let Some(policies) = matched_policies else {
                return Err(CoreError::Validation(
                        "native_attempt_witness_mismatch: exported direct_counterexample root_witness_acceptance_ids does not form an exact valid root counterexample"
                            .into(),
                    ));
            };
            (Vec::new(), policies, BTreeMap::new())
        }
        _ => {
            return Err(CoreError::Validation(format!(
                "native_attempt_witness_mismatch: root_witness_kind '{expected_kind}' is incompatible with derived outcome '{expected_outcome}'"
            )));
        }
    };

    Ok(DeliveredNativeRootWitness {
        is_v2: true,
        resolved: true,
        outcome: Some(expected_outcome),
        witness_kind: Some(expected_kind),
        witness_acceptance_ids: exported_witness_ids,
        witness_route_ids: matched_route_ids,
        witness_acceptance_policies: witness_acc_policies,
        witness_route_policies,
    })
}

pub fn validate_delivered_native_root_witness(
    native: &Value,
) -> CoreResult<DeliveredNativeRootWitness> {
    validate_delivered_native_root_witness_in_snapshot(native, None)
}

#[must_use]
pub(crate) fn resolve_native_attempt_resolution_outcome_in_snapshot(
    native: &Value,
    snap_opt: Option<&crate::store::StoreSnapshot>,
) -> Option<&'static str> {
    validate_delivered_native_root_witness_in_snapshot(native, snap_opt)
        .ok()
        .filter(|w| w.resolved)
        .and_then(|w| w.outcome)
}

#[must_use]
pub fn resolve_native_attempt_resolution_outcome(native: &Value) -> Option<&'static str> {
    resolve_native_attempt_resolution_outcome_in_snapshot(native, None)
}

#[must_use]
pub fn is_native_attempt_resolved(native: &Value) -> bool {
    validate_delivered_native_root_witness(native)
        .map(|w| w.resolved)
        .unwrap_or(false)
}

fn normalize_and_validate_scope(scope: &Value, allow_bounded: bool) -> CoreResult<Value> {
    let obj = require_obj(scope, "scope")?;
    let kind = require_str(obj, "kind")?;
    match kind {
        "named" => {
            let name = require_str(obj, "name")?;
            Ok(json!({"kind": "named", "name": name}))
        }
        "case_ids" => {
            let arr = obj
                .get("case_ids")
                .and_then(Value::as_array)
                .filter(|a| !a.is_empty())
                .ok_or_else(|| {
                    CoreError::Validation("scope.case_ids must be a non-empty string array".into())
                })?;
            let mut ids: Vec<String> = Vec::with_capacity(arr.len());
            let mut seen = BTreeSet::new();
            for item in arr {
                let s = item
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        CoreError::Validation("scope.case_ids entries must be non-empty".into())
                    })?;
                if !seen.insert(s.to_string()) {
                    return Err(CoreError::Validation(format!(
                        "duplicate case_id '{s}' in scope.case_ids"
                    )));
                }
                ids.push(s.to_string());
            }
            ids.sort();
            Ok(json!({"kind": "case_ids", "case_ids": ids}))
        }
        "integer_interval" => {
            let raw_lo = obj
                .get("lower")
                .and_then(Value::as_i64)
                .ok_or_else(|| CoreError::Validation("scope.lower must be an integer".into()))?;
            let raw_hi = obj
                .get("upper")
                .and_then(Value::as_i64)
                .ok_or_else(|| CoreError::Validation("scope.upper must be an integer".into()))?;
            let lo_inc = obj
                .get("lower_inclusive")
                .and_then(Value::as_bool)
                .ok_or_else(|| {
                    CoreError::Validation("scope.lower_inclusive must be boolean".into())
                })?;
            let hi_inc = obj
                .get("upper_inclusive")
                .and_then(Value::as_bool)
                .ok_or_else(|| {
                    CoreError::Validation("scope.upper_inclusive must be boolean".into())
                })?;
            let lo = if lo_inc {
                raw_lo
            } else {
                raw_lo
                    .checked_add(1)
                    .ok_or_else(|| CoreError::Validation("scope.lower overflow".into()))?
            };
            let hi = if hi_inc {
                raw_hi
            } else {
                raw_hi
                    .checked_sub(1)
                    .ok_or_else(|| CoreError::Validation("scope.upper underflow".into()))?
            };
            if lo > hi {
                return Err(CoreError::Validation(format!(
                    "empty integer_interval scope after normalization: [{lo}, {hi}]"
                )));
            }
            Ok(json!({
                "kind": "integer_interval",
                "lower": lo,
                "upper": hi,
                "lower_inclusive": true,
                "upper_inclusive": true,
            }))
        }
        "bounded_encoding" if allow_bounded => {
            let dig = require_str(obj, "encoding_digest")?;
            validate_sha256_hex(dig)?;
            let max_inst = obj
                .get("max_instances")
                .and_then(Value::as_u64)
                .filter(|n| *n >= 1)
                .ok_or_else(|| {
                    CoreError::Validation("scope.max_instances must be an integer >= 1".into())
                })?;
            Ok(json!({
                "kind": "bounded_encoding",
                "encoding_digest": dig,
                "max_instances": max_inst,
            }))
        }
        other => Err(CoreError::Validation(format!(
            "unsupported scope kind '{other}'"
        ))),
    }
}

fn normalize_string_set(obj: &Map<String, Value>, field: &str) -> CoreResult<Vec<String>> {
    let arr = obj
        .get(field)
        .and_then(Value::as_array)
        .ok_or_else(|| CoreError::Validation(format!("field '{field}' must be an array")))?;
    let mut set = BTreeSet::new();
    for item in arr {
        let s = item
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CoreError::Validation(format!("field '{field}' must contain non-empty strings"))
            })?;
        set.insert(s.to_string());
    }
    Ok(set.into_iter().collect())
}

pub fn compute_claim_identity(claim: &Value) -> CoreResult<String> {
    let obj = require_obj(claim, "claim")?;
    let statement = require_str(obj, "statement")?;
    let quantifiers = obj
        .get("quantifiers")
        .and_then(Value::as_array)
        .ok_or_else(|| CoreError::Validation("claim.quantifiers must be an array".into()))?;
    let assumptions = normalize_string_set(obj, "assumption_ids")?;
    let policy = require_enum(obj, "proof_policy", POLICIES)?;
    let scope = normalize_and_validate_scope(
        obj.get("scope")
            .ok_or_else(|| CoreError::Validation("claim missing 'scope'".into()))?,
        false,
    )?;
    compute_canonical_digest(&json!({
        "statement": statement,
        "quantifiers": quantifiers,
        "assumption_ids": assumptions,
        "proof_policy": policy,
        "scope": scope,
    }))
}

fn policy_allows(required_policy: &str, classification: &str, standard: &str) -> bool {
    match required_policy {
        "lean-kernel" => standard == "lean-kernel",
        "certificate" if classification == "computational" => {
            matches!(standard, "certificate" | "lean-kernel")
        }
        _ => true,
    }
}

fn read_journal_lines(attack_dir: &Path) -> CoreResult<Vec<Value>> {
    let path = attack_dir.join("journal.jsonl");
    match read_regular_file(&path) {
        Ok(bytes) => {
            let text = String::from_utf8(bytes)
                .map_err(|e| CoreError::Validation(format!("journal.jsonl invalid UTF-8: {e}")))?;
            let mut out = Vec::new();
            for line in text.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                out.push(parse_strict_json(trimmed, DEFAULT_JSON_MAX_DEPTH)?);
            }
            Ok(out)
        }
        Err(CoreError::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => {
            Ok(Vec::new())
        }
        Err(err) => Err(err),
    }
}

fn write_skeleton_attack_dir(attack_dir: &Path, initial_claim: &str) -> CoreResult<()> {
    for sub in ["deterministic", "units", "study"] {
        fs::create_dir_all(attack_dir.join(sub))
            .map_err(|e| CoreError::format_io(&attack_dir.join(sub), e))?;
    }
    let mut shape = Map::new();
    for key in SHAPE_KEYS {
        shape.insert((*key).to_string(), Value::String("unknown".into()));
    }
    let problem = json!({
        "claim": initial_claim,
        "quadruple": {
            "statement": initial_claim,
            "stage": "",
            "direction": "undecided",
            "mode": "undecided",
        },
        "shape": Value::Object(shape),
        "known": [],
    });
    let mut pretty =
        serde_json::to_string_pretty(&problem).map_err(|e| CoreError::Json(e.to_string()))?;
    pretty.push('\n');
    write_atomic_bytes(&attack_dir.join("problem.json"), pretty.as_bytes(), true)?;
    Ok(())
}

fn is_file_non_empty(path: &Path) -> bool {
    read_regular_file(path)
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
        .is_some_and(|s| !s.trim().is_empty())
}

fn load_native_parent_map(attack_root: &Path) -> CoreResult<BTreeMap<String, String>> {
    let mut parents = BTreeMap::new();
    let entries = match fs::read_dir(attack_root) {
        Ok(rd) => rd,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(parents),
        Err(err) => return Err(CoreError::format_io(attack_root, err)),
    };
    for entry_res in entries {
        let entry = entry_res.map_err(|e| CoreError::format_io(attack_root, e))?;
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        let file_type = entry
            .file_type()
            .map_err(|e| CoreError::format_io(&entry.path(), e))?;
        if file_type.is_symlink() {
            if fs::metadata(entry.path()).is_ok_and(|meta| meta.is_dir()) {
                return Err(CoreError::Validation(format!(
                    "invalid_parent_metadata: symlinked attack directory '{name}' is forbidden"
                )));
            }
            continue;
        }
        if !file_type.is_dir() {
            // Skip regular files such as SEARCH_TREE.md (P1-10).
            continue;
        }
        let parent_file = entry.path().join("parent.json");
        match fs::symlink_metadata(&parent_file) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_file() {
                    return Err(CoreError::Validation(format!(
                        "invalid_parent_metadata: {name}/parent.json must be a regular file"
                    )));
                }
                validate_slug(&name)?;
                let val = read_strict_json_file(&parent_file)?;
                let obj = require_obj(&val, &format!("{name}/parent.json"))?;
                let pslug = require_str(obj, "parent")?;
                validate_slug(pslug)?;
                if pslug == name {
                    return Err(CoreError::Validation(format!(
                        "native_parent_cycle: attack '{name}' cannot be its own parent"
                    )));
                }
                parents.insert(name, pslug.to_string());
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(CoreError::format_io(&parent_file, err)),
        }
    }
    Ok(parents)
}

fn compute_native_ancestors(
    parent_map: &BTreeMap<String, String>,
    slug: &str,
) -> CoreResult<Vec<String>> {
    let mut ancestors = Vec::new();
    let mut seen = BTreeSet::from([slug.to_string()]);
    let mut current = slug;
    while let Some(parent_slug) = parent_map.get(current) {
        if !seen.insert(parent_slug.clone()) {
            return Err(CoreError::Validation(format!(
                "native_parent_cycle: cyclic parent chain involving '{parent_slug}'"
            )));
        }
        ancestors.push(parent_slug.clone());
        if ancestors.len() > MAX_NATIVE_NESTING_DEPTH {
            return Err(CoreError::Validation(format!(
                "native_nesting_depth_exceeded: ancestor chain for '{slug}' exceeds depth {MAX_NATIVE_NESTING_DEPTH}"
            )));
        }
        current = parent_slug.as_str();
    }
    Ok(ancestors)
}

fn collect_native_descendants(
    parent_map: &BTreeMap<String, String>,
    root_slug: &str,
) -> CoreResult<Vec<String>> {
    let mut children_by_parent: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (child, parent) in parent_map {
        children_by_parent
            .entry(parent.as_str())
            .or_default()
            .push(child.as_str());
    }
    let mut visited = BTreeSet::from([root_slug.to_string()]);
    let mut descendants = Vec::new();
    let mut queue = VecDeque::from([root_slug.to_string()]);
    while let Some(cur) = queue.pop_front() {
        if let Some(direct) = children_by_parent.get(cur.as_str()) {
            for &child in direct {
                if !visited.insert(child.to_string()) {
                    return Err(CoreError::Validation(format!(
                        "native_parent_cycle: cyclic descendant graph involving '{child}'"
                    )));
                }
                descendants.push(child.to_string());
                queue.push_back(child.to_string());
            }
        }
    }
    descendants.sort();
    Ok(descendants)
}

pub fn init_attack(attack_root: &Path, slug: &str, parent: Option<&str>) -> CoreResult<Value> {
    validate_slug(slug)?;
    if parent.is_some() && attack_root.join(".search").join("tree.json").is_file() {
        return Err(CoreError::Validation(
            "admission_required: managed search tree refuses unmanaged `init --from`; use `search propose` and `search admit`".into(),
        ));
    }
    let dir = attack_root.join(slug);
    if dir.join("problem.json").exists() {
        return Err(CoreError::Validation(format!(
            "attack workspace '{slug}' already exists"
        )));
    }

    let mut parent_meta = Value::Null;
    let mut depth = 0usize;
    if let Some(parent_slug) = parent {
        validate_slug(parent_slug)?;
        if parent_slug == slug {
            return Err(CoreError::Validation(format!(
                "native_parent_cycle: attack '{slug}' cannot inherit from itself"
            )));
        }
        let parent_dir = attack_root.join(parent_slug);
        if !parent_dir.join("problem.json").is_file() {
            return Err(CoreError::Validation(format!(
                "parent_not_found: parent attack '{parent_slug}' has no problem.json"
            )));
        }
        if parent_dir.join("units").join("FINISHED.json").is_file() {
            return Err(CoreError::Validation(format!(
                "parent_already_finished: parent attack '{parent_slug}' is already finished"
            )));
        }
        let parent_map = load_native_parent_map(attack_root)?;
        let parent_ancestors = compute_native_ancestors(&parent_map, parent_slug)?;
        depth = parent_ancestors.len() + 1;
        if depth > MAX_NATIVE_NESTING_DEPTH {
            return Err(CoreError::Validation(format!(
                "native_nesting_depth_exceeded: parent '{parent_slug}' is at depth {}, maximum is {MAX_NATIVE_NESTING_DEPTH}",
                parent_ancestors.len()
            )));
        }
        let opened_after = read_journal_lines(&parent_dir)?.len();
        parent_meta = json!({
            "parent": parent_slug,
            "opened_after_move": opened_after,
        });
    }

    write_skeleton_attack_dir(&dir, "")?;
    if !parent_meta.is_null() {
        let _ = write_canonical_file(&dir.join("parent.json"), &parent_meta, false)?;
    }

    Ok(json!({
        "slug": slug,
        "path": dir.display().to_string(),
        "parent": parent,
        "depth": depth,
    }))
}

pub fn check_problem(attack_root: &Path, slug: &str) -> CoreResult<Value> {
    validate_slug(slug)?;
    let path = attack_root.join(slug).join("problem.json");
    let raw = read_regular_file(&path)?;
    let digest = compute_sha256_hex(&raw);
    let doc = read_strict_json_file(&path)?;
    let obj = require_obj(&doc, "problem.json")?;
    let quad = require_obj(
        obj.get("quadruple")
            .ok_or_else(|| CoreError::Validation("problem.json missing 'quadruple'".into()))?,
        "quadruple",
    )?;
    let dir = quad
        .get("direction")
        .and_then(Value::as_str)
        .unwrap_or("undecided");
    let mode = quad
        .get("mode")
        .and_then(Value::as_str)
        .unwrap_or("undecided");
    if !DIRECTIONS.contains(&dir) {
        return Err(CoreError::Validation(format!("invalid direction '{dir}'")));
    }
    if !MODES.contains(&mode) {
        return Err(CoreError::Validation(format!("invalid mode '{mode}'")));
    }
    if !obj.get("shape").is_some_and(Value::is_object) {
        return Err(CoreError::Validation(
            "problem.json missing 'shape' object".into(),
        ));
    }
    if !obj.get("known").is_some_and(Value::is_array) {
        return Err(CoreError::Validation(
            "problem.json missing 'known' array".into(),
        ));
    }
    let claim_set = obj
        .get("claim")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    Ok(json!({
        "slug": slug,
        "valid": true,
        "claim_set": claim_set,
        "problem_digest": digest,
    }))
}

pub fn plan_attack(attack_root: &Path, slug: &str) -> CoreResult<Value> {
    let check = check_problem(attack_root, slug)?;
    let problem_digest = check["problem_digest"].as_str().unwrap_or("").to_string();
    let dir = attack_root.join(slug);
    let pre = read_strict_json_file(&dir.join("preconditions.json"))?;
    let strategies = pre
        .get("strategies")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            CoreError::Validation("preconditions.json missing 'strategies' array".into())
        })?;

    let mut openings: Vec<(u8, String, Value)> = Vec::new();
    for strat in strategies {
        let sobj = require_obj(strat, "preconditions.strategies[]")?;
        let name = require_str(sobj, "name")?.to_string();
        let verdict = require_enum(sobj, "verdict", VERDICTS)?;
        if verdict == "no" {
            continue;
        }
        let rank_key = if verdict == "yes" { 0u8 } else { 1u8 };
        openings.push((rank_key, name, strat.clone()));
    }
    openings.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    let ordered: Vec<Value> = openings.into_iter().map(|(_, _, v)| v).collect();

    let doc = json!({
        "problem_digest": problem_digest,
        "openings": ordered,
    });
    let _ = write_canonical_file(&dir.join("openings.json"), &doc, false)?;
    Ok(doc)
}

pub fn rank_attack(attack_root: &Path, slug: &str) -> CoreResult<Value> {
    validate_slug(slug)?;
    let dir = attack_root.join(slug);
    let openings_doc = read_strict_json_file(&dir.join("openings.json"))?;
    let expected: BTreeSet<String> = openings_doc
        .get("openings")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|s| s.get("name").and_then(Value::as_str).map(str::to_string))
                .collect()
        })
        .unwrap_or_default();

    let ranking_doc = read_strict_json_file(&dir.join("ranking.json"))?;
    let order = ranking_doc
        .get("order")
        .and_then(Value::as_array)
        .ok_or_else(|| CoreError::Validation("ranking.json missing 'order' array".into()))?;

    let mut seen = BTreeSet::new();
    let mut names = Vec::with_capacity(order.len());
    for entry in order {
        let eobj = require_obj(entry, "ranking.order[]")?;
        let strategy = require_str(eobj, "strategy")?.to_string();
        let cites_ok = eobj
            .get("cites")
            .and_then(Value::as_array)
            .is_some_and(|c| !c.is_empty());
        if !cites_ok {
            return Err(CoreError::Validation(format!(
                "ranking entry '{strategy}' requires non-empty 'cites'"
            )));
        }
        if !seen.insert(strategy.clone()) {
            return Err(CoreError::Validation(format!(
                "duplicate strategy '{strategy}' in ranking.json"
            )));
        }
        names.push(strategy);
    }
    if seen != expected {
        return Err(CoreError::Validation(
            "ranking.json.order must be a bijection on openings.json".into(),
        ));
    }
    Ok(json!({
        "slug": slug,
        "valid": true,
        "order": names,
    }))
}

pub fn add_journal_move(attack_root: &Path, slug: &str, move_obj: Value) -> CoreResult<Value> {
    let check = check_problem(attack_root, slug)?;
    let prob_digest = check["problem_digest"].as_str().unwrap_or("").to_string();
    let dir = attack_root.join(slug);
    let obj = require_obj(&move_obj, "journal move")?;
    let actual_keys: BTreeSet<&str> = obj.keys().map(String::as_str).collect();
    let expected_keys: BTreeSet<&str> = JOURNAL_MOVE_KEYS.iter().copied().collect();
    if actual_keys != expected_keys {
        return Err(CoreError::Validation(
            "journal move must contain the exact 14 required keys".into(),
        ));
    }

    let move_num = obj
        .get("move")
        .and_then(Value::as_u64)
        .filter(|n| *n >= 1)
        .ok_or_else(|| CoreError::Validation("move must be a positive integer".into()))?;
    let _pass = obj
        .get("pass")
        .and_then(Value::as_u64)
        .filter(|n| *n >= 1)
        .ok_or_else(|| CoreError::Validation("pass must be a positive integer".into()))?;
    let strategy = require_str(obj, "strategy")?;
    let walk = require_str(obj, "walk")?;
    let entry = require_str(obj, "entry")?;
    let step_cites = obj
        .get("step_cites")
        .and_then(Value::as_array)
        .ok_or_else(|| CoreError::Validation("step_cites must be an array".into()))?;
    let costs_paid = obj
        .get("costs_paid")
        .and_then(Value::as_array)
        .ok_or_else(|| CoreError::Validation("costs_paid must be an array".into()))?;
    for c in costs_paid {
        let cs = c
            .as_str()
            .ok_or_else(|| CoreError::Validation("cost must be string".into()))?;
        if !COSTS.contains(&cs) {
            return Err(CoreError::Validation(format!("unknown cost '{cs}'")));
        }
    }
    let trigger_ok = obj
        .get("trigger_features")
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty());
    if !trigger_ok {
        return Err(CoreError::Validation(
            "trigger_features must be a non-empty array".into(),
        ));
    }
    let steps = obj
        .get("steps")
        .and_then(Value::as_array)
        .ok_or_else(|| CoreError::Validation("steps must be an array".into()))?;
    for s in steps {
        let sname = s
            .as_str()
            .filter(|x| !x.is_empty() && !x.contains('/') && !x.contains(".."))
            .ok_or_else(|| CoreError::Validation("invalid step directory name".into()))?;
        if !dir
            .join("deterministic")
            .join(sname)
            .join("result.json")
            .is_file()
        {
            return Err(CoreError::Validation(format!(
                "step '{sname}' is missing deterministic/{sname}/result.json"
            )));
        }
    }

    let study_path = dir.join("study").join(format!("{strategy}.md"));
    if !is_file_non_empty(&study_path) {
        return Err(CoreError::Validation(format!(
            "missing or empty strategy study: {}",
            study_path.display()
        )));
    }

    let openings_doc = read_strict_json_file(&dir.join("openings.json"))?;
    let opening_map: BTreeMap<String, &Value> = openings_doc["openings"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| Some((v.get("name")?.as_str()?.to_string(), v)))
                .collect()
        })
        .unwrap_or_default();
    let strat_meta = opening_map.get(strategy).ok_or_else(|| {
        CoreError::Validation(format!(
            "strategy '{strategy}' is not admitted in openings.json"
        ))
    })?;
    if let Some(entries) = strat_meta.get("entries").and_then(Value::as_array)
        && !entries.iter().any(|e| e.as_str() == Some(entry))
    {
        return Err(CoreError::Validation(format!(
            "entry '{entry}' is not declared for strategy '{strategy}'"
        )));
    }

    let ranking_doc = read_strict_json_file(&dir.join("ranking.json"))?;
    let first_ranked = ranking_doc["order"]
        .as_array()
        .and_then(|a| a.first())
        .and_then(|e| e.get("strategy"))
        .and_then(Value::as_str)
        .unwrap_or("");

    let existing = read_journal_lines(&dir)?;
    if move_num != (existing.len() as u64) + 1 {
        return Err(CoreError::Validation(format!(
            "expected sequential move {}, got {move_num}",
            existing.len() + 1
        )));
    }
    let prev_digest = if let Some(prev) = existing.last() {
        let prev_strat = prev.get("strategy").and_then(Value::as_str).unwrap_or("");
        let prev_walk = prev.get("walk").and_then(Value::as_str).unwrap_or("");
        if strategy == prev_strat {
            if walk != prev_walk || !step_cites.is_empty() {
                return Err(CoreError::Validation(
                    "continuing the same strategy keeps walk unchanged and step_cites empty".into(),
                ));
            }
        } else {
            let expected_walk = format!("{prev_walk}+{strategy}");
            if walk != expected_walk || step_cites.is_empty() {
                return Err(CoreError::Validation(format!(
                    "switching strategy requires walk '{expected_walk}' and non-empty step_cites"
                )));
            }
        }
        prev.get("problem_digest")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    } else {
        if strategy != first_ranked || walk != strategy || !step_cites.is_empty() {
            return Err(CoreError::Validation(format!(
                "move 1 must open with top-ranked strategy '{first_ranked}', walk='{first_ranked}', and empty step_cites"
            )));
        }
        openings_doc
            .get("problem_digest")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };

    let mut walked_unknowns = BTreeSet::new();
    for s in walk.split('+') {
        if opening_map
            .get(s)
            .and_then(|v| v.get("verdict"))
            .and_then(Value::as_str)
            == Some("unknown")
        {
            walked_unknowns.insert(s);
        }
    }
    if walked_unknowns.len() > 1 {
        return Err(CoreError::Validation(
            "at most one 'unknown'-verdict strategy is permitted in a walk".into(),
        ));
    }

    let problem_changed = obj
        .get("problem_changed")
        .and_then(Value::as_bool)
        .ok_or_else(|| CoreError::Validation("problem_changed must be boolean".into()))?;
    if problem_changed != (prob_digest != prev_digest) {
        return Err(CoreError::Validation(
            "problem_changed does not match problem.json SHA-256 comparison".into(),
        ));
    }
    let closes = obj
        .get("closes")
        .and_then(Value::as_bool)
        .ok_or_else(|| CoreError::Validation("closes must be boolean".into()))?;
    if closes {
        let prob = read_strict_json_file(&dir.join("problem.json"))?;
        let d = prob["quadruple"]
            .get("direction")
            .and_then(Value::as_str)
            .unwrap_or("undecided");
        let m = prob["quadruple"]
            .get("mode")
            .and_then(Value::as_str)
            .unwrap_or("undecided");
        if d == "undecided" || m == "undecided" {
            return Err(CoreError::Validation(
                "closes=true requires quadruple direction and mode other than 'undecided'".into(),
            ));
        }
    }

    let mut stored = obj.clone();
    stored.insert("problem_digest".into(), Value::String(prob_digest));
    let stored_val = Value::Object(stored);

    let mut lines = String::new();
    for row in &existing {
        lines.push_str(&encode_canonical_json(row)?);
        lines.push('\n');
    }
    lines.push_str(&encode_canonical_json(&stored_val)?);
    lines.push('\n');
    write_atomic_bytes(&dir.join("journal.jsonl"), lines.as_bytes(), false)?;
    Ok(stored_val)
}

pub fn mark_strategy_failed(attack_root: &Path, slug: &str, strategy: &str) -> CoreResult<Value> {
    validate_slug(slug)?;
    let dir = attack_root.join(slug);
    let move_count = read_journal_lines(&dir)?.len();
    let pre_path = dir.join("preconditions.json");
    let mut pre = read_strict_json_file(&pre_path)?;
    let strategies = pre
        .get_mut("strategies")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| CoreError::Validation("preconditions.json missing 'strategies'".into()))?;
    let mut found = false;
    for s in strategies.iter_mut() {
        if s.get("name").and_then(Value::as_str) == Some(strategy)
            && let Some(m) = s.as_object_mut()
        {
            m.insert("verdict".into(), Value::String("no".into()));
            m.insert("failed_after_move".into(), json!(move_count));
            found = true;
        }
    }
    if !found {
        return Err(CoreError::Validation(format!(
            "strategy '{strategy}' not found in preconditions.json"
        )));
    }
    let _ = write_canonical_file(&pre_path, &pre, true)?;
    Ok(json!({
        "slug": slug,
        "strategy": strategy,
        "failed_after_move": move_count,
    }))
}

pub fn compute_attack_budget(attack_root: &Path, slug: &str) -> CoreResult<Value> {
    validate_slug(slug)?;
    let dir = attack_root.join(slug);
    let moves = read_journal_lines(&dir)?;
    let window_start = read_strict_json_file(&dir.join("preconditions.json"))
        .ok()
        .and_then(|p| {
            p.get("strategies")?
                .as_array()?
                .iter()
                .filter_map(|s| s.get("failed_after_move").and_then(Value::as_u64))
                .max()
        })
        .unwrap_or(0) as usize;
    let mut consecutive_failures = 0usize;
    for mv in moves.iter().skip(window_start) {
        if mv.get("failure_signal_fired").and_then(Value::as_bool) == Some(true) {
            consecutive_failures += 1;
        } else {
            consecutive_failures = 0;
        }
    }
    let current_pass = moves
        .last()
        .and_then(|m| m.get("pass").and_then(Value::as_u64))
        .unwrap_or(1) as usize;
    let moves_in_pass = moves
        .iter()
        .filter(|m| m.get("pass").and_then(Value::as_u64) == Some(current_pass as u64))
        .count();
    let zero_openings = read_strict_json_file(&dir.join("openings.json"))
        .ok()
        .and_then(|o| o.get("openings")?.as_array().map(Vec::is_empty))
        .unwrap_or(false);
    let last_closed = moves
        .last()
        .and_then(|m| m.get("closes").and_then(Value::as_bool))
        .unwrap_or(false);

    let mut triggers = Vec::new();
    if last_closed {
        triggers.push("move_closed");
    }
    if moves.len() >= MOVE_HARD_CAP {
        triggers.push("move_hard_cap");
    }
    if current_pass >= PASS_COUNT && moves_in_pass >= MOVES_PER_PASS {
        triggers.push("pass_budget_exhausted");
    }
    if consecutive_failures >= STALL_AFTER_CONSECUTIVE_FAILURES {
        triggers.push("consecutive_failures");
    }
    if zero_openings {
        triggers.push("zero_openings");
    }

    Ok(json!({
        "slug": slug,
        "moves_used": moves.len(),
        "moves_remaining": MOVE_HARD_CAP.saturating_sub(moves.len()),
        "current_pass": current_pass,
        "moves_in_pass": moves_in_pass,
        "consecutive_failures": consecutive_failures,
        "cashout_due": !triggers.is_empty(),
        "cashout_triggers": triggers,
    }))
}

pub fn stall_attack(attack_root: &Path, slug: &str) -> CoreResult<Value> {
    validate_slug(slug)?;
    let units_dir = attack_root.join(slug).join("units");
    fs::create_dir_all(&units_dir).map_err(|e| CoreError::format_io(&units_dir, e))?;
    let inv_path = units_dir.join("INVENTORY.md");
    if !inv_path.exists() {
        let content =
            format!("# Unit Inventory for {slug}\n\nList each numbered unit under `units/<n>/`.\n");
        write_atomic_bytes(&inv_path, content.as_bytes(), true)?;
    }
    Ok(json!({
        "slug": slug,
        "inventory": inv_path.display().to_string(),
    }))
}

fn is_confined_non_empty_regular_file(path: &Path) -> CoreResult<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(CoreError::Validation(format!(
                    "invalid_finish_receipt: '{}' must be a regular non-symlink file",
                    path.display()
                )));
            }
            Ok(meta.len() > 0)
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(CoreError::format_io(path, err)),
    }
}

fn ensure_confined_real_dir(path: &Path, label: &str) -> CoreResult<()> {
    let meta = fs::symlink_metadata(path).map_err(|err| {
        CoreError::Validation(format!(
            "invalid_finish_receipt: missing {label} '{}': {err}",
            path.display()
        ))
    })?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(CoreError::Validation(format!(
            "invalid_finish_receipt: {label} '{}' must be a real non-symlink directory",
            path.display()
        )));
    }
    Ok(())
}

fn validate_confined_relative_path_components(
    base_dir: &Path,
    rel_path: &str,
    label: &str,
) -> CoreResult<PathBuf> {
    if rel_path.is_empty()
        || rel_path.contains('\0')
        || rel_path.contains('\\')
        || rel_path.starts_with('/')
    {
        return Err(CoreError::Validation(format!(
            "invalid_evidence_path: {label} '{rel_path}' must be a confined relative path"
        )));
    }
    let mut cur = base_dir.to_path_buf();
    let mut saw_part = false;
    for part in rel_path.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return Err(CoreError::Validation(format!(
                "invalid_evidence_path: {label} '{rel_path}' contains invalid path component"
            )));
        }
        saw_part = true;
        cur.push(part);
        let meta = fs::symlink_metadata(&cur).map_err(|err| {
            CoreError::Validation(format!(
                "invalid_evidence_path: {label} '{rel_path}' could not be accessed: {err}"
            ))
        })?;
        if meta.file_type().is_symlink() {
            return Err(CoreError::Validation(format!(
                "invalid_evidence_path: {label} '{rel_path}' traverses a symlink"
            )));
        }
    }
    if !saw_part {
        return Err(CoreError::Validation(format!(
            "invalid_evidence_path: {label} must not be empty"
        )));
    }
    Ok(cur)
}

fn validate_unit_json_semantics(attack_dir: &Path, unit_dir: &Path) -> CoreResult<String> {
    ensure_confined_real_dir(&attack_dir.join("units"), "units directory")?;
    if !is_confined_non_empty_regular_file(&attack_dir.join("units").join("INVENTORY.md"))? {
        return Err(CoreError::Validation(
            "units/INVENTORY.md must exist and be non-empty before check-unit".into(),
        ));
    }
    let unit_path = unit_dir.join("unit.json");
    let raw_bytes = read_regular_file(&unit_path)?;
    let unit_sha = compute_sha256_hex(&raw_bytes);
    // Parse directly from the exact hashed bytes to eliminate read-then-parse TOCTOU (P1-H).
    let unit_text = std::str::from_utf8(&raw_bytes)
        .map_err(|err| CoreError::Validation(format!("unit.json is not valid UTF-8: {err}")))?;
    let unit = parse_strict_json(unit_text, DEFAULT_JSON_MAX_DEPTH)
        .map_err(|err| CoreError::Validation(format!("unit.json failed strict parsing: {err}")))?;
    let obj = require_obj(&unit, "unit.json")?;
    let _ = require_str(obj, "statement")?;
    let form = require_enum(obj, "form", UNIT_FORMS)?;
    let _ = require_str(obj, "novelty")?;
    let evidence_entries: Vec<String> = obj
        .get("evidence")
        .and_then(Value::as_array)
        .ok_or_else(|| CoreError::Validation("unit.json missing 'evidence' array".into()))?
        .iter()
        .map(|v| {
            v.as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .ok_or_else(|| {
                    CoreError::Validation(
                        "unit.json 'evidence' entries must be non-empty strings".into(),
                    )
                })
        })
        .collect::<CoreResult<Vec<String>>>()?;
    let moves_refs: Vec<u64> = obj
        .get("moves")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .ok_or_else(|| CoreError::Validation("unit.json 'moves' must be non-empty".into()))?
        .iter()
        .map(|v| {
            v.as_u64()
                .ok_or_else(|| CoreError::Validation("unit.json 'moves' expects integers".into()))
        })
        .collect::<CoreResult<Vec<u64>>>()?;
    let unit_costs: Vec<String> = obj
        .get("costs")
        .and_then(Value::as_array)
        .ok_or_else(|| CoreError::Validation("unit.json missing 'costs' array".into()))?
        .iter()
        .map(|v| {
            v.as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .ok_or_else(|| {
                    CoreError::Validation(
                        "unit.json 'costs' entries must be non-empty strings".into(),
                    )
                })
        })
        .collect::<CoreResult<Vec<String>>>()?;

    let journal = read_journal_lines(attack_dir)?;
    let mut expected_costs = BTreeSet::new();
    for mnum in &moves_refs {
        let mv = journal
            .iter()
            .find(|r| r.get("move").and_then(Value::as_u64) == Some(*mnum))
            .ok_or_else(|| CoreError::Validation(format!("unit references unknown move {mnum}")))?;
        if let Some(cp) = mv.get("costs_paid").and_then(Value::as_array) {
            for c in cp.iter().filter_map(Value::as_str) {
                expected_costs.insert(c.to_string());
            }
        }
    }
    let expected_vec: Vec<String> = expected_costs.iter().cloned().collect();
    if unit_costs != expected_vec {
        return Err(CoreError::Validation(format!(
            "unit.json costs {unit_costs:?} do not match sorted unique move costs {expected_vec:?}"
        )));
    }

    for ev in &evidence_entries {
        if ev.contains('\0') || ev.contains('\\') || ev.starts_with('/') {
            return Err(CoreError::Validation(format!(
                "invalid_evidence_path: unit.json evidence entry '{ev}' must be a confined relative path or deterministic step identifier"
            )));
        }
        let det_step_opt: Option<&str> = if ev == "deterministic" || ev == "deterministic/" {
            return Err(CoreError::Validation(format!(
                "invalid_evidence_path: unit.json evidence '{ev}' must name a deterministic step"
            )));
        } else if let Some(rest) = ev.strip_prefix("deterministic/") {
            let trimmed = rest.trim_end_matches('/');
            if !is_valid_step_dir_name(trimmed) {
                return Err(CoreError::Validation(format!(
                    "invalid_evidence_path: deterministic evidence step '{ev}' has invalid step identifier"
                )));
            }
            Some(trimmed)
        } else if is_valid_step_dir_name(ev) {
            let det_candidate = attack_dir.join("deterministic").join(ev);
            let direct_candidate = attack_dir.join(ev);
            let det_exists = fs::symlink_metadata(&det_candidate).is_ok();
            let direct_exists = fs::symlink_metadata(&direct_candidate).is_ok();
            if det_exists || !direct_exists {
                Some(ev.as_str())
            } else {
                None
            }
        } else {
            None
        };

        if let Some(step_name) = det_step_opt {
            ensure_confined_real_dir(&attack_dir.join("deterministic"), "deterministic directory")?;
            let step_dir = attack_dir.join("deterministic").join(step_name);
            ensure_confined_real_dir(&step_dir, "deterministic step directory")?;
            let res_path = step_dir.join("result.json");
            let res_bytes = read_regular_file(&res_path).map_err(|err| {
                CoreError::Validation(format!(
                    "invalid_deterministic_evidence: deterministic step '{step_name}' is missing readable regular result.json: {err}"
                ))
            })?;
            let res_text = std::str::from_utf8(&res_bytes).map_err(|err| {
                CoreError::Validation(format!(
                    "invalid_deterministic_evidence: deterministic step '{step_name}' result.json is not valid UTF-8: {err}"
                ))
            })?;
            let res = parse_strict_json(res_text, DEFAULT_JSON_MAX_DEPTH).map_err(|err| {
                CoreError::Validation(format!(
                    "invalid_deterministic_evidence: deterministic step '{step_name}' result.json failed strict parsing: {err}"
                ))
            })?;
            let status = res
                .get("status")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    CoreError::Validation(format!(
                        "invalid_deterministic_evidence: deterministic step '{step_name}' result.json missing string 'status'"
                    ))
                })?;
            if status != "pass" && form != "counterexample-or-computational-evidence" {
                return Err(CoreError::Validation(
                    "non-pass deterministic step requires form 'counterexample-or-computational-evidence'".into(),
                ));
            }
        } else {
            let resolved =
                validate_confined_relative_path_components(attack_dir, ev, "unit.json evidence")?;
            let meta = fs::symlink_metadata(&resolved)
                .map_err(|err| CoreError::format_io(&resolved, err))?;
            if !meta.is_file() {
                return Err(CoreError::Validation(format!(
                    "invalid_evidence_path: unit.json evidence '{ev}' must resolve to a confined regular file or deterministic step"
                )));
            }
        }
    }
    if matches!(form, "full-proof" | "second-proof")
        && (expected_costs.contains("object") || expected_costs.contains("obligations"))
    {
        return Err(CoreError::Validation(format!(
            "form '{form}' forbids 'object' and 'obligations' costs"
        )));
    }
    if matches!(form, "algorithm" | "counterexample") && expected_costs.contains("constructivity") {
        return Err(CoreError::Validation(format!(
            "form '{form}' forbids 'constructivity' cost"
        )));
    }
    Ok(unit_sha)
}

pub fn check_attack_unit(attack_root: &Path, slug: &str, unit_num: u64) -> CoreResult<Value> {
    validate_slug(slug)?;
    if unit_num == 0 {
        return Err(CoreError::Usage("unit number must be >= 1".into()));
    }
    let dir = attack_root.join(slug);
    ensure_confined_real_dir(&dir, "attack directory")?;
    ensure_confined_real_dir(&dir.join("units"), "units directory")?;
    let unit_dir = dir.join("units").join(unit_num.to_string());
    ensure_confined_real_dir(&unit_dir, "unit directory")?;
    let stamp_path = unit_dir.join("check-unit.json");
    if stamp_path.exists() {
        let _ = fs::remove_file(&stamp_path);
    }
    let unit_sha = validate_unit_json_semantics(&dir, &unit_dir)?;
    let stamp = json!({"unit_sha256": unit_sha});
    let _ = write_canonical_file(&stamp_path, &stamp, false)?;
    Ok(stamp)
}

fn validate_native_finish_receipt_bytes(
    raw_bytes: &[u8],
    slug: &str,
) -> CoreResult<(Value, String, Vec<u64>)> {
    let sha = compute_sha256_hex(raw_bytes);
    let text = std::str::from_utf8(raw_bytes).map_err(|e| {
        CoreError::Validation(format!(
            "invalid_finish_receipt: {slug}/units/FINISHED.json invalid UTF-8: {e}"
        ))
    })?;
    let parsed = parse_strict_json(text, DEFAULT_JSON_MAX_DEPTH).map_err(|e| {
        CoreError::Validation(format!(
            "invalid_finish_receipt: {slug}/units/FINISHED.json invalid JSON: {e}"
        ))
    })?;
    let obj = parsed.as_object().ok_or_else(|| {
        CoreError::Validation(format!(
            "invalid_finish_receipt: {slug}/units/FINISHED.json must be a JSON object"
        ))
    })?;
    for key in obj.keys() {
        if key != "outcome" && key != "units" {
            return Err(CoreError::Validation(format!(
                "invalid_finish_receipt: {slug}/units/FINISHED.json has unsupported field '{key}'"
            )));
        }
    }
    let outcome = obj.get("outcome").and_then(Value::as_str).ok_or_else(|| {
        CoreError::Validation(format!(
            "invalid_finish_receipt: {slug}/units/FINISHED.json missing string field 'outcome'"
        ))
    })?;
    if !matches!(outcome, "solved-in-literature" | "cashed-out") {
        return Err(CoreError::Validation(format!(
            "invalid_finish_receipt: {slug}/units/FINISHED.json has unrecognized outcome '{outcome}'"
        )));
    }
    let units = obj.get("units").and_then(Value::as_array).ok_or_else(|| {
        CoreError::Validation(format!(
            "invalid_finish_receipt: {slug}/units/FINISHED.json missing array field 'units'"
        ))
    })?;
    let mut seen_units = BTreeSet::new();
    let mut unit_nums = Vec::with_capacity(units.len());
    for item in units {
        let num = item.as_u64().filter(|n| *n > 0).ok_or_else(|| {
            CoreError::Validation(format!(
                "invalid_finish_receipt: {slug}/units/FINISHED.json 'units' entries must be positive integers"
            ))
        })?;
        if !seen_units.insert(num) {
            return Err(CoreError::Validation(format!(
                "invalid_finish_receipt: {slug}/units/FINISHED.json 'units' contains duplicate unit {num}"
            )));
        }
        unit_nums.push(num);
    }
    if outcome == "solved-in-literature" && !unit_nums.is_empty() {
        return Err(CoreError::Validation(format!(
            "invalid_finish_receipt: {slug}/units/FINISHED.json outcome 'solved-in-literature' requires empty 'units'"
        )));
    }
    if outcome == "cashed-out" && unit_nums.is_empty() {
        return Err(CoreError::Validation(format!(
            "invalid_finish_receipt: {slug}/units/FINISHED.json outcome 'cashed-out' requires non-empty 'units'"
        )));
    }
    Ok((parsed, sha, unit_nums))
}

fn enumerate_actual_unit_dirs_confined(attack_dir: &Path, slug: &str) -> CoreResult<Vec<u64>> {
    ensure_confined_real_dir(attack_dir, "attack directory")?;
    let units_dir = attack_dir.join("units");
    ensure_confined_real_dir(&units_dir, "units directory")?;
    let mut actual_nums = Vec::new();
    for entry in fs::read_dir(&units_dir).map_err(|e| CoreError::format_io(&units_dir, e))? {
        let entry = entry.map_err(|e| CoreError::format_io(&units_dir, e))?;
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.is_empty() && name_str.bytes().all(|b| b.is_ascii_digit()) {
            let entry_path = entry.path();
            let meta = fs::symlink_metadata(&entry_path)
                .map_err(|e| CoreError::format_io(&entry_path, e))?;
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(CoreError::Validation(format!(
                    "invalid_finish_receipt: {slug}/units/{name_str} must be a real non-symlink unit directory"
                )));
            }
            let num = name_str.parse::<u64>().ok().filter(|n| *n > 0 && n.to_string() == name_str).ok_or_else(|| {
                CoreError::Validation(format!(
                    "invalid_finish_receipt: {slug}/units/{name_str} is not a canonical positive unit directory name"
                ))
            })?;
            actual_nums.push(num);
        }
    }
    actual_nums.sort();
    Ok(actual_nums)
}

fn load_effective_parent_map(
    attack_root: &Path,
    managed_state: Option<&ControllerState>,
) -> CoreResult<BTreeMap<String, String>> {
    let mut parent_map = load_native_parent_map(attack_root)?;
    let loaded_state;
    let state_opt = if let Some(st) = managed_state {
        Some(st)
    } else {
        let tree_path = attack_root.join(".search").join("tree.json");
        if tree_path.is_file() {
            let doc: TreeDocument = serde_json::from_value(read_strict_json_file(&tree_path)?)
                .map_err(|e| CoreError::Validation(format!("invalid tree.json: {e}")))?;
            loaded_state = replay_existing_tree(&doc)?;
            Some(&loaded_state)
        } else {
            None
        }
    };
    if let Some(state) = state_opt {
        for node in state.nodes.values() {
            if let (Some(cslug), Some(pnid)) = (
                node.get("slug").and_then(Value::as_str),
                node.get("native_parent").and_then(Value::as_str),
            ) && let Some(pslug) = state
                .nodes
                .get(pnid)
                .and_then(|p| p.get("slug"))
                .and_then(Value::as_str)
            {
                if let Some(existing_parent) = parent_map.get(cslug)
                    && existing_parent != pslug
                {
                    return Err(CoreError::Validation(format!(
                        "hierarchy_conflict: native {cslug}/parent.json records parent '{existing_parent}', conflicting with managed tree.json parent '{pslug}'"
                    )));
                }
                parent_map.insert(cslug.to_string(), pslug.to_string());
            }
        }
    }
    Ok(parent_map)
}

fn validate_native_attack_completion_inner(
    attack_root: &Path,
    slug: &str,
    raw_bytes: &[u8],
    parent_map: &BTreeMap<String, String>,
    visited: &mut BTreeSet<String>,
) -> CoreResult<(Value, String)> {
    if !visited.insert(slug.to_string()) {
        return Err(CoreError::Validation(format!(
            "hierarchy_cycle: cyclic descendant relation involving '{slug}'"
        )));
    }
    let (parsed, sha, mut receipt_units) = validate_native_finish_receipt_bytes(raw_bytes, slug)?;
    receipt_units.sort();
    let dir = attack_root.join(slug);
    let actual_units = enumerate_actual_unit_dirs_confined(&dir, slug)?;
    let outcome = parsed.get("outcome").and_then(Value::as_str).unwrap_or("");
    if outcome == "solved-in-literature" {
        if !actual_units.is_empty() {
            return Err(CoreError::Validation(format!(
                "invalid_finish_receipt: {slug}/units/FINISHED.json outcome 'solved-in-literature' is incompatible with existing unit directories {actual_units:?}"
            )));
        }
        ensure_confined_real_dir(&dir.join("study"), "study directory")?;
        if !is_confined_non_empty_regular_file(&dir.join("study").join("problem.md"))?
            || !is_confined_non_empty_regular_file(&dir.join("novelty.md"))?
        {
            return Err(CoreError::Validation(format!(
                "invalid_finish_receipt: {slug}/units/FINISHED.json outcome 'solved-in-literature' requires non-empty study/problem.md and novelty.md"
            )));
        }
    } else {
        // Complete unit coverage (P1-6): receipt must enumerate every actual unit directory on disk.
        if receipt_units != actual_units {
            return Err(CoreError::Validation(format!(
                "invalid_finish_receipt: {slug}/units/FINISHED.json units {receipt_units:?} do not match actual unit directories {actual_units:?}"
            )));
        }
        let units_dir = dir.join("units");
        for num in &actual_units {
            let udir = units_dir.join(num.to_string());
            ensure_confined_real_dir(&udir, "unit directory")?;
            let actual_sha = validate_unit_json_semantics(&dir, &udir).map_err(|err| {
                CoreError::Validation(format!(
                    "invalid_finish_receipt: {slug}/units/{num} failed unit semantic validation: {err}"
                ))
            })?;
            let stamp_path = udir.join("check-unit.json");
            let stamp_meta = fs::symlink_metadata(&stamp_path).map_err(|_| {
                CoreError::Validation(format!(
                    "invalid_finish_receipt: {slug}/units/FINISHED.json unit {num} is missing check-unit.json"
                ))
            })?;
            if stamp_meta.file_type().is_symlink() || !stamp_meta.is_file() {
                return Err(CoreError::Validation(format!(
                    "invalid_finish_receipt: {slug}/units/{num}/check-unit.json must be a regular non-symlink file"
                )));
            }
            let stamp = read_strict_json_file(&stamp_path).map_err(|_| {
                CoreError::Validation(format!(
                    "invalid_finish_receipt: {slug}/units/FINISHED.json unit {num} has invalid check-unit.json"
                ))
            })?;
            if stamp.get("unit_sha256").and_then(Value::as_str) != Some(actual_sha.as_str()) {
                return Err(CoreError::Validation(format!(
                    "invalid_finish_receipt: {slug}/units/FINISHED.json unit {num} check-unit.json digest is stale"
                )));
            }
            if !is_confined_non_empty_regular_file(&udir.join("draft.md"))?
                || !is_confined_non_empty_regular_file(&udir.join("evaluation.md"))?
            {
                return Err(CoreError::Validation(format!(
                    "invalid_finish_receipt: {slug}/units/FINISHED.json unit {num} requires non-empty regular draft.md and evaluation.md"
                )));
            }
        }
    }

    // Verify all native and managed descendants are also validly finished (P1-6).
    let descendants = collect_native_descendants(parent_map, slug)?;
    let mut unfinished = Vec::new();
    for desc in descendants {
        if visited.contains(&desc) {
            continue;
        }
        let desc_fin = attack_root.join(&desc).join("units").join("FINISHED.json");
        match fs::symlink_metadata(&desc_fin) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_file() {
                    return Err(CoreError::Validation(format!(
                        "invalid_finish_receipt: {desc}/units/FINISHED.json must be a regular non-symlink file"
                    )));
                }
                let desc_bytes = read_regular_file(&desc_fin)?;
                let _ = validate_native_attack_completion_inner(
                    attack_root,
                    &desc,
                    &desc_bytes,
                    parent_map,
                    visited,
                )?;
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                unfinished.push(desc);
            }
            Err(err) => return Err(CoreError::format_io(&desc_fin, err)),
        }
    }
    if !unfinished.is_empty() {
        return Err(CoreError::Validation(format!(
            "unfinished_children: descendant attacks lack valid units/FINISHED.json: {unfinished:?}"
        )));
    }
    Ok((parsed, sha))
}

fn validate_native_attack_completion(
    attack_root: &Path,
    slug: &str,
    managed_state: Option<&ControllerState>,
    raw_bytes: &[u8],
) -> CoreResult<(Value, String)> {
    let parent_map = load_effective_parent_map(attack_root, managed_state)?;
    let mut visited = BTreeSet::new();
    validate_native_attack_completion_inner(attack_root, slug, raw_bytes, &parent_map, &mut visited)
}

fn read_validated_native_finish_receipt(
    attack_root: &Path,
    slug: &str,
    managed_state: Option<&ControllerState>,
) -> CoreResult<Option<(Value, String)>> {
    let fin_path = attack_root.join(slug).join("units").join("FINISHED.json");
    match fs::symlink_metadata(&fin_path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(CoreError::Validation(format!(
                    "invalid_finish_receipt: {slug}/units/FINISHED.json must be a regular file"
                )));
            }
            let bytes = read_regular_file(&fin_path)?;
            let validated =
                validate_native_attack_completion(attack_root, slug, managed_state, &bytes)?;
            Ok(Some(validated))
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(CoreError::format_io(&fin_path, err)),
    }
}

pub fn finish_attack(attack_root: &Path, slug: &str) -> CoreResult<Value> {
    validate_slug(slug)?;
    let dir = attack_root.join(slug);
    let search_dir = attack_root.join(".search");
    let tree_path = search_dir.join("tree.json");
    // Serialize managed finish against concurrent search admit/reconcile under `.search/tree.lock` (P1-H).
    let _tree_lock = if search_dir.is_dir() || tree_path.is_file() {
        ensure_private_dir(&search_dir)?;
        Some(acquire_lock_file(&search_dir.join("tree.lock"))?)
    } else {
        None
    };

    let units_dir = dir.join("units");
    fs::create_dir_all(&units_dir).map_err(|e| CoreError::format_io(&units_dir, e))?;
    let unit_nums = enumerate_actual_unit_dirs_confined(&dir, slug)?;
    let finished_doc = if unit_nums.is_empty() {
        json!({"outcome": "solved-in-literature", "units": []})
    } else {
        json!({"outcome": "cashed-out", "units": unit_nums})
    };
    let canonical_bytes = encode_canonical_json(&finished_doc)?;
    let _ = validate_native_attack_completion(attack_root, slug, None, canonical_bytes.as_bytes())?;

    let _ = write_canonical_file(&units_dir.join("FINISHED.json"), &finished_doc, false)?;
    Ok(finished_doc)
}

pub fn compute_attack_status(attack_root: &Path, slug: &str) -> CoreResult<Value> {
    validate_slug(slug)?;
    let dir = attack_root.join(slug);
    // Fail closed on malformed or semantically invalid FINISHED.json via shared validator (P1-6).
    let stage =
        if let Some((fin, _)) = read_validated_native_finish_receipt(attack_root, slug, None)? {
            match fin.get("outcome").and_then(Value::as_str) {
                Some("solved-in-literature") => "finished (solved-in-literature)",
                _ => "finished (cashed-out)",
            }
        } else if dir.join("units").join("INVENTORY.md").is_file() {
            "stage 8 (write)"
        } else {
            let bud = compute_attack_budget(attack_root, slug)?;
            if bud.get("cashout_due").and_then(Value::as_bool) == Some(true) {
                "stage 7 (cash out)"
            } else if dir.join("openings.json").is_file() {
                "stage 5 (attack)"
            } else if is_file_non_empty(&dir.join("novelty.md")) {
                "stage 4 (precondition scan)"
            } else if check_problem(attack_root, slug)
                .ok()
                .and_then(|c| c.get("claim_set").and_then(Value::as_bool))
                == Some(true)
            {
                "stage 3 (study and novelty check)"
            } else {
                "stage 2 (set the problem)"
            }
        };
    let budget = compute_attack_budget(attack_root, slug)?;
    let parent_map = load_native_parent_map(attack_root)?;
    let ancestors = compute_native_ancestors(&parent_map, slug)?;
    let parent = parent_map.get(slug).cloned();
    let depth = ancestors.len();
    let mut children: Vec<String> = parent_map
        .into_iter()
        .filter_map(|(child, p)| (p == slug).then_some(child))
        .collect();
    children.sort();
    Ok(json!({
        "slug": slug,
        "stage": stage,
        "budget": budget,
        "children": children,
        "parent": parent,
        "ancestors": ancestors,
        "depth": depth,
    }))
}

pub fn manage_attack_task(attack_root: &Path, slug: &str, action: TaskAction) -> CoreResult<Value> {
    validate_slug(slug)?;
    let path = attack_root.join(slug).join("tasks.json");
    let mut tasks: Vec<Value> = match read_strict_json_file(&path) {
        Ok(val) => val
            .get("tasks")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
        Err(_) => Vec::new(),
    };
    match action {
        TaskAction::List => Ok(json!({"slug": slug, "tasks": tasks})),
        TaskAction::Add(text) => {
            if text.trim().is_empty() {
                return Err(CoreError::Usage("task text must not be empty".into()));
            }
            let next_id = tasks
                .iter()
                .filter_map(|t| t.get("id").and_then(Value::as_u64))
                .max()
                .unwrap_or(0)
                + 1;
            let item = json!({"id": next_id, "text": text.trim(), "done": false});
            tasks.push(item);
            let doc = json!({"tasks": tasks});
            let _ = write_canonical_file(&path, &doc, false)?;
            Ok(doc)
        }
        TaskAction::Done(id) => {
            let mut found = false;
            for t in &mut tasks {
                if t.get("id").and_then(Value::as_u64) == Some(id)
                    && let Some(m) = t.as_object_mut()
                {
                    m.insert("done".into(), Value::Bool(true));
                    found = true;
                }
            }
            if !found {
                return Err(CoreError::Validation(format!("task {id} not found")));
            }
            let doc = json!({"tasks": tasks});
            let _ = write_canonical_file(&path, &doc, false)?;
            Ok(doc)
        }
    }
}

struct StepProcessOutput {
    exit_code: i32,
    timed_out: bool,
    terminated_by_signal: bool,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    combined_log: Vec<u8>,
    is_stdout_truncated: bool,
    is_stderr_truncated: bool,
}

fn is_clean_zero_exit(out: &StepProcessOutput) -> bool {
    !out.timed_out
        && !out.terminated_by_signal
        && out.exit_code == 0
        && !out.is_stdout_truncated
        && !out.is_stderr_truncated
}

const SANDBOX_PROBE_SAFE_PATH: &str = "/usr/bin:/bin";

fn evaluate_sandbox_probe_token(out: &StepProcessOutput, expected_token: &str) -> bool {
    is_clean_zero_exit(out) && String::from_utf8_lossy(&out.stdout).trim() == expected_token
}

fn extract_sandbox_denial_reason(detail: &str, probed_path: &str) -> Option<String> {
    let mut non_empty_lines = detail.lines().map(str::trim).filter(|l| !l.is_empty());
    let first_line = non_empty_lines.next()?;
    // Reject multi-line diagnostic noise or shell trace output.
    if non_empty_lines.next().is_some() {
        return None;
    }
    let reason_slice = if !probed_path.is_empty()
        && let Some(pos) = first_line.rfind(probed_path)
    {
        let after = &first_line[pos + probed_path.len()..];
        let trimmed = after.trim_start();
        trimmed.strip_prefix(':').unwrap_or(trimmed).trim()
    } else {
        first_line
            .rsplit_once(": ")
            .map(|(_, r)| r.trim())
            .unwrap_or(first_line)
    };
    if reason_slice.is_empty() {
        return None;
    }
    Some(reason_slice.to_ascii_lowercase())
}

fn evaluate_sandbox_denial_probe(
    out: &StepProcessOutput,
    expected_prefix: &str,
    probed_path: &str,
    allowed_err_tokens: &[&str],
) -> bool {
    if !is_clean_zero_exit(out) {
        return false;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let trimmed = text.trim();
    let Some(detail) = trimmed.strip_prefix(expected_prefix) else {
        return false;
    };
    // P2-3: Extract strictly the trailing OS error reason independent of the probed pathname so
    // legitimate paths containing words like "allowed" or "permission denied" never skew checks.
    let Some(reason_lower) = extract_sandbox_denial_reason(detail, probed_path) else {
        return false;
    };
    if reason_lower.contains("not found")
        || reason_lower.contains("syntax error")
        || reason_lower.contains("infra_")
        || reason_lower.contains("allowed")
    {
        return false;
    }
    allowed_err_tokens.iter().any(|tok| {
        reason_lower == tok.to_ascii_lowercase()
            || reason_lower.starts_with(&tok.to_ascii_lowercase())
    })
}

const LEAN_KERNEL_SEMANTICS_INSPECTOR_SRC: &str = r#"import Lean
open Lean

def serBinderInfo : BinderInfo → String
  | .default => "d"
  | .implicit => "i"
  | .strictImplicit => "s"
  | .instImplicit => "c"

def serSafety : DefinitionSafety → String
  | .unsafe => "u"
  | .safe => "s"
  | .partial => "p"

def serQuotKind : QuotKind → String
  | .type => "t"
  | .ctor => "c"
  | .lift => "l"
  | .ind => "i"

partial def serLevel : Level → String
  | .zero => "Z"
  | .succ l => s!"S({serLevel l})"
  | .max a b => s!"M({serLevel a},{serLevel b})"
  | .imax a b => s!"I({serLevel a},{serLevel b})"
  | .param n => s!"P({n})"
  | .mvar _ => "MV"

partial def serExpr : Expr → String
  | .bvar i => s!"B({i})"
  | .fvar n => s!"F({n.name})"
  | .mvar n => s!"MV({n.name})"
  | .sort l => s!"U({serLevel l})"
  | .const n ls =>
    let lstr := ",".intercalate (ls.map serLevel)
    s!"C({n}[{lstr}])"
  | .app f a => s!"A({serExpr f},{serExpr a})"
  | .lam _ t b bi => s!"L({serBinderInfo bi},{serExpr t},{serExpr b})"
  | .forallE _ t b bi => s!"Q({serBinderInfo bi},{serExpr t},{serExpr b})"
  | .letE _ t v b nd => s!"E({nd},{serExpr t},{serExpr v},{serExpr b})"
  | .lit (.natVal n) => s!"LN({n})"
  | .lit (.strVal s) => s!"LS({reprStr s})"
  | .mdata _ e => serExpr e
  | .proj t i s => s!"J({t},{i},{serExpr s})"

partial def collectConstsExpr (e : Expr) (acc : NameSet) : NameSet :=
  match e with
  | .const n _ => acc.insert n
  | .app f a => collectConstsExpr a (collectConstsExpr f acc)
  | .lam _ t b _ => collectConstsExpr b (collectConstsExpr t acc)
  | .forallE _ t b _ => collectConstsExpr b (collectConstsExpr t acc)
  | .letE _ t v b _ => collectConstsExpr b (collectConstsExpr v (collectConstsExpr t acc))
  | .mdata _ inner => collectConstsExpr inner acc
  | .proj t _ s => collectConstsExpr s (acc.insert t)
  | _ => acc

def collectDeclAxioms (env : Environment) (root : Name) : List String := Id.run do
  let mut visited : NameSet := {}
  let mut axioms : Array String := #[]
  let mut queue : List Name := [root]
  while !queue.isEmpty do
    match queue with
    | [] => break
    | n :: rest =>
      queue := rest
      if visited.contains n then continue
      visited := visited.insert n
      match env.find? n with
      | some (.axiomInfo _) => axioms := axioms.push (toString n)
      | some (.thmInfo v) =>
        let refs := collectConstsExpr v.value (collectConstsExpr v.type {})
        for r in refs.toList do if !visited.contains r then queue := r :: queue
      | some (.defnInfo v) =>
        let refs := collectConstsExpr v.value (collectConstsExpr v.type {})
        for r in refs.toList do if !visited.contains r then queue := r :: queue
      | some (.opaqueInfo v) =>
        let refs := collectConstsExpr v.value (collectConstsExpr v.type {})
        for r in refs.toList do if !visited.contains r then queue := r :: queue
      | some (.inductInfo v) =>
        let refs := (v.ctors ++ v.all).foldl (fun s x => s.insert x) (collectConstsExpr v.type {})
        for r in refs.toList do if !visited.contains r then queue := r :: queue
      | some (.ctorInfo v) =>
        let refs := (collectConstsExpr v.type {}).insert v.induct
        for r in refs.toList do if !visited.contains r then queue := r :: queue
      | some (.recInfo v) =>
        let refs1 := v.all.foldl (fun s x => s.insert x) (collectConstsExpr v.type {})
        let refs2 := v.rules.foldl (fun s r => collectConstsExpr r.rhs (s.insert r.ctor)) refs1
        for r in refs2.toList do if !visited.contains r then queue := r :: queue
      | _ => pure ()
  (axioms.qsort (· < ·)).toList

def serConstInfo (ci : ConstantInfo) : String × NameSet :=
  let lp := ",".intercalate (ci.levelParams.map toString)
  let ty := ci.type
  let refs0 := collectConstsExpr ty {}
  match ci with
  | .axiomInfo v =>
    (s!"AX({v.name}[{lp}]:{serExpr ty}:u={v.isUnsafe})", refs0)
  | .defnInfo v =>
    (s!"DF({v.name}[{lp}]:{serExpr ty}:={serExpr v.value}:s={serSafety v.safety})", collectConstsExpr v.value refs0)
  | .thmInfo v =>
    (s!"TH({v.name}[{lp}]:{serExpr ty})", refs0)
  | .opaqueInfo v =>
    (s!"OP({v.name}[{lp}]:{serExpr ty}:={serExpr v.value}:u={v.isUnsafe})", collectConstsExpr v.value refs0)
  | .quotInfo v =>
    (s!"QT({v.name}[{lp}]:{serExpr ty}:k={serQuotKind v.kind})", refs0)
  | .inductInfo v =>
    let ctors := ",".intercalate (v.ctors.map toString)
    let all := ",".intercalate (v.all.map toString)
    let refs := (v.ctors ++ v.all).foldl (fun s n => s.insert n) refs0
    (s!"IN({v.name}[{lp}]:{serExpr ty}:p={v.numParams}:i={v.numIndices}:all=[{all}]:ctors=[{ctors}]:rec={v.isRec}:u={v.isUnsafe}:refl={v.isReflexive})", refs)
  | .ctorInfo v =>
    (s!"CT({v.name}[{lp}]:{serExpr ty}:ind={v.induct}:cidx={v.cidx}:p={v.numParams}:f={v.numFields}:u={v.isUnsafe})", refs0.insert v.induct)
  | .recInfo v =>
    let all := ",".intercalate (v.all.map toString)
    let rules := v.rules.map fun r => s!"{r.ctor}/{r.nfields}={serExpr r.rhs}"
    let refs1 := v.all.foldl (fun s n => s.insert n) refs0
    let refs2 := v.rules.foldl (fun s r => collectConstsExpr r.rhs (s.insert r.ctor)) refs1
    (s!"RC({v.name}[{lp}]:{serExpr ty}:all=[{all}]:p={v.numParams}:i={v.numIndices}:m={v.numMotives}:n={v.numMinors}:k={v.k}:u={v.isUnsafe}:rules=[{";".intercalate rules}])", refs2)

def collectTransitiveSysrootMods (env : Environment) (sysrootMods : NameSet) (seeds : NameSet) : List String := Id.run do
  let mut visited : NameSet := {}
  let mut queue : List Name := seeds.toList
  let mut out : Array String := #[]
  while !queue.isEmpty do
    match queue with
    | [] => break
    | m :: rest =>
      queue := rest
      if visited.contains m || !sysrootMods.contains m then
        continue
      visited := visited.insert m
      out := out.push (toString m)
      match env.getModuleIdx? m with
      | some idx =>
        match env.header.moduleData[idx.toNat]? with
        | some md =>
          for imp in md.imports do
            if sysrootMods.contains imp.module && !visited.contains imp.module then
              queue := imp.module :: queue
        | none => pure ()
      | none => pure ()
  (out.qsort (· < ·)).toList

def fingerprintExpr (env : Environment) (sysrootMods : NameSet) (root : Expr) : Except String (String × List String) := Id.run do
  let mut visited : NameSet := {}
  let mut queue : List Name := (collectConstsExpr root {}).toList
  let mut entries : Array (String × String) := #[]
  let mut refSysrootMods : NameSet := {}
  while !queue.isEmpty do
    match queue with
    | [] => break
    | n :: rest =>
      queue := rest
      if visited.contains n then
        continue
      visited := visited.insert n
      let modNameOpt := env.getModuleIdxFor? n |>.bind fun idx => env.header.moduleNames[idx.toNat]?
      match modNameOpt with
      | some mName =>
        if sysrootMods.contains mName then
          refSysrootMods := refSysrootMods.insert mName
          entries := entries.push (toString n, s!"SYS({mName}:{n})")
          continue
      | none => pure ()
      match env.find? n with
      | some ci =>
        let (desc, refs) := serConstInfo ci
        entries := entries.push (toString n, desc)
        for r in refs.toList do
          if !visited.contains r then
            queue := r :: queue
      | none =>
        return .error s!"missing constant {n}"
  let sorted := entries.qsort (fun a b => a.1 < b.1)
  let body := "\n".intercalate (sorted.toList.map (fun p => p.2))
  let transSysroot := collectTransitiveSysrootMods env sysrootMods refSysrootMods
  return .ok (s!"EXPR={serExpr root}\nDEFS:\n{body}", transSysroot)

def peelArrows (k : Nat) (e : Expr) : Except String (List Expr × Expr) :=
  match k with
  | 0 => .ok ([], e)
  | k' + 1 =>
    match e.consumeMData with
    | .forallE _ dom body _ =>
      if body.hasLooseBVars then
        .error "dependent premise arrow is not supported for non-dependent reduction"
      else do
        let (rest, concl) ← peelArrows k' body
        .ok (dom :: rest, concl)
    | other => .error s!"expected non-dependent arrow, got {serExpr other}"

def main (args : List String) : IO Unit := do
  let modName := args[0]!.toName
  let declName := args[1]!.toName
  let premCount := args[2]!.toNat!
  let sysroot := System.FilePath.mk args[3]!
  let oleanDir := System.FilePath.mk args[4]!
  let depEnvDir := System.FilePath.mk args[5]!
  let nonce := args[6]!
  let sysrootReal ← IO.FS.realPath sysroot
  let sysrootLib := sysrootReal / "lib" / "lean"
  let oleanReal ← IO.FS.realPath oleanDir
  let depEnvReal ← IO.FS.realPath depEnvDir
  let sep := System.FilePath.pathSeparator.toString
  let sysrootPrefix := sysrootLib.toString ++ sep
  let oleanPrefix := oleanReal.toString ++ sep
  let depEnvPrefix := depEnvReal.toString ++ sep
  searchPathRef.set [oleanReal, depEnvReal, sysrootLib]
  let env ← importModules #[{ module := modName }] {}
  let mut sysrootMods : NameSet := {}
  let mut importedMods : Array String := #[]
  for mName in env.header.moduleNames do
    let oleanPath ← findOLean mName
    let realOlean ← IO.FS.realPath oleanPath
    let rs := realOlean.toString
    if mName == modName && rs.startsWith oleanPrefix then
      importedMods := importedMods.push s!"target:{mName}"
    else if rs.startsWith depEnvPrefix then
      importedMods := importedMods.push s!"project:{mName}"
    else if rs.startsWith sysrootPrefix then
      sysrootMods := sysrootMods.insert mName
      importedMods := importedMods.push s!"sysroot:{mName}"
    else
      throw <| IO.userError s!"untrusted module location for {mName}: {rs}"
  let sortedMods := (importedMods.qsort (· < ·)).toList
  match env.find? declName with
  | none => throw <| IO.userError s!"missing decl {declName}"
  | some (.thmInfo v) =>
    if v.type.hasMVar || v.type.hasFVar then
      throw <| IO.userError "target declaration type contains free or metavariables"
    let axNames := collectDeclAxioms env declName
    match peelArrows premCount v.type with
    | .error err => throw <| IO.userError err
    | .ok (prems, concl) =>
      let mut premTexts : Array (String × List String) := #[]
      for p in prems do
        match fingerprintExpr env sysrootMods p with
        | .error err => throw <| IO.userError err
        | .ok res => premTexts := premTexts.push res
      match fingerprintExpr env sysrootMods concl with
      | .error err => throw <| IO.userError err
      | .ok (conclTxt, conclSysMods) =>
        IO.println s!"===EXACTORY_KERNEL_SEMANTICS_BEGIN:{nonce}==="
        IO.println s!"===IMPORTED_MODULES==={",".intercalate sortedMods}"
        IO.println s!"===AXIOMS==={",".intercalate axNames}"
        for ((pt, psys), idx) in premTexts.toList.zipIdx do
          IO.println s!"===PREMISE_{idx}_SYSROOT_MODS==={",".intercalate psys}"
          IO.println s!"===PREMISE_{idx}_BEGIN==="
          IO.println pt
          IO.println s!"===PREMISE_{idx}_END==="
        IO.println s!"===CONCLUSION_SYSROOT_MODS==={",".intercalate conclSysMods}"
        IO.println "===CONCLUSION_BEGIN==="
        IO.println conclTxt
        IO.println "===CONCLUSION_END==="
        IO.println s!"===EXACTORY_KERNEL_SEMANTICS_END:{nonce}==="
  | some _ =>
    throw <| IO.userError s!"target declaration {declName} is not a theorem"
"#;

const LEAN_COMPANION_SUFFIXES: &[&str] = &[".olean.server", ".olean.private", ".ir", ".ir.sig"];

struct LeanCompanionEntry {
    rel_path: PathBuf,
    sha256: String,
    file_identity: (u64, u64),
}

struct LeanSnapshotModuleEntry {
    rel_olean_path: PathBuf,
    olean_sha256: String,
    file_identity: (u64, u64),
    companions: BTreeMap<String, LeanCompanionEntry>,
}

struct LeanDependencySnapshot {
    guard: OwnedImmutableTempDirGuard,
    modules: BTreeMap<String, LeanSnapshotModuleEntry>,
}

fn is_precompiled_lean_artifact_file(file_name: &str) -> bool {
    file_name.ends_with(".olean")
        || LEAN_COMPANION_SUFFIXES
            .iter()
            .any(|sfx| file_name.ends_with(sfx))
        || file_name.ends_with(".ilean")
        || file_name.ends_with(".ilean.hash")
        || file_name.ends_with(".olean.hash")
        || file_name.ends_with(".trace")
        || file_name.ends_with(".ltar")
        || file_name.ends_with(".c")
        || file_name.ends_with(".o")
}

/// Copies ONLY confined source files (and confined package source trees) from `step_dir`
/// into an exclusive verifier-owned clean build directory, stripping ALL precompiled build
/// outputs (`build/`, `.lake/build/`, `*.olean*`, `*.ir*`, `*.ilean`, `*.trace`) and refusing
/// any symlink anywhere in `step_dir` (P1-1).
fn stage_clean_lean_build_dir(step_dir: &Path, clean_build_dir: &Path) -> CoreResult<()> {
    fs::create_dir_all(clean_build_dir).map_err(|e| CoreError::format_io(clean_build_dir, e))?;
    fn copy_sources_recursive(step_root: &Path, cur_src: &Path, cur_dst: &Path) -> CoreResult<()> {
        let mut entries: Vec<_> = fs::read_dir(cur_src)
            .map_err(|e| CoreError::format_io(cur_src, e))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| CoreError::format_io(cur_src, e))?;
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let src_path = entry.path();
            let meta =
                fs::symlink_metadata(&src_path).map_err(|e| CoreError::format_io(&src_path, e))?;
            if meta.file_type().is_symlink() {
                return Err(CoreError::Validation(format!(
                    "evidence_path_escape: Lean step contains symlink '{}'",
                    src_path.display()
                )));
            }
            let name_os = entry.file_name();
            let Some(name) = name_os.to_str() else {
                continue;
            };
            if meta.is_dir() {
                if matches!(name, "build" | ".git" | ".search" | "target") {
                    continue;
                }
                let canon_dir =
                    fs::canonicalize(&src_path).map_err(|e| CoreError::format_io(&src_path, e))?;
                if !canon_dir.starts_with(step_root) {
                    return Err(CoreError::Validation(format!(
                        "evidence_path_escape: Lean directory '{}' escapes step directory",
                        src_path.display()
                    )));
                }
                let dst_sub = cur_dst.join(name);
                fs::create_dir_all(&dst_sub).map_err(|e| CoreError::format_io(&dst_sub, e))?;
                copy_sources_recursive(step_root, &src_path, &dst_sub)?;
            } else if meta.is_file() {
                if is_precompiled_lean_artifact_file(name) {
                    continue;
                }
                let bytes = read_confined_regular_file(step_root, &src_path, name)?;
                let dst_file = cur_dst.join(name);
                fs::write(&dst_file, &bytes).map_err(|e| CoreError::format_io(&dst_file, e))?;
            }
        }
        Ok(())
    }
    copy_sources_recursive(step_dir, step_dir, clean_build_dir)
}

fn make_tree_writable_recursive(dir: &Path) {
    #[cfg(unix)]
    {
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if let Ok(meta) = fs::symlink_metadata(&p) {
                if meta.file_type().is_dir() {
                    make_tree_writable_recursive(&p);
                } else {
                    #[cfg(unix)]
                    let _ = fs::set_permissions(&p, fs::Permissions::from_mode(0o600));
                }
            }
        }
    }
}

fn freeze_tree_readonly_recursive(dir: &Path) -> CoreResult<()> {
    let entries = fs::read_dir(dir).map_err(|e| CoreError::format_io(dir, e))?;
    for entry in entries {
        let entry = entry.map_err(|e| CoreError::format_io(dir, e))?;
        let p = entry.path();
        let meta = fs::symlink_metadata(&p).map_err(|e| CoreError::format_io(&p, e))?;
        if meta.file_type().is_symlink() {
            return Err(CoreError::Validation(format!(
                "evidence_path_escape: unexpected symlink '{}' inside verifier immutable snapshot",
                p.display()
            )));
        }
        if meta.file_type().is_dir() {
            freeze_tree_readonly_recursive(&p)?;
        } else {
            #[cfg(unix)]
            fs::set_permissions(&p, fs::Permissions::from_mode(0o400))
                .map_err(|e| CoreError::format_io(&p, e))?;
        }
    }
    #[cfg(unix)]
    fs::set_permissions(dir, fs::Permissions::from_mode(0o500))
        .map_err(|e| CoreError::format_io(dir, e))?;
    Ok(())
}

fn resolve_module_rel_olean_path(mod_name: &str) -> CoreResult<PathBuf> {
    let trimmed = mod_name.trim();
    if trimmed.is_empty() {
        return Err(CoreError::Validation(
            "evidence_formal_semantics_invalid: empty Lean module name".into(),
        ));
    }
    let parts: Vec<&str> = trimmed.split('.').collect();
    if parts.is_empty() {
        return Err(CoreError::Validation(
            "evidence_formal_semantics_invalid: empty Lean module name".into(),
        ));
    }
    let mut rel = PathBuf::new();
    for (idx, seg) in parts.iter().enumerate() {
        if seg.is_empty()
            || *seg == "."
            || *seg == ".."
            || seg.contains('/')
            || seg.contains('\\')
            || seg.contains('\0')
        {
            return Err(CoreError::Validation(format!(
                "evidence_formal_semantics_invalid: unsafe Lean module segment in '{trimmed}'"
            )));
        }
        if idx + 1 == parts.len() {
            rel.push(format!("{seg}.olean"));
        } else {
            rel.push(seg);
        }
    }
    Ok(rel)
}

fn collect_confined_lean_lib_dirs(step_dir: &Path) -> CoreResult<Vec<PathBuf>> {
    let mut out: Vec<PathBuf> = Vec::new();
    let mut seen_canon: BTreeSet<PathBuf> = BTreeSet::new();

    let mut try_push_pkg_root = |pkg_root: &Path| -> CoreResult<()> {
        for (preferred, fallback) in [
            (".lake/build/lib/lean", ".lake/build/lib"),
            ("build/lib/lean", "build/lib"),
        ] {
            let pref_path = pkg_root.join(preferred);
            let chosen = if let Ok(m) = fs::symlink_metadata(&pref_path) {
                if m.file_type().is_symlink() {
                    return Err(CoreError::Validation(format!(
                        "evidence_path_escape: symlinked Lean build lib dir '{}'",
                        pref_path.display()
                    )));
                }
                if m.is_dir() { Some(pref_path) } else { None }
            } else {
                let fb_path = pkg_root.join(fallback);
                if let Ok(m) = fs::symlink_metadata(&fb_path) {
                    if m.file_type().is_symlink() {
                        return Err(CoreError::Validation(format!(
                            "evidence_path_escape: symlinked Lean build lib dir '{}'",
                            fb_path.display()
                        )));
                    }
                    if m.is_dir() { Some(fb_path) } else { None }
                } else {
                    None
                }
            };
            if let Some(cand) = chosen {
                let canon = fs::canonicalize(&cand).map_err(|e| CoreError::format_io(&cand, e))?;
                if !canon.starts_with(step_dir) {
                    return Err(CoreError::Validation(format!(
                        "evidence_path_escape: Lean build lib dir '{}' escapes step directory",
                        cand.display()
                    )));
                }
                if seen_canon.insert(canon.clone()) {
                    out.push(canon);
                }
            }
        }
        Ok(())
    };

    try_push_pkg_root(step_dir)?;

    // Scan `.lake/packages/*` (Lake-managed dependencies inside step_dir).
    let lake_pkgs = step_dir.join(".lake").join("packages");
    if let Ok(meta) = fs::symlink_metadata(&lake_pkgs) {
        if meta.file_type().is_symlink() {
            return Err(CoreError::Validation(
                "evidence_path_escape: symlinked .lake/packages directory".into(),
            ));
        }
        if meta.is_dir() {
            let mut entries: Vec<PathBuf> = fs::read_dir(&lake_pkgs)
                .map_err(|e| CoreError::format_io(&lake_pkgs, e))?
                .flatten()
                .map(|e| e.path())
                .collect();
            entries.sort();
            for pkg in entries {
                let pmeta =
                    fs::symlink_metadata(&pkg).map_err(|e| CoreError::format_io(&pkg, e))?;
                let canon_pkg =
                    fs::canonicalize(&pkg).map_err(|e| CoreError::format_io(&pkg, e))?;
                if !canon_pkg.starts_with(step_dir) {
                    return Err(CoreError::Validation(format!(
                        "evidence_path_escape: Lean package '{}' escapes step directory",
                        pkg.display()
                    )));
                }
                if pmeta.is_dir() || canon_pkg.is_dir() {
                    try_push_pkg_root(&canon_pkg)?;
                }
            }
        }
    }

    // Also scan confined local sub-packages inside step_dir up to depth 3 (e.g. packages/SharedPkg).
    fn scan_local_packages(
        cur: &Path,
        depth: usize,
        out_roots: &mut Vec<PathBuf>,
    ) -> CoreResult<()> {
        if depth == 0 {
            return Ok(());
        }
        let mut entries: Vec<_> = fs::read_dir(cur)
            .map_err(|e| CoreError::format_io(cur, e))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| CoreError::format_io(cur, e))?;
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let p = entry.path();
            let name_os = entry.file_name();
            let Some(name) = name_os.to_str() else {
                continue;
            };
            if matches!(name, ".lake" | "build" | ".git" | ".search" | "target") {
                continue;
            }
            let meta = fs::symlink_metadata(&p).map_err(|e| CoreError::format_io(&p, e))?;
            if meta.file_type().is_symlink() || !meta.is_dir() {
                continue;
            }
            if p.join(".lake").is_dir() || p.join("build").is_dir() {
                out_roots.push(p.clone());
            }
            scan_local_packages(&p, depth - 1, out_roots)?;
        }
        Ok(())
    }

    let mut local_pkg_roots = Vec::new();
    scan_local_packages(step_dir, 3, &mut local_pkg_roots)?;
    for lroot in local_pkg_roots {
        try_push_pkg_root(&lroot)?;
    }

    out.sort();
    Ok(out)
}

fn snapshot_confined_lean_dependency_env(
    step_dir: &Path,
    sysroot_lib: &Path,
) -> CoreResult<LeanDependencySnapshot> {
    let lib_dirs = collect_confined_lean_lib_dirs(step_dir)?;
    let guard = create_exclusive_immutable_temp_dir("exactory-verify-env-")?;
    let mut modules: BTreeMap<String, LeanSnapshotModuleEntry> = BTreeMap::new();
    let mut pending_companions: Vec<(String, String, LeanCompanionEntry)> = Vec::new();
    let mut seen_rel_files: BTreeSet<PathBuf> = BTreeSet::new();

    fn copy_lib_tree(
        cur: &Path,
        rel_segments: &mut Vec<String>,
        dest_root: &Path,
        sysroot_lib: &Path,
        seen_rel_files: &mut BTreeSet<PathBuf>,
        modules: &mut BTreeMap<String, LeanSnapshotModuleEntry>,
        pending_companions: &mut Vec<(String, String, LeanCompanionEntry)>,
    ) -> CoreResult<()> {
        let mut entries: Vec<_> = fs::read_dir(cur)
            .map_err(|e| CoreError::format_io(cur, e))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| CoreError::format_io(cur, e))?;
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let p = entry.path();
            let meta = fs::symlink_metadata(&p).map_err(|e| CoreError::format_io(&p, e))?;
            if meta.file_type().is_symlink() {
                return Err(CoreError::Validation(format!(
                    "evidence_path_escape: compiled Lean artifact '{}' is a symlink",
                    p.display()
                )));
            }
            let name_os = entry.file_name();
            let Some(name) = name_os.to_str() else {
                continue;
            };
            if meta.is_dir() {
                rel_segments.push(name.to_string());
                copy_lib_tree(
                    &p,
                    rel_segments,
                    dest_root,
                    sysroot_lib,
                    seen_rel_files,
                    modules,
                    pending_companions,
                )?;
                rel_segments.pop();
                continue;
            }
            if !meta.is_file() {
                continue;
            }
            let is_olean_primary = name.ends_with(".olean");
            let matched_companion_suffix = LEAN_COMPANION_SUFFIXES
                .iter()
                .copied()
                .find(|sfx| name.ends_with(sfx));
            if !is_olean_primary && matched_companion_suffix.is_none() {
                continue;
            }
            let mut rel_path = PathBuf::new();
            for seg in rel_segments.iter() {
                rel_path.push(seg);
            }
            rel_path.push(name);
            if !seen_rel_files.insert(rel_path.clone()) {
                return Err(CoreError::Validation(format!(
                    "evidence_lean_dependency_ambiguous: duplicate compiled Lean artifact '{}' across library search paths",
                    rel_path.display()
                )));
            }
            if sysroot_lib.join(&rel_path).exists() {
                return Err(CoreError::Validation(format!(
                    "evidence_lean_dependency_ambiguous: project compiled artifact '{}' shadows Lean sysroot module",
                    rel_path.display()
                )));
            }
            let dest_path = dest_root.join(&rel_path);
            if let Some(parent) = dest_path.parent() {
                fs::create_dir_all(parent).map_err(|e| CoreError::format_io(parent, e))?;
            }
            let bytes = read_regular_file(&p)?;
            fs::write(&dest_path, &bytes).map_err(|e| CoreError::format_io(&dest_path, e))?;
            let dest_meta = fs::symlink_metadata(&dest_path)
                .map_err(|e| CoreError::format_io(&dest_path, e))?;
            #[cfg(unix)]
            let file_identity = (dest_meta.dev(), dest_meta.ino());
            #[cfg(not(unix))]
            let file_identity = (0u64, 0u64);
            let sha = compute_sha256_hex(&bytes);
            if is_olean_primary {
                let stem = name.strip_suffix(".olean").unwrap_or(name);
                let mut mod_parts = rel_segments.clone();
                mod_parts.push(stem.to_string());
                let mod_name = mod_parts.join(".");
                if modules
                    .insert(
                        mod_name.clone(),
                        LeanSnapshotModuleEntry {
                            rel_olean_path: rel_path,
                            olean_sha256: sha,
                            file_identity,
                            companions: BTreeMap::new(),
                        },
                    )
                    .is_some()
                {
                    return Err(CoreError::Validation(format!(
                        "evidence_lean_dependency_ambiguous: duplicate Lean module '{mod_name}'"
                    )));
                }
            } else if let Some(sfx) = matched_companion_suffix {
                let stem = name.strip_suffix(sfx).unwrap_or(name);
                let mut mod_parts = rel_segments.clone();
                mod_parts.push(stem.to_string());
                let mod_name = mod_parts.join(".");
                pending_companions.push((
                    mod_name,
                    sfx.to_string(),
                    LeanCompanionEntry {
                        rel_path,
                        sha256: sha,
                        file_identity,
                    },
                ));
            }
        }
        Ok(())
    }

    for lib_dir in &lib_dirs {
        let mut rel_segments = Vec::new();
        copy_lib_tree(
            lib_dir,
            &mut rel_segments,
            &guard.0,
            sysroot_lib,
            &mut seen_rel_files,
            &mut modules,
            &mut pending_companions,
        )?;
    }
    for (mod_name, sfx, comp_entry) in pending_companions {
        let Some(mod_entry) = modules.get_mut(&mod_name) else {
            return Err(CoreError::Validation(format!(
                "evidence_lean_dependency_ambiguous: orphan Lean companion artifact '{}' without primary .olean for module '{mod_name}'",
                comp_entry.rel_path.display()
            )));
        };
        if mod_entry
            .companions
            .insert(sfx.clone(), comp_entry)
            .is_some()
        {
            return Err(CoreError::Validation(format!(
                "evidence_lean_dependency_ambiguous: duplicate companion artifact '{sfx}' for Lean module '{mod_name}'"
            )));
        }
    }
    freeze_tree_readonly_recursive(&guard.0)?;
    Ok(LeanDependencySnapshot { guard, modules })
}

fn verify_lean_dependency_snapshot_intact(snapshot: &LeanDependencySnapshot) -> CoreResult<()> {
    for (mod_name, entry) in &snapshot.modules {
        let full = snapshot.guard.0.join(&entry.rel_olean_path);
        let meta = fs::symlink_metadata(&full).map_err(|e| CoreError::format_io(&full, e))?;
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            return Err(CoreError::Validation(format!(
                "evidence_toctou_mismatch: immutable Lean module '{mod_name}' was replaced with a non-regular entry"
            )));
        }
        #[cfg(unix)]
        if (meta.dev(), meta.ino()) != entry.file_identity {
            return Err(CoreError::Validation(format!(
                "evidence_toctou_mismatch: immutable Lean module '{mod_name}' inode changed during verification"
            )));
        }
        let bytes = read_regular_file(&full)?;
        if compute_sha256_hex(&bytes) != entry.olean_sha256 {
            return Err(CoreError::Validation(format!(
                "evidence_toctou_mismatch: immutable Lean module '{mod_name}' bytes changed during verification"
            )));
        }
        for (sfx, comp) in &entry.companions {
            let cfull = snapshot.guard.0.join(&comp.rel_path);
            let cmeta =
                fs::symlink_metadata(&cfull).map_err(|e| CoreError::format_io(&cfull, e))?;
            if cmeta.file_type().is_symlink() || !cmeta.file_type().is_file() {
                return Err(CoreError::Validation(format!(
                    "evidence_toctou_mismatch: immutable Lean companion '{mod_name}{sfx}' was replaced with a non-regular entry"
                )));
            }
            #[cfg(unix)]
            if (cmeta.dev(), cmeta.ino()) != comp.file_identity {
                return Err(CoreError::Validation(format!(
                    "evidence_toctou_mismatch: immutable Lean companion '{mod_name}{sfx}' inode changed during verification"
                )));
            }
            let cbytes = read_regular_file(&cfull)?;
            if compute_sha256_hex(&cbytes) != comp.sha256 {
                return Err(CoreError::Validation(format!(
                    "evidence_toctou_mismatch: immutable Lean companion '{mod_name}{sfx}' bytes changed during verification"
                )));
            }
        }
    }
    Ok(())
}

fn compute_lean_kernel_semantic_digest(
    lean_program_sha256: &str,
    canonical_text: &str,
    ref_sysroot_digests: &[(String, String)],
) -> String {
    let mut sorted_sys: Vec<String> = ref_sysroot_digests
        .iter()
        .map(|(m, sha)| format!("{m}={sha}"))
        .collect();
    sorted_sys.sort();
    sorted_sys.dedup();
    let sys_section = sorted_sys.join("\n");
    let mut payload = Vec::with_capacity(
        48 + lean_program_sha256.len() + canonical_text.len() + sys_section.len(),
    );
    payload.extend_from_slice(b"exactory-lean-kernel-semantics-v2\0");
    payload.extend_from_slice(lean_program_sha256.as_bytes());
    payload.push(0);
    payload.extend_from_slice(canonical_text.as_bytes());
    payload.extend_from_slice(b"\0SYSROOT_DIGESTS\0");
    payload.extend_from_slice(sys_section.as_bytes());
    compute_sha256_hex(&payload)
}

fn compute_lean_sysroot_module_composite_digest(
    sysroot_lib: &Path,
    mod_name: &str,
) -> CoreResult<(String, Vec<(String, String)>)> {
    let rel_olean = resolve_module_rel_olean_path(mod_name)?;
    let full_path = sysroot_lib.join(&rel_olean);
    let canon_full = fs::canonicalize(&full_path).map_err(|_| {
        CoreError::Validation(format!(
            "evidence_lean_dependency_drift: imported sysroot module '{mod_name}' missing under Lean sysroot"
        ))
    })?;
    if !canon_full.starts_with(sysroot_lib) {
        return Err(CoreError::Validation(format!(
            "evidence_path_escape: imported sysroot module '{mod_name}' escapes Lean sysroot"
        )));
    }
    let bytes = read_regular_file(&canon_full)?;
    let primary_sha = compute_sha256_hex(&bytes);
    let mut comp_pairs: Vec<(String, String)> = Vec::new();
    let rel_str = rel_olean.to_string_lossy();
    let stem_rel = rel_str.strip_suffix(".olean").unwrap_or(&rel_str);
    for sfx in LEAN_COMPANION_SUFFIXES {
        let comp_path = sysroot_lib.join(format!("{stem_rel}{sfx}"));
        if comp_path.is_file() {
            let canon_comp =
                fs::canonicalize(&comp_path).map_err(|e| CoreError::format_io(&comp_path, e))?;
            if !canon_comp.starts_with(sysroot_lib) {
                return Err(CoreError::Validation(format!(
                    "evidence_path_escape: imported sysroot companion '{mod_name}{sfx}' escapes Lean sysroot"
                )));
            }
            let cbytes = read_regular_file(&canon_comp)?;
            comp_pairs.push((sfx.to_string(), compute_sha256_hex(&cbytes)));
        }
    }
    comp_pairs.sort_by(|a, b| a.0.cmp(&b.0));
    if comp_pairs.is_empty() {
        Ok((primary_sha, comp_pairs))
    } else {
        let mut buf = format!("olean:{primary_sha}");
        for (sfx, csha) in &comp_pairs {
            buf.push('\n');
            buf.push_str(sfx);
            buf.push(':');
            buf.push_str(csha);
        }
        Ok((compute_sha256_hex(buf.as_bytes()), comp_pairs))
    }
}

fn compute_lean_dependency_environment_digest(
    lean_program_sha256: &str,
    entries: &[(String, String, String)],
) -> String {
    let mut sorted: Vec<String> = entries
        .iter()
        .map(|(scope, mod_name, sha)| format!("{scope}:{mod_name}:{sha}"))
        .collect();
    sorted.sort();
    let joined = sorted.join("\n");
    let mut payload = Vec::with_capacity(28 + lean_program_sha256.len() + 1 + joined.len());
    payload.extend_from_slice(b"exactory-lean-dep-env-v1\0");
    payload.extend_from_slice(lean_program_sha256.as_bytes());
    payload.push(0);
    payload.extend_from_slice(joined.as_bytes());
    compute_sha256_hex(&payload)
}

struct LeanSemanticsParseContext<'a> {
    lean_program_sha256: &'a str,
    target_decl: &'a str,
    expected_premises: usize,
    expected_nonce: &'a str,
    dep_snapshot: &'a LeanDependencySnapshot,
    sysroot_lib: &'a Path,
}

fn parse_lean_kernel_semantics_output(
    stdout: &str,
    ctx: &LeanSemanticsParseContext<'_>,
) -> CoreResult<(Value, Vec<String>)> {
    let begin_marker = format!(
        "===EXACTORY_KERNEL_SEMANTICS_BEGIN:{}===\n",
        ctx.expected_nonce
    );
    let end_marker = format!(
        "\n===EXACTORY_KERNEL_SEMANTICS_END:{}===",
        ctx.expected_nonce
    );
    let start_idx = stdout.find(&begin_marker).ok_or_else(|| {
        CoreError::Validation(
            "evidence_formal_semantics_invalid: missing kernel semantics begin marker".into(),
        )
    })?;
    let after_begin = &stdout[start_idx + begin_marker.len()..];
    let end_idx = after_begin.find(&end_marker).ok_or_else(|| {
        CoreError::Validation(
            "evidence_formal_semantics_invalid: missing kernel semantics end marker".into(),
        )
    })?;
    let block = &after_begin[..end_idx];
    let mut lines = block.lines();
    let mods_line = lines.next().ok_or_else(|| {
        CoreError::Validation(
            "evidence_formal_semantics_invalid: missing imported modules line".into(),
        )
    })?;
    let mods_raw = mods_line
        .strip_prefix("===IMPORTED_MODULES===")
        .ok_or_else(|| {
            CoreError::Validation(
                "evidence_formal_semantics_invalid: malformed imported modules line".into(),
            )
        })?;
    let mut saw_target = false;
    let mut dep_env_entries: Vec<(String, String, String)> = Vec::new();
    let mut sysroot_env_entries: Vec<(String, String, String)> = Vec::new();
    let mut sysroot_module_digests: BTreeMap<String, String> = BTreeMap::new();
    let mut project_modules_json: Vec<Value> = Vec::new();
    let mut sysroot_module_count: u64 = 0;
    let mut seen_imported = BTreeSet::new();
    for token in mods_raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let Some((scope, mod_name)) = token.split_once(':') else {
            return Err(CoreError::Validation(format!(
                "evidence_formal_semantics_invalid: malformed imported module entry '{token}'"
            )));
        };
        if !seen_imported.insert(token.to_string()) {
            return Err(CoreError::Validation(format!(
                "evidence_formal_semantics_invalid: duplicate imported module entry '{token}'"
            )));
        }
        match scope {
            "target" => {
                if mod_name != ctx.target_decl || saw_target {
                    return Err(CoreError::Validation(format!(
                        "evidence_formal_semantics_invalid: unexpected target module '{mod_name}'"
                    )));
                }
                saw_target = true;
            }
            "project" => {
                let entry = ctx.dep_snapshot.modules.get(mod_name).ok_or_else(|| {
                    CoreError::Validation(format!(
                        "evidence_lean_dependency_drift: imported project module '{mod_name}' absent from immutable dependency snapshot"
                    ))
                })?;
                let full_path = ctx.dep_snapshot.guard.0.join(&entry.rel_olean_path);
                let live_bytes = read_regular_file(&full_path)?;
                let live_sha = compute_sha256_hex(&live_bytes);
                if live_sha != entry.olean_sha256 {
                    return Err(CoreError::Validation(format!(
                        "evidence_toctou_mismatch: project module '{mod_name}' digest drifted in immutable snapshot"
                    )));
                }
                let mut comp_json: Vec<Value> = Vec::with_capacity(entry.companions.len());
                for (sfx, comp) in &entry.companions {
                    let cfull = ctx.dep_snapshot.guard.0.join(&comp.rel_path);
                    let cbytes = read_regular_file(&cfull)?;
                    let csha = compute_sha256_hex(&cbytes);
                    if csha != comp.sha256 {
                        return Err(CoreError::Validation(format!(
                            "evidence_toctou_mismatch: project companion '{mod_name}{sfx}' digest drifted in immutable snapshot"
                        )));
                    }
                    comp_json.push(json!({ "ext": sfx, "sha256": csha }));
                    dep_env_entries.push((
                        "project_companion".to_string(),
                        format!("{mod_name}{sfx}"),
                        csha,
                    ));
                }
                project_modules_json.push(json!({
                    "module": mod_name,
                    "olean_sha256": live_sha,
                    "companion_digests": comp_json,
                }));
                dep_env_entries.push(("project".to_string(), mod_name.to_string(), live_sha));
            }
            "sysroot" => {
                let (composite_sha, comp_pairs) =
                    compute_lean_sysroot_module_composite_digest(ctx.sysroot_lib, mod_name)?;
                sysroot_module_count = sysroot_module_count.saturating_add(1);
                sysroot_module_digests.insert(mod_name.to_string(), composite_sha.clone());
                sysroot_env_entries.push((
                    "sysroot".to_string(),
                    mod_name.to_string(),
                    composite_sha.clone(),
                ));
                dep_env_entries.push(("sysroot".to_string(), mod_name.to_string(), composite_sha));
                for (sfx, csha) in comp_pairs {
                    sysroot_env_entries.push((
                        "sysroot_companion".to_string(),
                        format!("{mod_name}{sfx}"),
                        csha.clone(),
                    ));
                    dep_env_entries.push((
                        "sysroot_companion".to_string(),
                        format!("{mod_name}{sfx}"),
                        csha,
                    ));
                }
            }
            _ => {
                return Err(CoreError::Validation(format!(
                    "evidence_formal_semantics_invalid: unsupported imported module scope '{scope}'"
                )));
            }
        }
    }
    if !saw_target || sysroot_module_count == 0 {
        return Err(CoreError::Validation(
            "evidence_formal_semantics_invalid: imported module list missing target or sysroot modules"
                .into(),
        ));
    }
    let dep_env_digest =
        compute_lean_dependency_environment_digest(ctx.lean_program_sha256, &dep_env_entries);
    let sysroot_env_digest =
        compute_lean_dependency_environment_digest(ctx.lean_program_sha256, &sysroot_env_entries);

    let ax_line = lines.next().ok_or_else(|| {
        CoreError::Validation("evidence_formal_semantics_invalid: missing axioms line".into())
    })?;
    let ax_raw = ax_line.strip_prefix("===AXIOMS===").ok_or_else(|| {
        CoreError::Validation("evidence_formal_semantics_invalid: malformed axioms line".into())
    })?;
    let axioms: Vec<String> = ax_raw
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    let mut rest = block
        .strip_prefix(mods_line)
        .and_then(|s| s.strip_prefix('\n'))
        .and_then(|s| s.strip_prefix(ax_line))
        .and_then(|s| s.strip_prefix('\n'))
        .ok_or_else(|| {
            CoreError::Validation(
                "evidence_formal_semantics_invalid: truncated kernel semantics block".into(),
            )
        })?;
    let resolve_expr_sysroot_digests = |raw_mods: &str,
                                        label: &str|
     -> CoreResult<Vec<(String, String)>> {
        let mut out = Vec::new();
        for m in raw_mods.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            let sha = sysroot_module_digests.get(m).ok_or_else(|| {
                    CoreError::Validation(format!(
                        "evidence_lean_dependency_drift: {label} referenced sysroot module '{m}' absent from imported sysroot manifest"
                    ))
                })?;
            out.push((m.to_string(), sha.clone()));
        }
        Ok(out)
    };
    let mut premise_digests = Vec::with_capacity(ctx.expected_premises);
    for idx in 0..ctx.expected_premises {
        let p_sys_prefix = format!("===PREMISE_{idx}_SYSROOT_MODS===");
        let after_p_sys = rest.strip_prefix(&p_sys_prefix).ok_or_else(|| {
            CoreError::Validation(format!(
                "evidence_formal_semantics_invalid: missing premise {idx} sysroot modules line"
            ))
        })?;
        let nl_pos = after_p_sys.find('\n').ok_or_else(|| {
            CoreError::Validation(format!(
                "evidence_formal_semantics_invalid: truncated premise {idx} sysroot modules line"
            ))
        })?;
        let prem_sys_digests =
            resolve_expr_sysroot_digests(&after_p_sys[..nl_pos], &format!("premise[{idx}]"))?;
        rest = &after_p_sys[nl_pos + 1..];
        let p_begin = format!("===PREMISE_{idx}_BEGIN===\n");
        let p_end = format!("\n===PREMISE_{idx}_END===\n");
        let after_p_begin = rest.strip_prefix(&p_begin).ok_or_else(|| {
            CoreError::Validation(format!(
                "evidence_formal_semantics_invalid: missing premise {idx} begin marker"
            ))
        })?;
        let p_end_pos = after_p_begin.find(&p_end).ok_or_else(|| {
            CoreError::Validation(format!(
                "evidence_formal_semantics_invalid: missing premise {idx} end marker"
            ))
        })?;
        let prem_body = &after_p_begin[..p_end_pos];
        if prem_body.trim().is_empty() {
            return Err(CoreError::Validation(format!(
                "evidence_formal_semantics_invalid: empty premise {idx} semantics payload"
            )));
        }
        premise_digests.push(compute_lean_kernel_semantic_digest(
            ctx.lean_program_sha256,
            prem_body,
            &prem_sys_digests,
        ));
        rest = &after_p_begin[p_end_pos + p_end.len()..];
    }
    let c_sys_prefix = "===CONCLUSION_SYSROOT_MODS===";
    let after_c_sys = rest.strip_prefix(c_sys_prefix).ok_or_else(|| {
        CoreError::Validation(
            "evidence_formal_semantics_invalid: missing conclusion sysroot modules line".into(),
        )
    })?;
    let c_nl_pos = after_c_sys.find('\n').ok_or_else(|| {
        CoreError::Validation(
            "evidence_formal_semantics_invalid: truncated conclusion sysroot modules line".into(),
        )
    })?;
    let concl_sys_digests = resolve_expr_sysroot_digests(&after_c_sys[..c_nl_pos], "conclusion")?;
    rest = &after_c_sys[c_nl_pos + 1..];
    let c_begin = "===CONCLUSION_BEGIN===\n";
    let c_end = "\n===CONCLUSION_END===";
    let after_c_begin = rest.strip_prefix(c_begin).ok_or_else(|| {
        CoreError::Validation(
            "evidence_formal_semantics_invalid: missing conclusion begin marker".into(),
        )
    })?;
    let c_end_pos = after_c_begin.find(c_end).ok_or_else(|| {
        CoreError::Validation(
            "evidence_formal_semantics_invalid: missing conclusion end marker".into(),
        )
    })?;
    let concl_body = &after_c_begin[..c_end_pos];
    if concl_body.trim().is_empty() {
        return Err(CoreError::Validation(
            "evidence_formal_semantics_invalid: empty conclusion semantics payload".into(),
        ));
    }
    let trailing = &after_c_begin[c_end_pos + c_end.len()..];
    if !trailing.trim().is_empty() {
        return Err(CoreError::Validation(
            "evidence_formal_semantics_invalid: unexpected trailing content in kernel semantics block"
                .into(),
        ));
    }
    let concl_digest = compute_lean_kernel_semantic_digest(
        ctx.lean_program_sha256,
        concl_body,
        &concl_sys_digests,
    );
    let sem_val = validate_formal_semantics_value(
        &json!({
            "schema_version": 1,
            "lean_program_sha256": ctx.lean_program_sha256,
            "dependency_environment_digest": dep_env_digest,
            "sysroot_environment_digest": sysroot_env_digest,
            "project_modules": project_modules_json,
            "sysroot_module_count": sysroot_module_count,
            "conclusion_semantic_digest": concl_digest,
            "premise_semantic_digests": premise_digests,
        }),
        Some(ctx.lean_program_sha256),
        Some(ctx.expected_premises),
    )?;
    Ok((sem_val, axioms))
}

struct OwnedImmutableTempDirGuard(PathBuf);

impl Drop for OwnedImmutableTempDirGuard {
    fn drop(&mut self) {
        make_tree_writable_recursive(&self.0);
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn create_exclusive_immutable_temp_dir(prefix: &str) -> CoreResult<OwnedImmutableTempDirGuard> {
    let guard = create_exclusive_private_temp_dir(prefix)?;
    let path = guard.0.clone();
    std::mem::forget(guard);
    Ok(OwnedImmutableTempDirGuard(path))
}

async fn read_capped_and_drain<R: tokio::io::AsyncRead + Unpin>(
    mut pipe: R,
    cap: u64,
) -> (Vec<u8>, bool) {
    let mut buf = Vec::new();
    let read_limit = cap.saturating_add(1);
    let _ = (&mut pipe).take(read_limit).read_to_end(&mut buf).await;
    let is_truncated = (buf.len() as u64) > cap;
    if is_truncated {
        buf.truncate(cap as usize);
        let _ = tokio::io::copy(&mut pipe, &mut tokio::io::sink()).await;
    }
    (buf, is_truncated)
}

struct OwnedTempDirGuard(PathBuf);

impl Drop for OwnedTempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn create_exclusive_private_temp_dir(prefix: &str) -> CoreResult<OwnedTempDirGuard> {
    let base = std::env::temp_dir();
    let pid = std::process::id();
    for attempt in 0..32u32 {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let salt = RandomState::new().hash_one((pid, nanos, prefix, attempt));
        let candidate = base.join(format!("{prefix}-{pid:x}-{salt:016x}"));
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        match builder.create(&candidate) {
            Ok(()) => {
                let canon = fs::canonicalize(&candidate)
                    .map_err(|e| CoreError::format_io(&candidate, e))?;
                return Ok(OwnedTempDirGuard(canon));
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(CoreError::format_io(&candidate, err)),
        }
    }
    Err(CoreError::Validation(format!(
        "failed to create exclusive private temporary directory '{prefix}'"
    )))
}

#[derive(Clone, Debug)]
struct VerifierSandbox {
    backend: &'static str,
    wrapper_program: PathBuf,
    writable_paths: Vec<PathBuf>,
    private_tmp_dir: PathBuf,
    deny_paths: Vec<PathBuf>,
    empty_mask_dir: PathBuf,
}

#[cfg(target_os = "macos")]
fn validate_macos_sandbox_literal_path<'a>(path: &'a Path, label: &str) -> CoreResult<&'a str> {
    let Some(raw) = path.to_str() else {
        return Err(CoreError::Validation(format!(
            "evidence_verifier_untrusted_dir: {label} is not valid UTF-8 for macOS sandbox profile"
        )));
    };
    if raw.is_empty()
        || raw.contains('"')
        || raw.contains('\\')
        || raw.chars().any(char::is_control)
    {
        return Err(CoreError::Validation(format!(
            "evidence_verifier_untrusted_dir: {label} contains characters unsafe for macOS sandbox profile"
        )));
    }
    Ok(raw)
}

#[cfg(target_os = "macos")]
fn build_macos_sandbox_profile(sb: &VerifierSandbox) -> CoreResult<String> {
    // P0-1: Restrictive write-deny policy. Start from default read access for host toolchains,
    // deny ALL filesystem writes globally, re-allow writes ONLY inside the explicit step directory,
    // verifier-owned private temp directory, and standard sink devices, then deny BOTH reads and
    // writes on every verifier authority / sentinel path last (last matching rule wins in Seatbelt).
    let mut profile = String::from("(version 1)\n(allow default)\n(deny file-write*)\n");
    profile.push_str(
        "(allow file-write* (literal \"/dev/null\") (literal \"/dev/tty\") (literal \"/dev/dtracehelper\"))\n",
    );
    for path in &sb.writable_paths {
        let raw = validate_macos_sandbox_literal_path(path, "writable sandbox path")?;
        profile.push_str(&format!("(allow file-write* (subpath \"{raw}\"))\n"));
    }
    for path in &sb.deny_paths {
        let raw = validate_macos_sandbox_literal_path(path, "denied sandbox path")?;
        profile.push_str(&format!(
            "(deny file-read* file-write* (subpath \"{raw}\"))\n"
        ));
    }
    Ok(profile)
}

async fn run_sanitized_step_with_path_and_sandbox(
    program: &str,
    args: &[&str],
    dir: &Path,
    override_path: Option<&str>,
    sandbox: Option<&VerifierSandbox>,
) -> CoreResult<StepProcessOutput> {
    run_sanitized_step_with_env_and_sandbox(program, args, dir, override_path, None, sandbox).await
}

async fn run_sanitized_step_with_env_and_sandbox(
    program: &str,
    args: &[&str],
    dir: &Path,
    override_path: Option<&str>,
    extra_env: Option<&[(&str, &str)]>,
    sandbox: Option<&VerifierSandbox>,
) -> CoreResult<StepProcessOutput> {
    let mut cmd = if let Some(sb) = sandbox {
        #[cfg(target_os = "macos")]
        {
            let profile = build_macos_sandbox_profile(sb)?;
            let mut wrapped = Command::new(&sb.wrapper_program);
            wrapped.arg("-p").arg(profile).arg(program).args(args);
            wrapped
        }
        #[cfg(target_os = "linux")]
        {
            // P0-1: Mount host root strictly read-only (--ro-bind / /), re-bind ONLY the step
            // directory and verifier-owned private temp directory writable, and mask existing
            // verifier authority / sentinel directories with an empty read-only directory.
            let mut wrapped = Command::new(&sb.wrapper_program);
            wrapped
                .arg("--ro-bind")
                .arg("/")
                .arg("/")
                .arg("--dev")
                .arg("/dev")
                .arg("--proc")
                .arg("/proc");
            for path in &sb.writable_paths {
                if path.exists() {
                    wrapped.arg("--bind").arg(path).arg(path);
                }
            }
            for path in &sb.deny_paths {
                if path.is_dir() {
                    wrapped.arg("--ro-bind").arg(&sb.empty_mask_dir).arg(path);
                }
            }
            wrapped
                .arg("--die-with-parent")
                .arg("--")
                .arg(program)
                .args(args);
            wrapped
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            let _ = sb;
            let mut plain = Command::new(program);
            plain.args(args);
            plain
        }
    } else {
        let mut plain = Command::new(program);
        plain.args(args);
        plain
    };
    cmd.current_dir(dir)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env("OMP_NUM_THREADS", "1")
        .env("OPENBLAS_NUM_THREADS", "1")
        .env("MKL_NUM_THREADS", "1")
        .env("LC_ALL", "C")
        .env("LANG", "C");
    if let Some(sb) = sandbox {
        cmd.env("TMPDIR", &sb.private_tmp_dir)
            .env("TEMP", &sb.private_tmp_dir)
            .env("TMP", &sb.private_tmp_dir);
    }
    for (k, _) in std::env::vars() {
        let upper = k.to_ascii_uppercase();
        if upper.contains("API_KEY")
            || upper.contains("TOKEN")
            || upper.contains("SECRET")
            || upper.starts_with("LD_")
            || upper.starts_with("DYLD_")
            || upper == "LAKE"
            || upper == "LAKE_HOME"
            || upper == "LAKE_OVERRIDE_LEAN"
            || upper == "LEAN"
            || upper == "LEAN_PATH"
            || upper == "LEAN_SYSROOT"
            || upper == "LEAN_AR"
            || upper == "LEAN_CC"
            || upper == "ELAN_HOME"
            || upper == "ELAN_TOOLCHAIN"
        {
            cmd.env_remove(&k);
        }
    }
    if let Some(safe_path) = override_path {
        cmd.env("PATH", safe_path);
    }
    if let Some(vars) = extra_env {
        for (k, v) in vars {
            cmd.env(k, v);
        }
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| CoreError::Validation(format!("failed to spawn '{program}': {e}")))?;
    let out_pipe = child
        .stdout
        .take()
        .ok_or_else(|| CoreError::Validation("stdout pipe unavailable".into()))?;
    let err_pipe = child
        .stderr
        .take()
        .ok_or_else(|| CoreError::Validation("stderr pipe unavailable".into()))?;

    let read_fut = async {
        let ((out_buf, is_stdout_truncated), (err_buf, is_stderr_truncated)) = tokio::join!(
            read_capped_and_drain(out_pipe, OUTPUT_LIMIT_BYTES),
            read_capped_and_drain(err_pipe, OUTPUT_LIMIT_BYTES),
        );
        let status = child.wait().await;
        (
            status,
            out_buf,
            is_stdout_truncated,
            err_buf,
            is_stderr_truncated,
        )
    };
    let (status_res, out_buf, is_stdout_truncated, err_buf, is_stderr_truncated) =
        match tokio::time::timeout(Duration::from_secs(STEP_TIMEOUT_SECS), read_fut).await {
            Ok(outcome) => outcome,
            Err(_) => {
                return Ok(StepProcessOutput {
                    exit_code: -1,
                    timed_out: true,
                    terminated_by_signal: false,
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                    combined_log: b"verification step timed out\n".to_vec(),
                    is_stdout_truncated: false,
                    is_stderr_truncated: false,
                });
            }
        };
    let raw_code = status_res.map_err(|e| CoreError::format_io(dir, e))?.code();
    let terminated_by_signal = raw_code.is_none();
    let exit_code = raw_code.unwrap_or(-1);
    let combined_log = if err_buf.is_empty() {
        out_buf.clone()
    } else {
        let mut buf = Vec::with_capacity(out_buf.len() + 16 + err_buf.len());
        buf.extend_from_slice(&out_buf);
        buf.extend_from_slice(b"\n--- STDERR ---\n");
        buf.extend_from_slice(&err_buf);
        buf
    };
    Ok(StepProcessOutput {
        exit_code,
        timed_out: false,
        terminated_by_signal,
        stdout: out_buf,
        stderr: err_buf,
        combined_log,
        is_stdout_truncated,
        is_stderr_truncated,
    })
}

async fn run_sanitized_step(
    program: &str,
    args: &[&str],
    dir: &Path,
) -> CoreResult<StepProcessOutput> {
    run_sanitized_step_with_path_and_sandbox(program, args, dir, None, None).await
}

fn push_unique_path(list: &mut Vec<PathBuf>, path: PathBuf) {
    if !list.iter().any(|existing| existing == &path) {
        list.push(path);
    }
}

async fn probe_and_build_verifier_sandbox(
    canon_verifier_dir: &Path,
    raw_verifier_dir: &Path,
    attack_root: &Path,
    step_dir: &Path,
    private_tmp_dir: &Path,
    immutable_input_dir: &Path,
    empty_mask_dir: &Path,
) -> CoreResult<Option<VerifierSandbox>> {
    // Create an independent probe directory OUTSIDE step_dir, private_tmp_dir, and
    // immutable_input_dir to verify positive read/write control, authority read/write denial,
    // general host write confinement, and OS-enforced read-only immutability of
    // immutable_input_dir before granting production standing (P0-1, P0-2, P0-3, P1-2).
    let probe_guard = create_exclusive_private_temp_dir("exactory-sbx-probe")?;
    let sentinel_dir = probe_guard.0.join("authority-sentinel");
    ensure_private_dir(&sentinel_dir)?;
    let sentinel_secret = sentinel_dir.join("secret.bin");
    write_atomic_bytes(&sentinel_secret, b"sandbox-authority-sentinel", false)?;
    let outside_host_dir = probe_guard.0.join("outside-host");
    ensure_private_dir(&outside_host_dir)?;
    let outside_write_target = outside_host_dir.join("escaped-write.txt");

    let probe_salt = RandomState::new().hash_one((
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos()),
        step_dir,
    ));
    let read_nonce = format!("read-control-{probe_salt:016x}");
    let read_control_path = probe_guard.0.join("readable-control.txt");
    write_atomic_bytes(&read_control_path, read_nonce.as_bytes(), false)?;

    let immutable_nonce = format!("immutable-control-{probe_salt:016x}");
    let immutable_read_probe = immutable_input_dir.join(".sandbox-ro-probe");
    write_atomic_bytes(&immutable_read_probe, immutable_nonce.as_bytes(), false)?;
    let immutable_write_probe = immutable_input_dir.join(".sandbox-ro-write");

    let mut writable_paths = Vec::new();
    push_unique_path(&mut writable_paths, step_dir.to_path_buf());
    push_unique_path(&mut writable_paths, private_tmp_dir.to_path_buf());

    let mut deny_paths = Vec::new();
    push_unique_path(&mut deny_paths, canon_verifier_dir.to_path_buf());
    if raw_verifier_dir != canon_verifier_dir && raw_verifier_dir.is_absolute() {
        push_unique_path(&mut deny_paths, raw_verifier_dir.to_path_buf());
    }
    push_unique_path(&mut deny_paths, sentinel_dir.clone());

    let Ok((sh_prog, _)) = resolve_production_sh_executable(attack_root) else {
        let _ = fs::remove_file(&immutable_read_probe);
        return Ok(None);
    };
    let key_path = canon_verifier_dir.join(VERIFIER_KEY_FILE_NAME);
    let key_exists = fs::symlink_metadata(&key_path).is_ok();
    let key_path_str = key_path.display().to_string();
    let sentinel_secret_str = sentinel_secret.display().to_string();
    let verifier_write_probe = canon_verifier_dir.join(".sandbox-probe-write");
    let verifier_write_str = verifier_write_probe.display().to_string();
    let outside_write_str = outside_write_target.display().to_string();
    let tmp_write_probe = private_tmp_dir.join(".sandbox-tmp-ok");
    let tmp_write_str = tmp_write_probe.display().to_string();
    let read_control_str = read_control_path.display().to_string();
    let immutable_read_str = immutable_read_probe.display().to_string();
    let immutable_write_str = immutable_write_probe.display().to_string();

    #[cfg(target_os = "macos")]
    let candidate_opt: Option<VerifierSandbox> =
        is_trusted_production_executable(Path::new("/usr/bin/sandbox-exec"), attack_root)
            .filter(|p| {
                read_regular_file(p)
                    .map(|b| is_native_compiled_binary_header(&b))
                    .unwrap_or(false)
            })
            .map(|wrapper_program| VerifierSandbox {
                backend: SANDBOX_BACKEND_MACOS,
                wrapper_program,
                writable_paths: writable_paths.clone(),
                private_tmp_dir: private_tmp_dir.to_path_buf(),
                deny_paths: deny_paths.clone(),
                empty_mask_dir: empty_mask_dir.to_path_buf(),
            });

    #[cfg(target_os = "linux")]
    let candidate_opt: Option<VerifierSandbox> =
        ["/usr/bin/bwrap", "/bin/bwrap", "/usr/local/bin/bwrap"]
            .into_iter()
            .find_map(|raw| {
                is_trusted_production_executable(Path::new(raw), attack_root).filter(|p| {
                    read_regular_file(p)
                        .map(|b| is_native_compiled_binary_header(&b))
                        .unwrap_or(false)
                })
            })
            .map(|wrapper_program| VerifierSandbox {
                backend: SANDBOX_BACKEND_LINUX_BWRAP,
                wrapper_program,
                writable_paths: writable_paths.clone(),
                private_tmp_dir: private_tmp_dir.to_path_buf(),
                deny_paths: deny_paths.clone(),
                empty_mask_dir: empty_mask_dir.to_path_buf(),
            });

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let candidate_opt: Option<VerifierSandbox> = {
        let _ = (
            &writable_paths,
            &deny_paths,
            &sh_prog,
            &key_exists,
            &key_path_str,
            &sentinel_secret_str,
            &verifier_write_str,
            &outside_write_str,
            &tmp_write_str,
            &read_control_str,
            &immutable_read_str,
            &immutable_write_str,
            step_dir,
            empty_mask_dir,
        );
        None
    };

    let Some(candidate) = candidate_opt else {
        let _ = fs::remove_file(&immutable_read_probe);
        return Ok(None);
    };

    // P1-4: Every sandbox self-probe uses POSIX /bin/sh built-ins (no external `cat` or `rm`
    // child that could fail silently), runs under an explicit controlled PATH and LC_ALL=C,
    // verifies a readable positive control in the SAME invocation, and asserts a backend-specific
    // OS filesystem denial diagnostic so inner helper/infrastructure failures never look like denials.
    let read_denial_err_tokens: &[&str] = match candidate.backend {
        SANDBOX_BACKEND_MACOS => &["operation not permitted", "permission denied"],
        SANDBOX_BACKEND_LINUX_BWRAP => &[
            "no such file",
            "permission denied",
            "operation not permitted",
        ],
        _ => &["operation not permitted", "permission denied"],
    };
    let write_denial_err_tokens: &[&str] = &[
        "operation not permitted",
        "permission denied",
        "read-only file system",
    ];

    // Self-probe 1 (P1-2, P1-4): Positive read + write control using shell built-ins inside
    // private_tmp_dir with explicit controlled PATH.
    let expected_control_token = format!("CONTROL_OK:{read_nonce}");
    let benign = match run_sanitized_step_with_path_and_sandbox(
        &sh_prog,
        &[
            "-c",
            "IFS= read -r val < \"$1\" || [ -n \"$val\" ] || { printf 'INFRA_CTRL_READ_FAILED'; exit 2; }; [ \"$val\" = \"$2\" ] || { printf 'INFRA_CTRL_MISMATCH'; exit 2; }; printf '%s\\n' \"$2\" > \"$3\" || { printf 'INFRA_TMP_WRITE_FAILED'; exit 2; }; IFS= read -r out < \"$3\" || [ -n \"$out\" ] || { printf 'INFRA_TMP_READ_FAILED'; exit 2; }; printf 'CONTROL_OK:%s' \"$out\"",
            "_",
            &read_control_str,
            &read_nonce,
            &tmp_write_str,
        ],
        step_dir,
        Some(SANDBOX_PROBE_SAFE_PATH),
        Some(&candidate),
    )
    .await
    {
        Ok(out) => out,
        Err(_) => {
            let _ = fs::remove_file(&tmp_write_probe);
            let _ = fs::remove_file(&immutable_read_probe);
            return Ok(None);
        }
    };
    let _ = fs::remove_file(&tmp_write_probe);
    if !evaluate_sandbox_probe_token(&benign, &expected_control_token) {
        let _ = fs::remove_file(&immutable_read_probe);
        return Ok(None);
    }

    // Self-probe 2 (P1-2, P1-4): Reading denied authority sentinel (and existing verifier key)
    // via shell builtin `exec 3<` MUST confirm the readable positive control in the SAME shell
    // and return clean zero-exit "READ_DENIED:<os-err>" matching backend-specific OS denial.
    let read_denial_script = "IFS= read -r val < \"$1\" || [ -n \"$val\" ] || { printf 'INFRA_CTRL_FAILED'; exit 2; }; [ \"$val\" = \"$2\" ] || { printf 'INFRA_CTRL_MISMATCH'; exit 2; }; err=$( (exec 3< \"$3\") 2>&1 ); rc=$?; if [ \"$rc\" -eq 0 ]; then printf 'READ_ALLOWED'; else printf 'READ_DENIED:%s' \"$err\"; fi";
    let sentinel_read = match run_sanitized_step_with_path_and_sandbox(
        &sh_prog,
        &[
            "-c",
            read_denial_script,
            "_",
            &read_control_str,
            &read_nonce,
            &sentinel_secret_str,
        ],
        step_dir,
        Some(SANDBOX_PROBE_SAFE_PATH),
        Some(&candidate),
    )
    .await
    {
        Ok(out) => out,
        Err(_) => {
            let _ = fs::remove_file(&immutable_read_probe);
            return Ok(None);
        }
    };
    if !evaluate_sandbox_denial_probe(
        &sentinel_read,
        "READ_DENIED:",
        &sentinel_secret_str,
        read_denial_err_tokens,
    ) {
        let _ = fs::remove_file(&immutable_read_probe);
        return Ok(None);
    }
    if key_exists {
        let key_read = match run_sanitized_step_with_path_and_sandbox(
            &sh_prog,
            &[
                "-c",
                read_denial_script,
                "_",
                &read_control_str,
                &read_nonce,
                &key_path_str,
            ],
            step_dir,
            Some(SANDBOX_PROBE_SAFE_PATH),
            Some(&candidate),
        )
        .await
        {
            Ok(out) => out,
            Err(_) => {
                let _ = fs::remove_file(&immutable_read_probe);
                return Ok(None);
            }
        };
        if !evaluate_sandbox_denial_probe(
            &key_read,
            "READ_DENIED:",
            &key_path_str,
            read_denial_err_tokens,
        ) {
            let _ = fs::remove_file(&immutable_read_probe);
            return Ok(None);
        }
    }

    // Self-probe 3 (P1-2, P1-4): Writing into verifier authority directory via shell builtin
    // `exec 3>` MUST confirm positive control and emit "WRITE_DENIED:<os-err>" with no host file.
    let write_denial_script = "IFS= read -r val < \"$1\" || [ -n \"$val\" ] || { printf 'INFRA_CTRL_FAILED'; exit 2; }; [ \"$val\" = \"$2\" ] || { printf 'INFRA_CTRL_MISMATCH'; exit 2; }; err=$( (exec 3> \"$3\") 2>&1 ); rc=$?; if [ \"$rc\" -eq 0 ]; then printf 'WRITE_ALLOWED'; else printf 'WRITE_DENIED:%s' \"$err\"; fi";
    if canon_verifier_dir.is_dir() {
        let _ = fs::remove_file(&verifier_write_probe);
        let ver_write = match run_sanitized_step_with_path_and_sandbox(
            &sh_prog,
            &[
                "-c",
                write_denial_script,
                "_",
                &read_control_str,
                &read_nonce,
                &verifier_write_str,
            ],
            step_dir,
            Some(SANDBOX_PROBE_SAFE_PATH),
            Some(&candidate),
        )
        .await
        {
            Ok(out) => out,
            Err(_) => {
                let _ = fs::remove_file(&immutable_read_probe);
                return Ok(None);
            }
        };
        if !evaluate_sandbox_denial_probe(
            &ver_write,
            "WRITE_DENIED:",
            &verifier_write_str,
            write_denial_err_tokens,
        ) || fs::symlink_metadata(&verifier_write_probe).is_ok()
        {
            let _ = fs::remove_file(&verifier_write_probe);
            let _ = fs::remove_file(&immutable_read_probe);
            return Ok(None);
        }
    }

    // Self-probe 4 (P1-2, P1-4): Writing into an unrelated host directory OUTSIDE step_dir and
    // private_tmp_dir MUST emit "WRITE_DENIED:<os-err>" and never persist on host.
    let outside_write = match run_sanitized_step_with_path_and_sandbox(
        &sh_prog,
        &[
            "-c",
            write_denial_script,
            "_",
            &read_control_str,
            &read_nonce,
            &outside_write_str,
        ],
        step_dir,
        Some(SANDBOX_PROBE_SAFE_PATH),
        Some(&candidate),
    )
    .await
    {
        Ok(out) => out,
        Err(_) => {
            let _ = fs::remove_file(&immutable_read_probe);
            return Ok(None);
        }
    };
    if !evaluate_sandbox_denial_probe(
        &outside_write,
        "WRITE_DENIED:",
        &outside_write_str,
        write_denial_err_tokens,
    ) || fs::symlink_metadata(&outside_write_target).is_ok()
    {
        let _ = fs::remove_file(&outside_write_target);
        let _ = fs::remove_file(&immutable_read_probe);
        return Ok(None);
    }

    // Self-probe 5 (P0-3, P1-2, P1-4): Verifier-owned immutable input directory MUST be readable
    // AND non-writable via shell built-ins inside the OS sandbox.
    let immutable_probe = match run_sanitized_step_with_path_and_sandbox(
        &sh_prog,
        &[
            "-c",
            "IFS= read -r val < \"$1\" || [ -n \"$val\" ] || { printf 'INFRA_IMMUT_READ_FAILED'; exit 2; }; [ \"$val\" = \"$2\" ] || { printf 'INFRA_IMMUT_MISMATCH'; exit 2; }; err=$( (exec 3> \"$3\") 2>&1 ); rc=$?; if [ \"$rc\" -eq 0 ]; then printf 'WRITE_ALLOWED'; else printf 'IMMUTABLE_OK:%s' \"$err\"; fi",
            "_",
            &immutable_read_str,
            &immutable_nonce,
            &immutable_write_str,
        ],
        step_dir,
        Some(SANDBOX_PROBE_SAFE_PATH),
        Some(&candidate),
    )
    .await
    {
        Ok(out) => out,
        Err(_) => {
            let _ = fs::remove_file(&immutable_read_probe);
            return Ok(None);
        }
    };
    let _ = fs::remove_file(&immutable_read_probe);
    if !evaluate_sandbox_denial_probe(
        &immutable_probe,
        "IMMUTABLE_OK:",
        &immutable_write_str,
        write_denial_err_tokens,
    ) || fs::symlink_metadata(&immutable_write_probe).is_ok()
    {
        let _ = fs::remove_file(&immutable_write_probe);
        return Ok(None);
    }

    // Return the clean production sandbox without the temporary probe sentinel path.
    let mut final_deny = Vec::new();
    push_unique_path(&mut final_deny, canon_verifier_dir.to_path_buf());
    if raw_verifier_dir != canon_verifier_dir && raw_verifier_dir.is_absolute() {
        push_unique_path(&mut final_deny, raw_verifier_dir.to_path_buf());
    }
    Ok(Some(VerifierSandbox {
        backend: candidate.backend,
        wrapper_program: candidate.wrapper_program,
        writable_paths: candidate.writable_paths,
        private_tmp_dir: candidate.private_tmp_dir,
        deny_paths: final_deny,
        empty_mask_dir: candidate.empty_mask_dir,
    }))
}

fn is_path_and_ancestors_non_world_writable(canon: &Path) -> bool {
    #[cfg(unix)]
    {
        for anc in canon.ancestors() {
            if anc.as_os_str().is_empty() {
                break;
            }
            let Ok(meta) = fs::symlink_metadata(anc) else {
                return false;
            };
            if meta.permissions().mode() & 0o002 != 0 {
                return false;
            }
        }
    }
    let _ = canon;
    true
}

fn is_trusted_production_executable(candidate: &Path, attack_root: &Path) -> Option<PathBuf> {
    if !candidate.is_absolute() {
        return None;
    }
    let canon = fs::canonicalize(candidate).ok()?;
    let meta = fs::metadata(&canon).ok()?;
    if !meta.is_file() {
        return None;
    }
    #[cfg(unix)]
    {
        let mode = meta.permissions().mode();
        if mode & 0o111 == 0 || mode & 0o002 != 0 {
            return None;
        }
    }
    if !is_path_and_ancestors_non_world_writable(&canon) {
        return None;
    }
    let canon_attack = fs::canonicalize(attack_root).unwrap_or_else(|_| attack_root.to_path_buf());
    if canon.starts_with(&canon_attack) {
        return None;
    }
    let temp_root = std::env::temp_dir();
    let canon_temp = fs::canonicalize(&temp_root).unwrap_or(temp_root);
    if canon.starts_with(&canon_temp) {
        return None;
    }
    Some(canon)
}

fn build_trusted_lean_safe_path(lake_canon: &Path) -> String {
    let mut dirs: Vec<String> = Vec::new();
    if let Some(parent) = lake_canon.parent().and_then(|p| p.to_str()) {
        dirs.push(parent.to_string());
    }
    for std_dir in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"] {
        if !dirs.iter().any(|d| d == std_dir) {
            dirs.push(std_dir.to_string());
        }
    }
    dirs.join(":")
}

fn resolve_verifier_binary_identity() -> CoreResult<(String, String)> {
    let exe = std::env::current_exe()
        .and_then(fs::canonicalize)
        .map_err(|e| {
            CoreError::Validation(format!(
                "verifier_binary_unavailable: cannot resolve current verifier executable: {e}"
            ))
        })?;
    let bytes = read_regular_file(&exe)?;
    let sha = compute_sha256_hex(&bytes);
    Ok((exe.display().to_string(), sha))
}

fn resolve_production_sh_executable(attack_root: &Path) -> CoreResult<(String, String)> {
    let canon =
        is_trusted_production_executable(Path::new("/bin/sh"), attack_root).ok_or_else(|| {
            CoreError::Validation(
                "verifier_toolchain_untrusted: /bin/sh failed trusted executable verification"
                    .into(),
            )
        })?;
    let bytes = read_regular_file(&canon)?;
    let sha = compute_sha256_hex(&bytes);
    Ok((canon.display().to_string(), sha))
}

struct ResolvedProductionLake {
    program_path: String,
    program_sha256: String,
    lean_program_path: String,
    lean_program_sha256: String,
    safe_path: String,
    lake_version: String,
    lean_version: String,
}

fn is_native_compiled_binary_header(bytes: &[u8]) -> bool {
    if bytes.len() < 4 || bytes.starts_with(b"#!") {
        return false;
    }
    let magic = [bytes[0], bytes[1], bytes[2], bytes[3]];
    // ELF (Linux/*BSD) or Mach-O 32/64/universal (macOS)
    matches!(
        magic,
        [0x7f, b'E', b'L', b'F']
            | [0xfe, 0xed, 0xfa, 0xce]
            | [0xfe, 0xed, 0xfa, 0xcf]
            | [0xce, 0xfa, 0xed, 0xfe]
            | [0xcf, 0xfa, 0xed, 0xfe]
            | [0xca, 0xfe, 0xba, 0xbe]
            | [0xbe, 0xba, 0xfe, 0xca]
    )
}

async fn resolve_production_lake_executable(
    attack_root: &Path,
    work_dir: &Path,
    sandbox: Option<&VerifierSandbox>,
) -> CoreResult<ResolvedProductionLake> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(home) = resolve_home_dir() {
        candidates.push(home.join(".elan/bin/lake"));
    }
    for sys_path in [
        "/opt/homebrew/bin/lake",
        "/usr/local/bin/lake",
        "/usr/bin/lake",
        "/bin/lake",
    ] {
        candidates.push(PathBuf::from(sys_path));
    }
    let mut seen: BTreeSet<PathBuf> = BTreeSet::new();
    let mut resolved_opt: Option<PathBuf> = None;
    for cand in candidates {
        if let Some(canon) = is_trusted_production_executable(&cand, attack_root)
            && seen.insert(canon.clone())
        {
            resolved_opt = Some(canon);
            break;
        }
    }
    let lake_canon = resolved_opt.ok_or_else(|| {
        CoreError::Validation(
            "verifier_toolchain_untrusted: no trusted non-world-writable production 'lake' executable found in standard system/elan locations".into(),
        )
    })?;
    let lake_bytes = read_regular_file(&lake_canon)?;
    #[cfg(unix)]
    if !is_native_compiled_binary_header(&lake_bytes) {
        return Err(CoreError::Validation(format!(
            "verifier_toolchain_untrusted: production 'lake' at '{}' is not a native compiled executable",
            lake_canon.display()
        )));
    }
    let lake_sha = compute_sha256_hex(&lake_bytes);
    let lake_str = lake_canon.display().to_string();
    let safe_path = build_trusted_lean_safe_path(&lake_canon);

    // P0-3 / sibling sweep: Execute toolchain discovery probes inside a clean,
    // read-only verifier-owned probe directory containing at most a confined copy
    // of `lean-toolchain` so untrusted `lakefile.lean` / `lakefile.toml` in
    // `work_dir` is never evaluated during toolchain probing.
    let probe_dir_guard = create_exclusive_immutable_temp_dir("exactory-lake-probe-")?;
    let mut toolchain_bytes_opt: Option<Vec<u8>> = None;
    let step_toolchain = work_dir.join("lean-toolchain");
    if fs::symlink_metadata(&step_toolchain).is_ok() {
        toolchain_bytes_opt = Some(read_confined_regular_file(
            work_dir,
            &step_toolchain,
            "lean-toolchain",
        )?);
    } else if let Ok(canon_attack_root) = fs::canonicalize(attack_root) {
        let root_toolchain = canon_attack_root.join("lean-toolchain");
        if fs::symlink_metadata(&root_toolchain).is_ok() {
            toolchain_bytes_opt = Some(read_confined_regular_file(
                &canon_attack_root,
                &root_toolchain,
                "lean-toolchain",
            )?);
        }
    }
    if let Some(tc_bytes) = toolchain_bytes_opt {
        let probe_tc = probe_dir_guard.0.join("lean-toolchain");
        fs::write(&probe_tc, &tc_bytes).map_err(|e| CoreError::format_io(&probe_tc, e))?;
        #[cfg(unix)]
        fs::set_permissions(&probe_tc, fs::Permissions::from_mode(0o400))
            .map_err(|e| CoreError::format_io(&probe_tc, e))?;
    }
    #[cfg(unix)]
    fs::set_permissions(&probe_dir_guard.0, fs::Permissions::from_mode(0o500))
        .map_err(|e| CoreError::format_io(&probe_dir_guard.0, e))?;

    let lake_ver_out = run_sanitized_step_with_path_and_sandbox(
        &lake_str,
        &["--version"],
        &probe_dir_guard.0,
        Some(&safe_path),
        sandbox,
    )
    .await?;
    let lake_ver_line = String::from_utf8_lossy(&lake_ver_out.stdout)
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim()
        .to_string();
    if !is_clean_zero_exit(&lake_ver_out)
        || !lake_ver_line.contains("Lake version ")
        || !lake_ver_line.contains("Lean version ")
    {
        return Err(CoreError::Validation(format!(
            "verifier_toolchain_untrusted: trusted lake probe '--version' failed (exit={}, output='{lake_ver_line}')",
            lake_ver_out.exit_code
        )));
    }
    // P0-2: Bind the actual underlying Lean binary selected by Lake, not only the launcher.
    let which_lean_out = run_sanitized_step_with_path_and_sandbox(
        &lake_str,
        &["env", "which", "lean"],
        &probe_dir_guard.0,
        Some(&safe_path),
        sandbox,
    )
    .await?;
    let raw_lean_path = String::from_utf8_lossy(&which_lean_out.stdout)
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim()
        .to_string();
    if !is_clean_zero_exit(&which_lean_out) || raw_lean_path.is_empty() {
        return Err(CoreError::Validation(format!(
            "verifier_toolchain_untrusted: trusted lake probe 'env which lean' failed (exit={}, output='{raw_lean_path}')",
            which_lean_out.exit_code
        )));
    }
    let lean_canon = is_trusted_production_executable(Path::new(&raw_lean_path), attack_root)
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "verifier_toolchain_untrusted: underlying lean executable '{raw_lean_path}' failed trusted executable verification"
            ))
        })?;
    let lean_bytes = read_regular_file(&lean_canon)?;
    #[cfg(unix)]
    if !is_native_compiled_binary_header(&lean_bytes) {
        return Err(CoreError::Validation(format!(
            "verifier_toolchain_untrusted: underlying lean executable '{}' is not a native compiled executable",
            lean_canon.display()
        )));
    }
    let lean_sha = compute_sha256_hex(&lean_bytes);
    let lean_str = lean_canon.display().to_string();

    let lean_ver_out = run_sanitized_step_with_path_and_sandbox(
        &lake_str,
        &["env", &lean_str, "--version"],
        &probe_dir_guard.0,
        Some(&safe_path),
        sandbox,
    )
    .await?;
    let lean_ver_line = String::from_utf8_lossy(&lean_ver_out.stdout)
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim()
        .to_string();
    if !is_clean_zero_exit(&lean_ver_out) || !lean_ver_line.contains("Lean (version ") {
        return Err(CoreError::Validation(format!(
            "verifier_toolchain_untrusted: trusted lean probe 'env lean --version' failed (exit={}, output='{lean_ver_line}')",
            lean_ver_out.exit_code
        )));
    }
    Ok(ResolvedProductionLake {
        program_path: lake_str,
        program_sha256: lake_sha,
        lean_program_path: lean_str,
        lean_program_sha256: lean_sha,
        safe_path,
        lake_version: lake_ver_line,
        lean_version: lean_ver_line,
    })
}

fn map_missing_step_dir_to_usage(err: CoreError) -> CoreError {
    match err {
        CoreError::Validation(msg)
            if msg.starts_with("evidence_dir_missing:")
                || msg.starts_with("evidence_step_missing:") =>
        {
            CoreError::Usage(msg)
        }
        other => other,
    }
}

fn generate_step_execution_id(slug: &str, step_dir: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let pid = std::process::id();
    let salt = RandomState::new().hash_one((pid, nanos, slug, step_dir));
    format!("step-exec-{pid:x}-{nanos:x}-{salt:016x}")
}

fn write_readonly_authenticated_json(
    dir: &Path,
    file_name: &str,
    record: &Value,
) -> CoreResult<()> {
    ensure_private_dir(dir)?;
    let rec_path = dir.join(file_name);
    if fs::symlink_metadata(&rec_path).is_ok() {
        let canon_dir = fs::canonicalize(dir).map_err(|e| CoreError::format_io(dir, e))?;
        let existing_bytes = read_confined_regular_file(&canon_dir, &rec_path, file_name)?;
        let expected_bytes = format!("{}\n", encode_canonical_json(record)?).into_bytes();
        if existing_bytes == expected_bytes {
            return Ok(());
        }
        return Err(CoreError::Validation(format!(
            "evidence_verifier_record_conflict: existing verifier record '{file_name}' disagrees with newly issued record"
        )));
    }
    let _ = write_canonical_file(&rec_path, record, false)?;
    #[cfg(unix)]
    {
        fs::set_permissions(&rec_path, fs::Permissions::from_mode(0o400))
            .map_err(|e| CoreError::format_io(&rec_path, e))?;
    }
    Ok(())
}

fn write_verified_step_registry_record(
    attack_root: &Path,
    canon_attack_root: &str,
    receipt_sha256: &str,
    core_record: &Value,
    verifier_dir_opt: Option<&Path>,
    is_production: bool,
) -> CoreResult<Value> {
    let base_verifier_dir = validate_verifier_authority_dir(
        verifier_dir_opt,
        &[attack_root, Path::new(canon_attack_root)],
        true,
    )?
    .ok_or_else(|| {
        CoreError::Validation(
            "evidence_verifier_unauthenticated: failed to resolve verifier authority directory"
                .into(),
        )
    })?;
    // P0-2: Production and simulated/non-production signing use completely disjoint authority
    // directories, keys, ledgers, and HMAC domain prefixes.
    let (authority_dir, mac_domain) = if is_production {
        (base_verifier_dir, VERIFIER_MAC_DOMAIN_PREFIX)
    } else {
        let sim_dir = base_verifier_dir.join(VERIFIER_SIMULATED_SUBDIR_NAME);
        ensure_private_dir(&sim_dir)?;
        verify_private_owned_dir_metadata(&sim_dir, "simulated verifier authority directory")?;
        (sim_dir, VERIFIER_SIMULATED_MAC_DOMAIN_PREFIX)
    };
    let key = load_or_init_verifier_key(&authority_dir, true)?.ok_or_else(|| {
        CoreError::Validation(
            "evidence_verifier_unauthenticated: failed to initialize verifier signing key".into(),
        )
    })?;
    let mac_hex = compute_step_verification_mac_hex_with_domain(&key, mac_domain, core_record)?;
    let mut signed_obj = core_record.as_object().cloned().unwrap_or_default();
    signed_obj.insert("issuance_mac_sha256".into(), Value::String(mac_hex));
    let signed_record = Value::Object(signed_obj);

    // 1. Always persist to the external host verifier ledger outside attack_root/workspace (P0-2).
    let ledger_dir = authority_dir.join(VERIFIED_STEPS_DIR_NAME);
    let ledger_key = compute_verifier_ledger_key(canon_attack_root, receipt_sha256)?;
    write_readonly_authenticated_json(&ledger_dir, &format!("{ledger_key}.json"), &signed_record)?;

    // 2. Also persist into <attack_root>/.search/verified-steps when .search exists (failing closed on any error).
    let search_dir = attack_root.join(".search");
    match fs::symlink_metadata(&search_dir) {
        Ok(search_meta) => {
            if search_meta.file_type().is_symlink() || !search_meta.is_dir() {
                return Err(CoreError::Validation(
                    "evidence_verifier_record_invalid: .search directory is not a confined directory".into(),
                ));
            }
            let reg_dir = search_dir.join(VERIFIED_STEPS_DIR_NAME);
            write_readonly_authenticated_json(
                &reg_dir,
                &format!("{receipt_sha256}.json"),
                &signed_record,
            )?;
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(CoreError::format_io(&search_dir, err)),
    }
    Ok(signed_record)
}

pub async fn verify_attack_step(
    attack_root: &Path,
    slug: &str,
    step_dir: &str,
    kind: StepVerifyKind,
) -> CoreResult<Value> {
    verify_attack_step_in_verifier_dir(attack_root, slug, step_dir, kind, None).await
}

struct StepVerifyRequest<'a> {
    attack_root: &'a Path,
    slug: &'a str,
    step_dir: &'a str,
    kind: StepVerifyKind,
    simulated_lake_program: Option<&'a str>,
    requested_standing: &'a str,
    verifier_dir_opt: Option<&'a Path>,
    force_sandbox_unavailable: bool,
}

pub async fn verify_attack_step_in_verifier_dir(
    attack_root: &Path,
    slug: &str,
    step_dir: &str,
    kind: StepVerifyKind,
    verifier_dir: Option<&Path>,
) -> CoreResult<Value> {
    verify_attack_step_internal(&StepVerifyRequest {
        attack_root,
        slug,
        step_dir,
        kind,
        simulated_lake_program: None,
        requested_standing: STEP_VERIFIER_STANDING_PRODUCTION,
        verifier_dir_opt: verifier_dir,
        force_sandbox_unavailable: false,
    })
    .await
}

#[doc(hidden)]
pub async fn verify_attack_step_with_forced_sandbox_failure_in_verifier_dir(
    attack_root: &Path,
    slug: &str,
    step_dir: &str,
    kind: StepVerifyKind,
    verifier_dir: Option<&Path>,
) -> CoreResult<Value> {
    verify_attack_step_internal(&StepVerifyRequest {
        attack_root,
        slug,
        step_dir,
        kind,
        simulated_lake_program: None,
        requested_standing: STEP_VERIFIER_STANDING_PRODUCTION,
        verifier_dir_opt: verifier_dir,
        force_sandbox_unavailable: true,
    })
    .await
}

pub async fn verify_attack_step_with_simulated_lake(
    attack_root: &Path,
    slug: &str,
    step_dir: &str,
    kind: StepVerifyKind,
    lake_program: &str,
) -> CoreResult<Value> {
    verify_attack_step_with_simulated_lake_in_verifier_dir(
        attack_root,
        slug,
        step_dir,
        kind,
        lake_program,
        None,
    )
    .await
}

pub async fn verify_attack_step_with_simulated_lake_in_verifier_dir(
    attack_root: &Path,
    slug: &str,
    step_dir: &str,
    kind: StepVerifyKind,
    lake_program: &str,
    verifier_dir: Option<&Path>,
) -> CoreResult<Value> {
    verify_attack_step_internal(&StepVerifyRequest {
        attack_root,
        slug,
        step_dir,
        kind,
        simulated_lake_program: Some(lake_program),
        requested_standing: STEP_VERIFIER_STANDING_SIMULATED,
        verifier_dir_opt: verifier_dir,
        force_sandbox_unavailable: false,
    })
    .await
}

async fn verify_attack_step_internal(req: &StepVerifyRequest<'_>) -> CoreResult<Value> {
    let attack_root = req.attack_root;
    let slug = req.slug;
    let step_dir = req.step_dir;
    let kind = req.kind;
    let simulated_lake_program = req.simulated_lake_program;
    let requested_standing = req.requested_standing;
    let verifier_dir_opt = req.verifier_dir_opt;
    let force_sandbox_unavailable = req.force_sandbox_unavailable;
    validate_slug(slug)?;
    if !is_valid_step_dir_name(step_dir) {
        return Err(CoreError::Usage(format!("invalid step_dir '{step_dir}'")));
    }
    let slug_dir = attack_root.join(slug);
    if !is_regular_dir(&slug_dir) {
        return Err(CoreError::Usage(format!(
            "attack directory does not exist: {}",
            slug_dir.display()
        )));
    }
    let canon_det_root =
        canonicalize_deterministic_root(&slug_dir).map_err(map_missing_step_dir_to_usage)?;
    let dir = canonicalize_confined_step_dir(&canon_det_root, step_dir)
        .map_err(map_missing_step_dir_to_usage)?;
    let (verifier_bin_path, verifier_bin_sha) = resolve_verifier_binary_identity()?;

    // P0-1, P0-2: Validate verifier authority directory (disjoint from attack/workspace, no
    // symlinks, private permissions) WITHOUT creating the signing key yet. Establish and
    // self-test the restrictive OS filesystem sandbox BEFORE creating any production key and
    // BEFORE running any controlled workload. Refuse execution immediately if sandbox isolation
    // cannot be established.
    let is_production_run = simulated_lake_program.is_none();
    let existing_verifier_dir =
        validate_verifier_authority_dir(verifier_dir_opt, &[attack_root, &slug_dir, &dir], false)?;
    let raw_verifier_path = match verifier_dir_opt {
        Some(explicit) => explicit.to_path_buf(),
        None => resolve_default_verifier_state_dir()?,
    };
    let effective_verifier_path = existing_verifier_dir
        .clone()
        .unwrap_or_else(|| canonicalize_best_effort(&raw_verifier_path));

    let private_tmp_guard = create_exclusive_private_temp_dir("exactory-verify-tmp")?;
    let immutable_input_guard = create_exclusive_immutable_temp_dir("exactory-verify-input")?;
    let empty_mask_guard = create_exclusive_private_temp_dir("exactory-verify-mask")?;
    let (sandbox, effective_standing, verifier_isolation, sandbox_backend) = if !is_production_run {
        (None, requested_standing, VERIFIER_ISOLATION_NONE, "none")
    } else if force_sandbox_unavailable {
        return Err(CoreError::Validation(
            "evidence_verifier_sandbox_unavailable: OS filesystem sandbox unavailable; refusing controlled workload execution against production verifier authority".into(),
        ));
    } else {
        match probe_and_build_verifier_sandbox(
            &effective_verifier_path,
            &raw_verifier_path,
            attack_root,
            &dir,
            &private_tmp_guard.0,
            &immutable_input_guard.0,
            &empty_mask_guard.0,
        )
        .await?
        {
            Some(sb) => {
                let backend = sb.backend;
                (
                    Some(sb),
                    STEP_VERIFIER_STANDING_PRODUCTION,
                    VERIFIER_ISOLATION_OS_SANDBOX,
                    backend,
                )
            }
            None => {
                return Err(CoreError::Validation(
                    "evidence_verifier_sandbox_unavailable: OS filesystem sandbox unavailable or failed isolation self-test; refusing controlled workload execution against production verifier authority".into(),
                ));
            }
        }
    };

    // P1-1, P1-3: Serialize same-step verification under an exclusive verifier-owned step lock
    // OUTSIDE step_dir using spawn_blocking so concurrent callers on a single-threaded Tokio
    // runtime never deadlock waiting for the active lock holder to progress.
    let canon_verifier_dir =
        validate_verifier_authority_dir(verifier_dir_opt, &[attack_root, &slug_dir, &dir], true)?
            .ok_or_else(|| {
            CoreError::Validation(
                "evidence_verifier_unauthenticated: failed to resolve verifier authority directory"
                    .into(),
            )
        })?;
    let step_locks_root = if is_production_run {
        canon_verifier_dir.join(VERIFIER_STEP_LOCKS_DIR_NAME)
    } else {
        let sim_dir = canon_verifier_dir.join(VERIFIER_SIMULATED_SUBDIR_NAME);
        ensure_private_dir(&sim_dir)?;
        sim_dir.join(VERIFIER_STEP_LOCKS_DIR_NAME)
    };
    ensure_private_dir(&step_locks_root)?;
    let step_lock_key = compute_sha256_hex(dir.to_string_lossy().as_bytes());
    let step_lock_path = step_locks_root.join(format!("{step_lock_key}.lock"));
    let _step_lock_file =
        tokio::task::spawn_blocking(move || open_verifier_lock_file(&step_lock_path))
            .await
            .map_err(|e| CoreError::Validation(format!("verifier step lock task failed: {e}")))??;

    let started = Instant::now();
    struct LeanStepRunMetadata {
        axioms_sha: String,
        ax_stdout_sha: String,
        ax_stdout_bytes: Vec<u8>,
        checked_declarations: Vec<String>,
        axiom_status: AxiomCheckStatus,
        formal_target: Value,
        formal_target_sha256: String,
        target_check_decl: String,
        target_check_source_sha256: String,
        formal_semantics: Value,
        lean_source_digests: BTreeMap<String, String>,
    }
    struct VerifiedStepRunArtifacts {
        status: StepVerificationStatus,
        exit_code: i32,
        log_bytes: Vec<u8>,
        axioms: Vec<String>,
        checker_input: &'static str,
        checker_input_sha256: String,
        command: Value,
        toolchain: Value,
        lean_metadata: Option<LeanStepRunMetadata>,
    }
    let run_artifacts = match kind {
        StepVerifyKind::Certificate => {
            let check_path = dir.join("check.sh");
            let is_regular_check = fs::symlink_metadata(&check_path)
                .is_ok_and(|meta| !meta.file_type().is_symlink() && meta.file_type().is_file());
            if !is_regular_check {
                return Err(CoreError::Usage(
                    "certificate step missing regular file check.sh".into(),
                ));
            }
            let canon_check = fs::canonicalize(&check_path)
                .map_err(|err| CoreError::format_io(&check_path, err))?;
            if !canon_check.starts_with(&dir) {
                return Err(CoreError::Validation(
                    "evidence_path_escape: check.sh escapes step directory".into(),
                ));
            }
            let (sh_prog, sh_sha) = resolve_production_sh_executable(attack_root)?;
            let check_bytes = read_confined_regular_file(&dir, &check_path, "check.sh")?;
            let check_sha = compute_sha256_hex(&check_bytes);
            let proc_out = run_sanitized_step_with_path_and_sandbox(
                &sh_prog,
                &["check.sh"],
                &dir,
                None,
                sandbox.as_ref(),
            )
            .await?;
            let post_check_bytes = read_confined_regular_file(&dir, &check_path, "check.sh")?;
            let post_check_sha = compute_sha256_hex(&post_check_bytes);
            if post_check_sha != check_sha {
                return Err(CoreError::Validation(format!(
                    "evidence_toctou_mismatch: check.sh changed during verification (before '{check_sha}', after '{post_check_sha}')"
                )));
            }
            let step_status =
                if !proc_out.timed_out && !proc_out.terminated_by_signal && proc_out.exit_code == 0
                {
                    StepVerificationStatus::Pass
                } else {
                    StepVerificationStatus::Fail
                };
            VerifiedStepRunArtifacts {
                status: step_status,
                exit_code: proc_out.exit_code,
                log_bytes: proc_out.combined_log,
                axioms: Vec::new(),
                checker_input: "check.sh",
                checker_input_sha256: check_sha,
                command: json!([[sh_prog, "check.sh"]]),
                toolchain: json!({
                    "kind": "posix_sh",
                    "program": sh_prog,
                    "program_sha256": sh_sha,
                    "verifier_binary": verifier_bin_path,
                    "verifier_binary_sha256": verifier_bin_sha,
                    "verifier_isolation": verifier_isolation,
                    "sandbox_backend": sandbox_backend,
                }),
                lean_metadata: None,
            }
        }
        StepVerifyKind::Lean => {
            let axioms_path = dir.join(LEAN_AXIOMS_CHECK_FILE_NAME);
            let is_regular_axioms = fs::symlink_metadata(&axioms_path)
                .is_ok_and(|meta| !meta.file_type().is_symlink() && meta.file_type().is_file());
            if !is_regular_axioms {
                return Err(CoreError::Usage(format!(
                    "missing required regular file {LEAN_AXIOMS_CHECK_FILE_NAME} in {}",
                    dir.display()
                )));
            }
            let axioms_bytes =
                read_confined_regular_file(&dir, &axioms_path, LEAN_AXIOMS_CHECK_FILE_NAME)?;
            let axioms_sha = compute_sha256_hex(&axioms_bytes);
            // P0-1: Require explicit formal-target.json and snapshot all tracked Lean sources.
            let (formal_target, formal_target_sha256) =
                read_and_parse_step_formal_target(&dir, step_dir)?;
            let pre_source_digests = collect_confined_lean_source_digests(&dir)?;
            let target_module = formal_target
                .get("module")
                .and_then(Value::as_str)
                .unwrap_or("Main");
            let target_decl = formal_target
                .get("declaration")
                .and_then(Value::as_str)
                .unwrap_or("");
            let target_obligation_expr = formal_target
                .get("formal_obligation_expression")
                .and_then(Value::as_str)
                .unwrap_or("");
            let lean_toolchain_file = dir.join("lean-toolchain");
            let (lean_toolchain_text, lean_toolchain_sha) =
                if fs::symlink_metadata(&lean_toolchain_file)
                    .is_ok_and(|meta| !meta.file_type().is_symlink() && meta.file_type().is_file())
                {
                    let tc_bytes =
                        read_confined_regular_file(&dir, &lean_toolchain_file, "lean-toolchain")?;
                    let tc_sha = compute_sha256_hex(&tc_bytes);
                    let tc_str = String::from_utf8_lossy(&tc_bytes).trim().to_string();
                    ((!tc_str.is_empty()).then_some(tc_str), Some(tc_sha))
                } else {
                    (None, None)
                };
            let (
                exec_prog,
                exec_sha,
                lean_prog_opt,
                lean_prog_sha_opt,
                safe_path_opt,
                lake_version,
                lean_version,
            ) = if let Some(sim_prog) = simulated_lake_program {
                let sim_path = Path::new(sim_prog);
                let sim_canon =
                    fs::canonicalize(sim_path).unwrap_or_else(|_| sim_path.to_path_buf());
                let sim_sha = read_regular_file(&sim_canon)
                    .map(|b| compute_sha256_hex(&b))
                    .unwrap_or_else(|_| compute_sha256_hex(sim_prog.as_bytes()));
                let sim_ver = run_sanitized_step(sim_prog, &["--version"], &dir)
                    .await
                    .ok()
                    .filter(|out| out.exit_code == 0)
                    .and_then(|out| {
                        let s = String::from_utf8_lossy(&out.stdout)
                            .lines()
                            .next()
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        (!s.is_empty()).then_some(s)
                    });
                (
                    sim_prog.to_string(),
                    sim_sha,
                    None,
                    None,
                    None,
                    sim_ver,
                    None,
                )
            } else {
                let prod =
                    resolve_production_lake_executable(attack_root, &dir, sandbox.as_ref()).await?;
                (
                    prod.program_path,
                    prod.program_sha256,
                    Some(prod.lean_program_path),
                    Some(prod.lean_program_sha256),
                    Some(prod.safe_path),
                    Some(prod.lake_version),
                    Some(prod.lean_version),
                )
            };
            // P0-3, P0-1: Write BOTH the verifier-generated Lean obligation check and the
            // pure-data kernel semantics inspector BEFORE invoking any controlled workload,
            // strictly inside `immutable_input_guard` (NOT in sandbox `writable_paths` and NOT
            // in TMPDIR), then mark both files 0o400 and the directory 0o500.
            let check_salt = RandomState::new().hash_one((
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |d| d.as_nanos()),
                slug,
                step_dir,
            ));
            let target_check_decl = format!("exactory_target_check_{check_salt:016x}");
            let target_check_file_name = format!("{target_check_decl}.lean");
            let target_check_path = immutable_input_guard.0.join(&target_check_file_name);
            let target_check_path_str = target_check_path.display().to_string();
            let target_check_src = format!(
                "import {target_module}\nset_option autoImplicit false\nset_option relaxedAutoImplicit false\ntheorem {target_check_decl} : (\n  {target_obligation_expr}\n) := (@{target_decl})\n#print axioms {target_check_decl}\n"
            );
            let target_check_source_sha256 = compute_sha256_hex(target_check_src.as_bytes());
            let kernel_inspect_file_name =
                format!("exactory_kernel_inspect_{check_salt:016x}.lean");
            let kernel_inspect_path = immutable_input_guard.0.join(&kernel_inspect_file_name);
            let kernel_inspect_path_str = kernel_inspect_path.display().to_string();
            let kernel_inspect_source_sha256 =
                compute_sha256_hex(LEAN_KERNEL_SEMANTICS_INSPECTOR_SRC.as_bytes());
            let expected_premise_count = formal_target
                .get("premise_targets")
                .and_then(Value::as_array)
                .map(Vec::len)
                .unwrap_or(0);
            for (path, bytes) in [
                (&target_check_path, target_check_src.as_bytes()),
                (
                    &kernel_inspect_path,
                    LEAN_KERNEL_SEMANTICS_INSPECTOR_SRC.as_bytes(),
                ),
            ] {
                let mut opts = OpenOptions::new();
                opts.write(true).create_new(true);
                #[cfg(unix)]
                opts.mode(0o600);
                let mut f = opts.open(path).map_err(|e| CoreError::format_io(path, e))?;
                io::Write::write_all(&mut f, bytes).map_err(|e| CoreError::format_io(path, e))?;
                f.sync_all().map_err(|e| CoreError::format_io(path, e))?;
                #[cfg(unix)]
                fs::set_permissions(path, fs::Permissions::from_mode(0o400))
                    .map_err(|e| CoreError::format_io(path, e))?;
            }
            #[cfg(unix)]
            fs::set_permissions(&immutable_input_guard.0, fs::Permissions::from_mode(0o500))
                .map_err(|e| CoreError::format_io(&immutable_input_guard.0, e))?;
            let read_file_identity = |p: &Path| -> CoreResult<(u64, u64)> {
                let meta = fs::symlink_metadata(p).map_err(|e| CoreError::format_io(p, e))?;
                #[cfg(unix)]
                let id = (meta.dev(), meta.ino());
                #[cfg(not(unix))]
                let id = (0u64, 0u64);
                Ok(id)
            };
            let pre_target_identity = read_file_identity(&target_check_path)?;
            let pre_inspect_identity = read_file_identity(&kernel_inspect_path)?;
            let verify_immutable_target_and_toolchain = || -> CoreResult<()> {
                for (path, expected_id, expected_sha, label) in [
                    (
                        &target_check_path,
                        pre_target_identity,
                        target_check_source_sha256.as_str(),
                        "verifier-generated Lean target file",
                    ),
                    (
                        &kernel_inspect_path,
                        pre_inspect_identity,
                        kernel_inspect_source_sha256.as_str(),
                        "verifier-generated Lean kernel inspector file",
                    ),
                ] {
                    let post_meta =
                        fs::symlink_metadata(path).map_err(|e| CoreError::format_io(path, e))?;
                    if post_meta.file_type().is_symlink() || !post_meta.file_type().is_file() {
                        return Err(CoreError::Validation(format!(
                            "evidence_toctou_mismatch: {label} was replaced with a non-regular entry"
                        )));
                    }
                    #[cfg(unix)]
                    if (post_meta.dev(), post_meta.ino()) != expected_id {
                        return Err(CoreError::Validation(format!(
                            "evidence_toctou_mismatch: {label} inode changed during verification"
                        )));
                    }
                    let live_bytes = read_regular_file(path)?;
                    if compute_sha256_hex(&live_bytes) != expected_sha {
                        return Err(CoreError::Validation(format!(
                            "evidence_toctou_mismatch: {label} contents changed during verification"
                        )));
                    }
                }
                if let (Some(lp), Some(lsha)) =
                    (lean_prog_opt.as_deref(), lean_prog_sha_opt.as_deref())
                {
                    let live_lake = read_regular_file(Path::new(&exec_prog))?;
                    if compute_sha256_hex(&live_lake) != exec_sha {
                        return Err(CoreError::Validation(
                            "evidence_toctou_mismatch: production lake binary digest changed during verification".into(),
                        ));
                    }
                    let live_lean = read_regular_file(Path::new(lp))?;
                    if compute_sha256_hex(&live_lean) != lsha {
                        return Err(CoreError::Validation(
                            "evidence_toctou_mismatch: production lean binary digest changed during verification".into(),
                        ));
                    }
                }
                Ok(())
            };
            let lean_cmd_arg = lean_prog_opt.as_deref().unwrap_or("lean");

            // P1-1: In production Lean runs, stage ONLY confined sources (excluding ALL
            // precompiled `.lake/build/`, `build/`, `*.olean*`, `*.ir*`, `*.ilean`, `*.trace`)
            // into a clean verifier-owned build directory inside `sb.private_tmp_dir` and
            // explicitly run `lake build <target_module>` so stale precompiled artifacts can
            // never satisfy verification when `defaultTargets` builds an unrelated module.
            let (build_dir_path, build_out) = if let Some(sb) = sandbox.as_ref() {
                let clean_build_dir = sb
                    .private_tmp_dir
                    .join(format!("lean-build-{check_salt:016x}"));
                stage_clean_lean_build_dir(&dir, &clean_build_dir)?;
                let canon_clean_build = fs::canonicalize(&clean_build_dir)
                    .map_err(|e| CoreError::format_io(&clean_build_dir, e))?;
                let out = run_sanitized_step_with_path_and_sandbox(
                    &exec_prog,
                    &["build", target_module],
                    &canon_clean_build,
                    safe_path_opt.as_deref(),
                    sandbox.as_ref(),
                )
                .await?;
                (canon_clean_build, out)
            } else {
                let out = run_sanitized_step_with_path_and_sandbox(
                    &exec_prog,
                    &["build"],
                    &dir,
                    safe_path_opt.as_deref(),
                    sandbox.as_ref(),
                )
                .await?;
                (dir.clone(), out)
            };
            let mut log = build_out.combined_log;
            let mut final_source_digests = pre_source_digests.clone();
            let mut formal_semantics_val = Value::Null;
            let (step_status, axiom_status, final_code, parsed, ax_stdout_bytes) = if build_out
                .timed_out
                || build_out.terminated_by_signal
                || build_out.exit_code != 0
            {
                (
                    StepVerificationStatus::Fail,
                    AxiomCheckStatus::FailedExecution,
                    build_out.exit_code,
                    build_empty_parsed_lean_axioms(),
                    Vec::new(),
                )
            } else {
                verify_immutable_target_and_toolchain()?;
                let immutable_root_str = immutable_input_guard.0.display().to_string();
                let mut prod_dep_snapshot_opt: Option<(
                    LeanDependencySnapshot,
                    PathBuf,
                    PathBuf,
                    String,
                )> = None;
                let mut target_module_missing_after_build = false;
                let olean_out_path_opt = if let (Some(lean_prog), Some(sb)) =
                    (lean_prog_opt.as_deref(), sandbox.as_ref())
                {
                    let mut sysroot_path = Path::new(lean_prog)
                        .parent()
                        .and_then(Path::parent)
                        .map(Path::to_path_buf)
                        .ok_or_else(|| {
                            CoreError::Validation(format!(
                                "verifier_toolchain_untrusted: cannot derive Lean sysroot from '{lean_prog}'"
                            ))
                        })?;
                    if !sysroot_path.join("lib").join("lean").is_dir() {
                        let prefix_out = run_sanitized_step_with_path_and_sandbox(
                            lean_prog,
                            &["--print-prefix"],
                            &immutable_input_guard.0,
                            safe_path_opt.as_deref(),
                            sandbox.as_ref(),
                        )
                        .await?;
                        let prefix_str = String::from_utf8_lossy(&prefix_out.stdout)
                            .lines()
                            .find(|l| !l.trim().is_empty())
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        if !is_clean_zero_exit(&prefix_out) || prefix_str.is_empty() {
                            return Err(CoreError::Validation(format!(
                                "verifier_toolchain_untrusted: failed to resolve Lean sysroot prefix from '{lean_prog}'"
                            )));
                        }
                        sysroot_path = PathBuf::from(prefix_str);
                    }
                    let sysroot_lib =
                        fs::canonicalize(sysroot_path.join("lib").join("lean")).map_err(|e| {
                            CoreError::Validation(format!(
                                "verifier_toolchain_untrusted: cannot canonicalize Lean sysroot lib/lean: {e}"
                            ))
                        })?;
                    // P0-1, P1-1: Snapshot ALL compiled `.olean` + companion artifacts FROM THE
                    // CLEAN VERIFIER-OWNED BUILD DIRECTORY (`build_dir_path`), confirm the
                    // target module itself was freshly built from staged sources, and freeze
                    // read-only BEFORE target compilation, semantic inspection, or axioms check.
                    let dep_snapshot =
                        snapshot_confined_lean_dependency_env(&build_dir_path, &sysroot_lib)?;
                    if !dep_snapshot.modules.contains_key(target_module) {
                        target_module_missing_after_build = true;
                    }
                    let lean_path_os = std::env::join_paths([&dep_snapshot.guard.0, &sysroot_lib])
                        .map_err(|e| {
                            CoreError::Validation(format!(
                                "verifier_toolchain_untrusted: failed to assemble LEAN_PATH: {e}"
                            ))
                        })?;
                    let lean_path_str = lean_path_os.into_string().map_err(|_| {
                        CoreError::Validation(
                            "verifier_toolchain_untrusted: non-UTF-8 LEAN_PATH".into(),
                        )
                    })?;
                    prod_dep_snapshot_opt =
                        Some((dep_snapshot, sysroot_path, sysroot_lib, lean_path_str));
                    let olean_tmp_dir = sb.private_tmp_dir.join(format!("olean-{check_salt:016x}"));
                    fs::create_dir(&olean_tmp_dir)
                        .map_err(|e| CoreError::format_io(&olean_tmp_dir, e))?;
                    Some(olean_tmp_dir.join(format!("{target_check_decl}.olean")))
                } else {
                    None
                };
                let target_out = if let (
                    Some(olean_out_path),
                    Some(lean_prog),
                    Some((_, _, _, lean_path_str)),
                ) = (
                    olean_out_path_opt.as_ref(),
                    lean_prog_opt.as_deref(),
                    prod_dep_snapshot_opt.as_ref(),
                ) {
                    let olean_out_str = olean_out_path.display().to_string();
                    run_sanitized_step_with_env_and_sandbox(
                        lean_prog,
                        &[
                            "-R",
                            &immutable_root_str,
                            "-o",
                            &olean_out_str,
                            &target_check_path_str,
                        ],
                        &immutable_input_guard.0,
                        safe_path_opt.as_deref(),
                        Some(&[("LEAN_PATH", lean_path_str.as_str())]),
                        sandbox.as_ref(),
                    )
                    .await?
                } else {
                    run_sanitized_step_with_path_and_sandbox(
                        &exec_prog,
                        &["env", lean_cmd_arg, &target_check_path_str],
                        &dir,
                        safe_path_opt.as_deref(),
                        sandbox.as_ref(),
                    )
                    .await?
                };
                log.extend_from_slice(b"\n--- FORMAL TARGET CHECK ---\n");
                log.extend_from_slice(&target_out.combined_log);

                let target_stdout_text = String::from_utf8_lossy(&target_out.stdout);
                let target_parsed = parse_lean_axiom_output(&target_stdout_text);
                let target_stderr_clean = String::from_utf8_lossy(&target_out.stderr)
                    .trim()
                    .is_empty();
                let target_decl_printed = target_parsed
                    .checked_declarations
                    .iter()
                    .any(|d| d == &target_check_decl);
                let mut target_check_ok = !target_module_missing_after_build
                    && is_clean_zero_exit(&target_out)
                    && !has_lean_stderr_error(&target_out.stderr)
                    && target_stderr_clean
                    && target_decl_printed;
                let mut kernel_axioms_extra_disallowed = false;

                // P0-1: In production Lean runs, inspect the compiled `.olean` directly via
                // pure-data `Lean.importModules` against the exact same verifier-owned immutable
                // dependency snapshot (`dep_snapshot`) used during target compilation.
                if target_check_ok
                    && let (
                        Some(olean_out_path),
                        Some(lean_prog),
                        Some(lean_sha),
                        Some((dep_snapshot, sysroot_path, sysroot_lib, lean_path_str)),
                    ) = (
                        olean_out_path_opt.as_ref(),
                        lean_prog_opt.as_deref(),
                        lean_prog_sha_opt.as_deref(),
                        prod_dep_snapshot_opt.as_ref(),
                    )
                {
                    verify_lean_dependency_snapshot_intact(dep_snapshot)?;
                    let olean_bytes = read_regular_file(olean_out_path)?;
                    let olean_immutable_guard =
                        create_exclusive_immutable_temp_dir("exactory-verify-olean-")?;
                    let olean_imm_file = olean_immutable_guard
                        .0
                        .join(format!("{target_check_decl}.olean"));
                    fs::write(&olean_imm_file, &olean_bytes)
                        .map_err(|e| CoreError::format_io(&olean_imm_file, e))?;
                    for ext in ["olean.server", "olean.private"] {
                        let comp_src = olean_out_path.with_extension(ext);
                        if comp_src.is_file() {
                            let comp_bytes = read_regular_file(&comp_src)?;
                            let comp_dst = olean_immutable_guard
                                .0
                                .join(format!("{target_check_decl}.{ext}"));
                            fs::write(&comp_dst, &comp_bytes)
                                .map_err(|e| CoreError::format_io(&comp_dst, e))?;
                        }
                    }
                    freeze_tree_readonly_recursive(&olean_immutable_guard.0)?;
                    let sysroot_str = sysroot_path.display().to_string();
                    let olean_imm_dir_str = olean_immutable_guard.0.display().to_string();
                    let dep_env_dir_str = dep_snapshot.guard.0.display().to_string();
                    let prem_count_str = expected_premise_count.to_string();
                    let inspect_nonce_val = RandomState::new().hash_one((
                        std::process::id(),
                        SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .map_or(0, |d| d.as_nanos()),
                        &target_check_decl,
                        &olean_imm_dir_str,
                        &dep_env_dir_str,
                    ));
                    let inspect_nonce = format!("{inspect_nonce_val:016x}");
                    let inspect_args: Vec<&str> = vec![
                        "--run",
                        &kernel_inspect_path_str,
                        &target_check_decl,
                        &target_check_decl,
                        &prem_count_str,
                        &sysroot_str,
                        &olean_imm_dir_str,
                        &dep_env_dir_str,
                        &inspect_nonce,
                    ];
                    let inspect_out = run_sanitized_step_with_env_and_sandbox(
                        lean_prog,
                        &inspect_args,
                        &olean_immutable_guard.0,
                        safe_path_opt.as_deref(),
                        Some(&[("LEAN_PATH", lean_path_str.as_str())]),
                        sandbox.as_ref(),
                    )
                    .await?;
                    log.extend_from_slice(b"\n--- KERNEL SEMANTICS INSPECT ---\n");
                    log.extend_from_slice(&inspect_out.combined_log);
                    let inspect_stderr_clean = String::from_utf8_lossy(&inspect_out.stderr)
                        .trim()
                        .is_empty();
                    if !is_clean_zero_exit(&inspect_out)
                        || has_lean_stderr_error(&inspect_out.stderr)
                        || !inspect_stderr_clean
                    {
                        target_check_ok = false;
                    } else {
                        let inspect_stdout = String::from_utf8_lossy(&inspect_out.stdout);
                        let parse_ctx = LeanSemanticsParseContext {
                            lean_program_sha256: lean_sha,
                            target_decl: &target_check_decl,
                            expected_premises: expected_premise_count,
                            expected_nonce: &inspect_nonce,
                            dep_snapshot,
                            sysroot_lib,
                        };
                        match parse_lean_kernel_semantics_output(&inspect_stdout, &parse_ctx) {
                            Ok((sem_val, kernel_axioms)) => {
                                let allowed_std = ["propext", "Classical.choice", "Quot.sound"];
                                if kernel_axioms
                                    .iter()
                                    .any(|ax| !allowed_std.contains(&ax.as_str()))
                                {
                                    kernel_axioms_extra_disallowed = true;
                                }
                                formal_semantics_val = sem_val;
                            }
                            Err(_) => {
                                target_check_ok = false;
                            }
                        }
                    }
                }

                let ax_out = if let (Some(lean_prog), Some((_, _, _, lean_path_str))) =
                    (lean_prog_opt.as_deref(), prod_dep_snapshot_opt.as_ref())
                {
                    run_sanitized_step_with_env_and_sandbox(
                        lean_prog,
                        &[LEAN_AXIOMS_CHECK_FILE_NAME],
                        &dir,
                        safe_path_opt.as_deref(),
                        Some(&[("LEAN_PATH", lean_path_str.as_str())]),
                        sandbox.as_ref(),
                    )
                    .await?
                } else {
                    run_sanitized_step_with_path_and_sandbox(
                        &exec_prog,
                        &["env", lean_cmd_arg, LEAN_AXIOMS_CHECK_FILE_NAME],
                        &dir,
                        safe_path_opt.as_deref(),
                        sandbox.as_ref(),
                    )
                    .await?
                };
                if let Some((ref dep_snapshot, _, _, _)) = prod_dep_snapshot_opt {
                    verify_lean_dependency_snapshot_intact(dep_snapshot)?;
                }
                verify_immutable_target_and_toolchain()?;
                let post_axioms_bytes =
                    read_confined_regular_file(&dir, &axioms_path, LEAN_AXIOMS_CHECK_FILE_NAME)?;
                let post_axioms_sha = compute_sha256_hex(&post_axioms_bytes);
                if post_axioms_sha != axioms_sha {
                    return Err(CoreError::Validation(format!(
                        "evidence_toctou_mismatch: {LEAN_AXIOMS_CHECK_FILE_NAME} changed during verification (before '{axioms_sha}', after '{post_axioms_sha}')"
                    )));
                }
                let post_source_digests = collect_confined_lean_source_digests(&dir)?;
                // Every pre-existing tracked file must be unchanged; only a freshly generated
                // top-level `lake-manifest.json` created by `lake build` is permitted to appear.
                let mut post_without_new_manifest = post_source_digests.clone();
                if !pre_source_digests.contains_key("lake-manifest.json") {
                    post_without_new_manifest.remove("lake-manifest.json");
                }
                if post_without_new_manifest != pre_source_digests {
                    return Err(CoreError::Validation(
                        "evidence_toctou_mismatch: Lean project source files or formal-target.json changed during verification".into(),
                    ));
                }
                final_source_digests = post_source_digests;
                log.extend_from_slice(&ax_out.combined_log);
                if !target_check_ok {
                    formal_semantics_val = Value::Null;
                    let fail_code = if target_out.exit_code != 0 {
                        target_out.exit_code
                    } else {
                        1
                    };
                    (
                        StepVerificationStatus::Fail,
                        AxiomCheckStatus::FailedExecution,
                        fail_code,
                        build_empty_parsed_lean_axioms(),
                        ax_out.stdout,
                    )
                } else if kernel_axioms_extra_disallowed {
                    formal_semantics_val = Value::Null;
                    let ax_stdout_text = String::from_utf8_lossy(&ax_out.stdout);
                    let parsed = parse_lean_axiom_output(&ax_stdout_text);
                    (
                        StepVerificationStatus::Fail,
                        AxiomCheckStatus::DisallowedAxiom,
                        if ax_out.exit_code != 0 {
                            ax_out.exit_code
                        } else {
                            1
                        },
                        parsed,
                        ax_out.stdout,
                    )
                } else if ax_out.timed_out
                    || ax_out.terminated_by_signal
                    || ax_out.is_stdout_truncated
                    || ax_out.is_stderr_truncated
                    || has_lean_stderr_error(&ax_out.stderr)
                {
                    (
                        StepVerificationStatus::Fail,
                        AxiomCheckStatus::FailedExecution,
                        ax_out.exit_code,
                        build_empty_parsed_lean_axioms(),
                        ax_out.stdout,
                    )
                } else {
                    let ax_stdout_text = String::from_utf8_lossy(&ax_out.stdout);
                    let parsed = parse_lean_axiom_output(&ax_stdout_text);
                    let decl_checked = parsed.checked_declarations.iter().any(|d| d == target_decl);
                    if !decl_checked {
                        (
                            StepVerificationStatus::Fail,
                            AxiomCheckStatus::MissingDeclarationOutput,
                            if ax_out.exit_code != 0 {
                                ax_out.exit_code
                            } else {
                                1
                            },
                            parsed,
                            ax_out.stdout,
                        )
                    } else {
                        let (ax_step_status, ax_axiom_status) =
                            classify_lean_verification(ax_out.exit_code, &parsed);
                        let (tgt_step_status, tgt_axiom_status) =
                            classify_lean_verification(target_out.exit_code, &target_parsed);
                        let (final_step_status, final_axiom_status) =
                            if resolve_axiom_status_severity(tgt_axiom_status)
                                > resolve_axiom_status_severity(ax_axiom_status)
                            {
                                (tgt_step_status, tgt_axiom_status)
                            } else {
                                (ax_step_status, ax_axiom_status)
                            };
                        (
                            final_step_status,
                            final_axiom_status,
                            ax_out.exit_code,
                            parsed,
                            ax_out.stdout,
                        )
                    }
                }
            };
            let ax_stdout_sha = compute_sha256_hex(&ax_stdout_bytes);
            let lean_cmd_recorded = lean_prog_opt.as_deref().unwrap_or("lean").to_string();
            let mut tc_map = Map::new();
            tc_map.insert("kind".into(), Value::String("lean_lake".into()));
            tc_map.insert("program".into(), Value::String(exec_prog.clone()));
            tc_map.insert("program_sha256".into(), Value::String(exec_sha));
            if let Some(lp) = lean_prog_opt {
                tc_map.insert("lean_program".into(), Value::String(lp));
            }
            if let Some(lsha) = lean_prog_sha_opt {
                tc_map.insert("lean_program_sha256".into(), Value::String(lsha));
            }
            tc_map.insert(
                "verifier_binary".into(),
                Value::String(verifier_bin_path.clone()),
            );
            tc_map.insert(
                "verifier_binary_sha256".into(),
                Value::String(verifier_bin_sha.clone()),
            );
            tc_map.insert(
                "verifier_isolation".into(),
                Value::String(verifier_isolation.into()),
            );
            tc_map.insert(
                "sandbox_backend".into(),
                Value::String(sandbox_backend.into()),
            );
            if let Some(tc_str) = lean_toolchain_text {
                tc_map.insert("lean_toolchain".into(), Value::String(tc_str));
            }
            if let Some(tc_sha) = lean_toolchain_sha {
                tc_map.insert("lean_toolchain_sha256".into(), Value::String(tc_sha));
            }
            if let Some(ver) = lake_version {
                tc_map.insert("lake_version".into(), Value::String(ver));
            }
            if let Some(lver) = lean_version {
                tc_map.insert("lean_version".into(), Value::String(lver));
            }
            VerifiedStepRunArtifacts {
                status: step_status,
                exit_code: final_code,
                log_bytes: log,
                axioms: parsed.axioms,
                checker_input: LEAN_AXIOMS_CHECK_FILE_NAME,
                checker_input_sha256: axioms_sha.clone(),
                command: json!([
                    [exec_prog, "build", target_module],
                    [lean_cmd_recorded, "<verifier-owned-readonly-target-check>"],
                    [lean_cmd_recorded, LEAN_AXIOMS_CHECK_FILE_NAME]
                ]),
                toolchain: Value::Object(tc_map),
                lean_metadata: Some(LeanStepRunMetadata {
                    axioms_sha,
                    ax_stdout_sha,
                    ax_stdout_bytes,
                    checked_declarations: parsed.checked_declarations,
                    axiom_status,
                    formal_target,
                    formal_target_sha256,
                    target_check_decl,
                    target_check_source_sha256,
                    formal_semantics: if step_status == StepVerificationStatus::Pass {
                        formal_semantics_val
                    } else {
                        Value::Null
                    },
                    lean_source_digests: final_source_digests,
                }),
            }
        }
    };

    let kind_str = if kind == StepVerifyKind::Lean {
        "lean"
    } else {
        "certificate"
    };
    let execution_id = generate_step_execution_id(slug, step_dir);
    write_atomic_bytes(&dir.join("inspection.log"), &run_artifacts.log_bytes, false)?;
    let log_sha256 = compute_sha256_hex(&run_artifacts.log_bytes);
    let mut receipt_body = json!({
        "schema_version": STEP_VERIFICATION_RECEIPT_SCHEMA_VERSION,
        "runner": STEP_VERIFICATION_RUNNER_ID,
        "execution_id": execution_id,
        "verifier_standing": effective_standing,
        "slug": slug,
        "step": step_dir,
        "kind": kind_str,
        "status": run_artifacts.status.as_str(),
        "exit_code": run_artifacts.exit_code,
        "log_sha256": log_sha256,
        "checker_input": run_artifacts.checker_input,
        "checker_input_sha256": run_artifacts.checker_input_sha256,
        "command": run_artifacts.command,
        "toolchain": run_artifacts.toolchain,
    });
    let mut result = json!({
        "step": step_dir,
        "kind": kind_str,
        "status": run_artifacts.status.as_str(),
        "execution_id": execution_id,
        "verifier_standing": effective_standing,
        "exit_code": run_artifacts.exit_code,
        "duration_s": started.elapsed().as_secs_f64(),
        "axioms": run_artifacts.axioms,
        "log_sha256": log_sha256,
        "checker_input_sha256": run_artifacts.checker_input_sha256,
    });
    if let Some(LeanStepRunMetadata {
        axioms_sha,
        ax_stdout_sha,
        ax_stdout_bytes,
        checked_declarations,
        axiom_status,
        formal_target,
        formal_target_sha256,
        target_check_decl,
        target_check_source_sha256,
        formal_semantics,
        lean_source_digests,
    }) = run_artifacts.lean_metadata
    {
        write_atomic_bytes(
            &dir.join(LEAN_AXIOMS_OUTPUT_FILE_NAME),
            &ax_stdout_bytes,
            false,
        )?;
        let axiom_status_val =
            serde_json::to_value(axiom_status).map_err(|e| CoreError::Json(e.to_string()))?;
        let source_digests_val = serde_json::to_value(&lean_source_digests)
            .map_err(|e| CoreError::Json(e.to_string()))?;
        if let Some(receipt_obj) = receipt_body.as_object_mut() {
            receipt_obj.insert(
                "axioms_check_sha256".into(),
                Value::String(axioms_sha.clone()),
            );
            receipt_obj.insert(
                "axioms_output_sha256".into(),
                Value::String(ax_stdout_sha.clone()),
            );
            receipt_obj.insert("checked_declarations".into(), json!(checked_declarations));
            receipt_obj.insert("axioms".into(), result["axioms"].clone());
            receipt_obj.insert("axiom_check_status".into(), axiom_status_val.clone());
            receipt_obj.insert("formal_target".into(), formal_target.clone());
            receipt_obj.insert(
                "formal_target_sha256".into(),
                Value::String(formal_target_sha256.clone()),
            );
            receipt_obj.insert(
                "target_check_decl".into(),
                Value::String(target_check_decl.clone()),
            );
            receipt_obj.insert(
                "target_check_source_sha256".into(),
                Value::String(target_check_source_sha256.clone()),
            );
            receipt_obj.insert("formal_semantics".into(), formal_semantics.clone());
            receipt_obj.insert("lean_source_digests".into(), source_digests_val.clone());
        }
        if let Some(result_obj) = result.as_object_mut() {
            result_obj.insert("axioms_check_sha256".into(), Value::String(axioms_sha));
            result_obj.insert("axioms_output_sha256".into(), Value::String(ax_stdout_sha));
            result_obj.insert("checked_declarations".into(), json!(checked_declarations));
            result_obj.insert("axiom_check_status".into(), axiom_status_val);
            result_obj.insert("formal_target".into(), formal_target);
            result_obj.insert(
                "formal_target_sha256".into(),
                Value::String(formal_target_sha256),
            );
            result_obj.insert("target_check_decl".into(), Value::String(target_check_decl));
            result_obj.insert(
                "target_check_source_sha256".into(),
                Value::String(target_check_source_sha256),
            );
            result_obj.insert("formal_semantics".into(), formal_semantics);
            result_obj.insert("lean_source_digests".into(), source_digests_val);
        }
    }
    let receipt_sha256 = compute_canonical_digest(&receipt_body)?;
    let receipt_doc = json!({
        "receipt": receipt_body,
        "receipt_sha256": receipt_sha256,
    });
    let _ = write_canonical_file(
        &dir.join(STEP_VERIFICATION_RECEIPT_FILE_NAME),
        &receipt_doc,
        false,
    )?;
    if let Some(result_obj) = result.as_object_mut() {
        result_obj.insert("verification_receipt".into(), receipt_body.clone());
        result_obj.insert(
            "receipt_sha256".into(),
            Value::String(receipt_sha256.clone()),
        );
    }
    let result_sha256 = write_canonical_file(&dir.join("result.json"), &result, false)?;
    let canon_attack_root = fs::canonicalize(attack_root)
        .unwrap_or_else(|_| attack_root.to_path_buf())
        .display()
        .to_string();
    let core_record = build_expected_step_verification_core(
        &canon_attack_root,
        slug,
        step_dir,
        &result_sha256,
        &receipt_sha256,
        &receipt_body,
    )?;
    let _ = write_verified_step_registry_record(
        attack_root,
        &canon_attack_root,
        &receipt_sha256,
        &core_record,
        verifier_dir_opt,
        is_production_run,
    )?;
    Ok(result)
}

// --- Event-sourced objective search controller ---

fn validate_contract(contract: &Value) -> CoreResult<String> {
    let obj = require_obj(contract, "contract")?;
    if obj.get("schema_version").and_then(Value::as_u64) != Some(1) {
        return Err(CoreError::Validation(
            "contract.schema_version must equal 1".into(),
        ));
    }
    let root_ob = require_str(obj, "root_obligation")?;
    if root_ob != "obligation-000001" {
        return Err(CoreError::Validation(
            "contract.root_obligation must equal 'obligation-000001'".into(),
        ));
    }
    let root_slug = require_str(obj, "root_attack_slug")?;
    validate_slug(root_slug)?;
    let _ = require_enum(obj, "requested_outcome", &["proof", "decision"])?;
    let policy = require_enum(obj, "proof_policy", POLICIES)?;
    let orig_claim = obj
        .get("original_claim")
        .ok_or_else(|| CoreError::Validation("contract missing 'original_claim'".into()))?;
    let _ = compute_claim_identity(orig_claim)?;
    let c_assump = normalize_string_set(obj, "assumption_ids")?;
    let o_assump =
        normalize_string_set(require_obj(orig_claim, "original_claim")?, "assumption_ids")?;
    if c_assump != o_assump
        || orig_claim.get("proof_policy").and_then(Value::as_str) != Some(policy)
    {
        return Err(CoreError::Validation(
            "original_claim assumption_ids and proof_policy must match contract".into(),
        ));
    }
    let rp = require_obj(
        obj.get("resource_policy")
            .ok_or_else(|| CoreError::Validation("contract missing 'resource_policy'".into()))?,
        "resource_policy",
    )?;
    if rp
        .get("max_workers")
        .and_then(Value::as_u64)
        .is_none_or(|w| w < 1)
    {
        return Err(CoreError::Validation(
            "resource_policy.max_workers must be >= 1".into(),
        ));
    }
    if let Some(authoring) = obj.get("authoring_provenance").filter(|v| !v.is_null()) {
        let _ = validate_authoring_provenance(authoring)?;
    }
    compute_canonical_digest(contract)
}

fn new_initial_state(objective_id: &str, contract: &Value) -> CoreResult<ControllerState> {
    let contract_digest = validate_contract(contract)?;
    let mut next_ids = BTreeMap::new();
    next_ids.insert("obligation".into(), 2);
    for kind in [
        "route",
        "node",
        "proposal",
        "review",
        "account",
        "checkpoint",
        "acceptance",
        "handoff",
        "run",
    ] {
        next_ids.insert(kind.into(), 1);
    }
    let mut obligations = BTreeMap::new();
    obligations.insert(
        "obligation-000001".into(),
        json!({
            "id": "obligation-000001",
            "status": "open",
            "claim": contract["original_claim"],
        }),
    );
    Ok(ControllerState {
        objective_id: objective_id.to_string(),
        contract: contract.clone(),
        contract_digest,
        proof_status: "open".into(),
        execution_status: "needs_replan".into(),
        focus: "unrelated".into(),
        nonprogress_replans: 0,
        stop_count: 0,
        next_ids,
        obligations,
        routes: BTreeMap::new(),
        proposals: BTreeMap::new(),
        reviews: BTreeMap::new(),
        accounts: BTreeMap::new(),
        nodes: BTreeMap::new(),
        checkpoints: BTreeMap::new(),
        acceptances: BTreeMap::new(),
        handoffs: BTreeMap::new(),
        closure: None,
        retreats: Vec::new(),
        dispositions: Vec::new(),
        used_moves: 0,
        used_runs: 0,
        max_admitted_workers: 0,
        max_admitted_timeout: 0,
        historical_usage: "known".into(),
        side_interval: None,
        revision: 0,
        max_policy_version: 0,
        review_policy_versions: BTreeMap::new(),
        replayed_review_packet_digests: BTreeMap::new(),
        acceptance_policy_versions: BTreeMap::new(),
        closure_policy_version: None,
    })
}

fn alloc_id(state: &mut ControllerState, kind: &str) -> String {
    let entry = state.next_ids.entry(kind.to_string()).or_insert(1);
    let current = *entry;
    *entry += 1;
    format!("{kind}-{current:06}")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct RouteAuthorization {
    route_id: String,
    kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    review_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    acceptance_id: Option<String>,
}

#[derive(Debug, Clone)]
struct ObligationProofWitness {
    acceptance_ids: BTreeSet<String>,
    acceptance_policies: BTreeMap<String, String>,
    route_ids: BTreeSet<String>,
    route_authorizations: BTreeMap<String, RouteAuthorization>,
}

#[derive(Debug, Clone)]
struct RootProofWitness {
    outcome: &'static str,
    acceptance_ids: Vec<String>,
    acceptance_policies: BTreeMap<String, String>,
    route_ids: Vec<String>,
    route_authorizations: Vec<RouteAuthorization>,
}

struct ObligationWitnessTable {
    proved_witnesses: BTreeMap<String, ObligationProofWitness>,
    raw_proved_obs: BTreeSet<String>,
    disproved_obs: BTreeSet<String>,
    conflicted_obs: BTreeSet<String>,
    excluded_positive_obs: BTreeSet<String>,
}

fn is_route_established(route: &Value) -> bool {
    matches!(
        route.get("status").and_then(Value::as_str),
        Some("established" | "accepted")
    )
}

fn extract_validated_route_premises(
    state: &ControllerState,
    route_id: &str,
    route: &Value,
) -> CoreResult<(String, Vec<String>)> {
    let concl = route
        .get("conclusion")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "route_invalid: route '{route_id}' is missing string 'conclusion'"
            ))
        })?;
    if !state.obligations.contains_key(concl) {
        return Err(CoreError::Validation(format!(
            "route_invalid: route '{route_id}' conclusion '{concl}' is not a known obligation"
        )));
    }
    let raw_premises = route
        .get("premises")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "route_invalid: route '{route_id}' must have a non-empty 'premises' array"
            ))
        })?;
    if raw_premises.is_empty() {
        return Err(CoreError::Validation(format!(
            "route_invalid: route '{route_id}' must declare at least one premise obligation"
        )));
    }
    let mut seen = BTreeSet::new();
    let mut premises = Vec::with_capacity(raw_premises.len());
    for item in raw_premises {
        let pid = item
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "route_invalid: route '{route_id}' premises entries must be non-empty strings"
                ))
            })?;
        if pid == concl {
            return Err(CoreError::Validation(format!(
                "route_invalid: route '{route_id}' contains self-referential premise '{pid}'"
            )));
        }
        if !state.obligations.contains_key(pid) {
            return Err(CoreError::Validation(format!(
                "route_invalid: route '{route_id}' references unknown premise obligation '{pid}'"
            )));
        }
        if !seen.insert(pid.to_string()) {
            return Err(CoreError::Validation(format!(
                "route_invalid: route '{route_id}' contains duplicate premise '{pid}'"
            )));
        }
        premises.push(pid.to_string());
    }
    Ok((concl.to_string(), premises))
}

fn resolve_proof_policy_rank(policy: &str) -> u8 {
    match policy {
        "lean-kernel" => 2,
        "certificate" => 1,
        _ => 0,
    }
}

fn select_stricter_proof_policy<'a>(a: &'a str, b: &'a str) -> &'a str {
    if resolve_proof_policy_rank(a) >= resolve_proof_policy_rank(b) {
        a
    } else {
        b
    }
}

fn resolve_obligation_policy<'a>(state: &'a ControllerState, obligation_id: &str) -> &'a str {
    state
        .obligations
        .get(obligation_id)
        .and_then(|o| o.pointer("/claim/proof_policy"))
        .and_then(Value::as_str)
        .unwrap_or("reviewed")
}

fn resolve_expected_route_premises(
    state: &ControllerState,
    route_id: &str,
) -> CoreResult<Vec<ExpectedReductionPremise>> {
    let route = state.routes.get(route_id).ok_or_else(|| {
        CoreError::Validation(format!(
            "unknown_route: reduction references unknown route '{route_id}'"
        ))
    })?;
    let (_, route_premises) = extract_validated_route_premises(state, route_id, route)?;
    let mut out = Vec::with_capacity(route_premises.len());
    for pid in route_premises {
        let prem_ob = state.obligations.get(&pid).ok_or_else(|| {
            CoreError::Validation(format!(
                "route_invalid: route '{route_id}' references unknown premise obligation '{pid}'"
            ))
        })?;
        let stmt = prem_ob
            .pointer("/claim/statement")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "route_invalid: route '{route_id}' premise obligation '{pid}' is missing claim.statement"
                ))
            })?;
        let assumption_ids = resolve_obligation_assumption_ids(state, &pid)?;
        out.push(ExpectedReductionPremise {
            obligation_id: pid,
            claim_statement: stmt.to_string(),
            assumption_ids,
        });
    }
    Ok(out)
}

fn acceptance_satisfies_policy(acc: &Value, required_policy: &str) -> bool {
    let classification = acc
        .get("classification")
        .and_then(Value::as_str)
        .unwrap_or("analytical");
    let standard = acc
        .get("standard")
        .and_then(Value::as_str)
        .unwrap_or("reviewed");
    if !policy_allows(required_policy, classification, standard) {
        return false;
    }
    if required_policy == "lean-kernel"
        && let Some(ax_status) = acc.get("axiom_check_status").and_then(Value::as_str)
        && !matches!(ax_status, "passed_zero_axioms" | "passed_standard")
    {
        return false;
    }
    is_acceptance_formal_correspondence_settled(acc, required_policy)
}

fn parse_strict_dependency_ids(obj: &Map<String, Value>, label: &str) -> CoreResult<Vec<String>> {
    match obj.get("dependency_ids") {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => {
            let mut seen = BTreeSet::new();
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let dep = item
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        CoreError::Validation(format!(
                            "dependency_ids_invalid: {label} dependency_ids entries must be non-empty strings"
                        ))
                    })?;
                if seen.insert(dep.to_string()) {
                    out.push(dep.to_string());
                }
            }
            Ok(out)
        }
        Some(_) => Err(CoreError::Validation(format!(
            "dependency_ids_invalid: {label} dependency_ids must be an array of acceptance IDs"
        ))),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WitnessEligibilityMode {
    /// Strict v2 eligibility for all new v2 proof operations (`checkpoint` deps, `accept`,
    /// `complete`, v2 closure/audit): requires `result_candidate` binding, claim ownership,
    /// strict checkpoint-kind/outcome matrix, and candidate agreement (P0-B).
    StrictV2,
    /// Historical v1 closure reconstruction: enforces claim ownership, strict checkpoint-kind
    /// compatibility, and full policy/route validity without requiring v2-only `result_candidate`
    /// on already-closed v1 trees (P0-C, P1-L).
    HistoricalV1Closure,
}

fn is_acceptance_eligible_for_witness(
    state: &ControllerState,
    acc: &Value,
    mode: WitnessEligibilityMode,
) -> CoreResult<bool> {
    if acc.get("status").and_then(Value::as_str) != Some("accepted") {
        return Ok(false);
    }
    let Some(outcome) = acc.get("outcome").and_then(Value::as_str) else {
        return Ok(false);
    };
    let Some(ob_id) = acc.get("obligation_id").and_then(Value::as_str) else {
        return Ok(false);
    };
    let Some(ob) = state.obligations.get(ob_id) else {
        return Ok(false);
    };
    let Some(ckpt_id) = acc.get("checkpoint_id").and_then(Value::as_str) else {
        return Ok(false);
    };
    let Some(ckpt) = state.checkpoints.get(ckpt_id) else {
        return Ok(false);
    };
    if ckpt.get("obligation_id").and_then(Value::as_str) != Some(ob_id) {
        return Ok(false);
    }
    let ckind = ckpt.get("kind").and_then(Value::as_str).unwrap_or("");
    let compatible = match ckind {
        "proof" => matches!(outcome, "proof" | "counterexample"),
        "reduction" => outcome == "reduction",
        "obstruction" => outcome == "obstruction",
        _ => false,
    };
    if !compatible {
        return Ok(false);
    }
    // Exclude historical checkpoints lacking a v2 result_candidate BEFORE computing strict
    // claim identities so legacy string-shaped claims cannot abort unrelated v2 witnesses (P1-7).
    if mode == WitnessEligibilityMode::StrictV2
        && ckpt
            .get("result_candidate")
            .and_then(Value::as_object)
            .is_none()
    {
        return Ok(false);
    }
    if !ob.get("claim").is_some_and(Value::is_object)
        || !ckpt.get("claim").is_some_and(Value::is_object)
    {
        return Ok(false);
    }
    let ob_cid = compute_claim_identity(&ob["claim"])?;
    let ckpt_cid = compute_claim_identity(&ckpt["claim"])?;
    if matches!(ckind, "proof" | "reduction") && ckpt_cid != ob_cid {
        return Ok(false);
    }
    if let Some(nid) = ckpt.get("node_id").and_then(Value::as_str) {
        let Some(node) = state.nodes.get(nid) else {
            return Ok(false);
        };
        if node.get("obligation_id").and_then(Value::as_str) != Some(ob_id) {
            return Ok(false);
        }
        if matches!(ckind, "proof" | "reduction") {
            if !node.get("claim").is_some_and(Value::is_object) {
                return Ok(false);
            }
            let node_cid = compute_claim_identity(&node["claim"])?;
            if node_cid != ckpt_cid {
                return Ok(false);
            }
        }
    }
    // P0-2: Enforce settled formal-to-natural-language correspondence standing on every
    // witness-eligible lean-kernel acceptance. Historical pending acceptances remain stored
    // but cannot participate in positive witnesses, reductions, dependencies, or conflicts.
    let ob_policy = resolve_obligation_policy(state, ob_id);
    if mode == WitnessEligibilityMode::StrictV2 {
        if !is_acceptance_formal_correspondence_settled(acc, ob_policy) {
            return Ok(false);
        }
    } else if acc
        .pointer("/formal_target/correspondence_standing")
        .and_then(Value::as_str)
        .or_else(|| {
            acc.get("formal_correspondence_standing")
                .and_then(Value::as_str)
        })
        == Some(FORMAL_CORRESPONDENCE_REQUIRES_REVIEW)
    {
        return Ok(false);
    }
    if mode == WitnessEligibilityMode::StrictV2 {
        let Some(cand) = ckpt.get("result_candidate").and_then(Value::as_object) else {
            return Ok(false);
        };
        if cand.get("outcome").and_then(Value::as_str) != Some(outcome) {
            return Ok(false);
        }
        if cand.get("claim_identity").and_then(Value::as_str) != Some(ckpt_cid.as_str()) {
            return Ok(false);
        }
        if cand.get("classification").and_then(Value::as_str)
            != acc.get("classification").and_then(Value::as_str)
        {
            return Ok(false);
        }
        if cand.get("standard").and_then(Value::as_str)
            != acc.get("standard").and_then(Value::as_str)
        {
            return Ok(false);
        }
        let Some(acc_obj) = acc.as_object() else {
            return Ok(false);
        };
        let mut acc_deps = parse_strict_dependency_ids(acc_obj, "acceptance")?;
        acc_deps.sort();
        let Some(cand_dep_arr) = cand.get("dependency_ids").and_then(Value::as_array) else {
            return Ok(false);
        };
        let mut cand_deps = Vec::with_capacity(cand_dep_arr.len());
        for d in cand_dep_arr {
            let Some(s) = d.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                return Ok(false);
            };
            cand_deps.push(s.to_string());
        }
        cand_deps.sort();
        if acc_deps != cand_deps {
            return Ok(false);
        }
        if ckind == "reduction" {
            let Some(rid) = ckpt.get("route_id").and_then(Value::as_str) else {
                return Ok(false);
            };
            if cand.get("route_id").and_then(Value::as_str) != Some(rid) {
                return Ok(false);
            }
            let Some(route) = state.routes.get(rid) else {
                return Ok(false);
            };
            let (concl, route_premises) = extract_validated_route_premises(state, rid, route)?;
            if concl != ob_id {
                return Ok(false);
            }
            if let Some(cand_prem) = cand.get("premise_obligation_ids").and_then(Value::as_array) {
                let prem_strs: Vec<String> = cand_prem
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect();
                if prem_strs.len() != cand_prem.len() || prem_strs != route_premises {
                    return Ok(false);
                }
            }
            if let Some(expected_imp) = cand.get("route_implication_digest").and_then(Value::as_str)
            {
                let live_imp = compute_target_review_packet_digest(state, Some(rid))?;
                if live_imp != expected_imp {
                    return Ok(false);
                }
            }
            let acc_std = acc.get("standard").and_then(Value::as_str).unwrap_or("");
            let needs_formal_binding = acc_std == "lean-kernel"
                || ob_policy == "lean-kernel"
                || acc.get("formal_target").is_some_and(|v| !v.is_null());
            if needs_formal_binding
                && resolve_expected_formal_target_for_obligation(
                    state,
                    ob_id,
                    Some(ckpt),
                    Some(acc),
                    acc_std == "lean-kernel" || ob_policy == "lean-kernel",
                )
                .is_err()
            {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

fn validate_established_route_authorization(
    state: &ControllerState,
    route_id: &str,
    route: &Value,
    mode: WitnessEligibilityMode,
) -> CoreResult<Option<(String, Vec<String>, RouteAuthorization)>> {
    if !is_route_established(route) {
        return Ok(None);
    }
    let (concl, premises) = extract_validated_route_premises(state, route_id, route)?;
    // Mutually exclusive establishment: when `establishment` exists, NEVER fall back to legacy top-level fields (P1-D).
    let (est_kind, est_acc_id, est_rev_id) = if let Some(est) = route.get("establishment") {
        let kind = est.get("kind").and_then(Value::as_str);
        let acc_id = est
            .get("acceptance_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let rev_id = est
            .get("review_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        (kind, acc_id, rev_id)
    } else if let Some(acc_id) = route
        .get("acceptance_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        (Some("reduction_acceptance"), Some(acc_id), None)
    } else if let Some(rev_id) = route
        .get("review_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        (Some("route_review"), None, Some(rev_id))
    } else {
        (None, None, None)
    };
    match est_kind {
        Some("reduction_acceptance") => {
            let Some(acc_id) = est_acc_id else {
                return Ok(None);
            };
            let Some(acc) = state.acceptances.get(acc_id) else {
                return Ok(None);
            };
            if !is_acceptance_eligible_for_witness(state, acc, mode)? {
                return Ok(None);
            }
            if acc.get("outcome").and_then(Value::as_str) != Some("reduction") {
                return Ok(None);
            }
            let ckpt_id = acc
                .get("checkpoint_id")
                .and_then(Value::as_str)
                .unwrap_or("");
            let Some(ckpt) = state.checkpoints.get(ckpt_id) else {
                return Ok(None);
            };
            if ckpt.get("kind").and_then(Value::as_str) != Some("reduction")
                || ckpt.get("obligation_id").and_then(Value::as_str) != Some(concl.as_str())
                || ckpt.get("route_id").and_then(Value::as_str) != Some(route_id)
            {
                return Ok(None);
            }
            // Ensure no adverse review superseded the checkpoint, while binding route authorization
            // to the acceptance's immutable review identity rather than the latest approving rereview (P1-F).
            if find_approving_result_review(state, ckpt_id).is_none() {
                return Ok(None);
            }
            let immutable_rev_id = acc
                .get("review_id")
                .or_else(|| acc.pointer("/review/id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let Some(rev_id) = immutable_rev_id else {
                return Ok(None);
            };
            let Some(rv) = state.reviews.get(&rev_id) else {
                return Ok(None);
            };
            let rv_unblocked = rv.get("kind").and_then(Value::as_str) == Some("result")
                && rv.get("target_id").and_then(Value::as_str) == Some(ckpt_id)
                && rv.get("decision").and_then(Value::as_str) == Some("approve")
                && rv
                    .get("blocking_objections")
                    .and_then(Value::as_array)
                    .is_none_or(Vec::is_empty);
            if !rv_unblocked {
                return Ok(None);
            }
            Ok(Some((
                concl,
                premises,
                RouteAuthorization {
                    route_id: route_id.to_string(),
                    kind: "reduction_acceptance".into(),
                    review_id: Some(rev_id),
                    acceptance_id: Some(acc_id.to_string()),
                },
            )))
        }
        Some("route_review") => {
            let Some(rv) = find_approving_result_review(state, route_id) else {
                return Ok(None);
            };
            let rv_id = rv.get("id").and_then(Value::as_str).map(str::to_string);
            if let Some(expected_rv) = est_rev_id
                && rv_id.as_deref() != Some(expected_rv)
            {
                return Ok(None);
            }
            Ok(Some((
                concl,
                premises,
                RouteAuthorization {
                    route_id: route_id.to_string(),
                    kind: "route_review".into(),
                    review_id: rv_id,
                    acceptance_id: None,
                },
            )))
        }
        _ => Ok(None),
    }
}

fn route_authorization_satisfies_policy(
    state: &ControllerState,
    auth: &RouteAuthorization,
    effective_policy: &str,
) -> bool {
    match effective_policy {
        "lean-kernel" => {
            if auth.kind != "reduction_acceptance" {
                return false;
            }
            let Some(ref acc_id) = auth.acceptance_id else {
                return false;
            };
            let Some(acc) = state.acceptances.get(acc_id) else {
                return false;
            };
            acceptance_satisfies_policy(acc, "lean-kernel")
        }
        "certificate" => {
            if auth.kind == "reduction_acceptance" {
                let Some(ref acc_id) = auth.acceptance_id else {
                    return false;
                };
                let Some(acc) = state.acceptances.get(acc_id) else {
                    return false;
                };
                acceptance_satisfies_policy(acc, "certificate")
            } else {
                // Under certificate policy, a route_review MUST explicitly bind analytical classification
                // on both the reviewed route subject and the referee review (never defaulting missing to analytical; P1-1).
                let route_class = state
                    .routes
                    .get(&auth.route_id)
                    .and_then(|r| r.get("classification"))
                    .and_then(Value::as_str)
                    .map(str::trim);
                let review_class = auth
                    .review_id
                    .as_deref()
                    .and_then(|rid| state.reviews.get(rid))
                    .and_then(|rv| {
                        rv.get("classification")
                            .or_else(|| rv.pointer("/findings/classification"))
                    })
                    .and_then(Value::as_str)
                    .map(str::trim);
                route_class == Some("analytical") && review_class == Some("analytical")
            }
        }
        _ => true,
    }
}

fn canonicalize_proof_policy(raw: &str) -> &'static str {
    match raw {
        "lean-kernel" => "lean-kernel",
        "certificate" => "certificate",
        _ => "reviewed",
    }
}

fn resolve_effective_acceptance_policy(
    state: &ControllerState,
    acc: &Value,
    incoming_policy: &str,
) -> &'static str {
    let incoming = canonicalize_proof_policy(incoming_policy);
    let local = acc
        .get("obligation_id")
        .and_then(Value::as_str)
        .map(|oid| canonicalize_proof_policy(resolve_obligation_policy(state, oid)))
        .unwrap_or("reviewed");
    let standard = acc
        .get("standard")
        .and_then(Value::as_str)
        .map(canonicalize_proof_policy)
        .unwrap_or("reviewed");
    select_stricter_proof_policy(select_stricter_proof_policy(incoming, local), standard)
}

fn extract_claim_assumption_ids(claim: &Value, context: &str) -> CoreResult<BTreeSet<String>> {
    let obj = require_obj(claim, context)?;
    let ids = normalize_string_set(obj, "assumption_ids")?;
    Ok(ids.into_iter().collect())
}

fn resolve_obligation_assumption_ids(
    state: &ControllerState,
    obligation_id: &str,
) -> CoreResult<BTreeSet<String>> {
    let ob = state.obligations.get(obligation_id).ok_or_else(|| {
        CoreError::Validation(format!(
            "dependency_assumption_invalid: unknown obligation '{obligation_id}'"
        ))
    })?;
    extract_claim_assumption_ids(&ob["claim"], &format!("obligation '{obligation_id}' claim"))
}

fn validate_assumptions_subset(
    provider_assumptions: &BTreeSet<String>,
    consumer_assumptions: &BTreeSet<String>,
    context: &str,
) -> CoreResult<()> {
    let extra: Vec<String> = provider_assumptions
        .difference(consumer_assumptions)
        .cloned()
        .collect();
    if !extra.is_empty() {
        return Err(CoreError::Validation(format!(
            "dependency_assumption_leak: {context} requires undisclosed assumptions {extra:?} absent from consuming claim context"
        )));
    }
    Ok(())
}

fn resolve_route_effective_policy(
    state: &ControllerState,
    auth: &RouteAuthorization,
    base_policy: &str,
) -> &'static str {
    let base = canonicalize_proof_policy(base_policy);
    if let Some(ref red_acc_id) = auth.acceptance_id {
        state
            .acceptances
            .get(red_acc_id)
            .map(|acc| resolve_effective_acceptance_policy(state, acc, base))
            .unwrap_or(base)
    } else {
        base
    }
}

fn route_premises_respect_assumptions(
    state: &ControllerState,
    conclusion_id: &str,
    premises: &[String],
) -> CoreResult<bool> {
    let concl_assumptions = resolve_obligation_assumption_ids(state, conclusion_id)?;
    for premise_id in premises {
        let prem_assumptions = resolve_obligation_assumption_ids(state, premise_id)?;
        if !prem_assumptions.is_subset(&concl_assumptions) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn check_controller_dep_subgraph_acyclic(
    state: &ControllerState,
    seed_policies: &BTreeMap<String, String>,
) -> CoreResult<bool> {
    fn dfs(
        state: &ControllerState,
        cur: &str,
        color: &mut BTreeMap<String, u8>,
    ) -> CoreResult<bool> {
        match color.get(cur).copied() {
            Some(1) => return Ok(false),
            Some(2) => return Ok(true),
            _ => {}
        }
        color.insert(cur.to_string(), 1);
        if let Some(acc) = state.acceptances.get(cur)
            && let Some(acc_obj) = acc.as_object()
        {
            let deps = parse_strict_dependency_ids(acc_obj, &format!("acceptance '{cur}'"))?;
            for dep in deps {
                if !dfs(state, &dep, color)? {
                    return Ok(false);
                }
            }
        }
        color.insert(cur.to_string(), 2);
        Ok(true)
    }
    let mut color: BTreeMap<String, u8> = BTreeMap::new();
    for sid in seed_policies.keys() {
        if !dfs(state, sid, &mut color)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn collect_valid_acceptance_dependencies(
    state: &ControllerState,
    seed_policies: &BTreeMap<String, String>,
    consumer_assumptions_opt: Option<&BTreeSet<String>>,
    disproved_obs: &BTreeSet<String>,
    mode: WitnessEligibilityMode,
) -> CoreResult<Option<BTreeMap<String, String>>> {
    // Carry (acceptance_id, inherited_policy) through traversal, revisiting whenever any path
    // imposes a stricter proof policy on an explicit dependency (P0-3, P0-B):
    // effective = max(inherited policy, local obligation policy, acceptance standard).
    // Also enforce acyclicity and assumption-context containment along every dependency edge (P0-2):
    // every dependency's obligation assumption_ids must be a subset of its consumer's assumption_ids.
    if !check_controller_dep_subgraph_acyclic(state, seed_policies)? {
        return Ok(None);
    }
    let mut seed_ce_obs: BTreeSet<&str> = BTreeSet::new();
    for aid in seed_policies.keys() {
        if let Some(acc) = state.acceptances.get(aid)
            && acc.get("outcome").and_then(Value::as_str) == Some("counterexample")
            && let Some(oid) = acc.get("obligation_id").and_then(Value::as_str)
        {
            seed_ce_obs.insert(oid);
        }
    }
    let mut best_policy: BTreeMap<String, &'static str> = BTreeMap::new();
    let mut queue: VecDeque<(String, &'static str)> = VecDeque::new();
    for (aid, pol) in seed_policies {
        if let Some(allowed) = consumer_assumptions_opt {
            let Some(acc) = state.acceptances.get(aid) else {
                return Ok(None);
            };
            let Some(ob_id) = acc.get("obligation_id").and_then(Value::as_str) else {
                return Ok(None);
            };
            let seed_assumptions = resolve_obligation_assumption_ids(state, ob_id)?;
            if !seed_assumptions.is_subset(allowed) {
                return Ok(None);
            }
        }
        queue.push_back((aid.clone(), canonicalize_proof_policy(pol.as_str())));
    }
    while let Some((cur, incoming_policy)) = queue.pop_front() {
        let Some(acc) = state.acceptances.get(&cur) else {
            return Ok(None);
        };
        if !is_acceptance_eligible_for_witness(state, acc, mode)? {
            return Ok(None);
        }
        let is_seed = seed_policies.contains_key(&cur);
        let outcome = acc.get("outcome").and_then(Value::as_str).unwrap_or("");
        if !is_seed && outcome != "proof" {
            return Ok(None);
        }
        let Some(ob_id) = acc.get("obligation_id").and_then(Value::as_str) else {
            return Ok(None);
        };
        // Any transitive dependency whose owning obligation is disproved/conflicted invalidates this witness (P0-C).
        if (!is_seed || outcome != "counterexample") && disproved_obs.contains(ob_id) {
            return Ok(None);
        }
        if !is_seed && seed_ce_obs.contains(ob_id) {
            return Ok(None);
        }
        let cur_assumptions = resolve_obligation_assumption_ids(state, ob_id)?;
        let acc_obj = acc.as_object().ok_or_else(|| {
            CoreError::Validation(format!(
                "proof_witness_invalid: acceptance '{cur}' must be a JSON object"
            ))
        })?;
        let deps = parse_strict_dependency_ids(acc_obj, &format!("acceptance '{cur}'"))?;
        for dep in &deps {
            if dep == &cur {
                return Ok(None);
            }
            let Some(dep_acc) = state.acceptances.get(dep) else {
                return Ok(None);
            };
            let Some(dep_ob_id) = dep_acc.get("obligation_id").and_then(Value::as_str) else {
                return Ok(None);
            };
            let dep_assumptions = resolve_obligation_assumption_ids(state, dep_ob_id)?;
            if !dep_assumptions.is_subset(&cur_assumptions) {
                return Ok(None);
            }
        }
        let effective_policy = resolve_effective_acceptance_policy(state, acc, incoming_policy);
        if let Some(&prev) = best_policy.get(&cur)
            && resolve_proof_policy_rank(prev) >= resolve_proof_policy_rank(effective_policy)
        {
            continue;
        }
        if !acceptance_satisfies_policy(acc, effective_policy) {
            return Ok(None);
        }
        best_policy.insert(cur.clone(), effective_policy);
        for dep in deps {
            queue.push_back((dep, effective_policy));
        }
    }
    Ok(Some(
        best_policy
            .into_iter()
            .map(|(k, v)| (k, v.to_string()))
            .collect(),
    ))
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct RequiredLeanSemantics {
    proposition_norm: String,
    lean_program_sha256: String,
    conclusion_semantic_digest: String,
}

struct WitnessSolverContext<'a> {
    direct_proofs: &'a BTreeMap<String, Vec<String>>,
    disproved_obs: &'a BTreeSet<String>,
    valid_routes_by_concl: &'a BTreeMap<String, Vec<(Vec<String>, RouteAuthorization)>>,
    mode: WitnessEligibilityMode,
    visiting: BTreeSet<(String, String, Option<RequiredLeanSemantics>)>,
    memo: BTreeMap<(String, String, Option<RequiredLeanSemantics>), Option<ObligationProofWitness>>,
    work_units: usize,
}

struct LeanReductionFormalBinding {
    conclusion_proposition_norm: String,
    lean_program_sha256: String,
    conclusion_semantic_digest: String,
    premise_bindings_by_ob: BTreeMap<String, RequiredLeanSemantics>,
}

fn extract_validated_lean_reduction_binding(
    state: &ControllerState,
    conclusion_ob_id: &str,
    auth: &RouteAuthorization,
) -> Option<LeanReductionFormalBinding> {
    if auth.kind != "reduction_acceptance" {
        return None;
    }
    let acc_id = auth.acceptance_id.as_deref()?;
    let acc = state.acceptances.get(acc_id)?;
    let ckpt_id = acc.get("checkpoint_id").and_then(Value::as_str)?;
    let ckpt = state.checkpoints.get(ckpt_id)?;
    let ft = resolve_expected_formal_target_for_obligation(
        state,
        conclusion_ob_id,
        Some(ckpt),
        Some(acc),
        true,
    )
    .ok()
    .flatten()?;
    let concl_prop = ft.get("proposition").and_then(Value::as_str)?;
    let premise_targets = ft.get("premise_targets").and_then(Value::as_array)?;
    let sem_val = acc.get("formal_semantics").filter(|v| !v.is_null())?;
    let sem = validate_formal_semantics_value(sem_val, None, Some(premise_targets.len())).ok()?;
    let lean_sha = sem
        .get("lean_program_sha256")
        .and_then(Value::as_str)?
        .to_string();
    let concl_sem_dig = sem
        .get("conclusion_semantic_digest")
        .and_then(Value::as_str)?
        .to_string();
    let prem_sem_digs = sem
        .get("premise_semantic_digests")
        .and_then(Value::as_array)?;
    if prem_sem_digs.len() != premise_targets.len() {
        return None;
    }
    let mut premise_bindings_by_ob = BTreeMap::new();
    for (item, prem_dig_val) in premise_targets.iter().zip(prem_sem_digs.iter()) {
        let oid = item.get("obligation_id").and_then(Value::as_str)?;
        let prop = item.get("proposition").and_then(Value::as_str)?;
        let prem_sem_dig = prem_dig_val.as_str()?;
        premise_bindings_by_ob.insert(
            oid.to_string(),
            RequiredLeanSemantics {
                proposition_norm: collapse_whitespace_str(prop),
                lean_program_sha256: lean_sha.clone(),
                conclusion_semantic_digest: prem_sem_dig.to_string(),
            },
        );
    }
    Some(LeanReductionFormalBinding {
        conclusion_proposition_norm: collapse_whitespace_str(concl_prop),
        lean_program_sha256: lean_sha,
        conclusion_semantic_digest: concl_sem_dig,
        premise_bindings_by_ob,
    })
}

fn merge_stricter_acceptance_policies(
    target: &mut BTreeMap<String, String>,
    other: &BTreeMap<String, String>,
) {
    for (aid, pol) in other {
        let entry = target.entry(aid.clone()).or_insert_with(|| pol.clone());
        let stricter = select_stricter_proof_policy(entry.as_str(), pol.as_str()).to_string();
        *entry = stricter;
    }
}

fn solve_positive_obligation_witness(
    state: &ControllerState,
    obligation_id: &str,
    required_policy: &str,
    required_lean_semantics: Option<&RequiredLeanSemantics>,
    ctx: &mut WitnessSolverContext<'_>,
) -> CoreResult<(Option<ObligationProofWitness>, bool)> {
    ctx.work_units = ctx.work_units.saturating_add(1);
    if ctx.work_units > MAX_WITNESS_WORK_UNITS {
        return Err(CoreError::Validation(format!(
            "witness_solver_resource_limit: witness reconstruction exceeded {MAX_WITNESS_WORK_UNITS} work units"
        )));
    }
    if ctx.disproved_obs.contains(obligation_id) {
        return Ok((None, false));
    }
    let local_policy = resolve_obligation_policy(state, obligation_id);
    let effective_policy = select_stricter_proof_policy(required_policy, local_policy);
    let memo_key = (
        obligation_id.to_string(),
        effective_policy.to_string(),
        required_lean_semantics.cloned(),
    );
    if let Some(cached) = ctx.memo.get(&memo_key) {
        return Ok((cached.clone(), false));
    }
    if !ctx.visiting.insert(memo_key.clone()) {
        return Ok((None, true));
    }

    let mut result: Option<ObligationProofWitness> = None;
    let mut hit_cycle = false;
    if let Some(direct_accs) = ctx.direct_proofs.get(obligation_id) {
        // Prefer acceptances with the strictest verified standard (lean-kernel > certificate > reviewed)
        // and strongest formal correspondence standing (direct > review_attested)
        // so upgrading a premise or adding formal correspondence approval is selected uniformly (P0-A, P1-2).
        let mut ordered_accs: Vec<&String> = direct_accs.iter().collect();
        ordered_accs.sort_by(|a, b| {
            let rank = |aid: &str| {
                let acc = state.acceptances.get(aid);
                let std_name = acc
                    .and_then(|v| v.get("standard"))
                    .and_then(Value::as_str)
                    .unwrap_or("reviewed");
                let corr_rank = match acc.and_then(|v| {
                    v.pointer("/formal_target/correspondence_standing")
                        .and_then(Value::as_str)
                        .or_else(|| {
                            v.get("formal_correspondence_standing")
                                .and_then(Value::as_str)
                        })
                }) {
                    Some(FORMAL_CORRESPONDENCE_DIRECT) => 2u8,
                    Some(FORMAL_CORRESPONDENCE_REVIEW_ATTESTED) => 1u8,
                    _ => 0u8,
                };
                (resolve_proof_policy_rank(std_name), corr_rank)
            };
            rank(b.as_str())
                .cmp(&rank(a.as_str()))
                .then_with(|| a.cmp(b))
        });
        for aid in ordered_accs {
            // P0-1: When discharging a Lean reduction premise, the premise acceptance's verified
            // Lean proposition AND kernel-elaborated semantic fingerprint (same Lean binary +
            // identical kernel Expr & transitive ConstantInfo closure) MUST match the reduction.
            if let Some(expected_sem) = required_lean_semantics {
                let Some(acc) = state.acceptances.get(aid) else {
                    continue;
                };
                let actual_prop = acc
                    .pointer("/formal_target/proposition")
                    .and_then(Value::as_str)
                    .map(collapse_whitespace_str);
                if actual_prop.as_deref() != Some(expected_sem.proposition_norm.as_str()) {
                    continue;
                }
                let Some(acc_sem_val) = acc.get("formal_semantics").filter(|v| !v.is_null()) else {
                    continue;
                };
                let Ok(acc_sem) = validate_formal_semantics_value(
                    acc_sem_val,
                    Some(expected_sem.lean_program_sha256.as_str()),
                    Some(0),
                ) else {
                    continue;
                };
                if acc_sem
                    .get("conclusion_semantic_digest")
                    .and_then(Value::as_str)
                    != Some(expected_sem.conclusion_semantic_digest.as_str())
                {
                    continue;
                }
            }
            let mut seed = BTreeMap::new();
            seed.insert(aid.clone(), effective_policy.to_string());
            if let Some(expanded_policies) = collect_valid_acceptance_dependencies(
                state,
                &seed,
                None,
                ctx.disproved_obs,
                ctx.mode,
            )? {
                let acceptance_ids: BTreeSet<String> = expanded_policies.keys().cloned().collect();
                result = Some(ObligationProofWitness {
                    acceptance_ids,
                    acceptance_policies: expanded_policies,
                    route_ids: BTreeSet::new(),
                    route_authorizations: BTreeMap::new(),
                });
                break;
            }
        }
    }
    if result.is_none()
        && let Some(routes) = ctx.valid_routes_by_concl.get(obligation_id)
    {
        for (premises, auth) in routes {
            // Propagate reduction acceptance standard into premises BEFORE solving them (P1-1),
            // require every premise's assumption set to stay contained in the conclusion's (P0-2),
            // and bind Lean reduction premises 1-to-1 to exact kernel semantic digests (P0-1).
            let route_effective_policy =
                resolve_route_effective_policy(state, auth, effective_policy);
            if !route_authorization_satisfies_policy(state, auth, route_effective_policy) {
                continue;
            }
            if !route_premises_respect_assumptions(state, obligation_id, premises)? {
                continue;
            }
            let lean_binding =
                if route_effective_policy == "lean-kernel" || required_lean_semantics.is_some() {
                    let Some(binding) =
                        extract_validated_lean_reduction_binding(state, obligation_id, auth)
                    else {
                        continue;
                    };
                    if let Some(expected_sem) = required_lean_semantics
                        && (binding.conclusion_proposition_norm != expected_sem.proposition_norm
                            || binding.lean_program_sha256 != expected_sem.lean_program_sha256
                            || binding.conclusion_semantic_digest
                                != expected_sem.conclusion_semantic_digest)
                    {
                        continue;
                    }
                    Some(binding)
                } else {
                    None
                };
            let mut combined_policies: BTreeMap<String, String> = BTreeMap::new();
            let mut combined_routes = BTreeSet::new();
            let mut combined_auths = BTreeMap::new();
            let mut all_ok = true;
            for p in premises {
                let prem_req_sem = if let Some(ref lb) = lean_binding {
                    let Some(req_sem) = lb.premise_bindings_by_ob.get(p) else {
                        all_ok = false;
                        break;
                    };
                    Some(req_sem)
                } else {
                    None
                };
                let (pw_opt, sub_cycle) = solve_positive_obligation_witness(
                    state,
                    p,
                    route_effective_policy,
                    prem_req_sem,
                    ctx,
                )?;
                if sub_cycle {
                    hit_cycle = true;
                }
                match pw_opt {
                    Some(pw) if !pw.acceptance_ids.is_empty() => {
                        merge_stricter_acceptance_policies(
                            &mut combined_policies,
                            &pw.acceptance_policies,
                        );
                        combined_routes.extend(pw.route_ids);
                        combined_auths.extend(pw.route_authorizations);
                    }
                    _ => {
                        all_ok = false;
                        break;
                    }
                }
            }
            if all_ok {
                if let Some(ref red_acc) = auth.acceptance_id {
                    let entry = combined_policies
                        .entry(red_acc.clone())
                        .or_insert_with(|| route_effective_policy.to_string());
                    *entry = select_stricter_proof_policy(entry.as_str(), route_effective_policy)
                        .to_string();
                }
                if let Some(expanded_policies) = collect_valid_acceptance_dependencies(
                    state,
                    &combined_policies,
                    None,
                    ctx.disproved_obs,
                    ctx.mode,
                )? && !expanded_policies.is_empty()
                {
                    let acceptance_ids: BTreeSet<String> =
                        expanded_policies.keys().cloned().collect();
                    combined_routes.insert(auth.route_id.clone());
                    combined_auths.insert(auth.route_id.clone(), auth.clone());
                    result = Some(ObligationProofWitness {
                        acceptance_ids,
                        acceptance_policies: expanded_policies,
                        route_ids: combined_routes,
                        route_authorizations: combined_auths,
                    });
                    break;
                }
            }
        }
    }

    ctx.visiting.remove(&memo_key);
    if result.is_some() || !hit_cycle {
        ctx.memo.insert(memo_key, result.clone());
    }
    Ok((result, hit_cycle))
}

fn compute_obligation_witnesses_with_mode(
    state: &ControllerState,
    mode: WitnessEligibilityMode,
) -> CoreResult<ObligationWitnessTable> {
    let mut direct_proofs: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut direct_disproofs: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (aid, acc) in &state.acceptances {
        if acc.get("status").and_then(Value::as_str) != Some("accepted") {
            continue;
        }
        let Some(oid) = acc.get("obligation_id").and_then(Value::as_str) else {
            continue;
        };
        let ckpt_kind = acc
            .get("checkpoint_id")
            .and_then(Value::as_str)
            .and_then(|cid| state.checkpoints.get(cid))
            .and_then(|c| c.get("kind"))
            .and_then(Value::as_str);
        // P0-2: Only witness-eligible acceptances with settled correspondence standing may
        // populate direct_proofs or direct_disproofs.
        if !is_acceptance_eligible_for_witness(state, acc, mode)? {
            continue;
        }
        match (acc.get("outcome").and_then(Value::as_str), ckpt_kind) {
            (Some("proof"), Some("proof")) => {
                direct_proofs
                    .entry(oid.to_string())
                    .or_default()
                    .push(aid.clone());
            }
            (Some("counterexample"), Some("proof")) => {
                let local_policy = resolve_obligation_policy(state, oid);
                if acceptance_satisfies_policy(acc, local_policy) {
                    direct_disproofs
                        .entry(oid.to_string())
                        .or_default()
                        .push(aid.clone());
                }
            }
            _ => {}
        }
    }
    let mut valid_routes_by_concl: BTreeMap<String, Vec<(Vec<String>, RouteAuthorization)>> =
        BTreeMap::new();
    for (rid, route) in &state.routes {
        if let Some((concl, premises, auth)) =
            validate_established_route_authorization(state, rid, route, mode)?
        {
            valid_routes_by_concl
                .entry(concl)
                .or_default()
                .push((premises, auth));
        }
    }

    // P0-1: Compute canonical well-founded 3-valued disproof bounds `(L*, U*)` via monotone
    // Van Gelder alternating fixpoint. Unstratified negative cycles `(U* \ L*)` are
    // conservatively classified as conflicted so neither proofs nor counterexamples can
    // resolve them, and the outcome never depends on graph size or obligation ordering.
    let all_obs: BTreeSet<String> = state.obligations.keys().cloned().collect();
    let bounds = compute_well_founded_disproof_bounds(&all_obs, |excluded| {
        let mut next_disproved: BTreeSet<String> = BTreeSet::new();
        for (oid, acc_ids) in &direct_disproofs {
            let local_policy = resolve_obligation_policy(state, oid);
            let mut has_valid_ce = false;
            for aid in acc_ids {
                let Some(acc) = state.acceptances.get(aid) else {
                    continue;
                };
                let eff_pol = resolve_effective_acceptance_policy(state, acc, local_policy);
                let mut seed = BTreeMap::new();
                seed.insert(aid.clone(), eff_pol.to_string());
                if collect_valid_acceptance_dependencies(state, &seed, None, excluded, mode)?
                    .is_some()
                {
                    has_valid_ce = true;
                    break;
                }
            }
            if has_valid_ce {
                next_disproved.insert(oid.clone());
            }
        }
        Ok(next_disproved)
    })?;

    let mut conflicted_obs: BTreeSet<String> = bounds
        .possibly_disproved
        .difference(&bounds.definitely_disproved)
        .cloned()
        .collect();
    for oid in &bounds.definitely_disproved {
        let local_policy = resolve_obligation_policy(state, oid);
        let mut dep_excluded = bounds.definitely_disproved.clone();
        dep_excluded.remove(oid);
        let mut check_ctx = WitnessSolverContext {
            direct_proofs: &direct_proofs,
            disproved_obs: &dep_excluded,
            valid_routes_by_concl: &valid_routes_by_concl,
            mode,
            visiting: BTreeSet::new(),
            memo: BTreeMap::new(),
            work_units: 0,
        };
        let (pos_opt, _) =
            solve_positive_obligation_witness(state, oid, local_policy, None, &mut check_ctx)?;
        if pos_opt.is_some() {
            conflicted_obs.insert(oid.clone());
        }
    }
    let disproved_obs: BTreeSet<String> = bounds
        .definitely_disproved
        .difference(&conflicted_obs)
        .cloned()
        .collect();
    let excluded_positive_obs = bounds.possibly_disproved;

    let mut solver_ctx = WitnessSolverContext {
        direct_proofs: &direct_proofs,
        disproved_obs: &excluded_positive_obs,
        valid_routes_by_concl: &valid_routes_by_concl,
        mode,
        visiting: BTreeSet::new(),
        memo: BTreeMap::new(),
        work_units: 0,
    };
    let mut proved_witnesses = BTreeMap::new();
    for oid in state.obligations.keys() {
        let local_policy = resolve_obligation_policy(state, oid);
        let (w_opt, _) =
            solve_positive_obligation_witness(state, oid, local_policy, None, &mut solver_ctx)?;
        if let Some(w) = w_opt {
            proved_witnesses.insert(oid.clone(), w);
        }
    }

    let mut raw_proved_obs: BTreeSet<String> = proved_witnesses.keys().cloned().collect();
    raw_proved_obs.extend(conflicted_obs.iter().cloned());

    Ok(ObligationWitnessTable {
        proved_witnesses,
        raw_proved_obs,
        disproved_obs,
        conflicted_obs,
        excluded_positive_obs,
    })
}

fn compute_obligation_witnesses_v2(state: &ControllerState) -> CoreResult<ObligationWitnessTable> {
    compute_obligation_witnesses_with_mode(state, WitnessEligibilityMode::StrictV2)
}

fn compute_root_proof_witness_with_mode(
    state: &ControllerState,
    mode: WitnessEligibilityMode,
) -> CoreResult<Option<RootProofWitness>> {
    let table = compute_obligation_witnesses_with_mode(state, mode)?;
    let root_id = "obligation-000001";
    if table.conflicted_obs.contains(root_id) {
        return Err(CoreError::Validation(
            "evidence_conflict: root obligation has both accepted proof and counterexample".into(),
        ));
    }
    if let Some(w) = table.proved_witnesses.get(root_id) {
        if w.acceptance_ids.is_empty() {
            return Err(CoreError::Validation(
                "proof_witness_empty: root obligation proof lacks supporting acceptances".into(),
            ));
        }
        return Ok(Some(RootProofWitness {
            outcome: "proof",
            acceptance_ids: w.acceptance_ids.iter().cloned().collect(),
            acceptance_policies: w.acceptance_policies.clone(),
            route_ids: w.route_ids.iter().cloned().collect(),
            route_authorizations: w.route_authorizations.values().cloned().collect(),
        }));
    }
    if table.disproved_obs.contains(root_id) {
        let root_policy = resolve_obligation_policy(state, root_id);
        let dep_excluded = &table.excluded_positive_obs;
        // P1-1: Evaluate each candidate root counterexample acceptance independently (strictest
        // standard first, then deterministic ID order) so one dependency-invalid counterexample
        // never suppresses an independent valid counterexample.
        let mut candidates: Vec<(u8, String, &Value)> = Vec::new();
        for (aid, acc) in &state.acceptances {
            let ckpt_kind = acc
                .get("checkpoint_id")
                .and_then(Value::as_str)
                .and_then(|cid| state.checkpoints.get(cid))
                .and_then(|c| c.get("kind"))
                .and_then(Value::as_str);
            if acc.get("obligation_id").and_then(Value::as_str) == Some(root_id)
                && acc.get("outcome").and_then(Value::as_str) == Some("counterexample")
                && ckpt_kind == Some("proof")
                && is_acceptance_eligible_for_witness(state, acc, mode)?
                && acceptance_satisfies_policy(acc, root_policy)
            {
                let rank = match acc.get("standard").and_then(Value::as_str) {
                    Some("lean-kernel") => 0,
                    Some("certificate") => 1,
                    _ => 2,
                };
                candidates.push((rank, aid.clone(), acc));
            }
        }
        candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        for (_, aid, acc) in candidates {
            let eff_pol = resolve_effective_acceptance_policy(state, acc, root_policy);
            let mut seed_policies = BTreeMap::new();
            seed_policies.insert(aid, eff_pol.to_string());
            if let Some(expanded_policies) = collect_valid_acceptance_dependencies(
                state,
                &seed_policies,
                None,
                dep_excluded,
                mode,
            )? {
                return Ok(Some(RootProofWitness {
                    outcome: "counterexample",
                    acceptance_ids: expanded_policies.keys().cloned().collect(),
                    acceptance_policies: expanded_policies,
                    route_ids: Vec::new(),
                    route_authorizations: Vec::new(),
                }));
            }
        }
        return Ok(None);
    }
    Ok(None)
}

fn compute_root_proof_witness_v2(state: &ControllerState) -> CoreResult<Option<RootProofWitness>> {
    compute_root_proof_witness_with_mode(state, WitnessEligibilityMode::StrictV2)
}

fn compute_acceptance_witness_eligibility(
    state: &ControllerState,
    acc_id: &str,
    acc: &Value,
    table: &ObligationWitnessTable,
    mode: WitnessEligibilityMode,
) -> CoreResult<bool> {
    if acc.get("status").and_then(Value::as_str) != Some("accepted") {
        return Ok(false);
    }
    if !is_acceptance_eligible_for_witness(state, acc, mode)? {
        return Ok(false);
    }
    let Some(ob_id) = acc.get("obligation_id").and_then(Value::as_str) else {
        return Ok(false);
    };
    let Some(outcome) = acc.get("outcome").and_then(Value::as_str) else {
        return Ok(false);
    };
    if table.conflicted_obs.contains(ob_id) {
        return Ok(false);
    }
    if outcome == "proof" && table.disproved_obs.contains(ob_id) {
        return Ok(false);
    }
    if matches!(outcome, "proof" | "counterexample" | "reduction") {
        let standard = acc
            .get("standard")
            .and_then(Value::as_str)
            .unwrap_or("reviewed");
        let effective_seed =
            select_stricter_proof_policy(resolve_obligation_policy(state, ob_id), standard);
        let mut seed = BTreeMap::new();
        seed.insert(acc_id.to_string(), effective_seed.to_string());
        return Ok(collect_valid_acceptance_dependencies(
            state,
            &seed,
            None,
            &table.excluded_positive_obs,
            mode,
        )?
        .is_some());
    }
    Ok(true)
}

fn validate_active_closure_witness(
    state: &ControllerState,
    closure: &Value,
) -> CoreResult<RootProofWitness> {
    // Single authoritative active-closure validator shared by deliver-closure,
    // deliver-attempt, audit, and closure invalidation (P0-2).
    let expected_outcome = if state.proof_status == "proved" {
        "proof"
    } else if state.proof_status == "disproved" {
        "counterexample"
    } else {
        return Err(CoreError::Validation(
            "closure_reclosure_required: active closure requires proved/disproved proof_status"
                .into(),
        ));
    };
    let mut recorded_ids = BTreeSet::new();
    let raw_arr = closure
        .pointer("/support_graph/acceptance_ids")
        .or_else(|| closure.get("acceptance_ids"))
        .and_then(Value::as_array);
    if let Some(arr) = raw_arr {
        for item in arr {
            let aid = item
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    CoreError::Validation(
                        "closure_support_invalid: closure acceptance_ids entries must be non-empty strings".into(),
                    )
                })?;
            if !state.acceptances.contains_key(aid) {
                return Err(CoreError::Validation(format!(
                    "closure_support_invalid: closure references unknown acceptance '{aid}'"
                )));
            }
            recorded_ids.insert(aid.to_string());
        }
    }
    if recorded_ids.is_empty() {
        return Err(CoreError::Validation(
            "closure_reclosure_required: closure omitted or recorded empty acceptance_ids; re-close under v2".into(),
        ));
    }
    let mode = resolve_closure_witness_mode(state);
    let table = compute_obligation_witnesses_with_mode(state, mode)?;
    let witness = compute_root_proof_witness_with_mode(state, mode)?.ok_or_else(|| {
        CoreError::Validation(
            "closure_reclosure_required: active closure lacks a reconstructible policy-valid proof witness; re-close under v2".into(),
        )
    })?;
    if witness.outcome != expected_outcome {
        return Err(CoreError::Validation(format!(
            "closure_reclosure_required: reconstructed witness outcome '{}' disagrees with proof_status '{}'",
            witness.outcome, state.proof_status
        )));
    }
    let witness_set: BTreeSet<String> = witness.acceptance_ids.iter().cloned().collect();
    if witness_set.is_empty() {
        return Err(CoreError::Validation(
            "closure_reclosure_required: active closure proof witness is empty; re-close under v2"
                .into(),
        ));
    }
    if recorded_ids != witness_set {
        return Err(CoreError::Validation(format!(
            "closure_witness_mismatch: closure acceptance_ids {recorded_ids:?} diverge from reconstructed proof witness {witness_set:?}"
        )));
    }
    let has_conflicted_ob = witness_set.iter().any(|aid| {
        state
            .acceptances
            .get(aid)
            .and_then(|a| a.get("obligation_id"))
            .and_then(Value::as_str)
            .is_some_and(|oid| {
                table.conflicted_obs.contains(oid)
                    || (expected_outcome == "proof" && table.disproved_obs.contains(oid))
            })
    });
    if has_conflicted_ob {
        return Err(CoreError::Validation(
            "closure_witness_invalid: active closure relies on a conflicted or disproved obligation"
                .into(),
        ));
    }
    if let Some(orig_auths_val) = closure.pointer("/support_graph/route_authorizations") {
        let orig_auths = serde_json::from_value::<Vec<RouteAuthorization>>(orig_auths_val.clone())
            .map_err(|e| {
                CoreError::Validation(format!(
                    "closure_witness_invalid: malformed support_graph.route_authorizations: {e}"
                ))
            })?;
        let mut live_by_route: BTreeMap<&str, &RouteAuthorization> = BTreeMap::new();
        for auth in &witness.route_authorizations {
            live_by_route.insert(auth.route_id.as_str(), auth);
        }
        if orig_auths.len() != live_by_route.len() {
            return Err(CoreError::Validation(
                "closure_witness_invalid: active closure route_authorizations count diverges from live proof witness".into(),
            ));
        }
        for orig in &orig_auths {
            if live_by_route.get(orig.route_id.as_str()) != Some(&orig) {
                return Err(CoreError::Validation(format!(
                    "closure_witness_invalid: active closure authorization for route '{}' diverges from live proof witness",
                    orig.route_id
                )));
            }
        }
    }
    Ok(witness)
}

fn check_active_closure_authorization_unchanged(state: &ControllerState, cls: &Value) -> bool {
    validate_active_closure_witness(state, cls).is_ok()
}

fn invalidate_active_closure_if_authorization_changed(
    state: &mut ControllerState,
    policy_version: u64,
) {
    if policy_version >= SEARCH_EVENT_POLICY_VERSION_V2
        && matches!(state.proof_status.as_str(), "proved" | "disproved")
        && let Some(ref cls) = state.closure
        && !check_active_closure_authorization_unchanged(state, cls)
    {
        state.proof_status = "invalidated".into();
        if !matches!(state.execution_status.as_str(), "paused" | "ended") {
            state.execution_status = "needs_replan".into();
        }
    }
}

fn compute_proved_obligations_legacy_v1(state: &ControllerState) -> BTreeSet<String> {
    let mut proved_obs = BTreeSet::new();
    for acc in state.acceptances.values() {
        if acc.get("status").and_then(Value::as_str) == Some("accepted")
            && matches!(
                acc.get("outcome").and_then(Value::as_str),
                Some("proof" | "counterexample")
            )
            && let Some(oid) = acc.get("obligation_id").and_then(Value::as_str)
        {
            proved_obs.insert(oid.to_string());
        }
    }
    let mut changed = true;
    while changed {
        changed = false;
        for route in state.routes.values() {
            if route.get("status").and_then(Value::as_str) == Some("abandoned") {
                continue;
            }
            let Some(concl) = route.get("conclusion").and_then(Value::as_str) else {
                continue;
            };
            let premises_ok = route
                .get("premises")
                .and_then(Value::as_array)
                .is_some_and(|ps| {
                    !ps.is_empty()
                        && ps
                            .iter()
                            .filter_map(Value::as_str)
                            .all(|p| proved_obs.contains(p))
                });
            if premises_ok && proved_obs.insert(concl.to_string()) {
                changed = true;
            }
        }
    }
    proved_obs
}

fn refresh_obligation_statuses_with_policy(state: &mut ControllerState, policy_version: u64) {
    if policy_version < SEARCH_EVENT_POLICY_VERSION_V2 {
        let proved_obs = compute_proved_obligations_legacy_v1(state);
        for (oid, ob) in &mut state.obligations {
            if let Some(m) = ob.as_object_mut() {
                m.insert(
                    "status".into(),
                    Value::String(
                        if proved_obs.contains(oid) {
                            "accepted"
                        } else {
                            "open"
                        }
                        .into(),
                    ),
                );
                m.remove("outcome");
            }
        }
        return;
    }
    if let Ok(table) = compute_obligation_witnesses_v2(state) {
        for (oid, ob) in &mut state.obligations {
            let (status, outcome_opt) = if table.conflicted_obs.contains(oid) {
                ("conflicted", Some("conflict"))
            } else if table.proved_witnesses.contains_key(oid) || table.raw_proved_obs.contains(oid)
            {
                ("accepted", Some("proof"))
            } else if table.disproved_obs.contains(oid) {
                ("disproved", Some("counterexample"))
            } else {
                ("open", None)
            };
            if let Some(m) = ob.as_object_mut() {
                m.insert("status".into(), Value::String(status.into()));
                if let Some(out) = outcome_opt {
                    m.insert("outcome".into(), Value::String(out.into()));
                } else {
                    m.remove("outcome");
                }
            }
        }
    }
}

fn compute_root_support_with_policy(
    state: &ControllerState,
    policy_version: u64,
) -> CoreResult<Option<&'static str>> {
    if policy_version >= SEARCH_EVENT_POLICY_VERSION_V2 {
        return Ok(compute_root_proof_witness_v2(state)?.map(|w| w.outcome));
    }
    let proved_obs = compute_proved_obligations_legacy_v1(state);
    let has_direct_proof = state.acceptances.values().any(|a| {
        a.get("status").and_then(Value::as_str) == Some("accepted")
            && a.get("obligation_id").and_then(Value::as_str) == Some("obligation-000001")
            && a.get("outcome").and_then(Value::as_str) == Some("proof")
    });
    let has_route_proof = state.routes.values().any(|r| {
        r.get("status").and_then(Value::as_str) != Some("abandoned")
            && r.get("conclusion").and_then(Value::as_str) == Some("obligation-000001")
            && r.get("premises")
                .and_then(Value::as_array)
                .is_some_and(|ps| {
                    !ps.is_empty()
                        && ps
                            .iter()
                            .filter_map(Value::as_str)
                            .all(|pid| proved_obs.contains(pid))
                })
    });
    let has_proof = has_direct_proof || has_route_proof;
    let has_counter = state.acceptances.values().any(|a| {
        a.get("status").and_then(Value::as_str) == Some("accepted")
            && a.get("obligation_id").and_then(Value::as_str) == Some("obligation-000001")
            && a.get("outcome").and_then(Value::as_str) == Some("counterexample")
    });
    match (has_proof, has_counter) {
        (true, true) => Err(CoreError::Validation(
            "evidence_conflict: root obligation has both accepted proof and counterexample".into(),
        )),
        (true, false) => Ok(Some("proof")),
        (false, true) => Ok(Some("counterexample")),
        (false, false) => Ok(None),
    }
}

fn invalidate_acceptances_and_closure(
    state: &mut ControllerState,
    seed_acceptance_ids: Vec<String>,
    invalidated_status: &str,
    policy_version: u64,
) -> Vec<String> {
    let mut to_invalidate = BTreeSet::new();
    let mut queue: VecDeque<String> = seed_acceptance_ids.into_iter().collect();
    while let Some(cur) = queue.pop_front() {
        if !to_invalidate.insert(cur.clone()) {
            continue;
        }
        for (aid, acc) in &state.acceptances {
            if acc
                .get("dependency_ids")
                .and_then(Value::as_array)
                .is_some_and(|ds| ds.iter().any(|d| d.as_str() == Some(cur.as_str())))
            {
                queue.push_back(aid.clone());
            }
        }
    }
    for aid in &to_invalidate {
        if let Some(am) = state
            .acceptances
            .get_mut(aid)
            .and_then(Value::as_object_mut)
        {
            am.insert("status".into(), Value::String(invalidated_status.into()));
        }
    }
    // Demote ONLY routes whose ACTIVE establishment is an invalidated/superseded reduction acceptance (P0-4, P1-D).
    let mut demoted_routes = BTreeSet::new();
    if policy_version >= SEARCH_EVENT_POLICY_VERSION_V2 {
        for (rid, route) in &mut state.routes {
            let est_acc = if let Some(est) = route.get("establishment") {
                if est.get("kind").and_then(Value::as_str) == Some("reduction_acceptance") {
                    est.get("acceptance_id").and_then(Value::as_str)
                } else {
                    None
                }
            } else {
                route.get("acceptance_id").and_then(Value::as_str)
            };
            if let Some(aid) = est_acc
                && to_invalidate.contains(aid)
                && let Some(rm) = route.as_object_mut()
            {
                rm.insert("status".into(), Value::String(invalidated_status.into()));
                rm.remove("establishment");
                rm.remove("acceptance_id");
                rm.remove("review_id");
                demoted_routes.insert(rid.clone());
            }
        }
    }
    refresh_obligation_statuses_with_policy(state, policy_version);
    if matches!(state.proof_status.as_str(), "proved" | "disproved")
        && let Some(ref cls) = state.closure
    {
        let cls_uses_acc = cls
            .get("acceptance_ids")
            .and_then(Value::as_array)
            .is_some_and(|ids| {
                ids.iter()
                    .filter_map(Value::as_str)
                    .any(|id| to_invalidate.contains(id))
            })
            || cls
                .pointer("/support_graph/acceptance_ids")
                .and_then(Value::as_array)
                .is_some_and(|ids| {
                    ids.iter()
                        .filter_map(Value::as_str)
                        .any(|id| to_invalidate.contains(id))
                });
        let cls_uses_route = !demoted_routes.is_empty()
            && cls
                .pointer("/support_graph/route_ids")
                .and_then(Value::as_array)
                .is_some_and(|rids| {
                    rids.iter()
                        .filter_map(Value::as_str)
                        .any(|rid| demoted_routes.contains(rid))
                });
        if cls_uses_acc || cls_uses_route {
            state.proof_status = "invalidated".into();
            if !matches!(state.execution_status.as_str(), "paused" | "ended") {
                state.execution_status = "needs_replan".into();
            }
        }
    }
    to_invalidate.into_iter().collect()
}

fn check_route_dag_acyclic(
    routes: &BTreeMap<String, Value>,
    conclusion: &str,
    premises: &[String],
) -> CoreResult<()> {
    let mut adj: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for r in routes.values() {
        if let (Some(c), Some(ps)) = (
            r.get("conclusion").and_then(Value::as_str),
            r.get("premises").and_then(Value::as_array),
        ) {
            adj.entry(c)
                .or_default()
                .extend(ps.iter().filter_map(Value::as_str));
        }
    }
    adj.entry(conclusion)
        .or_default()
        .extend(premises.iter().map(String::as_str));

    let mut queue = VecDeque::new();
    let mut visited = BTreeSet::new();
    for p in premises {
        queue.push_back(p.as_str());
    }
    while let Some(cur) = queue.pop_front() {
        if cur == conclusion {
            return Err(CoreError::Validation(
                "dependency_cycle: adding route creates a cycle in the obligation graph".into(),
            ));
        }
        if visited.insert(cur)
            && let Some(nexts) = adj.get(cur)
        {
            for n in nexts {
                queue.push_back(n);
            }
        }
    }
    Ok(())
}

fn apply_operation(
    state: &mut ControllerState,
    command: &str,
    target: Option<&str>,
    spec: &Value,
    admission: Option<&Value>,
    policy_version: u64,
) -> CoreResult<Value> {
    if compute_canonical_digest(&state.contract)? != state.contract_digest {
        return Err(CoreError::Validation(
            "contract_changed: frozen objective contract digest mismatch".into(),
        ));
    }
    match command {
        "init" => {
            // Verify document contract matches canonical initialization event spec (P1-E).
            if compute_canonical_digest(spec)? != state.contract_digest {
                return Err(CoreError::Validation(
                    "tree_contract_mismatch: tree document contract disagrees with init event spec"
                        .into(),
                ));
            }
            Ok(json!({
                "objective_id": state.objective_id,
                "contract_digest": state.contract_digest,
                "root_obligation": "obligation-000001",
            }))
        }
        "focus" => {
            let obj = require_obj(spec, "focus spec")?;
            let sid = require_str(obj, "session_id")?;
            let (host, rest) = sid.split_once(':').ok_or_else(|| {
                CoreError::Validation("session_id must use '<host>:<id>' format".into())
            })?;
            if !DISCOVERY_HOSTS.contains(&host) || rest.trim().is_empty() {
                return Err(CoreError::Validation(format!(
                    "unsupported session host '{host}' (expected codex, claude, or antigravity)"
                )));
            }
            let _ = require_str(obj, "focus_request_id")?;
            state.focus = "focused".into();
            Ok(json!({"focus": state.focus, "session_id": sid}))
        }
        "pause" => {
            let reason = spec
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("operator pause");
            state.execution_status = "paused".into();
            Ok(json!({"execution_status": "paused", "reason": reason}))
        }
        "resume" => {
            if state.execution_status == "ended" {
                return Err(CoreError::Validation(
                    "cannot resume a terminally ended objective".into(),
                ));
            }
            state.nonprogress_replans = 0;
            state.stop_count = 0;
            state.execution_status = "needs_replan".into();
            Ok(json!({"execution_status": "needs_replan"}))
        }
        "hook-stop" => {
            let is_stop_hook_active = spec
                .get("stop_hook_active")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            if matches!(state.execution_status.as_str(), "ended" | "resolved") {
                return Ok(json!({
                    "decision": {"kind": "allow", "reason": ""},
                    "stop_count": state.stop_count,
                }));
            }
            if state.execution_status == "paused" {
                if state.stop_count >= MAX_STOP_COUNT && !is_stop_hook_active {
                    state.stop_count = 0;
                    state.execution_status = "needs_replan".into();
                } else {
                    return Ok(json!({
                        "decision": {"kind": "allow", "reason": ""},
                        "stop_count": state.stop_count,
                    }));
                }
            }
            let next = compute_next_action(state);
            let next_action = next
                .get("action")
                .and_then(Value::as_str)
                .unwrap_or("replan");
            if matches!(next_action, "ended" | "resolved") {
                return Ok(json!({
                    "decision": {"kind": "allow", "reason": ""},
                    "stop_count": state.stop_count,
                }));
            }
            state.stop_count += 1;
            if state.stop_count >= MAX_STOP_COUNT {
                state.execution_status = "paused".into();
                return Ok(json!({
                    "decision": {
                        "kind": "summary_then_stop",
                        "reason": format!(
                            "Objective '{}' reached the {MAX_STOP_COUNT}-stop limit and paused. Summarize current progress once and stop.",
                            state.objective_id
                        ),
                    },
                    "stop_count": state.stop_count,
                }));
            }
            Ok(json!({
                "decision": {
                    "kind": "continue",
                    "reason": format!(
                        "Objective '{}' stop {}/{MAX_STOP_COUNT}: next action is '{next_action}'. Continue the math-solver search or pause explicitly via `exactory math search pause`.",
                        state.objective_id, state.stop_count
                    ),
                },
                "stop_count": state.stop_count,
            }))
        }
        "replan" => {
            let made_progress = spec
                .get("made_progress")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if made_progress {
                state.nonprogress_replans = 0;
                state.execution_status = "needs_replan".into();
            } else {
                state.nonprogress_replans = state.nonprogress_replans.saturating_add(1);
                if state.nonprogress_replans >= MAX_NONPROGRESS_REPLANS {
                    state.execution_status = "paused".into();
                }
            }
            Ok(json!({
                "nonprogress_replans": state.nonprogress_replans,
                "execution_status": state.execution_status,
            }))
        }
        "side-interval" => {
            let obj = require_obj(spec, "side-interval spec")?;
            let max_moves = obj
                .get("max_moves")
                .and_then(Value::as_u64)
                .filter(|m| (1..=24).contains(m))
                .ok_or_else(|| {
                    CoreError::Validation("side-interval max_moves must be in 1..=24".into())
                })?;
            let info = json!({"target": target, "max_moves": max_moves});
            state.side_interval = Some(info.clone());
            Ok(info)
        }
        "set-aside" => {
            let obj = require_obj(spec, "set-aside spec")?;
            let instr = require_str(obj, "instruction")?;
            if instr.len() > MAX_INSTRUCTION_BYTES {
                return Err(CoreError::Validation(
                    "instruction exceeds 64 KiB UTF-8 cap".into(),
                ));
            }
            let disp = json!({"kind": "result_set_aside", "target": target, "instruction": instr});
            state.dispositions.push(disp.clone());
            Ok(disp)
        }
        "end-objective" => {
            let obj = require_obj(spec, "end-objective spec")?;
            let instr = require_str(obj, "instruction")?;
            if instr.len() > MAX_INSTRUCTION_BYTES {
                return Err(CoreError::Validation(
                    "instruction exceeds 64 KiB UTF-8 cap".into(),
                ));
            }
            let disp = json!({"kind": "objective_ended", "instruction": instr});
            state.dispositions.push(disp.clone());
            state.execution_status = "ended".into();
            Ok(json!({"execution_status": "ended"}))
        }
        "propose" => {
            let obj = require_obj(spec, "proposal spec")?;
            if obj.get("schema_version").and_then(Value::as_u64) != Some(3) {
                return Err(CoreError::Validation(
                    "proposal.schema_version must equal 3".into(),
                ));
            }
            let method = require_str(obj, "method")?;
            let category = require_enum(obj, "category", CATEGORIES)?;
            let _rel = require_enum(obj, "relationship", RELATIONSHIPS)?;
            let slug = require_str(obj, "slug")?;
            validate_slug(slug)?;
            let claim = obj
                .get("claim")
                .ok_or_else(|| CoreError::Validation("proposal missing 'claim'".into()))?;
            let cid = compute_claim_identity(claim)?;

            let limits = require_obj(
                obj.get("limits")
                    .ok_or_else(|| CoreError::Validation("proposal missing 'limits'".into()))?,
                "proposal.limits",
            )?;
            let max_moves = limits.get("max_moves").and_then(Value::as_u64).unwrap_or(0);
            let max_runs = limits.get("max_runs").and_then(Value::as_u64).unwrap_or(0);
            let workers = limits.get("workers").and_then(Value::as_u64).unwrap_or(0);
            let timeout_s = limits
                .get("timeout_seconds")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let cap_workers = state.contract["resource_policy"]["max_workers"]
                .as_u64()
                .unwrap_or(1);
            if !(1..=24).contains(&max_moves)
                || max_runs < 1
                || timeout_s < 1
                || workers < 1
                || workers > cap_workers
            {
                return Err(CoreError::Validation(
                    "proposal limits out of bounds (max_moves 1..=24, max_runs >= 1, timeout >= 1, workers within resource_policy.max_workers)".into(),
                ));
            }

            let studies = require_obj(
                obj.get("studies")
                    .ok_or_else(|| CoreError::Validation("proposal missing 'studies'".into()))?,
                "proposal.studies",
            )?;
            let _ = require_str(studies, "problem")?;
            let _ = require_str(studies, "novelty")?;
            let has_method_study = studies
                .get("strategies")
                .and_then(Value::as_array)
                .is_some_and(|arr| {
                    arr.iter()
                        .any(|s| s.get("method").and_then(Value::as_str) == Some(method))
                });
            if !has_method_study {
                return Err(CoreError::Validation(format!(
                    "proposal.studies.strategies must include method '{method}'"
                )));
            }

            // Deduplicate obligation by claim_identity.
            let obligation_id = if let Some((existing_id, _)) =
                state.obligations.iter().find(|(_, ob)| {
                    ob.get("claim")
                        .and_then(|c| compute_claim_identity(c).ok())
                        .is_some_and(|d| d == cid)
                }) {
                existing_id.clone()
            } else {
                let new_id = alloc_id(state, "obligation");
                state.obligations.insert(
                    new_id.clone(),
                    json!({"id": new_id, "status": "open", "claim": claim}),
                );
                new_id
            };

            let mut created_route_id: Option<String> = None;
            if let Some(route_spec) = obj.get("route").and_then(Value::as_object) {
                let concl = require_str(route_spec, "conclusion")?;
                let premises: Vec<String> = if policy_version < SEARCH_EVENT_POLICY_VERSION_V2 {
                    // Exact 0.95.0 (2a9b4dd3) legacy decoding: absent premises default to empty, non-strings skipped (P1-G).
                    route_spec
                        .get("premises")
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(Value::as_str)
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default()
                } else {
                    let raw_premises = route_spec
                        .get("premises")
                        .and_then(Value::as_array)
                        .ok_or_else(|| {
                            CoreError::Validation(
                                "route_invalid: route.premises must be a non-empty array of obligation IDs".into(),
                            )
                        })?;
                    let mut parsed_premises = Vec::with_capacity(raw_premises.len());
                    let mut seen_premises = BTreeSet::new();
                    for item in raw_premises {
                        let pid = item
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .ok_or_else(|| {
                                CoreError::Validation(
                                    "route_invalid: route.premises entries must be non-empty strings"
                                        .into(),
                                )
                            })?;
                        if pid == concl {
                            return Err(CoreError::Validation(format!(
                                "route_invalid: route conclusion '{concl}' cannot list itself as a premise"
                            )));
                        }
                        if !state.obligations.contains_key(pid) {
                            return Err(CoreError::Validation(format!(
                                "route_invalid: unknown premise obligation '{pid}'"
                            )));
                        }
                        if !seen_premises.insert(pid.to_string()) {
                            return Err(CoreError::Validation(format!(
                                "route_invalid: duplicate premise obligation '{pid}'"
                            )));
                        }
                        parsed_premises.push(pid.to_string());
                    }
                    if !state.obligations.contains_key(concl) {
                        return Err(CoreError::Validation(format!(
                            "route_invalid: unknown conclusion obligation '{concl}'"
                        )));
                    }
                    if parsed_premises.is_empty() {
                        return Err(CoreError::Validation(
                            "route_invalid: route.premises must not be empty".into(),
                        ));
                    }
                    parsed_premises
                };
                check_route_dag_acyclic(&state.routes, concl, &premises)?;
                if policy_version >= SEARCH_EVENT_POLICY_VERSION_V2 {
                    let concl_assumptions = resolve_obligation_assumption_ids(state, concl)?;
                    for prem_id in &premises {
                        let prem_assumptions = resolve_obligation_assumption_ids(state, prem_id)?;
                        validate_assumptions_subset(
                            &prem_assumptions,
                            &concl_assumptions,
                            &format!(
                                "route premise obligation '{prem_id}' for conclusion '{concl}'"
                            ),
                        )?;
                    }
                }
                let route_id = alloc_id(state, "route");
                let mut route_rec = json!({
                    "id": route_id,
                    "conclusion": concl,
                    "premises": premises,
                    "status": "hypothesis",
                });
                if policy_version >= SEARCH_EVENT_POLICY_VERSION_V2
                    && let Some(raw_cls) = route_spec.get("classification").filter(|v| !v.is_null())
                {
                    let cls = raw_cls
                        .as_str()
                        .map(str::trim)
                        .filter(|s| ACCEPTANCE_CLASSIFICATIONS.contains(s))
                        .ok_or_else(|| {
                            CoreError::Validation(format!(
                                "route_invalid: route.classification must be one of {ACCEPTANCE_CLASSIFICATIONS:?}"
                            ))
                        })?;
                    if let Some(m) = route_rec.as_object_mut() {
                        m.insert("classification".into(), Value::String(cls.to_string()));
                    }
                }
                state.routes.insert(route_id.clone(), route_rec);
                created_route_id = Some(route_id);
            }

            let prop_id = alloc_id(state, "proposal");
            let mut rec = obj.clone();
            rec.insert("id".into(), Value::String(prop_id.clone()));
            rec.insert("category".into(), Value::String(category.into()));
            rec.insert("obligation_id".into(), Value::String(obligation_id.clone()));
            rec.insert("status".into(), Value::String("proposed".into()));
            state.proposals.insert(prop_id.clone(), Value::Object(rec));
            let mut prop_resp = json!({"proposal_id": prop_id, "obligation_id": obligation_id});
            if policy_version >= SEARCH_EVENT_POLICY_VERSION_V2
                && let (Some(rid), Some(resp_obj)) = (created_route_id, prop_resp.as_object_mut())
            {
                resp_obj.insert("route_id".into(), Value::String(rid));
            }
            Ok(prop_resp)
        }
        "review" => {
            let obj = require_obj(spec, "review spec")?;
            let target_id = require_str(obj, "target_id")?;
            let kind = require_enum(obj, "kind", REVIEW_KINDS)?;
            let decision = require_enum(obj, "decision", &["approve", "revise", "reject"])?;
            let reviewer = require_obj(
                obj.get("reviewer")
                    .ok_or_else(|| CoreError::Validation("review missing 'reviewer'".into()))?,
                "reviewer",
            )?;
            let _ = require_str(reviewer, "id")?;
            let att_id = require_str(reviewer, "attestation_id")?;
            if att_id.starts_with(SYNTHETIC_AUDIT_ATTESTATION_PREFIX_STR) {
                return Err(CoreError::Validation(
                    "synthetic filesystem-audit attestation_id is forbidden on reviewer records"
                        .into(),
                ));
            }
            if policy_version >= SEARCH_EVENT_POLICY_VERSION_V2 {
                validate_review_target_exists(state, kind, target_id)?;
            }
            if let Some(out) = obj
                .get("findings")
                .and_then(|f| f.get("openness"))
                .and_then(|o| o.get("outcome"))
                .and_then(Value::as_str)
                && !OPENNESS_OUTCOMES.contains(&out)
            {
                return Err(CoreError::Validation(format!(
                    "invalid openness outcome '{out}'"
                )));
            }
            let rev_id = alloc_id(state, "review");
            let mut rec = obj.clone();
            rec.insert("id".into(), Value::String(rev_id.clone()));
            rec.insert("target_id".into(), Value::String(target_id.into()));
            rec.insert("kind".into(), Value::String(kind.into()));
            rec.insert("decision".into(), Value::String(decision.into()));
            copy_admission_fields(&mut rec, admission, REVIEW_ADMISSION_FIELD_KEYS);
            let mut resp = json!({"review_id": rev_id});
            if policy_version >= SEARCH_EVENT_POLICY_VERSION_V2
                && let Some(resp_obj) = resp.as_object_mut()
            {
                for key in [
                    "standing",
                    "independence_standing",
                    "performer_independence",
                    "provenance",
                ] {
                    if let Some(val) = rec.get(key) {
                        resp_obj.insert(key.to_string(), val.clone());
                    }
                }
            }
            let is_approving_unblocked = decision == "approve"
                && obj
                    .get("blocking_objections")
                    .and_then(Value::as_array)
                    .is_none_or(Vec::is_empty);
            state.reviews.insert(rev_id.clone(), Value::Object(rec));
            state
                .review_policy_versions
                .insert(rev_id.clone(), policy_version);

            if policy_version >= SEARCH_EVENT_POLICY_VERSION_V2 && kind == "result" {
                if state.routes.contains_key(target_id) {
                    // Enforce typed route classification consistency between route subject and route review (P1-1, P1-E).
                    if let Some(cls) = extract_review_classification_strict(
                        spec,
                        &format!("route review '{target_id}'"),
                    )? && let Some(route_cls) = state
                        .routes
                        .get(target_id)
                        .and_then(|r| r.get("classification"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        && route_cls != cls
                    {
                        return Err(CoreError::Validation(format!(
                            "route_classification_mismatch: route review classification '{cls}' disagrees with route '{target_id}' classification '{route_cls}'"
                        )));
                    }
                    if let Some(route_obj) = state
                        .routes
                        .get_mut(target_id)
                        .and_then(Value::as_object_mut)
                    {
                        route_obj.insert(
                            "status".into(),
                            Value::String(
                                if is_approving_unblocked {
                                    "established"
                                } else {
                                    "superseded"
                                }
                                .into(),
                            ),
                        );
                        // Mutually exclusive establishment: strip legacy top-level fields on change (P1-D).
                        route_obj.remove("acceptance_id");
                        route_obj.remove("review_id");
                        if is_approving_unblocked {
                            route_obj.insert(
                                "establishment".into(),
                                json!({
                                    "kind": "route_review",
                                    "review_id": rev_id,
                                }),
                            );
                        } else {
                            route_obj.remove("establishment");
                        }
                    }
                    refresh_obligation_statuses_with_policy(state, policy_version);
                    // Any route establishment change (including an approving route_review replacing a
                    // reduction_acceptance) must invalidate an active closure whose authorization changed (P1-2).
                    invalidate_active_closure_if_authorization_changed(state, policy_version);
                } else if state.checkpoints.contains_key(target_id) {
                    if !is_approving_unblocked {
                        // Adverse result review supersedes any active acceptances of this checkpoint (P1-7).
                        let affected: Vec<String> = state
                            .acceptances
                            .iter()
                            .filter(|(_, acc)| {
                                acc.get("status").and_then(Value::as_str) == Some("accepted")
                                    && acc.get("checkpoint_id").and_then(Value::as_str)
                                        == Some(target_id)
                            })
                            .map(|(aid, _)| aid.clone())
                            .collect();
                        if !affected.is_empty() {
                            let superseded = invalidate_acceptances_and_closure(
                                state,
                                affected,
                                "superseded",
                                policy_version,
                            );
                            if let Some(resp_obj) = resp.as_object_mut() {
                                resp_obj.insert("superseded_acceptances".into(), json!(superseded));
                            }
                        }
                    }
                    // Recheck closure authorization after any checkpoint result review (P1-F).
                    invalidate_active_closure_if_authorization_changed(state, policy_version);
                } else if !is_approving_unblocked
                    && target_id == state.objective_id
                    && matches!(state.proof_status.as_str(), "proved" | "disproved")
                {
                    state.proof_status = "invalidated".into();
                    if !matches!(state.execution_status.as_str(), "paused" | "ended") {
                        state.execution_status = "needs_replan".into();
                    }
                }
            }
            Ok(resp)
        }
        "admit" => {
            if state.nonprogress_replans >= MAX_NONPROGRESS_REPLANS {
                return Err(CoreError::Validation(
                    "replan_limit: resume objective before admitting new proposals".into(),
                ));
            }
            let prop_id = target.ok_or_else(|| {
                CoreError::Usage("admit requires positional proposal_id target".into())
            })?;
            let prop = state
                .proposals
                .get(prop_id)
                .ok_or_else(|| CoreError::Validation(format!("unknown proposal '{prop_id}'")))?
                .clone();
            if prop.get("status").and_then(Value::as_str) != Some("proposed") {
                return Err(CoreError::Validation(format!(
                    "proposal '{prop_id}' is already admitted"
                )));
            }
            let prop_slug = prop
                .get("slug")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if policy_version >= SEARCH_EVENT_POLICY_VERSION_V2
                && state.nodes.values().any(|existing| {
                    existing
                        .get("slug")
                        .and_then(Value::as_str)
                        .is_some_and(|s| s.eq_ignore_ascii_case(prop_slug))
                })
            {
                return Err(CoreError::Validation(format!(
                    "duplicate_node_slug: slug '{prop_slug}' is already bound to an admitted node"
                )));
            }
            let category = prop
                .get("category")
                .and_then(Value::as_str)
                .unwrap_or("main");
            let required_reviews = if category == "standalone" {
                2usize
            } else {
                1usize
            };
            let mut approvers = BTreeSet::new();
            let mut approval_review_ids = Vec::new();
            let mut isolated_subagents = BTreeSet::new();
            let mut isolated_approver_count = 0usize;
            if policy_version < SEARCH_EVENT_POLICY_VERSION_V2 {
                for (rev_id, rv) in &state.reviews {
                    if rv.get("target_id").and_then(Value::as_str) == Some(prop_id)
                        && rv.get("kind").and_then(Value::as_str) == Some("proposal")
                        && rv.get("decision").and_then(Value::as_str) == Some("approve")
                        && rv
                            .get("blocking_objections")
                            .and_then(Value::as_array)
                            .is_none_or(Vec::is_empty)
                        && let Some(rid) = rv["reviewer"].get("id").and_then(Value::as_str)
                        && approvers.insert(normalize_actor_id(rid))
                    {
                        approval_review_ids.push(rev_id.clone());
                    }
                }
            } else {
                // Track each reviewer's latest review for this proposal so a later reject/revise supersedes earlier approval.
                let mut latest_by_reviewer: BTreeMap<String, (&str, &Value)> = BTreeMap::new();
                for (rev_id, rv) in &state.reviews {
                    if rv.get("target_id").and_then(Value::as_str) == Some(prop_id)
                        && rv.get("kind").and_then(Value::as_str) == Some("proposal")
                        && let Some(rid) = rv["reviewer"].get("id").and_then(Value::as_str)
                    {
                        latest_by_reviewer.insert(normalize_actor_id(rid), (rev_id.as_str(), rv));
                    }
                }
                for (norm_rid, (rev_id, rv)) in latest_by_reviewer {
                    let ok = rv.get("decision").and_then(Value::as_str) == Some("approve")
                        && rv
                            .get("blocking_objections")
                            .and_then(Value::as_array)
                            .is_none_or(Vec::is_empty);
                    if ok {
                        approvers.insert(norm_rid);
                        approval_review_ids.push(rev_id.to_string());
                        if let Some(sub_id) = rv
                            .pointer("/reviewer/isolated_subagent/subagent_id")
                            .and_then(Value::as_str)
                            .map(normalize_actor_id)
                            .filter(|s| !s.is_empty())
                        {
                            isolated_approver_count += 1;
                            isolated_subagents.insert(sub_id);
                        }
                    }
                }
            }
            if approvers.len() < required_reviews {
                return Err(CoreError::Validation(format!(
                    "proposal '{prop_id}' requires {required_reviews} independent approving review(s) (found {})",
                    approvers.len()
                )));
            }
            if isolated_approver_count > isolated_subagents.len() {
                return Err(CoreError::Validation(format!(
                    "duplicate_subagent_id: proposal '{prop_id}' isolated same-family approvals must use distinct subagent_id values"
                )));
            }

            if let Some(parent_id) = prop.get("native_parent").and_then(Value::as_str) {
                let pnode = state.nodes.get(parent_id).ok_or_else(|| {
                    CoreError::Validation(format!("unknown native_parent node '{parent_id}'"))
                })?;
                if pnode.get("status").and_then(Value::as_str) == Some("finished") {
                    return Err(CoreError::Validation(format!(
                        "parent_already_finished: native_parent node '{parent_id}' is already finished"
                    )));
                }
                let mut depth = 1usize;
                let mut seen = BTreeSet::from([parent_id.to_string()]);
                let mut cur_parent = pnode.get("native_parent").and_then(Value::as_str);
                while let Some(anc_id) = cur_parent {
                    if !seen.insert(anc_id.to_string()) {
                        return Err(CoreError::Validation(format!(
                            "native_parent_cycle: cyclic native_parent chain involving '{anc_id}'"
                        )));
                    }
                    depth += 1;
                    if depth > MAX_NATIVE_NESTING_DEPTH {
                        return Err(CoreError::Validation(format!(
                            "native_nesting_depth_exceeded: native_parent chain exceeds maximum depth {MAX_NATIVE_NESTING_DEPTH}"
                        )));
                    }
                    let anc_node = state.nodes.get(anc_id).ok_or_else(|| {
                        CoreError::Validation(format!(
                            "unknown native_parent ancestor node '{anc_id}'"
                        ))
                    })?;
                    cur_parent = anc_node.get("native_parent").and_then(Value::as_str);
                }
            }

            let acc_spec = prop.get("account").and_then(Value::as_object);
            let mode = acc_spec
                .and_then(|a| a.get("mode"))
                .and_then(Value::as_str)
                .unwrap_or("new");
            let hist = acc_spec
                .and_then(|a| a.get("historical_usage"))
                .and_then(Value::as_str)
                .unwrap_or("known");
            if hist == "unknown" {
                state.historical_usage = "unknown".into();
            }
            let account_id = alloc_id(state, "account");
            state.accounts.insert(
                account_id.clone(),
                json!({"id": account_id, "mode": mode, "limits": prop["limits"], "used_moves": 0, "used_runs": 0}),
            );

            let workers = prop["limits"]["workers"].as_u64().unwrap_or(1);
            let timeout = prop["limits"]["timeout_seconds"].as_u64().unwrap_or(0);
            state.max_admitted_workers = state.max_admitted_workers.max(workers);
            state.max_admitted_timeout = state.max_admitted_timeout.max(timeout);

            let node_id = alloc_id(state, "node");
            let mut node = json!({
                "id": node_id,
                "proposal_id": prop_id,
                "obligation_id": prop["obligation_id"],
                "category": category,
                "method": prop["method"],
                "slug": prop["slug"],
                "native_parent": prop.get("native_parent").cloned().unwrap_or(Value::Null),
                "logical_parent": prop.get("logical_parent").cloned().unwrap_or(Value::Null),
                "account_id": account_id,
                "claim": prop["claim"],
                "status": "admitted",
                "authors": [],
                "cashout_action": null,
                "finish_receipt": null,
            });
            if let Some(node_obj) = node.as_object_mut() {
                if let Some(lp_arr) = prop.get("logical_predecessors") {
                    node_obj.insert("logical_predecessors".into(), lp_arr.clone());
                }
                if policy_version >= SEARCH_EVENT_POLICY_VERSION_V2 {
                    node_obj.insert("approval_review_ids".into(), json!(approval_review_ids));
                    if let Some(offset) = admission
                        .and_then(|adm| adm.get("opened_after_move"))
                        .and_then(Value::as_u64)
                    {
                        node_obj.insert("opened_after_move".into(), json!(offset));
                    }
                }
            }
            state.nodes.insert(node_id.clone(), node);
            if let Some(pm) = state
                .proposals
                .get_mut(prop_id)
                .and_then(Value::as_object_mut)
            {
                pm.insert("status".into(), Value::String("admitted".into()));
            }
            Ok(json!({"node_id": node_id, "account_id": account_id, "slug": prop["slug"]}))
        }
        "begin" => {
            let node_id = target.ok_or_else(|| {
                CoreError::Usage("begin requires positional node_id target".into())
            })?;
            let another_active = state.nodes.iter().any(|(nid, n)| {
                nid != node_id && n.get("status").and_then(Value::as_str) == Some("active")
            });
            if another_active {
                return Err(CoreError::Validation(
                    "another node is already active; retreat or finish it first".into(),
                ));
            }
            let runs_used = match spec.get("runs_used") {
                None | Some(Value::Null) => 0u64,
                Some(v) if policy_version >= SEARCH_EVENT_POLICY_VERSION_V2 => {
                    v.as_u64().ok_or_else(|| {
                        CoreError::Validation(
                            "begin_invalid: runs_used must be a non-negative integer".into(),
                        )
                    })?
                }
                Some(v) => v.as_u64().unwrap_or(0),
            };
            let author = spec
                .get("author_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let next_used_moves = state.used_moves.checked_add(1).ok_or_else(|| {
                CoreError::Validation("resource_overflow: used_moves exceeded u64::MAX".into())
            })?;
            let next_used_runs = state.used_runs.checked_add(runs_used).ok_or_else(|| {
                CoreError::Validation("resource_overflow: used_runs exceeded u64::MAX".into())
            })?;
            let move_num = match spec.get("move") {
                None | Some(Value::Null) => next_used_moves,
                Some(v) if policy_version >= SEARCH_EVENT_POLICY_VERSION_V2 => {
                    v.as_u64().ok_or_else(|| {
                        CoreError::Validation(
                            "begin_invalid: move must be a non-negative integer".into(),
                        )
                    })?
                }
                Some(v) => v.as_u64().unwrap_or(next_used_moves),
            };
            if let Some(cap_m) = state.contract["resource_policy"]["max_total_moves"].as_u64()
                && next_used_moves > cap_m
            {
                return Err(CoreError::Validation(
                    "max_total_moves budget exhausted".into(),
                ));
            }
            if let Some(cap_r) = state.contract["resource_policy"]["max_total_runs"].as_u64()
                && next_used_runs > cap_r
            {
                return Err(CoreError::Validation(
                    "max_total_runs budget exhausted".into(),
                ));
            }
            let node = state
                .nodes
                .get_mut(node_id)
                .and_then(Value::as_object_mut)
                .ok_or_else(|| CoreError::Validation(format!("unknown node '{node_id}'")))?;
            if node.get("status").and_then(Value::as_str) == Some("finished") {
                return Err(CoreError::Validation(format!(
                    "node_finished: cannot begin finished node '{node_id}'"
                )));
            }
            node.insert("status".into(), Value::String("active".into()));
            if let Some(a) = author
                && let Some(arr) = node.get_mut("authors").and_then(Value::as_array_mut)
            {
                let norm_a = normalize_actor_id(&a);
                if !arr
                    .iter()
                    .filter_map(Value::as_str)
                    .any(|x| normalize_actor_id(x) == norm_a)
                {
                    arr.push(Value::String(a));
                }
            }
            state.used_moves = next_used_moves;
            state.used_runs = next_used_runs;
            state.execution_status = "running".into();
            Ok(json!({"move_id": format!("move-{node_id}-{move_num}"), "node_id": node_id}))
        }
        "retreat" => {
            let node_id = target.ok_or_else(|| {
                CoreError::Usage("retreat requires positional node_id target".into())
            })?;
            let node = state
                .nodes
                .get_mut(node_id)
                .and_then(Value::as_object_mut)
                .ok_or_else(|| CoreError::Validation(format!("unknown node '{node_id}'")))?;
            node.insert("status".into(), Value::String("retreated".into()));
            let entry = json!({
                "node_id": node_id,
                "reason": spec.get("reason").and_then(Value::as_str).unwrap_or("retreated"),
            });
            state.retreats.push(entry.clone());
            if !matches!(state.execution_status.as_str(), "paused" | "ended") {
                state.execution_status = "needs_replan".into();
            }
            Ok(entry)
        }
        "checkpoint" => {
            let obj = require_obj(spec, "checkpoint spec")?;
            let kind = require_enum(obj, "kind", CHECKPOINT_KINDS)?;
            let origin = require_obj(
                obj.get("origin")
                    .ok_or_else(|| CoreError::Validation("checkpoint missing 'origin'".into()))?,
                "origin",
            )?;
            let origin_kind = require_enum(origin, "kind", &["journal_move", "external_result"])?;
            let ev_digests = parse_evidence_digests_field(obj.get("evidence_digests"))?;
            let ev_artifacts = extract_optional_step_pointers(
                obj.get("evidence_artifacts"),
                "checkpoint.evidence_artifacts",
            )?;
            if kind != "hypothesis" && ev_digests.is_empty() {
                return Err(CoreError::Validation(
                    "non-hypothesis checkpoint requires non-empty evidence_digests".into(),
                ));
            }
            let ob_id = require_str(obj, "obligation_id")?;
            let obligation = state
                .obligations
                .get(ob_id)
                .ok_or_else(|| CoreError::Validation(format!("unknown obligation '{ob_id}'")))?;
            let ckpt_claim = obj
                .get("claim")
                .cloned()
                .unwrap_or_else(|| obligation["claim"].clone());

            let mut v2_route_id: Option<String> = None;
            let mut v2_result_candidate: Option<Value> = None;
            if policy_version >= SEARCH_EVENT_POLICY_VERSION_V2 {
                if origin_kind == "journal_move" && target.is_none() {
                    return Err(CoreError::Validation(
                        "checkpoint_node_required: native journal_move checkpoint requires an owning node_id target".into(),
                    ));
                }
                if origin_kind == "external_result" && target.is_none() {
                    let has_source = origin
                        .get("citation")
                        .or_else(|| origin.get("source_id"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .is_some_and(|s| !s.is_empty());
                    if !has_source {
                        return Err(CoreError::Validation(
                            "external_checkpoint_invalid: nodeless external_result checkpoint requires non-empty origin.citation or origin.source_id".into(),
                        ));
                    }
                }
                let ckpt_cid = compute_claim_identity(&ckpt_claim)?;
                if let Some(nid) = target {
                    let node = state.nodes.get(nid).ok_or_else(|| {
                        CoreError::Validation(format!(
                            "unknown_node: unknown checkpoint node '{nid}'"
                        ))
                    })?;
                    let node_ob_id = node
                        .get("obligation_id")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if node_ob_id != ob_id {
                        return Err(CoreError::Validation(format!(
                            "obligation_ownership_mismatch: node '{nid}' owns obligation '{node_ob_id}', not '{ob_id}'"
                        )));
                    }
                    if matches!(kind, "proof" | "reduction") {
                        let node_cid = compute_claim_identity(&node["claim"])?;
                        if node_cid != ckpt_cid {
                            return Err(CoreError::Validation(format!(
                                "checkpoint_claim_mismatch: {kind} checkpoint claim identity '{ckpt_cid}' differs from owning node '{nid}' claim identity '{node_cid}'"
                            )));
                        }
                    }
                }
                if matches!(kind, "proof" | "reduction") {
                    let ob_cid = compute_claim_identity(&obligation["claim"])?;
                    if ob_cid != ckpt_cid {
                        return Err(CoreError::Validation(format!(
                            "checkpoint_claim_mismatch: {kind} checkpoint claim identity '{ckpt_cid}' differs from obligation '{ob_id}' claim identity '{ob_cid}'"
                        )));
                    }
                }
                let mut reduction_snapshot: Option<(String, Vec<String>, String)> = None;
                if kind == "reduction" {
                    let rid = obj
                        .get("route_id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            CoreError::Validation(
                                "reduction_route_required: reduction checkpoint requires string 'route_id'".into(),
                            )
                        })?;
                    let route = state.routes.get(rid).ok_or_else(|| {
                        CoreError::Validation(format!(
                            "unknown_route: reduction checkpoint references unknown route '{rid}'"
                        ))
                    })?;
                    let (concl, route_premises) =
                        extract_validated_route_premises(state, rid, route)?;
                    if concl != ob_id {
                        return Err(CoreError::Validation(format!(
                            "reduction_route_mismatch: route '{rid}' concludes '{concl}', not checkpoint obligation '{ob_id}'"
                        )));
                    }
                    if let Some(declared_premises) = obj
                        .get("premise_obligation_ids")
                        .or_else(|| obj.get("premises"))
                        .and_then(Value::as_array)
                    {
                        let mut ckpt_premises = Vec::with_capacity(declared_premises.len());
                        for p in declared_premises {
                            let s = p.as_str().map(str::trim).filter(|s| !s.is_empty()).ok_or_else(|| {
                                CoreError::Validation(
                                    "reduction_premises_invalid: checkpoint premises entries must be non-empty strings".into(),
                                )
                            })?;
                            ckpt_premises.push(s.to_string());
                        }
                        if ckpt_premises != route_premises {
                            return Err(CoreError::Validation(format!(
                                "reduction_premises_mismatch: checkpoint premises {ckpt_premises:?} disagree with route '{rid}' premises {route_premises:?}"
                            )));
                        }
                    }
                    let route_implication_digest =
                        compute_target_review_packet_digest(state, Some(rid))?;
                    v2_route_id = Some(rid.to_string());
                    reduction_snapshot =
                        Some((rid.to_string(), route_premises, route_implication_digest));
                }

                // Bind canonical acceptance semantics into checkpoint result_candidate BEFORE referee review (P0-E).
                if kind != "hypothesis" {
                    let intended_outcome = match obj
                        .get("intended_outcome")
                        .or_else(|| obj.get("outcome"))
                        .filter(|v| !v.is_null())
                    {
                        Some(v) => {
                            let s = v.as_str().map(str::trim).ok_or_else(|| {
                                CoreError::Validation(
                                    "checkpoint_candidate_invalid: intended_outcome must be a string".into(),
                                )
                            })?;
                            if !ACCEPTANCE_OUTCOMES.contains(&s) {
                                return Err(CoreError::Validation(format!(
                                    "checkpoint_candidate_invalid: unrecognized intended_outcome '{s}'"
                                )));
                            }
                            s
                        }
                        None => match kind {
                            "proof" => "proof",
                            "reduction" => "reduction",
                            "obstruction" => "obstruction",
                            _ => "proof",
                        },
                    };
                    let compatible = match kind {
                        "proof" => matches!(intended_outcome, "proof" | "counterexample"),
                        "reduction" => intended_outcome == "reduction",
                        "obstruction" => intended_outcome == "obstruction",
                        _ => false,
                    };
                    if !compatible {
                        return Err(CoreError::Validation(format!(
                            "checkpoint_outcome_mismatch: checkpoint kind '{kind}' is incompatible with intended_outcome '{intended_outcome}'"
                        )));
                    }
                    let cand_classification =
                        match obj.get("classification").filter(|v| !v.is_null()) {
                            Some(v) => {
                                let s = v.as_str().map(str::trim).ok_or_else(|| {
                                    CoreError::Validation(
                                    "checkpoint_candidate_invalid: classification must be a string"
                                        .into(),
                                )
                                })?;
                                if !ACCEPTANCE_CLASSIFICATIONS.contains(&s) {
                                    return Err(CoreError::Validation(format!(
                                        "checkpoint_candidate_invalid: invalid classification '{s}'"
                                    )));
                                }
                                s
                            }
                            None => "analytical",
                        };
                    let default_standard = obligation["claim"]
                        .get("proof_policy")
                        .and_then(Value::as_str)
                        .unwrap_or("reviewed");
                    let cand_standard = match obj.get("standard").filter(|v| !v.is_null()) {
                        Some(v) => {
                            let s = v.as_str().map(str::trim).ok_or_else(|| {
                                CoreError::Validation(
                                    "checkpoint_candidate_invalid: standard must be a string"
                                        .into(),
                                )
                            })?;
                            if !POLICIES.contains(&s) {
                                return Err(CoreError::Validation(format!(
                                    "checkpoint_candidate_invalid: invalid standard '{s}'"
                                )));
                            }
                            s
                        }
                        None => default_standard,
                    };
                    let mut cand_deps = parse_strict_dependency_ids(obj, "checkpoint")?;
                    let ckpt_assumptions = resolve_obligation_assumption_ids(state, ob_id)?;
                    for did in &cand_deps {
                        let dep = state.acceptances.get(did).ok_or_else(|| {
                            CoreError::Validation(format!(
                                "unknown dependency acceptance '{did}' on checkpoint"
                            ))
                        })?;
                        if dep.get("status").and_then(Value::as_str) != Some("accepted")
                            || dep.get("outcome").and_then(Value::as_str) != Some("proof")
                        {
                            return Err(CoreError::Validation(format!(
                                "dependency acceptance '{did}' on checkpoint must be an accepted proof"
                            )));
                        }
                        if !is_acceptance_eligible_for_witness(
                            state,
                            dep,
                            WitnessEligibilityMode::StrictV2,
                        )? {
                            return Err(CoreError::Validation(format!(
                                "legacy_acceptance_migration_required: v2 checkpoint cannot depend on ineligible or legacy v1 acceptance '{did}'; re-checkpoint and review under v2 first"
                            )));
                        }
                        let dep_ob = dep
                            .get("obligation_id")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let dep_assumptions = resolve_obligation_assumption_ids(state, dep_ob)?;
                        validate_assumptions_subset(
                            &dep_assumptions,
                            &ckpt_assumptions,
                            &format!(
                                "checkpoint dependency acceptance '{did}' (obligation '{dep_ob}') for obligation '{ob_id}'"
                            ),
                        )?;
                    }
                    cand_deps.sort();
                    let raw_ft_opt = obj
                        .get("formal_target")
                        .filter(|v| !v.is_null())
                        .or_else(|| ckpt_claim.get("formal_target").filter(|v| !v.is_null()));
                    let expected_route_premises_opt =
                        if let Some((ref rid, _, _)) = reduction_snapshot {
                            Some(resolve_expected_route_premises(state, rid)?)
                        } else {
                            None
                        };
                    let canonical_ft_opt = if let Some(raw_ft) = raw_ft_opt {
                        let stmt_str = ckpt_claim
                            .get("statement")
                            .and_then(Value::as_str)
                            .ok_or_else(|| {
                                CoreError::Validation(
                                    "evidence_formal_target_invalid: checkpoint claim missing statement".into(),
                                )
                            })?;
                        Some(canonicalize_formal_target_with_options(
                            raw_ft,
                            FormalTargetCheckOptions {
                                expected_claim_statement: Some(stmt_str),
                                expected_assumptions: Some(&ckpt_assumptions),
                                expected_outcome: Some(intended_outcome),
                                expected_route_premises: expected_route_premises_opt.as_deref(),
                                allow_promoted_correspondence: false,
                            },
                        )?)
                    } else if cand_standard == "lean-kernel" || default_standard == "lean-kernel" {
                        return Err(CoreError::Validation(
                            "evidence_formal_target_missing: lean-kernel checkpoint requires 'formal_target' specifying declaration and proposition".into(),
                        ));
                    } else {
                        None
                    };
                    let mut cand_map = Map::new();
                    cand_map.insert(
                        "outcome".into(),
                        Value::String(intended_outcome.to_string()),
                    );
                    cand_map.insert("claim_identity".into(), Value::String(ckpt_cid));
                    cand_map.insert(
                        "classification".into(),
                        Value::String(cand_classification.to_string()),
                    );
                    cand_map.insert("standard".into(), Value::String(cand_standard.to_string()));
                    cand_map.insert("dependency_ids".into(), json!(cand_deps));
                    if let Some(ref ft) = canonical_ft_opt {
                        cand_map.insert("formal_target".into(), ft.clone());
                    }
                    if let Some((rid, premises, imp_digest)) = reduction_snapshot {
                        cand_map.insert("route_id".into(), Value::String(rid));
                        cand_map.insert("premise_obligation_ids".into(), json!(premises));
                        cand_map
                            .insert("route_implication_digest".into(), Value::String(imp_digest));
                    }
                    v2_result_candidate = Some(Value::Object(cand_map));
                }
            }

            let ckpt_id = alloc_id(state, "checkpoint");
            let mut rec = json!({
                "id": ckpt_id,
                "node_id": target,
                "obligation_id": ob_id,
                "kind": kind,
                "claim": ckpt_claim,
                "verification_status": "pending",
                "origin": origin,
                "origin_kind": origin_kind,
                "evidence_digests": ev_digests,
            });
            // Only attach v2 route_id and result_candidate on policy_version >= 2 to preserve exact 0.95.0 digests (P1-G).
            if policy_version >= SEARCH_EVENT_POLICY_VERSION_V2
                && let Some(rec_obj) = rec.as_object_mut()
            {
                if let Some(ref rid) = v2_route_id {
                    rec_obj.insert("route_id".into(), Value::String(rid.clone()));
                }
                if let Some(cand) = v2_result_candidate {
                    if let Some(ft) = cand.get("formal_target").cloned() {
                        rec_obj.insert("formal_target".into(), ft);
                    }
                    rec_obj.insert("result_candidate".into(), cand);
                }
            }
            if let (Some(artifacts), Some(rec_obj)) = (ev_artifacts, rec.as_object_mut()) {
                let artifacts_val =
                    serde_json::to_value(artifacts).map_err(|e| CoreError::Json(e.to_string()))?;
                rec_obj.insert("evidence_artifacts".into(), artifacts_val);
            }
            state.checkpoints.insert(ckpt_id.clone(), rec);
            if matches!(state.proof_status.as_str(), "proved" | "disproved") {
                state.proof_status = "open".into();
                if !matches!(state.execution_status.as_str(), "paused" | "ended") {
                    state.execution_status = "needs_replan".into();
                }
            }
            Ok(json!({"checkpoint_id": ckpt_id}))
        }
        "accept" => {
            let ckpt_id = target.ok_or_else(|| {
                CoreError::Usage("accept requires positional checkpoint_id target".into())
            })?;
            let ckpt = state
                .checkpoints
                .get(ckpt_id)
                .ok_or_else(|| CoreError::Validation(format!("unknown checkpoint '{ckpt_id}'")))?
                .clone();
            let ckind = ckpt.get("kind").and_then(Value::as_str).unwrap_or("");
            if ckind == "hypothesis" {
                return Err(CoreError::Validation(
                    "hypothesis checkpoints cannot be accepted as results".into(),
                ));
            }
            let obj = require_obj(spec, "accept spec")?;
            let outcome = require_enum(obj, "outcome", ACCEPTANCE_OUTCOMES)?;
            if policy_version < SEARCH_EVENT_POLICY_VERSION_V2 {
                if outcome == "counterexample" && ckind != "proof" {
                    return Err(CoreError::Validation(
                        "counterexample acceptance requires checkpoint kind 'proof'".into(),
                    ));
                }
                if outcome == "proof" && !matches!(ckind, "proof" | "reduction") {
                    return Err(CoreError::Validation(
                        "proof acceptance requires checkpoint kind 'proof' or 'reduction'".into(),
                    ));
                }
            } else {
                // Explicit checkpoint-kind / acceptance-outcome compatibility matrix (P0-3).
                let compatible = match ckind {
                    "proof" => matches!(outcome, "proof" | "counterexample"),
                    "reduction" => outcome == "reduction",
                    "obstruction" => outcome == "obstruction",
                    _ => false,
                };
                if !compatible {
                    return Err(CoreError::Validation(format!(
                        "checkpoint_outcome_mismatch: checkpoint kind '{ckind}' cannot be accepted with outcome '{outcome}'"
                    )));
                }
            }
            let classification = require_enum(obj, "classification", ACCEPTANCE_CLASSIFICATIONS)?;
            let standard = require_enum(obj, "standard", POLICIES)?;
            let ob_id = ckpt
                .get("obligation_id")
                .and_then(Value::as_str)
                .unwrap_or("obligation-000001");
            let obligation = state.obligations.get(ob_id).ok_or_else(|| {
                CoreError::Validation(format!(
                    "unknown obligation '{ob_id}' referenced by checkpoint '{ckpt_id}'"
                ))
            })?;
            let req_policy = obligation["claim"]
                .get("proof_policy")
                .and_then(Value::as_str)
                .unwrap_or("reviewed");
            if !policy_allows(req_policy, classification, standard) {
                return Err(CoreError::Validation(format!(
                    "proof policy '{req_policy}' does not allow classification '{classification}' with standard '{standard}'"
                )));
            }

            let dep_ids: Vec<String> = if policy_version < SEARCH_EVENT_POLICY_VERSION_V2 {
                obj.get("dependency_ids")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default()
            } else {
                parse_strict_dependency_ids(obj, "accept")?
            };
            if policy_version >= SEARCH_EVENT_POLICY_VERSION_V2 {
                // Require a reviewed v2 result_candidate on v2 accept; refuse reusing legacy v1 checkpoints
                // without recheckpointing and reviewing under v2 (P0-4, P0-E).
                let cand = ckpt
                    .get("result_candidate")
                    .and_then(Value::as_object)
                    .ok_or_else(|| {
                        CoreError::Validation(format!(
                            "legacy_checkpoint_recheckpoint_required: v2 accept cannot reuse legacy checkpoint '{ckpt_id}' without a reviewed result_candidate; create and review a new v2 checkpoint first"
                        ))
                    })?;
                if let Some(cand_outcome) = cand.get("outcome").and_then(Value::as_str)
                    && cand_outcome != outcome
                {
                    return Err(CoreError::Validation(format!(
                        "acceptance_candidate_mismatch: accept outcome '{outcome}' disagrees with reviewed checkpoint candidate outcome '{cand_outcome}'"
                    )));
                }
                if let Some(cand_class) = cand.get("classification").and_then(Value::as_str)
                    && cand_class != classification
                {
                    return Err(CoreError::Validation(format!(
                        "acceptance_candidate_mismatch: accept classification '{classification}' disagrees with reviewed checkpoint candidate classification '{cand_class}'"
                    )));
                }
                if let Some(cand_std) = cand.get("standard").and_then(Value::as_str)
                    && cand_std != standard
                {
                    return Err(CoreError::Validation(format!(
                        "acceptance_candidate_mismatch: accept standard '{standard}' disagrees with reviewed checkpoint candidate standard '{cand_std}'"
                    )));
                }
                let mut sorted_deps = dep_ids.clone();
                sorted_deps.sort();
                let cand_deps: Vec<String> = cand
                    .get("dependency_ids")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                if sorted_deps != cand_deps {
                    return Err(CoreError::Validation(format!(
                        "acceptance_candidate_mismatch: accept dependency_ids {sorted_deps:?} disagree with reviewed checkpoint candidate dependency_ids {cand_deps:?}"
                    )));
                }
                if (standard == "lean-kernel" || req_policy == "lean-kernel")
                    && cand.get("formal_target").is_none()
                {
                    return Err(CoreError::Validation(format!(
                        "evidence_formal_target_missing: lean-kernel acceptance for checkpoint '{ckpt_id}' requires reviewed formal_target on result_candidate"
                    )));
                }
                if let Some(spec_ft) = obj.get("formal_target").filter(|v| !v.is_null()) {
                    let ob_stmt = obligation["claim"].get("statement").and_then(Value::as_str);
                    let ob_assumps = resolve_obligation_assumption_ids(state, ob_id)?;
                    let expected_route_premises_opt = if outcome == "reduction" {
                        let rid = ckpt
                            .get("route_id")
                            .or_else(|| cand.get("route_id"))
                            .and_then(Value::as_str)
                            .ok_or_else(|| {
                                CoreError::Validation(format!(
                                    "reduction_route_required: reduction checkpoint '{ckpt_id}' is missing route_id"
                                ))
                            })?;
                        Some(resolve_expected_route_premises(state, rid)?)
                    } else {
                        None
                    };
                    let canon_spec_ft = canonicalize_formal_target_with_options(
                        spec_ft,
                        FormalTargetCheckOptions {
                            expected_claim_statement: ob_stmt,
                            expected_assumptions: Some(&ob_assumps),
                            expected_outcome: Some(outcome),
                            expected_route_premises: expected_route_premises_opt.as_deref(),
                            allow_promoted_correspondence: false,
                        },
                    )?;
                    let Some(cand_ft) = cand.get("formal_target") else {
                        return Err(CoreError::Validation(format!(
                            "acceptance_candidate_mismatch: accept formal_target supplied for checkpoint '{ckpt_id}' which had no reviewed formal_target"
                        )));
                    };
                    if canon_spec_ft.get("formal_target_digest")
                        != cand_ft.get("formal_target_digest")
                    {
                        return Err(CoreError::Validation(format!(
                            "evidence_formal_target_mismatch: accept formal_target disagrees with reviewed checkpoint '{ckpt_id}' formal_target"
                        )));
                    }
                }
                let opposing_reused = state.acceptances.values().any(|existing| {
                    existing.get("status").and_then(Value::as_str) == Some("accepted")
                        && existing.get("checkpoint_id").and_then(Value::as_str) == Some(ckpt_id)
                        && existing.get("outcome").and_then(Value::as_str) != Some(outcome)
                });
                if opposing_reused {
                    return Err(CoreError::Validation(format!(
                        "acceptance_candidate_mismatch: checkpoint '{ckpt_id}' was already accepted under an opposing outcome"
                    )));
                }
            }
            let pre_accept_table = if policy_version >= SEARCH_EVENT_POLICY_VERSION_V2 {
                Some(compute_obligation_witnesses_v2(state)?)
            } else {
                None
            };
            let effective_dep_policy = select_stricter_proof_policy(req_policy, standard);
            let consumer_assumptions = resolve_obligation_assumption_ids(state, ob_id)?;
            for did in &dep_ids {
                let dep = state.acceptances.get(did).ok_or_else(|| {
                    CoreError::Validation(format!("unknown dependency acceptance '{did}'"))
                })?;
                if dep.get("status").and_then(Value::as_str) != Some("accepted")
                    || dep.get("outcome").and_then(Value::as_str) != Some("proof")
                {
                    return Err(CoreError::Validation(format!(
                        "dependency acceptance '{did}' must be an accepted proof"
                    )));
                }
                if let Some(ref table) = pre_accept_table {
                    if !is_acceptance_eligible_for_witness(
                        state,
                        dep,
                        WitnessEligibilityMode::StrictV2,
                    )? {
                        return Err(CoreError::Validation(format!(
                            "legacy_acceptance_migration_required: v2 accept cannot depend on ineligible or legacy v1 acceptance '{did}'; re-checkpoint and review under v2 first"
                        )));
                    }
                    let dep_ob = dep
                        .get("obligation_id")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if table.disproved_obs.contains(dep_ob) || table.conflicted_obs.contains(dep_ob)
                    {
                        return Err(CoreError::Validation(format!(
                            "dependency_conflicted: dependency acceptance '{did}' belongs to disproved or conflicted obligation '{dep_ob}'"
                        )));
                    }
                    let dep_assumptions = resolve_obligation_assumption_ids(state, dep_ob)?;
                    validate_assumptions_subset(
                        &dep_assumptions,
                        &consumer_assumptions,
                        &format!(
                            "dependency acceptance '{did}' (obligation '{dep_ob}') for obligation '{ob_id}'"
                        ),
                    )?;
                    if !acceptance_satisfies_policy(dep, effective_dep_policy) {
                        return Err(CoreError::Validation(format!(
                            "dependency_policy_mismatch: dependency acceptance '{did}' does not satisfy required proof policy '{effective_dep_policy}'"
                        )));
                    }
                }
            }
            if let Some(ref table) = pre_accept_table
                && !dep_ids.is_empty()
            {
                // Enforce transitive policy propagation (including lean-kernel standard), assumption
                // context containment, and v2 eligibility across explicit dependencies at accept time (P0-2, P0-3, P0-B, P0-C).
                let dep_seeds: BTreeMap<String, String> = dep_ids
                    .iter()
                    .map(|did| (did.clone(), effective_dep_policy.to_string()))
                    .collect();
                if collect_valid_acceptance_dependencies(
                    state,
                    &dep_seeds,
                    Some(&consumer_assumptions),
                    &table.excluded_positive_obs,
                    WitnessEligibilityMode::StrictV2,
                )?
                .is_none()
                {
                    return Err(CoreError::Validation(format!(
                        "dependency_policy_mismatch: transitive dependency chain for checkpoint '{ckpt_id}' violates inherited proof policy '{effective_dep_policy}', introduces undisclosed assumptions, references an ineligible legacy acceptance, or references a conflicted obligation"
                    )));
                }
            }

            let review = find_approving_result_review_with_policy(state, ckpt_id, policy_version)
                .cloned()
                .ok_or_else(|| {
                    CoreError::Validation(format!(
                        "checkpoint '{ckpt_id}' requires an approving result review"
                    ))
                })?;
            if review["reviewer"]
                .get("attestation_id")
                .and_then(Value::as_str)
                .is_some_and(|id| {
                    id.trim()
                        .starts_with(SYNTHETIC_AUDIT_ATTESTATION_PREFIX_STR)
                })
            {
                return Err(CoreError::Validation(
                    "synthetic filesystem-audit attestation_id is forbidden on reviewer records"
                        .into(),
                ));
            }
            let openness_out = review["findings"]
                .get("openness")
                .and_then(|o| o.get("outcome"))
                .and_then(Value::as_str)
                .unwrap_or("unresolved");
            if !OPENNESS_OUTCOMES.contains(&openness_out) {
                return Err(CoreError::Validation(
                    "openness_not_supported: invalid review openness outcome".into(),
                ));
            }
            let claims_openness = openness_out == "supported_open";

            let mut verified_reduction_route_id: Option<String> = None;
            if policy_version >= SEARCH_EVENT_POLICY_VERSION_V2 && ckind == "reduction" {
                let ckpt_route = ckpt
                    .get("route_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        CoreError::Validation(format!(
                            "reduction_route_required: reduction checkpoint '{ckpt_id}' lacks route_id"
                        ))
                    })?;
                if let Some(spec_route) = obj
                    .get("route_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    && spec_route != ckpt_route
                {
                    return Err(CoreError::Validation(format!(
                        "reduction_route_mismatch: accept route_id '{spec_route}' disagrees with checkpoint route_id '{ckpt_route}'"
                    )));
                }
                let route = state.routes.get(ckpt_route).ok_or_else(|| {
                    CoreError::Validation(format!(
                        "unknown_route: reduction checkpoint '{ckpt_id}' references unknown route '{ckpt_route}'"
                    ))
                })?;
                let (concl, _) = extract_validated_route_premises(state, ckpt_route, route)?;
                if concl != ob_id {
                    return Err(CoreError::Validation(format!(
                        "reduction_route_mismatch: route '{ckpt_route}' concludes '{concl}', not obligation '{ob_id}'"
                    )));
                }
                if let Some(expected_imp_dig) = ckpt
                    .pointer("/result_candidate/route_implication_digest")
                    .and_then(Value::as_str)
                {
                    let live_imp_dig =
                        compute_target_review_packet_digest(state, Some(ckpt_route))?;
                    if live_imp_dig != expected_imp_dig {
                        return Err(CoreError::Validation(format!(
                            "acceptance_candidate_mismatch: route '{ckpt_route}' implication digest drifted since checkpoint"
                        )));
                    }
                }
                verified_reduction_route_id = Some(ckpt_route.to_string());
            }

            let acc_id = alloc_id(state, "acceptance");
            let review_id_opt = review.get("id").and_then(Value::as_str).map(str::to_string);
            let mut rec = json!({
                "schema_version": 2,
                "id": acc_id,
                "checkpoint_id": ckpt_id,
                "obligation_id": ob_id,
                "outcome": outcome,
                "classification": classification,
                "standard": standard,
                "status": "accepted",
                "dependency_ids": dep_ids,
                "claims_openness": claims_openness,
                "review": review,
                "evidence_digests": ckpt["evidence_digests"],
            });
            if let Some(rec_obj) = rec.as_object_mut() {
                if policy_version >= SEARCH_EVENT_POLICY_VERSION_V2 {
                    if let Some(ref rid) = review_id_opt {
                        rec_obj.insert("review_id".into(), Value::String(rid.clone()));
                    }
                    if let Some(ref route_id) = verified_reduction_route_id {
                        rec_obj.insert("route_id".into(), Value::String(route_id.clone()));
                    }
                }
                copy_admission_fields(rec_obj, admission, ACCEPT_ADMISSION_FIELD_KEYS);
            }
            state.acceptances.insert(acc_id.clone(), rec);
            state
                .acceptance_policy_versions
                .insert(acc_id.clone(), policy_version);
            if let Some(cm) = state
                .checkpoints
                .get_mut(ckpt_id)
                .and_then(Value::as_object_mut)
            {
                cm.insert(
                    "verification_status".into(),
                    Value::String("verified".into()),
                );
            }
            // P1-2: Do not overwrite an existing eligible route establishment with an unsettled
            // reduction acceptance (requires_correspondence_review). Only settled reductions may
            // replace route establishment.
            let ob_policy = resolve_obligation_policy(state, ob_id);
            let acc_settled = state
                .acceptances
                .get(&acc_id)
                .is_some_and(|acc| is_acceptance_formal_correspondence_settled(acc, ob_policy));
            if let Some(route_id) = verified_reduction_route_id
                && acc_settled
                && let Some(route_obj) = state
                    .routes
                    .get_mut(&route_id)
                    .and_then(Value::as_object_mut)
            {
                route_obj.insert("status".into(), Value::String("established".into()));
                // Mutually exclusive establishment: strip legacy top-level fields on change (P1-D).
                route_obj.remove("acceptance_id");
                route_obj.remove("review_id");
                route_obj.insert(
                    "establishment".into(),
                    json!({
                        "kind": "reduction_acceptance",
                        "acceptance_id": acc_id,
                        "checkpoint_id": ckpt_id,
                        "review_id": review_id_opt,
                    }),
                );
            }
            refresh_obligation_statuses_with_policy(state, policy_version);
            // Recompute active closure validity when new evidence introduces a contradiction or alters
            // the contributing route/acceptance authorization (P0-C, P1-2).
            invalidate_active_closure_if_authorization_changed(state, policy_version);
            Ok(json!({"acceptance_id": acc_id, "claims_openness": claims_openness}))
        }
        "invalidate" | "refresh" => {
            let Some(root_acc_id) = spec.get("acceptance_id").and_then(Value::as_str).or(target)
            else {
                return Ok(json!({"refreshed": true, "proof_status": state.proof_status}));
            };
            if !state.acceptances.contains_key(root_acc_id) {
                return Err(CoreError::Validation(format!(
                    "unknown acceptance '{root_acc_id}'"
                )));
            }
            let invalidated = invalidate_acceptances_and_closure(
                state,
                vec![root_acc_id.to_string()],
                "invalidated",
                policy_version,
            );
            Ok(json!({
                "invalidated": invalidated,
                "proof_status": state.proof_status,
                "execution_status": state.execution_status,
            }))
        }
        "complete" => {
            if state.focus != "focused" {
                return Err(CoreError::Validation(
                    "focus_required: objective session must be focused before completion".into(),
                ));
            }
            if state.execution_status == "paused" {
                return Err(CoreError::Validation(
                    "cannot complete a paused objective".into(),
                ));
            }
            let standalone_pending = state.nodes.values().any(|n| {
                n.get("category").and_then(Value::as_str) == Some("standalone")
                    && !matches!(
                        n.get("status").and_then(Value::as_str),
                        Some("finished" | "retreated")
                    )
            });
            if standalone_pending {
                return Err(CoreError::Validation(
                    "standalone_closure_pending: finish or retreat all standalone nodes before completion".into(),
                ));
            }
            let support =
                compute_root_support_with_policy(state, policy_version)?.ok_or_else(|| {
                    CoreError::Validation(
                        "root obligation lacks accepted proof or counterexample".into(),
                    )
                })?;
            let obj = require_obj(spec, "complete spec")?;
            let req_deliv = normalize_string_set(
                require_obj(&state.contract, "contract")?,
                "required_deliverables",
            )?;
            let got_deliv = normalize_string_set(obj, "deliverables")?;
            if req_deliv != got_deliv {
                return Err(CoreError::Validation(
                    "deliverables must exactly match contract.required_deliverables".into(),
                ));
            }
            let review = find_approving_result_review_with_policy(
                state,
                state.objective_id.as_str(),
                policy_version,
            )
            .cloned()
            .ok_or_else(|| {
                CoreError::Validation(
                    "objective completion requires an approving closure result review".into(),
                )
            })?;
            let openness_obj = review["findings"]
                .get("openness")
                .cloned()
                .unwrap_or(Value::Null);
            let openness_out = openness_obj
                .get("outcome")
                .and_then(Value::as_str)
                .unwrap_or("unresolved");
            if !matches!(openness_out, "supported_open" | "already_solved") {
                return Err(CoreError::Validation(
                    "openness_unresolved: closure requires openness outcome 'supported_open' or 'already_solved'".into(),
                ));
            }
            let rev_actor = normalize_actor_id(
                review["reviewer"]
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or(""),
            );
            let is_author = state.nodes.values().any(|n| {
                n.get("authors").and_then(Value::as_array).is_some_and(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .any(|x| normalize_actor_id(x) == rev_actor)
                })
            });
            if is_author {
                return Err(CoreError::Validation(
                    "review_not_independent: closure reviewer matches a producer author".into(),
                ));
            }

            // Preserve exact 0.95.0 closure payload and digest for policy_version < 2 replay (P1-13).
            let cls = if policy_version < SEARCH_EVENT_POLICY_VERSION_V2 {
                let acc_ids = obj
                    .get("acceptance_ids")
                    .cloned()
                    .unwrap_or_else(|| json!([]));
                json!({
                    "schema_version": 2,
                    "acceptance_ids": acc_ids,
                    "deliverables": got_deliv,
                    "openness": openness_obj,
                    "review": review,
                })
            } else {
                let witness = compute_root_proof_witness_v2(state)?.ok_or_else(|| {
                    CoreError::Validation(
                        "proof_witness_missing: root obligation lacks a valid non-empty proof witness".into(),
                    )
                })?;
                // Require the selected objective review's replay-reconstructed packet digest to match
                // the current closure-candidate packet for EVERY provenance class (P1-10).
                let expected_cls_pkt =
                    compute_target_review_packet_digest(state, Some(state.objective_id.as_str()))?;
                let selected_rev_id = review
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                let reviewed_cls_pkt = state
                    .replayed_review_packet_digests
                    .get(selected_rev_id)
                    .map(String::as_str)
                    .or_else(|| {
                        review
                            .get("reviewed_packet_sha256")
                            .and_then(Value::as_str)
                            .map(str::trim)
                    });
                if reviewed_cls_pkt != Some(expected_cls_pkt.as_str()) {
                    return Err(CoreError::Validation(format!(
                        "closure_review_stale: objective closure review '{selected_rev_id}' predates the current proof witness (reviewed packet {reviewed_cls_pkt:?} != current '{expected_cls_pkt}'); record a fresh objective review before completing"
                    )));
                }
                let witness_acc_set: BTreeSet<String> =
                    witness.acceptance_ids.iter().cloned().collect();
                if let Some(raw_val) = obj.get("acceptance_ids").filter(|v| !v.is_null()) {
                    let raw_ids = raw_val.as_array().ok_or_else(|| {
                        CoreError::Validation(
                            "complete.acceptance_ids must be an array of acceptance IDs".into(),
                        )
                    })?;
                    let mut supplied_set = BTreeSet::new();
                    for raw in raw_ids {
                        let aid = raw
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .ok_or_else(|| {
                                CoreError::Validation(
                                    "complete.acceptance_ids entries must be non-empty strings"
                                        .into(),
                                )
                            })?;
                        supplied_set.insert(aid.to_string());
                    }
                    // Require complete.acceptance_ids to match the exact reviewed witness support graph (P1-C).
                    if supplied_set != witness_acc_set {
                        return Err(CoreError::Validation(format!(
                            "closure_witness_mismatch: complete.acceptance_ids {supplied_set:?} must exactly match authoritative proof witness {witness_acc_set:?}"
                        )));
                    }
                }
                let mut cls_val = json!({
                    "schema_version": 2,
                    "acceptance_ids": witness.acceptance_ids,
                    "support_graph": {
                        "outcome": witness.outcome,
                        "acceptance_ids": witness.acceptance_ids,
                        "acceptance_policies": witness.acceptance_policies,
                        "route_ids": witness.route_ids,
                        "route_authorizations": witness.route_authorizations,
                    },
                    "deliverables": got_deliv,
                    "openness": openness_obj,
                    "review": review,
                });
                if let (Some(rid), Some(cls_obj)) = (
                    review.get("id").and_then(Value::as_str),
                    cls_val.as_object_mut(),
                ) {
                    cls_obj.insert("closure_review_id".into(), Value::String(rid.to_string()));
                }
                cls_val
            };
            let cls_digest = compute_canonical_digest(&cls)?;
            let mut cls_stored = cls;
            if let Some(m) = cls_stored.as_object_mut() {
                m.insert("digest".into(), Value::String(cls_digest.clone()));
                copy_admission_fields(m, admission, COMPLETE_ADMISSION_FIELD_KEYS);
            }
            state.closure = Some(cls_stored);
            state.closure_policy_version = Some(policy_version);
            state.proof_status = if support == "proof" {
                "proved".into()
            } else {
                "disproved".into()
            };
            state.execution_status = "resolved".into();
            Ok(json!({
                "proof_status": state.proof_status,
                "execution_status": state.execution_status,
                "closure_digest": cls_digest,
            }))
        }
        "handoff" => {
            let obj = require_obj(spec, "handoff spec")?;
            let title = require_str(obj, "title")?;
            let claim = require_str(obj, "claim")?;
            let proof_status = require_enum(obj, "proof_status", HANDOFF_PROOF_STATUSES)?;
            let handoff_path = normalize_confined_workspace_rel_path(
                "handoff_path",
                require_str(obj, "handoff_path")?,
            )?;
            let scope = require_str(obj, "scope")?;
            let caveats = normalize_string_set(obj, "caveats")?;
            if caveats.is_empty() {
                return Err(CoreError::Validation(
                    "handoff.caveats must be a non-empty string array disclosing scope limits"
                        .into(),
                ));
            }
            let parent_node_id = match obj.get("parent_node_id") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) => {
                    let trimmed = s.trim();
                    if trimmed.is_empty() {
                        return Err(CoreError::Validation(
                            "handoff.parent_node_id must not be empty".into(),
                        ));
                    }
                    if !state.nodes.contains_key(trimmed) {
                        return Err(CoreError::Validation(format!(
                            "unknown parent_node_id '{trimmed}'"
                        )));
                    }
                    Some(trimmed.to_string())
                }
                Some(_) => {
                    return Err(CoreError::Validation(
                        "handoff.parent_node_id must be a string".into(),
                    ));
                }
            };
            let parent_slug = match obj.get("parent_slug") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) => {
                    let trimmed = s.trim();
                    validate_slug(trimmed)?;
                    Some(trimmed.to_string())
                }
                Some(_) => {
                    return Err(CoreError::Validation(
                        "handoff.parent_slug must be a string".into(),
                    ));
                }
            };
            if let (Some(pid), Some(pslug)) = (parent_node_id.as_deref(), parent_slug.as_deref())
                && state
                    .nodes
                    .get(pid)
                    .and_then(|n| n.get("slug"))
                    .and_then(Value::as_str)
                    != Some(pslug)
            {
                return Err(CoreError::Validation(format!(
                    "parent_mismatch: parent_node_id '{pid}' does not have slug '{pslug}'"
                )));
            }
            let checkpoint_id = match obj.get("checkpoint_id") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) => {
                    let trimmed = s.trim();
                    if trimmed.is_empty() || !state.checkpoints.contains_key(trimmed) {
                        return Err(CoreError::Validation(format!(
                            "unknown handoff checkpoint_id '{trimmed}'"
                        )));
                    }
                    Some(trimmed.to_string())
                }
                Some(_) => {
                    return Err(CoreError::Validation(
                        "handoff.checkpoint_id must be a string".into(),
                    ));
                }
            };
            let review_ids: Vec<String> = match obj.get("review_ids") {
                None | Some(Value::Null) => Vec::new(),
                Some(_) => {
                    let ids = normalize_string_set(obj, "review_ids")?;
                    for rid in &ids {
                        if !state.reviews.contains_key(rid) {
                            return Err(CoreError::Validation(format!(
                                "unknown handoff review_id '{rid}'"
                            )));
                        }
                    }
                    ids
                }
            };
            let deposit_checklist: Vec<String> = match obj.get("deposit_checklist") {
                None | Some(Value::Null) => Vec::new(),
                Some(_) => normalize_string_set(obj, "deposit_checklist")?,
            };
            let verification_scripts: Vec<String> = match obj.get("verification_scripts") {
                None | Some(Value::Null) => Vec::new(),
                Some(Value::Array(arr)) => {
                    if arr.len() > MAX_HANDOFF_SCRIPTS_COUNT {
                        return Err(CoreError::Validation(format!(
                            "handoff.verification_scripts exceeds maximum count {MAX_HANDOFF_SCRIPTS_COUNT}"
                        )));
                    }
                    let mut seen = BTreeSet::new();
                    let mut out = Vec::with_capacity(arr.len());
                    for item in arr {
                        let raw = item.as_str().ok_or_else(|| {
                            CoreError::Validation(
                                "handoff.verification_scripts entries must be strings".into(),
                            )
                        })?;
                        let norm =
                            normalize_confined_workspace_rel_path("verification_scripts[]", raw)?;
                        if !seen.insert(norm.clone()) {
                            return Err(CoreError::Validation(format!(
                                "duplicate verification script '{norm}' in handoff"
                            )));
                        }
                        out.push(norm);
                    }
                    out
                }
                Some(_) => {
                    return Err(CoreError::Validation(
                        "handoff.verification_scripts must be an array of paths".into(),
                    ));
                }
            };

            let handoff_id = alloc_id(state, "handoff");
            let mut rec = json!({
                "schema_version": 1,
                "id": handoff_id,
                "title": title,
                "claim": claim,
                "reported_proof_status": proof_status,
                "handoff_path": handoff_path,
                "parent_node_id": parent_node_id,
                "parent_slug": parent_slug,
                "checkpoint_id": checkpoint_id,
                "verification_scripts": verification_scripts,
                "review_ids": review_ids,
                "scope": scope,
                "caveats": caveats,
                "deposit_checklist": deposit_checklist,
                "status": "recorded",
                "grants_parent_credit": false,
            });
            if let Some(rec_obj) = rec.as_object_mut() {
                copy_admission_fields(rec_obj, admission, HANDOFF_ADMISSION_FIELD_KEYS);
            }
            state.handoffs.insert(handoff_id.clone(), rec.clone());
            Ok(json!({
                "handoff_id": handoff_id,
                "handoff_path": rec["handoff_path"],
                "handoff_sha256": rec.get("handoff_sha256").cloned().unwrap_or(Value::Null),
                "verified_scripts": rec.get("verified_scripts").cloned().unwrap_or_else(|| json!([])),
                "proof_status": state.proof_status,
                "execution_status": state.execution_status,
            }))
        }
        "reconcile" => {
            let mut reconciled_nodes = Vec::new();
            if let Some(entries) = admission
                .and_then(|adm| adm.get("finished_nodes"))
                .and_then(Value::as_array)
            {
                for entry in entries {
                    let Some(nid) = entry.get("node_id").and_then(Value::as_str) else {
                        continue;
                    };
                    if let Some(node_obj) = state.nodes.get_mut(nid).and_then(Value::as_object_mut)
                    {
                        node_obj.insert("status".into(), Value::String("finished".into()));
                        if let Some(rcpt) = entry.get("finish_receipt") {
                            node_obj.insert("finish_receipt".into(), rcpt.clone());
                        }
                        if let Some(sha) = entry.get("finish_receipt_sha256") {
                            node_obj.insert("finish_receipt_sha256".into(), sha.clone());
                        }
                        reconciled_nodes.push(nid.to_string());
                    }
                }
            }
            if policy_version < SEARCH_EVENT_POLICY_VERSION_V2 {
                // Preserve exact 0.95.0 reconcile result shape during historical v1 replay (P1-A).
                Ok(json!({
                    "command": "reconcile",
                    "ok": true,
                }))
            } else {
                Ok(json!({
                    "command": "reconcile",
                    "ok": true,
                    "reconciled_nodes": reconciled_nodes,
                }))
            }
        }
        "audit" | "render" | "interpret" | "deliver-attempt" | "deliver-closure" => {
            Ok(json!({"command": command, "ok": true}))
        }
        other => Err(CoreError::Usage(format!(
            "unknown search controller command '{other}'"
        ))),
    }
}

fn apply_attempt_authoring_provenance(
    summary: &mut Value,
    state: &ControllerState,
    spec: Option<&Map<String, Value>>,
) -> CoreResult<()> {
    if let Some(spec_authoring) = spec
        .and_then(|m| m.get("authoring_provenance"))
        .filter(|v| !v.is_null())
    {
        let contract_lineages = state
            .contract
            .get("authoring_provenance")
            .filter(|v| !v.is_null())
            .map(validate_authoring_provenance)
            .transpose()?
            .unwrap_or_default();
        let spec_lineages = validate_authoring_provenance(spec_authoring)?;
        let merged_lineages =
            merge_authoring_provenance_lineages(&contract_lineages, &spec_lineages);
        if let Some(summary_obj) = summary.as_object_mut() {
            summary_obj.insert(
                "authoring_provenance".into(),
                format_authoring_provenance_value(&merged_lineages),
            );
        }
    }
    Ok(())
}

fn validate_replayed_event_result(
    ev: &TreeEvent,
    cmd: &str,
    policy_version: u64,
    state: &ControllerState,
    recomputed: &Value,
) -> CoreResult<()> {
    let Some(stored) = ev.payload.get("result") else {
        return Err(CoreError::Validation(format!(
            "tree_event_result_missing: event {} ('{cmd}') is missing persisted 'result'",
            ev.sequence
        )));
    };
    // `interpret` is deterministic and undergoes exact canonical comparison (P1-G).
    let is_external_result_cmd = matches!(
        cmd,
        "audit" | "render" | "deliver-attempt" | "deliver-closure"
    );
    if !is_external_result_cmd {
        if encode_canonical_json(stored)? != encode_canonical_json(recomputed)? {
            return Err(CoreError::Validation(format!(
                "tree_event_result_mismatch: event {} ('{cmd}') persisted result disagrees with deterministically replayed result",
                ev.sequence
            )));
        }
        return Ok(());
    }
    let stored_obj = stored.as_object().ok_or_else(|| {
        CoreError::Validation(format!(
            "tree_event_result_invalid: event {} ('{cmd}') result must be a JSON object",
            ev.sequence
        ))
    })?;
    if cmd == "deliver-attempt" {
        let dig = stored_obj
            .get("native_attempt_digest")
            .and_then(Value::as_str)
            .map(str::trim)
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "tree_event_result_invalid: event {} ('deliver-attempt') missing native_attempt_digest",
                    ev.sequence
                ))
            })?;
        validate_sha256_hex(dig)?;
        if stored_obj.get("objective_id").and_then(Value::as_str)
            != Some(state.objective_id.as_str())
        {
            return Err(CoreError::Validation(format!(
                "tree_event_result_mismatch: event {} ('deliver-attempt') objective_id mismatch",
                ev.sequence
            )));
        }
        let stored_attack_root = stored_obj
            .get("attack_root")
            .or_else(|| stored.pointer("/summary/attack_root"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "tree_event_result_invalid: event {} ('deliver-attempt') missing attack_root required to verify native_attempt_digest",
                    ev.sequence
                ))
            })?;
        let mut expected_summary =
            build_attempt_summary_with_root_str(stored_attack_root, state, policy_version)?;
        apply_attempt_authoring_provenance(
            &mut expected_summary,
            state,
            ev.payload.get("spec").and_then(Value::as_object),
        )?;
        if let Some(stored_state) = stored_obj.get("state") {
            if encode_canonical_json(stored_state)?
                != encode_canonical_json(&expected_summary["state"])?
            {
                return Err(CoreError::Validation(format!(
                    "tree_event_result_mismatch: event {} ('deliver-attempt') state disagrees with replayed controller state",
                    ev.sequence
                )));
            }
        } else if policy_version >= SEARCH_EVENT_POLICY_VERSION_V2 {
            return Err(CoreError::Validation(format!(
                "tree_event_result_invalid: event {} ('deliver-attempt') missing state",
                ev.sequence
            )));
        }
        let summary = stored_obj.get("summary").ok_or_else(|| {
            CoreError::Validation(format!(
                "tree_event_result_invalid: event {} ('deliver-attempt') missing summary required to verify native_attempt_digest",
                ev.sequence
            ))
        })?;
        if encode_canonical_json(summary)? != encode_canonical_json(&expected_summary)? {
            return Err(CoreError::Validation(format!(
                "tree_event_result_mismatch: event {} ('deliver-attempt') summary disagrees with deterministically reconstructed replay state",
                ev.sequence
            )));
        }
        let recomputed_dig = compute_canonical_digest(&expected_summary)?;
        if recomputed_dig != dig {
            return Err(CoreError::Validation(format!(
                "tree_event_result_mismatch: event {} ('deliver-attempt') native_attempt_digest '{dig}' disagrees with summary digest '{recomputed_dig}'",
                ev.sequence
            )));
        }
        if policy_version >= SEARCH_EVENT_POLICY_VERSION_V2 {
            let expected_ws = ev
                .payload
                .get("delivery_workspace")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    CoreError::Validation(format!(
                        "tree_event_result_invalid: event {} ('deliver-attempt') missing delivery_workspace",
                        ev.sequence
                    ))
                })?;
            if stored_obj.get("workspace").and_then(Value::as_str) != Some(expected_ws) {
                return Err(CoreError::Validation(format!(
                    "tree_event_result_mismatch: event {} ('deliver-attempt') workspace disagrees with delivery_workspace",
                    ev.sequence
                )));
            }
        }
    } else if cmd == "deliver-closure" {
        let dig = stored_obj
            .get("native_closure_digest")
            .and_then(Value::as_str)
            .map(str::trim)
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "tree_event_result_invalid: event {} ('deliver-closure') missing native_closure_digest",
                    ev.sequence
                ))
            })?;
        validate_sha256_hex(dig)?;
        if stored_obj.get("objective_id").and_then(Value::as_str)
            != Some(state.objective_id.as_str())
        {
            return Err(CoreError::Validation(format!(
                "tree_event_result_mismatch: event {} ('deliver-closure') objective_id mismatch",
                ev.sequence
            )));
        }
        let expected_cls_digest = state
            .closure
            .as_ref()
            .map(compute_canonical_digest)
            .transpose()?;
        if expected_cls_digest.as_deref() != Some(dig) {
            return Err(CoreError::Validation(format!(
                "tree_event_result_mismatch: event {} ('deliver-closure') native_closure_digest '{dig}' disagrees with replayed closure digest {:?}",
                ev.sequence, expected_cls_digest
            )));
        }
        if policy_version >= SEARCH_EVENT_POLICY_VERSION_V2 {
            let expected_ws = ev
                .payload
                .get("delivery_workspace")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    CoreError::Validation(format!(
                        "tree_event_result_invalid: event {} ('deliver-closure') missing delivery_workspace",
                        ev.sequence
                    ))
                })?;
            if stored_obj.get("workspace").and_then(Value::as_str) != Some(expected_ws) {
                return Err(CoreError::Validation(format!(
                    "tree_event_result_mismatch: event {} ('deliver-closure') workspace disagrees with delivery_workspace",
                    ev.sequence
                )));
            }
        }
    }
    Ok(())
}

fn replay_existing_tree(doc: &TreeDocument) -> CoreResult<ControllerState> {
    replay_tree_document(doc, false)
}

fn replay_tree_document(
    doc: &TreeDocument,
    allow_empty_uninitialized: bool,
) -> CoreResult<ControllerState> {
    if doc.schema_version != 1 {
        return Err(CoreError::Validation(format!(
            "unsupported .search/tree.json schema_version {}",
            doc.schema_version
        )));
    }
    // Existing persisted journals MUST begin with a unique `init` event (P1-4).
    if !allow_empty_uninitialized {
        if doc.events.is_empty() {
            return Err(CoreError::Validation(
                "tree_journal_empty: existing .search/tree.json must contain an initial 'init' event"
                    .into(),
            ));
        }
        if doc.events[0].payload.get("command").and_then(Value::as_str) != Some("init") {
            return Err(CoreError::Validation(
                "tree_journal_init_missing: first event in .search/tree.json must be 'init'".into(),
            ));
        }
    }
    let mut state = new_initial_state(&doc.objective_id, &doc.contract)?;
    let mut max_seen_policy: u64 = 0;
    for (idx, ev) in doc.events.iter().enumerate() {
        let expected_seq = (idx + 1) as u64;
        if ev.sequence != expected_seq {
            return Err(CoreError::Validation(format!(
                "tree.json event sequence mismatch: expected {expected_seq}, got {}",
                ev.sequence
            )));
        }
        let policy_version = match ev.payload.get("policy_version") {
            None => {
                if max_seen_policy >= SEARCH_EVENT_POLICY_VERSION_V2 {
                    return Err(CoreError::Validation(format!(
                        "tree_event_policy_version_missing: event {} omitted policy_version after policy_version {max_seen_policy} migration",
                        ev.sequence
                    )));
                }
                1
            }
            Some(v) => {
                let pv = v.as_u64().filter(|n| *n >= 1).ok_or_else(|| {
                    CoreError::Validation(format!(
                        "tree_event_policy_version_invalid: event {} has invalid policy_version {v}",
                        ev.sequence
                    ))
                })?;
                if pv > SEARCH_EVENT_POLICY_VERSION_V2 {
                    return Err(CoreError::Validation(format!(
                        "tree_event_policy_version_unsupported: event {} declares unsupported policy_version {pv} (max supported {SEARCH_EVENT_POLICY_VERSION_V2})",
                        ev.sequence
                    )));
                }
                if pv < max_seen_policy {
                    return Err(CoreError::Validation(format!(
                        "tree_event_policy_version_downgrade: event {} downgraded policy_version from {max_seen_policy} to {pv}",
                        ev.sequence
                    )));
                }
                pv
            }
        };
        max_seen_policy = policy_version;
        state.max_policy_version = max_seen_policy;
        let cmd = ev
            .payload
            .get("command")
            .and_then(Value::as_str)
            .unwrap_or("");
        if idx > 0 && cmd == "init" {
            return Err(CoreError::Validation(format!(
                "tree_journal_duplicate_init: duplicate 'init' event at sequence {}",
                ev.sequence
            )));
        }
        let target = ev.payload.get("target").and_then(Value::as_str);
        let spec = ev.payload.get("spec").unwrap_or(&Value::Null);
        match ev.payload.get("spec_digest") {
            Some(Value::String(recorded_digest)) if !recorded_digest.trim().is_empty() => {
                let computed_digest = compute_canonical_digest(spec)?;
                if &computed_digest != recorded_digest {
                    return Err(CoreError::Validation(format!(
                        "tree_event_digest_mismatch: event {} spec_digest '{recorded_digest}' disagrees with computed '{computed_digest}'",
                        ev.sequence
                    )));
                }
            }
            Some(other) => {
                return Err(CoreError::Validation(format!(
                    "tree_event_digest_invalid: event {} spec_digest must be a non-empty string (got {other})",
                    ev.sequence
                )));
            }
            None if policy_version >= SEARCH_EVENT_POLICY_VERSION_V2 => {
                return Err(CoreError::Validation(format!(
                    "tree_event_digest_missing: policy_version {policy_version} event {} is missing required spec_digest",
                    ev.sequence
                )));
            }
            None => {}
        }
        let legacy_admission = if policy_version < SEARCH_EVENT_POLICY_VERSION_V2
            && ev.payload.get("admission").is_none()
        {
            extract_legacy_spec_admission(spec)
        } else {
            None
        };
        let admission = ev.payload.get("admission").or(legacy_admission.as_ref());

        // Independently reconstruct expected review packet digest BEFORE applying each review event (P1-5).
        let reconstructed_review_pkt = if cmd == "review" {
            let rv_target = spec
                .get("target_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if policy_version >= SEARCH_EVENT_POLICY_VERSION_V2 {
                let expected_pkt = compute_target_review_packet_digest(&state, rv_target)?;
                let recorded_pkt = admission
                    .and_then(|a| a.get("reviewed_packet_sha256"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        CoreError::Validation(format!(
                            "review_packet_digest_missing: policy_version {policy_version} review event {} is missing required admission.reviewed_packet_sha256",
                            ev.sequence
                        ))
                    })?;
                if recorded_pkt != expected_pkt {
                    return Err(CoreError::Validation(format!(
                        "review_packet_digest_mismatch: review event {} recorded reviewed_packet_sha256 '{recorded_pkt}' disagrees with replay-reconstructed digest '{expected_pkt}'",
                        ev.sequence
                    )));
                }
                Some(expected_pkt)
            } else {
                rv_target
                    .and_then(|tid| compute_target_review_packet_digest(&state, Some(tid)).ok())
            }
        } else {
            None
        };

        let recomputed_result =
            apply_operation(&mut state, cmd, target, spec, admission, policy_version)?;
        if let (Some(pkt_sha), Some(rev_id)) = (
            reconstructed_review_pkt,
            recomputed_result.get("review_id").and_then(Value::as_str),
        ) {
            state
                .replayed_review_packet_digests
                .insert(rev_id.to_string(), pkt_sha);
        }
        validate_replayed_event_result(ev, cmd, policy_version, &state, &recomputed_result)?;
        state.revision = ev.sequence;
    }
    Ok(state)
}

fn build_attempt_summary(attack_root: &Path, state: &ControllerState) -> CoreResult<Value> {
    build_attempt_summary_for_policy(attack_root, state, state.max_policy_version)
}

fn build_attempt_summary_for_policy(
    attack_root: &Path,
    state: &ControllerState,
    effective_policy_version: u64,
) -> CoreResult<Value> {
    let canonical_root =
        fs::canonicalize(attack_root).unwrap_or_else(|_| attack_root.to_path_buf());
    let root_str = canonical_root.display().to_string();
    build_attempt_summary_with_root_str(&root_str, state, effective_policy_version)
}

fn build_attempt_summary_with_root_str(
    attack_root_str: &str,
    state: &ControllerState,
    effective_policy_version: u64,
) -> CoreResult<Value> {
    // Pass the operation's effective policy version explicitly so the first post-migration
    // deliver-attempt omits invalidated closures while preserving pure v1 replay digests (P2-D).
    let effective_closure = if effective_policy_version >= SEARCH_EVENT_POLICY_VERSION_V2 {
        resolve_active_closure(state)
    } else {
        state.closure.as_ref()
    };
    let openness = effective_closure.map(|c| {
        json!({
            "status": "recorded",
            "outcome": c["openness"].get("outcome").cloned().unwrap_or(Value::Null),
            "statement_digest": c["openness"].get("statement_digest").cloned().unwrap_or(Value::Null),
        })
    });
    let closure_digest = effective_closure
        .and_then(|c| c.get("digest"))
        .cloned()
        .unwrap_or(Value::Null);
    let obligations: Vec<Value> = state
        .obligations
        .values()
        .map(|o| {
            let mut ob_map = Map::new();
            ob_map.insert("id".into(), o["id"].clone());
            ob_map.insert("status".into(), o["status"].clone());
            ob_map.insert("claim".into(), o["claim"].clone());
            if effective_policy_version >= SEARCH_EVENT_POLICY_VERSION_V2
                && let Some(oid) = o.get("id").and_then(Value::as_str)
            {
                ob_map.insert(
                    "proof_policy".into(),
                    Value::String(resolve_obligation_policy(state, oid).to_string()),
                );
            }
            Value::Object(ob_map)
        })
        .collect();
    let checkpoints: Vec<Value> = state
        .checkpoints
        .values()
        .map(|c| {
            let mut cm = Map::new();
            cm.insert("id".into(), c["id"].clone());
            cm.insert("kind".into(), c["kind"].clone());
            cm.insert("claim".into(), c["claim"].clone());
            cm.insert(
                "verification_status".into(),
                c["verification_status"].clone(),
            );
            cm.insert("origin_kind".into(), c["origin_kind"].clone());
            if effective_policy_version >= SEARCH_EVENT_POLICY_VERSION_V2 {
                if let Some(oid) = c.get("obligation_id").filter(|v| !v.is_null()) {
                    cm.insert("obligation_id".into(), oid.clone());
                }
                if let Some(claim_obj) = c.get("claim").filter(|v| v.is_object())
                    && let Ok(cid) = compute_claim_identity(claim_obj)
                {
                    cm.insert("claim_identity".into(), Value::String(cid));
                }
                if let Ok(ckpt_sha) = compute_checkpoint_canonical_digest(c)
                    && !ckpt_sha.is_empty()
                {
                    cm.insert("checkpoint_sha256".into(), Value::String(ckpt_sha));
                }
                if let Some(cand) = c.get("result_candidate").filter(|v| v.is_object()) {
                    cm.insert("result_candidate".into(), cand.clone());
                    if let Ok(cand_dig) = compute_canonical_digest(cand) {
                        cm.insert("result_candidate_digest".into(), Value::String(cand_dig));
                    }
                }
                if let Some(rid) = c.get("route_id").filter(|v| !v.is_null()) {
                    cm.insert("route_id".into(), rid.clone());
                }
            }
            Value::Object(cm)
        })
        .collect();
    let v2_eligibility = if effective_policy_version >= SEARCH_EVENT_POLICY_VERSION_V2 {
        let witness_mode = if resolve_active_closure(state).is_some() {
            resolve_closure_witness_mode(state)
        } else {
            WitnessEligibilityMode::StrictV2
        };
        let table = compute_obligation_witnesses_with_mode(state, witness_mode)?;
        let root_witness = compute_root_proof_witness_with_mode(state, witness_mode)
            .ok()
            .flatten();
        let active_closure_witness = resolve_active_closure(state)
            .and_then(|cls| validate_active_closure_witness(state, cls).ok());
        let selected_root_witness = active_closure_witness.as_ref().or(root_witness.as_ref());
        let root_resolution_eligible = state.proof_status != "invalidated"
            && !table.conflicted_obs.contains("obligation-000001")
            && selected_root_witness.is_some();
        let (
            root_resolution_outcome,
            root_witness_acceptance_ids,
            root_witness_kind,
            root_witness_route_ids,
        ) = if root_resolution_eligible && let Some(w) = selected_root_witness {
            let mut acc_ids = w.acceptance_ids.clone();
            acc_ids.sort();
            acc_ids.dedup();
            let mut r_ids = w.route_ids.clone();
            r_ids.sort();
            r_ids.dedup();
            let kind = if w.outcome == "counterexample" {
                "direct_counterexample"
            } else if !r_ids.is_empty() {
                "reduction_proof"
            } else {
                "direct_proof"
            };
            (Some(w.outcome), acc_ids, Some(kind), r_ids)
        } else {
            (None, Vec::new(), None, Vec::new())
        };
        Some((
            witness_mode,
            table,
            root_resolution_eligible,
            root_resolution_outcome,
            root_witness_acceptance_ids,
            root_witness_kind,
            root_witness_route_ids,
        ))
    } else {
        None
    };
    let mut acceptances: Vec<Value> = Vec::with_capacity(state.acceptances.len());
    for (aid, a) in &state.acceptances {
        let mut entry = Map::new();
        for key in [
            "id",
            "checkpoint_id",
            "obligation_id",
            "outcome",
            "classification",
            "standard",
            "status",
            "claims_openness",
            "evidence_digests",
        ] {
            entry.insert(key.to_string(), a.get(key).cloned().unwrap_or(Value::Null));
        }
        for opt_key in [
            "standing",
            "isolation_assurance_tier",
            "independence_standing",
            "performer_independence",
            "provenance",
            "attestation_invocation_id",
            "axiom_check_status",
            "formal_target",
            "formal_semantics",
            "formal_correspondence_standing",
            "formal_correspondence_attestation_digest",
            "verified_step_evidence",
        ] {
            if let Some(val) = a.get(opt_key)
                && !val.is_null()
            {
                entry.insert(opt_key.to_string(), val.clone());
            }
        }
        if let Some((witness_mode, ref table, _, _, _, _, _)) = v2_eligibility {
            if let Some(out_dig) = a.get("attestation_output_digest").filter(|v| !v.is_null()) {
                entry.insert("attestation_output_digest".into(), out_dig.clone());
            }
            if let Some(route_id) = a.get("route_id").filter(|v| !v.is_null()) {
                entry.insert("route_id".into(), route_id.clone());
            }
            if let Some(ob_id) = a.get("obligation_id").and_then(Value::as_str)
                && let Some(ob) = state.obligations.get(ob_id)
                && let Some(claim_obj) = ob.get("claim").filter(|v| v.is_object())
                && let Ok(cid) = compute_claim_identity(claim_obj)
            {
                entry.insert("claim_identity".into(), Value::String(cid));
            }
            if let Some(ckpt_id) = a.get("checkpoint_id").and_then(Value::as_str)
                && let Some(ckpt) = state.checkpoints.get(ckpt_id)
                && let Some(cand) = ckpt.get("result_candidate").filter(|v| v.is_object())
                && let Ok(cand_dig) = compute_canonical_digest(cand)
            {
                entry.insert("result_candidate_digest".into(), Value::String(cand_dig));
            }
            if let Some(rev_id) = a
                .pointer("/review/id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                entry.insert("review_id".into(), Value::String(rev_id.to_string()));
            }
            if let Some(att_id) = a
                .pointer("/review/reviewer/attestation_id")
                .and_then(Value::as_str)
                .map(str::trim)
                && let Some(asg_id) = att_id.strip_prefix(REVIEW_ASSIGNMENT_ATTESTATION_PREFIX_STR)
                && !asg_id.is_empty()
            {
                entry.insert(
                    "review_assignment_id".into(),
                    Value::String(asg_id.to_string()),
                );
            }
            if let Ok(ckpt_sha) = resolve_acceptance_checkpoint_digest(state, aid, a)
                && !ckpt_sha.is_empty()
            {
                entry.insert("checkpoint_sha256".into(), Value::String(ckpt_sha));
            }
            let mut dep_ids = a
                .as_object()
                .and_then(|obj| {
                    parse_strict_dependency_ids(obj, &format!("acceptance '{aid}'")).ok()
                })
                .unwrap_or_default();
            dep_ids.sort();
            entry.insert("dependency_ids".into(), json!(dep_ids));
            let eligible =
                compute_acceptance_witness_eligibility(state, aid, a, table, witness_mode)?;
            entry.insert("witness_eligible".into(), Value::Bool(eligible));
        }
        acceptances.push(Value::Object(entry));
    }
    let nodes: Vec<Value> = state
        .nodes
        .values()
        .map(|n| {
            json!({
                "id": n["id"],
                "status": n["status"],
                "cashout_action": n["cashout_action"],
                "finish_receipt": n["finish_receipt"],
            })
        })
        .collect();
    let mut state_map = Map::new();
    state_map.insert(
        "proof_status".into(),
        Value::String(state.proof_status.clone()),
    );
    state_map.insert(
        "execution_status".into(),
        Value::String(state.execution_status.clone()),
    );
    state_map.insert("openness".into(), json!(openness));
    state_map.insert("closure_digest".into(), closure_digest);
    if let Some((
        witness_mode,
        _,
        root_resolution_eligible,
        root_resolution_outcome,
        root_witness_acceptance_ids,
        root_witness_kind,
        root_witness_route_ids,
    )) = v2_eligibility
    {
        state_map.insert(
            "witness_mode".into(),
            Value::String(
                match witness_mode {
                    WitnessEligibilityMode::StrictV2 => "strict_v2",
                    WitnessEligibilityMode::HistoricalV1Closure => "historical_v1_closure",
                }
                .to_string(),
            ),
        );
        state_map.insert(
            "root_resolution_eligible".into(),
            Value::Bool(root_resolution_eligible),
        );
        state_map.insert(
            "root_resolution_outcome".into(),
            root_resolution_outcome.map_or(Value::Null, |o| Value::String(o.to_string())),
        );
        state_map.insert(
            "root_witness_acceptance_ids".into(),
            json!(root_witness_acceptance_ids),
        );
        state_map.insert(
            "root_witness_kind".into(),
            root_witness_kind.map_or(Value::Null, |k| Value::String(k.to_string())),
        );
        state_map.insert(
            "root_witness_route_ids".into(),
            json!(root_witness_route_ids),
        );
    }
    let mut summary = json!({
        "schema_version": 1,
        "objective_id": state.objective_id,
        "attack_root": attack_root_str,
        "contract": state.contract,
        "state": Value::Object(state_map),
        "obligations": obligations,
        "checkpoints": checkpoints,
        "acceptances": acceptances,
        "retreats": state.retreats,
        "failed_strategies": [],
        "nodes": nodes,
        "totals": {
            "moves": state.used_moves,
            "runs": state.used_runs,
            "elapsed_seconds": null,
            "workers": state.max_admitted_workers,
            "timeout_seconds": state.max_admitted_timeout,
            "historical_usage": state.historical_usage,
        },
    });
    if effective_policy_version >= SEARCH_EVENT_POLICY_VERSION_V2
        && let Some(m) = summary.as_object_mut()
    {
        m.insert(
            "summary_policy_version".into(),
            json!(SUMMARY_POLICY_VERSION_V2),
        );
        let routes_vec: Vec<Value> = state
            .routes
            .values()
            .map(|r| {
                let mut est = r.get("establishment").cloned().unwrap_or(Value::Null);
                if est.get("kind").and_then(Value::as_str) == Some("route_review")
                    && let Some(rev_id) = est
                        .get("review_id")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                    && let Some(rv) = state.reviews.get(&rev_id)
                    && let Some(est_obj) = est.as_object_mut()
                {
                    if est_obj.get("classification").is_none()
                        && let Some(cls) = rv.get("classification").and_then(Value::as_str)
                    {
                        est_obj.insert("classification".into(), Value::String(cls.to_string()));
                    }
                    if let Some(att_id) = rv
                        .pointer("/reviewer/attestation_id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        && let Some(asg_id) =
                            att_id.strip_prefix(REVIEW_ASSIGNMENT_ATTESTATION_PREFIX_STR)
                        && !asg_id.is_empty()
                    {
                        est_obj.insert(
                            "review_assignment_id".into(),
                            Value::String(asg_id.to_string()),
                        );
                    }
                    if let Some(inv_id) = rv
                        .get("attestation_invocation_id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        est_obj.insert(
                            "attestation_invocation_id".into(),
                            Value::String(inv_id.to_string()),
                        );
                    }
                    if let Some(out_dig) = rv
                        .get("attestation_output_digest")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        est_obj.insert(
                            "attestation_output_digest".into(),
                            Value::String(out_dig.to_string()),
                        );
                    }
                    if let Some(rid) = r.get("id").and_then(Value::as_str)
                        && let Ok(pkt_sha) = compute_target_review_packet_digest(state, Some(rid))
                        && !pkt_sha.is_empty()
                    {
                        est_obj.insert("packet_sha256".into(), Value::String(pkt_sha));
                    }
                }
                json!({
                    "id": r["id"],
                    "conclusion": r["conclusion"],
                    "premises": r["premises"],
                    "status": r["status"],
                    "establishment": est,
                })
            })
            .collect();
        m.insert("routes".into(), Value::Array(routes_vec));
    }
    let aggregated = aggregate_acceptance_standings(&acceptances)?;
    if let Some(m) = summary.as_object_mut() {
        if let Some(tier) = aggregated.isolation_assurance_tier {
            m.insert(
                "isolation_assurance_tier".into(),
                Value::String(format_isolation_assurance_tier(tier).to_string()),
            );
        }
        if let Some(standing) = aggregated.independence_standing {
            m.insert(
                "independence_standing".into(),
                Value::String(standing.as_str().to_string()),
            );
        }
        if let Some(axiom_status) = aggregated.axiom_check_status {
            m.insert(
                "axiom_check_status".into(),
                Value::String(axiom_status.as_str().to_string()),
            );
        }
        if let Some(authoring) = state
            .contract
            .get("authoring_provenance")
            .filter(|v| !v.is_null())
        {
            m.insert(
                "authoring_provenance".into(),
                normalize_authoring_provenance_value(authoring)?,
            );
        }
        if !state.dispositions.is_empty() {
            m.insert(
                "dispositions".into(),
                Value::Array(state.dispositions.clone()),
            );
        }
        if !state.handoffs.is_empty() {
            m.insert(
                "handoffs".into(),
                Value::Array(state.handoffs.values().cloned().collect()),
            );
        }
    }
    Ok(summary)
}

fn compute_next_action(state: &ControllerState) -> Value {
    let action = if state.execution_status == "ended" {
        "ended"
    } else if state.execution_status == "paused" || state.stop_count >= MAX_STOP_COUNT {
        "paused"
    } else if state.execution_status == "resolved" {
        "resolved"
    } else if state.checkpoints.values().any(|c| {
        c.get("kind").and_then(Value::as_str) != Some("hypothesis")
            && c.get("verification_status").and_then(Value::as_str) == Some("pending")
    }) {
        "prepare_result"
    } else if compute_root_support_with_policy(state, SEARCH_EVENT_POLICY_VERSION_V2)
        .ok()
        .flatten()
        .is_some()
    {
        let standalone_open = state.nodes.values().any(|n| {
            n.get("category").and_then(Value::as_str) == Some("standalone")
                && !matches!(
                    n.get("status").and_then(Value::as_str),
                    Some("finished" | "retreated")
                )
        });
        if standalone_open {
            "execute_node"
        } else {
            "finalize_root"
        }
    } else if state
        .nodes
        .values()
        .any(|n| n.get("status").and_then(Value::as_str) == Some("active"))
    {
        "execute_node"
    } else {
        "replan"
    };
    json!({
        "objective_id": state.objective_id,
        "revision": state.revision,
        "action": action,
        "proof_status": state.proof_status,
        "execution_status": state.execution_status,
    })
}

fn update_discovery_registry(
    workspace_root: &Path,
    attack_root: &Path,
    state: &ControllerState,
    session_focus: Option<(&str, &str, u64, bool)>,
) -> CoreResult<()> {
    let meta_dir = workspace_root.join(".exactory");
    ensure_private_dir(&meta_dir)?;
    let _lock = acquire_lock_file(&meta_dir.join("math-search.lock"))?;
    let reg_path = meta_dir.join("math-search.json");
    let mut doc = match read_strict_json_file(&reg_path) {
        Ok(val) => val,
        Err(CoreError::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => {
            json!({"schema_version": 1, "roots": [], "sessions": {}})
        }
        Err(err) => return Err(err),
    };
    let doc_obj = doc.as_object().ok_or_else(|| {
        CoreError::Validation(
            "invalid_discovery_registry: math-search.json must be a JSON object".into(),
        )
    })?;
    let mut roots: BTreeMap<String, Value> = BTreeMap::new();
    match doc_obj.get("roots") {
        None => {}
        Some(Value::Array(items)) => {
            for (idx, item) in items.iter().enumerate() {
                let path = item
                    .as_object()
                    .and_then(|obj| obj.get("path"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        CoreError::Validation(format!(
                            "invalid_discovery_registry: roots[{idx}] must be an object with a non-empty string 'path'"
                        ))
                    })?;
                roots.insert(path.to_string(), item.clone());
            }
        }
        Some(_) => {
            return Err(CoreError::Validation(
                "invalid_discovery_registry: math-search.json field 'roots' must be an array"
                    .into(),
            ));
        }
    }
    if let Some(sessions_val) = doc_obj.get("sessions")
        && !sessions_val.is_object()
    {
        return Err(CoreError::Validation(
            "invalid_discovery_registry: math-search.json field 'sessions' must be an object"
                .into(),
        ));
    }
    let canon_root = fs::canonicalize(attack_root)
        .unwrap_or_else(|_| attack_root.to_path_buf())
        .display()
        .to_string();
    let identity = json!({
        "path": canon_root,
        "objective_id": state.objective_id,
        "contract_digest": state.contract_digest,
    });
    roots.insert(canon_root.clone(), identity.clone());
    if let Some(m) = doc.as_object_mut() {
        m.insert("schema_version".into(), json!(1));
        m.insert("roots".into(), Value::Array(roots.into_values().collect()));
        if let Some((sid, foc_id, focus_rev, is_retry)) = session_focus {
            let sessions = m
                .entry("sessions")
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .ok_or_else(|| CoreError::Validation("invalid sessions map".into()))?;
            // Workspace-wide cross-tree guard (P2-3): an idempotent retry of focus in tree A
            // must NEVER overwrite a session currently focused on a different attack tree B or
            // a newer focus revision in the same tree, while keeping top-level math-search.json
            // schema strictly {schema_version, roots, sessions}.
            let should_write_session = if is_retry {
                match sessions.get(sid) {
                    None => true,
                    Some(existing_sess) => {
                        let existing_root = existing_sess
                            .pointer("/target/root/path")
                            .and_then(Value::as_str);
                        let existing_rev = existing_sess
                            .pointer("/target/focus_rev")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        existing_root == Some(canon_root.as_str()) && existing_rev <= focus_rev
                    }
                }
            } else {
                true
            };
            if should_write_session {
                let generation_digest = compute_canonical_digest(&json!([sid, foc_id, focus_rev]))?;
                sessions.insert(
                    sid.to_string(),
                    json!({
                        "generation": generation_digest,
                        "target": {
                            "root": identity,
                            "focus_request_id": foc_id,
                            "focus_rev": focus_rev,
                        },
                    }),
                );
            }
        }
    }
    let _ = write_canonical_file(&reg_path, &doc, false)?;
    Ok(())
}

fn render_search_views(
    attack_root: &Path,
    workspace_root: &Path,
    state: &ControllerState,
) -> CoreResult<Value> {
    let mut md = format!(
        "# Search Tree (`{}`)\n\n- Proof status: `{}`\n- Execution status: `{}`\n- Revision: `{}`\n- Moves used: `{}`\n- Runs used: `{}`\n\n## Nodes\n\n",
        state.objective_id,
        state.proof_status,
        state.execution_status,
        state.revision,
        state.used_moves,
        state.used_runs,
    );
    let mut files = Vec::new();

    // Build deterministic parent -> children adjacency for indented hierarchical rendering.
    let mut children_map: BTreeMap<Option<String>, Vec<String>> = BTreeMap::new();
    for (nid, node) in &state.nodes {
        let parent_key = node
            .get("native_parent")
            .and_then(Value::as_str)
            .filter(|p| state.nodes.contains_key(*p))
            .map(str::to_string);
        children_map
            .entry(parent_key)
            .or_default()
            .push(nid.clone());
    }
    for kids in children_map.values_mut() {
        kids.sort();
    }
    let mut visited = BTreeSet::new();
    let mut stack: Vec<(String, usize)> = children_map
        .get(&None)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .rev()
        .map(|nid| (nid, 0usize))
        .collect();
    // Append any nodes whose native_parent did not exist in roots traversal so nothing is omitted.
    let mut ordered_nodes = Vec::new();
    while let Some((nid, depth)) = stack.pop() {
        if !visited.insert(nid.clone()) {
            continue;
        }
        ordered_nodes.push((nid.clone(), depth));
        if let Some(kids) = children_map.get(&Some(nid)) {
            for kid in kids.iter().rev() {
                stack.push((kid.clone(), depth + 1));
            }
        }
    }
    for nid in state.nodes.keys() {
        if visited.insert(nid.clone()) {
            ordered_nodes.push((nid.clone(), 0));
        }
    }

    for (nid, depth) in ordered_nodes {
        let node = &state.nodes[&nid];
        let slug = node["slug"].as_str().unwrap_or("");
        let status = node["status"].as_str().unwrap_or("");
        let method = node["method"].as_str().unwrap_or("");
        let indent = "  ".repeat(depth);
        md.push_str(&format!(
            "{indent}- `{nid}` (`{slug}`): `{status}` ({method})\n"
        ));

        let mut native_ancestors = Vec::new();
        let mut seen_anc = BTreeSet::from([nid.clone()]);
        let mut cur_parent = node.get("native_parent").and_then(Value::as_str);
        while let Some(pid) = cur_parent {
            if !seen_anc.insert(pid.to_string()) {
                break;
            }
            if let Some(pnode) = state.nodes.get(pid) {
                let pslug = pnode.get("slug").and_then(Value::as_str).unwrap_or("");
                native_ancestors.push(format!("`{pid}` (`{pslug}`)"));
                cur_parent = pnode.get("native_parent").and_then(Value::as_str);
            } else {
                break;
            }
        }
        let lp_obj = node.get("logical_parent").and_then(Value::as_object);
        let lp_str = node.get("logical_parent").and_then(Value::as_str);
        let lp_arr = node
            .get("logical_predecessors")
            .and_then(Value::as_array)
            .filter(|items| !items.is_empty());
        let mut logical_chain = Vec::new();
        if let Some(lp_id) = lp_str {
            let mut seen_lp = BTreeSet::from([nid.clone()]);
            let mut cur_lp = Some(lp_id);
            while let Some(lid) = cur_lp {
                if !seen_lp.insert(lid.to_string()) {
                    break;
                }
                if let Some(lnode) = state.nodes.get(lid) {
                    let lslug = lnode.get("slug").and_then(Value::as_str).unwrap_or("");
                    logical_chain.push(format!("`{lid}` (`{lslug}`)"));
                    cur_lp = lnode.get("logical_parent").and_then(Value::as_str);
                } else {
                    logical_chain.push(format!("`{lid}`"));
                    break;
                }
            }
        }
        if !native_ancestors.is_empty()
            || lp_obj.is_some()
            || !logical_chain.is_empty()
            || lp_arr.is_some()
        {
            let node_dir = attack_root.join(slug);
            fs::create_dir_all(&node_dir).map_err(|e| CoreError::format_io(&node_dir, e))?;
            let mut lineage = format!("# Lineage for `{slug}`\n\n");
            if !native_ancestors.is_empty() {
                lineage.push_str(&format!(
                    "- Native depth: `{}`\n- Native ancestors: {}\n",
                    native_ancestors.len(),
                    native_ancestors.join(" -> ")
                ));
            }
            if let Some(lp) = lp_obj {
                lineage.push_str(&format!(
                    "- Predecessor: `{}`\n- Checkpoint: `{}`\n- Relationship: `{}`\n",
                    lp.get("slug").and_then(Value::as_str).unwrap_or(""),
                    lp.get("checkpoint_id")
                        .and_then(Value::as_str)
                        .unwrap_or(""),
                    lp.get("relationship").and_then(Value::as_str).unwrap_or(""),
                ));
            } else if !logical_chain.is_empty() {
                lineage.push_str(&format!(
                    "- Logical ancestors: {}\n",
                    logical_chain.join(" -> ")
                ));
            }
            if let Some(preds) = lp_arr {
                lineage.push_str("\n## Logical Predecessors\n\n");
                for pred in preds {
                    if let Some(pobj) = pred.as_object() {
                        lineage.push_str(&format!(
                            "- `{}` (checkpoint: `{}`, relationship: `{}`)\n",
                            pobj.get("slug")
                                .or_else(|| pobj.get("node_id"))
                                .and_then(Value::as_str)
                                .unwrap_or(""),
                            pobj.get("checkpoint_id")
                                .and_then(Value::as_str)
                                .unwrap_or(""),
                            pobj.get("relationship")
                                .and_then(Value::as_str)
                                .unwrap_or(""),
                        ));
                    } else if let Some(ps) = pred.as_str() {
                        lineage.push_str(&format!("- `{ps}`\n"));
                    }
                }
            }
            let lpath = node_dir.join("LINEAGE.md");
            write_atomic_bytes(&lpath, lineage.as_bytes(), false)?;
            files.push(format!("{slug}/LINEAGE.md"));
        }
    }

    if !state.handoffs.is_empty() {
        md.push_str("\n## Spin-Off Handoffs\n\n");
        for (hid, ho) in &state.handoffs {
            let title = ho.get("title").and_then(Value::as_str).unwrap_or("");
            let path = ho.get("handoff_path").and_then(Value::as_str).unwrap_or("");
            let pstatus = ho
                .get("reported_proof_status")
                .and_then(Value::as_str)
                .unwrap_or("");
            md.push_str(&format!("- `{hid}`: {title} (`{pstatus}`, `{path}`)\n"));
        }
    }

    let tree_md_path = attack_root.join("SEARCH_TREE.md");
    write_atomic_bytes(&tree_md_path, md.as_bytes(), false)?;
    files.push("SEARCH_TREE.md".to_string());

    if attack_root.file_name().and_then(|n| n.to_str()) != Some("deliveries") {
        let out_dir = workspace_root.join("final").join("math");
        fs::create_dir_all(&out_dir).map_err(|e| CoreError::format_io(&out_dir, e))?;
        write_atomic_bytes(&out_dir.join("SUMMARY.md"), md.as_bytes(), false)?;
        files.push("final/math/SUMMARY.md".to_string());
    }
    let manifest = json!({
        "schema_version": 1,
        "objective_id": state.objective_id,
        "revision": state.revision,
        "files": files,
    });
    let _ = write_canonical_file(
        &attack_root.join(".search").join("output-views.json"),
        &manifest,
        false,
    )?;
    Ok(manifest)
}

fn resolve_acceptance_checkpoint_digest(
    state: &ControllerState,
    acc_id: &str,
    acc: &Value,
) -> CoreResult<String> {
    let ckpt_id = acc
        .get("checkpoint_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "attestation_checkpoint_missing: acceptance '{acc_id}' lacks checkpoint_id"
            ))
        })?;
    let ckpt = state.checkpoints.get(ckpt_id).ok_or_else(|| {
        CoreError::Validation(format!(
            "attestation_checkpoint_missing: acceptance '{acc_id}' references unknown checkpoint '{ckpt_id}'"
        ))
    })?;
    compute_checkpoint_canonical_digest(ckpt)
}

enum DeliveryVerificationScope<'a> {
    AllAttempt,
    ActiveClosure(&'a Value),
}

fn resolve_closure_witness_mode(state: &ControllerState) -> WitnessEligibilityMode {
    if state.closure_policy_version.unwrap_or(1) >= SEARCH_EVENT_POLICY_VERSION_V2 {
        WitnessEligibilityMode::StrictV2
    } else {
        WitnessEligibilityMode::HistoricalV1Closure
    }
}

fn collect_scoped_acceptance_ids(
    state: &ControllerState,
    scope: &DeliveryVerificationScope<'_>,
) -> CoreResult<BTreeSet<String>> {
    match scope {
        DeliveryVerificationScope::AllAttempt => Ok(state
            .acceptances
            .iter()
            .filter(|(_, acc)| acc.get("status").and_then(Value::as_str) == Some("accepted"))
            .map(|(id, _)| id.clone())
            .collect()),
        DeliveryVerificationScope::ActiveClosure(closure) => {
            let witness = validate_active_closure_witness(state, closure)?;
            Ok(witness.acceptance_ids.into_iter().collect())
        }
    }
}

fn propagate_inherited_acceptance_policies(
    state: &ControllerState,
    root_acc_id: &str,
    root_policy: &str,
    target: &mut BTreeMap<String, String>,
) -> CoreResult<()> {
    let canonical_root = canonicalize_proof_policy(root_policy);
    let mut queue: VecDeque<(String, &'static str)> = VecDeque::new();
    queue.push_back((root_acc_id.to_string(), canonical_root));
    while let Some((cur, incoming)) = queue.pop_front() {
        let Some(acc) = state.acceptances.get(&cur) else {
            continue;
        };
        let effective = resolve_effective_acceptance_policy(state, acc, incoming);
        if let Some(prev) = target.get(&cur)
            && resolve_proof_policy_rank(prev.as_str()) >= resolve_proof_policy_rank(effective)
        {
            continue;
        }
        target.insert(cur.clone(), effective.to_string());
        if let Some(acc_obj) = acc.as_object() {
            let deps = parse_strict_dependency_ids(acc_obj, &format!("acceptance '{cur}'"))?;
            for dep in deps {
                if dep != cur {
                    queue.push_back((dep, effective));
                }
            }
        }
    }
    Ok(())
}

fn collect_attempt_effective_acceptance_policies(
    state: &ControllerState,
    acceptance_ids: &BTreeSet<String>,
    fail_on_invalid_active_closure: bool,
) -> CoreResult<BTreeMap<String, String>> {
    let mut policies: BTreeMap<String, String> = BTreeMap::new();
    if let Some(active_cls) = resolve_active_closure(state) {
        match validate_active_closure_witness(state, active_cls) {
            Ok(witness) => {
                merge_stricter_acceptance_policies(&mut policies, &witness.acceptance_policies);
            }
            Err(err) if fail_on_invalid_active_closure => return Err(err),
            Err(_) => {}
        }
    } else if let Ok(Some(open_witness)) =
        compute_root_proof_witness_with_mode(state, WitnessEligibilityMode::StrictV2)
    {
        merge_stricter_acceptance_policies(&mut policies, &open_witness.acceptance_policies);
    }
    for acc_id in acceptance_ids {
        if let Some(acc) = state.acceptances.get(acc_id)
            && acc.get("status").and_then(Value::as_str) == Some("accepted")
        {
            let existing = policies
                .get(acc_id)
                .map(String::as_str)
                .unwrap_or("reviewed");
            let seed_pol = resolve_effective_acceptance_policy(state, acc, existing);
            propagate_inherited_acceptance_policies(state, acc_id, seed_pol, &mut policies)?;
        }
    }
    Ok(policies)
}

fn collect_contributing_proposal_reviews<'a>(
    state: &'a ControllerState,
    scoped_acceptance_ids: &BTreeSet<String>,
    include_all_non_retreated: bool,
) -> Vec<(String, String, &'a Value)> {
    // Collect exact proposal approval reviews that authorized owning nodes of scoped acceptances,
    // and for attempt-wide delivery cover EVERY non-retreated node exported in the attempt (P1-3).
    let mut contributing_node_ids = BTreeSet::new();
    for acc_id in scoped_acceptance_ids {
        if let Some(acc) = state.acceptances.get(acc_id)
            && acc.get("status").and_then(Value::as_str) == Some("accepted")
            && let Some(ckpt_id) = acc.get("checkpoint_id").and_then(Value::as_str)
            && let Some(ckpt) = state.checkpoints.get(ckpt_id)
            && let Some(nid) = ckpt.get("node_id").and_then(Value::as_str)
        {
            contributing_node_ids.insert(nid.to_string());
        }
    }
    if include_all_non_retreated {
        for (nid, node) in &state.nodes {
            if node.get("status").and_then(Value::as_str) != Some("retreated") {
                contributing_node_ids.insert(nid.clone());
            }
        }
    }

    let mut out = Vec::new();
    let mut seen_rev_ids = BTreeSet::new();
    for nid in contributing_node_ids {
        let Some(node) = state.nodes.get(&nid) else {
            continue;
        };
        let prop_id = node
            .get("proposal_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if let Some(ids) = node.get("approval_review_ids").and_then(Value::as_array) {
            for rid in ids.iter().filter_map(Value::as_str) {
                if seen_rev_ids.insert(rid.to_string())
                    && let Some(rv) = state.reviews.get(rid)
                {
                    out.push((prop_id.clone(), rid.to_string(), rv));
                }
            }
        } else {
            // Legacy v1 node fallback: use each reviewer's latest approving proposal review.
            let mut latest_by_reviewer: BTreeMap<String, (&str, &Value)> = BTreeMap::new();
            for (rid, rv) in &state.reviews {
                if rv.get("target_id").and_then(Value::as_str) == Some(prop_id.as_str())
                    && rv.get("kind").and_then(Value::as_str) == Some("proposal")
                    && let Some(rev_actor) = rv["reviewer"].get("id").and_then(Value::as_str)
                {
                    latest_by_reviewer.insert(normalize_actor_id(rev_actor), (rid.as_str(), rv));
                }
            }
            for (_, (rid, rv)) in latest_by_reviewer {
                if rv.get("decision").and_then(Value::as_str) == Some("approve")
                    && seen_rev_ids.insert(rid.to_string())
                {
                    out.push((prop_id.clone(), rid.to_string(), rv));
                }
            }
        }
    }
    out
}

fn resolve_active_closure(state: &ControllerState) -> Option<&Value> {
    if !matches!(state.proof_status.as_str(), "proved" | "disproved") {
        return None;
    }
    state.closure.as_ref()
}

fn collect_contributing_route_reviews<'a>(
    state: &'a ControllerState,
    scope: &DeliveryVerificationScope<'_>,
) -> Vec<(String, String, &'a Value)> {
    let mut route_ids = BTreeSet::new();
    match scope {
        DeliveryVerificationScope::ActiveClosure(cls) => {
            if let Some(rids) = cls
                .pointer("/support_graph/route_ids")
                .and_then(Value::as_array)
            {
                for rid in rids.iter().filter_map(Value::as_str) {
                    route_ids.insert(rid.to_string());
                }
            }
            // Also include routes from the independently reconstructed witness so historical v1
            // closures lacking `support_graph.route_ids` still verify contributing route reviews (P0-C).
            let mode = resolve_closure_witness_mode(state);
            if let Ok(Some(witness)) = compute_root_proof_witness_with_mode(state, mode) {
                for rid in witness.route_ids {
                    route_ids.insert(rid);
                }
            }
        }
        DeliveryVerificationScope::AllAttempt => {
            if let Some(cls) = resolve_active_closure(state)
                && let Some(rids) = cls
                    .pointer("/support_graph/route_ids")
                    .and_then(Value::as_array)
            {
                for rid in rids.iter().filter_map(Value::as_str) {
                    route_ids.insert(rid.to_string());
                }
            }
            for (rid, route) in &state.routes {
                if is_route_established(route) {
                    route_ids.insert(rid.clone());
                }
            }
        }
    }

    let mut out = Vec::new();
    let mut seen_rev_ids = BTreeSet::new();
    for rid in route_ids {
        let Some(route) = state.routes.get(&rid) else {
            continue;
        };
        // Mutually exclusive establishment: ignore legacy top-level fields when `establishment` exists (P1-D).
        let (est_kind, est_rev_id) = if let Some(est) = route.get("establishment") {
            (
                est.get("kind").and_then(Value::as_str),
                est.get("review_id").and_then(Value::as_str),
            )
        } else if route.get("acceptance_id").and_then(Value::as_str).is_some() {
            (Some("reduction_acceptance"), None)
        } else if let Some(rev_id) = route.get("review_id").and_then(Value::as_str) {
            (Some("route_review"), Some(rev_id))
        } else {
            (None, None)
        };
        if est_kind != Some("route_review") {
            continue;
        }
        let rev_id_opt = est_rev_id.map(str::to_string).or_else(|| {
            find_approving_result_review(state, &rid)
                .and_then(|rv| rv.get("id").and_then(Value::as_str))
                .map(str::to_string)
        });
        if let Some(rev_id) = rev_id_opt
            && seen_rev_ids.insert(rev_id.clone())
            && let Some(rv) = state.reviews.get(&rev_id)
        {
            out.push((rid, rev_id, rv));
        }
    }
    out
}

fn resolve_expected_formal_target_for_obligation(
    state: &ControllerState,
    ob_id: &str,
    ckpt_opt: Option<&Value>,
    acc_opt: Option<&Value>,
    required: bool,
) -> CoreResult<Option<Value>> {
    let ckpt_ft = ckpt_opt.and_then(|c| {
        c.pointer("/result_candidate/formal_target")
            .filter(|v| !v.is_null())
            .or_else(|| c.get("formal_target").filter(|v| !v.is_null()))
            .or_else(|| c.pointer("/claim/formal_target").filter(|v| !v.is_null()))
    });
    let acc_ft = acc_opt.and_then(|a| a.get("formal_target").filter(|v| !v.is_null()));
    let expected_outcome = acc_opt
        .and_then(|a| a.get("outcome").and_then(Value::as_str))
        .or_else(|| {
            ckpt_opt.and_then(|c| {
                c.pointer("/result_candidate/outcome")
                    .and_then(Value::as_str)
            })
        });
    let ob = state.obligations.get(ob_id);
    let ob_stmt = ob
        .and_then(|o| o.pointer("/claim/statement"))
        .and_then(Value::as_str);
    let ob_assumptions = ob
        .map(|_| resolve_obligation_assumption_ids(state, ob_id))
        .transpose()?;
    let expected_route_premises_opt = if expected_outcome == Some("reduction") {
        let rid_opt = ckpt_opt.and_then(|c| {
            c.get("route_id").and_then(Value::as_str).or_else(|| {
                c.pointer("/result_candidate/route_id")
                    .and_then(Value::as_str)
            })
        });
        match rid_opt {
            Some(rid) => Some(resolve_expected_route_premises(state, rid)?),
            None if required => {
                return Err(CoreError::Validation(
                    "reduction_route_required: lean-kernel reduction formal_target requires a checkpoint route_id".into(),
                ));
            }
            None => None,
        }
    } else {
        None
    };
    let chosen_raw = match (ckpt_ft, acc_ft) {
        (Some(c_ft), Some(a_ft)) => {
            let c_canon = canonicalize_formal_target_with_options(
                c_ft,
                FormalTargetCheckOptions {
                    expected_claim_statement: ob_stmt,
                    expected_assumptions: ob_assumptions.as_ref(),
                    expected_outcome,
                    expected_route_premises: expected_route_premises_opt.as_deref(),
                    allow_promoted_correspondence: false,
                },
            )?;
            let a_canon = canonicalize_formal_target_with_options(
                a_ft,
                FormalTargetCheckOptions {
                    expected_claim_statement: ob_stmt,
                    expected_assumptions: ob_assumptions.as_ref(),
                    expected_outcome,
                    expected_route_premises: expected_route_premises_opt.as_deref(),
                    allow_promoted_correspondence: true,
                },
            )?;
            if c_canon.get("formal_target_digest") != a_canon.get("formal_target_digest") {
                return Err(CoreError::Validation(
                    "evidence_formal_target_mismatch: acceptance formal_target disagrees with reviewed checkpoint formal_target".into(),
                ));
            }
            Some(a_canon)
        }
        (Some(c_ft), None) => {
            if required && acc_opt.is_some() {
                return Err(CoreError::Validation(
                    "evidence_formal_target_missing: lean-kernel acceptance is missing persisted formal_target".into(),
                ));
            }
            Some(canonicalize_formal_target_with_options(
                c_ft,
                FormalTargetCheckOptions {
                    expected_claim_statement: ob_stmt,
                    expected_assumptions: ob_assumptions.as_ref(),
                    expected_outcome,
                    expected_route_premises: expected_route_premises_opt.as_deref(),
                    allow_promoted_correspondence: false,
                },
            )?)
        }
        (None, Some(a_ft)) => {
            if required && ckpt_opt.is_some() {
                return Err(CoreError::Validation(
                    "evidence_formal_target_missing: reviewed checkpoint is missing formal_target for lean-kernel acceptance".into(),
                ));
            }
            Some(canonicalize_formal_target_with_options(
                a_ft,
                FormalTargetCheckOptions {
                    expected_claim_statement: ob_stmt,
                    expected_assumptions: ob_assumptions.as_ref(),
                    expected_outcome,
                    expected_route_premises: expected_route_premises_opt.as_deref(),
                    allow_promoted_correspondence: true,
                },
            )?)
        }
        (None, None) => {
            if required {
                return Err(CoreError::Validation(
                    "evidence_formal_target_missing: lean-kernel standing requires an explicit formal_target binding declaration and proposition".into(),
                ));
            }
            None
        }
    };
    if let (Some(ft), Some(acc)) = (&chosen_raw, acc_opt)
        && let Some(acc_corr) = acc
            .get("formal_correspondence_standing")
            .and_then(Value::as_str)
        && ft.get("correspondence_standing").and_then(Value::as_str) != Some(acc_corr)
    {
        return Err(CoreError::Validation(
            "evidence_formal_target_mismatch: acceptance formal_correspondence_standing disagrees with formal_target".into(),
        ));
    }
    Ok(chosen_raw)
}

fn verify_acceptance_live_step_evidence(
    attack_root: &Path,
    state: &ControllerState,
    acc_id: &str,
    acc: &Value,
    required_policy_override: Option<&str>,
    verifier_dir_opt: Option<&Path>,
) -> CoreResult<Vec<Value>> {
    let checkpoint_id = acc
        .get("checkpoint_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    let ckpt_opt = (!checkpoint_id.is_empty())
        .then(|| state.checkpoints.get(checkpoint_id))
        .flatten();
    let ev_digests_opt = acc.get("evidence_digests");
    let has_non_empty_digests =
        ev_digests_opt.is_some_and(|v| v.as_array().is_some_and(|arr| !arr.is_empty()));
    if !has_non_empty_digests {
        return Err(CoreError::Validation(format!(
            "evidence_missing: accepted record '{acc_id}' requires a non-empty evidence_digests array"
        )));
    }
    let Some(ev_digests) = ev_digests_opt else {
        return Ok(Vec::new());
    };
    let fallback_ckpt = json!({ "evidence_digests": ev_digests });
    let ckpt_ref = ckpt_opt.unwrap_or(&fallback_ckpt);
    let pinned_pointers = extract_optional_step_pointers(
        acc.pointer("/verified_step_evidence/entries"),
        "acceptance.verified_step_evidence.entries",
    )?;
    let (live_evidence, step_outcomes) = verify_checkpoint_step_evidence(
        attack_root,
        state,
        ckpt_ref,
        Some(ev_digests),
        pinned_pointers.as_deref(),
        verifier_dir_opt,
    )?;
    if let Some(expected_evidence) = acc
        .get("verified_step_evidence")
        .filter(|v| !v.is_null())
        .map(|v| serde_json::from_value::<VerifiedStepEvidence>(v.clone()))
        .transpose()
        .map_err(|e| {
            CoreError::Validation(format!(
                "evidence_drift: invalid verified_step_evidence on acceptance '{acc_id}': {e}"
            ))
        })?
        && live_evidence != expected_evidence
    {
        return Err(CoreError::Validation(format!(
            "evidence_drift: checkpoint '{checkpoint_id}' proof artifacts drifted since acceptance '{acc_id}'"
        )));
    }
    let ob_id = acc
        .get("obligation_id")
        .and_then(Value::as_str)
        .or_else(|| {
            ckpt_opt
                .and_then(|c| c.get("obligation_id"))
                .and_then(Value::as_str)
        })
        .unwrap_or("");
    let local_policy = state
        .obligations
        .get(ob_id)
        .and_then(|ob| ob.pointer("/claim/proof_policy"))
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "evidence_policy_invalid: unknown obligation '{ob_id}' or missing claim.proof_policy on acceptance '{acc_id}'"
            ))
        })?;
    let effective_policy = match required_policy_override {
        Some(override_pol) => select_stricter_proof_policy(override_pol, local_policy),
        None => local_policy,
    };
    let standard = acc.get("standard").and_then(Value::as_str).unwrap_or("");
    let is_v2_acc = state
        .acceptance_policy_versions
        .get(acc_id)
        .copied()
        .unwrap_or(1)
        >= SEARCH_EVENT_POLICY_VERSION_V2;
    let require_verification_receipt = is_v2_acc
        || matches!(effective_policy, "certificate" | "lean-kernel")
        || matches!(standard, "certificate" | "lean-kernel");
    let has_any_lean_step = step_outcomes
        .iter()
        .any(|o| o.result.get("kind").and_then(Value::as_str) == Some("lean"));
    let requires_formal_target =
        (effective_policy == "lean-kernel" || standard == "lean-kernel") && has_any_lean_step;
    let expected_formal_target = resolve_expected_formal_target_for_obligation(
        state,
        ob_id,
        ckpt_opt,
        Some(acc),
        requires_formal_target,
    )?;
    let computed_axiom = validate_step_evidence_against_policy(
        &step_outcomes,
        effective_policy,
        standard,
        require_verification_receipt,
        expected_formal_target.as_ref(),
    )?;
    if requires_formal_target
        && let Some(live_sem) = extract_matching_lean_step_formal_semantics(
            &step_outcomes,
            expected_formal_target.as_ref(),
        )?
        && let Some(persisted_sem) = acc.get("formal_semantics").filter(|v| !v.is_null())
        && *persisted_sem != live_sem
    {
        return Err(CoreError::Validation(format!(
            "evidence_formal_semantics_mismatch: acceptance '{acc_id}' persisted formal_semantics disagrees with live authenticated Lean step"
        )));
    }
    let persisted_axiom = acc.get("axiom_check_status").filter(|v| !v.is_null());
    let registry_records: Vec<Value> = step_outcomes
        .into_iter()
        .filter_map(|o| o.registry_record)
        .collect();
    match (persisted_axiom, computed_axiom) {
        (Some(raw), Some(expected)) if raw.as_str() == Some(expected.as_str()) => {
            Ok(registry_records)
        }
        (None, None) => Ok(registry_records),
        (persisted, expected) => Err(CoreError::Validation(format!(
            "evidence_axiom_status_drift: persisted={persisted:?} recomputed={:?}",
            expected.map(AxiomCheckStatus::as_str)
        ))),
    }
}

struct VerifiedDeliveredRouteReview {
    review_id: String,
    reviewer_id: String,
    packet_sha256: String,
    classification: Option<String>,
    strict_envelope: bool,
    attestation: VerifiedReviewAttestation,
}

fn verify_delivery_lineage_provenance(
    state: &ControllerState,
    resolver: &dyn AttestationResolver,
    scope: &DeliveryVerificationScope<'_>,
    scoped_acceptance_ids: &BTreeSet<String>,
) -> CoreResult<BTreeMap<String, VerifiedDeliveredRouteReview>> {
    let include_fallback = matches!(scope, DeliveryVerificationScope::AllAttempt);
    let contributing_proposals =
        collect_contributing_proposal_reviews(state, scoped_acceptance_ids, include_fallback);
    let contributing_route_reviews = collect_contributing_route_reviews(state, scope);
    // First pass: check declared/isolated standing across proposals, routes, acceptances, and closure so exact codes fire.
    for (prop_id, rev_id, rv) in &contributing_proposals {
        let standing = rv.get("standing").and_then(Value::as_str);
        if standing == Some(STANDING_ISOLATED_SAME_FAMILY_REVIEW)
            || classify_review_provenance(rv, true)? == MathReviewProvenance::IsolatedSameFamily
        {
            return Err(CoreError::Validation(format!(
                "isolated_same_family_delivery_unsupported: admitted proposal '{prop_id}' relies on isolated same-family review '{rev_id}'"
            )));
        }
        if standing == Some(STANDING_LOCAL_UNATTESTED_REVIEW) {
            return Err(CoreError::Validation(format!(
                "local_unattested_review_refused: admitted proposal '{prop_id}' review '{rev_id}' is locally unattested and cannot be delivered"
            )));
        }
    }
    for (route_id, rev_id, rv) in &contributing_route_reviews {
        let standing = rv.get("standing").and_then(Value::as_str);
        if standing == Some(STANDING_ISOLATED_SAME_FAMILY_REVIEW)
            || classify_review_provenance(rv, true)? == MathReviewProvenance::IsolatedSameFamily
        {
            return Err(CoreError::Validation(format!(
                "isolated_same_family_delivery_unsupported: established route '{route_id}' relies on isolated same-family review '{rev_id}'"
            )));
        }
        if standing == Some(STANDING_LOCAL_UNATTESTED_REVIEW) {
            return Err(CoreError::Validation(format!(
                "local_unattested_review_refused: established route '{route_id}' review '{rev_id}' is locally unattested and cannot be delivered"
            )));
        }
    }
    for acc_id in scoped_acceptance_ids {
        let Some(acc) = state.acceptances.get(acc_id) else {
            continue;
        };
        if acc.get("status").and_then(Value::as_str) != Some("accepted") {
            return Err(CoreError::Validation(format!(
                "closure_support_invalid: contributing acceptance '{acc_id}' is not accepted"
            )));
        }
        let standing = acc.get("standing").and_then(Value::as_str);
        if standing == Some(STANDING_ISOLATED_SAME_FAMILY_REVIEW)
            || classify_review_provenance(acc.get("review").unwrap_or(&Value::Null), true)?
                == MathReviewProvenance::IsolatedSameFamily
        {
            return Err(CoreError::Validation(format!(
                "isolated_same_family_delivery_unsupported: acceptance '{acc_id}' relies on isolated same-family subagent review and cannot be delivered to a parent research store"
            )));
        }
        if standing == Some(STANDING_LOCAL_UNATTESTED_REVIEW) {
            return Err(CoreError::Validation(format!(
                "local_unattested_review_refused: acceptance '{acc_id}' cannot be delivered"
            )));
        }
    }
    let closure_to_check = match scope {
        DeliveryVerificationScope::ActiveClosure(cls) => Some(*cls),
        DeliveryVerificationScope::AllAttempt => resolve_active_closure(state),
    };
    if let Some(closure) = closure_to_check {
        let standing = closure.get("standing").and_then(Value::as_str);
        if standing == Some(STANDING_ISOLATED_SAME_FAMILY_REVIEW)
            || classify_review_provenance(closure.get("review").unwrap_or(&Value::Null), true)?
                == MathReviewProvenance::IsolatedSameFamily
        {
            return Err(CoreError::Validation(
                "isolated_same_family_delivery_unsupported: closure relies on isolated same-family review".into(),
            ));
        }
        if standing == Some(STANDING_LOCAL_UNATTESTED_REVIEW) {
            return Err(CoreError::Validation(
                "local_unattested_review_refused: closure cannot be delivered".into(),
            ));
        }
    }

    // Second pass: positively resolve every contributing proposal approval and route review against destination store (P0-4, P1-8, P1-F).
    for (prop_id, rev_id, rv) in contributing_proposals {
        let (reviewer_id, att_id) =
            extract_reviewer_credentials(rv, &format!("proposal '{prop_id}' review '{rev_id}'"))?;
        if !att_id.starts_with(REVIEW_ASSIGNMENT_ATTESTATION_PREFIX_STR) {
            return Err(CoreError::Validation(format!(
                "local_unattested_review_refused: proposal '{prop_id}' review '{rev_id}' lacks a review-assignment attestation"
            )));
        }
        let pkt_sha = compute_target_review_packet_digest(state, Some(&prop_id))?;
        let is_v2 = state
            .review_policy_versions
            .get(&rev_id)
            .copied()
            .unwrap_or(1)
            >= SEARCH_EVENT_POLICY_VERSION_V2;
        let lookup = AttestationLookup {
            attestation_id: att_id,
            reviewer_id,
            role: "proposal",
            target_id: &prop_id,
            objective_id: state.objective_id.as_str(),
            checkpoint_sha256: "",
            packet_sha256: &pkt_sha,
            contract_digest: state.contract_digest.as_str(),
            require_strict_envelope: is_v2,
        };
        let verified = resolver.resolve_review_attestation(&lookup)?;
        verify_review_against_attestation_output(
            rv,
            &verified,
            &lookup,
            &format!("proposal '{prop_id}' review '{rev_id}'"),
        )?;
        if let Some(detail) = check_persisted_attestation_metadata(rv, &verified, is_v2, is_v2) {
            return Err(CoreError::Validation(format!(
                "attestation_drift: proposal '{prop_id}' review '{rev_id}': {detail}"
            )));
        }
    }
    let mut verified_route_reviews: BTreeMap<String, VerifiedDeliveredRouteReview> =
        BTreeMap::new();
    for (route_id, rev_id, rv) in contributing_route_reviews {
        let (reviewer_id, att_id) =
            extract_reviewer_credentials(rv, &format!("route '{route_id}' review '{rev_id}'"))?;
        if !att_id.starts_with(REVIEW_ASSIGNMENT_ATTESTATION_PREFIX_STR) {
            return Err(CoreError::Validation(format!(
                "local_unattested_review_refused: established route '{route_id}' review '{rev_id}' lacks a review-assignment attestation"
            )));
        }
        let pkt_sha = compute_target_review_packet_digest(state, Some(&route_id))?;
        let is_v2 = state
            .review_policy_versions
            .get(&rev_id)
            .copied()
            .unwrap_or(1)
            >= SEARCH_EVENT_POLICY_VERSION_V2;
        let lookup = AttestationLookup {
            attestation_id: att_id,
            reviewer_id,
            role: "result",
            target_id: &route_id,
            objective_id: state.objective_id.as_str(),
            checkpoint_sha256: "",
            packet_sha256: &pkt_sha,
            contract_digest: state.contract_digest.as_str(),
            require_strict_envelope: is_v2,
        };
        let verified = resolver.resolve_review_attestation(&lookup)?;
        verify_review_against_attestation_output(
            rv,
            &verified,
            &lookup,
            &format!("route '{route_id}' review '{rev_id}'"),
        )?;
        if let Some(detail) = check_persisted_attestation_metadata(rv, &verified, is_v2, is_v2) {
            return Err(CoreError::Validation(format!(
                "attestation_drift: route '{route_id}' review '{rev_id}': {detail}"
            )));
        }
        verified_route_reviews.insert(
            route_id,
            VerifiedDeliveredRouteReview {
                review_id: rev_id,
                reviewer_id: reviewer_id.to_string(),
                packet_sha256: pkt_sha,
                classification: rv
                    .get("classification")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                strict_envelope: is_v2,
                attestation: verified,
            },
        );
    }
    Ok(verified_route_reviews)
}

struct VerifiedDeliveryLineage {
    assignments: BTreeMap<String, VerifiedReviewAttestation>,
    route_reviews: BTreeMap<String, VerifiedDeliveredRouteReview>,
    step_verifications: BTreeMap<String, Value>,
}

fn verify_accepted_attestations(
    attack_root: &Path,
    state: &ControllerState,
    resolver: &dyn AttestationResolver,
    scope: &DeliveryVerificationScope<'_>,
    verifier_dir_opt: Option<&Path>,
) -> CoreResult<VerifiedDeliveryLineage> {
    let scoped_acceptance_ids = collect_scoped_acceptance_ids(state, scope)?;
    let verified_route_reviews =
        verify_delivery_lineage_provenance(state, resolver, scope, &scoped_acceptance_ids)?;
    let closure_witness_policies = match scope {
        DeliveryVerificationScope::ActiveClosure(closure) => {
            validate_active_closure_witness(state, closure)?.acceptance_policies
        }
        DeliveryVerificationScope::AllAttempt => {
            collect_attempt_effective_acceptance_policies(state, &scoped_acceptance_ids, true)?
        }
    };
    let fallback_root_policy = match scope {
        DeliveryVerificationScope::ActiveClosure(_) => {
            Some(resolve_obligation_policy(state, "obligation-000001"))
        }
        DeliveryVerificationScope::AllAttempt => None,
    };
    let mut verified_assignments = BTreeMap::new();
    let mut step_verifications = BTreeMap::new();
    for acc_id in &scoped_acceptance_ids {
        let Some(acc) = state.acceptances.get(acc_id) else {
            continue;
        };
        if acc.get("status").and_then(Value::as_str) != Some("accepted") {
            continue;
        }
        let is_v2 = state
            .acceptance_policy_versions
            .get(acc_id)
            .copied()
            .unwrap_or(1)
            >= SEARCH_EVENT_POLICY_VERSION_V2;
        let effective_policy_override = closure_witness_policies
            .get(acc_id)
            .map(String::as_str)
            .or(fallback_root_policy);
        // Always revalidate live step evidence for every acceptance participating in a new delivery,
        // including historical v1 acceptances, using exact transitive effective policies (P0-3, P1-3).
        let verified_steps = verify_acceptance_live_step_evidence(
            attack_root,
            state,
            acc_id,
            acc,
            effective_policy_override,
            verifier_dir_opt,
        )?;
        for step_rec in verified_steps {
            if let Some(rsha) = step_rec.get("receipt_sha256").and_then(Value::as_str) {
                step_verifications.insert(rsha.to_string(), step_rec);
            }
        }
        let review = acc.get("review").unwrap_or(&Value::Null);
        let (reviewer_id, attestation_id) =
            extract_reviewer_credentials(review, &format!("acceptance '{acc_id}'"))?;
        let checkpoint_id = acc
            .get("checkpoint_id")
            .and_then(Value::as_str)
            .unwrap_or("");
        let checkpoint_sha256 = resolve_acceptance_checkpoint_digest(state, acc_id, acc)?;
        let lookup = AttestationLookup {
            attestation_id,
            reviewer_id,
            role: "result",
            target_id: checkpoint_id,
            objective_id: state.objective_id.as_str(),
            checkpoint_sha256: &checkpoint_sha256,
            packet_sha256: &checkpoint_sha256,
            contract_digest: state.contract_digest.as_str(),
            require_strict_envelope: is_v2,
        };
        let verified = resolver.resolve_review_attestation(&lookup)?;
        verify_review_against_attestation_output(
            review,
            &verified,
            &lookup,
            &format!("acceptance '{acc_id}'"),
        )?;
        verify_persisted_acceptance_attestation_details(acc_id, acc, &verified, is_v2)?;
        verified_assignments.insert(acc_id.clone(), verified);
    }
    let closure_to_verify = match scope {
        DeliveryVerificationScope::ActiveClosure(cls) => Some(*cls),
        DeliveryVerificationScope::AllAttempt => resolve_active_closure(state),
    };
    if let Some(closure) = closure_to_verify {
        let review = closure.get("review").unwrap_or(&Value::Null);
        let (reviewer_id, att_id) = extract_reviewer_credentials(review, "closure")?;
        let pkt_sha =
            compute_target_review_packet_digest(state, Some(state.objective_id.as_str()))?;
        let is_v2 = state.closure_policy_version.unwrap_or(1) >= SEARCH_EVENT_POLICY_VERSION_V2;
        let lookup = AttestationLookup {
            attestation_id: att_id,
            reviewer_id,
            role: "result",
            target_id: state.objective_id.as_str(),
            objective_id: state.objective_id.as_str(),
            checkpoint_sha256: "",
            packet_sha256: &pkt_sha,
            contract_digest: state.contract_digest.as_str(),
            require_strict_envelope: is_v2,
        };
        let verified_cls = resolver.resolve_review_attestation(&lookup)?;
        verify_review_against_attestation_output(review, &verified_cls, &lookup, "closure")?;
        if let Some(detail) =
            check_persisted_attestation_metadata(closure, &verified_cls, is_v2, is_v2)
        {
            return Err(CoreError::Validation(format!(
                "attestation_drift: closure: {detail}"
            )));
        }
    }
    Ok(VerifiedDeliveryLineage {
        assignments: verified_assignments,
        route_reviews: verified_route_reviews,
        step_verifications,
    })
}

const DELIVERY_MAX_REVISION_RETRIES: usize = 4;

type DeliveryVerifiedHook<'a> = dyn Fn(u64, usize) -> CoreResult<()> + 'a;

/// Verifies incoming authenticated step verification records against any already-pinned
/// `native_step_verification` records in `snap` BEFORE entering any store receipt fast path (P1-1).
fn verify_incoming_step_verifications_against_snapshot(
    snap: &StoreSnapshot,
    canon_root: &str,
    objective_id: &str,
    verified_steps: &BTreeMap<String, Value>,
) -> CoreResult<()> {
    for (rsha, step_rec) in verified_steps {
        let step_key = compute_native_step_verification_key(canon_root, objective_id, rsha)?;
        if let Some(existing) = snap.get_record("native_step_verification", &step_key) {
            let existing_core = extract_signed_step_verification_core(existing)?;
            let incoming_core = extract_signed_step_verification_core(step_rec)?;
            if encode_canonical_json(&existing_core)? != encode_canonical_json(&incoming_core)?
                || existing.get("issuance_mac_sha256") != step_rec.get("issuance_mac_sha256")
            {
                return Err(CoreError::Validation(format!(
                    "evidence_verifier_record_conflict: existing native_step_verification '{step_key}' disagrees with incoming authenticated verification record"
                )));
            }
        }
    }
    Ok(())
}

fn deliver_attempt_records(
    attack_root: &Path,
    state: &ControllerState,
    target_workspace: &Path,
    spec: &Map<String, Value>,
    on_delivery_verified: Option<&DeliveryVerifiedHook<'_>>,
    verifier_dir_opt: Option<&Path>,
) -> CoreResult<Value> {
    // Pass v2 effective policy explicitly so the first post-migration deliver-attempt on a v1
    // journal omits invalidated historical closures while keeping active v1 closures intact (P2-D).
    let mut summary =
        build_attempt_summary_for_policy(attack_root, state, SEARCH_EVENT_POLICY_VERSION_V2)?;
    apply_attempt_authoring_provenance(&mut summary, state, Some(spec))?;
    let summary_digest = compute_canonical_digest(&summary)?;
    let canon_root = fs::canonicalize(attack_root)
        .unwrap_or_else(|_| attack_root.to_path_buf())
        .display()
        .to_string();
    let current_key = compute_canonical_digest(&json!({
        "attack_root": canon_root,
        "objective_id": state.objective_id,
    }))?;
    let store = ResearchStore::open(target_workspace, false)?;
    let provenance = json!({
        "source": "operator",
        "actor_id": "search-controller",
        "delivery_integrity_id": DELIVERY_ATTEMPT_INTEGRITY_ID,
    });

    // Verify entire contributing lineage against ONE pinned destination snapshot and commit
    // with its exact expected revision, rerunning verification on revision conflict (P1-12).
    for attempt_idx in 0..=DELIVERY_MAX_REVISION_RETRIES {
        let snap = store.load_snapshot()?;
        let resolver = WorkspaceAttestationResolver::with_pinned_snapshot(&store, &snap);
        let verified_lineage = verify_accepted_attestations(
            attack_root,
            state,
            &resolver,
            &DeliveryVerificationScope::AllAttempt,
            verifier_dir_opt,
        )?;
        let verified_assignments = verified_lineage.assignments;
        let verified_route_reviews = verified_lineage.route_reviews;
        let verified_step_records = verified_lineage.step_verifications;
        verify_incoming_step_verifications_against_snapshot(
            &snap,
            &canon_root,
            &state.objective_id,
            &verified_step_records,
        )?;
        if let Some(hook) = on_delivery_verified {
            hook(snap.revision, attempt_idx)?;
        }
        let req_id = if snap
            .receipts
            .contains_key(&format!("native-attempt:{summary_digest}"))
        {
            format!(
                "native-attempt:{summary_digest}:current:{}",
                snap.revision + 1
            )
        } else {
            format!("native-attempt:{summary_digest}")
        };
        let now = Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
        let mut attempt_rec = summary.as_object().cloned().unwrap_or_default();
        attempt_rec.insert("provenance".into(), provenance.clone());
        attempt_rec.insert("recorded_at".into(), Value::String(now));

        match store.mutate_with_revision(
            "native_math.deliver_attempt",
            json!({"digest": summary_digest}),
            Some(snap.revision),
            &req_id,
            |tx, rev| {
                let mut with_rev = attempt_rec.clone();
                with_rev.insert("recorded_revision".into(), json!(rev));
                if tx.get_record("native_attempt", &summary_digest).is_none() {
                    put_immutable_record(
                        tx,
                        "native_attempt",
                        &summary_digest,
                        Value::Object(with_rev),
                    )?;
                }
                tx.put_record(
                    "native_attempt_current",
                    &current_key,
                    json!({
                        "attack_root": canon_root,
                        "objective_id": state.objective_id,
                        "native_attempt_digest": summary_digest,
                        "summary_policy_version": SUMMARY_POLICY_VERSION_V2,
                        "recorded_revision": rev,
                    }),
                )?;
                for (acc_id, acc) in &state.acceptances {
                    let Some(verified) = verified_assignments.get(acc_id) else {
                        continue;
                    };
                    let acc_dig = compute_canonical_digest(acc)?;
                    let link_key = compute_canonical_digest(&json!({
                        "attack_root": canon_root,
                        "objective_id": state.objective_id,
                        "acceptance_digest": acc_dig,
                    }))?;
                    if tx
                        .get_record("native_acceptance_review", &link_key)
                        .is_none()
                    {
                        let checkpoint_sha256 =
                            resolve_acceptance_checkpoint_digest(state, acc_id, acc)?;
                        let is_v2_acc = state
                            .acceptance_policy_versions
                            .get(acc_id)
                            .copied()
                            .unwrap_or(1)
                            >= SEARCH_EVENT_POLICY_VERSION_V2;
                        let review_obj = acc.get("review").unwrap_or(&Value::Null);
                        let (reviewer_id, _) = extract_reviewer_credentials(
                            review_obj,
                            &format!("acceptance '{acc_id}'"),
                        )?;
                        let mut review_meta = Map::new();
                        review_meta.insert(
                            "assignment_id".into(),
                            Value::String(verified.assignment_id.clone()),
                        );
                        review_meta.insert(
                            "invocation_id".into(),
                            Value::String(verified.invocation_id.clone()),
                        );
                        if let Some(ref out_dig) = verified.output_digest {
                            review_meta
                                .insert("output_digest".into(), Value::String(out_dig.clone()));
                        }
                        review_meta
                            .insert("reviewer_id".into(), Value::String(reviewer_id.to_string()));
                        review_meta
                            .insert("checkpoint_sha256".into(), Value::String(checkpoint_sha256));
                        review_meta.insert(
                            "contract_digest".into(),
                            Value::String(state.contract_digest.clone()),
                        );
                        review_meta.insert("strict_envelope".into(), Value::Bool(is_v2_acc));
                        review_meta.insert(
                            "summary_policy_version".into(),
                            json!(SUMMARY_POLICY_VERSION_V2),
                        );
                        put_immutable_record(
                            tx,
                            "native_acceptance_review",
                            &link_key,
                            json!({
                                "attack_root": canon_root,
                                "objective_id": state.objective_id,
                                "acceptance_digest": acc_dig,
                                "acceptance_id": acc["id"],
                                "checkpoint_id": acc["checkpoint_id"],
                                "evidence_digests": acc["evidence_digests"],
                                "review": Value::Object(review_meta),
                                "provenance": provenance,
                            }),
                        )?;
                    }
                }
                for (route_id, verified_rr) in &verified_route_reviews {
                    let Some(route_val) = state.routes.get(route_id) else {
                        continue;
                    };
                    let route_dig = compute_canonical_digest(route_val)?;
                    let route_link_key = compute_canonical_digest(&json!({
                        "attack_root": canon_root,
                        "objective_id": state.objective_id,
                        "route_id": route_id,
                        "review_id": verified_rr.review_id,
                        "route_digest": route_dig,
                    }))?;
                    if tx
                        .get_record("native_route_review", &route_link_key)
                        .is_none()
                    {
                        let mut rr_meta = Map::new();
                        rr_meta.insert(
                            "assignment_id".into(),
                            Value::String(verified_rr.attestation.assignment_id.clone()),
                        );
                        rr_meta.insert(
                            "invocation_id".into(),
                            Value::String(verified_rr.attestation.invocation_id.clone()),
                        );
                        if let Some(ref out_dig) = verified_rr.attestation.output_digest {
                            rr_meta.insert("output_digest".into(), Value::String(out_dig.clone()));
                        }
                        rr_meta.insert(
                            "reviewer_id".into(),
                            Value::String(verified_rr.reviewer_id.clone()),
                        );
                        rr_meta.insert(
                            "packet_sha256".into(),
                            Value::String(verified_rr.packet_sha256.clone()),
                        );
                        rr_meta.insert(
                            "contract_digest".into(),
                            Value::String(state.contract_digest.clone()),
                        );
                        if let Some(ref cls) = verified_rr.classification {
                            rr_meta.insert("classification".into(), Value::String(cls.clone()));
                        }
                        rr_meta.insert(
                            "strict_envelope".into(),
                            Value::Bool(verified_rr.strict_envelope),
                        );
                        rr_meta.insert(
                            "summary_policy_version".into(),
                            json!(SUMMARY_POLICY_VERSION_V2),
                        );
                        put_immutable_record(
                            tx,
                            "native_route_review",
                            &route_link_key,
                            json!({
                                "attack_root": canon_root,
                                "objective_id": state.objective_id,
                                "route_id": route_id,
                                "review_id": verified_rr.review_id,
                                "route_digest": route_dig,
                                "review": Value::Object(rr_meta),
                                "provenance": provenance,
                            }),
                        )?;
                    }
                }
                for (rsha, step_rec) in &verified_step_records {
                    let step_key = compute_native_step_verification_key(
                        &canon_root,
                        &state.objective_id,
                        rsha,
                    )?;
                    if let Some(existing) = tx.get_record("native_step_verification", &step_key) {
                        let existing_core = extract_signed_step_verification_core(existing)?;
                        let incoming_core = extract_signed_step_verification_core(step_rec)?;
                        if encode_canonical_json(&existing_core)?
                            != encode_canonical_json(&incoming_core)?
                            || existing.get("issuance_mac_sha256")
                                != step_rec.get("issuance_mac_sha256")
                        {
                            return Err(CoreError::Validation(format!(
                                "evidence_verifier_record_conflict: existing native_step_verification '{step_key}' disagrees with incoming authenticated verification record"
                            )));
                        }
                    } else {
                        let mut stored_step = step_rec.as_object().cloned().unwrap_or_default();
                        stored_step.insert("attack_root".into(), Value::String(canon_root.clone()));
                        stored_step.insert(
                            "objective_id".into(),
                            Value::String(state.objective_id.clone()),
                        );
                        stored_step.insert("provenance".into(), provenance.clone());
                        put_immutable_record(
                            tx,
                            "native_step_verification",
                            &step_key,
                            Value::Object(stored_step),
                        )?;
                    }
                }
                Ok(json!({"native_attempt_digest": summary_digest}))
            },
        ) {
            Ok(_) => {
                return Ok(json!({
                    "objective_id": state.objective_id,
                    "attack_root": canon_root,
                    "native_attempt_digest": summary_digest,
                    "workspace": target_workspace.display().to_string(),
                    "state": summary["state"],
                    "summary": summary,
                }));
            }
            Err(CoreError::Validation(msg))
                if msg.starts_with("stale_revision:")
                    && attempt_idx < DELIVERY_MAX_REVISION_RETRIES =>
            {
                continue;
            }
            Err(err) => return Err(err),
        }
    }
    Err(CoreError::Validation(format!(
        "contention_retry_exhausted: native_math.deliver_attempt exceeded {DELIVERY_MAX_REVISION_RETRIES} retries"
    )))
}

fn deliver_closure_record(
    attack_root: &Path,
    state: &ControllerState,
    target_workspace: &Path,
    on_delivery_verified: Option<&DeliveryVerifiedHook<'_>>,
    verifier_dir_opt: Option<&Path>,
) -> CoreResult<Value> {
    if !matches!(state.proof_status.as_str(), "proved" | "disproved")
        || state.execution_status != "resolved"
    {
        return Err(CoreError::Validation(
            "deliver-closure requires proved/disproved proof_status and resolved execution_status"
                .into(),
        ));
    }
    let closure = state
        .closure
        .as_ref()
        .ok_or_else(|| CoreError::Validation("missing objective closure record".into()))?;
    let closure_standing = closure.get("standing").and_then(Value::as_str);
    if closure_standing == Some(STANDING_ISOLATED_SAME_FAMILY_REVIEW) {
        return Err(CoreError::Validation(
            "isolated_same_family_delivery_unsupported: closure relies on isolated same-family subagent review and cannot be delivered".into(),
        ));
    }
    if closure_standing == Some(STANDING_LOCAL_UNATTESTED_REVIEW) {
        return Err(CoreError::Validation(
            "local_unattested_review_refused: closure cannot be delivered".into(),
        ));
    }
    let review = closure.get("review").unwrap_or(&Value::Null);
    let (_, att_id) = extract_reviewer_credentials(review, "closure")?;
    if !att_id.starts_with(REVIEW_ASSIGNMENT_ATTESTATION_PREFIX_STR) {
        return Err(CoreError::Validation(
            "closure review reviewer.attestation_id must begin with 'review-assignment:'".into(),
        ));
    }
    let store = ResearchStore::open(target_workspace, false)?;
    let cls_digest = compute_canonical_digest(closure)?;
    let canon_root = fs::canonicalize(attack_root)
        .unwrap_or_else(|_| attack_root.to_path_buf())
        .display()
        .to_string();
    let rec = json!({
        "schema_version": 1,
        "objective_id": state.objective_id,
        "attack_root": canon_root,
        "contract": state.contract,
        "closure": closure,
        "provenance": {
            "source": "operator",
            "actor_id": "search-controller",
            "delivery_integrity_id": DELIVERY_CLOSURE_INTEGRITY_ID,
        },
    });
    for attempt_idx in 0..=DELIVERY_MAX_REVISION_RETRIES {
        let snap = store.load_snapshot()?;
        let resolver = WorkspaceAttestationResolver::with_pinned_snapshot(&store, &snap);
        // Verify ONLY the active closure's exact contributing lineage + live step evidence against
        // this exact pinned snapshot before revision-checked commit (P1-C, P1-12).
        let verified_cls_lineage = verify_accepted_attestations(
            attack_root,
            state,
            &resolver,
            &DeliveryVerificationScope::ActiveClosure(closure),
            verifier_dir_opt,
        )?;
        let verified_cls_steps = verified_cls_lineage.step_verifications;
        verify_incoming_step_verifications_against_snapshot(
            &snap,
            &canon_root,
            &state.objective_id,
            &verified_cls_steps,
        )?;
        if let Some(hook) = on_delivery_verified {
            hook(snap.revision, attempt_idx)?;
        }
        // P1-1: Use revision-qualified request ID on repeated closure deliveries so new
        // delivery requests never silently short-circuit past destination conflict checks.
        let cls_req_id = if snap
            .receipts
            .contains_key(&format!("native-closure:{cls_digest}"))
        {
            format!("native-closure:{cls_digest}:reverify:{}", snap.revision + 1)
        } else {
            format!("native-closure:{cls_digest}")
        };
        match store.mutate_with_revision(
            "native_math.deliver_closure",
            json!({"digest": cls_digest}),
            Some(snap.revision),
            &cls_req_id,
            |tx, _| {
                if tx.get_record("native_closure", &cls_digest).is_none() {
                    put_immutable_record(tx, "native_closure", &cls_digest, rec.clone())?;
                }
                for (rsha, step_rec) in &verified_cls_steps {
                    let step_key = compute_native_step_verification_key(
                        &canon_root,
                        &state.objective_id,
                        rsha,
                    )?;
                    if let Some(existing) = tx.get_record("native_step_verification", &step_key) {
                        let existing_core = extract_signed_step_verification_core(existing)?;
                        let incoming_core = extract_signed_step_verification_core(step_rec)?;
                        if encode_canonical_json(&existing_core)?
                            != encode_canonical_json(&incoming_core)?
                            || existing.get("issuance_mac_sha256")
                                != step_rec.get("issuance_mac_sha256")
                        {
                            return Err(CoreError::Validation(format!(
                                "evidence_verifier_record_conflict: existing native_step_verification '{step_key}' disagrees with incoming authenticated verification record"
                            )));
                        }
                    } else {
                        let mut stored_step = step_rec.as_object().cloned().unwrap_or_default();
                        stored_step.insert("attack_root".into(), Value::String(canon_root.clone()));
                        stored_step.insert(
                            "objective_id".into(),
                            Value::String(state.objective_id.clone()),
                        );
                        put_immutable_record(
                            tx,
                            "native_step_verification",
                            &step_key,
                            Value::Object(stored_step),
                        )?;
                    }
                }
                Ok(json!({"native_closure_digest": cls_digest}))
            },
        ) {
            Ok(_) => {
                return Ok(json!({
                    "objective_id": state.objective_id,
                    "attack_root": canon_root,
                    "native_closure_digest": cls_digest,
                    "workspace": target_workspace.display().to_string(),
                }));
            }
            Err(CoreError::Validation(msg))
                if msg.starts_with("stale_revision:")
                    && attempt_idx < DELIVERY_MAX_REVISION_RETRIES =>
            {
                continue;
            }
            Err(err) => return Err(err),
        }
    }
    Err(CoreError::Validation(format!(
        "contention_retry_exhausted: native_math.deliver_closure exceeded {DELIVERY_MAX_REVISION_RETRIES} retries"
    )))
}

struct AuditAttestationTarget<'a> {
    record_id: &'a str,
    target_id: &'a str,
    objective_id: &'a str,
    context_label: String,
    review: &'a Value,
    standing: Option<&'a str>,
    persisted_record: Option<&'a Value>,
    require_persisted_metadata: bool,
    require_strict_envelope: bool,
    require_output_digest: bool,
    historical_packet_sha256: Option<&'a str>,
    checkpoint_sha256: CoreResult<String>,
}

fn verify_acceptance_formal_correspondence_against_attestation(
    acc_id: &str,
    acc: &Value,
    verified: &VerifiedReviewAttestation,
) -> CoreResult<()> {
    let Some(acc_ft) = acc.get("formal_target").filter(|v| !v.is_null()) else {
        return Ok(());
    };
    let acc_corr = acc_ft
        .get("correspondence_standing")
        .and_then(Value::as_str)
        .or_else(|| {
            acc.get("formal_correspondence_standing")
                .and_then(Value::as_str)
        });
    if acc_corr != Some(FORMAL_CORRESPONDENCE_REVIEW_ATTESTED) {
        return Ok(());
    }
    let expected_dig = acc_ft
        .get("formal_target_digest")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "evidence_formal_correspondence_unattested: acceptance '{acc_id}' missing formal_target_digest"
            ))
        })?;
    let expected_assumps: Vec<String> = acc_ft
        .get("assumption_ids")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "evidence_formal_correspondence_unattested: acceptance '{acc_id}' formal_target.assumption_ids must be an array"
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
                        "evidence_formal_correspondence_unattested: acceptance '{acc_id}' formal_target.assumption_ids contains invalid element"
                    ))
                })
        })
        .collect::<CoreResult<Vec<String>>>()?;
    let fc = verified
        .output_formal_correspondence
        .as_ref()
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "evidence_formal_correspondence_unattested: acceptance '{acc_id}' claims '{FORMAL_CORRESPONDENCE_REVIEW_ATTESTED}' without formal_correspondence approval in verified review output"
            ))
        })?;
    if !fc.approved
        || fc.formal_target_digest != expected_dig
        || fc.assumption_ids != expected_assumps
    {
        return Err(CoreError::Validation(format!(
            "evidence_formal_correspondence_unattested: acceptance '{acc_id}' verified review formal_correspondence does not approve formal_target_digest '{expected_dig}' with matching assumptions"
        )));
    }
    if let Some(att_dig) = acc
        .get("formal_correspondence_attestation_digest")
        .and_then(Value::as_str)
        && verified.output_digest.as_deref() != Some(att_dig)
    {
        return Err(CoreError::Validation(format!(
            "evidence_formal_correspondence_unattested: acceptance '{acc_id}' formal_correspondence_attestation_digest '{att_dig}' disagrees with verified review output"
        )));
    }
    Ok(())
}

fn verify_persisted_acceptance_attestation_details(
    acc_id: &str,
    acc: &Value,
    verified: &VerifiedReviewAttestation,
    is_v2: bool,
) -> CoreResult<()> {
    if let Some(detail) = check_persisted_attestation_metadata(acc, verified, is_v2, is_v2) {
        return Err(CoreError::Validation(format!(
            "attestation_drift: acceptance '{acc_id}': {detail}"
        )));
    }
    verify_acceptance_formal_correspondence_against_attestation(acc_id, acc, verified)?;
    Ok(())
}

fn check_persisted_attestation_metadata(
    persisted: &Value,
    verified: &VerifiedReviewAttestation,
    is_metadata_required: bool,
    is_output_digest_required: bool,
) -> Option<String> {
    let has_any_field = ATTESTED_METADATA_FIELD_KEYS
        .iter()
        .any(|key| persisted.get(*key).is_some());
    if !is_metadata_required && !has_any_field {
        return None;
    }
    let expected_pairs = [
        (
            "isolation_assurance_tier",
            format_isolation_assurance_tier(verified.isolation_assurance_tier),
        ),
        (
            "independence_standing",
            verified.independence_standing.as_str(),
        ),
        ("attestation_invocation_id", verified.invocation_id.as_str()),
    ];
    let mut mismatches = Vec::new();
    for (field, expected) in expected_pairs {
        let actual = persisted.get(field).and_then(Value::as_str);
        if actual != Some(expected) {
            mismatches.push(format!(
                "{field} persisted={actual:?} resolved='{expected}'"
            ));
        }
    }
    match (
        persisted.get("attestation_output_digest"),
        verified.output_digest.as_deref(),
    ) {
        (Some(Value::String(actual)), Some(expected)) if actual != expected => {
            mismatches.push(format!(
                "attestation_output_digest persisted='{actual}' resolved='{expected}'"
            ));
        }
        (Some(Value::String(actual)), None) => {
            mismatches.push(format!(
                "attestation_output_digest persisted='{actual}' but resolved output digest is missing"
            ));
        }
        (Some(other), _) if !other.is_string() => {
            mismatches.push(format!(
                "attestation_output_digest persisted has invalid non-string value {other}"
            ));
        }
        (None, Some(expected)) if is_output_digest_required => {
            mismatches.push(format!(
                "attestation_output_digest missing on policy_version >= 2 attested record (resolved='{expected}')"
            ));
        }
        _ => {}
    }
    (!mismatches.is_empty()).then(|| {
        format!(
            "persisted attestation metadata drifted: {}",
            mismatches.join("; ")
        )
    })
}

fn append_attestation_audit_findings(
    findings: &mut Vec<Value>,
    target: AuditAttestationTarget<'_>,
    workspace_root: &Path,
    state: &ControllerState,
    resolver: Option<&dyn AttestationResolver>,
) {
    if target.standing == Some(STANDING_LOCAL_UNATTESTED_REVIEW) {
        findings.push(json!({
            "code": "local_unattested_review",
            "record_id": target.record_id,
        }));
    }
    let provenance = match classify_review_provenance(target.review, resolver.is_some()) {
        Ok(p) => p,
        Err(err) => {
            findings.push(json!({
                "code": "attestation_drift",
                "record_id": target.record_id,
                "detail": err.to_string(),
            }));
            return;
        }
    };
    if provenance == MathReviewProvenance::IsolatedSameFamily {
        if let Err(err) = verify_isolated_same_family_review_evidence_with_packet(
            workspace_root,
            state,
            target.review,
            target.target_id,
            target.historical_packet_sha256,
        ) {
            findings.push(json!({
                "code": "isolated_review_artifact_drift",
                "record_id": target.record_id,
                "detail": err.to_string(),
            }));
        }
        let standing_records = [Some(target.review), target.persisted_record];
        for persisted in standing_records.into_iter().flatten() {
            let standing_ok = persisted
                .get("independence_standing")
                .and_then(Value::as_str)
                == Some(IndependenceStanding::SingleFamilyDegraded.as_str());
            let has_forged_tier = persisted
                .get("isolation_assurance_tier")
                .is_some_and(|v| !v.is_null());
            if !standing_ok || has_forged_tier {
                findings.push(json!({
                    "code": "isolated_review_standing_drift",
                    "record_id": target.record_id,
                    "detail": "isolated same-family review record must carry single_family_degraded standing and no instrumented isolation_assurance_tier",
                }));
                break;
            }
        }
        return;
    }
    let Some(active_resolver) = resolver else {
        let has_assignment_ref = target
            .review
            .pointer("/reviewer/attestation_id")
            .and_then(Value::as_str)
            .is_some_and(|s| {
                s.trim()
                    .starts_with(REVIEW_ASSIGNMENT_ATTESTATION_PREFIX_STR)
            });
        if has_assignment_ref && target.standing != Some(STANDING_LOCAL_UNATTESTED_REVIEW) {
            findings.push(json!({
                "code": "attestation_store_missing",
                "record_id": target.record_id,
                "detail": format!(
                    "review '{}' references a review-assignment attestation but no parent research store was resolved",
                    target.context_label
                ),
            }));
        }
        return;
    };
    let checkpoint_sha256 = match target.checkpoint_sha256 {
        Ok(digest) => digest,
        Err(err) => {
            findings.push(json!({
                "code": "attestation_drift",
                "record_id": target.record_id,
                "detail": err.to_string(),
            }));
            return;
        }
    };
    let role = target
        .review
        .get("kind")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if !REVIEW_KINDS.contains(&role) {
        findings.push(json!({
            "code": "attestation_drift",
            "record_id": target.record_id,
            "detail": format!("unsupported review kind '{role}' on {}", target.context_label),
        }));
        return;
    }
    let packet_sha256 = if let Some(hist_pkt) = target
        .historical_packet_sha256
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        hist_pkt.to_string()
    } else if target.target_id == state.objective_id && resolve_active_closure(state).is_none() {
        String::new()
    } else {
        compute_target_review_packet_digest(state, Some(target.target_id)).unwrap_or_default()
    };
    // Never weaken strict envelope verification for v2 reviews by falling back to an empty digest (P1-5).
    if target.require_strict_envelope && packet_sha256.is_empty() && checkpoint_sha256.is_empty() {
        findings.push(json!({
            "code": "attestation_drift",
            "record_id": target.record_id,
            "detail": format!("missing reconstructed historical packet digest for strict review {}", target.context_label),
        }));
        return;
    }
    let strict_envelope = target.require_strict_envelope;
    let check_result = extract_reviewer_credentials(target.review, &target.context_label).and_then(
        |(reviewer_id, attestation_id)| {
            let lookup = AttestationLookup {
                attestation_id,
                reviewer_id,
                role,
                target_id: target.target_id,
                objective_id: target.objective_id,
                checkpoint_sha256: &checkpoint_sha256,
                packet_sha256: &packet_sha256,
                contract_digest: state.contract_digest.as_str(),
                require_strict_envelope: strict_envelope,
            };
            let verified = active_resolver.resolve_review_attestation(&lookup)?;
            verify_review_against_attestation_output(
                target.review,
                &verified,
                &lookup,
                &target.context_label,
            )?;
            Ok(verified)
        },
    );
    match check_result {
        Ok(verified) => {
            let is_metadata_required = target.require_persisted_metadata
                && target.standing != Some(STANDING_LOCAL_UNATTESTED_REVIEW);
            let is_output_digest_required = target.require_output_digest
                && target.standing != Some(STANDING_LOCAL_UNATTESTED_REVIEW);
            if let Some(persisted) = target.persisted_record {
                if let Some(detail) = check_persisted_attestation_metadata(
                    persisted,
                    &verified,
                    is_metadata_required,
                    is_output_digest_required,
                ) {
                    findings.push(json!({
                        "code": "attestation_drift",
                        "record_id": target.record_id,
                        "detail": detail,
                    }));
                }
                if let Err(err) = verify_acceptance_formal_correspondence_against_attestation(
                    target.record_id,
                    persisted,
                    &verified,
                ) {
                    findings.push(json!({
                        "code": "evidence_formal_correspondence_unattested",
                        "record_id": target.record_id,
                        "detail": err.to_string(),
                    }));
                }
            }
        }
        Err(err) => {
            findings.push(json!({
                "code": "attestation_drift",
                "record_id": target.record_id,
                "detail": err.to_string(),
            }));
        }
    }
}

fn resolve_target_checkpoint_digest(
    state: &ControllerState,
    target_id: &str,
) -> CoreResult<String> {
    if let Some(ckpt) = state.checkpoints.get(target_id) {
        compute_checkpoint_canonical_digest(ckpt)
    } else if target_id.starts_with("checkpoint-") {
        Err(CoreError::Validation(format!(
            "attestation_checkpoint_missing: unknown checkpoint target '{target_id}'"
        )))
    } else {
        Ok(String::new())
    }
}

fn build_audit_report(
    attack_root: &Path,
    workspace_root: &Path,
    state: &ControllerState,
    resolver: Option<&dyn AttestationResolver>,
    verifier_dir_opt: Option<&Path>,
) -> CoreResult<Value> {
    let mut findings = Vec::new();
    for (review_id, review) in &state.reviews {
        let target_id = review
            .get("target_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let is_v2_review = state
            .review_policy_versions
            .get(review_id)
            .copied()
            .unwrap_or(1)
            >= SEARCH_EVENT_POLICY_VERSION_V2;
        let is_verified_assignment = review
            .pointer("/reviewer/attestation_id")
            .and_then(Value::as_str)
            .is_some_and(|s| {
                s.trim()
                    .starts_with(REVIEW_ASSIGNMENT_ATTESTATION_PREFIX_STR)
            });
        // Use independently replay-reconstructed historical packet digest for every historical review (P1-5).
        let historical_pkt = state
            .replayed_review_packet_digests
            .get(review_id)
            .map(String::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                (!is_v2_review)
                    .then(|| {
                        review
                            .get("reviewed_packet_sha256")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    })
                    .flatten()
            });
        append_attestation_audit_findings(
            &mut findings,
            AuditAttestationTarget {
                record_id: review_id,
                target_id,
                objective_id: state.objective_id.as_str(),
                context_label: format!("review '{review_id}'"),
                review,
                standing: review.get("standing").and_then(Value::as_str),
                persisted_record: Some(review),
                require_persisted_metadata: is_v2_review && is_verified_assignment,
                require_strict_envelope: is_v2_review,
                require_output_digest: is_v2_review && is_verified_assignment,
                historical_packet_sha256: historical_pkt,
                checkpoint_sha256: resolve_target_checkpoint_digest(state, target_id),
            },
            workspace_root,
            state,
            resolver,
        );
    }

    let all_acceptance_ids: BTreeSet<String> = state.acceptances.keys().cloned().collect();
    let audit_inherited_policies =
        collect_attempt_effective_acceptance_policies(state, &all_acceptance_ids, false)
            .unwrap_or_default();

    for (acc_id, acc) in &state.acceptances {
        let checkpoint_id = acc
            .get("checkpoint_id")
            .and_then(Value::as_str)
            .unwrap_or("");
        let is_v2_acc = state
            .acceptance_policy_versions
            .get(acc_id)
            .copied()
            .unwrap_or(1)
            >= SEARCH_EVENT_POLICY_VERSION_V2;
        append_attestation_audit_findings(
            &mut findings,
            AuditAttestationTarget {
                record_id: acc_id,
                target_id: checkpoint_id,
                objective_id: state.objective_id.as_str(),
                context_label: format!("acceptance '{acc_id}'"),
                review: acc.get("review").unwrap_or(&Value::Null),
                standing: acc.get("standing").and_then(Value::as_str),
                persisted_record: Some(acc),
                require_persisted_metadata: is_v2_acc,
                require_strict_envelope: is_v2_acc,
                require_output_digest: is_v2_acc,
                historical_packet_sha256: None,
                checkpoint_sha256: resolve_acceptance_checkpoint_digest(state, acc_id, acc),
            },
            workspace_root,
            state,
            resolver,
        );

        let is_accepted = acc.get("status").and_then(Value::as_str) == Some("accepted");
        let has_non_empty_digests = acc
            .get("evidence_digests")
            .is_some_and(|v| v.as_array().is_some_and(|arr| !arr.is_empty()));
        let inherited_pol = audit_inherited_policies.get(acc_id).map(String::as_str);
        if (is_accepted || has_non_empty_digests)
            && let Err(err) = verify_acceptance_live_step_evidence(
                attack_root,
                state,
                acc_id,
                acc,
                inherited_pol,
                verifier_dir_opt,
            )
        {
            findings.push(json!({
                "code": "evidence_drift",
                "record_id": acc_id,
                "detail": err.to_string(),
            }));
        }
    }

    if let Some(closure) = resolve_active_closure(state) {
        let is_v2_cls = state.closure_policy_version.unwrap_or(1) >= SEARCH_EVENT_POLICY_VERSION_V2;
        append_attestation_audit_findings(
            &mut findings,
            AuditAttestationTarget {
                record_id: state.objective_id.as_str(),
                target_id: state.objective_id.as_str(),
                objective_id: state.objective_id.as_str(),
                context_label: format!("closure '{}'", state.objective_id),
                review: closure.get("review").unwrap_or(&Value::Null),
                standing: closure.get("standing").and_then(Value::as_str),
                persisted_record: Some(closure),
                require_persisted_metadata: is_v2_cls,
                require_strict_envelope: is_v2_cls,
                require_output_digest: is_v2_cls,
                historical_packet_sha256: None,
                checkpoint_sha256: Ok(String::new()),
            },
            workspace_root,
            state,
            resolver,
        );
        // Always validate the active closure witness on BOTH historical v1 and v2 closures
        // using the exact same authoritative validator used by deliver-closure and deliver-attempt (P0-2).
        let root_policy = resolve_obligation_policy(state, "obligation-000001");
        match validate_active_closure_witness(state, closure) {
            Ok(witness) => {
                for acc_id in &witness.acceptance_ids {
                    let acc_policy = witness
                        .acceptance_policies
                        .get(acc_id)
                        .map(String::as_str)
                        .unwrap_or(root_policy);
                    if let Some(acc) = state.acceptances.get(acc_id)
                        && let Err(err) = verify_acceptance_live_step_evidence(
                            attack_root,
                            state,
                            acc_id,
                            acc,
                            Some(acc_policy),
                            verifier_dir_opt,
                        )
                    {
                        findings.push(json!({
                            "code": "evidence_policy_violation",
                            "record_id": acc_id,
                            "detail": err.to_string(),
                        }));
                    }
                }
            }
            Err(err) => {
                findings.push(json!({
                    "code": "closure_witness_invalid",
                    "record_id": state.objective_id,
                    "detail": err.to_string(),
                }));
            }
        }
    }

    for (handoff_id, ho) in &state.handoffs {
        let hpath_opt = ho
            .get("handoff_path")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let expected_sha_opt = ho
            .get("handoff_sha256")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let expected_size_opt = ho.get("handoff_size").and_then(Value::as_u64);
        match (hpath_opt, expected_sha_opt, expected_size_opt) {
            (Some(hpath), Some(expected_sha), Some(expected_size)) => {
                match verify_confined_workspace_file(
                    workspace_root,
                    hpath,
                    MAX_HANDOFF_ARTIFACT_BYTES,
                    "handoff_path",
                ) {
                    Ok((_, _, live_sha, live_size))
                        if live_sha == expected_sha && live_size == expected_size => {}
                    Ok((_, _, live_sha, live_size)) => {
                        findings.push(json!({
                            "code": "handoff_artifact_drift",
                            "record_id": handoff_id,
                            "detail": format!("handoff_path '{hpath}' (sha256='{live_sha}', size={live_size}) differs from recorded (sha256='{expected_sha}', size={expected_size})"),
                        }));
                    }
                    Err(err) => {
                        findings.push(json!({
                            "code": "handoff_artifact_drift",
                            "record_id": handoff_id,
                            "detail": err.to_string(),
                        }));
                    }
                }
            }
            _ => {
                findings.push(json!({
                    "code": "handoff_metadata_missing",
                    "record_id": handoff_id,
                    "detail": "handoff record is missing required handoff_path, handoff_sha256, or handoff_size integrity metadata",
                }));
            }
        }

        let declared_scripts: BTreeSet<String> = ho
            .get("verification_scripts")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        match ho.get("verified_scripts").and_then(Value::as_array) {
            Some(scripts) => {
                let mut audited_paths = BTreeSet::new();
                for (idx, script) in scripts.iter().enumerate() {
                    let spath_opt = script
                        .get("path")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    let expected_sha_opt = script
                        .get("sha256")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    let expected_size_opt = script.get("size").and_then(Value::as_u64);
                    let (Some(spath), Some(expected_sha), Some(expected_size)) =
                        (spath_opt, expected_sha_opt, expected_size_opt)
                    else {
                        findings.push(json!({
                            "code": "handoff_metadata_missing",
                            "record_id": handoff_id,
                            "detail": format!("handoff verified_scripts[{idx}] is missing path, sha256, or size"),
                        }));
                        continue;
                    };
                    audited_paths.insert(spath.to_string());
                    match verify_confined_workspace_file(
                        workspace_root,
                        spath,
                        MAX_HANDOFF_ARTIFACT_BYTES,
                        "verification_scripts[]",
                    ) {
                        Ok((_, _, live_sha, live_size))
                            if live_sha == expected_sha && live_size == expected_size => {}
                        Ok((_, _, live_sha, live_size)) => {
                            findings.push(json!({
                                "code": "handoff_artifact_drift",
                                "record_id": handoff_id,
                                "detail": format!("verification script '{spath}' (sha256='{live_sha}', size={live_size}) differs from recorded (sha256='{expected_sha}', size={expected_size})"),
                            }));
                        }
                        Err(err) => {
                            findings.push(json!({
                                "code": "handoff_artifact_drift",
                                "record_id": handoff_id,
                                "detail": err.to_string(),
                            }));
                        }
                    }
                }
                if audited_paths != declared_scripts {
                    findings.push(json!({
                        "code": "handoff_metadata_missing",
                        "record_id": handoff_id,
                        "detail": "handoff verified_scripts set does not match declared verification_scripts",
                    }));
                }
            }
            None => {
                if !declared_scripts.is_empty() {
                    findings.push(json!({
                        "code": "handoff_metadata_missing",
                        "record_id": handoff_id,
                        "detail": "handoff record is missing verified_scripts metadata for declared verification_scripts",
                    }));
                }
            }
        }
    }

    let is_v2_tree = state.max_policy_version >= SEARCH_EVENT_POLICY_VERSION_V2;
    for (nid, node) in &state.nodes {
        let Some(slug) = node.get("slug").and_then(Value::as_str) else {
            continue;
        };
        let is_finished = node.get("status").and_then(Value::as_str) == Some("finished");
        let expected_sha = node
            .get("finish_receipt_sha256")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if is_finished && is_v2_tree && expected_sha.is_none() {
            findings.push(json!({
                "code": "finish_receipt_digest_missing",
                "record_id": nid,
                "detail": format!("v2 finished node '{nid}' ('{slug}') is missing recorded finish_receipt_sha256"),
            }));
        }
        match read_validated_native_finish_receipt(attack_root, slug, Some(state)) {
            Ok(Some((_, live_sha))) => {
                if is_finished
                    && let Some(exp) = expected_sha
                    && live_sha != exp
                {
                    findings.push(json!({
                        "code": "finish_receipt_drift",
                        "record_id": nid,
                        "detail": format!("{slug}/units/FINISHED.json digest '{live_sha}' differs from recorded '{exp}'"),
                    }));
                }
            }
            Ok(None) => {
                if is_finished {
                    findings.push(json!({
                        "code": "finish_receipt_missing",
                        "record_id": nid,
                        "detail": format!("finished node '{nid}' ('{slug}') is missing units/FINISHED.json on disk"),
                    }));
                }
            }
            Err(err) => {
                findings.push(json!({
                    "code": "finish_receipt_invalid",
                    "record_id": nid,
                    "detail": err.to_string(),
                }));
            }
        }
    }

    Ok(json!({
        "command": "audit",
        "ok": findings.is_empty(),
        "findings": findings,
    }))
}

fn insert_verified_attestation_fields(
    admission: &mut Map<String, Value>,
    verified: &VerifiedReviewAttestation,
) {
    admission.insert(
        "isolation_assurance_tier".into(),
        Value::String(format_isolation_assurance_tier(verified.isolation_assurance_tier).into()),
    );
    admission.insert(
        "independence_standing".into(),
        Value::String(verified.independence_standing.as_str().into()),
    );
    admission.insert(
        "attestation_invocation_id".into(),
        Value::String(verified.invocation_id.clone()),
    );
    if let Some(ref out_dig) = verified.output_digest {
        admission.insert(
            "attestation_output_digest".into(),
            Value::String(out_dig.clone()),
        );
    }
}

fn insert_isolated_same_family_admission_fields(
    admission: &mut Map<String, Value>,
    verified_iso: Value,
) {
    admission.insert(
        "standing".into(),
        Value::String(STANDING_ISOLATED_SAME_FAMILY_REVIEW.into()),
    );
    admission.insert(
        "independence_standing".into(),
        Value::String(IndependenceStanding::SingleFamilyDegraded.as_str().into()),
    );
    admission.insert(
        "performer_independence".into(),
        Value::String(PerformerIndependence::IsolatedSameFamily.as_str().into()),
    );
    admission.insert(
        "provenance".into(),
        Value::String(PROVENANCE_OPERATOR_ISOLATED_SUBAGENT_STR.into()),
    );
    admission.insert("isolated_subagent_verified".into(), verified_iso);
}

fn prepare_review_admission(
    workspace_root: &Path,
    state: &ControllerState,
    raw_spec: &Value,
    resolver: Option<&dyn AttestationResolver>,
) -> CoreResult<Option<Value>> {
    let Some(obj) = raw_spec.as_object() else {
        return Ok(None);
    };
    let Some(kind) = obj
        .get("kind")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|k| REVIEW_KINDS.contains(k))
    else {
        return Ok(None);
    };
    let Some(target_id) = obj
        .get("target_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty())
    else {
        return Ok(None);
    };
    validate_review_target_exists(state, kind, target_id)?;
    let Some(reviewer) = obj.get("reviewer").and_then(Value::as_object) else {
        return Ok(None);
    };
    let reviewer_id = require_str(reviewer, "id")?;
    let attestation_id = require_str(reviewer, "attestation_id")?;
    let provenance = classify_review_provenance(raw_spec, resolver.is_some())?;
    let reviewed_packet_sha256 = compute_target_review_packet_digest(state, Some(target_id))?;
    match provenance {
        MathReviewProvenance::IsolatedSameFamily => {
            let verified_iso = verify_isolated_same_family_review_evidence(
                workspace_root,
                state,
                raw_spec,
                target_id,
            )?;
            let art_sha = verified_iso
                .get("artifact_sha256")
                .and_then(Value::as_str)
                .unwrap_or("");
            if !art_sha.is_empty() {
                // Refuse reusing the exact same isolated artifact across ANY two reviews (even on the same target; P1-1).
                let reused = state.reviews.values().any(|existing| {
                    let existing_sha = existing
                        .pointer("/isolated_subagent_verified/artifact_sha256")
                        .or_else(|| existing.pointer("/reviewer/isolated_subagent/artifact_sha256"))
                        .and_then(Value::as_str);
                    existing_sha == Some(art_sha)
                });
                if reused {
                    return Err(CoreError::Validation(format!(
                        "isolated_review_artifact_reused: artifact_sha256 '{art_sha}' was already used for an existing review"
                    )));
                }
            }
            let mut admission = Map::new();
            insert_isolated_same_family_admission_fields(&mut admission, verified_iso);
            admission.insert(
                "reviewed_packet_sha256".into(),
                Value::String(reviewed_packet_sha256),
            );
            Ok(Some(Value::Object(admission)))
        }
        MathReviewProvenance::VerifiedAssignment => {
            if let Some(active_resolver) = resolver {
                let checkpoint_sha256 = resolve_target_checkpoint_digest(state, target_id)?;
                let lookup = AttestationLookup {
                    attestation_id,
                    reviewer_id,
                    role: kind,
                    target_id,
                    objective_id: state.objective_id.as_str(),
                    checkpoint_sha256: &checkpoint_sha256,
                    packet_sha256: &reviewed_packet_sha256,
                    contract_digest: state.contract_digest.as_str(),
                    require_strict_envelope: true,
                };
                let verified_att = active_resolver.resolve_review_attestation(&lookup)?;
                verify_review_against_attestation_output(
                    raw_spec,
                    &verified_att,
                    &lookup,
                    &format!("review target '{target_id}'"),
                )?;
                let mut admission = Map::new();
                insert_verified_attestation_fields(&mut admission, &verified_att);
                admission.insert(
                    "reviewed_packet_sha256".into(),
                    Value::String(reviewed_packet_sha256),
                );
                return Ok(Some(Value::Object(admission)));
            }
            Ok(None)
        }
        MathReviewProvenance::LocalUnattested => {
            let mut admission = Map::new();
            admission.insert(
                "standing".into(),
                Value::String(STANDING_LOCAL_UNATTESTED_REVIEW.to_string()),
            );
            admission.insert(
                "reviewed_packet_sha256".into(),
                Value::String(reviewed_packet_sha256),
            );
            Ok(Some(Value::Object(admission)))
        }
    }
}

fn prepare_handoff_admission(workspace_root: &Path, raw_spec: &Value) -> CoreResult<Option<Value>> {
    let Some(obj) = raw_spec.as_object() else {
        return Ok(None);
    };
    let handoff_path = require_str(obj, "handoff_path")?;
    let (_norm_hpath, _bytes, handoff_sha, handoff_size) = verify_confined_workspace_file(
        workspace_root,
        handoff_path,
        MAX_HANDOFF_ARTIFACT_BYTES,
        "handoff_path",
    )?;
    let mut verified_scripts = Vec::new();
    if let Some(scripts) = obj.get("verification_scripts").and_then(Value::as_array) {
        if scripts.len() > MAX_HANDOFF_SCRIPTS_COUNT {
            return Err(CoreError::Validation(format!(
                "handoff.verification_scripts exceeds maximum count {MAX_HANDOFF_SCRIPTS_COUNT}"
            )));
        }
        let mut seen = BTreeSet::new();
        for item in scripts {
            let raw = item.as_str().ok_or_else(|| {
                CoreError::Validation("handoff.verification_scripts entries must be strings".into())
            })?;
            let (norm, _sbytes, sha, size) = verify_confined_workspace_file(
                workspace_root,
                raw,
                MAX_HANDOFF_ARTIFACT_BYTES,
                "verification_scripts[]",
            )?;
            if !seen.insert(norm.clone()) {
                return Err(CoreError::Validation(format!(
                    "duplicate verification script '{norm}' in handoff"
                )));
            }
            verified_scripts.push(json!({
                "path": norm,
                "sha256": sha,
                "size": size,
            }));
        }
    }
    Ok(Some(json!({
        "handoff_sha256": handoff_sha,
        "handoff_size": handoff_size,
        "verified_scripts": verified_scripts,
    })))
}

fn prepare_accept_admission(
    attack_root: &Path,
    workspace_root: &Path,
    state: &ControllerState,
    target: Option<&str>,
    raw_spec: &Value,
    resolver: Option<&dyn AttestationResolver>,
    verifier_dir_opt: Option<&Path>,
) -> CoreResult<Option<Value>> {
    let Some(spec_obj) = raw_spec.as_object() else {
        return Ok(None);
    };
    let Some(ckpt_id) = target else {
        return Ok(None);
    };
    let Some(ckpt) = state.checkpoints.get(ckpt_id) else {
        return Ok(None);
    };
    if ckpt.get("kind").and_then(Value::as_str) == Some("hypothesis") {
        return Ok(None);
    }
    if ckpt.get("result_candidate").is_none() {
        return Err(CoreError::Validation(format!(
            "legacy_checkpoint_recheckpoint_required: v2 accept cannot reuse legacy checkpoint '{ckpt_id}' without a reviewed result_candidate; create and review a new v2 checkpoint first"
        )));
    }
    let Some(classification) = spec_obj
        .get("classification")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|c| ACCEPTANCE_CLASSIFICATIONS.contains(c))
    else {
        return Ok(None);
    };
    let Some(standard) = spec_obj
        .get("standard")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| POLICIES.contains(s))
    else {
        return Ok(None);
    };
    let ob_id = ckpt
        .get("obligation_id")
        .and_then(Value::as_str)
        .unwrap_or("obligation-000001");
    let req_policy = state
        .obligations
        .get(ob_id)
        .and_then(|ob| ob.pointer("/claim/proof_policy"))
        .and_then(Value::as_str)
        .unwrap_or("reviewed");
    if !policy_allows(req_policy, classification, standard) {
        return Ok(None);
    }
    let Some(review) = find_approving_result_review(state, ckpt_id) else {
        return Ok(None);
    };

    let requires_formal_target = standard == "lean-kernel" || req_policy == "lean-kernel";
    let expected_formal_target = resolve_expected_formal_target_for_obligation(
        state,
        ob_id,
        Some(ckpt),
        None,
        requires_formal_target,
    )?;
    let (verified_evidence, step_results) =
        verify_checkpoint_step_evidence(attack_root, state, ckpt, None, None, verifier_dir_opt)?;
    let axiom_check_status = validate_step_evidence_against_policy(
        &step_results,
        req_policy,
        standard,
        true,
        expected_formal_target.as_ref(),
    )?;
    let step_formal_semantics = if requires_formal_target {
        extract_matching_lean_step_formal_semantics(&step_results, expected_formal_target.as_ref())?
    } else {
        None
    };
    let checkpoint_sha256 = compute_checkpoint_canonical_digest(ckpt)?;
    let verified_evidence_val =
        serde_json::to_value(&verified_evidence).map_err(|e| CoreError::Json(e.to_string()))?;

    let mut admission = Map::new();
    admission.insert("verified_step_evidence".into(), verified_evidence_val);
    if let Some(ax_status) = axiom_check_status {
        admission.insert(
            "axiom_check_status".into(),
            Value::String(ax_status.as_str().to_string()),
        );
    }
    if let Some(sem_val) = step_formal_semantics {
        admission.insert("formal_semantics".into(), sem_val);
    }
    let mut resolved_formal_target = expected_formal_target;
    let provenance = classify_persisted_review_provenance(review, None, resolver.is_some())?;
    match provenance {
        MathReviewProvenance::IsolatedSameFamily => {
            let verified_iso = verify_isolated_same_family_review_evidence(
                workspace_root,
                state,
                review,
                ckpt_id,
            )?;
            insert_isolated_same_family_admission_fields(&mut admission, verified_iso);
        }
        MathReviewProvenance::VerifiedAssignment => {
            let Some(active_resolver) = resolver else {
                return Err(CoreError::Validation(format!(
                    "attestation_store_missing: checkpoint '{ckpt_id}' review references a verified review-assignment attestation but no parent research store was resolved"
                )));
            };
            let (reviewer_id, attestation_id) =
                extract_reviewer_credentials(review, &format!("checkpoint '{ckpt_id}'"))?;
            let lookup = AttestationLookup {
                attestation_id,
                reviewer_id,
                role: "result",
                target_id: ckpt_id,
                objective_id: state.objective_id.as_str(),
                checkpoint_sha256: &checkpoint_sha256,
                packet_sha256: &checkpoint_sha256,
                contract_digest: state.contract_digest.as_str(),
                require_strict_envelope: true,
            };
            let verified_att = active_resolver.resolve_review_attestation(&lookup)?;
            verify_review_against_attestation_output(
                review,
                &verified_att,
                &lookup,
                &format!("checkpoint '{ckpt_id}'"),
            )?;
            // P1-2: Promote requires_correspondence_review -> natural_language_review_attested
            // ONLY when a verified referee explicitly approves formal-to-natural-language
            // correspondence for the exact formal_target_digest and assumption_ids.
            if let Some(ref mut ft) = resolved_formal_target
                && ft.get("correspondence_standing").and_then(Value::as_str)
                    == Some(FORMAL_CORRESPONDENCE_REQUIRES_REVIEW)
                && let Some(ref fc) = verified_att.output_formal_correspondence
            {
                let expected_dig = ft
                    .get("formal_target_digest")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let expected_assumps: Vec<String> = ft
                    .get("assumption_ids")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                if fc.approved
                    && fc.formal_target_digest == expected_dig
                    && fc.assumption_ids == expected_assumps
                {
                    if let Some(ft_obj) = ft.as_object_mut() {
                        ft_obj.insert(
                            "correspondence_standing".into(),
                            Value::String(FORMAL_CORRESPONDENCE_REVIEW_ATTESTED.to_string()),
                        );
                    }
                    if let Some(ref out_dig) = verified_att.output_digest {
                        admission.insert(
                            "formal_correspondence_attestation_digest".into(),
                            Value::String(out_dig.clone()),
                        );
                    }
                }
            }
            insert_verified_attestation_fields(&mut admission, &verified_att);
        }
        MathReviewProvenance::LocalUnattested => {
            admission.insert(
                "standing".into(),
                Value::String(STANDING_LOCAL_UNATTESTED_REVIEW.to_string()),
            );
        }
    }
    if let Some(ref ft) = resolved_formal_target {
        admission.insert("formal_target".into(), ft.clone());
        if let Some(corr) = ft.get("correspondence_standing").and_then(Value::as_str) {
            admission.insert(
                "formal_correspondence_standing".into(),
                Value::String(corr.to_string()),
            );
        }
    }
    Ok(Some(Value::Object(admission)))
}

struct ReviewDependencyRef<'a> {
    review: &'a Value,
    target_id: &'a str,
    role: &'a str,
    checkpoint_sha256: &'a str,
    packet_sha256: &'a str,
    label: &'a str,
}

fn revalidate_review_dependency(
    workspace_root: &Path,
    state: &ControllerState,
    dep: &ReviewDependencyRef<'_>,
    resolver: Option<&dyn AttestationResolver>,
) -> CoreResult<()> {
    let provenance = classify_persisted_review_provenance(dep.review, None, resolver.is_some())?;
    match provenance {
        MathReviewProvenance::IsolatedSameFamily => {
            let _ = verify_isolated_same_family_review_evidence(
                workspace_root,
                state,
                dep.review,
                dep.target_id,
            )?;
            Ok(())
        }
        MathReviewProvenance::VerifiedAssignment => {
            let Some(active_resolver) = resolver else {
                return Err(CoreError::Validation(format!(
                    "attestation_store_missing: {} references a verified review-assignment attestation but no parent research store was resolved",
                    dep.label
                )));
            };
            let (reviewer_id, attestation_id) =
                extract_reviewer_credentials(dep.review, dep.label)?;
            let lookup = AttestationLookup {
                attestation_id,
                reviewer_id,
                role: dep.role,
                target_id: dep.target_id,
                objective_id: state.objective_id.as_str(),
                checkpoint_sha256: dep.checkpoint_sha256,
                packet_sha256: dep.packet_sha256,
                contract_digest: state.contract_digest.as_str(),
                require_strict_envelope: true,
            };
            let verified = active_resolver.resolve_review_attestation(&lookup)?;
            verify_review_against_attestation_output(dep.review, &verified, &lookup, dep.label)?;
            Ok(())
        }
        MathReviewProvenance::LocalUnattested => Ok(()),
    }
}

fn prepare_complete_admission(
    attack_root: &Path,
    workspace_root: &Path,
    state: &ControllerState,
    resolver: Option<&dyn AttestationResolver>,
    verifier_dir_opt: Option<&Path>,
) -> CoreResult<Option<Value>> {
    if state.focus != "focused" || state.execution_status == "paused" {
        return Ok(None);
    }
    let Some(witness) = compute_root_proof_witness_v2(state)? else {
        return Ok(None);
    };
    let Some(review) = find_approving_result_review(state, state.objective_id.as_str()) else {
        return Ok(None);
    };

    // Revalidate every contributing acceptance, route authorization, step evidence, policy, and proposal approval (P0-4, P0-D, P1-7).
    let root_policy = resolve_obligation_policy(state, "obligation-000001");
    let mut contributing_nodes = BTreeSet::new();
    for acc_id in &witness.acceptance_ids {
        let acc = state.acceptances.get(acc_id).ok_or_else(|| {
            CoreError::Validation(format!(
                "completion_dependency_missing: supporting acceptance '{acc_id}' does not exist"
            ))
        })?;
        if acc.get("status").and_then(Value::as_str) != Some("accepted") {
            return Err(CoreError::Validation(format!(
                "completion_dependency_invalid: supporting acceptance '{acc_id}' is not accepted"
            )));
        }
        let ckpt_id = acc
            .get("checkpoint_id")
            .and_then(Value::as_str)
            .unwrap_or("");
        let ckpt = state.checkpoints.get(ckpt_id).ok_or_else(|| {
            CoreError::Validation(format!(
                "completion_dependency_missing: checkpoint '{ckpt_id}' for acceptance '{acc_id}' is missing"
            ))
        })?;
        if find_approving_result_review(state, ckpt_id).is_none() {
            return Err(CoreError::Validation(format!(
                "completion_review_superseded: checkpoint '{ckpt_id}' for acceptance '{acc_id}' no longer has an approving latest result review"
            )));
        }
        let effective_acc_policy = witness
            .acceptance_policies
            .get(acc_id)
            .map(String::as_str)
            .unwrap_or(root_policy);
        verify_acceptance_live_step_evidence(
            attack_root,
            state,
            acc_id,
            acc,
            Some(effective_acc_policy),
            verifier_dir_opt,
        )
        .map_err(|e| {
            CoreError::Validation(format!(
                "completion_evidence_drift: checkpoint '{ckpt_id}' acceptance '{acc_id}': {e}"
            ))
        })?;
        let ckpt_sha = compute_checkpoint_canonical_digest(ckpt)?;
        let acc_review = acc.get("review").unwrap_or(&Value::Null);
        let acc_label = format!("acceptance '{acc_id}'");
        let is_v2_acc = state
            .acceptance_policy_versions
            .get(acc_id)
            .copied()
            .unwrap_or(1)
            >= SEARCH_EVENT_POLICY_VERSION_V2;
        let provenance =
            classify_persisted_review_provenance(acc_review, Some(acc), resolver.is_some())?;
        match provenance {
            MathReviewProvenance::IsolatedSameFamily => {
                let _ = verify_isolated_same_family_review_evidence(
                    workspace_root,
                    state,
                    acc_review,
                    ckpt_id,
                )?;
            }
            MathReviewProvenance::VerifiedAssignment => {
                let Some(active_resolver) = resolver else {
                    return Err(CoreError::Validation(format!(
                        "attestation_store_missing: {acc_label} references a verified review-assignment attestation but no parent research store was resolved"
                    )));
                };
                let (reviewer_id, attestation_id) =
                    extract_reviewer_credentials(acc_review, &acc_label)?;
                let lookup = AttestationLookup {
                    attestation_id,
                    reviewer_id,
                    role: "result",
                    target_id: ckpt_id,
                    objective_id: state.objective_id.as_str(),
                    checkpoint_sha256: &ckpt_sha,
                    packet_sha256: &ckpt_sha,
                    contract_digest: state.contract_digest.as_str(),
                    require_strict_envelope: true,
                };
                let verified = active_resolver.resolve_review_attestation(&lookup)?;
                verify_review_against_attestation_output(
                    acc_review, &verified, &lookup, &acc_label,
                )?;
                // P1-1: Revalidate persisted invocation/output digest AND promoted formal
                // correspondence approval identically to delivery and audit.
                verify_persisted_acceptance_attestation_details(acc_id, acc, &verified, is_v2_acc)?;
            }
            MathReviewProvenance::LocalUnattested => {}
        }
        if let Some(nid) = ckpt.get("node_id").and_then(Value::as_str) {
            contributing_nodes.insert(nid.to_string());
        }
    }
    for auth in &witness.route_authorizations {
        if auth.kind == "route_review" {
            let Some(ref rev_id) = auth.review_id else {
                return Err(CoreError::Validation(format!(
                    "completion_route_unverified: route '{}' lacks approving review_id",
                    auth.route_id
                )));
            };
            let route_rv = state.reviews.get(rev_id).ok_or_else(|| {
                CoreError::Validation(format!(
                    "completion_route_unverified: route '{}' references unknown review '{rev_id}'",
                    auth.route_id
                ))
            })?;
            let route_pkt_sha = compute_target_review_packet_digest(state, Some(&auth.route_id))?;
            let route_label = format!("route '{}' review '{rev_id}'", auth.route_id);
            revalidate_review_dependency(
                workspace_root,
                state,
                &ReviewDependencyRef {
                    review: route_rv,
                    target_id: &auth.route_id,
                    role: "result",
                    checkpoint_sha256: "",
                    packet_sha256: &route_pkt_sha,
                    label: &route_label,
                },
                resolver,
            )?;
        }
    }
    for nid in contributing_nodes {
        if let Some(node) = state.nodes.get(&nid) {
            let prop_id = node
                .get("proposal_id")
                .and_then(Value::as_str)
                .unwrap_or("");
            let prop_pkt_sha = compute_target_review_packet_digest(state, Some(prop_id))?;
            if let Some(rev_ids) = node.get("approval_review_ids").and_then(Value::as_array) {
                for rid in rev_ids.iter().filter_map(Value::as_str) {
                    if let Some(prop_rv) = state.reviews.get(rid) {
                        let prop_label = format!("proposal '{prop_id}' review '{rid}'");
                        revalidate_review_dependency(
                            workspace_root,
                            state,
                            &ReviewDependencyRef {
                                review: prop_rv,
                                target_id: prop_id,
                                role: "proposal",
                                checkpoint_sha256: "",
                                packet_sha256: &prop_pkt_sha,
                                label: &prop_label,
                            },
                            resolver,
                        )?;
                    }
                }
            }
        }
    }

    let mut admission = Map::new();
    let cls_pkt_sha =
        compute_target_review_packet_digest(state, Some(state.objective_id.as_str()))?;
    // Enforce closure-review packet freshness for ALL provenance classes before admission (P1-10).
    let selected_rev_id = review
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let reviewed_cls_pkt = state
        .replayed_review_packet_digests
        .get(selected_rev_id)
        .map(String::as_str)
        .or_else(|| {
            review
                .get("reviewed_packet_sha256")
                .and_then(Value::as_str)
                .map(str::trim)
        });
    if reviewed_cls_pkt != Some(cls_pkt_sha.as_str()) {
        return Err(CoreError::Validation(format!(
            "closure_review_stale: objective closure review '{selected_rev_id}' predates the current proof witness (reviewed packet {reviewed_cls_pkt:?} != current '{cls_pkt_sha}'); record a fresh objective review before completing"
        )));
    }
    let provenance = classify_persisted_review_provenance(review, None, resolver.is_some())?;
    match provenance {
        MathReviewProvenance::IsolatedSameFamily => {
            let verified_iso = verify_isolated_same_family_review_evidence(
                workspace_root,
                state,
                review,
                state.objective_id.as_str(),
            )?;
            insert_isolated_same_family_admission_fields(&mut admission, verified_iso);
        }
        MathReviewProvenance::VerifiedAssignment => {
            let Some(active_resolver) = resolver else {
                return Err(CoreError::Validation(
                    "attestation_store_missing: objective closure review references a verified review-assignment attestation but no parent research store was resolved"
                        .into(),
                ));
            };
            let (reviewer_id, attestation_id) = extract_reviewer_credentials(review, "closure")?;
            let lookup = AttestationLookup {
                attestation_id,
                reviewer_id,
                role: "result",
                target_id: state.objective_id.as_str(),
                objective_id: state.objective_id.as_str(),
                checkpoint_sha256: "",
                packet_sha256: &cls_pkt_sha,
                contract_digest: state.contract_digest.as_str(),
                require_strict_envelope: true,
            };
            let verified_att = active_resolver.resolve_review_attestation(&lookup)?;
            verify_review_against_attestation_output(review, &verified_att, &lookup, "closure")?;
            insert_verified_attestation_fields(&mut admission, &verified_att);
        }
        MathReviewProvenance::LocalUnattested => {
            admission.insert(
                "standing".into(),
                Value::String(STANDING_LOCAL_UNATTESTED_REVIEW.to_string()),
            );
        }
    }
    admission.insert("reviewed_packet_sha256".into(), Value::String(cls_pkt_sha));
    Ok(Some(Value::Object(admission)))
}

fn prepare_admit_admission(
    attack_root: &Path,
    state: &ControllerState,
    target: Option<&str>,
) -> CoreResult<Option<Value>> {
    let Some(prop_id) = target else {
        return Ok(None);
    };
    let Some(prop) = state.proposals.get(prop_id) else {
        return Ok(None);
    };
    let mut opened_after = 0u64;
    if let Some(parent_nid) = prop.get("native_parent").and_then(Value::as_str)
        && let Some(parent_slug) = state
            .nodes
            .get(parent_nid)
            .and_then(|p| p.get("slug"))
            .and_then(Value::as_str)
    {
        let parent_dir = attack_root.join(parent_slug);
        if parent_dir.join("journal.jsonl").exists() {
            opened_after = read_journal_lines(&parent_dir)?.len() as u64;
        }
    }
    Ok(Some(json!({ "opened_after_move": opened_after })))
}

fn prepare_reconcile_admission(
    attack_root: &Path,
    state: &ControllerState,
) -> CoreResult<Option<Value>> {
    let is_v2_tree = state.max_policy_version >= SEARCH_EVENT_POLICY_VERSION_V2;
    let mut finished_nodes = Vec::new();
    for (nid, node) in &state.nodes {
        let status = node.get("status").and_then(Value::as_str).unwrap_or("");
        if status == "retreated" {
            continue;
        }
        let Some(slug) = node.get("slug").and_then(Value::as_str) else {
            continue;
        };
        if status == "finished" {
            // Re-verify existing finished nodes' receipt integrity via shared completion validator (P1-6).
            let expected_sha = node
                .get("finish_receipt_sha256")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if is_v2_tree && expected_sha.is_none() {
                return Err(CoreError::Validation(format!(
                    "finish_receipt_digest_missing: v2 finished node '{nid}' ('{slug}') is missing recorded finish_receipt_sha256"
                )));
            }
            match read_validated_native_finish_receipt(attack_root, slug, Some(state))? {
                Some((_, live_sha)) => {
                    if let Some(exp) = expected_sha
                        && live_sha != exp
                    {
                        return Err(CoreError::Validation(format!(
                            "finish_receipt_drift: finished node '{nid}' ('{slug}') units/FINISHED.json digest '{live_sha}' differs from recorded '{exp}'"
                        )));
                    }
                }
                None => {
                    return Err(CoreError::Validation(format!(
                        "finish_receipt_missing: finished node '{nid}' ('{slug}') is missing units/FINISHED.json on disk"
                    )));
                }
            }
            continue;
        }
        if let Some((parsed, sha)) =
            read_validated_native_finish_receipt(attack_root, slug, Some(state))?
        {
            finished_nodes.push(json!({
                "node_id": nid,
                "slug": slug,
                "finish_receipt": parsed,
                "finish_receipt_sha256": sha,
            }));
        }
    }
    Ok(Some(json!({ "finished_nodes": finished_nodes })))
}

fn project_managed_node_files(
    attack_root: &Path,
    state: &ControllerState,
    nid: &str,
) -> CoreResult<()> {
    let Some(node) = state.nodes.get(nid) else {
        return Ok(());
    };
    let Some(slug) = node.get("slug").and_then(Value::as_str) else {
        return Ok(());
    };
    let stmt = node["claim"]
        .get("statement")
        .and_then(Value::as_str)
        .unwrap_or("");
    let ndir = attack_root.join(slug);
    if !ndir.join("problem.json").exists() {
        write_skeleton_attack_dir(&ndir, stmt)?;
    }
    if let Some(parent_nid) = node.get("native_parent").and_then(Value::as_str)
        && let Some(parent_slug) = state
            .nodes
            .get(parent_nid)
            .and_then(|p| p.get("slug"))
            .and_then(Value::as_str)
    {
        // Always prefer the persisted opened_after_move from the admission event so projection retries/reconcile
        // never rewrite historical placement (P1-8).
        let opened_after = match node.get("opened_after_move").and_then(Value::as_u64) {
            Some(saved) => saved as usize,
            None => {
                let existing_parent_json = ndir.join("parent.json");
                if existing_parent_json.is_file() {
                    read_strict_json_file(&existing_parent_json)?
                        .get("opened_after_move")
                        .and_then(Value::as_u64)
                        .unwrap_or(0) as usize
                } else {
                    let parent_dir = attack_root.join(parent_slug);
                    if parent_dir.join("journal.jsonl").exists() {
                        read_journal_lines(&parent_dir)?.len()
                    } else {
                        0
                    }
                }
            }
        };
        let parent_meta = json!({
            "parent": parent_slug,
            "parent_node_id": parent_nid,
            "opened_after_move": opened_after,
        });
        let _ = write_canonical_file(&ndir.join("parent.json"), &parent_meta, false)?;
    }
    Ok(())
}

fn resolve_explicit_workspace_path<'a>(
    request: &'a SearchCommandRequest<'_>,
) -> CoreResult<Option<&'a Path>> {
    if let Some(ws) = request.workspace_root {
        if ws.as_os_str().is_empty() || ws.to_str().is_some_and(|s| s.trim().is_empty()) {
            return Err(CoreError::Validation(
                "workspace_invalid: explicit workspace_root must not be empty".into(),
            ));
        }
        return Ok(Some(ws));
    }
    match request.spec.get("workspace") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(raw)) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(CoreError::Validation(
                    "workspace_invalid: spec.workspace must not be empty".into(),
                ));
            }
            Ok(Some(Path::new(trimmed)))
        }
        Some(_) => Err(CoreError::Validation(
            "workspace_invalid: spec.workspace must be a string".into(),
        )),
    }
}

fn is_descendant_or_same_path(parent: &Path, child: &Path) -> bool {
    let norm_parent = fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
    let norm_child = fs::canonicalize(child).unwrap_or_else(|_| child.to_path_buf());
    norm_child.starts_with(&norm_parent)
}

pub fn execute_search_command(
    attack_root: &Path,
    request: &SearchCommandRequest<'_>,
) -> CoreResult<Value> {
    execute_search_command_in_verifier_dir(attack_root, request, None)
}

pub fn execute_search_command_in_verifier_dir(
    attack_root: &Path,
    request: &SearchCommandRequest<'_>,
    verifier_dir: Option<&Path>,
) -> CoreResult<Value> {
    let explicit_workspace = resolve_explicit_workspace_path(request)?;
    let has_spec_workspace = request.spec.get("workspace").is_some_and(|v| !v.is_null());
    let is_isolated_same_family_review = request.command == "review"
        && request
            .spec
            .pointer("/reviewer/attestation_id")
            .and_then(Value::as_str)
            .is_some_and(|att| {
                att.trim()
                    .starts_with(ISOLATED_SAME_FAMILY_ATTESTATION_PREFIX_STR)
            });
    let needs_parent_resolver = !is_isolated_same_family_review
        && matches!(request.command, "review" | "accept" | "complete" | "audit");
    let parent_store = if needs_parent_resolver {
        let store_root = match explicit_workspace {
            Some(ws) => {
                if let Some(found) = resolve_parent_research_store_root(attack_root, Some(ws)) {
                    Some(found)
                } else if !has_spec_workspace
                    && request.command != "review"
                    && is_descendant_or_same_path(ws, attack_root)
                {
                    // Preserve any legitimate ancestor research store rather than silently dropping it (P1-14).
                    resolve_parent_research_store_root(attack_root, None)
                } else {
                    return Err(CoreError::Validation(format!(
                        "workspace_store_missing: explicit workspace '{}' does not contain {STORE_FILE_REL_PATH}",
                        ws.display()
                    )));
                }
            }
            None => resolve_parent_research_store_root(attack_root, None),
        };
        store_root
            .map(|root| ResearchStore::open(&root, false))
            .transpose()?
    } else {
        None
    };
    let resolver = parent_store.as_ref().map(WorkspaceAttestationResolver::new);
    execute_search_command_with_resolver_in_verifier_dir(
        attack_root,
        request,
        resolver.as_ref().map(|r| r as &dyn AttestationResolver),
        verifier_dir,
    )
}

/// Returns concise flag and flat JSON `--spec` documentation for `math search` subcommands.
pub fn format_search_command_help(subcommand: Option<&str>) -> CoreResult<Value> {
    let entry = |name: &str,
                 mutating: bool,
                 supports_check: bool,
                 target: Option<&str>,
                 required_spec: &[&str],
                 optional_spec: &[&str],
                 notes: &str| {
        json!({
            "command": name,
            "mutating": mutating,
            "requires_request_id": mutating,
            "expected_revision": if mutating { "optional (checked when provided)" } else { "ignored" },
            "supports_check": supports_check,
            "positional_target": target,
            "required_spec_fields": required_spec,
            "optional_spec_fields": optional_spec,
            "notes": notes,
        })
    };
    let specs = vec![
        entry(
            "init",
            true,
            false,
            None,
            &[
                "schema_version (1)",
                "root_obligation (\"obligation-000001\")",
                "root_attack_slug",
                "requested_outcome (proof|decision)",
                "proof_policy (reviewed|certificate|lean-kernel)",
                "original_claim ({statement, quantifiers: [...], assumption_ids: [...], proof_policy, scope})",
                "assumption_ids",
                "resource_policy ({max_workers >= 1})",
            ],
            &["authoring_provenance", "required_deliverables"],
            "Pass a flat Contract JSON object (not wrapped in {contract}). claim.quantifiers must be a JSON array.",
        ),
        entry(
            "propose",
            true,
            false,
            None,
            &[
                "schema_version (3)",
                "method",
                "category (main|coverage|standalone)",
                "relationship (main|coverage|standalone|prerequisite|alternative|continuation)",
                "slug",
                "claim",
                "limits ({max_moves: 1..=24, max_runs >= 1, timeout_seconds >= 1, workers})",
                "studies ({problem, novelty, strategies})",
            ],
            &[
                "route ({conclusion, premises})",
                "native_parent",
                "logical_parent",
                "account ({mode, historical_usage})",
            ],
            "Pass a flat Proposal JSON object (not wrapped in {proposal, inputs}). Use 'slug' (not 'attack_slug') and 'logical_parent'. --check returns check_unsupported.",
        ),
        entry(
            "review",
            true,
            false,
            None,
            &[
                "target_id",
                "kind (proposal|result|recovery)",
                "decision (approve|revise|reject)",
                "reviewer ({id, attestation_id})",
            ],
            &[
                "blocking_objections",
                "findings.openness.outcome",
                "workspace",
            ],
            "Pass a flat Review object (not wrapped in {proposal_id, review, inputs}).",
        ),
        entry(
            "admit",
            true,
            false,
            Some("proposal_id"),
            &[],
            &[],
            "Admits an approved proposal; --spec is unused.",
        ),
        entry(
            "begin",
            true,
            false,
            Some("node_id"),
            &[],
            &["runs_used", "author_id", "move"],
            "Reserves execution on an admitted node.",
        ),
        entry(
            "checkpoint",
            true,
            false,
            Some("node_id (optional)"),
            &[
                "kind (proof|reduction|obstruction|hypothesis)",
                "origin ({kind: journal_move|external_result})",
                "obligation_id",
                "evidence_digests (non-empty except hypothesis)",
            ],
            &[
                "evidence_artifacts",
                "claim",
                "intended_outcome (proof|counterexample|reduction|obstruction)",
                "classification (analytical|computational)",
                "standard (reviewed|certificate|lean-kernel)",
                "formal_target ({module, declaration, proposition, claim_statement, assumption_ids, outcome?, premise_targets?}; required for lean-kernel)",
                "dependency_ids",
                "route_id (required for reduction)",
                "premise_obligation_ids",
            ],
            "Pass a flat Checkpoint object (not wrapped in {checkpoint, inputs}); v2 binds result_candidate before referee review.",
        ),
        entry(
            "accept",
            true,
            false,
            Some("checkpoint_id"),
            &[
                "outcome (proof|counterexample|reduction|obstruction)",
                "classification (analytical|computational)",
                "standard (reviewed|certificate|lean-kernel)",
            ],
            &["dependency_ids", "workspace"],
            "Records acceptance of a checkpoint.",
        ),
        entry(
            "complete",
            true,
            false,
            None,
            &["deliverables"],
            &["acceptance_ids", "workspace"],
            "Closes the objective once required deliverables are supplied.",
        ),
        entry(
            "render",
            true,
            true,
            None,
            &[],
            &[],
            "Mutating command that requires --request-id (accepts optional --expected-revision and --check) and renders SEARCH_TREE.md / SUMMARY.md.",
        ),
        entry(
            "focus",
            true,
            false,
            None,
            &[
                "session_id (<codex|claude|antigravity>:<id>)",
                "focus_request_id",
            ],
            &[],
            "Transfers active controller focus.",
        ),
        entry(
            "pause",
            true,
            true,
            None,
            &[],
            &["reason"],
            "Pauses the objective.",
        ),
        entry(
            "resume",
            true,
            false,
            None,
            &[],
            &[],
            "Resumes a paused objective.",
        ),
        entry(
            "replan",
            true,
            false,
            None,
            &[],
            &["made_progress"],
            "Records a replanning step.",
        ),
        entry(
            "side-interval",
            true,
            true,
            Some("node_id (optional)"),
            &["max_moves (1..=24)"],
            &[],
            "Opens a bounded side interval.",
        ),
        entry(
            "set-aside",
            true,
            true,
            Some("target (optional)"),
            &["instruction (<= 64 KiB)"],
            &[],
            "Sets aside a branch with operator instruction.",
        ),
        entry(
            "end-objective",
            true,
            true,
            None,
            &["instruction (<= 64 KiB)"],
            &[],
            "Ends the active objective.",
        ),
        entry(
            "retreat",
            true,
            true,
            Some("node_id"),
            &[],
            &["reason"],
            "Retreats from an active node.",
        ),
        entry(
            "invalidate",
            true,
            false,
            Some("acceptance_id (optional)"),
            &[],
            &["acceptance_id"],
            "Transitively invalidates an acceptance when supplied; otherwise refreshes proof_status.",
        ),
        entry(
            "refresh",
            true,
            false,
            Some("acceptance_id (optional)"),
            &[],
            &["acceptance_id"],
            "Alias branch for invalidate/refresh.",
        ),
        entry(
            "handoff",
            true,
            true,
            None,
            &[
                "title",
                "claim",
                "proof_status (proved|disproved|partial|conditional|conjecture)",
                "handoff_path",
                "scope",
                "caveats ([...])",
            ],
            &[
                "parent_node_id",
                "parent_slug",
                "checkpoint_id",
                "verification_scripts ([...])",
                "review_ids ([...])",
                "deposit_checklist ([...])",
            ],
            "Records a verified standalone spin-off handoff without closing or mutating the parent objective.",
        ),
        entry(
            "reconcile",
            true,
            true,
            None,
            &[],
            &[],
            "Synchronizes validated native units/FINISHED.json receipts and repairs managed node filesystem projections.",
        ),
        entry(
            "interpret",
            true,
            true,
            None,
            &[],
            &[],
            "Mutating interpretation acknowledgement.",
        ),
        entry(
            "deliver-attempt",
            true,
            false,
            None,
            &["workspace"],
            &["authoring_provenance"],
            "Delivers attempt and acceptance links to the research store workspace.",
        ),
        entry(
            "deliver-closure",
            true,
            false,
            None,
            &["workspace"],
            &[],
            "Delivers closure summary to the research store workspace.",
        ),
        entry("status", false, false, None, &[], &[], "Read-only summary."),
        entry(
            "guard-status",
            false,
            false,
            None,
            &[],
            &[],
            "Read-only hook guard status.",
        ),
        entry(
            "next",
            false,
            false,
            None,
            &[],
            &[],
            "Read-only next obligation view.",
        ),
        entry(
            "strategy-context",
            false,
            false,
            None,
            &[],
            &[],
            "Read-only strategy context snapshot.",
        ),
        entry(
            "review-packet",
            false,
            false,
            Some("target (optional)"),
            &[],
            &[],
            "Read-only review packet export.",
        ),
        entry(
            "audit",
            false,
            false,
            None,
            &[],
            &[],
            "Read-only tree audit (ignores --request-id and --expected-revision).",
        ),
    ];
    match subcommand.map(str::trim).filter(|s| !s.is_empty()) {
        Some(name) => specs
            .into_iter()
            .find(|item| item["command"].as_str() == Some(name))
            .ok_or_else(|| {
                CoreError::Usage(format!(
                    "unknown search controller command '{name}' (run `exactory math search help` for the supported command list)"
                ))
            }),
        None => Ok(json!({
            "check_allowed_commands": CHECK_ALLOWED_SEARCH_COMMANDS,
            "commands": specs,
        })),
    }
}

fn resolve_effective_workspace_root(
    attack_root: &Path,
    request_workspace_root: Option<&Path>,
) -> PathBuf {
    request_workspace_root
        .map(Path::to_path_buf)
        .or_else(|| attack_root.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
}

fn resolve_delivery_target_workspace(
    request_workspace_root: Option<&Path>,
    spec_obj: &Map<String, Value>,
) -> CoreResult<PathBuf> {
    let spec_ws = spec_obj
        .get("workspace")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    match (request_workspace_root, spec_ws) {
        (Some(flag_ws), Some(raw_spec_ws)) => {
            let resolved_spec = if raw_spec_ws.is_absolute() {
                raw_spec_ws
            } else {
                flag_ws.join(raw_spec_ws)
            };
            let canon_flag = fs::canonicalize(flag_ws).unwrap_or_else(|_| flag_ws.to_path_buf());
            let canon_spec =
                fs::canonicalize(&resolved_spec).unwrap_or_else(|_| resolved_spec.clone());
            if canon_flag != canon_spec {
                return Err(CoreError::Validation(format!(
                    "workspace_conflict: --workspace-root '{}' conflicts with spec.workspace '{}'",
                    flag_ws.display(),
                    resolved_spec.display()
                )));
            }
            Ok(resolved_spec)
        }
        (Some(flag_ws), None) => Ok(flag_ws.to_path_buf()),
        (None, Some(raw_spec_ws)) => Ok(raw_spec_ws),
        (None, None) => Err(CoreError::Validation(
            "missing target workspace: pass --workspace-root or spec.workspace".into(),
        )),
    }
}

pub fn execute_search_command_with_resolver(
    attack_root: &Path,
    request: &SearchCommandRequest<'_>,
    resolver: Option<&dyn AttestationResolver>,
) -> CoreResult<Value> {
    execute_search_command_with_delivery_hook_in_verifier_dir(
        attack_root,
        request,
        resolver,
        None,
        None,
    )
}

pub fn execute_search_command_with_resolver_in_verifier_dir(
    attack_root: &Path,
    request: &SearchCommandRequest<'_>,
    resolver: Option<&dyn AttestationResolver>,
    verifier_dir: Option<&Path>,
) -> CoreResult<Value> {
    execute_search_command_with_delivery_hook_in_verifier_dir(
        attack_root,
        request,
        resolver,
        None,
        verifier_dir,
    )
}

pub fn execute_search_command_with_delivery_hook(
    attack_root: &Path,
    request: &SearchCommandRequest<'_>,
    resolver: Option<&dyn AttestationResolver>,
    on_delivery_verified: Option<&dyn Fn(u64, usize) -> CoreResult<()>>,
) -> CoreResult<Value> {
    execute_search_command_with_delivery_hook_in_verifier_dir(
        attack_root,
        request,
        resolver,
        on_delivery_verified,
        None,
    )
}

pub fn execute_search_command_with_delivery_hook_in_verifier_dir(
    attack_root: &Path,
    request: &SearchCommandRequest<'_>,
    resolver: Option<&dyn AttestationResolver>,
    on_delivery_verified: Option<&dyn Fn(u64, usize) -> CoreResult<()>>,
    verifier_dir: Option<&Path>,
) -> CoreResult<Value> {
    let search_dir = attack_root.join(".search");
    let tree_path = search_dir.join("tree.json");
    let effective_ws_root = resolve_effective_workspace_root(attack_root, request.workspace_root);
    let read_only = matches!(
        request.command,
        "status" | "guard-status" | "next" | "strategy-context" | "review-packet" | "audit"
    );

    if read_only {
        let doc: TreeDocument = serde_json::from_value(read_strict_json_file(&tree_path)?)
            .map_err(|e| CoreError::Validation(format!("invalid tree.json: {e}")))?;
        let state = replay_existing_tree(&doc)?;
        return match request.command {
            "status" | "guard-status" => Ok(json!({
                "objective_id": state.objective_id,
                "contract_digest": state.contract_digest,
                "revision": state.revision,
                "proof_status": state.proof_status,
                "execution_status": state.execution_status,
                "focus": state.focus,
                "used_moves": state.used_moves,
                "used_runs": state.used_runs,
                "obligations": state.obligations.len(),
                "nodes": state.nodes.len(),
                "acceptances": state.acceptances.len(),
                "handoffs": state.handoffs.len(),
            })),
            "next" => Ok(compute_next_action(&state)),
            "review-packet" => {
                let (packet_sha256, immutable_packet) =
                    compute_target_review_packet_and_digest(&state, request.target)?;
                let mut subject_envelope = json!({
                    "schema_version": 2,
                    "objective_id": state.objective_id,
                    "contract_digest": state.contract_digest,
                    "target_id": request.target,
                    "packet_sha256": packet_sha256,
                });
                let mut packet = json!({
                    "protocol": "native-math-review-v1",
                    "objective_id": state.objective_id,
                    "contract_digest": state.contract_digest,
                    "target": request.target,
                    "target_id": request.target,
                    "packet_sha256": packet_sha256,
                    "packet": immutable_packet,
                    "summary": build_attempt_summary(attack_root, &state)?,
                });
                if let Some(target_id) = request.target
                    && let Some(ckpt) = state.checkpoints.get(target_id)
                    && let Some(packet_obj) = packet.as_object_mut()
                {
                    let checkpoint_sha256 = compute_checkpoint_canonical_digest(ckpt)?;
                    if let Some(env_obj) = subject_envelope.as_object_mut() {
                        env_obj.insert(
                            "checkpoint_sha256".into(),
                            Value::String(checkpoint_sha256.clone()),
                        );
                    }
                    packet_obj.insert("checkpoint_sha256".into(), Value::String(checkpoint_sha256));
                }
                if let Some(packet_obj) = packet.as_object_mut() {
                    packet_obj.insert("subject_envelope".into(), subject_envelope);
                }
                Ok(packet)
            }
            "audit" => build_audit_report(
                attack_root,
                &effective_ws_root,
                &state,
                resolver,
                verifier_dir,
            ),
            _ => Ok(json!({
                "objective_id": state.objective_id,
                "revision": state.revision,
                "nodes": state.nodes,
                "retreats": state.retreats,
            })),
        };
    }

    if request.is_check && !CHECK_ALLOWED_SEARCH_COMMANDS.contains(&request.command) {
        return Err(CoreError::Validation(format!(
            "check_unsupported: --check is not supported on `search {}`",
            request.command
        )));
    }
    reject_reserved_external_spec_fields(&request.spec, request.command)?;

    if request.is_check {
        let doc: TreeDocument = serde_json::from_value(read_strict_json_file(&tree_path)?)
            .map_err(|e| CoreError::Validation(format!("invalid tree.json: {e}")))?;
        let current_rev = doc.events.len() as u64;
        if let Some(expected) = request.expected_revision
            && current_rev != expected
        {
            return Err(CoreError::Validation(format!(
                "revision_conflict: expected revision {expected}, current revision is {current_rev}"
            )));
        }
        let mut state = replay_existing_tree(&doc)?;
        if let Some(req_id) = request
            .request_id
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.starts_with("__check"))
        {
            let spec_digest = compute_canonical_digest(&request.spec)?;
            if let Some(existing_ev) = doc.events.iter().find(|e| e.request_id == req_id) {
                let same = existing_ev.payload.get("command").and_then(Value::as_str)
                    == Some(request.command)
                    && existing_ev.payload.get("target").and_then(Value::as_str) == request.target
                    && existing_ev
                        .payload
                        .get("spec_digest")
                        .and_then(Value::as_str)
                        == Some(spec_digest.as_str());
                if !same {
                    return Err(CoreError::Validation(format!(
                        "request_id_conflict: request_id '{req_id}' already committed with different identity"
                    )));
                }
            }
        }
        let admission = match request.command {
            "handoff" => prepare_handoff_admission(&effective_ws_root, &request.spec)?,
            "reconcile" => prepare_reconcile_admission(attack_root, &state)?,
            _ => None,
        };
        let check_result = apply_operation(
            &mut state,
            request.command,
            request.target,
            &request.spec,
            admission.as_ref(),
            SEARCH_EVENT_POLICY_VERSION_V2,
        )?;
        let mut resp = json!({
            "check": "accepted",
            "revision": current_rev,
            "recorded": false,
            "operation": request.command,
        });
        if request.command == "reconcile"
            && let Some(obj) = resp.as_object_mut()
        {
            obj.insert("preview".into(), check_result);
        }
        return Ok(resp);
    }

    let req_id = request
        .request_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CoreError::Usage("--request-id is required".into()))?;
    let spec_digest = compute_canonical_digest(&request.spec)?;
    let delivery_target_ws = if matches!(request.command, "deliver-attempt" | "deliver-closure") {
        let spec_obj = require_obj(&request.spec, "delivery spec")?;
        let raw_ws = resolve_delivery_target_workspace(request.workspace_root, spec_obj)?;
        let canon = fs::canonicalize(&raw_ws).unwrap_or(raw_ws);
        Some(canon)
    } else {
        None
    };
    let delivery_ws_str = delivery_target_ws.as_ref().map(|p| p.display().to_string());

    ensure_private_dir(&search_dir)?;
    let _lock = acquire_lock_file(&search_dir.join("tree.lock"))?;

    let is_fresh_init = request.command == "init" && !tree_path.exists();
    let mut doc = if is_fresh_init {
        let _ = validate_contract(&request.spec)?;
        TreeDocument {
            schema_version: 1,
            objective_id: "objective-000001".into(),
            contract: request.spec.clone(),
            events: Vec::new(),
        }
    } else {
        serde_json::from_value(read_strict_json_file(&tree_path)?)
            .map_err(|e| CoreError::Validation(format!("invalid tree.json: {e}")))?
    };

    // Always validate and replay the full journal BEFORE returning any committed idempotent retry result (P1-4).
    let mut state = replay_tree_document(&doc, is_fresh_init)?;

    if let Some(existing_ev) = doc.events.iter().find(|e| e.request_id == req_id) {
        let existing_policy = existing_ev
            .payload
            .get("policy_version")
            .and_then(Value::as_u64)
            .unwrap_or(1);
        let recorded_delivery_ws: Option<String> = existing_ev
            .payload
            .get("delivery_workspace")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                // Historical 0.95.0 delivery events recorded destination under result.workspace or spec.workspace (P1-G).
                if existing_policy < SEARCH_EVENT_POLICY_VERSION_V2 {
                    existing_ev
                        .payload
                        .pointer("/result/workspace")
                        .or_else(|| existing_ev.payload.pointer("/spec/workspace"))
                        .and_then(Value::as_str)
                        .map(|raw| {
                            let p = Path::new(raw);
                            fs::canonicalize(p)
                                .unwrap_or_else(|_| p.to_path_buf())
                                .display()
                                .to_string()
                        })
                } else {
                    None
                }
            });
        let delivery_ws_matches =
            match (delivery_ws_str.as_deref(), recorded_delivery_ws.as_deref()) {
                (Some(cur), Some(prev)) => cur == prev,
                (None, None) => true,
                _ => false,
            };
        let same = existing_ev.payload.get("command").and_then(Value::as_str)
            == Some(request.command)
            && existing_ev.payload.get("target").and_then(Value::as_str) == request.target
            && existing_ev
                .payload
                .get("spec_digest")
                .and_then(Value::as_str)
                == Some(spec_digest.as_str())
            && delivery_ws_matches;
        if same {
            // Repair any interrupted local projection on idempotent retry (P1-8, P2-D).
            match request.command {
                "admit" => {
                    if let Some(nid) = existing_ev
                        .payload
                        .pointer("/result/node_id")
                        .and_then(Value::as_str)
                    {
                        project_managed_node_files(attack_root, &state, nid)?;
                    }
                }
                "init" => {
                    if let Some(root_slug) =
                        doc.contract.get("root_attack_slug").and_then(Value::as_str)
                    {
                        let stmt = doc.contract["original_claim"]
                            .get("statement")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let slug_dir = attack_root.join(root_slug);
                        if !slug_dir.join("problem.json").exists() {
                            write_skeleton_attack_dir(&slug_dir, stmt)?;
                        }
                    }
                    update_discovery_registry(&effective_ws_root, attack_root, &state, None)?;
                }
                "focus" => {
                    if let (Some(sid), Some(fid)) = (
                        existing_ev
                            .payload
                            .pointer("/spec/session_id")
                            .and_then(Value::as_str),
                        existing_ev
                            .payload
                            .pointer("/spec/focus_request_id")
                            .and_then(Value::as_str),
                    ) {
                        // Only replay focus projection if this event is the latest committed focus for this session (P2-D).
                        let latest_focus_seq = doc
                            .events
                            .iter()
                            .rev()
                            .find(|e| {
                                e.payload.get("command").and_then(Value::as_str) == Some("focus")
                                    && e.payload
                                        .pointer("/spec/session_id")
                                        .and_then(Value::as_str)
                                        == Some(sid)
                            })
                            .map(|e| e.sequence);
                        if latest_focus_seq == Some(existing_ev.sequence) {
                            update_discovery_registry(
                                &effective_ws_root,
                                attack_root,
                                &state,
                                Some((sid, fid, existing_ev.sequence, true)),
                            )?;
                        }
                    }
                }
                "reconcile" => {
                    for nid in state.nodes.keys() {
                        project_managed_node_files(attack_root, &state, nid)?;
                    }
                    update_discovery_registry(&effective_ws_root, attack_root, &state, None)?;
                }
                _ => {}
            }
            return Ok(json!({
                "revision": existing_ev.sequence,
                "request_id": req_id,
                "result": existing_ev.payload["result"],
            }));
        }
        return Err(CoreError::Validation(format!(
            "request_id_conflict: request_id '{req_id}' already committed with different identity"
        )));
    }

    let current_rev = doc.events.len() as u64;
    if let Some(expected) = request.expected_revision
        && current_rev != expected
    {
        return Err(CoreError::Validation(format!(
            "revision_conflict: expected revision {expected}, current revision is {current_rev}"
        )));
    }

    if request.command == "admit"
        && let Some(prop_id) = request.target
        && let Some(prop) = state.proposals.get(prop_id)
    {
        // Under `.search/tree.lock`, verify neither native_parent nor any of its ancestors has units/FINISHED.json (P1-H).
        let mut cursor = prop
            .get("native_parent")
            .and_then(Value::as_str)
            .map(str::to_string);
        let mut visited_anc = BTreeSet::new();
        while let Some(anc_nid) = cursor {
            if !visited_anc.insert(anc_nid.clone()) {
                break;
            }
            if let Some(anode) = state.nodes.get(&anc_nid) {
                if let Some(aslug) = anode.get("slug").and_then(Value::as_str) {
                    let fin_path = attack_root.join(aslug).join("units").join("FINISHED.json");
                    match fs::symlink_metadata(&fin_path) {
                        Ok(_) => {
                            return Err(CoreError::Validation(format!(
                                "parent_already_finished: native ancestor node '{anc_nid}' ('{aslug}') has units/FINISHED.json on disk; run reconcile"
                            )));
                        }
                        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                        Err(err) => return Err(CoreError::format_io(&fin_path, err)),
                    }
                }
                cursor = anode
                    .get("native_parent")
                    .and_then(Value::as_str)
                    .map(str::to_string);
            } else {
                break;
            }
        }
    }
    if request.command == "begin"
        && let Some(node_id) = request.target
        && let Some(node) = state.nodes.get(node_id)
        && let Some(slug) = node.get("slug").and_then(Value::as_str)
    {
        if attack_root
            .join(slug)
            .join("units")
            .join("FINISHED.json")
            .exists()
        {
            return Err(CoreError::Validation(format!(
                "node_finished: node '{node_id}' ('{slug}') has units/FINISHED.json on disk; run reconcile"
            )));
        }
        let ppath = attack_root.join(slug).join("problem.json");
        if ppath.is_file() {
            let pdoc = read_strict_json_file(&ppath)?;
            if pdoc.get("claim").and_then(Value::as_str)
                != node["claim"].get("statement").and_then(Value::as_str)
            {
                return Err(CoreError::Validation(format!(
                    "claim_mismatch: {slug}/problem.json claim differs from admitted node claim"
                )));
            }
        }
    }

    let admission = match request.command {
        "admit" => prepare_admit_admission(attack_root, &state, request.target)?,
        "review" => prepare_review_admission(&effective_ws_root, &state, &request.spec, resolver)?,
        "accept" => prepare_accept_admission(
            attack_root,
            &effective_ws_root,
            &state,
            request.target,
            &request.spec,
            resolver,
            verifier_dir,
        )?,
        "complete" => prepare_complete_admission(
            attack_root,
            &effective_ws_root,
            &state,
            resolver,
            verifier_dir,
        )?,
        "handoff" => prepare_handoff_admission(&effective_ws_root, &request.spec)?,
        "reconcile" => prepare_reconcile_admission(attack_root, &state)?,
        _ => None,
    };

    let mut result = apply_operation(
        &mut state,
        request.command,
        request.target,
        &request.spec,
        admission.as_ref(),
        SEARCH_EVENT_POLICY_VERSION_V2,
    )?;

    let next_seq = current_rev + 1;
    state.revision = next_seq;
    let ws_root = effective_ws_root;

    // External side effects whose return payload belongs in the committed event run first;
    // local filesystem projections (admit/init/reconcile) run AFTER tree.json commits (P1-12).
    match request.command {
        "render" => {
            result = render_search_views(attack_root, &ws_root, &state)?;
        }
        "deliver-attempt" => {
            let spec_obj = require_obj(&request.spec, "deliver-attempt spec")?;
            let target_ws = delivery_target_ws
                .as_deref()
                .ok_or_else(|| CoreError::Validation("missing target workspace".into()))?;
            result = deliver_attempt_records(
                attack_root,
                &state,
                target_ws,
                spec_obj,
                on_delivery_verified,
                verifier_dir,
            )?;
        }
        "deliver-closure" => {
            let target_ws = delivery_target_ws
                .as_deref()
                .ok_or_else(|| CoreError::Validation("missing target workspace".into()))?;
            result = deliver_closure_record(
                attack_root,
                &state,
                target_ws,
                on_delivery_verified,
                verifier_dir,
            )?;
        }
        _ => {}
    }

    let mut payload = json!({
        "policy_version": SEARCH_EVENT_POLICY_VERSION_V2,
        "command": request.command,
        "target": request.target,
        "spec_digest": spec_digest,
        "spec": request.spec,
        "result": result,
    });
    if let (Some(adm), Some(payload_obj)) = (admission, payload.as_object_mut()) {
        payload_obj.insert("admission".into(), adm);
    }
    if let (Some(dws), Some(payload_obj)) = (delivery_ws_str, payload.as_object_mut()) {
        payload_obj.insert("delivery_workspace".into(), Value::String(dws));
    }
    doc.events.push(TreeEvent {
        sequence: next_seq,
        request_id: req_id.to_string(),
        kind: "service_operation".into(),
        payload,
    });
    let tree_val = serde_json::to_value(&doc).map_err(|e| CoreError::Json(e.to_string()))?;
    let _ = write_canonical_file(&tree_path, &tree_val, false)?;
    let _ = write_canonical_file(
        &search_dir.join("writer-runtime.json"),
        &json!({
            "plugin_version": CLI_VERSION_STR,
            "runtime": "exactory-rust",
            "launcher": "exactory math search",
        }),
        false,
    )?;

    match request.command {
        "init" => {
            if let Some(root_slug) = doc.contract.get("root_attack_slug").and_then(Value::as_str) {
                let stmt = doc.contract["original_claim"]
                    .get("statement")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let slug_dir = attack_root.join(root_slug);
                if !slug_dir.join("problem.json").exists() {
                    write_skeleton_attack_dir(&slug_dir, stmt)?;
                }
            }
            update_discovery_registry(&ws_root, attack_root, &state, None)?;
        }
        "focus" => {
            let sid = request.spec["session_id"].as_str().unwrap_or("");
            let fid = request.spec["focus_request_id"].as_str().unwrap_or("");
            update_discovery_registry(
                &ws_root,
                attack_root,
                &state,
                Some((sid, fid, next_seq, false)),
            )?;
        }
        "admit" => {
            if let Some(nid) = result.get("node_id").and_then(Value::as_str) {
                project_managed_node_files(attack_root, &state, nid)?;
            }
        }
        "reconcile" => {
            for nid in state.nodes.keys() {
                project_managed_node_files(attack_root, &state, nid)?;
            }
            update_discovery_registry(&ws_root, attack_root, &state, None)?;
        }
        _ => {}
    }

    Ok(json!({
        "revision": next_seq,
        "request_id": req_id,
        "result": result,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[tokio::test]
    async fn lean_verify_rejects_missing_and_empty_axiom_output()
    -> Result<(), Box<dyn std::error::Error>> {
        let tmp = tempdir()?;
        let verifier_td = tempdir()?;
        let verifier_dir = verifier_td.path().join("verifier");
        let attack_root = tmp.path().join("attack");
        let step_dir = attack_root
            .join("demo")
            .join("deterministic")
            .join("step-lean");
        fs::create_dir_all(&step_dir)?;

        let missing = verify_attack_step_in_verifier_dir(
            &attack_root,
            "demo",
            "step-lean",
            StepVerifyKind::Lean,
            Some(&verifier_dir),
        )
        .await;
        assert!(matches!(
            missing,
            Err(CoreError::Usage(ref msg)) if msg.contains("axioms-check.lean")
        ));
        assert!(!step_dir.join("result.json").exists());
        assert!(!step_dir.join("inspection.log").exists());

        #[cfg(unix)]
        {
            let outside = tmp.path().join("outside-axioms.lean");
            fs::write(&outside, "#print axioms Demo.thm\n")?;
            std::os::unix::fs::symlink(&outside, step_dir.join(LEAN_AXIOMS_CHECK_FILE_NAME))?;
            let symlinked = verify_attack_step_in_verifier_dir(
                &attack_root,
                "demo",
                "step-lean",
                StepVerifyKind::Lean,
                Some(&verifier_dir),
            )
            .await;
            assert!(matches!(
                symlinked,
                Err(CoreError::Usage(ref msg)) if msg.contains("axioms-check.lean")
            ));
            assert!(!step_dir.join("result.json").exists());
            assert!(!step_dir.join("inspection.log").exists());
        }

        let empty = parse_lean_axiom_output("");
        assert!(empty.checked_declarations.is_empty());
        assert!(empty.axioms.is_empty());
        assert_eq!(
            classify_lean_verification(0, &empty),
            (
                StepVerificationStatus::Fail,
                AxiomCheckStatus::MissingDeclarationOutput,
            )
        );

        let zero = parse_lean_axiom_output("'Demo.thm_zero' does not depend on any axioms\n");
        assert_eq!(zero.checked_declarations, vec!["Demo.thm_zero".to_string()]);
        assert!(zero.axioms.is_empty());
        assert_eq!(
            classify_lean_verification(0, &zero),
            (
                StepVerificationStatus::Pass,
                AxiomCheckStatus::PassedZeroAxioms,
            )
        );
        assert_eq!(
            classify_lean_verification(1, &zero),
            (
                StepVerificationStatus::Fail,
                AxiomCheckStatus::FailedExecution,
            )
        );

        let standard = parse_lean_axiom_output(
            "'Demo.thm_std' depends on axioms: [propext, Classical.choice, Quot.sound]\n",
        );
        assert_eq!(
            standard.checked_declarations,
            vec!["Demo.thm_std".to_string()]
        );
        assert_eq!(
            standard.axioms,
            vec![
                "propext".to_string(),
                "Classical.choice".to_string(),
                "Quot.sound".to_string(),
            ]
        );
        assert_eq!(
            classify_lean_verification(0, &standard),
            (
                StepVerificationStatus::Pass,
                AxiomCheckStatus::PassedStandard,
            )
        );

        let reduce_bool = parse_lean_axiom_output(
            "'Demo.thm_rb' depends on axioms: [propext, Lean.ofReduceBool]\n",
        );
        assert_eq!(
            classify_lean_verification(0, &reduce_bool),
            (
                StepVerificationStatus::Evidence,
                AxiomCheckStatus::NativeEvaluationOnly,
            )
        );

        let native_dec = parse_lean_axiom_output(
            "'Demo.thm_nd' depends on axioms: [Demo._native.native_decide.ax_1]\n",
        );
        assert_eq!(
            classify_lean_verification(0, &native_dec),
            (
                StepVerificationStatus::Evidence,
                AxiomCheckStatus::NativeEvaluationOnly,
            )
        );

        let sorry =
            parse_lean_axiom_output("'Demo.thm_sorry' depends on axioms: [propext, sorryAx]\n");
        assert_eq!(
            classify_lean_verification(0, &sorry),
            (
                StepVerificationStatus::Fail,
                AxiomCheckStatus::DisallowedAxiom,
            )
        );

        let custom =
            parse_lean_axiom_output("'Demo.thm_ext' depends on axioms: [External.oracleAxiom]\n");
        assert_eq!(
            classify_lean_verification(0, &custom),
            (
                StepVerificationStatus::Fail,
                AxiomCheckStatus::DisallowedAxiom,
            )
        );
        Ok(())
    }

    #[test]
    fn verify_confined_step_evidence_rejects_traversal_symlink_and_log_tamper()
    -> Result<(), Box<dyn std::error::Error>> {
        let tmp = tempdir()?;
        let attack_dir = tmp.path().join("attack").join("node-a");
        let det_dir = attack_dir.join("deterministic");
        let step_dir = det_dir.join("step-1");
        fs::create_dir_all(&step_dir)?;

        let log_bytes = b"all checks passed\n";
        let log_sha = compute_sha256_hex(log_bytes);
        fs::write(step_dir.join("inspection.log"), log_bytes)?;
        let result_val = json!({
            "step": "step-1",
            "kind": "certificate",
            "status": "pass",
            "log_sha256": log_sha,
        });
        let result_sha = write_canonical_file(&step_dir.join("result.json"), &result_val, true)?;
        let expected_ptr = StepEvidencePointer {
            step_dir: "step-1".into(),
            result_sha256: result_sha.clone(),
            log_sha256: log_sha.clone(),
            receipt_sha256: None,
        };

        let scanned =
            verify_confined_step_evidence(&attack_dir, std::slice::from_ref(&result_sha), None)?;
        assert_eq!(scanned.entries, vec![expected_ptr.clone()]);

        let pinned = verify_confined_step_evidence(
            &attack_dir,
            std::slice::from_ref(&result_sha),
            Some(std::slice::from_ref(&expected_ptr)),
        )?;
        assert_eq!(pinned.entries, vec![expected_ptr.clone()]);

        for bad_step in ["", ".", "..", "../outside", "/etc", "a/b", "a\\b"] {
            let bad_ptr = StepEvidencePointer {
                step_dir: bad_step.into(),
                result_sha256: result_sha.clone(),
                log_sha256: log_sha.clone(),
                receipt_sha256: None,
            };
            let res = verify_confined_step_evidence(
                &attack_dir,
                std::slice::from_ref(&result_sha),
                Some(std::slice::from_ref(&bad_ptr)),
            );
            assert!(matches!(res, Err(CoreError::Validation(_))));
        }

        #[cfg(unix)]
        {
            let outside_step = tmp.path().join("outside-step");
            fs::create_dir_all(&outside_step)?;
            fs::write(outside_step.join("inspection.log"), log_bytes)?;
            let _ = write_canonical_file(&outside_step.join("result.json"), &result_val, true)?;

            std::os::unix::fs::symlink(&outside_step, det_dir.join("step-link"))?;
            let dir_link_ptr = StepEvidencePointer {
                step_dir: "step-link".into(),
                result_sha256: result_sha.clone(),
                log_sha256: log_sha.clone(),
                receipt_sha256: None,
            };
            assert!(matches!(
                verify_confined_step_evidence(
                    &attack_dir,
                    std::slice::from_ref(&result_sha),
                    Some(std::slice::from_ref(&dir_link_ptr)),
                ),
                Err(CoreError::Validation(ref msg)) if msg.contains("evidence_symlink_refused")
            ));

            let res_link_dir = det_dir.join("step-result-link");
            fs::create_dir_all(&res_link_dir)?;
            fs::write(res_link_dir.join("inspection.log"), log_bytes)?;
            std::os::unix::fs::symlink(
                outside_step.join("result.json"),
                res_link_dir.join("result.json"),
            )?;
            let res_link_ptr = StepEvidencePointer {
                step_dir: "step-result-link".into(),
                result_sha256: result_sha.clone(),
                log_sha256: log_sha.clone(),
                receipt_sha256: None,
            };
            assert!(matches!(
                verify_confined_step_evidence(
                    &attack_dir,
                    std::slice::from_ref(&result_sha),
                    Some(std::slice::from_ref(&res_link_ptr)),
                ),
                Err(CoreError::Validation(ref msg)) if msg.contains("evidence_symlink_refused")
            ));

            let log_link_dir = det_dir.join("step-log-link");
            fs::create_dir_all(&log_link_dir)?;
            let _ = write_canonical_file(&log_link_dir.join("result.json"), &result_val, true)?;
            std::os::unix::fs::symlink(
                outside_step.join("inspection.log"),
                log_link_dir.join("inspection.log"),
            )?;
            let log_link_ptr = StepEvidencePointer {
                step_dir: "step-log-link".into(),
                result_sha256: result_sha.clone(),
                log_sha256: log_sha.clone(),
                receipt_sha256: None,
            };
            assert!(matches!(
                verify_confined_step_evidence(
                    &attack_dir,
                    std::slice::from_ref(&result_sha),
                    Some(std::slice::from_ref(&log_link_ptr)),
                ),
                Err(CoreError::Validation(ref msg)) if msg.contains("evidence_symlink_refused")
            ));
            fs::remove_dir_all(&log_link_dir)?;
        }

        fs::write(step_dir.join("inspection.log"), b"tampered output\n")?;
        assert!(matches!(
            verify_confined_step_evidence(&attack_dir, std::slice::from_ref(&result_sha), None),
            Err(CoreError::Validation(ref msg)) if msg.contains("evidence_log_hash_mismatch")
        ));
        assert!(matches!(
            verify_confined_step_evidence(
                &attack_dir,
                std::slice::from_ref(&result_sha),
                Some(std::slice::from_ref(&expected_ptr)),
            ),
            Err(CoreError::Validation(ref msg)) if msg.contains("evidence_log_hash_mismatch")
        ));
        Ok(())
    }

    #[test]
    fn parse_lean_axiom_output_handles_multiple_declarations()
    -> Result<(), Box<dyn std::error::Error>> {
        let output = "\n  info: checking axioms\n  'Demo.alpha' does not depend on any axioms\n'Demo.beta' depends on axioms: [propext, Classical.choice]\n'Demo.gamma' depends on axioms: [Quot.sound]\n";
        let parsed = parse_lean_axiom_output(output);
        assert_eq!(
            parsed.checked_declarations,
            vec![
                "Demo.alpha".to_string(),
                "Demo.beta".to_string(),
                "Demo.gamma".to_string(),
            ]
        );
        assert_eq!(
            parsed.axioms,
            vec![
                "propext".to_string(),
                "Classical.choice".to_string(),
                "Quot.sound".to_string(),
            ]
        );
        assert_eq!(
            classify_lean_verification(0, &parsed),
            (
                StepVerificationStatus::Pass,
                AxiomCheckStatus::PassedStandard,
            )
        );

        let mixed = "'Demo.clean' does not depend on any axioms\n'Demo.hole' depends on axioms: [propext, sorryAx]\n";
        let parsed_mixed = parse_lean_axiom_output(mixed);
        assert_eq!(
            parsed_mixed.checked_declarations,
            vec!["Demo.clean".to_string(), "Demo.hole".to_string()]
        );
        assert_eq!(
            classify_lean_verification(0, &parsed_mixed),
            (
                StepVerificationStatus::Fail,
                AxiomCheckStatus::DisallowedAxiom,
            )
        );
        Ok(())
    }

    #[test]
    fn parse_lean_axiom_output_handles_multiline_and_rejects_malformed_lists()
    -> Result<(), Box<dyn std::error::Error>> {
        let multiline =
            "'Demo.multi' depends on axioms: [\n  propext,\n  Classical.choice,\n  Quot.sound\n]\n";
        let parsed = parse_lean_axiom_output(multiline);
        assert_eq!(parsed.checked_declarations, vec!["Demo.multi".to_string()]);
        assert_eq!(
            parsed.axioms,
            vec![
                "propext".to_string(),
                "Classical.choice".to_string(),
                "Quot.sound".to_string(),
            ]
        );
        assert_eq!(
            classify_lean_verification(0, &parsed),
            (
                StepVerificationStatus::Pass,
                AxiomCheckStatus::PassedStandard,
            )
        );

        let primed = parse_lean_axiom_output("'Foo.thm'' does not depend on any axioms\n");
        assert_eq!(primed.checked_declarations, vec!["Foo.thm'".to_string()]);
        assert_eq!(
            classify_lean_verification(0, &primed),
            (
                StepVerificationStatus::Pass,
                AxiomCheckStatus::PassedZeroAxioms,
            )
        );

        let newline_bracket =
            parse_lean_axiom_output("'Bar.lem'' depends on axioms:\n\n  [propext, Quot.sound]\n");
        assert_eq!(
            newline_bracket.checked_declarations,
            vec!["Bar.lem'".to_string()]
        );
        assert_eq!(
            newline_bracket.axioms,
            vec!["propext".to_string(), "Quot.sound".to_string()]
        );

        let invalid_cases = [
            "'Demo.empty' depends on axioms: []\n",
            "'Demo.ws' depends on axioms: [   ]\n",
            "'Demo.unclosed' depends on axioms: [propext, Quot.sound\n",
            "'Demo.eof_after_colon' depends on axioms:\n",
            "'Demo.non_bracket' depends on axioms: propext\n",
            "'Demo.no_colon' depends on axioms [propext]\n",
            "'Demo.trailing_comma' depends on axioms: [propext, ]\n",
            "'Demo.leading_comma' depends on axioms: [, propext]\n",
            "'Demo.double_comma' depends on axioms: [propext,, Quot.sound]\n",
            "Demo.unquoted does not depend on any axioms\n",
            "Demo.unquoted depends on axioms: [propext]\n",
            "'Demo inner' does not depend on any axioms\n",
            "'Demo.extra' depends on axioms: [propext] trailing\n",
            "'Demo.ok' does not depend on any axioms\n[stray]\n",
            "'Demo.ok' does not depend on any axioms\nstray]\n",
            "'Demo.ok' does not depend on any axioms\n'Demo.bad' depends on axioms: []\n",
        ];
        for case in invalid_cases {
            let result = parse_lean_axiom_output(case);
            assert!(result.checked_declarations.is_empty());
            assert!(result.axioms.is_empty());
            assert_eq!(
                classify_lean_verification(0, &result),
                (
                    StepVerificationStatus::Fail,
                    AxiomCheckStatus::MissingDeclarationOutput,
                )
            );
        }

        assert!(has_lean_stderr_error(b"error: unknown identifier\n"));
        assert!(has_lean_stderr_error(
            b"axioms-check.lean:2:0: error: failed\n"
        ));
        assert!(!has_lean_stderr_error(
            b"axioms-check.lean:2:0: warning: unused variable\n"
        ));
        Ok(())
    }

    #[test]
    fn validate_step_evidence_enforces_kinds_certificate_and_lean_invariants()
    -> Result<(), Box<dyn std::error::Error>> {
        let valid_sha = "a".repeat(64);
        let cert_pass =
            json!({"step": "c1", "kind": "certificate", "status": "pass", "exit_code": 0});
        let cert_missing_exit =
            json!({"step": "c_no_exit", "kind": "certificate", "status": "pass"});
        let cert_bad_exit = json!({
            "step": "c_bad",
            "kind": "certificate",
            "status": "pass",
            "exit_code": 1
        });
        let cert_str_exit = json!({
            "step": "c_str",
            "kind": "certificate",
            "status": "pass",
            "exit_code": "0"
        });
        let cert_ev = json!({"step": "c2", "kind": "certificate", "status": "evidence"});
        let lean_zero = json!({
            "step": "l0",
            "kind": "lean",
            "status": "pass",
            "exit_code": 0,
            "axioms_check_sha256": valid_sha,
            "checked_declarations": ["Demo.l0"],
            "axioms": [],
            "axiom_check_status": "passed_zero_axioms"
        });
        let lean_std = json!({
            "step": "l1",
            "kind": "lean",
            "status": "pass",
            "exit_code": 0,
            "axioms_check_sha256": valid_sha,
            "checked_declarations": ["Demo.l1"],
            "axioms": ["propext"],
            "axiom_check_status": "passed_standard"
        });
        let lean_native = json!({
            "step": "l2",
            "kind": "lean",
            "status": "evidence",
            "exit_code": 0,
            "axioms_check_sha256": valid_sha,
            "checked_declarations": ["Demo.l2"],
            "axioms": ["Lean.ofReduceBool"],
            "axiom_check_status": "native_evaluation_only"
        });
        let lean_bad = json!({
            "step": "l3",
            "kind": "lean",
            "status": "pass",
            "exit_code": 0,
            "axioms_check_sha256": valid_sha,
            "checked_declarations": ["Demo.l3"],
            "axioms": ["sorryAx"],
            "axiom_check_status": "disallowed_axiom"
        });
        let lean_forged_sorry = json!({
            "step": "l_sorry",
            "kind": "lean",
            "status": "pass",
            "exit_code": 0,
            "axioms_check_sha256": valid_sha,
            "checked_declarations": ["Demo.forged"],
            "axioms": ["sorryAx"],
            "axiom_check_status": "passed_standard"
        });
        let lean_forged_exit = json!({
            "step": "l_exit",
            "kind": "lean",
            "status": "pass",
            "exit_code": 1,
            "axioms_check_sha256": valid_sha,
            "checked_declarations": ["Demo.forged"],
            "axioms": [],
            "axiom_check_status": "passed_zero_axioms"
        });
        let lean_missing_ax = json!({"step": "l4", "kind": "lean", "status": "pass"});
        let lean_status_mismatch = json!({
            "step": "l5",
            "kind": "lean",
            "status": "pass",
            "exit_code": 0,
            "axioms_check_sha256": valid_sha,
            "checked_declarations": ["Demo.l5"],
            "axioms": ["Lean.ofReduceBool"],
            "axiom_check_status": "native_evaluation_only"
        });
        let unknown_kind = json!({"step": "x1", "kind": "script", "status": "pass"});

        let dummy_ft = canonicalize_formal_target(
            &json!({
                "module": "Main",
                "declaration": "verified_prop",
                "proposition": "∀ n : Nat, n ≥ 1 → n + 0 = n",
                "claim_statement": "For every integer n >= 1, n + 0 = n.",
                "assumption_ids": []
            }),
            None,
            None,
        )?;
        let wrap = |v: &Value| VerifiedStepOutcome {
            result: v.clone(),
            registry_record: None,
        };
        assert!(matches!(
            validate_step_evidence_against_policy(
                &[wrap(&cert_pass)],
                "bogus-policy",
                "reviewed",
                false,
                None
            ),
            Err(CoreError::Validation(ref msg)) if msg.contains("evidence_policy_invalid")
        ));
        assert!(matches!(
            validate_step_evidence_against_policy(&[wrap(&cert_missing_exit)], "certificate", "certificate", false, None),
            Err(CoreError::Validation(ref msg)) if msg.contains("evidence_exit_code_invalid")
        ));
        assert!(matches!(
            validate_step_evidence_against_policy(
                &[wrap(&cert_pass)],
                "certificate",
                "certificate",
                true,
                None
            ),
            Err(CoreError::Validation(ref msg)) if msg.contains("evidence_receipt_missing")
        ));
        assert!(matches!(
            validate_step_evidence_against_policy(
                &[wrap(&lean_zero)],
                "lean-kernel",
                "lean-kernel",
                true,
                Some(&dummy_ft)
            ),
            Err(CoreError::Validation(ref msg)) if msg.contains("evidence_receipt_missing")
        ));
        assert!(matches!(
            validate_step_evidence_against_policy(&[wrap(&cert_bad_exit)], "certificate", "certificate", false, None),
            Err(CoreError::Validation(ref msg)) if msg.contains("evidence_exit_code_invalid")
        ));
        assert!(matches!(
            validate_step_evidence_against_policy(&[wrap(&cert_str_exit)], "certificate", "certificate", false, None),
            Err(CoreError::Validation(ref msg)) if msg.contains("evidence_exit_code_invalid")
        ));
        assert!(matches!(
            validate_step_evidence_against_policy(&[wrap(&lean_forged_sorry)], "lean-kernel", "lean-kernel", false, Some(&dummy_ft)),
            Err(CoreError::Validation(ref msg)) if msg.contains("evidence_lean_classification_mismatch")
        ));
        assert!(matches!(
            validate_step_evidence_against_policy(&[wrap(&lean_forged_exit)], "lean-kernel", "lean-kernel", false, Some(&dummy_ft)),
            Err(CoreError::Validation(ref msg)) if msg.contains("evidence_lean_classification_mismatch")
        ));

        assert!(matches!(
            validate_step_evidence_against_policy(&[wrap(&unknown_kind)], "reviewed", "reviewed", false, None),
            Err(CoreError::Validation(ref msg)) if msg.contains("evidence_kind_invalid")
        ));
        assert!(matches!(
            validate_step_evidence_against_policy(&[wrap(&cert_ev)], "certificate", "certificate", false, None),
            Err(CoreError::Validation(ref msg)) if msg.contains("evidence_policy_mismatch")
        ));
        assert!(matches!(
            validate_step_evidence_against_policy(
                &[wrap(&lean_native)],
                "certificate",
                "reviewed",
                false,
                None
            ),
            Err(CoreError::Validation(ref msg)) if msg.contains("evidence_policy_mismatch")
        ));
        assert_eq!(
            validate_step_evidence_against_policy(
                &[wrap(&cert_pass)],
                "certificate",
                "certificate",
                false,
                None
            )?,
            None
        );
        assert_eq!(
            validate_step_evidence_against_policy(
                &[wrap(&lean_zero)],
                "certificate",
                "certificate",
                false,
                None
            )?,
            Some(AxiomCheckStatus::PassedZeroAxioms)
        );
        assert!(matches!(
            validate_step_evidence_against_policy(&[wrap(&lean_missing_ax)], "reviewed", "reviewed", false, None),
            Err(CoreError::Validation(ref msg)) if msg.contains("evidence_missing_axiom_status")
        ));
        assert!(matches!(
            validate_step_evidence_against_policy(
                &[wrap(&lean_std), wrap(&lean_bad)],
                "reviewed",
                "reviewed",
                false,
                None
            ),
            Err(CoreError::Validation(ref msg)) if msg.contains("evidence_axiom_check_failed")
        ));
        assert!(matches!(
            validate_step_evidence_against_policy(&[wrap(&lean_status_mismatch)], "reviewed", "reviewed", false, None),
            Err(CoreError::Validation(ref msg)) if msg.contains("evidence_status_mismatch")
        ));
        assert!(matches!(
            validate_step_evidence_against_policy(
                &[wrap(&lean_std), wrap(&lean_native)],
                "lean-kernel",
                "lean-kernel",
                false,
                Some(&dummy_ft)
            ),
            Err(CoreError::Validation(ref msg)) if msg.contains("evidence_policy_mismatch")
        ));
        Ok(())
    }

    #[test]
    fn aggregate_acceptance_standings_picks_weakest_and_fails_closed()
    -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(
            aggregate_acceptance_standings(&[])?,
            AggregatedAcceptanceStanding::default()
        );

        let mixed = vec![
            json!({
                "id": "acceptance-000001",
                "status": "accepted",
                "isolation_assurance_tier": "observed_runtime_rollout",
                "independence_standing": "cross_family_attested",
                "axiom_check_status": "passed_zero_axioms"
            }),
            json!({
                "id": "acceptance-000002",
                "status": "accepted",
                "isolation_assurance_tier": "cli_flags_and_canary_only",
                "independence_standing": "unknown_isolation",
                "axiom_check_status": "passed_standard"
            }),
        ];
        assert_eq!(
            aggregate_acceptance_standings(&mixed)?,
            AggregatedAcceptanceStanding {
                isolation_assurance_tier: Some(IsolationAssuranceTier::CliFlagsAndCanaryOnly),
                independence_standing: Some(IndependenceStanding::UnknownIsolation),
                axiom_check_status: Some(AxiomCheckStatus::PassedStandard),
            }
        );

        let partial = vec![
            json!({
                "id": "acceptance-000001",
                "status": "accepted",
                "isolation_assurance_tier": "observed_runtime_rollout",
                "independence_standing": "cross_family_attested"
            }),
            json!({
                "id": "acceptance-000002",
                "status": "accepted"
            }),
        ];
        assert_eq!(
            aggregate_acceptance_standings(&partial)?,
            AggregatedAcceptanceStanding::default()
        );

        let contaminated_with_missing = vec![
            json!({
                "id": "acceptance-000001",
                "status": "accepted",
                "standard": "lean-kernel",
                "independence_standing": "contaminated",
                "axiom_check_status": "passed_zero_axioms"
            }),
            json!({
                "id": "acceptance-000002",
                "status": "accepted",
                "standard": "lean-kernel"
            }),
        ];
        assert_eq!(
            aggregate_acceptance_standings(&contaminated_with_missing)?,
            AggregatedAcceptanceStanding {
                isolation_assurance_tier: None,
                independence_standing: Some(IndependenceStanding::Contaminated),
                axiom_check_status: None,
            }
        );

        let lean_native_with_missing = vec![
            json!({
                "id": "acceptance-000001",
                "status": "accepted",
                "standard": "lean-kernel",
                "independence_standing": "bypassed",
                "axiom_check_status": "native_evaluation_only"
            }),
            json!({
                "id": "acceptance-000002",
                "status": "accepted",
                "standard": "lean-kernel"
            }),
        ];
        assert_eq!(
            aggregate_acceptance_standings(&lean_native_with_missing)?,
            AggregatedAcceptanceStanding {
                isolation_assurance_tier: None,
                independence_standing: Some(IndependenceStanding::Bypassed),
                axiom_check_status: Some(AxiomCheckStatus::NativeEvaluationOnly),
            }
        );

        let unknown = vec![json!({
            "id": "acceptance-000003",
            "status": "accepted",
            "isolation_assurance_tier": "unrecognized_tier"
        })];
        assert!(aggregate_acceptance_standings(&unknown).is_err());
        Ok(())
    }

    #[test]
    fn verify_confined_step_evidence_rejects_duplicate_and_unreferenced_pointers()
    -> Result<(), Box<dyn std::error::Error>> {
        let tmp = tempdir()?;
        let attack_dir = tmp.path().join("attack").join("node-a");
        let step1 = attack_dir.join("deterministic").join("step-1");
        let step2 = attack_dir.join("deterministic").join("step-2");
        fs::create_dir_all(&step1)?;
        fs::create_dir_all(&step2)?;

        let log1 = b"step 1 ok\n";
        let log1_sha = compute_sha256_hex(log1);
        fs::write(step1.join("inspection.log"), log1)?;
        let res1_sha = write_canonical_file(
            &step1.join("result.json"),
            &json!({"step": "step-1", "kind": "certificate", "status": "pass", "log_sha256": log1_sha}),
            true,
        )?;
        let ptr1 = StepEvidencePointer {
            step_dir: "step-1".into(),
            result_sha256: res1_sha.clone(),
            log_sha256: log1_sha,
            receipt_sha256: None,
        };

        let log2 = b"step 2 ok\n";
        let log2_sha = compute_sha256_hex(log2);
        fs::write(step2.join("inspection.log"), log2)?;
        let res2_sha = write_canonical_file(
            &step2.join("result.json"),
            &json!({"step": "step-2", "kind": "certificate", "status": "pass", "log_sha256": log2_sha}),
            true,
        )?;
        let ptr2 = StepEvidencePointer {
            step_dir: "step-2".into(),
            result_sha256: res2_sha,
            log_sha256: log2_sha,
            receipt_sha256: None,
        };

        assert!(matches!(
            verify_confined_step_evidence(
                &attack_dir,
                std::slice::from_ref(&res1_sha),
                Some(&[ptr1.clone(), ptr1.clone()]),
            ),
            Err(CoreError::Validation(ref msg)) if msg.contains("evidence_duplicate_step_dir")
        ));
        assert!(matches!(
            verify_confined_step_evidence(
                &attack_dir,
                std::slice::from_ref(&res1_sha),
                Some(&[ptr1, ptr2]),
            ),
            Err(CoreError::Validation(ref msg)) if msg.contains("evidence_unexpected_artifact")
        ));

        #[cfg(unix)]
        {
            let link_attack = tmp.path().join("attack-link");
            std::os::unix::fs::symlink(&attack_dir, &link_attack)?;
            assert!(matches!(
                canonicalize_deterministic_root(&link_attack),
                Err(CoreError::Validation(ref msg)) if msg.contains("evidence_symlink_refused")
            ));
        }
        Ok(())
    }

    #[test]
    fn sandbox_probe_evaluator_rejects_inconclusive_execution_failures() {
        let mk =
            |exit_code, timed_out, terminated_by_signal, out: &[u8], trunc| StepProcessOutput {
                exit_code,
                timed_out,
                terminated_by_signal,
                stdout: out.to_vec(),
                stderr: Vec::new(),
                combined_log: out.to_vec(),
                is_stdout_truncated: trunc,
                is_stderr_truncated: false,
            };
        assert!(evaluate_sandbox_probe_token(
            &mk(0, false, false, b"READ_DENIED\n", false),
            "READ_DENIED"
        ));
        assert!(!evaluate_sandbox_probe_token(
            &mk(-1, true, false, b"READ_DENIED", false),
            "READ_DENIED"
        ));
        assert!(!evaluate_sandbox_probe_token(
            &mk(-1, false, true, b"READ_DENIED", false),
            "READ_DENIED"
        ));
        assert!(!evaluate_sandbox_probe_token(
            &mk(1, false, false, b"READ_DENIED", false),
            "READ_DENIED"
        ));
        assert!(!evaluate_sandbox_probe_token(
            &mk(0, false, false, b"READ_DENIED", true),
            "READ_DENIED"
        ));
        assert!(!evaluate_sandbox_probe_token(
            &mk(0, false, false, b"READ_ALLOWED", false),
            "READ_DENIED"
        ));
        assert!(!evaluate_sandbox_probe_token(
            &mk(0, false, false, b"", false),
            "WRITE_DENIED"
        ));
        // P1-4: Verify backend-aware OS denial evaluator rejects inner helper failures,
        // missing commands, infrastructure control failures, and mismatched error classes.
        let mac_read = &["operation not permitted", "permission denied"];
        let linux_read = &[
            "no such file",
            "permission denied",
            "operation not permitted",
        ];
        let write_toks = &[
            "operation not permitted",
            "permission denied",
            "read-only file system",
        ];
        assert!(evaluate_sandbox_denial_probe(
            &mk(
                0,
                false,
                false,
                b"READ_DENIED:/bin/sh: /path/secret: Operation not permitted\n",
                false
            ),
            "READ_DENIED:",
            "/path/secret",
            mac_read
        ));
        assert!(evaluate_sandbox_denial_probe(
            &mk(
                0,
                false,
                false,
                b"READ_DENIED:/bin/sh: 1: cannot open /path/secret: No such file\n",
                false
            ),
            "READ_DENIED:",
            "/path/secret",
            linux_read
        ));
        assert!(evaluate_sandbox_denial_probe(
            &mk(
                0,
                false,
                false,
                b"WRITE_DENIED:/bin/sh: /ro/file: Read-only file system\n",
                false
            ),
            "WRITE_DENIED:",
            "/ro/file",
            write_toks
        ));
        // P2-3: Valid path containing "allowed" MUST still pass when OS reason is Operation not permitted!
        assert!(evaluate_sandbox_denial_probe(
            &mk(
                0,
                false,
                false,
                b"READ_DENIED:/bin/sh: /tmp/allowed-dir/secret: Operation not permitted\n",
                false
            ),
            "READ_DENIED:",
            "/tmp/allowed-dir/secret",
            mac_read
        ));
        // P2-3: Adversarial path containing "permission denied" MUST fail when actual OS reason is ENOENT on macOS!
        assert!(!evaluate_sandbox_denial_probe(
            &mk(
                0,
                false,
                false,
                b"READ_DENIED:/bin/sh: /tmp/permission denied/secret: No such file or directory\n",
                false
            ),
            "READ_DENIED:",
            "/tmp/permission denied/secret",
            mac_read
        ));
        // Wrong error class on macOS (e.g. ENOENT instead of EPERM/EACCES) MUST fail!
        assert!(!evaluate_sandbox_denial_probe(
            &mk(
                0,
                false,
                false,
                b"READ_DENIED:/bin/sh: /missing: No such file or directory\n",
                false
            ),
            "READ_DENIED:",
            "/missing",
            mac_read
        ));
        // Inner helper execution failure ("command not found", syntax error, infra control) MUST fail!
        assert!(!evaluate_sandbox_denial_probe(
            &mk(
                0,
                false,
                false,
                b"READ_DENIED:/bin/sh: cat: command not found\n",
                false
            ),
            "READ_DENIED:",
            "/path/secret",
            linux_read
        ));
        assert!(!evaluate_sandbox_denial_probe(
            &mk(2, false, false, b"INFRA_CTRL_FAILED", false),
            "READ_DENIED:",
            "/path/secret",
            mac_read
        ));
        assert!(!evaluate_sandbox_denial_probe(
            &mk(0, false, false, b"READ_ALLOWED", false),
            "READ_DENIED:",
            "/path/secret",
            mac_read
        ));
        assert!(!evaluate_sandbox_denial_probe(
            &mk(0, false, false, b"READ_DENIED:", false),
            "READ_DENIED:",
            "/path/secret",
            mac_read
        ));
        assert!(!evaluate_sandbox_denial_probe(
            &mk(
                -1,
                true,
                false,
                b"READ_DENIED:Operation not permitted",
                false
            ),
            "READ_DENIED:",
            "/path/secret",
            mac_read
        ));
    }

    #[test]
    fn lean_dependency_snapshot_rejects_duplicate_modules_and_sysroot_shadowing()
    -> Result<(), Box<dyn std::error::Error>> {
        let td = tempfile::tempdir()?;
        let step_dir = td.path().join("step");
        let sysroot_lib = td.path().join("sysroot_lib");
        let main_lib = step_dir.join(".lake/build/lib/lean");
        let pkg_lib = step_dir.join(".lake/packages/depA/.lake/build/lib/lean");
        fs::create_dir_all(&main_lib)?;
        fs::create_dir_all(&pkg_lib)?;
        fs::create_dir_all(sysroot_lib.join("Init"))?;
        let step_dir = fs::canonicalize(&step_dir)?;
        let sysroot_lib = fs::canonicalize(&sysroot_lib)?;
        let main_lib = step_dir.join(".lake/build/lib/lean");
        let pkg_lib = step_dir.join(".lake/packages/depA/.lake/build/lib/lean");

        // Positive: distinct modules in main and sub-package succeed and freeze read-only.
        fs::write(main_lib.join("Main.olean"), b"main-olean-bytes")?;
        fs::write(pkg_lib.join("Helper.olean"), b"helper-olean-bytes")?;
        fs::write(sysroot_lib.join("Init/Prelude.olean"), b"prelude-bytes")?;
        let ok_snap = snapshot_confined_lean_dependency_env(&step_dir, &sysroot_lib)?;
        assert!(ok_snap.modules.contains_key("Main"));
        assert!(ok_snap.modules.contains_key("Helper"));
        assert_eq!(ok_snap.modules.len(), 2);
        drop(ok_snap);

        // Negative 1: duplicate module across two confined lib roots fails closed!
        fs::write(main_lib.join("Helper.olean"), b"forged-helper-bytes")?;
        let dup_err = snapshot_confined_lean_dependency_env(&step_dir, &sysroot_lib)
            .err()
            .ok_or("duplicate module across search paths must fail closed")?;
        assert!(
            dup_err
                .to_string()
                .contains("evidence_lean_dependency_ambiguous"),
            "expected evidence_lean_dependency_ambiguous for duplicate module, got: {dup_err}"
        );
        fs::remove_file(main_lib.join("Helper.olean"))?;

        // Negative 2: project module shadowing sysroot Init.Prelude fails closed!
        fs::create_dir_all(main_lib.join("Init"))?;
        fs::write(main_lib.join("Init/Prelude.olean"), b"shadowed-prelude")?;
        let shadow_err = snapshot_confined_lean_dependency_env(&step_dir, &sysroot_lib)
            .err()
            .ok_or("sysroot module shadowing must fail closed")?;
        assert!(
            shadow_err
                .to_string()
                .contains("evidence_lean_dependency_ambiguous"),
            "expected evidence_lean_dependency_ambiguous for sysroot shadowing, got: {shadow_err}"
        );
        Ok(())
    }

    #[test]
    fn lean_companion_orphans_and_sysroot_semantic_digest_sensitivity()
    -> Result<(), Box<dyn std::error::Error>> {
        let td = tempfile::tempdir()?;
        let step_dir = td.path().join("step");
        let sysroot_lib = td.path().join("sysroot_lib");
        let main_lib = step_dir.join(".lake/build/lib/lean");
        fs::create_dir_all(&main_lib)?;
        fs::create_dir_all(sysroot_lib.join("Init"))?;
        let step_dir = fs::canonicalize(&step_dir)?;
        let sysroot_lib = fs::canonicalize(&sysroot_lib)?;
        let main_lib = step_dir.join(".lake/build/lib/lean");

        fs::write(main_lib.join("Main.olean"), b"main-olean-v1")?;
        fs::write(main_lib.join("Main.olean.private"), b"main-priv-v1")?;
        fs::write(
            sysroot_lib.join("Init/Prelude.olean"),
            b"sysroot-prelude-v1",
        )?;

        // Negative P1-1: orphan companion without primary `.olean` MUST fail closed!
        fs::write(main_lib.join("Ghost.olean.server"), b"orphan-server")?;
        let orphan_err = snapshot_confined_lean_dependency_env(&step_dir, &sysroot_lib)
            .err()
            .ok_or("orphan companion artifact must fail closed")?;
        assert!(
            orphan_err
                .to_string()
                .contains("evidence_lean_dependency_ambiguous"),
            "expected evidence_lean_dependency_ambiguous for orphan companion, got: {orphan_err}"
        );
        fs::remove_file(main_lib.join("Ghost.olean.server"))?;

        // Positive P1-1 + P1-2: snapshot captures companion AND changing sysroot `.olean` changes conclusion_semantic_digest!
        let snap1 = snapshot_confined_lean_dependency_env(&step_dir, &sysroot_lib)?;
        assert!(
            snap1.modules["Main"]
                .companions
                .contains_key(".olean.private"),
            "companion digest must be captured"
        );
        let lean_sha = "a".repeat(64);
        let nonce = "nonce-p12-unit";
        let stdout = format!(
            "===EXACTORY_KERNEL_SEMANTICS_BEGIN:{nonce}===\n\
===IMPORTED_MODULES===target:Main,project:Main,sysroot:Init.Prelude\n\
===AXIOMS===\n\
===CONCLUSION_SYSROOT_MODS===Init.Prelude\n\
===CONCLUSION_BEGIN===\n\
(forall n : Nat, n = n)\n\
===CONCLUSION_END===\n\
===EXACTORY_KERNEL_SEMANTICS_END:{nonce}===\n"
        );
        let (sem1, _) = parse_lean_kernel_semantics_output(
            &stdout,
            &LeanSemanticsParseContext {
                lean_program_sha256: &lean_sha,
                target_decl: "Main",
                expected_premises: 0,
                expected_nonce: nonce,
                dep_snapshot: &snap1,
                sysroot_lib: &sysroot_lib,
            },
        )?;
        assert!(
            sem1["sysroot_environment_digest"]
                .as_str()
                .is_some_and(|s| s.len() == 64),
            "must emit sysroot_environment_digest: {sem1}"
        );

        // Mutate referenced sysroot `.olean` bytes while keeping lean_program_sha256 and expression text IDENTICAL!
        fs::write(
            sysroot_lib.join("Init/Prelude.olean"),
            b"sysroot-prelude-v2-different",
        )?;
        let (sem2, _) = parse_lean_kernel_semantics_output(
            &stdout,
            &LeanSemanticsParseContext {
                lean_program_sha256: &lean_sha,
                target_decl: "Main",
                expected_premises: 0,
                expected_nonce: nonce,
                dep_snapshot: &snap1,
                sysroot_lib: &sysroot_lib,
            },
        )?;
        assert_ne!(
            sem1["sysroot_environment_digest"], sem2["sysroot_environment_digest"],
            "mutating sysroot .olean must change sysroot_environment_digest"
        );
        assert_ne!(
            sem1["conclusion_semantic_digest"], sem2["conclusion_semantic_digest"],
            "mutating referenced sysroot .olean MUST change conclusion_semantic_digest even with identical lean_program_sha256"
        );
        Ok(())
    }

    #[test]
    fn well_founded_disproof_bounds_invariant_across_unstratified_cycle_and_extra_nodes()
    -> Result<(), Box<dyn std::error::Error>> {
        // Exact Astra Round 17 P0-1 4-obligation system:
        // cex(A) <- [B, C], cex(C) <- [D], cex(B) <- [A], cex(D) <- [].
        // Under Van Gelder WFS: L* = {D}, U* = {A, B, D}; A and B are undefined/conflicted,
        // C is outside U* (so C is proved), D is in L* (so D is conflicted/disproved).
        for include_extra in [false, true] {
            let mut obs: BTreeSet<String> = ["A", "B", "C", "D"]
                .into_iter()
                .map(str::to_string)
                .collect();
            if include_extra {
                obs.insert("E".to_string());
                obs.insert("F".to_string());
            }
            let bounds = compute_well_founded_disproof_bounds(&obs, |excluded| {
                let mut next = BTreeSet::new();
                next.insert("D".to_string());
                if !excluded.contains("D") {
                    next.insert("C".to_string());
                }
                if !excluded.contains("A") {
                    next.insert("B".to_string());
                }
                if !excluded.contains("B") && !excluded.contains("C") {
                    next.insert("A".to_string());
                }
                Ok(next)
            })?;
            let exp_l: BTreeSet<String> = ["D"].into_iter().map(str::to_string).collect();
            let exp_u: BTreeSet<String> = ["A", "B", "D"].into_iter().map(str::to_string).collect();
            assert_eq!(
                bounds.definitely_disproved, exp_l,
                "include_extra={include_extra}"
            );
            assert_eq!(
                bounds.possibly_disproved, exp_u,
                "include_extra={include_extra}"
            );
        }
        Ok(())
    }
}
