use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use chrono::Utc;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use crate::CLI_VERSION_STR;
use crate::error::{CoreError, CoreResult};
use crate::fs_atomic::{
    compute_sha256_hex, ensure_private_dir, read_regular_file, write_atomic_bytes,
};
use crate::openness::OPENNESS_OUTCOMES;
use crate::review::put_immutable_record;
use crate::store::{
    ResearchStore, compute_canonical_digest, encode_canonical_json, validate_sha256_hex,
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
    "set-aside",
    "end-objective",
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

#[must_use]
pub fn is_native_attempt_resolved(native: &Value) -> bool {
    let proof_status = native
        .get("state")
        .and_then(|s| s.get("proof_status"))
        .and_then(Value::as_str);
    if proof_status == Some("invalidated") {
        return false;
    }
    if matches!(proof_status, Some("proved" | "disproved")) {
        return true;
    }
    let root_ob = native
        .get("contract")
        .and_then(|c| c.get("root_obligation"))
        .and_then(Value::as_str)
        .unwrap_or("obligation-000001");
    if native
        .get("obligations")
        .and_then(Value::as_array)
        .is_some_and(|obs| {
            obs.iter().any(|o| {
                o.get("id").and_then(Value::as_str) == Some(root_ob)
                    && o.get("status").and_then(Value::as_str) == Some("accepted")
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
                a.get("status").and_then(Value::as_str) == Some("accepted")
                    && a.get("obligation_id").and_then(Value::as_str) == Some(root_ob)
                    && matches!(
                        a.get("outcome").and_then(Value::as_str),
                        Some("proof" | "counterexample")
                    )
            })
        })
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

fn list_direct_children(attack_root: &Path, parent_slug: &str) -> CoreResult<Vec<String>> {
    let mut children = Vec::new();
    let Ok(entries) = fs::read_dir(attack_root) else {
        return Ok(children);
    };
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if name.starts_with('.') || name == parent_slug {
            continue;
        }
        let parent_file = entry.path().join("parent.json");
        if parent_file.is_file()
            && let Ok(val) = read_strict_json_file(&parent_file)
            && val.get("parent").and_then(Value::as_str) == Some(parent_slug)
        {
            children.push(name);
        }
    }
    children.sort();
    Ok(children)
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
    if let Some(parent_slug) = parent {
        validate_slug(parent_slug)?;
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
        if parent_dir.join("parent.json").is_file() {
            return Err(CoreError::Validation(format!(
                "native_nesting_depth_exceeded: parent '{parent_slug}' is already a native child (depth 1 maximum)"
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

pub fn check_attack_unit(attack_root: &Path, slug: &str, unit_num: u64) -> CoreResult<Value> {
    validate_slug(slug)?;
    if unit_num == 0 {
        return Err(CoreError::Usage("unit number must be >= 1".into()));
    }
    let dir = attack_root.join(slug);
    let unit_dir = dir.join("units").join(unit_num.to_string());
    let stamp_path = unit_dir.join("check-unit.json");
    if stamp_path.exists() {
        let _ = fs::remove_file(&stamp_path);
    }
    if !is_file_non_empty(&dir.join("units").join("INVENTORY.md")) {
        return Err(CoreError::Validation(
            "units/INVENTORY.md must exist and be non-empty before check-unit".into(),
        ));
    }

    let unit_path = unit_dir.join("unit.json");
    let raw_bytes = read_regular_file(&unit_path)?;
    let unit_sha = compute_sha256_hex(&raw_bytes);
    let unit = read_strict_json_file(&unit_path)?;
    let obj = require_obj(&unit, "unit.json")?;
    let _ = require_str(obj, "statement")?;
    let form = require_enum(obj, "form", UNIT_FORMS)?;
    let _ = require_str(obj, "novelty")?;
    let evidence = obj
        .get("evidence")
        .and_then(Value::as_array)
        .ok_or_else(|| CoreError::Validation("unit.json missing 'evidence' array".into()))?;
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
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();

    let journal = read_journal_lines(&dir)?;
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

    for ev in evidence.iter().filter_map(Value::as_str) {
        let res_path = dir.join("deterministic").join(ev).join("result.json");
        if res_path.is_file()
            && let Ok(res) = read_strict_json_file(&res_path)
            && res.get("status").and_then(Value::as_str) != Some("pass")
            && form != "counterexample-or-computational-evidence"
        {
            return Err(CoreError::Validation(
                "non-pass deterministic step requires form 'counterexample-or-computational-evidence'".into(),
            ));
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

    let stamp = json!({"unit_sha256": unit_sha});
    let _ = write_canonical_file(&stamp_path, &stamp, false)?;
    Ok(stamp)
}

pub fn finish_attack(attack_root: &Path, slug: &str) -> CoreResult<Value> {
    validate_slug(slug)?;
    let dir = attack_root.join(slug);
    let children = list_direct_children(attack_root, slug)?;
    let unfinished: Vec<String> = children
        .into_iter()
        .filter(|c| {
            !attack_root
                .join(c)
                .join("units")
                .join("FINISHED.json")
                .is_file()
        })
        .collect();
    if !unfinished.is_empty() {
        return Err(CoreError::Validation(format!(
            "unfinished_children: direct children lack units/FINISHED.json: {unfinished:?}"
        )));
    }

    let units_dir = dir.join("units");
    fs::create_dir_all(&units_dir).map_err(|e| CoreError::format_io(&units_dir, e))?;
    let mut unit_nums: Vec<u64> = Vec::new();
    for entry in fs::read_dir(&units_dir).map_err(|e| CoreError::format_io(&units_dir, e))? {
        let entry = entry.map_err(|e| CoreError::format_io(&units_dir, e))?;
        if entry.path().is_dir()
            && let Some(name) = entry.file_name().to_str()
            && let Ok(num) = name.parse::<u64>()
        {
            unit_nums.push(num);
        }
    }
    unit_nums.sort();

    let finished_doc = if unit_nums.is_empty() {
        if !is_file_non_empty(&dir.join("study").join("problem.md"))
            || !is_file_non_empty(&dir.join("novelty.md"))
        {
            return Err(CoreError::Validation(
                "stage-3 finish requires non-empty study/problem.md and novelty.md".into(),
            ));
        }
        json!({"outcome": "solved-in-literature", "units": []})
    } else {
        for num in &unit_nums {
            let udir = units_dir.join(num.to_string());
            let raw = read_regular_file(&udir.join("unit.json"))?;
            let actual_sha = compute_sha256_hex(&raw);
            let stamp = read_strict_json_file(&udir.join("check-unit.json"))?;
            if stamp.get("unit_sha256").and_then(Value::as_str) != Some(actual_sha.as_str()) {
                return Err(CoreError::Validation(format!(
                    "unit {num} check-unit.json digest is stale; re-run check-unit"
                )));
            }
            if !is_file_non_empty(&udir.join("draft.md"))
                || !is_file_non_empty(&udir.join("evaluation.md"))
            {
                return Err(CoreError::Validation(format!(
                    "unit {num} requires non-empty draft.md and evaluation.md"
                )));
            }
        }
        json!({"outcome": "cashed-out", "units": unit_nums})
    };

    let _ = write_canonical_file(&units_dir.join("FINISHED.json"), &finished_doc, false)?;
    Ok(finished_doc)
}

pub fn compute_attack_status(attack_root: &Path, slug: &str) -> CoreResult<Value> {
    validate_slug(slug)?;
    let dir = attack_root.join(slug);
    let stage = if let Ok(fin) = read_strict_json_file(&dir.join("units").join("FINISHED.json")) {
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
    let children = list_direct_children(attack_root, slug)?;
    Ok(json!({
        "slug": slug,
        "stage": stage,
        "budget": budget,
        "children": children,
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

async fn run_sanitized_step(
    program: &str,
    args: &[&str],
    dir: &Path,
) -> CoreResult<(i32, Vec<u8>)> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env("OMP_NUM_THREADS", "1")
        .env("OPENBLAS_NUM_THREADS", "1")
        .env("MKL_NUM_THREADS", "1");
    for (k, _) in std::env::vars() {
        let upper = k.to_ascii_uppercase();
        if upper.contains("API_KEY")
            || upper.contains("TOKEN")
            || upper.contains("SECRET")
            || upper.starts_with("LD_")
            || upper.starts_with("DYLD_")
        {
            cmd.env_remove(&k);
        }
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| CoreError::Validation(format!("failed to spawn '{program}': {e}")))?;
    let mut out_pipe = child
        .stdout
        .take()
        .ok_or_else(|| CoreError::Validation("stdout pipe unavailable".into()))?;
    let mut err_pipe = child
        .stderr
        .take()
        .ok_or_else(|| CoreError::Validation("stderr pipe unavailable".into()))?;

    let read_fut = async {
        let mut out_buf = Vec::new();
        let mut err_buf = Vec::new();
        let _ = (&mut out_pipe)
            .take(OUTPUT_LIMIT_BYTES)
            .read_to_end(&mut out_buf)
            .await;
        let _ = (&mut err_pipe)
            .take(OUTPUT_LIMIT_BYTES)
            .read_to_end(&mut err_buf)
            .await;
        let status = child.wait().await;
        (status, out_buf, err_buf)
    };
    let (status_res, mut out_buf, err_buf) =
        match tokio::time::timeout(Duration::from_secs(STEP_TIMEOUT_SECS), read_fut).await {
            Ok(triple) => triple,
            Err(_) => return Ok((-1, b"verification step timed out\n".to_vec())),
        };
    let code = status_res
        .map_err(|e| CoreError::format_io(dir, e))?
        .code()
        .unwrap_or(-1);
    if !err_buf.is_empty() {
        out_buf.extend_from_slice(b"\n--- STDERR ---\n");
        out_buf.extend_from_slice(&err_buf);
    }
    Ok((code, out_buf))
}

pub async fn verify_attack_step(
    attack_root: &Path,
    slug: &str,
    step_dir: &str,
    kind: StepVerifyKind,
) -> CoreResult<Value> {
    validate_slug(slug)?;
    if step_dir.is_empty() || step_dir.contains('/') || step_dir.contains("..") {
        return Err(CoreError::Usage(format!("invalid step_dir '{step_dir}'")));
    }
    let dir = attack_root.join(slug).join("deterministic").join(step_dir);
    if !dir.is_dir() {
        return Err(CoreError::Usage(format!(
            "step directory does not exist: {}",
            dir.display()
        )));
    }
    let started = Instant::now();
    let (status, exit_code, log_bytes, axioms) = match kind {
        StepVerifyKind::Certificate => {
            if !dir.join("check.sh").is_file() {
                return Err(CoreError::Usage("certificate step missing check.sh".into()));
            }
            let (code, log) = run_sanitized_step("/bin/sh", &["check.sh"], &dir).await?;
            let st = if code == 0 { "pass" } else { "fail" };
            (st.to_string(), code, log, Vec::new())
        }
        StepVerifyKind::Lean => {
            let (build_code, mut log) = run_sanitized_step("lake", &["build"], &dir).await?;
            if build_code != 0 {
                ("fail".to_string(), build_code, log, Vec::new())
            } else if dir.join("axioms-check.lean").is_file() {
                let (ax_code, ax_log) =
                    run_sanitized_step("lake", &["env", "lean", "axioms-check.lean"], &dir).await?;
                log.extend_from_slice(&ax_log);
                let text = String::from_utf8_lossy(&ax_log);
                let mut found_axioms = Vec::new();
                for line in text.lines() {
                    if let Some((_, rest)) = line.split_once("depends on axioms: [")
                        && let Some(inner) = rest.strip_suffix(']')
                    {
                        for ax in inner.split(',') {
                            let t = ax.trim();
                            if !t.is_empty() {
                                found_axioms.push(t.to_string());
                            }
                        }
                    }
                }
                let st = if ax_code == 0 {
                    classify_lean_axioms(&found_axioms)
                } else {
                    "fail"
                };
                (st.to_string(), ax_code, log, found_axioms)
            } else {
                ("pass".to_string(), 0, log, Vec::new())
            }
        }
    };

    write_atomic_bytes(&dir.join("inspection.log"), &log_bytes, false)?;
    let result = json!({
        "step": step_dir,
        "kind": if kind == StepVerifyKind::Lean { "lean" } else { "certificate" },
        "status": status,
        "exit_code": exit_code,
        "duration_s": started.elapsed().as_secs_f64(),
        "axioms": axioms,
        "log_sha256": compute_sha256_hex(&log_bytes),
    });
    let _ = write_canonical_file(&dir.join("result.json"), &result, false)?;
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
    })
}

fn alloc_id(state: &mut ControllerState, kind: &str) -> String {
    let entry = state.next_ids.entry(kind.to_string()).or_insert(1);
    let current = *entry;
    *entry += 1;
    format!("{kind}-{current:06}")
}

fn refresh_obligation_statuses(state: &mut ControllerState) {
    let mut accepted_obs = BTreeSet::new();
    for acc in state.acceptances.values() {
        if acc.get("status").and_then(Value::as_str) == Some("accepted")
            && matches!(
                acc.get("outcome").and_then(Value::as_str),
                Some("proof" | "counterexample")
            )
            && let Some(oid) = acc.get("obligation_id").and_then(Value::as_str)
        {
            accepted_obs.insert(oid.to_string());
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
                            .all(|p| accepted_obs.contains(p))
                });
            if premises_ok && accepted_obs.insert(concl.to_string()) {
                changed = true;
            }
        }
    }
    for (oid, ob) in &mut state.obligations {
        let status = if accepted_obs.contains(oid) {
            "accepted"
        } else {
            "open"
        };
        if let Some(m) = ob.as_object_mut() {
            m.insert("status".into(), Value::String(status.into()));
        }
    }
}

fn compute_root_support(state: &ControllerState) -> CoreResult<Option<&'static str>> {
    let has_proof = state.acceptances.values().any(|a| {
        a.get("status").and_then(Value::as_str) == Some("accepted")
            && a.get("obligation_id").and_then(Value::as_str) == Some("obligation-000001")
            && a.get("outcome").and_then(Value::as_str) == Some("proof")
    }) || state.routes.values().any(|r| {
        r.get("status").and_then(Value::as_str) != Some("abandoned")
            && r.get("conclusion").and_then(Value::as_str) == Some("obligation-000001")
            && r.get("premises")
                .and_then(Value::as_array)
                .is_some_and(|ps| {
                    !ps.is_empty()
                        && ps.iter().filter_map(Value::as_str).all(|pid| {
                            state
                                .obligations
                                .get(pid)
                                .and_then(|o| o.get("status"))
                                .and_then(Value::as_str)
                                == Some("accepted")
                        })
                })
    });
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
) -> CoreResult<Value> {
    if compute_canonical_digest(&state.contract)? != state.contract_digest {
        return Err(CoreError::Validation(
            "contract_changed: frozen objective contract digest mismatch".into(),
        ));
    }
    match command {
        "init" => Ok(json!({
            "objective_id": state.objective_id,
            "contract_digest": state.contract_digest,
            "root_obligation": "obligation-000001",
        })),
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
                state.nonprogress_replans += 1;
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

            if let Some(route_spec) = obj.get("route").and_then(Value::as_object) {
                let concl = require_str(route_spec, "conclusion")?;
                let premises: Vec<String> = route_spec
                    .get("premises")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                check_route_dag_acyclic(&state.routes, concl, &premises)?;
                let route_id = alloc_id(state, "route");
                state.routes.insert(
                    route_id.clone(),
                    json!({"id": route_id, "conclusion": concl, "premises": premises, "status": "hypothesis"}),
                );
            }

            let prop_id = alloc_id(state, "proposal");
            let mut rec = obj.clone();
            rec.insert("id".into(), Value::String(prop_id.clone()));
            rec.insert("category".into(), Value::String(category.into()));
            rec.insert("obligation_id".into(), Value::String(obligation_id.clone()));
            rec.insert("status".into(), Value::String("proposed".into()));
            state.proposals.insert(prop_id.clone(), Value::Object(rec));
            Ok(json!({"proposal_id": prop_id, "obligation_id": obligation_id}))
        }
        "review" => {
            let obj = require_obj(spec, "review spec")?;
            let target_id = require_str(obj, "target_id")?;
            let kind = require_enum(obj, "kind", &["proposal", "result", "recovery"])?;
            let decision = require_enum(obj, "decision", &["approve", "revise", "reject"])?;
            let reviewer = require_obj(
                obj.get("reviewer")
                    .ok_or_else(|| CoreError::Validation("review missing 'reviewer'".into()))?,
                "reviewer",
            )?;
            let _ = require_str(reviewer, "id")?;
            let _ = require_str(reviewer, "attestation_id")?;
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
            state.reviews.insert(rev_id.clone(), Value::Object(rec));
            Ok(json!({"review_id": rev_id}))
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
            for rv in state.reviews.values() {
                let ok = rv.get("target_id").and_then(Value::as_str) == Some(prop_id)
                    && rv.get("kind").and_then(Value::as_str) == Some("proposal")
                    && rv.get("decision").and_then(Value::as_str) == Some("approve")
                    && rv
                        .get("blocking_objections")
                        .and_then(Value::as_array)
                        .is_none_or(Vec::is_empty);
                if ok && let Some(rid) = rv["reviewer"].get("id").and_then(Value::as_str) {
                    approvers.insert(rid.to_ascii_lowercase());
                }
            }
            if approvers.len() < required_reviews {
                return Err(CoreError::Validation(format!(
                    "proposal '{prop_id}' requires {required_reviews} independent approving review(s) (found {})",
                    approvers.len()
                )));
            }

            if let Some(parent_id) = prop.get("native_parent").and_then(Value::as_str) {
                let pnode = state.nodes.get(parent_id).ok_or_else(|| {
                    CoreError::Validation(format!("unknown native_parent node '{parent_id}'"))
                })?;
                if pnode.get("native_parent").is_some_and(|v| !v.is_null())
                    || pnode.get("status").and_then(Value::as_str) == Some("finished")
                {
                    return Err(CoreError::Validation(
                        "native_nesting_depth_exceeded: native_parent must be an unfinished root-level node".into(),
                    ));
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
            let node = json!({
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
            let runs_used = spec.get("runs_used").and_then(Value::as_u64).unwrap_or(0);
            let author = spec
                .get("author_id")
                .and_then(Value::as_str)
                .map(str::to_string);
            let move_num = spec
                .get("move")
                .and_then(Value::as_u64)
                .unwrap_or(state.used_moves + 1);
            if let Some(cap_m) = state.contract["resource_policy"]["max_total_moves"].as_u64()
                && state.used_moves + 1 > cap_m
            {
                return Err(CoreError::Validation(
                    "max_total_moves budget exhausted".into(),
                ));
            }
            if let Some(cap_r) = state.contract["resource_policy"]["max_total_runs"].as_u64()
                && state.used_runs + runs_used > cap_r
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
            node.insert("status".into(), Value::String("active".into()));
            if let Some(a) = author
                && let Some(arr) = node.get_mut("authors").and_then(Value::as_array_mut)
                && !arr.iter().any(|v| v.as_str() == Some(a.as_str()))
            {
                arr.push(Value::String(a));
            }
            state.used_moves += 1;
            state.used_runs += runs_used;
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
            let ev_digests: Vec<String> = obj
                .get("evidence_digests")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            if kind != "hypothesis" && ev_digests.is_empty() {
                return Err(CoreError::Validation(
                    "non-hypothesis checkpoint requires non-empty evidence_digests".into(),
                ));
            }
            let ob_id = require_str(obj, "obligation_id")?;
            if !state.obligations.contains_key(ob_id) {
                return Err(CoreError::Validation(format!(
                    "unknown obligation '{ob_id}'"
                )));
            }
            let ckpt_id = alloc_id(state, "checkpoint");
            let rec = json!({
                "id": ckpt_id,
                "node_id": target,
                "obligation_id": ob_id,
                "kind": kind,
                "claim": obj.get("claim").cloned().unwrap_or_else(|| state.obligations[ob_id]["claim"].clone()),
                "verification_status": "pending",
                "origin": origin,
                "origin_kind": origin_kind,
                "evidence_digests": ev_digests,
            });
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
            let classification = require_enum(obj, "classification", ACCEPTANCE_CLASSIFICATIONS)?;
            let standard = require_enum(obj, "standard", POLICIES)?;
            let ob_id = ckpt
                .get("obligation_id")
                .and_then(Value::as_str)
                .unwrap_or("obligation-000001");
            let req_policy = state.obligations[ob_id]["claim"]
                .get("proof_policy")
                .and_then(Value::as_str)
                .unwrap_or("reviewed");
            if !policy_allows(req_policy, classification, standard) {
                return Err(CoreError::Validation(format!(
                    "proof policy '{req_policy}' does not allow classification '{classification}' with standard '{standard}'"
                )));
            }

            let dep_ids: Vec<String> = obj
                .get("dependency_ids")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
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
            }

            let review = state
                .reviews
                .values()
                .rev()
                .find(|r| {
                    r.get("target_id").and_then(Value::as_str) == Some(ckpt_id)
                        && r.get("kind").and_then(Value::as_str) == Some("result")
                        && r.get("decision").and_then(Value::as_str) == Some("approve")
                })
                .cloned()
                .ok_or_else(|| {
                    CoreError::Validation(format!(
                        "checkpoint '{ckpt_id}' requires an approving result review"
                    ))
                })?;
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

            let acc_id = alloc_id(state, "acceptance");
            let rec = json!({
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
            state.acceptances.insert(acc_id.clone(), rec);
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
            refresh_obligation_statuses(state);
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
            let mut to_invalidate = BTreeSet::new();
            let mut queue = VecDeque::from([root_acc_id.to_string()]);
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
                    am.insert("status".into(), Value::String("invalidated".into()));
                }
            }
            refresh_obligation_statuses(state);
            if matches!(state.proof_status.as_str(), "proved" | "disproved")
                && let Some(ref cls) = state.closure
                && cls
                    .get("acceptance_ids")
                    .and_then(Value::as_array)
                    .is_some_and(|ids| {
                        ids.iter()
                            .filter_map(Value::as_str)
                            .any(|id| to_invalidate.contains(id))
                    })
            {
                state.proof_status = "invalidated".into();
                if !matches!(state.execution_status.as_str(), "paused" | "ended") {
                    state.execution_status = "needs_replan".into();
                }
            }
            let invalidated: Vec<String> = to_invalidate.into_iter().collect();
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
            let support = compute_root_support(state)?.ok_or_else(|| {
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
            let review = state
                .reviews
                .values()
                .rev()
                .find(|r| {
                    r.get("target_id").and_then(Value::as_str) == Some(state.objective_id.as_str())
                        && r.get("kind").and_then(Value::as_str) == Some("result")
                        && r.get("decision").and_then(Value::as_str) == Some("approve")
                })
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
            let rev_actor = review["reviewer"]
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_ascii_lowercase();
            let is_author = state.nodes.values().any(|n| {
                n.get("authors").and_then(Value::as_array).is_some_and(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .any(|x| x.to_ascii_lowercase() == rev_actor)
                })
            });
            if is_author {
                return Err(CoreError::Validation(
                    "review_not_independent: closure reviewer matches a producer author".into(),
                ));
            }
            let acc_ids = obj
                .get("acceptance_ids")
                .cloned()
                .unwrap_or_else(|| json!([]));
            let cls = json!({
                "schema_version": 2,
                "acceptance_ids": acc_ids,
                "deliverables": got_deliv,
                "openness": openness_obj,
                "review": review,
            });
            let cls_digest = compute_canonical_digest(&cls)?;
            let mut cls_stored = cls;
            if let Some(m) = cls_stored.as_object_mut() {
                m.insert("digest".into(), Value::String(cls_digest.clone()));
            }
            state.closure = Some(cls_stored);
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
        "reconcile" | "audit" | "render" | "interpret" | "deliver-attempt" | "deliver-closure" => {
            Ok(json!({"command": command, "ok": true}))
        }
        other => Err(CoreError::Usage(format!(
            "unknown search controller command '{other}'"
        ))),
    }
}

fn replay_tree(doc: &TreeDocument) -> CoreResult<ControllerState> {
    if doc.schema_version != 1 {
        return Err(CoreError::Validation(format!(
            "unsupported .search/tree.json schema_version {}",
            doc.schema_version
        )));
    }
    let mut state = new_initial_state(&doc.objective_id, &doc.contract)?;
    for (idx, ev) in doc.events.iter().enumerate() {
        let expected_seq = (idx + 1) as u64;
        if ev.sequence != expected_seq {
            return Err(CoreError::Validation(format!(
                "tree.json event sequence mismatch: expected {expected_seq}, got {}",
                ev.sequence
            )));
        }
        let cmd = ev
            .payload
            .get("command")
            .and_then(Value::as_str)
            .unwrap_or("");
        let target = ev.payload.get("target").and_then(Value::as_str);
        let spec = ev.payload.get("spec").unwrap_or(&Value::Null);
        let _ = apply_operation(&mut state, cmd, target, spec)?;
        state.revision = ev.sequence;
    }
    Ok(state)
}

fn build_attempt_summary(attack_root: &Path, state: &ControllerState) -> Value {
    let canonical_root =
        fs::canonicalize(attack_root).unwrap_or_else(|_| attack_root.to_path_buf());
    let openness = state.closure.as_ref().map(|c| {
        json!({
            "status": "recorded",
            "outcome": c["openness"].get("outcome").cloned().unwrap_or(Value::Null),
            "statement_digest": c["openness"].get("statement_digest").cloned().unwrap_or(Value::Null),
        })
    });
    let closure_digest = state
        .closure
        .as_ref()
        .and_then(|c| c.get("digest"))
        .cloned()
        .unwrap_or(Value::Null);
    let obligations: Vec<Value> = state
        .obligations
        .values()
        .map(|o| json!({"id": o["id"], "status": o["status"], "claim": o["claim"]}))
        .collect();
    let checkpoints: Vec<Value> = state
        .checkpoints
        .values()
        .map(|c| {
            json!({
                "id": c["id"],
                "kind": c["kind"],
                "claim": c["claim"],
                "verification_status": c["verification_status"],
                "origin_kind": c["origin_kind"],
            })
        })
        .collect();
    let acceptances: Vec<Value> = state
        .acceptances
        .values()
        .map(|a| {
            json!({
                "id": a["id"],
                "checkpoint_id": a["checkpoint_id"],
                "obligation_id": a["obligation_id"],
                "outcome": a["outcome"],
                "classification": a["classification"],
                "standard": a["standard"],
                "status": a["status"],
                "claims_openness": a["claims_openness"],
                "evidence_digests": a["evidence_digests"],
            })
        })
        .collect();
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
    let mut summary = json!({
        "schema_version": 1,
        "objective_id": state.objective_id,
        "attack_root": canonical_root.display().to_string(),
        "contract": state.contract,
        "state": {
            "proof_status": state.proof_status,
            "execution_status": state.execution_status,
            "openness": openness,
            "closure_digest": closure_digest,
        },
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
    if !state.dispositions.is_empty()
        && let Some(m) = summary.as_object_mut()
    {
        m.insert(
            "dispositions".into(),
            Value::Array(state.dispositions.clone()),
        );
    }
    summary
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
    } else if compute_root_support(state).ok().flatten().is_some() {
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
    session_focus: Option<(&str, &str)>,
) -> CoreResult<()> {
    let meta_dir = workspace_root.join(".exactory");
    ensure_private_dir(&meta_dir)?;
    let _lock = acquire_lock_file(&meta_dir.join("math-search.lock"))?;
    let reg_path = meta_dir.join("math-search.json");
    let mut doc = read_strict_json_file(&reg_path)
        .unwrap_or_else(|_| json!({"schema_version": 1, "roots": [], "sessions": {}}));
    let canon_root = fs::canonicalize(attack_root)
        .unwrap_or_else(|_| attack_root.to_path_buf())
        .display()
        .to_string();
    let identity = json!({
        "path": canon_root,
        "objective_id": state.objective_id,
        "contract_digest": state.contract_digest,
    });
    let mut roots: BTreeMap<String, Value> = doc
        .get("roots")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|r| Some((r.get("path")?.as_str()?.to_string(), r.clone())))
                .collect()
        })
        .unwrap_or_default();
    roots.insert(canon_root, identity.clone());
    if let Some(m) = doc.as_object_mut() {
        m.insert("schema_version".into(), json!(1));
        m.insert("roots".into(), Value::Array(roots.into_values().collect()));
        if let Some((sid, foc_id)) = session_focus {
            let generation_digest =
                compute_canonical_digest(&json!([sid, foc_id, state.revision]))?;
            let sessions = m
                .entry("sessions")
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .ok_or_else(|| CoreError::Validation("invalid sessions map".into()))?;
            sessions.insert(
                sid.to_string(),
                json!({
                    "generation": generation_digest,
                    "target": {
                        "root": identity,
                        "focus_request_id": foc_id,
                    },
                }),
            );
        }
    }
    let _ = write_canonical_file(&reg_path, &doc, false)?;
    Ok(())
}

fn render_search_views(attack_root: &Path, state: &ControllerState) -> CoreResult<Value> {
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
    for node in state.nodes.values() {
        let nid = node["id"].as_str().unwrap_or("");
        let slug = node["slug"].as_str().unwrap_or("");
        let status = node["status"].as_str().unwrap_or("");
        let method = node["method"].as_str().unwrap_or("");
        md.push_str(&format!("- `{nid}` (`{slug}`): `{status}` ({method})\n"));
        if let Some(lp) = node.get("logical_parent").and_then(Value::as_object) {
            let node_dir = attack_root.join(slug);
            fs::create_dir_all(&node_dir).map_err(|e| CoreError::format_io(&node_dir, e))?;
            let lineage = format!(
                "# Lineage for `{slug}`\n\n- Predecessor: `{}`\n- Checkpoint: `{}`\n- Relationship: `{}`\n",
                lp.get("slug").and_then(Value::as_str).unwrap_or(""),
                lp.get("checkpoint_id")
                    .and_then(Value::as_str)
                    .unwrap_or(""),
                lp.get("relationship").and_then(Value::as_str).unwrap_or(""),
            );
            let lpath = node_dir.join("LINEAGE.md");
            write_atomic_bytes(&lpath, lineage.as_bytes(), false)?;
            files.push(format!("{slug}/LINEAGE.md"));
        }
    }
    let tree_md_path = attack_root.join("SEARCH_TREE.md");
    write_atomic_bytes(&tree_md_path, md.as_bytes(), false)?;
    files.push("SEARCH_TREE.md".to_string());

    if attack_root.file_name().and_then(|n| n.to_str()) != Some("deliveries")
        && let Some(parent) = attack_root.parent()
    {
        let out_dir = parent.join("final").join("math");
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

fn deliver_attempt_records(
    attack_root: &Path,
    state: &ControllerState,
    target_workspace: &Path,
) -> CoreResult<Value> {
    let summary = build_attempt_summary(attack_root, state);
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
    let snap = store.load_snapshot()?;
    let req_id = if store
        .read_committed_request(&format!("native-attempt:{summary_digest}"))?
        .is_some()
    {
        format!(
            "native-attempt:{summary_digest}:current:{}",
            snap.revision + 1
        )
    } else {
        format!("native-attempt:{summary_digest}")
    };
    let now = Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let provenance = json!({
        "source": "operator",
        "actor_id": "search-controller",
        "attestation_id": "filesystem-audit:deliver-attempt",
    });

    let mut attempt_rec = summary.as_object().cloned().unwrap_or_default();
    attempt_rec.insert("provenance".into(), provenance.clone());
    attempt_rec.insert("recorded_at".into(), Value::String(now));

    let _ = store.mutate_serialized(
        "native_math.deliver_attempt",
        json!({"digest": summary_digest}),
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
                    "recorded_revision": rev,
                }),
            )?;
            for acc in state.acceptances.values() {
                if acc.get("status").and_then(Value::as_str) != Some("accepted") {
                    continue;
                }
                let att_id = acc["review"]["reviewer"]
                    .get("attestation_id")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if let Some(asg_id) = att_id.strip_prefix("review-assignment:") {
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
                                "review": {"assignment_id": asg_id},
                                "provenance": provenance,
                            }),
                        )?;
                    }
                }
            }
            Ok(json!({"native_attempt_digest": summary_digest}))
        },
    )?;

    Ok(json!({
        "objective_id": state.objective_id,
        "attack_root": canon_root,
        "native_attempt_digest": summary_digest,
        "workspace": target_workspace.display().to_string(),
        "state": summary["state"],
        "summary": summary,
    }))
}

fn deliver_closure_record(
    attack_root: &Path,
    state: &ControllerState,
    target_workspace: &Path,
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
    let att_id = closure["review"]["reviewer"]
        .get("attestation_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    if !att_id.starts_with("review-assignment:") {
        return Err(CoreError::Validation(
            "closure review reviewer.attestation_id must begin with 'review-assignment:'".into(),
        ));
    }
    let cls_digest = compute_canonical_digest(closure)?;
    let canon_root = fs::canonicalize(attack_root)
        .unwrap_or_else(|_| attack_root.to_path_buf())
        .display()
        .to_string();
    let store = ResearchStore::open(target_workspace, false)?;
    let rec = json!({
        "schema_version": 1,
        "objective_id": state.objective_id,
        "attack_root": canon_root,
        "contract": state.contract,
        "closure": closure,
        "provenance": {
            "source": "operator",
            "actor_id": "search-controller",
            "attestation_id": "filesystem-audit:deliver-closure",
        },
    });
    let _ = store.mutate_serialized(
        "native_math.deliver_closure",
        json!({"digest": cls_digest}),
        &format!("native-closure:{cls_digest}"),
        |tx, _| {
            if tx.get_record("native_closure", &cls_digest).is_none() {
                put_immutable_record(tx, "native_closure", &cls_digest, rec.clone())?;
            }
            Ok(json!({"native_closure_digest": cls_digest}))
        },
    )?;
    Ok(json!({
        "objective_id": state.objective_id,
        "attack_root": canon_root,
        "native_closure_digest": cls_digest,
        "workspace": target_workspace.display().to_string(),
    }))
}

pub fn execute_search_command(
    attack_root: &Path,
    request: &SearchCommandRequest<'_>,
) -> CoreResult<Value> {
    let search_dir = attack_root.join(".search");
    let tree_path = search_dir.join("tree.json");
    let read_only = matches!(
        request.command,
        "status" | "guard-status" | "next" | "strategy-context" | "review-packet"
    );

    if read_only {
        let doc: TreeDocument = serde_json::from_value(read_strict_json_file(&tree_path)?)
            .map_err(|e| CoreError::Validation(format!("invalid tree.json: {e}")))?;
        let state = replay_tree(&doc)?;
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
            })),
            "next" => Ok(compute_next_action(&state)),
            "review-packet" => Ok(json!({
                "protocol": "native-math-review-v1",
                "objective_id": state.objective_id,
                "contract_digest": state.contract_digest,
                "target": request.target,
                "summary": build_attempt_summary(attack_root, &state),
            })),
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
    let req_id = request
        .request_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CoreError::Usage("--request-id is required".into()))?;
    let spec_digest = compute_canonical_digest(&request.spec)?;

    ensure_private_dir(&search_dir)?;
    let _lock = acquire_lock_file(&search_dir.join("tree.lock"))?;

    let mut doc = if request.command == "init" && !tree_path.exists() {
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

    if let Some(existing_ev) = doc.events.iter().find(|e| e.request_id == req_id) {
        let same = existing_ev.payload.get("command").and_then(Value::as_str)
            == Some(request.command)
            && existing_ev.payload.get("target").and_then(Value::as_str) == request.target
            && existing_ev
                .payload
                .get("spec_digest")
                .and_then(Value::as_str)
                == Some(spec_digest.as_str());
        if same {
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

    let mut state = replay_tree(&doc)?;
    if request.command == "begin"
        && let Some(node_id) = request.target
        && let Some(node) = state.nodes.get(node_id)
        && let Some(slug) = node.get("slug").and_then(Value::as_str)
    {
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

    let mut result = apply_operation(&mut state, request.command, request.target, &request.spec)?;
    if request.is_check {
        return Ok(json!({
            "check": "accepted",
            "revision": current_rev,
            "recorded": false,
            "operation": request.command,
        }));
    }

    let next_seq = current_rev + 1;
    state.revision = next_seq;
    let ws_root = request
        .workspace_root
        .map(Path::to_path_buf)
        .or_else(|| attack_root.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."));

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
            update_discovery_registry(&ws_root, attack_root, &state, Some((sid, fid)))?;
        }
        "admit" => {
            if let Some(slug) = result.get("slug").and_then(Value::as_str)
                && let Some(nid) = result.get("node_id").and_then(Value::as_str)
            {
                let stmt = state.nodes[nid]["claim"]
                    .get("statement")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let ndir = attack_root.join(slug);
                if !ndir.join("problem.json").exists() {
                    write_skeleton_attack_dir(&ndir, stmt)?;
                }
            }
        }
        "render" => {
            result = render_search_views(attack_root, &state)?;
        }
        "deliver-attempt" => {
            let target_ws = PathBuf::from(require_str(
                require_obj(&request.spec, "deliver-attempt spec")?,
                "workspace",
            )?);
            result = deliver_attempt_records(attack_root, &state, &target_ws)?;
        }
        "deliver-closure" => {
            let target_ws = PathBuf::from(require_str(
                require_obj(&request.spec, "deliver-closure spec")?,
                "workspace",
            )?);
            result = deliver_closure_record(attack_root, &state, &target_ws)?;
        }
        _ => {}
    }

    doc.events.push(TreeEvent {
        sequence: next_seq,
        request_id: req_id.to_string(),
        kind: "service_operation".into(),
        payload: json!({
            "command": request.command,
            "target": request.target,
            "spec_digest": spec_digest,
            "spec": request.spec,
            "result": result,
        }),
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

    Ok(json!({
        "revision": next_seq,
        "request_id": req_id,
        "result": result,
    }))
}
