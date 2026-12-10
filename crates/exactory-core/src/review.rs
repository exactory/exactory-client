use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use serde_json::{Map, Value, json};

use crate::CLI_VERSION_STR;
use crate::error::{CoreError, CoreResult};
use crate::fs_atomic::{compute_sha256_hex, write_atomic_bytes};
use crate::problem::{
    PROBLEM_CHECKS, assess_rubric_grades, assess_rubric_potential, compute_candidate_set_digest,
    find_current_candidates, find_current_statement, find_current_statement_in_tx,
};
use crate::store::{
    ArtifactRef, ArtifactStore, OBJECTS_DIR_REL, ResearchStore, StoreSnapshot, StoreTx,
    compute_canonical_digest, encode_canonical_json, stream_regular_file_sha256_and_prefix,
    validate_sha256_hex,
};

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
pub const REVIEW_ADAPTERS: &[&str] = &[
    "openai_responses",
    "openai_responses_v1",
    "anthropic_messages",
    "claude_cli_v1",
    "codex_cli_v1",
    "codex_cli_framed_v1",
    "codex_cli_visual_v1",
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
    let configuration = obj
        .get("configuration")
        .filter(|v| v.is_object())
        .cloned()
        .ok_or_else(|| {
            CoreError::Validation("field 'configuration' must be a JSON object".into())
        })?;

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

fn is_context_evidence_verified(record: &Value, route_adapter: Option<&str>) -> bool {
    match record.get("context_evidence") {
        Some(evidence) => evidence.get("input_verified") == Some(&Value::Bool(true)),
        None => !matches!(
            route_adapter,
            Some("codex_cli_v1" | "codex_cli_framed_v1" | "codex_cli_visual_v1")
        ),
    }
}

fn classify_probe_status(
    probe: &Value,
    route_digest: &str,
    route_adapter: Option<&str>,
) -> &'static str {
    let excluded_controls = probe
        .get("excluded_controls")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    if excluded_controls > 0 {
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
    let Some(req) = probe.get("request").and_then(Value::as_object) else {
        return "unverified";
    };
    let tools_empty = req
        .get("tools")
        .and_then(Value::as_array)
        .is_some_and(Vec::is_empty);
    let store_false = req.get("store").and_then(Value::as_bool) == Some(false);
    let no_prev = req.get("previous_response_id").is_none_or(Value::is_null);
    let context_ok = is_context_evidence_verified(probe, route_adapter);
    if tools_empty && store_false && no_prev && context_ok {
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

pub(crate) fn is_objection_applicable_to_candidate(
    objection: &Value,
    target_candidate_id: Option<&str>,
) -> bool {
    let Some(scope) = objection.get("scope").and_then(Value::as_object) else {
        return true;
    };
    if scope.get("kind").and_then(Value::as_str) == Some("candidate")
        && let (Some(scoped), Some(target)) = (
            scope.get("candidate_id").and_then(Value::as_str),
            target_candidate_id,
        )
    {
        return scoped.trim() == target.trim();
    }
    true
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

pub fn record_route_probe(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_obj(&payload, "route probe payload")?;
    let id = require_str(obj, "id")?.to_string();
    let route_id = require_str(obj, "route_id")?.to_string();
    let status = obj
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("completed");
    if !ATTEMPT_STATUSES.contains(&status) {
        return Err(CoreError::Validation(format!(
            "invalid probe status '{status}'"
        )));
    }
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

            let request_digest =
                compute_canonical_digest(obj.get("request").unwrap_or(&json!({})))?;
            let mut probe_rec = obj.clone();
            probe_rec
                .entry("status".to_string())
                .or_insert_with(|| Value::String(status.to_string()));
            probe_rec.insert("route_digest".into(), Value::String(route_digest.clone()));
            let request_obj = obj.get("request");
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
            probe_rec.insert("origin".into(), Value::String("instrumented".into()));
            probe_rec.insert(
                "runtime_version".into(),
                Value::String(CLI_VERSION_STR.into()),
            );
            probe_rec.insert("recorded_revision".into(), json!(rev));
            let probe_snapshot = Value::Object(probe_rec.clone());
            let classification =
                classify_probe_status(&probe_snapshot, &route_digest, route_adapter.as_deref());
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
                "origin": "instrumented",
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
    let latest_status = classify_probe_status(latest, route_digest, route_adapter);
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
            && classify_probe_status(probe, route_digest, route_adapter) == "verified_for_route";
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

fn evaluate_route_state_from_maps(
    routes: &BTreeMap<String, Value>,
    probes: &BTreeMap<String, Value>,
    context_events: &BTreeMap<String, Value>,
    route_id: &str,
) -> CoreResult<Value> {
    let route = routes
        .get(route_id)
        .ok_or_else(|| CoreError::Validation(format!("unknown review_route '{route_id}'")))?;
    let route_digest = route
        .get("route_digest")
        .and_then(Value::as_str)
        .unwrap_or("");
    let route_adapter = route.get("adapter").and_then(Value::as_str);

    let mut retired_at_rev: Option<u64> = None;
    for ev in context_events.values() {
        if ev.get("route_id").and_then(Value::as_str) == Some(route_id)
            && ev.get("kind").and_then(Value::as_str) == Some("route_retired")
        {
            let r = ev
                .get("recorded_revision")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            retired_at_rev = Some(retired_at_rev.map_or(r, |cur| cur.min(r)));
        }
    }
    let retired = retired_at_rev.is_some();

    let mut route_probes: Vec<&Value> = probes
        .values()
        .filter(|p| p.get("route_id").and_then(Value::as_str) == Some(route_id))
        .collect();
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
    let contaminated_probe = route_probes
        .iter()
        .rev()
        .copied()
        .find(|p| classify_probe_status(p, route_digest, route_adapter) == "contaminated");
    let (chosen, status) = if let Some(bad) = contaminated_probe {
        (Some(bad), "contaminated")
    } else {
        let picked = select_ordinary_probe(&ordinary_probes, route_digest, route_adapter, retired);
        let picked_status = picked.map_or("unverified", |p| {
            classify_probe_status(p, route_digest, route_adapter)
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

pub fn assess_route_state(snapshot: &StoreSnapshot, route_id: &str) -> CoreResult<Value> {
    evaluate_route_state_from_maps(
        &snapshot.list_kind("review_route"),
        &snapshot.list_kind("review_route_probe"),
        &snapshot.list_kind("review_context_event"),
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

fn stamp_problem_packet_metadata(packet: &mut Value, area_list: &[Value], is_v6: bool) {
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
    if is_v6 {
        map.insert(
            "protocol".into(),
            Value::String(PROBLEM_REVIEW_PROTOCOL_V6.into()),
        );
        map.insert(
            "review_protocol".into(),
            Value::String(PROBLEM_REVIEW_PROTOCOL_V6.into()),
        );
        map.insert(
            "first_question_contract".into(),
            Value::String(FIRST_QUESTION_CONTRACT.into()),
        );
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
        let is_v6 =
            meta.get("review_protocol").and_then(Value::as_str) == Some(PROBLEM_REVIEW_PROTOCOL_V6);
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
                let mut blinded = Vec::new();
                for cand in candidates.values() {
                    if let Some(mut m) = cand.as_object().cloned() {
                        for field in SLATE_BLINDED_CANDIDATE_FIELDS {
                            m.remove(*field);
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
                }
                pkt
            }
        };
        stamp_problem_packet_metadata(&mut packet, &area_list, is_v6);
        return Ok(packet);
    }

    Ok(json!({
        "protocol": REVIEW_PROTOCOL,
        "role": role,
        "dossier_id": dossier_id,
        "reviewer_id": reviewer_id,
        "context": context,
    }))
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

    let routes = tx.list_kind("review_route");
    let attempts = tx.list_kind("review_attempt");
    let refusals = tx.list_kind("review_output_refusal");
    let invocations = tx.list_kind("review_invocation");
    let corrections = tx.list_kind("review_output_correction");
    let (accepted, _refused) =
        compute_assignment_attempts(&routes, &attempts, &refusals, parent_id);
    if !accepted.is_empty() {
        return Err(CoreError::Validation(format!(
            "review_resampling_forbidden: predecessor assignment '{parent_id}' already has an accepted attempt"
        )));
    }
    if corrections
        .values()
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
            let mut packet = build_blind_packet_inner(&BlindPacketInput {
                problem_meta: tx.get_record("problem_meta", "workspace"),
                problem_areas: &problem_areas,
                candidates: &current_candidates,
                current_statement: current_statement.as_ref(),
                value_reviews: &value_reviews,
                assignments: &assignments,
                carried_imports: &carried_imports,
                context_events: &context_events,
                output_refusals: &output_refusals,
                problem_values: &problem_values,
                role: &role,
                dossier_id: dossier_id.as_deref(),
                reviewer_id: &reviewer_id,
                context: &context,
            })?;

            let routes = tx.list_kind("review_route");
            let route_state = evaluate_route_state_from_maps(
                &routes,
                &tx.list_kind("review_route_probe"),
                &context_events,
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

            let display_delivery = match (&required_displays, routes.get(&route_id)) {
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
            let mut record = json!({
                "id": id,
                "slot_id": slot_id,
                "route_id": route_id,
                "route_digest": route_state["route_digest"],
                "dossier_id": dossier_id,
                "role": role,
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

fn compute_assignment_attempts(
    routes: &BTreeMap<String, Value>,
    attempts: &BTreeMap<String, Value>,
    refusals: &BTreeMap<String, Value>,
    assignment_id: &str,
) -> (Vec<Value>, Vec<Value>) {
    let mut completed: Vec<Value> = attempts
        .values()
        .filter(|a| {
            let route_adapter = a
                .get("route_id")
                .and_then(Value::as_str)
                .and_then(|rid| routes.get(rid))
                .and_then(|r| r.get("adapter"))
                .and_then(Value::as_str);
            a.get("assignment_id").and_then(Value::as_str) == Some(assignment_id)
                && a.get("origin").and_then(Value::as_str) == Some("instrumented")
                && a.get("status").and_then(Value::as_str) == Some("completed")
                && is_context_evidence_verified(a, route_adapter)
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
        if refusals.contains_key(aid) {
            refused.push(att);
        } else {
            accepted.push(att);
        }
    }
    (accepted, refused)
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
    let obj = require_obj(&payload, "review run payload")?;
    let id = require_str(obj, "id")?.to_string();
    let assignment_id = require_str(obj, "assignment_id")?.to_string();
    let status = obj
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("completed")
        .to_string();
    if !ATTEMPT_STATUSES.contains(&status.as_str()) {
        return Err(CoreError::Validation(format!(
            "invalid attempt status '{status}'"
        )));
    }
    let output_val = obj.get("output").cloned().unwrap_or(Value::Null);
    if !output_val.is_null() {
        let aref: ArtifactRef = serde_json::from_value(output_val.clone())
            .map_err(|e| CoreError::Validation(format!("invalid output ArtifactRef: {e}")))?;
        let store_check = ResearchStore::open(workspace, false)?;
        store_check.build_artifact_store().verify_any(&aref)?;
    }
    let usage = obj.get("usage").cloned().unwrap_or_else(|| json!({}));
    let is_pending_only = obj.get("pending").and_then(Value::as_bool) == Some(true);
    let context_evidence = obj.get("context_evidence").cloned();
    let unverified_reasons = obj.get("unverified_reasons").cloned();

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
            let routes = tx.list_kind("review_route");
            let route_state = evaluate_route_state_from_maps(
                &routes,
                &tx.list_kind("review_route_probe"),
                &tx.list_kind("review_context_event"),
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

            let invocations = tx.list_kind("review_invocation");
            let attempts = tx.list_kind("review_attempt");
            let refusals = tx.list_kind("review_output_refusal");
            if has_pending_invocation(&invocations, &attempts, &assignment_id) {
                return Err(CoreError::Validation(format!(
                    "review_invocation_pending: assignment '{assignment_id}' has an unfinished invocation"
                )));
            }
            let (accepted, refused) =
                compute_assignment_attempts(&routes, &attempts, &refusals, &assignment_id);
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

            let inv_rec = json!({
                "id": id,
                "assignment_id": assignment_id,
                "route_id": route_id,
                "origin": "instrumented",
                "recorded_revision": rev,
            });
            put_immutable_record(tx, "review_invocation", &id, inv_rec.clone())?;
            if is_pending_only {
                return Ok(inv_rec);
            }
            let mut att_rec = json!({
                "id": id,
                "assignment_id": assignment_id,
                "route_id": route_id,
                "status": status,
                "output": output_val,
                "usage": usage,
                "origin": "instrumented",
                "recorded_revision": rev,
            });
            if let Some(att_obj) = att_rec.as_object_mut() {
                if let Some(ev) = context_evidence {
                    att_obj.insert("context_evidence".into(), ev);
                }
                if let Some(reasons) = unverified_reasons {
                    att_obj.insert("unverified_reasons".into(), reasons);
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
    let obj = require_obj(&payload, "review output correction payload")?;
    let id = require_str(obj, "id")?.to_string();
    let assignment_id = require_str(obj, "assignment_id")?.to_string();
    let route_id = require_str(obj, "route_id")?.to_string();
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
            let routes = tx.list_kind("review_route");
            let probes = tx.list_kind("review_route_probe");
            let context_events = tx.list_kind("review_context_event");
            let asg_route_id = asg.get("route_id").and_then(Value::as_str).unwrap_or("");
            if route_id != asg_route_id {
                let asg_route_state =
                    evaluate_route_state_from_maps(&routes, &probes, &context_events, asg_route_id)?;
                if asg_route_state.get("retired").and_then(Value::as_bool) != Some(true) {
                    return Err(CoreError::Validation(format!(
                        "review_route_mismatch: correction route '{route_id}' must match assignment route '{asg_route_id}' unless that route is retired"
                    )));
                }
            }
            let route_state =
                evaluate_route_state_from_maps(&routes, &probes, &context_events, &route_id)?;
            if route_state.get("retired").and_then(Value::as_bool) == Some(true)
                || route_state.get("context_status").and_then(Value::as_str)
                    != Some("verified_for_route")
            {
                return Err(CoreError::Validation(format!(
                    "review_route_unverified: correction route '{route_id}' must be verified and active"
                )));
            }
            let refusals = tx.list_kind("review_output_refusal");
            let (accepted, refused) = compute_assignment_attempts(
                &routes,
                &tx.list_kind("review_attempt"),
                &refusals,
                &assignment_id,
            );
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
                            refusals
                                .get(aid)
                                .and_then(|r| r.get("output_digest"))
                                .and_then(Value::as_str)
                        })
                        .map(str::to_string)
                })
                .collect();
            check_and_admit_call_budget(tx, "review.output_correction", &id)?;

            let inv = json!({
                "id": id,
                "assignment_id": assignment_id,
                "route_id": route_id,
                "protocol": OUTPUT_CORRECTION_PROTOCOL,
                "origin": "instrumented",
                "recorded_revision": rev,
            });
            let cor = json!({
                "id": id,
                "assignment_id": assignment_id,
                "route_id": route_id,
                "protocol": OUTPUT_CORRECTION_PROTOCOL,
                "status": "completed",
                "output": output_val,
                "refused_attempt_digests": refused_attempt_digests,
                "origin": "instrumented",
                "recorded_revision": rev,
            });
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

struct AssignmentStateMaps {
    assignments: BTreeMap<String, Value>,
    routes: BTreeMap<String, Value>,
    probes: BTreeMap<String, Value>,
    context_events: BTreeMap<String, Value>,
    attempts: BTreeMap<String, Value>,
    refusals: BTreeMap<String, Value>,
    corrections: BTreeMap<String, Value>,
}

impl AssignmentStateMaps {
    fn from_snapshot(snapshot: &StoreSnapshot) -> Self {
        Self {
            assignments: snapshot.list_kind("review_assignment"),
            routes: snapshot.list_kind("review_route"),
            probes: snapshot.list_kind("review_route_probe"),
            context_events: snapshot.list_kind("review_context_event"),
            attempts: snapshot.list_kind("review_attempt"),
            refusals: snapshot.list_kind("review_output_refusal"),
            corrections: snapshot.list_kind("review_output_correction"),
        }
    }

    fn from_tx(tx: &StoreTx) -> Self {
        Self {
            assignments: tx.list_kind("review_assignment"),
            routes: tx.list_kind("review_route"),
            probes: tx.list_kind("review_route_probe"),
            context_events: tx.list_kind("review_context_event"),
            attempts: tx.list_kind("review_attempt"),
            refusals: tx.list_kind("review_output_refusal"),
            corrections: tx.list_kind("review_output_correction"),
        }
    }
}

fn assess_assignment_state_from_maps(
    maps: &AssignmentStateMaps,
    assignment_id: &str,
) -> CoreResult<Value> {
    let asg = maps.assignments.get(assignment_id).ok_or_else(|| {
        CoreError::Validation(format!("unknown review_assignment '{assignment_id}'"))
    })?;
    let route_id = asg.get("route_id").and_then(Value::as_str).unwrap_or("");
    let route_state =
        evaluate_route_state_from_maps(&maps.routes, &maps.probes, &maps.context_events, route_id)?;
    let mut obligations: Vec<String> = Vec::new();

    let (accepted, refused) =
        compute_assignment_attempts(&maps.routes, &maps.attempts, &maps.refusals, assignment_id);
    let refused_ids: Vec<String> = refused
        .iter()
        .filter_map(|a| a.get("id").and_then(Value::as_str).map(str::to_string))
        .collect();

    let (selected_attempt, selected_is_correction) = if let Some(first) = accepted.first() {
        (Some(first.clone()), false)
    } else if !refused.is_empty() {
        let cor = maps
            .corrections
            .values()
            .filter(|c| {
                let cor_adapter = c
                    .get("route_id")
                    .and_then(Value::as_str)
                    .and_then(|rid| maps.routes.get(rid))
                    .and_then(|r| r.get("adapter"))
                    .and_then(Value::as_str);
                c.get("assignment_id").and_then(Value::as_str) == Some(assignment_id)
                    && is_context_evidence_verified(c, cor_adapter)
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
            .unwrap_or("");
        if sel_route_id != route_id {
            evaluate_route_state_from_maps(
                &maps.routes,
                &maps.probes,
                &maps.context_events,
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
    for ev in maps.context_events.values() {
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
        "output": selected_attempt.as_ref().and_then(|a| a.get("output")).cloned(),
        "refused_attempt_ids": refused_ids,
        "route_state": route_state,
    }))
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
) -> Result<(), (&'static str, String)> {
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
    } else {
        let allowed_checks = if is_problem {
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
        for item in assurances {
            let aobj = item.as_object().ok_or((
                "review.value",
                "assurance item must be an object".to_string(),
            ))?;
            let _ = require_enum(aobj, "check", allowed_checks)
                .map_err(|e| ("review.value", e.to_string()))?;
            let _ = require_enum(aobj, "status", allowed_statuses)
                .map_err(|e| ("review.value", e.to_string()))?;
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
    if let Some(grades) = obj.get("grades") {
        let _ = assess_rubric_grades(grades).map_err(|e| ("review.value", e.to_string()))?;
    }
    Ok(())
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
            let is_problem = tx.get_record("problem_meta", "workspace").is_some();
            if let Err((check, detail)) = validate_value_review_contract(&base_obj, &id, is_problem)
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
    if disp == "not_binding" && objection_id.starts_with("rubric:") {
        return Err((
            "adjudication.shape",
            "rubric shortfall objections cannot receive disposition 'not_binding'".into(),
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
