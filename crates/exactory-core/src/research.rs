use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path};

use serde_json::{Map, Value, json};
use url::Url;

use crate::acquisition::{EXTRA_FULLTEXT_IMPORT_PREFIX_STR, normalize_atom_provider_identifier};
use crate::error::{CoreError, CoreResult};
use crate::fs_atomic::{compute_sha256_hex, read_regular_file, write_atomic_bytes};
use crate::review::{IndependenceStanding, PerformerIndependence};
use crate::sources::{
    self, SCHOLARLY_SOURCES, ScholarlySourceSpec, extract_source_url_bare_id,
    matches_atom_entry_id, strip_ascii_prefix_ignore_case,
};
use crate::store::{
    ArtifactRef, ArtifactStore, ResearchStore, StoreSnapshot, compute_canonical_digest,
    encode_canonical_json, validate_sha256_hex,
};

pub const SEARCH_PURPOSES: &[&str] = &["direct", "originals", "theory", "adjacent", "recent"];
pub const NOVELTY_VERDICTS: &[&str] = &[
    "nothing-new",
    "scooped",
    "replicate-extend",
    "contradicted",
    "novel-confirmed",
];
pub const DISPOSITIONS: &[&str] = &[
    "relevant",
    "contradictory",
    "potentially_relevant",
    "out_of_scope",
    "duplicate",
    "unresolved",
];
pub const NOTE_FIELDS: &[&str] = &[
    "problem",
    "claims",
    "assumptions",
    "methods",
    "evidence",
    "limitations",
    "relevance",
];
pub const NOTE_STATUSES: &[&str] = &["present", "absent", "not_applicable"];
pub const READING_DEPTHS: &[&str] = &["abstract", "fulltext", "metadata_only", "title_abstract"];
pub const FULLTEXT_PURPOSES: &[&str] = &[
    "major_claim",
    "novelty",
    "innovation",
    "validity",
    "exemplar",
    "lineage",
    "classic",
    "core",
    "contradiction",
];
const DEPENDENT_FULLTEXT_PURPOSES: &[&str] = &["lineage", "classic", "core"];
const TERMINAL_FAILURE_HTTP_STATUSES: &[u64] = &[403, 404, 410, 451];
const RESPONSE_RESULT_ARRAY_FIELDS: &[&str] = &["results", "rows", "entries", "items", "works"];
const MAX_READING_BATCH_ITEMS: usize = 100;
const OTHER_REGISTRY_ID: &str = "other";
const CALLER_SUPPLIED_PROVENANCE_STR: &str = "caller_supplied";
pub(crate) const CLI_CAPTURED_PROVENANCE_STR: &str = "cli_captured";
pub(crate) const CLI_CAPTURED_UNSCREENED_VERDICT_STR: &str = "unscreened";
const CLI_CAPTURED_ONLY_FIELDS: &[&str] = &[
    "capture_artifact_ref",
    "http_status",
    "captured_at_utc",
    "captured_work_ids",
];

pub const RESEARCH_GATES: &[&str] = &[
    "cohort",
    "foundation",
    "preparation",
    "direction",
    "readiness",
    "manuscript-readiness",
    "execution",
    "verification",
    "manuscript",
    "publication",
    "deposited",
    "submitted",
    "round",
    "post",
];

fn require_object<'a>(val: &'a Value, context: &str) -> CoreResult<&'a Map<String, Value>> {
    val.as_object()
        .ok_or_else(|| CoreError::Validation(format!("{context} must be a JSON object")))
}

fn require_non_empty_str<'a>(obj: &'a Map<String, Value>, field: &str) -> CoreResult<&'a str> {
    obj.get(field)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CoreError::Validation(format!("missing or empty string field '{field}'")))
}

fn require_enum_str<'a>(
    obj: &'a Map<String, Value>,
    field: &str,
    allowed: &[&str],
) -> CoreResult<&'a str> {
    let val = require_non_empty_str(obj, field)?;
    if allowed.contains(&val) {
        Ok(val)
    } else {
        Err(CoreError::Validation(format!(
            "invalid {field} '{val}' (expected one of: {})",
            allowed.join(", ")
        )))
    }
}

fn require_string_array(obj: &Map<String, Value>, field: &str) -> CoreResult<Vec<String>> {
    let arr = obj
        .get(field)
        .and_then(Value::as_array)
        .ok_or_else(|| CoreError::Validation(format!("field '{field}' must be an array")))?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CoreError::Validation(format!("field '{field}' must contain non-empty strings"))
            })?;
        out.push(s.to_string());
    }
    Ok(out)
}

fn validate_seven_notes(notes_val: &Value) -> CoreResult<()> {
    let notes = require_object(notes_val, "notes")?;
    for field in NOTE_FIELDS {
        let entry = notes
            .get(*field)
            .and_then(Value::as_object)
            .ok_or_else(|| {
                CoreError::Validation(format!("notes missing required field '{field}'"))
            })?;
        let status = require_enum_str(entry, "status", NOTE_STATUSES)?;
        let text = entry
            .get("text")
            .and_then(Value::as_str)
            .ok_or_else(|| CoreError::Validation(format!("notes.{field}.text must be a string")))?;
        if status == "present" && text.trim().is_empty() {
            return Err(CoreError::Validation(format!(
                "notes.{field}.text must be non-empty when status is 'present'"
            )));
        }
    }
    Ok(())
}

fn collect_carried_dispositions(
    prior_searches: &BTreeMap<String, Value>,
    profile: &str,
) -> BTreeSet<String> {
    let mut pending = BTreeSet::new();
    for search in prior_searches.values() {
        if search.get("profile").and_then(Value::as_str) != Some(profile) {
            continue;
        }
        if let Some(resolved) = search.get("resolved").and_then(Value::as_array) {
            for wid in resolved.iter().filter_map(Value::as_str) {
                pending.remove(wid);
            }
        }
        if let Some(disps) = search.get("dispositions").and_then(Value::as_object) {
            for (wid, dval) in disps {
                match dval.as_str() {
                    Some("contradictory" | "unresolved") => {
                        pending.insert(wid.clone());
                    }
                    Some(_) => {
                        pending.remove(wid);
                    }
                    None => {}
                }
            }
        }
    }
    pending
}

fn parse_optional_search_registry(obj: &Map<String, Value>) -> CoreResult<Option<String>> {
    let Some(raw_val) = obj.get("registry").filter(|val| !val.is_null()) else {
        return Ok(None);
    };
    let normalized = raw_val
        .as_str()
        .map(str::trim)
        .filter(|val| !val.is_empty())
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| {
            CoreError::Validation("field 'registry' must be a non-empty string".into())
        })?;
    let is_profile_source = crate::openness::DOMAIN_OPENNESS_PROFILES
        .iter()
        .any(|profile| {
            profile.required_sources.contains(&normalized.as_str())
                || profile
                    .required_any_of_sources
                    .contains(&normalized.as_str())
        });
    if normalized == OTHER_REGISTRY_ID
        || sources::find_scholarly_source(&normalized).is_some()
        || is_profile_source
    {
        return Ok(Some(normalized));
    }
    let mut allowed: Vec<&str> = SCHOLARLY_SOURCES
        .iter()
        .map(|spec| spec.source_id)
        .collect();
    for profile in crate::openness::DOMAIN_OPENNESS_PROFILES {
        for src in profile
            .required_sources
            .iter()
            .chain(profile.required_any_of_sources.iter())
        {
            if !allowed.contains(src) {
                allowed.push(src);
            }
        }
    }
    allowed.push(OTHER_REGISTRY_ID);
    Err(CoreError::Validation(format!(
        "invalid registry '{normalized}' (expected one of: {})",
        allowed.join(", ")
    )))
}

struct CliCapturedSearchFields {
    registry: String,
    capture_artifact_ref: ArtifactRef,
    http_status: u16,
    captured_at_utc: String,
    captured_work_ids: Vec<String>,
}

fn parse_search_provenance(
    obj: &Map<String, Value>,
    allow_cli_captured: bool,
) -> CoreResult<String> {
    let Some(raw_val) = obj.get("provenance").filter(|val| !val.is_null()) else {
        return Ok(CALLER_SUPPLIED_PROVENANCE_STR.to_string());
    };
    let trimmed = raw_val
        .as_str()
        .map(str::trim)
        .filter(|val| !val.is_empty())
        .ok_or_else(|| {
            CoreError::Validation("field 'provenance' must be a non-empty string".into())
        })?;
    if trimmed == CALLER_SUPPLIED_PROVENANCE_STR {
        return Ok(CALLER_SUPPLIED_PROVENANCE_STR.to_string());
    }
    if allow_cli_captured && trimmed == CLI_CAPTURED_PROVENANCE_STR {
        return Ok(CLI_CAPTURED_PROVENANCE_STR.to_string());
    }
    if !allow_cli_captured {
        return Err(CoreError::Validation(format!(
            "invalid provenance '{trimmed}': external literature search records only accept '{CALLER_SUPPLIED_PROVENANCE_STR}'"
        )));
    }
    Err(CoreError::Validation(format!(
        "invalid provenance '{trimmed}' (expected '{CALLER_SUPPLIED_PROVENANCE_STR}' or '{CLI_CAPTURED_PROVENANCE_STR}')"
    )))
}

fn reject_cli_captured_search_fields(obj: &Map<String, Value>) -> CoreResult<()> {
    for field in CLI_CAPTURED_ONLY_FIELDS {
        if obj.get(*field).is_some_and(|val| !val.is_null()) {
            return Err(CoreError::Validation(format!(
                "cli_captured_metadata_forbidden: field '{field}' is only allowed on '{CLI_CAPTURED_PROVENANCE_STR}' literature search records"
            )));
        }
    }
    Ok(())
}

fn parse_cli_captured_search_fields(
    obj: &Map<String, Value>,
    registry_value: Option<&str>,
) -> CoreResult<CliCapturedSearchFields> {
    let spec = registry_value
        .and_then(sources::find_scholarly_source)
        .ok_or_else(|| {
            CoreError::Validation(
                "cli_captured literature search requires 'registry' to match a registered scholarly source"
                    .into(),
            )
        })?;
    if !spec.allows_live_query {
        return Err(CoreError::Validation(format!(
            "live_query_unsupported: cli_captured literature search is not enabled for registry '{}'",
            spec.source_id
        )));
    }
    let registry = spec.source_id.to_string();
    let raw_artifact_ref = obj
        .get("capture_artifact_ref")
        .filter(|val| !val.is_null())
        .ok_or_else(|| {
            CoreError::Validation(
                "cli_captured literature search missing required field 'capture_artifact_ref'"
                    .into(),
            )
        })?;
    let capture_artifact_ref: ArtifactRef = serde_json::from_value(raw_artifact_ref.clone())
        .map_err(|err| {
            CoreError::Validation(format!(
                "field 'capture_artifact_ref' must be a valid ArtifactRef: {err}"
            ))
        })?;
    let http_status_u64 = obj
        .get("http_status")
        .and_then(Value::as_u64)
        .ok_or_else(|| {
            CoreError::Validation("field 'http_status' must be an integer HTTP status code".into())
        })?;
    let http_status = u16::try_from(http_status_u64).map_err(|_| {
        CoreError::Validation(format!(
            "field 'http_status' is out of u16 range: {http_status_u64}"
        ))
    })?;
    if http_status != 200 {
        return Err(CoreError::Validation(format!(
            "cli_captured literature search requires 'http_status' 200, got {http_status}"
        )));
    }
    let captured_at_utc = require_non_empty_str(obj, "captured_at_utc")?.to_string();
    let captured_work_ids = require_string_array(obj, "captured_work_ids")?;
    Ok(CliCapturedSearchFields {
        registry,
        capture_artifact_ref,
        http_status,
        captured_at_utc,
        captured_work_ids,
    })
}

pub fn record_literature_search(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    record_literature_search_with_policy(workspace, payload, expected_revision, request_id, false)
}

pub(crate) fn record_literature_search_with_policy(
    workspace: &Path,
    payload: Value,
    expected_rev: u64,
    request_id: &str,
    allow_cli_captured: bool,
) -> CoreResult<Value> {
    let obj = require_object(&payload, "literature search payload")?;
    let id = require_non_empty_str(obj, "id")?.to_string();
    let profile = require_non_empty_str(obj, "profile")?.to_string();
    let _purpose = require_enum_str(obj, "purpose", SEARCH_PURPOSES)?;
    if let Ok(existing_store) = ResearchStore::open(workspace, false)
        && let Some(receipt) = existing_store.read_committed_request_checked(
            request_id,
            "literature.search",
            &payload,
        )?
    {
        return Ok(receipt);
    }
    let registry_value = parse_optional_search_registry(obj)?;
    let provenance_value = parse_search_provenance(obj, allow_cli_captured)?;
    let cli_captured = if allow_cli_captured && provenance_value == CLI_CAPTURED_PROVENANCE_STR {
        Some(parse_cli_captured_search_fields(
            obj,
            registry_value.as_deref(),
        )?)
    } else {
        reject_cli_captured_search_fields(obj)?;
        None
    };
    let is_cli_captured = cli_captured.is_some();
    let _question = require_non_empty_str(obj, "question")?;
    let queries = require_string_array(obj, "queries")?;
    if !obj.get("responses").is_some_and(Value::is_array) {
        return Err(CoreError::Validation(
            "field 'responses' must be an array".into(),
        ));
    }
    let _captured_at = require_non_empty_str(obj, "captured_at")?;
    let found = require_string_array(obj, "found_work_ids")?;
    if let Some(hpq_val) = obj.get("hits_per_query").filter(|v| !v.is_null()) {
        let hits_per_query = hpq_val.as_u64().ok_or_else(|| {
            CoreError::Validation("field 'hits_per_query' must be a non-negative integer".into())
        })?;
        let query_count = queries.len().max(1) as u64;
        let max_found = hits_per_query.saturating_mul(query_count);
        if (found.len() as u64) > max_found {
            return Err(CoreError::Validation(format!(
                "hits_per_query_exceeded: found_work_ids count {} exceeds hits_per_query limit {max_found} (hits_per_query={hits_per_query}, queries={query_count})",
                found.len()
            )));
        }
        if let Some(responses) = obj.get("responses").and_then(Value::as_array) {
            let mut counts_by_query: BTreeMap<String, u64> = BTreeMap::new();
            for (idx, entry) in responses.iter().enumerate() {
                let raw_key = entry
                    .get("query")
                    .filter(|v| !v.is_null() && v.as_str().is_none_or(|s| !s.trim().is_empty()))
                    .or_else(|| {
                        entry.get("query_index").filter(|v| {
                            !v.is_null() && v.as_str().is_none_or(|s| !s.trim().is_empty())
                        })
                    });
                let group_key = match raw_key {
                    Some(Value::String(s)) => format!("query:{}", s.trim()),
                    Some(other) => format!("query:{other}"),
                    None => format!("response:{idx}"),
                };
                let mut entry_count: u64 = 0;
                for field in RESPONSE_RESULT_ARRAY_FIELDS {
                    if let Some(arr) = entry.get(*field).and_then(Value::as_array) {
                        entry_count = entry_count.saturating_add(arr.len() as u64);
                    }
                }
                let total = counts_by_query.entry(group_key.clone()).or_insert(0);
                *total = total.saturating_add(entry_count);
                if *total > hits_per_query {
                    return Err(CoreError::Validation(format!(
                        "hits_per_query_exceeded: '{group_key}' returned {total} results, exceeding hits_per_query {hits_per_query}"
                    )));
                }
            }
        }
    }
    let url_only_work_ids: Vec<String> = found
        .iter()
        .filter(|wid| wid.starts_with("url:"))
        .cloned()
        .collect::<BTreeSet<String>>()
        .into_iter()
        .collect();
    let raw_verdict = require_non_empty_str(obj, "verdict")?;
    if !(is_cli_captured && raw_verdict == CLI_CAPTURED_UNSCREENED_VERDICT_STR) {
        let _verdict = require_enum_str(obj, "verdict", NOVELTY_VERDICTS)?;
    }
    let _cited = require_string_array(obj, "cited_work_ids")?;
    if !obj.get("impact").is_some_and(Value::is_string) {
        return Err(CoreError::Validation(
            "field 'impact' must be a string".into(),
        ));
    }
    let gaps_value = match obj.get("gaps") {
        None | Some(Value::Null) => Value::Array(Vec::new()),
        Some(Value::Array(arr)) => Value::Array(arr.clone()),
        Some(_) => {
            return Err(CoreError::Validation(
                "field 'gaps' must be an array".into(),
            ));
        }
    };

    let disps = obj
        .get("dispositions")
        .and_then(Value::as_object)
        .ok_or_else(|| CoreError::Validation("field 'dispositions' must be an object".into()))?;
    for (wid, dval) in disps {
        let Some(dstr) = dval.as_str() else {
            return Err(CoreError::Validation(format!(
                "disposition for '{wid}' must be a string"
            )));
        };
        if !DISPOSITIONS.contains(&dstr) {
            return Err(CoreError::Validation(format!(
                "invalid disposition '{dstr}' for work '{wid}' (expected one of: {})",
                DISPOSITIONS.join(", ")
            )));
        }
    }

    let disp_keys: BTreeSet<String> = disps.keys().cloned().collect();
    let resolved_set: BTreeSet<String> = obj
        .get("resolved")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    let mut rec = obj.clone();
    rec.insert("gaps".into(), gaps_value);
    match registry_value {
        Some(registry) => {
            rec.insert("registry".into(), Value::String(registry));
        }
        None => {
            rec.remove("registry");
        }
    }
    rec.insert("provenance".into(), Value::String(provenance_value));
    if url_only_work_ids.is_empty() {
        rec.remove("url_only_work_ids");
    } else {
        rec.insert("url_only_work_ids".into(), json!(url_only_work_ids));
    }
    let normalized_queries: BTreeSet<String> = queries
        .iter()
        .map(|q| q.trim().to_ascii_lowercase())
        .filter(|q| !q.is_empty())
        .collect();
    if let Some(responses) = obj.get("responses").and_then(Value::as_array) {
        let mut query_warnings: Vec<Value> = Vec::new();
        for (idx, entry) in responses.iter().enumerate() {
            if let Some(resp_query) = entry.get("query").and_then(Value::as_str) {
                let norm = resp_query.trim().to_ascii_lowercase();
                if !norm.is_empty() && !normalized_queries.contains(&norm) {
                    query_warnings.push(json!(format!(
                        "responses[{idx}].query '{}' does not match any entry in 'queries'",
                        resp_query.trim()
                    )));
                }
            }
        }
        if !query_warnings.is_empty() {
            rec.insert("warnings".into(), Value::Array(query_warnings));
        }
    }
    let store = ResearchStore::open(workspace, false)?;
    if let Some(capture) = cli_captured {
        let _ = store
            .build_artifact_store()
            .read_verified(&capture.capture_artifact_ref)?;
        let artifact_val = serde_json::to_value(&capture.capture_artifact_ref)
            .map_err(|err| CoreError::Json(err.to_string()))?;
        rec.insert("registry".into(), Value::String(capture.registry));
        rec.insert("capture_artifact_ref".into(), artifact_val);
        rec.insert("http_status".into(), Value::from(capture.http_status));
        rec.insert(
            "captured_at_utc".into(),
            Value::String(capture.captured_at_utc),
        );
        rec.insert("captured_work_ids".into(), json!(capture.captured_work_ids));
    }
    let stored = Value::Object(rec);

    store.mutate(
        "literature.search",
        payload,
        expected_rev,
        request_id,
        |tx| {
            if !is_cli_captured {
                let prior = tx.list_kind("literature_search");
                let pending = collect_carried_dispositions(&prior, &profile);
                for wid in pending {
                    if !disp_keys.contains(&wid) && !resolved_set.contains(&wid) {
                        return Err(CoreError::Validation(format!(
                            "missing_carried_disposition: prior contradictory/unresolved work '{wid}' must be carried forward or resolved"
                        )));
                    }
                }
            }
            tx.put_record("literature_search", &id, stored.clone())?;
            Ok(stored)
        },
    )
}

fn is_usable_fulltext_capture(record: &Value) -> bool {
    record.get("status").and_then(Value::as_str) == Some("captured")
        && (record.get("text").is_some_and(|v| !v.is_null())
            || record.get("original").is_some_and(|v| !v.is_null()))
}

fn matches_exact_identifier_or_doi(candidate: &str, version_id: &str) -> bool {
    let trimmed_candidate = candidate.trim();
    let trimmed_version = version_id.trim();
    if trimmed_candidate.is_empty() || trimmed_version.is_empty() {
        return false;
    }
    if trimmed_candidate == trimmed_version {
        return true;
    }
    if let (Some((cand_spec, _)), Some((target_spec, _))) = (
        sources::find_scholarly_source_by_prefix(trimmed_candidate),
        sources::find_scholarly_source_by_prefix(trimmed_version),
    ) && cand_spec.source_id == target_spec.source_id
        && sources::match_exact_evidence_version_id(cand_spec, trimmed_candidate, trimmed_version)
    {
        return true;
    }
    let target_doi = crate::acquisition::extract_normalized_doi(trimmed_version);
    target_doi.is_some()
        && crate::acquisition::extract_normalized_doi(trimmed_candidate) == target_doi
}

/// Authoritatively checks whether `record` (stored under optional `record_key`) matches
/// `expected_version_id` under exact scholarly revision semantics (P1-5).
/// - Rejects non-string/malformed `version_id` or `requested_identifier` fields.
/// - Checks ALL present revision-bearing aliases (`version_id`, `requested_identifier`) for
///   agreement with `expected_version_id` and with each other (optional `allowed_bridge_doi`
///   permits a DOI-based `requested_identifier` only when a matched `work` bridges that exact DOI
///   to `version_id`).
/// - Falls back to `record_key` ONLY when BOTH `version_id` and `requested_identifier` are absent.
fn extract_work_doi(work: &Value) -> Option<String> {
    let raw = work.get("doi").and_then(Value::as_str)?.trim();
    if raw.is_empty() {
        return None;
    }
    if let Some(prefixed) = crate::acquisition::extract_normalized_doi(raw) {
        return Some(prefixed);
    }
    let lower = raw.to_ascii_lowercase();
    let bare = lower
        .strip_prefix("https://doi.org/")
        .or_else(|| lower.strip_prefix("http://doi.org/"))
        .unwrap_or(&lower)
        .trim();
    if bare.starts_with("10.") && bare.contains('/') {
        Some(bare.to_string())
    } else {
        None
    }
}

/// Resolves a normalized DOI bridge from a `work` record ONLY when that work record's storage
/// key and explicit version fields exactly match `expected_version_id` without revision
/// contradiction (P1-5).
pub(crate) fn resolve_validated_work_doi_for_version(
    work_key: &str,
    work_rec: &Value,
    expected_version_id: &str,
) -> Option<String> {
    if !matches_authoritative_record_exact_version(Some(work_key), work_rec, expected_version_id) {
        return None;
    }
    extract_work_doi(work_rec)
}

pub(crate) fn matches_authoritative_record_exact_version_with_doi_bridge(
    record_key: Option<&str>,
    record: &Value,
    expected_version_id: &str,
    allowed_bridge_doi: Option<&str>,
) -> bool {
    let raw_ver = record.get("version_id").filter(|v| !v.is_null());
    let explicit_ver = raw_ver
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if raw_ver.is_some() && explicit_ver.is_none() {
        return false;
    }
    let raw_req = record.get("requested_identifier").filter(|v| !v.is_null());
    let requested_id = raw_req
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if raw_req.is_some() && requested_id.is_none() {
        return false;
    }
    if let Some(k) = record_key.map(str::trim).filter(|s| !s.is_empty())
        && has_explicit_revision_suffix(k)
        && !matches_exact_identifier_or_doi(k, expected_version_id)
    {
        return false;
    }
    let matches_req_alias = |rq: &str, target: &str| -> bool {
        if matches_exact_identifier_or_doi(rq, target) {
            return true;
        }
        if let Some(bridge_doi) = allowed_bridge_doi
            && let Some(rq_doi) = crate::acquisition::extract_normalized_doi(rq)
        {
            return rq_doi.eq_ignore_ascii_case(bridge_doi);
        }
        false
    };
    match (explicit_ver, requested_id) {
        (Some(ev), Some(rq)) => {
            matches_exact_identifier_or_doi(ev, expected_version_id)
                && matches_req_alias(rq, expected_version_id)
                && matches_req_alias(rq, ev)
        }
        (Some(ev), None) => matches_exact_identifier_or_doi(ev, expected_version_id),
        (None, Some(rq)) => matches_req_alias(rq, expected_version_id),
        (None, None) => record_key
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_some_and(|k| matches_exact_identifier_or_doi(k, expected_version_id)),
    }
}

fn has_explicit_revision_suffix(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lowered = trimmed.to_ascii_lowercase();
    let (has_scholarly_prefix, body) = if let Some(rest) = lowered.strip_prefix("arxiv:") {
        (true, rest)
    } else if let Some(rest) = lowered.strip_prefix("hexagon:") {
        (true, rest)
    } else {
        (false, lowered.as_str())
    };
    let Some((stem, version)) = body.rsplit_once('v') else {
        return false;
    };
    if version.is_empty()
        || !version.bytes().all(|b| b.is_ascii_digit())
        || !stem.as_bytes().last().is_some_and(u8::is_ascii_digit)
    {
        return false;
    }
    has_scholarly_prefix || stem.contains('.') || stem.contains('/')
}

pub(crate) fn matches_authoritative_record_exact_version(
    record_key: Option<&str>,
    record: &Value,
    expected_version_id: &str,
) -> bool {
    matches_authoritative_record_exact_version_with_doi_bridge(
        record_key,
        record,
        expected_version_id,
        None,
    )
}

fn matches_exact_evidence_version_id(record: &Value, version_id: &str) -> bool {
    matches_authoritative_record_exact_version(None, record, version_id)
}

fn has_verified_fulltext_capture(tx: &crate::store::StoreTx, version_id: &str) -> bool {
    // P1-5, P1-6: Full-text capture admission enforces exact revision preservation across
    // direct-key, capture-scan, source-scan, and work-linked paths with zero versionless shortcuts.
    if tx
        .get_record("fulltext_capture", version_id)
        .is_some_and(|rec| {
            is_usable_fulltext_capture(rec)
                && matches_authoritative_record_exact_version(Some(version_id), rec, version_id)
        })
    {
        return true;
    }
    let captures = tx.list_kind("fulltext_capture");
    if captures.iter().any(|(key, rec)| {
        is_usable_fulltext_capture(rec)
            && matches_authoritative_record_exact_version(Some(key.as_str()), rec, version_id)
    }) {
        return true;
    }
    if tx.list_kind("source").iter().any(|(sid, rec)| {
        rec.get("provider").and_then(Value::as_str) == Some("fulltext")
            && is_usable_fulltext_capture(rec)
            && matches_authoritative_record_exact_version(Some(sid.as_str()), rec, version_id)
    }) {
        return true;
    }
    tx.list_kind("work").iter().any(|(work_id, work)| {
        if !matches_authoritative_record_exact_version(Some(work_id.as_str()), work, version_id) {
            return false;
        }
        let work_doi = resolve_validated_work_doi_for_version(work_id, work, version_id);
        let work_target_vid = work
            .get("version_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(work_id.as_str());
        captures.get(work_id).is_some_and(|cap| {
            is_usable_fulltext_capture(cap)
                && matches_authoritative_record_exact_version_with_doi_bridge(
                    Some(work_id.as_str()),
                    cap,
                    work_target_vid,
                    work_doi.as_deref(),
                )
        })
    })
}

fn require_fulltext_capture_for_reading(
    tx: &crate::store::StoreTx,
    version_id: &str,
) -> CoreResult<()> {
    if has_verified_fulltext_capture(tx, version_id) {
        return Ok(());
    }
    Err(CoreError::Validation(format!(
        "fulltext_capture_missing: cannot record depth 'fulltext' reading for '{version_id}' without a captured fulltext record (run `exactory research import-fulltext --identifier {version_id} ...` first)"
    )))
}

fn collect_artifact_sha256s_for_record(record: &Value, out: &mut BTreeSet<String>) {
    let Some(obj) = record.as_object() else {
        return;
    };
    for field in ["original", "text", "response", "artifact", "pdf"] {
        if let Some(sha) = obj
            .get(field)
            .and_then(|v| v.get("sha256"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            out.insert(sha.to_ascii_lowercase());
        }
    }
}

struct ResolvedReadingEvidenceRecord {
    version_ids: Vec<String>,
    source_ids: BTreeSet<String>,
    artifact_sha256s: BTreeSet<String>,
}

impl ResolvedReadingEvidenceRecord {
    fn matches_version(&self, candidate: &str) -> bool {
        self.version_ids
            .iter()
            .any(|expected| matches_exact_identifier_or_doi(candidate, expected))
    }
}

fn validate_reading_inspections_binding(
    tx: &crate::store::StoreTx,
    version_id: &str,
    reading_obj: &Map<String, Value>,
) -> CoreResult<()> {
    let Some(inspections) = reading_obj.get("inspections").and_then(Value::as_array) else {
        return Ok(());
    };
    // P1-5: Resolve each matched work, fulltext_capture, and source into its own coupled
    // record (version_ids, source_ids, artifact_sha256s). Never allow a work-linked source
    // carrying a disagreeing explicit revision to contribute source IDs or artifact hashes,
    // and require each inspection link's present fields to bind against ONE resolved record.
    // P1-6: Validate authoritative source records BEFORE exposing any work-derived source_id
    // or shared artifact digest to inspection binding, so a contradicting explicit revision on a
    // work-linked source can never be bypassed through work.source_id or shared artifact bytes.
    let all_sources = tx.list_kind("source");
    let mut rejected_source_ids: BTreeSet<String> = BTreeSet::new();
    let mut resolved_records: Vec<ResolvedReadingEvidenceRecord> = Vec::new();
    let mut matched_work_links: BTreeMap<String, (Vec<String>, Option<String>)> = BTreeMap::new();
    let mut matched_work_by_source_id: BTreeMap<String, (Vec<String>, Option<String>)> =
        BTreeMap::new();
    let mut reading_allowed_vids: Vec<String> = vec![version_id.to_string()];

    for (work_id, work) in tx.list_kind("work") {
        if !matches_authoritative_record_exact_version(Some(work_id.as_str()), &work, version_id) {
            continue;
        }
        // P1-3: Keep one authoritative target revision (`version_id`, plus explicit equivalent
        // `work.version_id` or equivalent `work_id`); never expand `work_vids` with an unversioned
        // or differently versioned storage key that could authorize a contradicting source.
        let mut work_vids = vec![version_id.to_string()];
        if matches_exact_identifier_or_doi(&work_id, version_id) && !work_vids.contains(&work_id) {
            work_vids.push(work_id.clone());
        }
        if let Some(wvid) = work
            .get("version_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && matches_exact_identifier_or_doi(wvid, version_id)
            && !work_vids.iter().any(|existing| existing == wvid)
        {
            work_vids.push(wvid.to_string());
        }
        for v in &work_vids {
            if !reading_allowed_vids.contains(v) {
                reading_allowed_vids.push(v.clone());
            }
        }
        let work_doi = resolve_validated_work_doi_for_version(&work_id, &work, version_id);
        let mut work_sids = BTreeSet::new();
        let mut work_shas = BTreeSet::new();
        collect_artifact_sha256s_for_record(&work, &mut work_shas);
        if let Some(sid) = work
            .get("source_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let source_contradicts_version = all_sources.get(sid).is_some_and(|src| {
                let has_explicit_rev = src.get("version_id").is_some_and(|v| !v.is_null())
                    || src
                        .get("requested_identifier")
                        .is_some_and(|v| !v.is_null());
                has_explicit_rev
                    && !matches_authoritative_record_exact_version_with_doi_bridge(
                        Some(sid),
                        src,
                        version_id,
                        work_doi.as_deref(),
                    )
            });
            if source_contradicts_version {
                rejected_source_ids.insert(sid.to_string());
                if let Some(src) = all_sources.get(sid) {
                    let mut bad_shas = BTreeSet::new();
                    collect_artifact_sha256s_for_record(src, &mut bad_shas);
                    for bad in bad_shas {
                        work_shas.remove(&bad);
                    }
                }
            } else {
                work_sids.insert(sid.to_string());
                matched_work_by_source_id
                    .insert(sid.to_string(), (work_vids.clone(), work_doi.clone()));
            }
        }
        matched_work_links.insert(work_id.clone(), (work_vids.clone(), work_doi));
        resolved_records.push(ResolvedReadingEvidenceRecord {
            version_ids: work_vids,
            source_ids: work_sids,
            artifact_sha256s: work_shas,
        });
    }

    for (key, capture) in tx.list_kind("fulltext_capture") {
        let mut cap_match: Option<(Vec<String>, Option<String>)> = None;
        if matches_authoritative_record_exact_version(Some(key.as_str()), &capture, version_id) {
            let mut vids = vec![version_id.to_string()];
            if matches_exact_identifier_or_doi(&key, version_id) && !vids.contains(&key) {
                vids.push(key.clone());
            }
            if let Some(cvid) = capture
                .get("version_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                && matches_exact_identifier_or_doi(cvid, version_id)
                && !vids.iter().any(|existing| existing == cvid)
            {
                vids.push(cvid.to_string());
            }
            let cap_doi = matched_work_links
                .get(&key)
                .and_then(|(_, d)| d.clone())
                .or_else(|| matched_work_links.values().find_map(|(_, d)| d.clone()));
            cap_match = Some((vids, cap_doi));
        } else if let Some((work_vids, work_doi)) = matched_work_links.get(&key)
            && matches_authoritative_record_exact_version_with_doi_bridge(
                Some(key.as_str()),
                &capture,
                version_id,
                work_doi.as_deref(),
            )
        {
            cap_match = Some((work_vids.clone(), work_doi.clone()));
        } else if let Some((_, (work_vids, work_doi))) =
            matched_work_links.iter().find(|(_, (_, wdoi))| {
                wdoi.is_some()
                    && matches_authoritative_record_exact_version_with_doi_bridge(
                        Some(key.as_str()),
                        &capture,
                        version_id,
                        wdoi.as_deref(),
                    )
            })
        {
            cap_match = Some((work_vids.clone(), work_doi.clone()));
        }
        let Some((vids, cap_doi)) = cap_match else {
            continue;
        };
        let mut sids = BTreeSet::new();
        for field in ["id", "source_id"] {
            if let Some(sid) = capture
                .get(field)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                && !rejected_source_ids.contains(sid)
            {
                sids.insert(sid.to_string());
                // P1-4: Register the captured fulltext source_id with the work's DOI bridge
                // so the subsequent `all_sources` loop accepts DOI-bridged fulltext imports.
                matched_work_by_source_id
                    .entry(sid.to_string())
                    .or_insert_with(|| (vids.clone(), cap_doi.clone()));
            }
        }
        let mut shas = BTreeSet::new();
        collect_artifact_sha256s_for_record(&capture, &mut shas);
        resolved_records.push(ResolvedReadingEvidenceRecord {
            version_ids: vids,
            source_ids: sids,
            artifact_sha256s: shas,
        });
    }

    for (sid, src) in all_sources {
        let has_explicit_rev = src.get("version_id").is_some_and(|v| !v.is_null())
            || src
                .get("requested_identifier")
                .is_some_and(|v| !v.is_null());
        let src_vids: Option<Vec<String>> = if rejected_source_ids.contains(&sid) {
            None
        } else if let Some((work_vids, work_doi)) = matched_work_by_source_id.get(&sid) {
            if !has_explicit_rev
                || matches_authoritative_record_exact_version_with_doi_bridge(
                    Some(sid.as_str()),
                    &src,
                    version_id,
                    work_doi.as_deref(),
                )
            {
                Some(work_vids.clone())
            } else {
                rejected_source_ids.insert(sid.clone());
                None
            }
        } else if matches_authoritative_record_exact_version(Some(sid.as_str()), &src, version_id) {
            let mut vids = vec![version_id.to_string()];
            if let Some(svid) = src
                .get("version_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                && matches_exact_identifier_or_doi(svid, version_id)
                && !vids.iter().any(|existing| existing == svid)
            {
                vids.push(svid.to_string());
            }
            Some(vids)
        } else {
            if has_explicit_rev {
                rejected_source_ids.insert(sid.clone());
            }
            None
        };
        let Some(vids) = src_vids else {
            continue;
        };
        let mut sids = BTreeSet::new();
        sids.insert(sid.clone());
        if let Some(rec_id) = src
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            sids.insert(rec_id.to_string());
        }
        let mut shas = BTreeSet::new();
        collect_artifact_sha256s_for_record(&src, &mut shas);
        resolved_records.push(ResolvedReadingEvidenceRecord {
            version_ids: vids,
            source_ids: sids,
            artifact_sha256s: shas,
        });
    }

    for (idx, item) in inspections.iter().enumerate() {
        let Some(link) = item.get("link").and_then(Value::as_object) else {
            continue;
        };
        let link_vid = link
            .get("version_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let link_sid = link
            .get("source_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let link_sha = link
            .get("artifact")
            .and_then(|a| a.get("sha256"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        if let Some(v) = link_vid
            && !reading_allowed_vids
                .iter()
                .any(|allowed| matches_exact_identifier_or_doi(v, allowed))
        {
            return Err(CoreError::Validation(format!(
                "reading_inspection_mismatch: inspections[{idx}].link.version_id '{v}' does not match reading version_id '{version_id}'"
            )));
        }
        if let Some(s) = link_sid
            && rejected_source_ids.contains(s)
        {
            return Err(CoreError::Validation(format!(
                "reading_inspection_mismatch: inspections[{idx}].link.source_id '{s}' carries a contradicting explicit revision for reading version_id '{version_id}'"
            )));
        }
        if link_sid.is_none() && link_sha.is_none() {
            continue;
        }
        let coupled_match = resolved_records.iter().any(|rec| {
            let vid_ok = link_vid.is_none_or(|v| rec.matches_version(v));
            let sid_ok = link_sid.is_none_or(|s| rec.source_ids.contains(s));
            let sha_ok = link_sha
                .as_deref()
                .is_none_or(|h| rec.artifact_sha256s.contains(h));
            vid_ok && sid_ok && sha_ok
        });
        if !coupled_match {
            if let Some(s) = link_sid
                && !resolved_records.iter().any(|r| r.source_ids.contains(s))
            {
                return Err(CoreError::Validation(format!(
                    "reading_inspection_mismatch: inspections[{idx}].link.source_id '{s}' does not belong to reading version_id '{version_id}'"
                )));
            }
            if let Some(ref h) = link_sha {
                return Err(CoreError::Validation(format!(
                    "reading_inspection_mismatch: inspections[{idx}].link.artifact.sha256 '{h}' is not linked to the same exact-version evidence record for '{version_id}'"
                )));
            }
            return Err(CoreError::Validation(format!(
                "reading_inspection_mismatch: inspections[{idx}].link does not bind consistently to a single exact-version evidence record for '{version_id}'"
            )));
        }
    }
    Ok(())
}

pub fn record_reading(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_object(&payload, "reading payload")?;
    let id = require_non_empty_str(obj, "id")?.to_string();
    let version_id = require_non_empty_str(obj, "version_id")?.to_string();
    let depth = require_enum_str(obj, "depth", READING_DEPTHS)?.to_string();
    let _note = require_non_empty_str(obj, "note")?;
    let notes = obj
        .get("notes")
        .ok_or_else(|| CoreError::Validation("missing required field 'notes'".into()))?;
    validate_seven_notes(notes)?;

    let store = ResearchStore::open(workspace, false)?;
    store.mutate(
        "reading.record",
        payload.clone(),
        expected_revision,
        request_id,
        |tx| {
            if depth == "fulltext" {
                require_fulltext_capture_for_reading(tx, &version_id)?;
            }
            if let Some(reading_obj) = payload.as_object() {
                validate_reading_inspections_binding(tx, &version_id, reading_obj)?;
            }
            tx.put_record("reading", &id, payload.clone())?;
            Ok(payload)
        },
    )
}

pub fn record_reading_batch(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let Some(obj) = payload.as_object() else {
        return Err(CoreError::Validation(
            "reading batch payload must be a JSON object with shape {\"id\": \"<batch-id>\", \"depth\": \"<depth>\", \"items\": [...]} (run `exactory research example read-batch`)".into(),
        ));
    };
    if !obj.contains_key("items") && obj.contains_key("readings") {
        return Err(CoreError::Validation(
            "invalid reading batch root shape: found 'readings', expected top-level object {\"id\": \"<batch-id>\", \"depth\": \"<depth>\", \"items\": [...]} (run `exactory research example read-batch`)".into(),
        ));
    }
    let batch_id = require_non_empty_str(obj, "id")?.to_string();
    let depth = require_enum_str(obj, "depth", READING_DEPTHS)?.to_string();
    let items = obj
        .get("items")
        .and_then(Value::as_array)
        .ok_or_else(|| CoreError::Validation("field 'items' must be an array".into()))?;
    if items.is_empty() || items.len() > MAX_READING_BATCH_ITEMS {
        return Err(CoreError::Validation(format!(
            "reading batch must contain between 1 and {MAX_READING_BATCH_ITEMS} items (got {})",
            items.len()
        )));
    }

    let mut prepared: Vec<(String, Value)> = Vec::with_capacity(items.len());
    let mut seen_versions = BTreeSet::new();
    for (idx, item) in items.iter().enumerate() {
        let item_obj = require_object(item, &format!("items[{idx}]"))?;
        let version_id = require_non_empty_str(item_obj, "version_id")?;
        if !seen_versions.insert(version_id.to_string()) {
            return Err(CoreError::Validation(format!(
                "duplicate version_id '{version_id}' in reading batch '{batch_id}'"
            )));
        }
        let note = require_non_empty_str(item_obj, "note")?;
        let notes = item_obj
            .get("notes")
            .ok_or_else(|| CoreError::Validation(format!("items[{idx}] missing 'notes'")))?;
        validate_seven_notes(notes)?;

        let reading_digest = compute_canonical_digest(&json!([batch_id, version_id]))?;
        let reading_id = format!("reading:{reading_digest}");
        let mut rec = item_obj.clone();
        rec.insert("id".into(), Value::String(reading_id.clone()));
        rec.insert("batch_id".into(), Value::String(batch_id.clone()));
        rec.insert("depth".into(), Value::String(depth.clone()));
        rec.insert("note".into(), Value::String(note.to_string()));
        prepared.push((reading_id, Value::Object(rec)));
    }

    let reading_ids: Vec<String> = prepared.iter().map(|(rid, _)| rid.clone()).collect();
    let batch_record = json!({
        "id": batch_id,
        "depth": depth,
        "count": reading_ids.len(),
        "reading_ids": reading_ids,
    });

    let store = ResearchStore::open(workspace, false)?;
    store.mutate(
        "reading.batch",
        payload,
        expected_revision,
        request_id,
        |tx| {
            if depth == "fulltext" {
                for version_id in &seen_versions {
                    require_fulltext_capture_for_reading(tx, version_id)?;
                }
            }
            for (rid, rec) in &prepared {
                if let (Some(vid), Some(rec_obj)) = (
                    rec.get("version_id").and_then(Value::as_str),
                    rec.as_object(),
                ) {
                    validate_reading_inspections_binding(tx, vid, rec_obj)?;
                }
                tx.put_record("reading", rid, rec.clone())?;
            }
            tx.put_record("reading_batch", &batch_id, batch_record.clone())?;
            Ok(batch_record)
        },
    )
}

fn has_non_empty_depends_on(obj: &Map<String, Value>) -> bool {
    match obj.get("depends_on") {
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(Value::Array(arr)) => {
            !arr.is_empty()
                && arr
                    .iter()
                    .all(|v| v.as_str().is_some_and(|s| !s.trim().is_empty()))
        }
        _ => false,
    }
}

pub fn require_fulltext(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_object(&payload, "fulltext requirement payload")?;
    let id = require_non_empty_str(obj, "id")?.to_string();
    let _profile = require_non_empty_str(obj, "profile")?;
    let _version_id = require_non_empty_str(obj, "version_id")?;
    let purpose = require_enum_str(obj, "purpose", FULLTEXT_PURPOSES)?;
    let _reason = require_non_empty_str(obj, "reason")?;

    if DEPENDENT_FULLTEXT_PURPOSES.contains(&purpose) && !has_non_empty_depends_on(obj) {
        return Err(CoreError::Validation(format!(
            "missing_depends_on: fulltext purpose '{purpose}' requires non-empty 'depends_on'"
        )));
    }

    let mut rec = obj.clone();
    rec.insert("critical".into(), Value::Bool(true));
    let stored = Value::Object(rec);

    let store = ResearchStore::open(workspace, false)?;
    store.mutate(
        "fulltext.require",
        payload,
        expected_revision,
        request_id,
        |tx| {
            tx.put_record("fulltext_requirement", &id, stored.clone())?;
            Ok(stored)
        },
    )
}

fn find_target_scholarly_source(target_work_id: &str) -> Option<&'static ScholarlySourceSpec> {
    if let Some((spec, _)) = sources::find_scholarly_source_by_prefix(target_work_id) {
        return Some(spec);
    }
    let trimmed = target_work_id.trim();
    let url_candidate = strip_ascii_prefix_ignore_case(trimmed, EXTRA_FULLTEXT_IMPORT_PREFIX_STR)
        .map_or(trimmed, str::trim);
    SCHOLARLY_SOURCES.iter().find(|spec| {
        spec.is_empty_200_atom_feed
            && extract_source_url_bare_id(url_candidate, spec, spec.source_id == "hexagon", true)
                .is_some()
    })
}

fn resolve_empty_200_atom_spec(
    sid: &str,
    src: &Value,
    target_work_id: &str,
) -> CoreResult<Option<&'static ScholarlySourceSpec>> {
    let provider_spec = src
        .get("provider")
        .and_then(Value::as_str)
        .and_then(sources::find_scholarly_source);
    let target_spec = find_target_scholarly_source(target_work_id);
    let requires_atom = provider_spec.is_some_and(|spec| spec.is_empty_200_atom_feed)
        || target_spec.is_some_and(|spec| spec.is_empty_200_atom_feed);
    if !requires_atom {
        return Ok(None);
    }
    match (provider_spec, target_spec) {
        (Some(prov), Some(target)) if prov.source_id != target.source_id => {
            Err(CoreError::Validation(format!(
                "availability_evidence_insufficient: source '{sid}' provider '{}' cannot prove HTTP 200 absence for '{}' target '{target_work_id}'",
                prov.source_id, target.source_id
            )))
        }
        (Some(spec), _) | (None, Some(spec)) => Ok(Some(spec)),
        (None, None) => Ok(None),
    }
}

fn normalize_atom_absence_target(
    spec: &ScholarlySourceSpec,
    raw: &str,
    sid: &str,
    label: &str,
) -> CoreResult<String> {
    let trimmed = raw.trim();
    let candidate = if let Some(rest) = strip_ascii_prefix_ignore_case(trimmed, spec.id_prefix) {
        let without_slash = rest.trim().trim_end_matches('/').trim();
        format!("{}{without_slash}", spec.id_prefix)
    } else if let Some(url_bare) =
        extract_source_url_bare_id(trimmed, spec, spec.source_id == "hexagon", true)
    {
        let without_slash = url_bare.trim().trim_end_matches('/').trim();
        format!("{}{without_slash}", spec.id_prefix)
    } else {
        trimmed.trim_end_matches('/').trim().to_string()
    };
    let bare_id = normalize_atom_provider_identifier(spec, &candidate).map_err(|err| {
        CoreError::Validation(format!(
            "availability_evidence_insufficient: source '{sid}' has invalid {label}: {err}"
        ))
    })?;
    Ok(format!("{}{bare_id}", spec.id_prefix))
}

fn verify_atom_source_query_binding(
    sid: &str,
    src: &Value,
    spec: &ScholarlySourceSpec,
    canonical_target: &str,
) -> CoreResult<()> {
    let mut has_binding = false;
    if let Some(raw_val) = src.get("requested_identifier").filter(|val| !val.is_null()) {
        let raw_id = raw_val.as_str().ok_or_else(|| {
            CoreError::Validation(format!(
                "availability_evidence_insufficient: source '{sid}' field 'requested_identifier' must be a string"
            ))
        })?;
        let normalized_req =
            normalize_atom_absence_target(spec, raw_id, sid, "requested_identifier")?;
        if !sources::match_versioned_work_id(spec, &normalized_req, canonical_target) {
            return Err(CoreError::Validation(format!(
                "availability_evidence_insufficient: source '{sid}' requested_identifier '{raw_id}' does not match '{canonical_target}'"
            )));
        }
        has_binding = true;
    }
    if let Some(raw_url_val) = src.get("url").filter(|val| !val.is_null()) {
        let raw_url = raw_url_val.as_str().ok_or_else(|| {
            CoreError::Validation(format!(
                "availability_evidence_insufficient: source '{sid}' field 'url' must be a string"
            ))
        })?;
        let parsed_url = Url::parse(raw_url).map_err(|err| {
            CoreError::Validation(format!(
                "availability_evidence_insufficient: source '{sid}' has invalid url '{raw_url}': {err}"
            ))
        })?;
        if parsed_url
            .query_pairs()
            .any(|(key, _)| key == "search_query")
        {
            return Err(CoreError::Validation(format!(
                "availability_evidence_insufficient: source '{sid}' search_query URL cannot prove single-record HTTP 200 absence for '{canonical_target}'"
            )));
        }
        let id_list_values: Vec<String> = parsed_url
            .query_pairs()
            .filter(|(key, _)| key == "id_list")
            .map(|(_, value)| value.into_owned())
            .collect();
        if !id_list_values.is_empty() {
            let [single_id] = id_list_values.as_slice() else {
                return Err(CoreError::Validation(format!(
                    "availability_evidence_insufficient: source '{sid}' url must specify a single id_list value"
                )));
            };
            if single_id.contains(',') {
                return Err(CoreError::Validation(format!(
                    "availability_evidence_insufficient: source '{sid}' url id_list must contain a single identifier"
                )));
            }
            let normalized_query_id =
                normalize_atom_absence_target(spec, single_id, sid, "url id_list")?;
            if !sources::match_versioned_work_id(spec, &normalized_query_id, canonical_target) {
                return Err(CoreError::Validation(format!(
                    "availability_evidence_insufficient: source '{sid}' url id_list '{single_id}' does not match '{canonical_target}'"
                )));
            }
            has_binding = true;
        }
    }
    if !has_binding {
        return Err(CoreError::Validation(format!(
            "availability_evidence_insufficient: source '{sid}' missing requested_identifier or url id_list binding for '{canonical_target}'"
        )));
    }
    Ok(())
}

fn verify_atom_200_absence(
    artifacts: &ArtifactStore,
    sid: &str,
    src: &Value,
    spec: &ScholarlySourceSpec,
    target_work_id: &str,
) -> CoreResult<()> {
    if src.get("status").and_then(Value::as_str) != Some("captured") {
        return Err(CoreError::Validation(format!(
            "availability_evidence_insufficient: source '{sid}' must have status 'captured' for an HTTP 200 Atom absence proof"
        )));
    }
    let canonical_target = normalize_atom_absence_target(spec, target_work_id, sid, "version_id")?;
    verify_atom_source_query_binding(sid, src, spec, &canonical_target)?;
    let response_val = src
        .get("response")
        .filter(|val| !val.is_null())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "availability_evidence_insufficient: source '{sid}' missing archived response artifact for HTTP 200 Atom absence proof"
            ))
        })?;
    let artifact_ref: ArtifactRef = serde_json::from_value(response_val.clone()).map_err(|err| {
        CoreError::Validation(format!(
            "availability_evidence_insufficient: source '{sid}' has invalid response ArtifactRef: {err}"
        ))
    })?;
    let raw_bytes = artifacts.read_verified(&artifact_ref).map_err(|err| {
        CoreError::Validation(format!(
            "availability_evidence_insufficient: source '{sid}' response artifact failed verification: {err}"
        ))
    })?;
    let xml = std::str::from_utf8(&raw_bytes).map_err(|err| {
        CoreError::Validation(format!(
            "availability_evidence_insufficient: source '{sid}' response is not valid UTF-8: {err}"
        ))
    })?;
    let feed = sources::parse_atom_feed(xml, spec).map_err(|err| {
        CoreError::Validation(format!(
            "availability_evidence_insufficient: source '{sid}' response is not valid Atom XML: {err}"
        ))
    })?;
    if feed
        .entries
        .iter()
        .any(|entry| matches_atom_entry_id(spec, entry, &canonical_target))
    {
        return Err(CoreError::Validation(format!(
            "availability_evidence_insufficient: source '{sid}' Atom feed contains a matching entry for '{canonical_target}'"
        )));
    }
    Ok(())
}

pub fn record_availability(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_object(&payload, "availability payload")?;
    let id = require_non_empty_str(obj, "id")?.to_string();
    let _profile = require_non_empty_str(obj, "profile")?;
    let version_id = require_non_empty_str(obj, "version_id")?.to_string();
    let _depth = require_enum_str(obj, "depth", &["fulltext", "abstract"])?;
    let source_ids = require_string_array(obj, "source_ids")?;
    if source_ids.is_empty() {
        return Err(CoreError::Validation(
            "source_ids must contain at least one source ID".into(),
        ));
    }
    let _reason = require_non_empty_str(obj, "reason")?;

    let policy = obj
        .get("policy")
        .and_then(Value::as_object)
        .ok_or_else(|| CoreError::Validation("field 'policy' must be an object".into()))?;
    let _policy_id = require_non_empty_str(policy, "id")?;
    let _rationale = require_non_empty_str(policy, "rationale")?;
    let min_attempts = policy
        .get("minimum_attempts")
        .and_then(Value::as_u64)
        .filter(|n| *n >= 1)
        .ok_or_else(|| {
            CoreError::Validation("policy.minimum_attempts must be an integer >= 1".into())
        })?;
    let allowed_statuses: Vec<u64> = policy
        .get("allowed_statuses")
        .and_then(Value::as_array)
        .ok_or_else(|| CoreError::Validation("policy.allowed_statuses must be an array".into()))?
        .iter()
        .map(|v| {
            v.as_u64().ok_or_else(|| {
                CoreError::Validation(
                    "policy.allowed_statuses must contain HTTP status codes".into(),
                )
            })
        })
        .collect::<CoreResult<Vec<u64>>>()?;

    if (source_ids.len() as u64) < min_attempts {
        return Err(CoreError::Validation(format!(
            "availability_evidence_insufficient: got {} sources, policy requires {min_attempts}",
            source_ids.len()
        )));
    }

    let mut rec = obj.clone();
    rec.insert(
        "qualification".into(),
        Value::String("noncritical_only".into()),
    );
    let stored = Value::Object(rec);

    let store = ResearchStore::open(workspace, false)?;
    let artifacts = store.build_artifact_store();
    store.mutate(
        "source.availability",
        payload,
        expected_revision,
        request_id,
        |tx| {
            let mut all_terminal_failure = true;
            let mut all_valid_200_absence = true;

            for sid in &source_ids {
                let src = tx.get_record("source", sid).ok_or_else(|| {
                    CoreError::Validation(format!("unknown source record '{sid}'"))
                })?;
                if src.get("response_complete").and_then(Value::as_bool) != Some(true) {
                    return Err(CoreError::Validation(format!(
                        "availability_evidence_insufficient: source '{sid}' capture is incomplete"
                    )));
                }
                let http_status = src.get("http_status").and_then(Value::as_u64).ok_or_else(|| {
                    CoreError::Validation(format!("source '{sid}' missing integer http_status"))
                })?;
                if !allowed_statuses.contains(&http_status) {
                    return Err(CoreError::Validation(format!(
                        "source '{sid}' HTTP status {http_status} is not in policy.allowed_statuses"
                    )));
                }
                let is_terminal = TERMINAL_FAILURE_HTTP_STATUSES.contains(&http_status)
                    && src.get("status").and_then(Value::as_str) == Some("failed");
                if !is_terminal {
                    all_terminal_failure = false;
                }
                let is_valid_200_absence = if http_status == 200 {
                    if let Some(atom_spec) = resolve_empty_200_atom_spec(sid, src, &version_id)? {
                        verify_atom_200_absence(&artifacts, sid, src, atom_spec, &version_id)?;
                    }
                    true
                } else {
                    false
                };
                if !is_valid_200_absence {
                    all_valid_200_absence = false;
                }
            }

            if !all_terminal_failure && !all_valid_200_absence {
                return Err(CoreError::Validation(
                    "availability_evidence_insufficient: sources must be terminal 403/404/410/451 failed captures or verified HTTP 200 absence proofs".into(),
                ));
            }

            tx.put_record("source_availability", &id, stored.clone())?;
            Ok(stored)
        },
    )
}

pub fn defer_source(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_object(&payload, "source deferral payload")?;
    let id = require_non_empty_str(obj, "id")?.to_string();
    let _profile = require_non_empty_str(obj, "profile")?;
    let _version_id = require_non_empty_str(obj, "version_id")?;
    let _reason = require_non_empty_str(obj, "reason")?;
    let _dep_claims = require_string_array(obj, "dependent_claims")?;
    let _continuing = require_string_array(obj, "continuing_work")?;

    let store = ResearchStore::open(workspace, false)?;
    let artifacts = store.build_artifact_store();

    let auth_val = obj
        .get("authorization")
        .ok_or_else(|| CoreError::Validation("missing 'authorization' ArtifactRef".into()))?;
    let auth_ref: ArtifactRef = serde_json::from_value(auth_val.clone())
        .map_err(|e| CoreError::Validation(format!("invalid 'authorization' ArtifactRef: {e}")))?;
    artifacts.verify_any(&auth_ref)?;

    let ev_arr = obj
        .get("acquisition_evidence")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .ok_or_else(|| {
            CoreError::Validation(
                "field 'acquisition_evidence' must be a non-empty array of ArtifactRefs".into(),
            )
        })?;
    for (idx, item) in ev_arr.iter().enumerate() {
        let aref: ArtifactRef = serde_json::from_value(item.clone()).map_err(|e| {
            CoreError::Validation(format!("invalid acquisition_evidence[{idx}]: {e}"))
        })?;
        artifacts.verify_any(&aref)?;
    }

    let mut rec = obj.clone();
    rec.insert("status".into(), Value::String("active".into()));
    let stored = Value::Object(rec);

    store.mutate(
        "source.defer",
        payload,
        expected_revision,
        request_id,
        |tx| {
            tx.put_record("source_deferral", &id, stored.clone())?;
            Ok(stored)
        },
    )
}

pub fn resume_source(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_object(&payload, "source resume payload")?;
    let id = require_non_empty_str(obj, "id")?.to_string();
    let profile = require_non_empty_str(obj, "profile")?.to_string();
    let version_id = require_non_empty_str(obj, "version_id")?.to_string();
    let deferral_id = require_non_empty_str(obj, "deferral_id")?.to_string();
    let reason = require_non_empty_str(obj, "reason")?.to_string();

    let store = ResearchStore::open(workspace, false)?;
    store.mutate(
        "source.resume",
        payload,
        expected_revision,
        request_id,
        |tx| {
            let existing = tx
                .get_record("source_deferral", &deferral_id)
                .ok_or_else(|| {
                    CoreError::Validation(format!("source deferral '{deferral_id}' does not exist"))
                })?
                .clone();
            let mut updated = existing
                .as_object()
                .cloned()
                .ok_or_else(|| CoreError::Validation("invalid stored source_deferral".into()))?;
            if updated.get("status").and_then(Value::as_str) != Some("active") {
                return Err(CoreError::Validation(format!(
                    "source deferral '{deferral_id}' is not active"
                )));
            }
            if updated.get("profile").and_then(Value::as_str) != Some(profile.as_str())
                || updated.get("version_id").and_then(Value::as_str) != Some(version_id.as_str())
            {
                return Err(CoreError::Validation(format!(
                    "source deferral '{deferral_id}' profile or version_id mismatch"
                )));
            }
            updated.insert("status".into(), Value::String("resumed".into()));
            updated.insert("resumed_by".into(), Value::String(id.clone()));
            updated.insert("resume_reason".into(), Value::String(reason.clone()));
            let updated_val = Value::Object(updated);
            tx.put_record("source_deferral", &deferral_id, updated_val.clone())?;
            Ok(updated_val)
        },
    )
}

pub fn put_named_record(
    workspace: &Path,
    operation: &str,
    kind: &str,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_object(&payload, &format!("{kind} payload"))?;
    let id = require_non_empty_str(obj, "id")?.to_string();
    let store = ResearchStore::open(workspace, false)?;
    store.mutate(
        operation,
        payload.clone(),
        expected_revision,
        request_id,
        |tx| {
            tx.put_record(kind, &id, payload.clone())?;
            Ok(payload)
        },
    )
}

const MAX_GATE_OVERRIDE_INSTRUCTION_BYTES: usize = 64 * 1024;
const MAX_MANUSCRIPT_REVIEW_ARTIFACT_BYTES: usize = 16 * 1024 * 1024;
const GATE_OVERRIDE_ALLOWED_PREFIX_STR: &str = "context/";
const GATE_OVERRIDE_PROVENANCE_SOURCE_STR: &str = "reported_by_agent";
const GATE_OVERRIDE_RESERVED_FIELDS: &[&str] = &[
    "provenance",
    "recorded_revision",
    "instruction_artifact",
    "instruction_sha256",
];
const CALLER_REVIEW_RESERVED_FIELDS: &[&str] = &[
    "independence_standing",
    "independent_route",
    "isolation_assurance_tier",
    "isolation_tier",
    "standing",
    "provenance",
    "origin",
    "verified",
    "attested",
    "attestation_mode",
    "cross_family_attested",
    "artifact_size",
    "isolated_subagent_verified",
    "verified_by_harness",
    "attestation_invocation_id",
];

fn validate_gate_override_transition(obj: &Map<String, Value>) -> CoreResult<Option<Value>> {
    match obj.get("transition") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(raw)) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(CoreError::Validation(
                    "gate_override_transition: 'transition' must not be empty".into(),
                ));
            }
            Ok(Some(Value::String(trimmed.to_string())))
        }
        Some(Value::Object(map)) => {
            let from = require_non_empty_str(map, "from").map_err(|_| {
                CoreError::Validation(
                    "gate_override_transition: 'transition.from' must be a non-empty string".into(),
                )
            })?;
            let to = require_non_empty_str(map, "to").map_err(|_| {
                CoreError::Validation(
                    "gate_override_transition: 'transition.to' must be a non-empty string".into(),
                )
            })?;
            for key in map.keys() {
                if key != "from" && key != "to" {
                    return Err(CoreError::Validation(format!(
                        "gate_override_transition: unsupported field 'transition.{key}'"
                    )));
                }
            }
            Ok(Some(json!({ "from": from, "to": to })))
        }
        Some(_) => Err(CoreError::Validation(
            "gate_override_transition: 'transition' must be a '{from, to}' object or non-empty string"
                .into(),
        )),
    }
}

fn validate_gate_override_public_action(obj: &Map<String, Value>) -> CoreResult<Option<String>> {
    let Some(raw) = parse_optional_non_empty_str(obj, "public_action")? else {
        return Ok(None);
    };
    if raw.contains('\n') || raw.contains('\r') {
        return Err(CoreError::Validation(
            "gate_override_invalid: 'public_action' must be on a single line".into(),
        ));
    }
    let Some((method, path)) = raw.split_once(' ') else {
        return Err(CoreError::Validation(
            "gate_override_invalid: 'public_action' must use '<METHOD> /<path>' syntax".into(),
        ));
    };
    if !matches!(method, "POST" | "PUT" | "PATCH" | "DELETE")
        || !path.starts_with('/')
        || path.contains(' ')
    {
        return Err(CoreError::Validation(format!(
            "gate_override_invalid: invalid public_action '{raw}' (expected 'POST|PUT|PATCH|DELETE /path')"
        )));
    }
    Ok(Some(raw))
}

fn derive_caller_review_standing(
    workspace: &Path,
    obj: &Map<String, Value>,
    rec: &mut Map<String, Value>,
    record_label: &str,
) -> CoreResult<()> {
    for reserved in CALLER_REVIEW_RESERVED_FIELDS {
        if obj.get(*reserved).is_some_and(|v| !v.is_null()) {
            return Err(CoreError::Validation(format!(
                "{record_label}_reserved_field: field '{reserved}' is derived by the harness and must not be supplied"
            )));
        }
    }
    for nested_key in ["assessor", "reviewer", "review", "provenance"] {
        if let Some(nested) = obj.get(nested_key).and_then(Value::as_object) {
            for reserved in CALLER_REVIEW_RESERVED_FIELDS {
                // `assessor.provenance` is a documented CAS ArtifactRef in `scoped-review`; inspect its fields instead.
                if nested_key == "assessor" && *reserved == "provenance" {
                    if let Some(prov_obj) = nested.get("provenance").and_then(Value::as_object) {
                        for inner in CALLER_REVIEW_RESERVED_FIELDS {
                            if prov_obj.get(*inner).is_some_and(|v| !v.is_null()) {
                                return Err(CoreError::Validation(format!(
                                    "{record_label}_reserved_field: nested field 'assessor.provenance.{inner}' is derived by the harness and must not be supplied"
                                )));
                            }
                        }
                    }
                    continue;
                }
                if nested.get(*reserved).is_some_and(|v| !v.is_null()) {
                    return Err(CoreError::Validation(format!(
                        "{record_label}_reserved_field: nested field '{nested_key}.{reserved}' is derived by the harness and must not be supplied"
                    )));
                }
            }
        }
    }
    let independence = match parse_optional_non_empty_str(obj, "performer_independence")? {
        Some(raw) => {
            let parsed: PerformerIndependence = serde_json::from_value(Value::String(raw.clone()))
                .map_err(|_| {
                    CoreError::Validation(format!(
                        "invalid performer_independence '{raw}' (expected one of: independent_route, isolated_same_family, session_only)"
                    ))
                })?;
            Some(parsed)
        }
        None => None,
    };

    match independence {
        Some(PerformerIndependence::IndependentRoute) => {
            return Err(CoreError::Validation(format!(
                "{record_label}_independence_unverified: independent_route cannot be claimed in caller input; run an instrumented blind review assignment"
            )));
        }
        Some(PerformerIndependence::IsolatedSameFamily) => {
            let raw_path = require_non_empty_str(obj, "artifact_path")?;
            let expected_sha = require_non_empty_str(obj, "artifact_sha256")?.to_ascii_lowercase();
            if !is_valid_sha256_hex(&expected_sha) {
                return Err(CoreError::Validation(format!(
                    "invalid artifact_sha256 '{expected_sha}' (expected 64 lowercase hex characters)"
                )));
            }
            let (norm_path, bytes) = read_confined_workspace_file(
                workspace,
                raw_path,
                None,
                MAX_MANUSCRIPT_REVIEW_ARTIFACT_BYTES,
                "artifact_path",
            )?;
            let actual_sha = compute_sha256_hex(&bytes);
            if actual_sha != expected_sha {
                return Err(CoreError::Validation(format!(
                    "{record_label}_artifact_mismatch: '{norm_path}' SHA-256 is '{actual_sha}', expected '{expected_sha}'"
                )));
            }
            rec.insert("artifact_path".into(), Value::String(norm_path));
            rec.insert("artifact_sha256".into(), Value::String(actual_sha));
            rec.insert("artifact_size".into(), json!(bytes.len() as u64));
            rec.insert(
                "performer_independence".into(),
                Value::String(PerformerIndependence::IsolatedSameFamily.as_str().into()),
            );
            rec.insert(
                "independence_standing".into(),
                Value::String(IndependenceStanding::SingleFamilyDegraded.as_str().into()),
            );
            rec.insert(
                "provenance".into(),
                Value::String("operator_reported_isolated_subagent".into()),
            );
        }
        Some(PerformerIndependence::SessionOnly) => {
            rec.insert(
                "performer_independence".into(),
                Value::String(PerformerIndependence::SessionOnly.as_str().into()),
            );
            rec.insert(
                "independence_standing".into(),
                Value::String(IndependenceStanding::Bypassed.as_str().into()),
            );
            rec.insert("provenance".into(), Value::String("caller_supplied".into()));
        }
        None => {
            rec.insert(
                "independence_standing".into(),
                Value::String(IndependenceStanding::UnknownIsolation.as_str().into()),
            );
            rec.insert("provenance".into(), Value::String("caller_supplied".into()));
        }
    }
    Ok(())
}

fn is_valid_sha256_hex(raw: &str) -> bool {
    raw.len() == 64 && raw.bytes().all(|b| b.is_ascii_hexdigit())
}

fn read_confined_workspace_file(
    workspace: &Path,
    raw_rel: &str,
    allowed_prefix: Option<&str>,
    max_bytes: usize,
    field_name: &str,
) -> CoreResult<(String, Vec<u8>)> {
    let trimmed = raw_rel.trim();
    if trimmed.is_empty()
        || trimmed.contains('\0')
        || trimmed.contains('\\')
        || Path::new(trimmed).is_absolute()
    {
        return Err(CoreError::Validation(format!(
            "invalid_{field_name}_path: '{field_name}' must be a workspace-relative POSIX path"
        )));
    }
    let mut parts: Vec<String> = Vec::new();
    for comp in Path::new(trimmed).components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => {
                let text = seg.to_str().ok_or_else(|| {
                    CoreError::Validation(format!(
                        "invalid_{field_name}_path: non-UTF-8 segment in '{trimmed}'"
                    ))
                })?;
                parts.push(text.to_string());
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(CoreError::Validation(format!(
                    "invalid_{field_name}_path: '{trimmed}' escapes workspace"
                )));
            }
        }
    }
    if parts.is_empty() {
        return Err(CoreError::Validation(format!(
            "invalid_{field_name}_path: '{trimmed}' must identify a regular file"
        )));
    }
    let normalized = parts.join("/");
    if let Some(prefix) = allowed_prefix
        && !normalized.starts_with(prefix)
    {
        return Err(CoreError::Validation(format!(
            "invalid_{field_name}_path: '{normalized}' must reside under '{prefix}'"
        )));
    }

    crate::store::reject_sealed_workspace_path_with_base(
        workspace,
        workspace,
        Path::new(&normalized),
        field_name,
    )?;

    let mut cur = workspace.to_path_buf();
    for seg in &parts {
        cur.push(seg);
        let meta = fs::symlink_metadata(&cur).map_err(|_| {
            CoreError::Validation(format!(
                "missing_{field_name}_file: '{normalized}' does not exist in workspace"
            ))
        })?;
        if meta.file_type().is_symlink() {
            return Err(CoreError::Validation(format!(
                "symlink_{field_name}_forbidden: refusing symlink in '{normalized}'"
            )));
        }
    }
    let meta = fs::symlink_metadata(&cur).map_err(|e| CoreError::format_io(&cur, e))?;
    if !meta.is_file() {
        return Err(CoreError::Validation(format!(
            "invalid_{field_name}_file: '{normalized}' must be a regular file"
        )));
    }
    if meta.len() > max_bytes as u64 {
        return Err(CoreError::Validation(format!(
            "{field_name}_too_large: '{normalized}' exceeds {max_bytes}-byte limit"
        )));
    }
    let bytes = read_regular_file(&cur)?;
    if bytes.len() > max_bytes {
        return Err(CoreError::Validation(format!(
            "{field_name}_too_large: '{normalized}' exceeds {max_bytes}-byte limit"
        )));
    }
    Ok((normalized, bytes))
}

fn parse_optional_non_empty_str(
    obj: &Map<String, Value>,
    field: &str,
) -> CoreResult<Option<String>> {
    match obj.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(raw)) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(CoreError::Validation(format!(
                    "field '{field}' must be a non-empty string when provided"
                )));
            }
            Ok(Some(trimmed.to_string()))
        }
        Some(_) => Err(CoreError::Validation(format!(
            "field '{field}' must be a string"
        ))),
    }
}

fn require_non_empty_object_array<'a>(
    obj: &'a Map<String, Value>,
    field: &str,
) -> CoreResult<&'a [Value]> {
    let arr = obj
        .get(field)
        .and_then(Value::as_array)
        .filter(|items| !items.is_empty())
        .ok_or_else(|| {
            CoreError::Validation(format!("field '{field}' must be a non-empty array"))
        })?;
    for (idx, item) in arr.iter().enumerate() {
        if !item.is_object() {
            return Err(CoreError::Validation(format!(
                "{field}[{idx}] must be a JSON object"
            )));
        }
    }
    Ok(arr.as_slice())
}

fn extract_gate_override_core(rec: &Value) -> Value {
    json!({
        "id": rec.get("id").cloned().unwrap_or(Value::Null),
        "gate": rec.get("gate").cloned().unwrap_or(Value::Null),
        "instruction": rec.get("instruction").cloned().unwrap_or(Value::Null),
        "instruction_sha256": rec.get("instruction_sha256").cloned().unwrap_or(Value::Null),
        "reason": rec.get("reason").cloned().unwrap_or(Value::Null),
        "stop_code": rec.get("stop_code").cloned().unwrap_or(Value::Null),
        "transition": rec.get("transition").cloned().unwrap_or(Value::Null),
        "public_action": rec.get("public_action").cloned().unwrap_or(Value::Null),
    })
}

pub fn record_local_artifact(
    workspace: &Path,
    id: &str,
    file_path: &Path,
    media_type: &str,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    record_local_artifact_with_options(
        workspace,
        id,
        file_path,
        media_type,
        expected_revision,
        request_id,
        false,
    )
}

pub fn record_local_artifact_with_options(
    workspace: &Path,
    id: &str,
    file_path: &Path,
    media_type: &str,
    expected_revision: u64,
    request_id: &str,
    is_check_only: bool,
) -> CoreResult<Value> {
    let trimmed_id = id.trim();
    if trimmed_id.is_empty() {
        return Err(CoreError::Usage("artifact id must not be empty".into()));
    }
    let trimmed_media = media_type.trim();
    if trimmed_media.is_empty() {
        return Err(CoreError::Usage("media_type must not be empty".into()));
    }
    let store = ResearchStore::open(workspace, false)?;
    let cwd = std::env::current_dir().map_err(|e| CoreError::format_io(Path::new("."), e))?;
    let (resolved_file, bytes) =
        crate::store::read_non_sealed_regular_file(workspace, &cwd, file_path, "local artifact")?;
    let source_name = resolved_file
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("artifact")
        .to_string();

    if is_check_only {
        let snap = store.load_snapshot()?;
        if snap.revision != expected_revision {
            return Err(CoreError::Validation(format!(
                "revision_mismatch: expected {expected_revision}, actual {}",
                snap.revision
            )));
        }
        let sha256 = compute_sha256_hex(&bytes);
        let preview_ref = ArtifactRef {
            path: format!("research/sources/objects/{sha256}"),
            sha256,
            size: bytes.len() as u64,
            media_type: trimmed_media.to_string(),
        };
        let record = json!({
            "id": trimmed_id,
            "source_name": source_name,
            "media_type": trimmed_media,
            "artifact": preview_ref,
        });
        return Ok(json!({
            "valid": true,
            "check_only": true,
            "operation": "research artifact",
            "revision": snap.revision,
            "preview": record,
        }));
    }

    let artifacts = store.build_artifact_store();
    let aref = artifacts.put_bytes(&bytes, trimmed_media)?;
    let record = json!({
        "id": trimmed_id,
        "source_name": source_name,
        "media_type": trimmed_media,
        "artifact": aref,
    });
    store.mutate(
        "artifact.record",
        record.clone(),
        expected_revision,
        request_id,
        |tx| {
            tx.put_record("local_artifact", trimmed_id, record.clone())?;
            Ok(record)
        },
    )
}

pub fn record_gate_override(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
    is_check_only: bool,
) -> CoreResult<Value> {
    let store = ResearchStore::open(workspace, false)?;
    // Check committed request receipt BEFORE reopening context/ files on retry (P2-1).
    if !is_check_only
        && let Some(receipt) =
            store.read_committed_request_checked(request_id, "research.gate_override", &payload)?
    {
        return Ok(receipt);
    }
    let obj = require_object(&payload, "gate_override payload")?;
    for reserved in GATE_OVERRIDE_RESERVED_FIELDS {
        if obj.get(*reserved).is_some_and(|v| !v.is_null()) {
            return Err(CoreError::Validation(format!(
                "gate_override_reserved_field: field '{reserved}' is derived by the harness and must not be supplied"
            )));
        }
    }
    for key in obj.keys() {
        if !matches!(
            key.as_str(),
            "id" | "gate" | "instruction" | "reason" | "stop_code" | "transition" | "public_action"
        ) {
            return Err(CoreError::Validation(format!(
                "gate_override_invalid: unsupported field '{key}'"
            )));
        }
    }
    let id = require_non_empty_str(obj, "id")?.to_string();
    let gate = require_enum_str(obj, "gate", RESEARCH_GATES)?.to_string();
    let raw_instruction = require_non_empty_str(obj, "instruction")?;
    let reason = require_non_empty_str(obj, "reason")?.to_string();
    let stop_code = parse_optional_non_empty_str(obj, "stop_code")?;
    let transition = validate_gate_override_transition(obj)?;
    let public_action = validate_gate_override_public_action(obj)?;

    let (instruction_rel, instruction_bytes) = read_confined_workspace_file(
        workspace,
        raw_instruction,
        Some(GATE_OVERRIDE_ALLOWED_PREFIX_STR),
        MAX_GATE_OVERRIDE_INSTRUCTION_BYTES,
        "instruction",
    )?;
    let instruction_text = std::str::from_utf8(&instruction_bytes).map_err(|e| {
        CoreError::Validation(format!(
            "invalid_instruction_utf8: '{instruction_rel}' is not valid UTF-8: {e}"
        ))
    })?;
    if instruction_text.trim().is_empty() {
        return Err(CoreError::Validation(format!(
            "empty_instruction_file: '{instruction_rel}' must contain non-whitespace text"
        )));
    }
    let instruction_sha256 = compute_sha256_hex(&instruction_bytes);

    let build_record = |aref: ArtifactRef, recorded_revision: u64| {
        let mut rec = Map::new();
        rec.insert("id".into(), Value::String(id.clone()));
        rec.insert("gate".into(), Value::String(gate.clone()));
        rec.insert("instruction".into(), Value::String(instruction_rel.clone()));
        rec.insert(
            "instruction_sha256".into(),
            Value::String(instruction_sha256.clone()),
        );
        rec.insert(
            "instruction_artifact".into(),
            json!({
                "path": aref.path,
                "sha256": aref.sha256,
                "size": aref.size,
                "media_type": aref.media_type,
            }),
        );
        rec.insert("reason".into(), Value::String(reason.clone()));
        if let Some(ref val) = stop_code {
            rec.insert("stop_code".into(), Value::String(val.clone()));
        }
        if let Some(ref val) = transition {
            rec.insert("transition".into(), val.clone());
        }
        if let Some(ref val) = public_action {
            rec.insert("public_action".into(), Value::String(val.clone()));
        }
        rec.insert(
            "provenance".into(),
            json!({ "source": GATE_OVERRIDE_PROVENANCE_SOURCE_STR }),
        );
        rec.insert("recorded_revision".into(), json!(recorded_revision));
        Value::Object(rec)
    };

    let snap = store.load_snapshot()?;
    let preview_ref = ArtifactRef {
        path: format!("research/sources/objects/{instruction_sha256}"),
        sha256: instruction_sha256.clone(),
        size: instruction_bytes.len() as u64,
        media_type: "text/plain".into(),
    };
    let candidate_preview = build_record(preview_ref, snap.revision.saturating_add(1));

    if let Some(existing) = snap.get_record("gate_override", &id)
        && extract_gate_override_core(existing) != extract_gate_override_core(&candidate_preview)
    {
        return Err(CoreError::Validation(format!(
            "gate_override_conflict: gate_override '{id}' already exists with different fields"
        )));
    }

    if is_check_only {
        if !request_id.starts_with("__check") {
            let _ = store.read_committed_request_checked(
                request_id,
                "research.gate_override",
                &payload,
            )?;
        }
        if snap.revision != expected_revision {
            return Err(CoreError::Validation(format!(
                "revision_mismatch: expected {expected_revision}, actual {}",
                snap.revision
            )));
        }
        return Ok(json!({
            "valid": true,
            "check_only": true,
            "operation": "research gate-override",
            "revision": snap.revision,
            "preview": candidate_preview,
        }));
    }

    let stored_ref = store
        .build_artifact_store()
        .put_bytes(&instruction_bytes, "text/plain")?;
    let stored = build_record(stored_ref, expected_revision.saturating_add(1));
    let expected_core = extract_gate_override_core(&stored);
    store.mutate(
        "research.gate_override",
        payload,
        expected_revision,
        request_id,
        |tx| {
            if let Some(existing) = tx.get_record("gate_override", &id) {
                if extract_gate_override_core(existing) != expected_core {
                    return Err(CoreError::Validation(format!(
                        "gate_override_conflict: gate_override '{id}' already exists with different fields"
                    )));
                }
                // Preserve original immutable record and recorded_revision on identical resubmission (P2-1).
                return Ok(existing.clone());
            }
            tx.put_record("gate_override", &id, stored.clone())?;
            Ok(stored)
        },
    )
}

pub fn record_gate_auto_pass(
    workspace: &Path,
    payload: Value,
    _expected_revision: u64,
    _request_id: &str,
) -> CoreResult<Value> {
    let _store = ResearchStore::open(workspace, false)?;
    let obj = require_object(&payload, "gate_auto_pass payload")?;
    let stop_id = require_non_empty_str(obj, "stop_id")?;
    Err(CoreError::Validation(format!(
        "gate_auto_pass_untrusted: stop_id '{stop_id}' cannot automatically pass a gate from caller input; automatic pass requires a harness-committed review_series_stop record"
    )))
}

pub fn record_study_intent(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_object(&payload, "intent payload")?;
    let _id = require_non_empty_str(obj, "id")?;
    let _full_objective = require_non_empty_str(obj, "full_objective")?;
    if obj.get("authors").is_some_and(|v| !v.is_null()) {
        let _ = require_string_array(obj, "authors")?;
    }
    if obj.get("deliverables").is_some_and(|v| !v.is_null()) {
        let _ = require_string_array(obj, "deliverables")?;
    }
    if let Some(objective) = obj.get("objective").filter(|v| !v.is_null()) {
        let _ = require_object(objective, "intent.objective")?;
    }
    put_named_record(
        workspace,
        "research.intent",
        "intent",
        payload,
        expected_revision,
        request_id,
    )
}

pub fn record_study_target(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_object(&payload, "target payload")?;
    let target_val = obj
        .get("target")
        .ok_or_else(|| CoreError::Validation("missing required object field 'target'".into()))?;
    let target = require_object(target_val, "target")?;
    let _kind = require_non_empty_str(target, "kind")?;
    let _target_id = require_non_empty_str(target, "id")?;
    let _statement = require_non_empty_str(target, "statement")?;
    let _reason = require_non_empty_str(obj, "reason")?;

    let store = ResearchStore::open(workspace, false)?;
    store.mutate(
        "research.target",
        payload.clone(),
        expected_revision,
        request_id,
        |tx| {
            tx.put_record("study_target", "active", payload.clone())?;
            Ok(payload)
        },
    )
}

pub fn record_grand_challenge(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_object(&payload, "grand_challenge payload")?;
    let _id = require_non_empty_str(obj, "id")?;
    let _reason = require_non_empty_str(obj, "reason")?;
    let challenges = require_non_empty_object_array(obj, "challenges")?;
    for (idx, item) in challenges.iter().enumerate() {
        let item_obj = require_object(item, &format!("challenges[{idx}]"))?;
        let _cid = require_non_empty_str(item_obj, "id")?;
        let _stmt = require_non_empty_str(item_obj, "statement")?;
    }
    put_named_record(
        workspace,
        "research.grand_challenge",
        "grand_challenge",
        payload,
        expected_revision,
        request_id,
    )
}

pub fn record_standards(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_object(&payload, "standards payload")?;
    let _id = require_non_empty_str(obj, "id")?;
    let _profile = require_non_empty_str(obj, "profile")?;
    let _scope = require_non_empty_str(obj, "scope")?;
    let _field = require_non_empty_str(obj, "field")?;
    put_named_record(
        workspace,
        "research.standards",
        "standards",
        payload,
        expected_revision,
        request_id,
    )
}

pub fn record_rationale(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_object(&payload, "rationale payload")?;
    let _id = require_non_empty_str(obj, "id")?;
    let _profile = require_non_empty_str(obj, "profile")?;
    let _scope = require_non_empty_str(obj, "scope")?;
    let has_content = ["and", "but", "therefore", "summary"]
        .iter()
        .any(|key| obj.get(*key).is_some_and(|v| !v.is_null()));
    if !has_content {
        return Err(CoreError::Validation(
            "rationale payload must include at least one of 'and', 'but', 'therefore', or 'summary'"
                .into(),
        ));
    }
    put_named_record(
        workspace,
        "research.rationale",
        "rationale",
        payload,
        expected_revision,
        request_id,
    )
}

pub fn record_innovation(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_object(&payload, "innovation payload")?;
    let _id = require_non_empty_str(obj, "id")?;
    let _profile = require_non_empty_str(obj, "profile")?;
    let _scope = require_non_empty_str(obj, "scope")?;
    let cases = require_non_empty_object_array(obj, "cases")?;
    for (idx, item) in cases.iter().enumerate() {
        let item_obj = require_object(item, &format!("cases[{idx}]"))?;
        let _cid = require_non_empty_str(item_obj, "id")?;
    }
    put_named_record(
        workspace,
        "research.innovation",
        "innovation",
        payload,
        expected_revision,
        request_id,
    )
}

pub fn record_context(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_object(&payload, "context payload")?;
    let _id = require_non_empty_str(obj, "id")?;
    let _profile = require_non_empty_str(obj, "profile")?;
    let _scope = require_non_empty_str(obj, "scope")?;
    if let Some(current) = obj.get("current").filter(|v| !v.is_null())
        && !current.is_array()
    {
        return Err(CoreError::Validation(
            "field 'current' must be an array".into(),
        ));
    }
    put_named_record(
        workspace,
        "research.context",
        "context",
        payload,
        expected_revision,
        request_id,
    )
}

pub fn record_depth_plan(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_object(&payload, "depth payload")?;
    let _id = require_non_empty_str(obj, "id")?;
    let _reason = require_non_empty_str(obj, "reason")?;
    let values = obj
        .get("values")
        .and_then(Value::as_object)
        .filter(|m| !m.is_empty())
        .ok_or_else(|| {
            CoreError::Validation("field 'values' must be a non-empty JSON object".into())
        })?;
    let _ = values;
    put_named_record(
        workspace,
        "research.depth",
        "depth_plan",
        payload,
        expected_revision,
        request_id,
    )
}

pub fn record_strategy_dossier(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_object(&payload, "strategy payload")?;
    let _id = require_non_empty_str(obj, "id")?;
    let _intent_id = require_non_empty_str(obj, "intent_id")?;
    let _phase = require_non_empty_str(obj, "phase")?;
    match obj.get("objective") {
        Some(Value::String(s)) if !s.trim().is_empty() => {}
        Some(Value::Object(map)) => {
            let _stmt = require_non_empty_str(map, "statement")?;
        }
        _ => {
            return Err(CoreError::Validation(
                "field 'objective' must be a non-empty string or an object with 'statement'".into(),
            ));
        }
    }
    if let Some(candidates) = obj.get("candidates").filter(|v| !v.is_null())
        && !candidates.is_array()
    {
        return Err(CoreError::Validation(
            "field 'candidates' must be an array".into(),
        ));
    }
    put_named_record(
        workspace,
        "research.strategy",
        "strategy_dossier",
        payload,
        expected_revision,
        request_id,
    )
}

pub fn record_work_item(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_object(&payload, "work_item payload")?;
    let _id = require_non_empty_str(obj, "id")?;
    let _item_id = require_non_empty_str(obj, "item_id")?;
    let _intent_id = require_non_empty_str(obj, "intent_id")?;
    let _disposition = require_non_empty_str(obj, "disposition")?;
    let _reason = require_non_empty_str(obj, "reason")?;
    put_named_record(
        workspace,
        "research.work_item",
        "work_item",
        payload,
        expected_revision,
        request_id,
    )
}

pub fn record_research_lead(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_object(&payload, "research_lead payload")?;
    let _id = require_non_empty_str(obj, "id")?;
    let _intent_id = require_non_empty_str(obj, "intent_id")?;
    let _origin = require_non_empty_str(obj, "origin")?;
    let _discrepancy = require_non_empty_str(obj, "discrepancy")?;
    let _disposition = require_non_empty_str(obj, "disposition")?;
    let _reason = require_non_empty_str(obj, "reason")?;
    put_named_record(
        workspace,
        "research.lead",
        "research_lead",
        payload,
        expected_revision,
        request_id,
    )
}

pub fn record_research_decision(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_object(&payload, "research_decision payload")?;
    let _id = require_non_empty_str(obj, "id")?;
    let _dossier_id = require_non_empty_str(obj, "dossier_id")?;
    let _phase = require_non_empty_str(obj, "phase")?;
    let _action = require_non_empty_str(obj, "action")?;
    let _reason = require_non_empty_str(obj, "reason")?;
    put_named_record(
        workspace,
        "research.decision",
        "workspace_decision",
        payload,
        expected_revision,
        request_id,
    )
}

pub fn record_source_impact(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_object(&payload, "source_impact payload")?;
    let _id = require_non_empty_str(obj, "id")?;
    let _decision_id = require_non_empty_str(obj, "decision_id")?;
    let impact_val = obj
        .get("source_impact")
        .ok_or_else(|| CoreError::Validation("missing required object 'source_impact'".into()))?;
    let _ = require_object(impact_val, "source_impact")?;
    put_named_record(
        workspace,
        "research.source_impact",
        "source_impact",
        payload,
        expected_revision,
        request_id,
    )
}

pub fn record_execution_result(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_object(&payload, "result payload")?;
    let id = require_non_empty_str(obj, "id")?.to_string();
    let _cycle_id = require_non_empty_str(obj, "cycle_id")?;
    let origin_val = obj
        .get("origin")
        .ok_or_else(|| CoreError::Validation("missing required object 'origin'".into()))?;
    let origin = require_object(origin_val, "origin")?;
    let origin_kind = require_non_empty_str(origin, "kind")?;
    if origin_kind != "imported" {
        return Err(CoreError::Validation(format!(
            "result_origin_forbidden: external `research result` only accepts origin.kind 'imported' (got '{origin_kind}'); use `lab run` for admitted executions"
        )));
    }
    let mut rec = obj.clone();
    rec.insert("provenance".into(), Value::String("imported_result".into()));
    let stored = Value::Object(rec);
    let store = ResearchStore::open(workspace, false)?;
    store.mutate(
        "research.result",
        payload,
        expected_revision,
        request_id,
        |tx| {
            tx.put_record("execution_result", &id, stored.clone())?;
            Ok(stored)
        },
    )
}

pub fn record_cycle_assessment(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_object(&payload, "assess payload")?.clone();
    let id = require_non_empty_str(&obj, "id")?.to_string();
    let cycle_id = require_non_empty_str(&obj, "cycle_id")?.to_string();
    let has_disposition = obj
        .get("disposition")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    let has_result = obj.get("result").is_some_and(Value::is_object);
    let has_findings = obj
        .get("findings")
        .and_then(Value::as_array)
        .is_some_and(|arr| !arr.is_empty());
    if !has_disposition && !has_result && !has_findings {
        return Err(CoreError::Validation(
            "assess payload must include 'disposition', 'result', or non-empty 'findings'".into(),
        ));
    }
    let store = ResearchStore::open(workspace, false)?;
    let artifacts = store.build_artifact_store();
    store.mutate(
        "research.assess",
        payload.clone(),
        expected_revision,
        request_id,
        |tx| {
            if let Some(vc_val) = obj.get("validity_checks").filter(|v| !v.is_null()) {
                match vc_val {
                    Value::Bool(true) => {
                        return Err(CoreError::Validation(
                            "validity_evidence_missing: boolean validity_checks=true cannot establish passed validation; cite completed validation outputs (check_ids: [\"validity_checks\"])".into(),
                        ));
                    }
                    Value::Bool(false) => {}
                    Value::Array(checks) => {
                        let declared_exec_ids = collect_declared_execution_ids(&obj);
                        let plans = tx.list_kind("cycle_plan");
                        let admissions = tx.list_kind("execution_admission");
                        let plan_ctx = AssessmentPlanContext {
                            plans: &plans,
                            admissions: &admissions,
                            events: tx.events(),
                            artifacts: &artifacts,
                        };
                        let mut missing_ids: Vec<String> = Vec::new();
                        for (idx, chk) in checks.iter().enumerate() {
                            if let Some(chk_obj) = chk.as_object()
                                && is_validity_check_claiming_passed(chk_obj)
                                && !is_positive_validity_check_object_with_lookup(
                                    chk_obj,
                                    &cycle_id,
                                    &declared_exec_ids,
                                    &plan_ctx,
                                    &mut |kind, key| tx.get_record(kind, key),
                                )
                            {
                                missing_ids.push(resolve_validity_check_label(chk_obj, idx));
                            }
                        }
                        if !missing_ids.is_empty() {
                            let encoded = serde_json::to_string(&missing_ids)
                                .unwrap_or_else(|_| format!("{missing_ids:?}"));
                            return Err(CoreError::Validation(format!(
                                "validity_evidence_missing: passed validity checks lack verified validation output evidence (check_ids: {encoded})"
                            )));
                        }
                    }
                    Value::Object(chk_obj) => {
                        if is_validity_check_claiming_passed(chk_obj) {
                            let declared_exec_ids = collect_declared_execution_ids(&obj);
                            let plans = tx.list_kind("cycle_plan");
                            let admissions = tx.list_kind("execution_admission");
                            let plan_ctx = AssessmentPlanContext {
                                plans: &plans,
                                admissions: &admissions,
                                events: tx.events(),
                                artifacts: &artifacts,
                            };
                            if !is_positive_validity_check_object_with_lookup(
                                chk_obj,
                                &cycle_id,
                                &declared_exec_ids,
                                &plan_ctx,
                                &mut |kind, key| tx.get_record(kind, key),
                            ) {
                                let label = resolve_validity_check_label(chk_obj, 0);
                                let encoded = serde_json::to_string(&vec![label])
                                    .unwrap_or_else(|_| "[\"validity_checks\"]".into());
                                return Err(CoreError::Validation(format!(
                                    "validity_evidence_missing: passed validity check lacks verified validation output evidence (check_ids: {encoded})"
                                )));
                            }
                        }
                    }
                    _ => {
                        return Err(CoreError::Validation(
                            "validity_evidence_missing: validity_checks must be an array of check objects, a check object, or false (check_ids: [\"validity_checks\"])".into(),
                        ));
                    }
                }
            }
            tx.put_record("cycle_assessment", &id, payload.clone())?;
            Ok(payload)
        },
    )
}

pub fn record_manuscript(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_object(&payload, "manuscript payload")?;
    let _id = require_non_empty_str(obj, "id")?;
    let files = obj
        .get("files")
        .and_then(Value::as_object)
        .filter(|m| !m.is_empty())
        .ok_or_else(|| {
            CoreError::Validation("field 'files' must be a non-empty JSON object".into())
        })?;
    let _ = files;
    put_named_record(
        workspace,
        "research.manuscript",
        "manuscript",
        payload,
        expected_revision,
        request_id,
    )
}

pub fn record_manuscript_review(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
    is_check_only: bool,
) -> CoreResult<Value> {
    let obj = require_object(&payload, "manuscript_review payload")?;
    let id = require_non_empty_str(obj, "id")?.to_string();
    let has_target = parse_optional_non_empty_str(obj, "manuscript_id")?.is_some()
        || parse_optional_non_empty_str(obj, "bundle_digest")?.is_some();
    if !has_target {
        return Err(CoreError::Validation(
            "manuscript_review payload requires 'manuscript_id' or 'bundle_digest'".into(),
        ));
    }
    let has_reviewer = parse_optional_non_empty_str(obj, "reviewer_id")?.is_some()
        || obj
            .get("assessor")
            .and_then(Value::as_object)
            .and_then(|a| a.get("id"))
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
    if !has_reviewer {
        return Err(CoreError::Validation(
            "manuscript_review payload requires 'reviewer_id' or 'assessor.id'".into(),
        ));
    }
    let has_outcome = parse_optional_non_empty_str(obj, "verdict")?.is_some()
        || obj.get("review").is_some_and(Value::is_object);
    if !has_outcome {
        return Err(CoreError::Validation(
            "manuscript_review payload requires 'verdict' or a 'review' artifact object".into(),
        ));
    }

    let mut rec = obj.clone();
    derive_caller_review_standing(workspace, obj, &mut rec, "manuscript_review")?;

    let stored = Value::Object(rec);
    let store = ResearchStore::open(workspace, false)?;
    if is_check_only {
        if !request_id.starts_with("__check") {
            let _ = store.read_committed_request_checked(
                request_id,
                "research.manuscript_review",
                &payload,
            )?;
        }
        let snap = store.load_snapshot()?;
        if snap.revision != expected_revision {
            return Err(CoreError::Validation(format!(
                "revision_mismatch: expected {expected_revision}, actual {}",
                snap.revision
            )));
        }
        return Ok(json!({
            "valid": true,
            "check_only": true,
            "operation": "research manuscript-review",
            "revision": snap.revision,
            "preview": stored,
        }));
    }

    store.mutate(
        "research.manuscript_review",
        payload,
        expected_revision,
        request_id,
        |tx| {
            tx.put_record("manuscript_review", &id, stored.clone())?;
            Ok(stored)
        },
    )
}

pub fn record_manuscript_prediction(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_object(&payload, "manuscript_prediction payload")?;
    let _id = require_non_empty_str(obj, "id")?;
    let has_target = parse_optional_non_empty_str(obj, "manuscript_id")?.is_some()
        || parse_optional_non_empty_str(obj, "bundle_digest")?.is_some();
    if !has_target {
        return Err(CoreError::Validation(
            "manuscript_prediction payload requires 'manuscript_id' or 'bundle_digest'".into(),
        ));
    }
    let has_prediction = obj.get("prediction").is_some_and(Value::is_object)
        || obj
            .get("predictions")
            .and_then(Value::as_array)
            .is_some_and(|arr| !arr.is_empty());
    if !has_prediction {
        return Err(CoreError::Validation(
            "manuscript_prediction payload requires 'prediction' object or non-empty 'predictions' array"
                .into(),
        ));
    }
    put_named_record(
        workspace,
        "research.manuscript_prediction",
        "manuscript_prediction",
        payload,
        expected_revision,
        request_id,
    )
}

pub fn record_contribution_analysis(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_object(&payload, "contribution_analysis payload")?;
    let _id = require_non_empty_str(obj, "id")?;
    let has_target = parse_optional_non_empty_str(obj, "bundle_digest")?.is_some()
        || parse_optional_non_empty_str(obj, "manuscript_id")?.is_some();
    if !has_target {
        return Err(CoreError::Validation(
            "contribution_analysis payload requires 'bundle_digest' or 'manuscript_id'".into(),
        ));
    }
    let position_val = obj
        .get("position")
        .ok_or_else(|| CoreError::Validation("missing required object 'position'".into()))?;
    let _ = require_object(position_val, "position")?;
    put_named_record(
        workspace,
        "research.contribution_analysis",
        "contribution_analysis",
        payload,
        expected_revision,
        request_id,
    )
}

pub fn record_publication_scope(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_object(&payload, "publication_scope payload")?;
    let _id = require_non_empty_str(obj, "id")?;
    let _policy = require_non_empty_str(obj, "policy")?;
    let scope_val = obj
        .get("scope")
        .ok_or_else(|| CoreError::Validation("missing required object 'scope'".into()))?;
    let scope = require_object(scope_val, "scope")?;
    let _scope_id = require_non_empty_str(scope, "id")?;
    let _scope_stmt = require_non_empty_str(scope, "statement")?;
    put_named_record(
        workspace,
        "research.publication_scope",
        "publication_scope",
        payload,
        expected_revision,
        request_id,
    )
}

pub fn select_publication_scope(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_object(&payload, "select_publication_scope payload")?;
    let scope_id = require_non_empty_str(obj, "id")?.to_string();
    let store = ResearchStore::open(workspace, false)?;
    store.mutate(
        "research.select_publication_scope",
        payload.clone(),
        expected_revision,
        request_id,
        |tx| {
            if tx.get_record("publication_scope", &scope_id).is_none() {
                return Err(CoreError::Validation(format!(
                    "unknown_publication_scope: publication_scope '{scope_id}' does not exist"
                )));
            }
            tx.put_record("publication_scope_selection", "active", payload.clone())?;
            Ok(payload)
        },
    )
}

pub fn record_scoped_review(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_object(&payload, "scoped_review payload")?;
    let id = require_non_empty_str(obj, "id")?.to_string();
    let _candidate_digest = require_non_empty_str(obj, "candidate_digest")?;
    let _verdict = require_non_empty_str(obj, "verdict")?;
    let assessor_val = obj
        .get("assessor")
        .ok_or_else(|| CoreError::Validation("missing required object 'assessor'".into()))?;
    let assessor = require_object(assessor_val, "assessor")?;
    let _assessor_id = require_non_empty_str(assessor, "id")?;
    let mut rec = obj.clone();
    derive_caller_review_standing(workspace, obj, &mut rec, "scoped_review")?;
    let stored = Value::Object(rec);
    let store = ResearchStore::open(workspace, false)?;
    store.mutate(
        "research.scoped_review",
        payload,
        expected_revision,
        request_id,
        |tx| {
            tx.put_record("scoped_review", &id, stored.clone())?;
            Ok(stored)
        },
    )
}

pub fn record_resource_budget(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_object(&payload, "budget payload")?;
    let _id = require_non_empty_str(obj, "id")?;
    let _reason = require_non_empty_str(obj, "reason")?;
    let resources = require_non_empty_object_array(obj, "resources")?;
    for (idx, item) in resources.iter().enumerate() {
        let item_obj = require_object(item, &format!("resources[{idx}]"))?;
        let _kind = require_non_empty_str(item_obj, "kind")?;
    }
    put_named_record(
        workspace,
        "research.budget",
        "resource_budget",
        payload,
        expected_revision,
        request_id,
    )
}

fn count_matching_profile(snapshot: &StoreSnapshot, kind: &str, profile: &str) -> usize {
    snapshot.records.get(kind).map_or(0, |entries| {
        entries
            .values()
            .filter(|rec| {
                rec.value
                    .get("profile")
                    .and_then(Value::as_str)
                    .is_none_or(|p| p == profile)
            })
            .count()
    })
}

pub fn compute_foundation_report(workspace: &Path, profile: &str) -> CoreResult<Value> {
    let store = ResearchStore::open(workspace, false)?;
    let snap = store.load_snapshot()?;

    let works = snap.records.get("work").map_or(0, BTreeMap::len);
    let collections = snap.records.get("collection").map_or(0, BTreeMap::len);
    let sources = snap.records.get("source").map_or(0, BTreeMap::len);
    let searches = count_matching_profile(&snap, "literature_search", profile);
    let readings = count_matching_profile(&snap, "reading", profile);
    let fulltext_requirements = count_matching_profile(&snap, "fulltext_requirement", profile);
    let availabilities = count_matching_profile(&snap, "source_availability", profile);
    let deferrals = snap.list_kind("source_deferral");
    let mut active_deferrals = 0usize;
    let mut resumed_deferrals = 0usize;
    for rec in deferrals.values() {
        if rec
            .get("profile")
            .and_then(Value::as_str)
            .is_some_and(|p| p != profile)
        {
            continue;
        }
        match rec.get("status").and_then(Value::as_str) {
            Some("active") => active_deferrals += 1,
            Some("resumed") => resumed_deferrals += 1,
            _ => {}
        }
    }

    let mut fulltext_read_versions = BTreeSet::new();
    for rec in snap.list_kind("reading").values() {
        if rec.get("depth").and_then(Value::as_str) == Some("fulltext")
            && let Some(vid) = rec.get("version_id").and_then(Value::as_str)
        {
            fulltext_read_versions.insert(vid.to_string());
        }
    }

    let mut reasons = Vec::new();
    if searches == 0 {
        reasons.push("no literature_search recorded for profile".to_string());
    }
    if readings == 0 {
        reasons.push("no reading recorded for profile".to_string());
    }
    for (req_id, rec) in snap.list_kind("fulltext_requirement") {
        if rec.get("profile").and_then(Value::as_str) != Some(profile) {
            continue;
        }
        let vid = rec.get("version_id").and_then(Value::as_str).unwrap_or("");
        if !fulltext_read_versions.contains(vid) {
            reasons.push(format!(
                "fulltext_requirement '{req_id}' for '{vid}' lacks a fulltext reading"
            ));
        }
    }

    Ok(json!({
        "profile": profile,
        "revision": snap.revision,
        "ready": reasons.is_empty(),
        "reasons": reasons,
        "counts": {
            "works": works,
            "collections": collections,
            "sources": sources,
            "searches": searches,
            "readings": readings,
            "fulltext_requirements": fulltext_requirements,
            "availabilities": availabilities,
            "active_deferrals": active_deferrals,
            "resumed_deferrals": resumed_deferrals,
        },
    }))
}

pub fn compute_workspace_status(workspace: &Path) -> CoreResult<Value> {
    let store = ResearchStore::open(workspace, false)?;
    let snap = store.load_snapshot()?;
    let mut counts = Map::new();
    let mut total_records = 0usize;
    for (kind, entries) in &snap.records {
        total_records += entries.len();
        counts.insert(kind.clone(), json!(entries.len()));
    }
    let active_bundle = snap
        .get_record("bundle_selection", "active")
        .or_else(|| snap.find_latest_record("bundle_selection"))
        .cloned();

    let mut status = json!({
        "revision": snap.revision,
        "runtime": snap.runtime,
        "total_records": total_records,
        "counts": Value::Object(counts),
        "active_bundle": active_bundle,
        "output_views_present": workspace.join(".exactory/output-views.json").is_file(),
    });
    let has_problem_meta = crate::problem::has_problem_workspace(&snap);
    if let Some(map) = status.as_object_mut() {
        if has_problem_meta {
            let artifacts = store.build_artifact_store();
            let readiness = crate::problem::compute_problem_post_readiness_from_snapshot(
                &snap,
                Some(&artifacts),
            );
            map.insert("post".into(), readiness["post"].clone());
            map.insert("problem_post".into(), readiness["post"].clone());
            map.insert("milestone".into(), readiness["milestone"].clone());
            map.insert("terminal".into(), readiness["terminal"].clone());
            map.insert("chains".into(), readiness["chains"].clone());
            if let Some(cs) = readiness.get("correction_standing") {
                map.insert("correction_standing".into(), cs.clone());
            }
        } else if let Some(post) = crate::problem::find_authoritative_problem_post(&snap) {
            let post_summary = crate::problem::summarize_problem_post(post);
            let chains = crate::review::project_review_chains(&snap, Some(post));
            map.insert("post".into(), post_summary.clone());
            map.insert("problem_post".into(), post_summary);
            map.insert("milestone".into(), json!("post"));
            map.insert("terminal".into(), json!("problem_already_posted"));
            map.insert("chains".into(), json!(chains));
        }
    }
    Ok(status)
}

fn find_pending_problem_assignment(snap: &StoreSnapshot) -> Option<String> {
    let assignments = snap.list_kind("review_assignment");
    let invocations = snap.list_kind("review_invocation");
    let attempts = snap.list_kind("review_attempt");
    let replaced_ids: BTreeSet<String> = assignments
        .values()
        .filter(|asg| crate::review::is_refusal_replacement_assignment(asg))
        .filter_map(|asg| {
            asg.get("context")
                .and_then(|c| c.get("parent_assignment_id"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .collect();
    for asg_id in assignments.keys() {
        let has_unfinished_inv = invocations.iter().any(|(inv_id, inv)| {
            inv.get("assignment_id").and_then(Value::as_str) == Some(asg_id.as_str())
                && !attempts.contains_key(inv_id)
        });
        if has_unfinished_inv {
            return Some(asg_id.clone());
        }
        if replaced_ids.contains(asg_id) {
            continue;
        }
        let is_ready = crate::review::assess_assignment_state(snap, asg_id)
            .ok()
            .and_then(|st| st.get("ready").and_then(Value::as_bool))
            == Some(true);
        if !is_ready {
            return Some(asg_id.clone());
        }
    }
    None
}

fn compute_problem_next_action(
    snap: &StoreSnapshot,
    artifacts: &ArtifactStore,
    has_problem_meta: bool,
) -> Value {
    let readiness = has_problem_meta.then(|| {
        crate::problem::compute_problem_post_readiness_from_snapshot(snap, Some(artifacts))
    });
    let milestone = readiness
        .as_ref()
        .and_then(|r| r.get("milestone").and_then(Value::as_str))
        .unwrap_or("post");
    let already_posted = readiness
        .as_ref()
        .is_none_or(|r| r.get("already_posted").and_then(Value::as_bool) == Some(true));
    if readiness
        .as_ref()
        .and_then(|r| r.get("terminal"))
        .and_then(Value::as_str)
        == Some(crate::problem::TERMINAL_OUTCOME_CLOSED_NO_OPEN_PROBLEM)
    {
        return json!({
            "revision": snap.revision,
            "action": crate::problem::TERMINAL_OUTCOME_CLOSED_NO_OPEN_PROBLEM,
            "terminal": crate::problem::TERMINAL_OUTCOME_CLOSED_NO_OPEN_PROBLEM,
            "reason": "workspace is closed without an open problem",
            "milestone": "closed",
        });
    }
    if already_posted && let Some(post) = crate::problem::find_authoritative_problem_post(snap) {
        let post_summary = readiness
            .as_ref()
            .map(|r| r["post"].clone())
            .unwrap_or_else(|| json!(crate::problem::summarize_problem_post(post)));
        return json!({
            "revision": snap.revision,
            "action": "problem_already_posted",
            "terminal": "problem_already_posted",
            "reason": "problem statement is already posted",
            "milestone": "post",
            "post": post_summary.clone(),
            "problem_post": post_summary,
        });
    }
    if let Some((stop_id, stop)) = snap
        .list_kind("review_stop")
        .into_iter()
        .find(|(_, st)| st.get("status").and_then(Value::as_str) == Some("active"))
    {
        return json!({
            "revision": snap.revision,
            "action": "resolve_review_stop",
            "reason": format!("active review_stop '{stop_id}' blocks review progress"),
            "stop_id": stop_id,
            "mode": stop.get("mode").cloned().unwrap_or(Value::Null),
            "milestone": milestone,
        });
    }
    if let Some(asg_id) = find_pending_problem_assignment(snap) {
        return json!({
            "revision": snap.revision,
            "action": "complete_review_assignment",
            "reason": format!("review assignment '{asg_id}' is pending completion"),
            "assignment_id": asg_id,
            "milestone": milestone,
        });
    }
    let ready = readiness
        .as_ref()
        .and_then(|r| r.get("ready").and_then(Value::as_bool))
        == Some(true);
    let obligations = readiness
        .as_ref()
        .map(|r| r["obligations"].clone())
        .unwrap_or_else(|| json!([]));
    if ready {
        json!({
            "revision": snap.revision,
            "action": "export_and_post_problem",
            "reason": "all posting obligations are satisfied",
            "ready": true,
            "milestone": milestone,
            "obligations": obligations,
        })
    } else {
        let first_code = obligations
            .as_array()
            .and_then(|arr| arr.first())
            .and_then(|item| item.get("code"))
            .and_then(Value::as_str)
            .unwrap_or("problem_obligations_pending");
        json!({
            "revision": snap.revision,
            "action": "satisfy_problem_obligations",
            "reason": format!("next unresolved problem obligation: {first_code}"),
            "ready": false,
            "milestone": milestone,
            "obligations": obligations,
        })
    }
}

const POSITIVE_CHECKPOINT_STATUSES: &[&str] = &[
    "valid",
    "accepted",
    "passed",
    "approved",
    "verified",
    "completed",
];
const POSITIVE_DIRECTION_OUTCOMES: &[&str] = &[
    "investigate",
    "proceed",
    "continue",
    "approve",
    "approved",
    "select",
    "selected",
    "accept",
    "accepted",
    "commit",
    "committed",
    "write",
    "publish",
    "active",
];
const POSITIVE_CYCLE_STATUSES: &[&str] = &[
    "active",
    "approved",
    "planned",
    "committed",
    "open",
    "running",
    "completed",
];

fn read_consistent_optional_str<'a>(
    primary: Option<&'a Value>,
    secondary: Option<&'a Value>,
) -> Result<Option<&'a str>, ()> {
    let parse_one = |val: Option<&'a Value>| -> Result<Option<&'a str>, ()> {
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
    let a = parse_one(primary)?;
    let b = parse_one(secondary)?;
    match (a, b) {
        (Some(x), Some(y)) if x != y => Err(()),
        (Some(x), _) => Ok(Some(x)),
        (None, Some(y)) => Ok(Some(y)),
        (None, None) => Ok(None),
    }
}

pub(crate) const UNVERIFIED_HISTORICAL_RECOVERY_STANDING_STR: &str =
    "unverified_historical_recovery";

fn has_unverified_historical_recovery_standing(record: &Value) -> bool {
    record
        .get("evidence_standing")
        .and_then(Value::as_str)
        .map(str::trim)
        == Some(UNVERIFIED_HISTORICAL_RECOVERY_STANDING_STR)
        || record
            .get("authenticated_completion")
            .and_then(Value::as_bool)
            == Some(false)
        || record
            .pointer("/summary/evidence_standing")
            .and_then(Value::as_str)
            .map(str::trim)
            == Some(UNVERIFIED_HISTORICAL_RECOVERY_STANDING_STR)
        || record
            .pointer("/summary/authenticated_completion")
            .and_then(Value::as_bool)
            == Some(false)
}

fn is_managed_execution_observation_successful<'a>(
    obs_key: &str,
    obs: &'a Value,
    expected_cycle_id: Option<&str>,
    expected_execution_id: Option<&str>,
    artifacts: &ArtifactStore,
    lookup_record: &mut impl FnMut(&str, &str) -> Option<&'a Value>,
) -> bool {
    // Unified four-way managed execution validator shared by direct gate readiness and
    // cited assessment execution validation (P1-4, P0-A, P1-6): requires consistent cycle,
    // admission, authenticated completed execution, CAS-verified terminal_receipt agreement,
    // and successful observation records.
    if has_unverified_historical_recovery_standing(obs) {
        return false;
    }
    if obs.pointer("/summary/ok").and_then(Value::as_bool) != Some(true) {
        return false;
    }
    if let Some(obs_id_val) = obs.get("id").filter(|v| !v.is_null())
        && obs_id_val.as_str().map(str::trim) != Some(obs_key)
    {
        return false;
    }
    let Ok(Some(obs_adm)) = read_consistent_optional_str(
        obs.get("admission_id"),
        obs.pointer("/summary/admission_id"),
    ) else {
        return false;
    };
    if obs_adm != obs_key {
        return false;
    }
    let Ok(Some(obs_cycle)) =
        read_consistent_optional_str(obs.pointer("/summary/cycle_id"), obs.get("cycle_id"))
    else {
        return false;
    };
    if expected_cycle_id.is_some_and(|exp| obs_cycle != exp) {
        return false;
    }
    let Ok(Some(obs_exec)) = read_consistent_optional_str(
        obs.get("execution_id"),
        obs.pointer("/summary/execution_id"),
    ) else {
        return false;
    };
    if expected_execution_id.is_some_and(|exp| obs_exec != exp) {
        return false;
    }
    let Some(cycle_rec) = lookup_record("cycle", obs_cycle) else {
        return false;
    };
    if !is_valid_cycle_record(cycle_rec) {
        return false;
    }
    let Some(exec_rec) = lookup_record("execution", obs_exec) else {
        return false;
    };
    if has_unverified_historical_recovery_standing(exec_rec) {
        return false;
    }
    // P1-4, P1-5: Require complete managed identity consistency (admission, binding, prelaunch,
    // canonical launched-{run_id} execution, and observation) plus CAS terminal_receipt verification
    // unconditionally for EVERY managed execution observation.
    if !verify_managed_v2_execution_against_terminal_receipt(
        Some(obs_exec),
        exec_rec,
        Some((obs_key, obs)),
        artifacts,
        lookup_record,
    ) {
        return false;
    }
    exec_rec
        .get("status")
        .and_then(Value::as_str)
        .map(str::trim)
        == Some("completed")
        && exec_rec
            .get("admission_id")
            .and_then(Value::as_str)
            .map(str::trim)
            == Some(obs_adm)
        && exec_rec
            .get("cycle_id")
            .and_then(Value::as_str)
            .map(str::trim)
            == Some(obs_cycle)
}

fn is_legacy_historical_observation_successful<'a>(
    obs_key: &str,
    obs: &'a Value,
    lookup_record: &mut impl FnMut(&str, &str) -> Option<&'a Value>,
) -> bool {
    if has_unverified_historical_recovery_standing(obs) {
        return false;
    }
    let has_managed_fields = obs.get("execution_id").is_some_and(|v| !v.is_null())
        || obs
            .pointer("/summary/execution_id")
            .is_some_and(|v| !v.is_null())
        || obs.get("admission_id").is_some_and(|v| !v.is_null())
        || obs
            .pointer("/summary/admission_id")
            .is_some_and(|v| !v.is_null())
        || obs.get("generation_id").is_some_and(|v| !v.is_null())
        || obs.pointer("/summary/run_id").is_some_and(|v| !v.is_null())
        || lookup_record("execution_admission", obs_key).is_some();
    if has_managed_fields {
        return false;
    }
    let is_explicit_legacy = obs.get("schema_version").and_then(Value::as_u64) == Some(1)
        || obs.get("provenance").and_then(Value::as_str).map(str::trim) == Some("legacy_v1");
    if !is_explicit_legacy {
        return false;
    }
    let ok = match obs.pointer("/summary/ok").and_then(Value::as_bool) {
        Some(flag) => flag,
        None => {
            obs.get("summary").is_none() && obs.get("ok").and_then(Value::as_bool) == Some(true)
        }
    };
    if !ok {
        return false;
    }
    let Ok(Some(cycle_id)) =
        read_consistent_optional_str(obs.pointer("/summary/cycle_id"), obs.get("cycle_id"))
    else {
        return false;
    };
    lookup_record("cycle", cycle_id).is_some_and(is_valid_cycle_record)
}

fn has_successful_observation(snap: &StoreSnapshot, artifacts: &ArtifactStore) -> bool {
    let mut lookup = |kind: &str, id: &str| snap.get_record(kind, id);
    snap.records
        .get("execution_observation")
        .is_some_and(|obs_map| {
            obs_map.iter().any(|(obs_key, obs)| {
                is_managed_execution_observation_successful(
                    obs_key,
                    &obs.value,
                    None,
                    None,
                    artifacts,
                    &mut lookup,
                ) || is_legacy_historical_observation_successful(obs_key, &obs.value, &mut lookup)
            })
        })
}

fn is_valid_cycle_record(cyc: &Value) -> bool {
    if let Some(status) = cyc
        .get("status")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && !POSITIVE_CYCLE_STATUSES.contains(&status)
    {
        return false;
    }
    cyc.get("hypothesis")
        .or_else(|| cyc.get("question"))
        .and_then(Value::as_str)
        .map(str::trim)
        .is_some_and(|s| !s.is_empty())
        || cyc.get("objective").is_some_and(Value::is_object)
}

const POSITIVE_ASSESSMENT_DISPOSITIONS: &[&str] = &[
    "complete",
    "completed",
    "confirmed",
    "supported",
    "validated",
    "passed",
    "accepted",
    "ready",
    "verified",
    "proceed",
    "advance",
    "achieved",
    "resolved",
];

const NON_POSITIVE_OBJECTIVE_STATUSES: &[&str] = &[
    "failed",
    "fail",
    "error",
    "false",
    "buggy",
    "timed_out",
    "timeout",
    "cancelled",
    "canceled",
    "aborted",
    "partial",
    "refuted",
    "rejected",
    "invalid",
    "unresolved",
    "pending",
    "blocked",
    "abandoned",
    "incomplete",
];

fn is_managed_execution_successful<'a>(
    expected_cycle_id: &str,
    trimmed: &str,
    artifacts: &ArtifactStore,
    lookup_record: &mut impl FnMut(&str, &str) -> Option<&'a Value>,
) -> Option<bool> {
    if let Some(exec_rec) = lookup_record("execution", trimmed) {
        let Some(adm_id) = exec_rec
            .get("admission_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Some(false);
        };
        let Some(obs) = lookup_record("execution_observation", adm_id) else {
            return Some(false);
        };
        return Some(is_managed_execution_observation_successful(
            adm_id,
            obs,
            Some(expected_cycle_id),
            Some(trimmed),
            artifacts,
            lookup_record,
        ));
    }
    if let Some(obs) = lookup_record("execution_observation", trimmed) {
        return Some(is_managed_execution_observation_successful(
            trimmed,
            obs,
            Some(expected_cycle_id),
            None,
            artifacts,
            lookup_record,
        ));
    }
    None
}

fn parse_strict_optional_bool(obj: &Map<String, Value>, key: &str) -> Result<Option<bool>, ()> {
    match obj.get(key) {
        None => Ok(None),
        Some(v) => v.as_bool().map(Some).ok_or(()),
    }
}

fn parse_strict_exit_status_pair(obj: &Map<String, Value>) -> Result<Option<i64>, ()> {
    let parse_one = |key: &str| -> Result<Option<i64>, ()> {
        match obj.get(key) {
            None => Ok(None),
            Some(v) => v.as_i64().map(Some).ok_or(()),
        }
    };
    let exit_code = parse_one("exit_code")?;
    let returncode = parse_one("returncode")?;
    match (exit_code, returncode) {
        (Some(a), Some(b)) if a != b => Err(()),
        (Some(a), _) => Ok(Some(a)),
        (None, Some(b)) => Ok(Some(b)),
        (None, None) => Ok(None),
    }
}

const DECLARED_MEASUREMENT_KEYS: &[&str] = &[
    "metric",
    "score",
    "value",
    "measurement",
    "accuracy",
    "f1",
    "loss",
    "auc",
    "rmse",
    "mae",
    "r2",
    "p_value",
    "effect_size",
    "delta",
    "improvement",
    "statistic",
    "estimate",
];

enum ResolvedArtifactData {
    Single(ArtifactRef, Vec<u8>),
    Multiple,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExecutionRecordKind {
    Managed,
    ImportedResult,
}

#[derive(Clone, Debug)]
struct ResolvedExecutionOutput<'a> {
    output_key: String,
    artifact: ArtifactRef,
    requirement_id: Option<String>,
    requirement_contradicted: bool,
    bytes: Vec<u8>,
    execution_key: String,
    execution_record: &'a Value,
    record_kind: ExecutionRecordKind,
}

#[derive(Default, Debug)]
struct PlannedRequirementsIndex {
    validation_ids: BTreeSet<String>,
    non_validation_ids: BTreeSet<String>,
}

impl PlannedRequirementsIndex {
    fn is_unambiguous_validation_id(&self, req_id: &str) -> bool {
        self.validation_ids.contains(req_id) && !self.non_validation_ids.contains(req_id)
    }
}

fn collect_requirements_from_value(val: &Value, index: &mut PlannedRequirementsIndex) {
    let Some(obj) = val.as_object() else {
        return;
    };
    for (field, default_validation) in [
        ("evidence_requirements", false),
        ("requirements", false),
        ("validation_requirements", true),
    ] {
        let Some(arr) = obj.get(field).and_then(Value::as_array) else {
            continue;
        };
        for item in arr {
            if let Some(id_str) = item.as_str().map(str::trim).filter(|s| !s.is_empty())
                && default_validation
            {
                index.validation_ids.insert(id_str.to_string());
                continue;
            }
            let Some(req_obj) = item.as_object() else {
                continue;
            };
            let Some(req_id) = req_obj
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let kind_opt = req_obj
                .get("kind")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_ascii_lowercase);
            match kind_opt.as_deref() {
                Some("validation") => {
                    index.validation_ids.insert(req_id.to_string());
                }
                Some(_) => {
                    index.non_validation_ids.insert(req_id.to_string());
                }
                None if default_validation => {
                    index.validation_ids.insert(req_id.to_string());
                }
                None => {}
            }
        }
    }
}

fn value_declares_requirements(val: &Value) -> bool {
    val.as_object().is_some_and(|obj| {
        [
            "evidence_requirements",
            "requirements",
            "validation_requirements",
        ]
        .iter()
        .any(|field| obj.get(*field).is_some_and(|v| !v.is_null()))
    })
}

pub(crate) struct ProspectiveRequirementsSnapshot {
    pub(crate) source: &'static str,
    pub(crate) validation_ids: Vec<String>,
    pub(crate) non_validation_ids: Vec<String>,
    pub(crate) cycle_projection: Option<Value>,
    pub(crate) cycle_projection_digest: Option<String>,
}

pub(crate) fn build_cycle_requirements_projection(cycle: Option<&Value>) -> Value {
    let mut proj = Map::new();
    if let Some(obj) = cycle.and_then(Value::as_object) {
        for field in [
            "evidence_requirements",
            "requirements",
            "validation_requirements",
        ] {
            if let Some(val) = obj.get(field)
                && !val.is_null()
            {
                proj.insert(field.to_string(), val.clone());
            }
        }
    }
    Value::Object(proj)
}

pub(crate) fn compute_prospective_requirements_from_sources(
    plan: Option<&Value>,
    cycle: Option<&Value>,
) -> CoreResult<ProspectiveRequirementsSnapshot> {
    let mut index = PlannedRequirementsIndex::default();
    if let Some(plan_val) = plan
        && value_declares_requirements(plan_val)
    {
        collect_requirements_from_value(plan_val, &mut index);
        return Ok(ProspectiveRequirementsSnapshot {
            source: "plan",
            validation_ids: index.validation_ids.into_iter().collect(),
            non_validation_ids: index.non_validation_ids.into_iter().collect(),
            cycle_projection: None,
            cycle_projection_digest: None,
        });
    }
    let proj = build_cycle_requirements_projection(cycle);
    let dig = crate::store::compute_canonical_digest(&proj)?;
    collect_requirements_from_value(&proj, &mut index);
    Ok(ProspectiveRequirementsSnapshot {
        source: "cycle",
        validation_ids: index.validation_ids.into_iter().collect(),
        non_validation_ids: index.non_validation_ids.into_iter().collect(),
        cycle_projection: Some(proj),
        cycle_projection_digest: Some(dig),
    })
}

pub(crate) fn extract_prospective_plan_requirements(
    plan: Option<&Value>,
    cycle: Option<&Value>,
) -> (Vec<String>, Vec<String>) {
    let mut index = PlannedRequirementsIndex::default();
    if let Some(plan_val) = plan {
        if value_declares_requirements(plan_val) {
            collect_requirements_from_value(plan_val, &mut index);
        } else if let Some(cyc) = cycle {
            collect_requirements_from_value(cyc, &mut index);
        }
    } else if let Some(cyc) = cycle {
        collect_requirements_from_value(cyc, &mut index);
    }
    (
        index.validation_ids.into_iter().collect(),
        index.non_validation_ids.into_iter().collect(),
    )
}

fn parse_pinned_requirement_id_list(obj: &Value, field: &str) -> Option<BTreeSet<String>> {
    let arr = obj.get(field)?.as_array()?;
    let mut set = BTreeSet::new();
    for item in arr {
        let s = item.as_str()?.trim();
        if s.is_empty() {
            return None;
        }
        set.insert(s.to_string());
    }
    Some(set)
}

fn is_strict_semver_numeric_ident(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) && (s.len() == 1 || !s.starts_with('0'))
}

fn is_strict_semver_alnum_ident(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

pub(crate) fn is_historical_v1_runtime_version(ver: &str) -> bool {
    let trimmed = ver.trim();
    if trimmed.is_empty() || !trimmed.is_ascii() {
        return false;
    }
    // P2-1: Parse strict 3-component SemVer (major.minor.patch with optional valid -prerelease
    // and +build), rejecting extra numeric components such as "0.95.0.1".
    let (without_build, build_opt) = match trimmed.split_once('+') {
        Some((left, right)) => (left, Some(right)),
        None => (trimmed, None),
    };
    if let Some(build) = build_opt
        && (build.is_empty() || !build.split('.').all(is_strict_semver_alnum_ident))
    {
        return false;
    }
    let (core, pre_opt) = match without_build.split_once('-') {
        Some((left, right)) => (left, Some(right)),
        None => (without_build, None),
    };
    if let Some(pre) = pre_opt {
        if pre.is_empty() {
            return false;
        }
        for ident in pre.split('.') {
            if !is_strict_semver_alnum_ident(ident) {
                return false;
            }
            if ident.bytes().all(|b| b.is_ascii_digit()) && !is_strict_semver_numeric_ident(ident) {
                return false;
            }
        }
    }
    let mut parts = core.split('.');
    let Some(major_s) = parts.next().filter(|s| is_strict_semver_numeric_ident(s)) else {
        return false;
    };
    let Some(minor_s) = parts.next().filter(|s| is_strict_semver_numeric_ident(s)) else {
        return false;
    };
    let Some(patch_s) = parts.next().filter(|s| is_strict_semver_numeric_ident(s)) else {
        return false;
    };
    if parts.next().is_some() {
        return false;
    }
    let Ok(major) = major_s.parse::<u64>() else {
        return false;
    };
    let Ok(minor) = minor_s.parse::<u64>() else {
        return false;
    };
    let Ok(patch) = patch_s.parse::<u64>() else {
        return false;
    };
    (major, minor, patch) < (0, 95, 1)
}

struct AuthenticatedManagedExecution<'a> {
    binding: &'a Value,
    prelaunch: &'a Value,
    binding_digest: String,
    canonical_exec_id: String,
    is_v2: bool,
}

/// Recomputes and authenticates the complete managed identity graph (`execution_admission`,
/// `execution_binding`, `execution_prelaunch`, and canonical `launched-{run_id}` `execution`)
/// via the shared typed validators in `execution.rs`, and classifies protocol v2 (`0.95.1+`)
/// versus positively identified historical `0.95.0` records (P1-3, P1-4, P1-5).
fn authenticate_managed_execution_binding_and_protocol<'a>(
    expected_exec_key: Option<&str>,
    exec_rec: &Value,
    lookup_record: &mut impl FnMut(&str, &str) -> Option<&'a Value>,
) -> Option<AuthenticatedManagedExecution<'a>> {
    let adm_id = exec_rec
        .get("admission_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let exec_run_id = exec_rec
        .get("run_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let canonical_exec_id = format!("launched-{exec_run_id}");
    if exec_rec.get("id").and_then(Value::as_str).map(str::trim) != Some(canonical_exec_id.as_str())
    {
        return None;
    }
    if expected_exec_key.is_some_and(|key| key != canonical_exec_id.as_str()) {
        return None;
    }
    let binding = lookup_record("execution_binding", adm_id)?;
    let adm_rec = lookup_record("execution_admission", adm_id)?;
    let prelaunch = lookup_record("execution_prelaunch", adm_id)?;

    let resolved_protocol =
        crate::execution::resolve_managed_execution_protocol_version(exec_rec, prelaunch, binding)
            .ok()?;
    let has_historical_runtime = exec_rec
        .pointer("/terminal/runtime/version")
        .and_then(Value::as_str)
        .is_some_and(is_historical_v1_runtime_version)
        && exec_rec
            .pointer("/terminal/runtime/kind")
            .and_then(Value::as_str)
            .is_none_or(|k| k == "exactory-rust");
    let explicit_v1 =
        prelaunch.get("protocol_version").is_some() || exec_rec.get("protocol_version").is_some();
    let is_v2 = if resolved_protocol >= crate::execution::EXECUTION_PROTOCOL_VERSION_V2 {
        true
    } else if has_historical_runtime {
        false
    } else if explicit_v1 {
        // Explicit downgrade to protocol_version 1 on a non-historical runtime fails closed (P1-3).
        return None;
    } else {
        true
    };

    let (identity, pre_run_id) = crate::execution::validate_managed_recovery_claim_identity(
        adm_id,
        Some(binding),
        Some(adm_rec),
        prelaunch,
        if is_v2 { 2 } else { 1 },
        is_v2.then_some(canonical_exec_id.as_str()),
    )
    .ok()??;
    if pre_run_id != exec_run_id {
        return None;
    }
    if exec_rec
        .get("cycle_id")
        .and_then(Value::as_str)
        .map(str::trim)
        != Some(identity.cycle_id.as_str())
    {
        return None;
    }
    if let Some(exec_dig) = exec_rec.get("binding_digest").filter(|v| !v.is_null())
        && exec_dig.as_str() != Some(identity.binding_digest.as_str())
    {
        return None;
    }

    if is_v2 {
        // P1-4, P1-5: Managed v2 executions MUST carry a present, matching terminal.binding_digest
        // and matching generation_id across prelaunch and execution.
        if exec_rec
            .pointer("/terminal/binding_digest")
            .and_then(Value::as_str)
            != Some(identity.binding_digest.as_str())
        {
            return None;
        }
        let pre_gen = prelaunch
            .get("generation_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        let exec_gen = exec_rec
            .get("generation_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        if exec_gen != pre_gen {
            return None;
        }
    } else if let Some(term_dig) = exec_rec
        .pointer("/terminal/binding_digest")
        .filter(|v| !v.is_null())
        && term_dig.as_str() != Some(identity.binding_digest.as_str())
    {
        return None;
    }

    Some(AuthenticatedManagedExecution {
        binding,
        prelaunch,
        binding_digest: identity.binding_digest,
        canonical_exec_id,
        is_v2,
    })
}

/// Resolves and authenticates the prelaunch-pinned CAS `terminal_receipt` for a managed v2
/// execution (P1-3, P1-4, P1-5), strictly branching on typed `ExecutionRecordKind` rather than
/// mutable origin or provenance fields.
fn load_authenticated_managed_v2_terminal_receipt<'a>(
    expected_exec_key: Option<&str>,
    exec_rec: &Value,
    record_kind: ExecutionRecordKind,
    artifacts: &ArtifactStore,
    lookup_record: &mut impl FnMut(&str, &str) -> Option<&'a Value>,
) -> Result<Option<(Value, String)>, ()> {
    if record_kind == ExecutionRecordKind::ImportedResult {
        return Ok(None);
    }
    let auth = authenticate_managed_execution_binding_and_protocol(
        expected_exec_key,
        exec_rec,
        lookup_record,
    )
    .ok_or(())?;
    if !auth.is_v2 {
        return Ok(None);
    }
    let prelaunch = auth.prelaunch;
    let receipt_val = prelaunch
        .get("terminal_receipt")
        .filter(|v| v.is_object())
        .ok_or(())?;
    let receipt_ref: ArtifactRef = serde_json::from_value(receipt_val.clone()).map_err(|_| ())?;
    if crate::store::validate_sha256_hex(&receipt_ref.sha256).is_err()
        || crate::store::is_sealed_source_rel_path(&receipt_ref.path)
    {
        return Err(());
    }
    if let Some(term_art_val) = exec_rec
        .pointer("/terminal/receipt_artifact")
        .filter(|v| !v.is_null())
    {
        let term_art_ref: ArtifactRef =
            serde_json::from_value(term_art_val.clone()).map_err(|_| ())?;
        if term_art_ref != receipt_ref {
            return Err(());
        }
    }
    let receipt_bytes = artifacts.read_verified(&receipt_ref).map_err(|_| ())?;
    let receipt_doc: Value = serde_json::from_slice(&receipt_bytes).map_err(|_| ())?;
    if !receipt_doc.is_object() {
        return Err(());
    }
    let exec_adm = exec_rec
        .get("admission_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or(())?;
    let exec_cycle = exec_rec
        .get("cycle_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or(())?;
    let exec_run_id = exec_rec
        .get("run_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or(())?;
    let expected_gen = prelaunch
        .get("generation_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or(())?;
    if receipt_doc.get("binding_digest").and_then(Value::as_str)
        != Some(auth.binding_digest.as_str())
        || receipt_doc
            .get("admission_id")
            .and_then(Value::as_str)
            .map(str::trim)
            != Some(exec_adm)
        || receipt_doc
            .get("cycle_id")
            .and_then(Value::as_str)
            .map(str::trim)
            != Some(exec_cycle)
        || receipt_doc
            .get("run_id")
            .and_then(Value::as_str)
            .map(str::trim)
            != Some(exec_run_id)
        || receipt_doc
            .get("generation_id")
            .and_then(Value::as_str)
            .map(str::trim)
            != Some(expected_gen)
        || receipt_doc
            .get("status")
            .and_then(Value::as_str)
            .map(str::trim)
            != Some("completed")
        || receipt_doc.get("exit_code").and_then(Value::as_i64) != Some(0)
    {
        return Err(());
    }
    // P1-5: Require clean missing_outputs and complete stream drainage on completed v2 receipts.
    let receipt_missing = receipt_doc
        .get("missing_outputs")
        .and_then(Value::as_array)
        .ok_or(())?;
    if !receipt_missing.is_empty() {
        return Err(());
    }
    if receipt_doc
        .get("stream_drain_incomplete")
        .and_then(Value::as_bool)
        == Some(true)
    {
        return Err(());
    }
    Ok(Some((receipt_doc, auth.canonical_exec_id)))
}

fn verify_output_descriptor_against_terminal_receipt(
    receipt_doc: &Value,
    output_key: &str,
    output_aref: &ArtifactRef,
    declared_path: Option<&str>,
    authoritative_req_id: Option<&str>,
    artifacts: &ArtifactStore,
) -> bool {
    let Some(receipt_outputs) = receipt_doc.get("outputs").and_then(Value::as_object) else {
        return false;
    };
    let Some(receipt_out_val) = receipt_outputs.get(output_key) else {
        return false;
    };
    let Some((receipt_aref, receipt_req_id, receipt_decl_path)) =
        parse_execution_output_descriptor(receipt_out_val)
    else {
        return false;
    };
    if receipt_aref != *output_aref {
        return false;
    }
    if let Some(dp) = declared_path
        && receipt_decl_path.as_deref() != Some(dp)
    {
        return false;
    }
    if receipt_req_id.as_deref() != authoritative_req_id {
        return false;
    }
    let Some(seal_decl) = receipt_decl_path.as_deref().or(declared_path) else {
        return false;
    };
    let expected_seal_path = if seal_decl == "stdout" || seal_decl == "stderr" {
        seal_decl.to_string()
    } else {
        format!("work/{seal_decl}")
    };
    let Some(seal_files) = receipt_doc
        .pointer("/output_seal/files")
        .and_then(Value::as_array)
    else {
        return false;
    };
    let seal_ok = seal_files.iter().any(|entry| {
        entry.get("path").and_then(Value::as_str) == Some(expected_seal_path.as_str())
            && entry.get("sha256").and_then(Value::as_str) == Some(output_aref.sha256.as_str())
            && entry.get("size").and_then(Value::as_u64) == Some(output_aref.size)
    });
    seal_ok && artifacts.verify_any(output_aref).is_ok()
}

/// Verifies that a managed v2 `execution` record (and its live `execution_observation`, when
/// provided) agrees identically with its prelaunch-pinned CAS `terminal_receipt`, including
/// `summary_sha256`, `generation_id`, mandatory verified `log_artifact`, outputs, and CAS bytes
/// (P1-4, P1-5).
fn verify_managed_v2_execution_against_terminal_receipt<'a>(
    expected_exec_key: Option<&str>,
    exec_rec: &Value,
    obs_rec: Option<(&str, &Value)>,
    artifacts: &ArtifactStore,
    lookup_record: &mut impl FnMut(&str, &str) -> Option<&'a Value>,
) -> bool {
    let Ok(receipt_opt) = load_authenticated_managed_v2_terminal_receipt(
        expected_exec_key,
        exec_rec,
        ExecutionRecordKind::Managed,
        artifacts,
        lookup_record,
    ) else {
        return false;
    };
    let Some((receipt_doc, canonical_exec_id)) = receipt_opt else {
        return true;
    };
    // P1-5: Require complete, matching, CAS-verified log_artifact on every managed v2 execution.
    let Some(exec_log_val) = exec_rec.get("log_artifact").filter(|v| !v.is_null()) else {
        return false;
    };
    let Ok(exec_log) = serde_json::from_value::<ArtifactRef>(exec_log_val.clone()) else {
        return false;
    };
    let Some(rec_log) = receipt_doc
        .get("log_artifact")
        .and_then(|v| serde_json::from_value::<ArtifactRef>(v.clone()).ok())
    else {
        return false;
    };
    if exec_log != rec_log || artifacts.verify_any(&rec_log).is_err() {
        return false;
    }
    // P1-4, P1-5: Authenticate the live execution_observation identity (id, admission_id,
    // canonical execution_id) and summary against terminal_receipt.summary_sha256, generation_id,
    // log_artifact, missing_outputs, and stream drain consistency.
    if let Some((obs_key, obs)) = obs_rec {
        let exec_run_id = exec_rec
            .get("run_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let exec_cycle_id = exec_rec
            .get("cycle_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if obs.get("id").and_then(Value::as_str).map(str::trim) != Some(obs_key)
            || obs
                .get("admission_id")
                .and_then(Value::as_str)
                .map(str::trim)
                != Some(obs_key)
            || obs
                .get("execution_id")
                .and_then(Value::as_str)
                .map(str::trim)
                != Some(canonical_exec_id.as_str())
        {
            return false;
        }
        let Some(expected_summary_sha) = receipt_doc
            .get("summary_sha256")
            .and_then(Value::as_str)
            .filter(|s| crate::store::validate_sha256_hex(s).is_ok())
        else {
            return false;
        };
        let Some(obs_summary) = obs.get("summary").filter(|v| v.is_object()) else {
            return false;
        };
        if obs_summary
            .get("admission_id")
            .and_then(Value::as_str)
            .map(str::trim)
            != Some(obs_key)
            || obs_summary
                .get("run_id")
                .and_then(Value::as_str)
                .map(str::trim)
                != exec_run_id
            || obs_summary
                .get("cycle_id")
                .and_then(Value::as_str)
                .map(str::trim)
                != exec_cycle_id
            || obs_summary
                .get("execution_id")
                .filter(|v| !v.is_null())
                .is_some_and(|v| v.as_str().map(str::trim) != Some(canonical_exec_id.as_str()))
        {
            return false;
        }
        let Ok(live_summary_sha) = crate::store::compute_canonical_digest(obs_summary) else {
            return false;
        };
        if live_summary_sha != expected_summary_sha {
            return false;
        }
        let Some(receipt_gen) = receipt_doc
            .get("generation_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return false;
        };
        if obs
            .get("generation_id")
            .and_then(Value::as_str)
            .map(str::trim)
            != Some(receipt_gen)
            || obs_summary
                .get("generation_id")
                .and_then(Value::as_str)
                .map(str::trim)
                != Some(receipt_gen)
        {
            return false;
        }
        let Some(summary_log) = obs_summary
            .get("log_artifact")
            .and_then(|v| serde_json::from_value::<ArtifactRef>(v.clone()).ok())
        else {
            return false;
        };
        if summary_log != rec_log {
            return false;
        }
        if obs_summary
            .get("missing_outputs")
            .and_then(Value::as_array)
            .is_none_or(|arr| !arr.is_empty())
            || obs_summary
                .get("stream_drain_incomplete")
                .and_then(Value::as_bool)
                == Some(true)
        {
            return false;
        }
    }
    let receipt_outputs_len = receipt_doc
        .get("outputs")
        .and_then(Value::as_object)
        .map(Map::len)
        .unwrap_or(0);
    match exec_rec.get("outputs").filter(|v| !v.is_null()) {
        None => receipt_outputs_len == 0,
        Some(Value::Object(map)) => {
            if map.len() != receipt_outputs_len {
                return false;
            }
            for (key, val) in map {
                let Some((aref, req_opt, decl_path)) = parse_execution_output_descriptor(val)
                else {
                    return false;
                };
                let (req_id, contradicted) = resolve_authoritative_output_requirement_id(
                    Some(canonical_exec_id.as_str()),
                    exec_rec,
                    ExecutionRecordKind::Managed,
                    key,
                    decl_path.as_deref(),
                    req_opt,
                    lookup_record,
                );
                if contradicted
                    || !verify_output_descriptor_against_terminal_receipt(
                        &receipt_doc,
                        key,
                        &aref,
                        decl_path.as_deref(),
                        req_id.as_deref(),
                        artifacts,
                    )
                {
                    return false;
                }
            }
            true
        }
        Some(_) => false,
    }
}

fn parse_optional_strict_non_empty_str<'a>(
    obj: &'a Map<String, Value>,
    field: &str,
) -> Result<Option<&'a str>, ()> {
    match obj.get(field) {
        None => Ok(None),
        Some(v) => v
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(Some)
            .ok_or(()),
    }
}

struct ExecutionRecordRef<'a> {
    key: Option<&'a str>,
    record: &'a Value,
    kind: ExecutionRecordKind,
}

struct AssessmentPlanContext<'a> {
    plans: &'a BTreeMap<String, Value>,
    admissions: &'a BTreeMap<String, Value>,
    events: &'a [crate::store::StoreEvent],
    artifacts: &'a ArtifactStore,
}

/// Resolves the prospective validation requirements strictly for the governing `cycle_plan`
/// of a specific cited execution (P1-1, P1-2, P1-3, P1-4, P1-5). For protocol v2 managed
/// executions, validates admission-specific plan governance and original committed
/// `execution.prelaunch` event provenance, requires explicit non-null source discriminators,
/// and never falls back to retrospective live governing-plan lookup.
fn resolve_planned_requirements_for_execution<'a>(
    cycle_id: &str,
    cycle: Option<&Value>,
    plan_ctx: &AssessmentPlanContext<'_>,
    exec_ref: ExecutionRecordRef<'_>,
    lookup_record: &mut impl FnMut(&str, &str) -> Option<&'a Value>,
) -> Option<PlannedRequirementsIndex> {
    let plans = plan_ctx.plans;
    let admissions = plan_ctx.admissions;
    let expected_exec_key = exec_ref.key;
    let exec_rec = exec_ref.record;
    let record_kind = exec_ref.kind;
    if record_kind == ExecutionRecordKind::Managed {
        let auth = authenticate_managed_execution_binding_and_protocol(
            expected_exec_key,
            exec_rec,
            lookup_record,
        )?;
        if auth.is_v2 {
            let prelaunch_rec = auth.prelaunch;
            let admission_id = prelaunch_rec
                .get("admission_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())?;
            crate::execution::validate_prospective_prelaunch_consistency(
                admission_id,
                cycle_id,
                prelaunch_rec,
                plans,
                admissions,
                cycle,
                plan_ctx.events,
            )
            .ok()?;
            fn parse_opt_pinned_str<'r>(rec: &'r Value, field: &str) -> Option<Option<&'r str>> {
                match rec.get(field)? {
                    Value::Null => Some(None),
                    Value::String(s) => {
                        let trimmed = s.trim();
                        if trimmed.is_empty() {
                            None
                        } else {
                            Some(Some(trimmed))
                        }
                    }
                    _ => None,
                }
            }
            let p_plan_id = parse_opt_pinned_str(prelaunch_rec, "prospective_plan_id")?;
            let p_plan_dig = parse_opt_pinned_str(prelaunch_rec, "prospective_plan_digest")?;
            let p_val_ids = parse_pinned_requirement_id_list(
                prelaunch_rec,
                "prospective_validation_requirement_ids",
            )?;
            let p_non_val_ids = parse_pinned_requirement_id_list(
                prelaunch_rec,
                "prospective_non_validation_requirement_ids",
            )?;
            let e_plan_id = parse_opt_pinned_str(exec_rec, "prospective_plan_id")?;
            let e_plan_dig = parse_opt_pinned_str(exec_rec, "prospective_plan_digest")?;
            let e_val_ids = parse_pinned_requirement_id_list(
                exec_rec,
                "prospective_validation_requirement_ids",
            )?;
            let e_non_val_ids = parse_pinned_requirement_id_list(
                exec_rec,
                "prospective_non_validation_requirement_ids",
            )?;
            if exec_rec
                .get("prospective_plan_pinned")
                .and_then(Value::as_bool)
                != Some(true)
                || e_plan_id != p_plan_id
                || e_plan_dig != p_plan_dig
                || e_val_ids != p_val_ids
                || e_non_val_ids != p_non_val_ids
            {
                return None;
            }
            let p_src = parse_opt_pinned_str(prelaunch_rec, "prospective_requirements_source")??;
            let e_src = parse_opt_pinned_str(exec_rec, "prospective_requirements_source")??;
            if p_src != e_src {
                return None;
            }
            if p_src == "plan" {
                let pid = p_plan_id?;
                let plan_val = plans.get(pid)?;
                let mut derived = PlannedRequirementsIndex::default();
                collect_requirements_from_value(plan_val, &mut derived);
                if p_val_ids != derived.validation_ids
                    || p_non_val_ids != derived.non_validation_ids
                {
                    return None;
                }
                return Some(derived);
            }
            if p_src != "cycle" {
                return None;
            }
            let p_cyc_dig =
                parse_opt_pinned_str(prelaunch_rec, "prospective_cycle_requirements_digest")??;
            let e_cyc_dig =
                parse_opt_pinned_str(exec_rec, "prospective_cycle_requirements_digest")??;
            if p_cyc_dig != e_cyc_dig {
                return None;
            }
            let p_cyc_proj = prelaunch_rec
                .get("prospective_cycle_requirements_projection")
                .filter(|v| v.is_object())?;
            let e_cyc_proj = exec_rec
                .get("prospective_cycle_requirements_projection")
                .filter(|v| v.is_object())?;
            let p_proj_dig = crate::store::compute_canonical_digest(p_cyc_proj).ok()?;
            let e_proj_dig = crate::store::compute_canonical_digest(e_cyc_proj).ok()?;
            if p_proj_dig != p_cyc_dig || e_proj_dig != p_cyc_dig {
                return None;
            }
            let live_cyc_proj = build_cycle_requirements_projection(cycle);
            let live_cyc_dig = crate::store::compute_canonical_digest(&live_cyc_proj).ok()?;
            if live_cyc_dig != p_cyc_dig {
                return None;
            }
            let mut derived = PlannedRequirementsIndex::default();
            collect_requirements_from_value(p_cyc_proj, &mut derived);
            if p_val_ids != derived.validation_ids || p_non_val_ids != derived.non_validation_ids {
                return None;
            }
            return Some(derived);
        }
    }

    let governing_plan = crate::execution::resolve_governing_cycle_plan_for_execution(
        plans, admissions, cycle_id, exec_rec,
    )
    .ok()?;
    let mut index = PlannedRequirementsIndex::default();
    if let Some((_plan_id, plan_val)) = governing_plan {
        if value_declares_requirements(&plan_val) {
            collect_requirements_from_value(&plan_val, &mut index);
        } else if let Some(cyc) = cycle {
            collect_requirements_from_value(cyc, &mut index);
        }
    } else if let Some(cyc) = cycle {
        collect_requirements_from_value(cyc, &mut index);
    }
    Some(index)
}

fn collect_declared_execution_ids(assessment_obj: &Map<String, Value>) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if let Some(arr) = assessment_obj
        .get("execution_ids")
        .and_then(Value::as_array)
    {
        for item in arr {
            if let Some(eid) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                out.insert(eid.to_string());
            }
        }
    }
    out
}

fn resolve_validity_check_label(chk_obj: &Map<String, Value>, idx: usize) -> String {
    chk_obj
        .get("id")
        .or_else(|| chk_obj.get("name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("validity_checks[{idx}]"))
}

fn resolve_local_or_probe_artifact<'a>(
    aid: &str,
    artifacts: &ArtifactStore,
    lookup_record: &mut impl FnMut(&str, &str) -> Option<&'a Value>,
) -> Option<ResolvedArtifactData> {
    if let Some(local) = lookup_record("local_artifact", aid) {
        let aref_val = local.get("artifact").filter(|v| !v.is_null())?;
        let aref = serde_json::from_value::<ArtifactRef>(aref_val.clone()).ok()?;
        if crate::store::validate_sha256_hex(&aref.sha256).is_err()
            || crate::store::is_sealed_source_rel_path(&aref.path)
        {
            return None;
        }
        let bytes = artifacts.read_verified(&aref).ok()?;
        return Some(ResolvedArtifactData::Single(aref, bytes));
    }
    if let Some(probe_art) = lookup_record("probe_artifact", aid) {
        if probe_art.get("sealed").and_then(Value::as_bool) == Some(true) {
            return None;
        }
        let entries = probe_art.get("artifacts").and_then(Value::as_array)?;
        if entries.is_empty() {
            return None;
        }
        for entry in entries {
            let aref = entry
                .get("artifact")
                .and_then(|v| serde_json::from_value::<ArtifactRef>(v.clone()).ok())?;
            if crate::store::validate_sha256_hex(&aref.sha256).is_err()
                || crate::store::is_sealed_source_rel_path(&aref.path)
                || artifacts.read_verified(&aref).is_err()
            {
                return None;
            }
        }
        return Some(ResolvedArtifactData::Multiple);
    }
    None
}

fn resolve_cited_managed_execution_record<'a>(
    eid: &str,
    lookup_record: &mut impl FnMut(&str, &str) -> Option<&'a Value>,
) -> Option<(String, &'a Value)> {
    if let Some(exec_rec) = lookup_record("execution", eid) {
        return Some((eid.to_string(), exec_rec));
    }
    if let Some(obs_rec) = lookup_record("execution_observation", eid) {
        let exec_id = obs_rec
            .get("execution_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        let exec_rec = lookup_record("execution", exec_id)?;
        return Some((exec_id.to_string(), exec_rec));
    }
    None
}

enum BindingOutputRequirementLookup {
    ImportedOrLegacyUnstructured,
    MissingOrInvalidBinding,
    MatchedOutput(Option<String>),
    ContradictedOrAmbiguous,
    UnmatchedOutput,
}

fn lookup_binding_output_requirement_id<'a>(
    expected_exec_key: Option<&str>,
    exec_rec: &Value,
    record_kind: ExecutionRecordKind,
    output_key: &str,
    declared_path: Option<&str>,
    lookup_record: &mut impl FnMut(&str, &str) -> Option<&'a Value>,
) -> BindingOutputRequirementLookup {
    if record_kind == ExecutionRecordKind::ImportedResult {
        return BindingOutputRequirementLookup::ImportedOrLegacyUnstructured;
    }
    let Some(auth) = authenticate_managed_execution_binding_and_protocol(
        expected_exec_key,
        exec_rec,
        lookup_record,
    ) else {
        return BindingOutputRequirementLookup::MissingOrInvalidBinding;
    };
    let binding = auth.binding;
    if auth.is_v2
        && !binding
            .get("layout_version")
            .and_then(Value::as_u64)
            .is_some_and(|v| v >= 2)
    {
        return BindingOutputRequirementLookup::MissingOrInvalidBinding;
    }
    let outputs = match binding.get("outputs") {
        Some(Value::Array(arr)) => arr,
        None | Some(Value::Null) => {
            if !auth.is_v2 {
                // Positively identified historical 0.95.0 binding without structured outputs.
                let is_legacy_v1 = binding.get("layout_version").is_none()
                    && binding.get("declared_outputs").is_some_and(Value::is_array);
                if is_legacy_v1 {
                    return BindingOutputRequirementLookup::ImportedOrLegacyUnstructured;
                }
                return BindingOutputRequirementLookup::MissingOrInvalidBinding;
            }
            // Genuine v2 binding with layout_version >= 2 and no structured outputs specs:
            // outputs declared via declared_outputs carry no requirement_id.
            let Some(decl_arr) = binding.get("declared_outputs").and_then(Value::as_array) else {
                return BindingOutputRequirementLookup::MissingOrInvalidBinding;
            };
            let matches_declared = decl_arr.iter().any(|item| {
                let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                    return false;
                };
                s == output_key && declared_path.is_none_or(|dp| dp == s)
            });
            if matches_declared {
                return BindingOutputRequirementLookup::MatchedOutput(None);
            }
            return BindingOutputRequirementLookup::UnmatchedOutput;
        }
        Some(_) => return BindingOutputRequirementLookup::MissingOrInvalidBinding,
    };

    let mut matched: Option<Option<String>> = None;
    for entry in outputs {
        let Some(obj) = entry.as_object() else {
            return BindingOutputRequirementLookup::MissingOrInvalidBinding;
        };
        let entry_id = obj
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let entry_path = obj
            .get("path")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let effective_key = entry_id.or(entry_path);
        let key_matches = effective_key == Some(output_key);
        let path_matches = declared_path.is_some() && entry_path == declared_path;
        if !key_matches && !path_matches {
            continue;
        }
        // P1-4: Every supplied identifier (output_key and declared_path) MUST agree on the SAME
        // binding entry; partial key-only or path-only disagreement fails closed.
        if let Some(dp) = declared_path {
            if !key_matches || entry_path != Some(dp) {
                return BindingOutputRequirementLookup::ContradictedOrAmbiguous;
            }
        } else if !key_matches {
            return BindingOutputRequirementLookup::ContradictedOrAmbiguous;
        }
        if matched.is_some() {
            return BindingOutputRequirementLookup::ContradictedOrAmbiguous;
        }
        let req = obj
            .get("requirement_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        matched = Some(req);
    }
    match matched {
        Some(req) => BindingOutputRequirementLookup::MatchedOutput(req),
        None => BindingOutputRequirementLookup::UnmatchedOutput,
    }
}

fn resolve_authoritative_output_requirement_id<'a>(
    expected_exec_key: Option<&str>,
    exec_rec: &Value,
    record_kind: ExecutionRecordKind,
    output_key: &str,
    declared_path: Option<&str>,
    recorded_req: Option<String>,
    lookup_record: &mut impl FnMut(&str, &str) -> Option<&'a Value>,
) -> (Option<String>, bool) {
    match lookup_binding_output_requirement_id(
        expected_exec_key,
        exec_rec,
        record_kind,
        output_key,
        declared_path,
        lookup_record,
    ) {
        BindingOutputRequirementLookup::ImportedOrLegacyUnstructured => (recorded_req, false),
        BindingOutputRequirementLookup::MissingOrInvalidBinding
        | BindingOutputRequirementLookup::ContradictedOrAmbiguous => (None, true),
        BindingOutputRequirementLookup::MatchedOutput(binding_req) => {
            if recorded_req.is_some() && recorded_req != binding_req {
                // Reject post-hoc requirement substitution that contradicts the immutable binding.
                return (None, true);
            }
            (binding_req, false)
        }
        BindingOutputRequirementLookup::UnmatchedOutput => {
            // An output absent from the immutable binding cannot acquire any requirement.
            (None, true)
        }
    }
}

fn parse_execution_output_descriptor(
    val: &Value,
) -> Option<(ArtifactRef, Option<String>, Option<String>)> {
    let obj = val.as_object()?;
    let art_val = obj.get("artifact").unwrap_or(val);
    let aref = serde_json::from_value::<ArtifactRef>(art_val.clone()).ok()?;
    let req_id = obj
        .get("requirement_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let decl_path = obj
        .get("declared_path")
        .or_else(|| obj.get("path").filter(|_| obj.contains_key("artifact")))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    Some((aref, req_id, decl_path))
}

fn collect_execution_recorded_outputs<'a>(
    expected_exec_key: Option<&str>,
    exec_rec: &Value,
    record_kind: ExecutionRecordKind,
    artifacts: &ArtifactStore,
    lookup_record: &mut impl FnMut(&str, &str) -> Option<&'a Value>,
) -> Vec<(String, ArtifactRef, Option<String>, bool)> {
    let Ok(v2_receipt_opt) = load_authenticated_managed_v2_terminal_receipt(
        expected_exec_key,
        exec_rec,
        record_kind,
        artifacts,
        lookup_record,
    ) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    match exec_rec.get("outputs") {
        Some(Value::Object(map)) => {
            for (key, val) in map {
                if let Some((aref, req_opt, decl_path)) = parse_execution_output_descriptor(val) {
                    let (req_id, contradicted) = resolve_authoritative_output_requirement_id(
                        expected_exec_key,
                        exec_rec,
                        record_kind,
                        key,
                        decl_path.as_deref(),
                        req_opt,
                        lookup_record,
                    );
                    if let Some((ref receipt_doc, _)) = v2_receipt_opt
                        && !verify_output_descriptor_against_terminal_receipt(
                            receipt_doc,
                            key,
                            &aref,
                            decl_path.as_deref(),
                            req_id.as_deref(),
                            artifacts,
                        )
                    {
                        continue;
                    }
                    out.push((key.clone(), aref, req_id, contradicted));
                }
            }
        }
        Some(Value::Array(arr)) => {
            for entry in arr {
                let Some(obj) = entry.as_object() else {
                    continue;
                };
                let key = obj
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        obj.get("declared_path")
                            .or_else(|| obj.get("path"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    });
                let Some(output_key) = key else {
                    continue;
                };
                if let Some((aref, req_opt, decl_path)) = parse_execution_output_descriptor(entry) {
                    let (req_id, contradicted) = resolve_authoritative_output_requirement_id(
                        expected_exec_key,
                        exec_rec,
                        record_kind,
                        output_key,
                        decl_path.as_deref(),
                        req_opt,
                        lookup_record,
                    );
                    if let Some((ref receipt_doc, _)) = v2_receipt_opt
                        && !verify_output_descriptor_against_terminal_receipt(
                            receipt_doc,
                            output_key,
                            &aref,
                            decl_path.as_deref(),
                            req_id.as_deref(),
                            artifacts,
                        )
                    {
                        continue;
                    }
                    out.push((output_key.to_string(), aref, req_id, contradicted));
                }
            }
        }
        _ => {}
    }
    out
}

fn resolve_execution_log_artifact<'a>(
    expected_exec_key: Option<&str>,
    exec_rec: &Value,
    record_kind: ExecutionRecordKind,
    artifacts: &ArtifactStore,
    lookup_record: &mut impl FnMut(&str, &str) -> Option<&'a Value>,
) -> Option<ArtifactRef> {
    let aref = exec_rec
        .get("log_artifact")
        .or_else(|| exec_rec.pointer("/summary/log_artifact"))
        .and_then(|v| serde_json::from_value::<ArtifactRef>(v.clone()).ok())?;
    // P1-4: Propagate every receipt-loading failure instead of falling through on Err(()).
    match load_authenticated_managed_v2_terminal_receipt(
        expected_exec_key,
        exec_rec,
        record_kind,
        artifacts,
        lookup_record,
    ) {
        Ok(Some((receipt_doc, _))) => {
            let receipt_log = receipt_doc
                .get("log_artifact")
                .and_then(|v| serde_json::from_value::<ArtifactRef>(v.clone()).ok())?;
            if receipt_log != aref || artifacts.verify_any(&receipt_log).is_err() {
                return None;
            }
        }
        Ok(None) => {}
        Err(()) => return None,
    }
    Some(aref)
}

fn kill_child_process_group_and_reap(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        if let Ok(raw_pid) = i32::try_from(child.id())
            && let Some(pgid) = rustix::process::Pid::from_raw(raw_pid)
        {
            let _ = rustix::process::kill_process_group(pgid, rustix::process::Signal::KILL);
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Executes a subprocess in its own process group under one shared deadline covering BOTH process
/// exit and bounded stdout drainage (P2-1, P2-2), terminating the entire process group on timeout
/// or overflow and using non-blocking cancellable reads so detached descendants retaining stdout
/// can never block cleanup past the deadline.
pub fn run_command_with_bounded_stdout_deadline(
    cmd: &mut std::process::Command,
    timeout: std::time::Duration,
    max_stdout_bytes: usize,
) -> Option<(std::process::ExitStatus, Vec<u8>)> {
    use std::io::Read;
    use std::process::Stdio;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }

    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout_pipe = child.stdout.take()?;
    #[cfg(unix)]
    {
        // P2-2: Fail closed on EITHER fcntl_getfl or fcntl_setfl error so the stdout reader
        // can never silently remain in blocking mode.
        let Ok(flags) = rustix::fs::fcntl_getfl(&stdout_pipe) else {
            kill_child_process_group_and_reap(&mut child);
            return None;
        };
        if rustix::fs::fcntl_setfl(&stdout_pipe, flags | rustix::fs::OFlags::NONBLOCK).is_err() {
            kill_child_process_group_and_reap(&mut child);
            return None;
        }
    }
    let deadline = Instant::now() + timeout;
    let stop_reader = Arc::new(AtomicBool::new(false));
    let stop_reader_flag = Arc::clone(&stop_reader);
    let (tx, rx) = mpsc::channel::<Option<Vec<u8>>>();
    let reader_handle = std::thread::spawn(move || {
        let mut out = Vec::new();
        let mut buf = [0u8; 4096];
        let mut ok = true;
        loop {
            if stop_reader_flag.load(Ordering::Acquire) || Instant::now() >= deadline {
                ok = false;
                break;
            }
            match stdout_pipe.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if out.len().saturating_add(n) > max_stdout_bytes {
                        ok = false;
                        break;
                    }
                    out.extend_from_slice(&buf[..n]);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    let rem = deadline.saturating_duration_since(Instant::now());
                    if stop_reader_flag.load(Ordering::Acquire) || rem.is_zero() {
                        ok = false;
                        break;
                    }
                    std::thread::sleep(rem.min(Duration::from_millis(5)));
                }
                Err(_) => {
                    ok = false;
                    break;
                }
            }
        }
        drop(stdout_pipe);
        let _ = tx.send(ok.then_some(out));
    });

    let abort_and_cleanup = |stop_flag: &AtomicBool,
                             child_proc: &mut std::process::Child,
                             handle: std::thread::JoinHandle<()>| {
        stop_flag.store(true, Ordering::Release);
        kill_child_process_group_and_reap(child_proc);
        let _ = handle.join();
    };

    let mut reader_result: Option<Vec<u8>> = None;
    let status = loop {
        // P2-2: Monitor reader completion and overflow concurrently with child status and route
        // EVERY error/abort exit (including try_wait failures) through coordinated cleanup.
        if reader_result.is_none() {
            match rx.try_recv() {
                Ok(Some(bytes)) => {
                    reader_result = Some(bytes);
                }
                Ok(None) | Err(mpsc::TryRecvError::Disconnected) => {
                    abort_and_cleanup(&stop_reader, &mut child, reader_handle);
                    return None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Err(_) => {
                abort_and_cleanup(&stop_reader, &mut child, reader_handle);
                return None;
            }
            Ok(None) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    abort_and_cleanup(&stop_reader, &mut child, reader_handle);
                    return None;
                }
                if reader_result.is_none() {
                    match rx.recv_timeout(remaining.min(Duration::from_millis(10))) {
                        Ok(Some(bytes)) => {
                            reader_result = Some(bytes);
                        }
                        Ok(None) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                            abort_and_cleanup(&stop_reader, &mut child, reader_handle);
                            return None;
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                    }
                } else {
                    std::thread::sleep(remaining.min(Duration::from_millis(10)));
                }
            }
        }
    };

    if let Some(stdout_bytes) = reader_result {
        let _ = reader_handle.join();
        return Some((status, stdout_bytes));
    }
    let remaining = deadline.saturating_duration_since(Instant::now());
    match rx.recv_timeout(remaining) {
        Ok(Some(stdout_bytes)) => {
            let _ = reader_handle.join();
            Some((status, stdout_bytes))
        }
        Ok(None) | Err(_) => {
            abort_and_cleanup(&stop_reader, &mut child, reader_handle);
            None
        }
    }
}

fn count_pdf_pages_via_pdfinfo(bytes: &[u8]) -> Option<u64> {
    use std::collections::hash_map::RandomState;
    use std::hash::BuildHasher;
    use std::io::Write;
    use std::path::PathBuf;
    use std::process::Command;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    const PDFINFO_TIMEOUT_SECS: u64 = 30;
    const PDFINFO_MAX_STDOUT_BYTES: usize = 64 * 1024;

    struct TempPdfGuard(PathBuf);
    impl Drop for TempPdfGuard {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let pid = std::process::id();
    let salt = RandomState::new().hash_one((pid, nanos, bytes.len()));
    let tmp_path = std::env::temp_dir().join(format!(
        "exactory-pdfinfo-{pid:x}-{nanos:x}-{salt:016x}.pdf"
    ));
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut tmp_file = opts.open(&tmp_path).ok()?;
    let _guard = TempPdfGuard(tmp_path.clone());
    tmp_file.write_all(bytes).ok()?;
    tmp_file.flush().ok()?;
    drop(tmp_file);

    let mut cmd = Command::new("pdfinfo");
    cmd.arg(&tmp_path);
    let (status, stdout_bytes) = run_command_with_bounded_stdout_deadline(
        &mut cmd,
        Duration::from_secs(PDFINFO_TIMEOUT_SECS),
        PDFINFO_MAX_STDOUT_BYTES,
    )?;
    if !status.success() {
        return None;
    }
    let text = std::str::from_utf8(&stdout_bytes).ok()?;
    let mut pages_found: Option<u64> = None;
    for line in text.lines() {
        if let Some(rest) = line.trim().strip_prefix("Pages:") {
            if pages_found.is_some() {
                return None;
            }
            let count = rest.trim().parse::<u64>().ok()?;
            if count == 0 {
                return None;
            }
            pages_found = Some(count);
        }
    }
    pages_found
}

fn validate_evidence_locator(loc_obj: &Map<String, Value>, target: (Option<&str>, &[u8])) -> bool {
    let (media_opt, bytes) = target;
    let Some(kind) = loc_obj
        .get("kind")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return false;
    };
    match kind {
        "artifact" => loc_obj.len() == 1,
        "span" => {
            let Some(start) = loc_obj.get("start").and_then(Value::as_u64) else {
                return false;
            };
            let Some(end) = loc_obj.get("end").and_then(Value::as_u64) else {
                return false;
            };
            if start > end {
                return false;
            }
            let Some(sha) = loc_obj
                .get("sha256")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return false;
            };
            if validate_sha256_hex(sha).is_err() {
                return false;
            }
            if let Some(exc) = loc_obj.get("excerpt").filter(|v| !v.is_null()) {
                let Some(s) = exc.as_str() else {
                    return false;
                };
                if s.chars().count() > 200 {
                    return false;
                }
            }
            let Ok(text) = std::str::from_utf8(bytes) else {
                return false;
            };
            let Ok(start_idx) = usize::try_from(start) else {
                return false;
            };
            let Ok(end_idx) = usize::try_from(end) else {
                return false;
            };
            let chars: Vec<char> = text.chars().collect();
            if end_idx > chars.len() {
                return false;
            }
            let slice_str: String = chars[start_idx..end_idx].iter().collect();
            compute_sha256_hex(slice_str.as_bytes()) == sha
        }
        "text" => {
            let Some(start) = loc_obj.get("start").and_then(Value::as_u64) else {
                return false;
            };
            let Some(end) = loc_obj.get("end").and_then(Value::as_u64) else {
                return false;
            };
            if start > end {
                return false;
            }
            let Some(quote) = loc_obj.get("quote").and_then(Value::as_str) else {
                return false;
            };
            let Ok(text) = std::str::from_utf8(bytes) else {
                return false;
            };
            let Ok(start_idx) = usize::try_from(start) else {
                return false;
            };
            let Ok(end_idx) = usize::try_from(end) else {
                return false;
            };
            let chars: Vec<char> = text.chars().collect();
            if end_idx > chars.len() {
                return false;
            }
            let slice_str: String = chars[start_idx..end_idx].iter().collect();
            slice_str == quote
        }
        "json" => {
            let Some(ptr) = loc_obj.get("pointer").and_then(Value::as_str) else {
                return false;
            };
            if !ptr.is_empty() && !ptr.starts_with('/') {
                return false;
            }
            let Some(expected_val) = loc_obj.get("value") else {
                return false;
            };
            let Ok(doc) = serde_json::from_slice::<Value>(bytes) else {
                return false;
            };
            doc.pointer(ptr) == Some(expected_val)
        }
        "pdf" => {
            let Some(page_index) = loc_obj.get("page_index").and_then(Value::as_u64) else {
                return false;
            };
            if let Some(pp) = loc_obj.get("printed_page")
                && !pp.is_null()
                && pp.as_str().is_none()
            {
                return false;
            }
            let Some(region) = loc_obj.get("region").and_then(Value::as_array) else {
                return false;
            };
            if region.len() != 4 {
                return false;
            }
            let nums: Option<Vec<f64>> = region
                .iter()
                .map(|v| v.as_f64().filter(|n| n.is_finite()))
                .collect();
            let Some(r) = nums else {
                return false;
            };
            let (x, y, w, h) = (r[0], r[1], r[2], r[3]);
            if !(0.0..=1.0).contains(&x)
                || !(0.0..=1.0).contains(&y)
                || w <= 0.0
                || h <= 0.0
                || x + w > 1.0 + 1e-9
                || y + h > 1.0 + 1e-9
            {
                return false;
            }
            if !bytes.starts_with(b"%PDF-") {
                return false;
            }
            if let Some(mt) = media_opt
                && mt != "application/pdf"
            {
                return false;
            }
            let Some(page_count) = count_pdf_pages_via_pdfinfo(bytes) else {
                return false;
            };
            page_index < page_count
        }
        _ => false,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StructuredEvidenceKind {
    Result,
    Source,
    Reading,
    Artifact,
}

fn parse_structured_evidence_kind(
    item_obj: &Map<String, Value>,
) -> Result<Option<StructuredEvidenceKind>, ()> {
    let Some(kind_val) = item_obj.get("kind") else {
        return Ok(None);
    };
    let Some(raw) = kind_val.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
        return Err(());
    };
    match raw {
        "result" => Ok(Some(StructuredEvidenceKind::Result)),
        "source" => Ok(Some(StructuredEvidenceKind::Source)),
        "reading" => Ok(Some(StructuredEvidenceKind::Reading)),
        "artifact" => Ok(Some(StructuredEvidenceKind::Artifact)),
        _ => Err(()),
    }
}

struct ValidatedEvidenceBinding<'a> {
    bound_execution_output: Option<ResolvedExecutionOutput<'a>>,
}

fn collect_authoritative_source_artifacts(record: &Value) -> Vec<ArtifactRef> {
    let Some(obj) = record.as_object() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for field in ["original", "text", "response", "artifact", "pdf"] {
        if let Some(val) = obj.get(field).filter(|v| v.is_object())
            && let Ok(aref) = serde_json::from_value::<ArtifactRef>(val.clone())
        {
            out.push(aref);
        }
    }
    out
}

fn validate_source_link_evidence<'a>(
    item_obj: &Map<String, Value>,
    link_obj: &Map<String, Value>,
    artifacts: &ArtifactStore,
    lookup_record: &mut impl FnMut(&str, &str) -> Option<&'a Value>,
) -> Option<()> {
    // Reject contradictory top-level artifact and identifier aliases alongside link (P1-5, P1-6).
    for forbidden in [
        "artifact",
        "artifact_id",
        "sha256",
        "source_id",
        "version_id",
        "reading_id",
    ] {
        if item_obj.contains_key(forbidden) {
            return None;
        }
    }
    let source_id = parse_optional_strict_non_empty_str(link_obj, "source_id").ok()?;
    let version_id = parse_optional_strict_non_empty_str(link_obj, "version_id").ok()?;
    if source_id.is_none() && version_id.is_none() {
        return None;
    }

    // P1-4, P1-5, P1-6, P1-7: Resolve one authoritative source/version record, enforce exact
    // revision agreement (preserving explicit v1/v2 suffixes and legitimate work DOI bridges),
    // and verify link.artifact matches an authoritative artifact on that record.
    let authoritative_record: &'a Value = match (source_id, version_id) {
        (Some(sid), Some(vid)) => {
            let bridge_doi = lookup_record("work", vid)
                .and_then(|work| resolve_validated_work_doi_for_version(vid, work, vid));
            let src_rec = lookup_record("source", sid)?;
            if !matches_authoritative_record_exact_version_with_doi_bridge(
                Some(sid),
                src_rec,
                vid,
                bridge_doi.as_deref(),
            ) {
                return None;
            }
            if let Some(cap_rec) = lookup_record("fulltext_capture", vid)
                && let Some(cap_sid) = cap_rec
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                && cap_sid != sid
            {
                return None;
            }
            src_rec
        }
        (Some(sid), None) => lookup_record("source", sid)?,
        (None, Some(vid)) => {
            let bridge_doi = lookup_record("work", vid)
                .and_then(|work| resolve_validated_work_doi_for_version(vid, work, vid));
            if let Some(cap_rec) = lookup_record("fulltext_capture", vid) {
                if !matches_authoritative_record_exact_version_with_doi_bridge(
                    Some(vid),
                    cap_rec,
                    vid,
                    bridge_doi.as_deref(),
                ) {
                    return None;
                }
                cap_rec
            } else {
                let src_rec = lookup_record("source", vid)?;
                if !matches_authoritative_record_exact_version_with_doi_bridge(
                    Some(vid),
                    src_rec,
                    vid,
                    bridge_doi.as_deref(),
                ) {
                    return None;
                }
                src_rec
            }
        }
        (None, None) => return None,
    };

    let art_val = link_obj.get("artifact").filter(|v| v.is_object())?;
    let aref = serde_json::from_value::<ArtifactRef>(art_val.clone()).ok()?;
    let recorded_artifacts = collect_authoritative_source_artifacts(authoritative_record);
    if !recorded_artifacts.contains(&aref) {
        return None;
    }
    if crate::store::validate_sha256_hex(&aref.sha256).is_err()
        || crate::store::is_sealed_source_rel_path(&aref.path)
    {
        return None;
    }
    let bytes = artifacts.read_verified(&aref).ok()?;
    if let Some(loc_val) = link_obj.get("locator") {
        let loc_obj = loc_val.as_object()?;
        if !validate_evidence_locator(loc_obj, (Some(aref.media_type.as_str()), bytes.as_slice())) {
            return None;
        }
    }
    if let Some(top_loc) = item_obj.get("locator") {
        let loc_obj = top_loc.as_object()?;
        if !validate_evidence_locator(loc_obj, (Some(aref.media_type.as_str()), bytes.as_slice())) {
            return None;
        }
    }
    Some(())
}

fn validate_structured_evidence_item<'a>(
    item_obj: &Map<String, Value>,
    expected_cycle_id: &str,
    declared_exec_ids: &BTreeSet<String>,
    artifacts: &ArtifactStore,
    lookup_record: &mut impl FnMut(&str, &str) -> Option<&'a Value>,
) -> Option<ValidatedEvidenceBinding<'a>> {
    let _item_signals = inspect_evidence_object_signals(item_obj)?;
    let declared_kind = parse_structured_evidence_kind(item_obj).ok()?;

    // Enforce closed-kind dispatch, required fields, and forbidden aliases (P1-3).
    match declared_kind {
        Some(StructuredEvidenceKind::Result) => {
            for forbidden in ["reading_id", "link", "source_id", "version_id"] {
                if item_obj.contains_key(forbidden) {
                    return None;
                }
            }
            if !item_obj.contains_key("execution_id")
                || !item_obj.contains_key("output_id")
                || !item_obj.get("artifact").is_some_and(Value::is_object)
                || !item_obj.get("locator").is_some_and(Value::is_object)
            {
                return None;
            }
        }
        Some(StructuredEvidenceKind::Source) => {
            for forbidden in ["execution_id", "output_id"] {
                if item_obj.contains_key(forbidden) {
                    return None;
                }
            }
            if let Some(link_val) = item_obj.get("link") {
                let link_obj = link_val.as_object()?;
                validate_source_link_evidence(item_obj, link_obj, artifacts, lookup_record)?;
                return Some(ValidatedEvidenceBinding {
                    bound_execution_output: None,
                });
            }
            if !item_obj.contains_key("reading_id") {
                return None;
            }
        }
        Some(StructuredEvidenceKind::Reading) => {
            for forbidden in ["execution_id", "output_id", "link"] {
                if item_obj.contains_key(forbidden) {
                    return None;
                }
            }
            if !item_obj.contains_key("reading_id") {
                return None;
            }
        }
        Some(StructuredEvidenceKind::Artifact) => {
            for forbidden in ["execution_id", "output_id", "reading_id", "link"] {
                if item_obj.contains_key(forbidden) {
                    return None;
                }
            }
            if !item_obj.contains_key("artifact_id")
                && !item_obj.contains_key("artifact")
                && !item_obj.contains_key("sha256")
            {
                return None;
            }
        }
        None => {
            // Untagged legacy compatibility path: still requires an actual verified record or
            // CAS artifact binding (never bare numeric measurement alone).
            if item_obj.contains_key("link") {
                return None;
            }
        }
    }

    let is_result_evidence = declared_kind == Some(StructuredEvidenceKind::Result);
    let mut has_verified_binding = false;
    let mut resolved_exec: Option<(String, &'a Value, ExecutionRecordKind)> = None;

    if let Some(exec_val) = item_obj.get("execution_id") {
        let eid = exec_val.as_str().map(str::trim).filter(|s| !s.is_empty())?;
        match classify_cited_execution(expected_cycle_id, eid, artifacts, lookup_record) {
            CitedExecutionStanding::ManagedSuccess => {
                if !declared_exec_ids.is_empty() && !declared_exec_ids.contains(eid) {
                    return None;
                }
                let (exec_key, rec) = resolve_cited_managed_execution_record(eid, lookup_record)?;
                resolved_exec = Some((exec_key, rec, ExecutionRecordKind::Managed));
                if !is_result_evidence {
                    has_verified_binding = true;
                }
            }
            CitedExecutionStanding::ImportedSuccess => {
                if !declared_exec_ids.is_empty() && !declared_exec_ids.contains(eid) {
                    return None;
                }
                let rec = lookup_record("execution_result", eid)?;
                resolved_exec = Some((eid.to_string(), rec, ExecutionRecordKind::ImportedResult));
                if !is_result_evidence {
                    has_verified_binding = true;
                }
            }
            CitedExecutionStanding::InvalidOrFailed => return None,
        }
    }

    let mut resolved_output: Option<ResolvedExecutionOutput<'a>> = None;
    if item_obj.contains_key("output_id") {
        let oid = item_obj
            .get("output_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        let (exec_key, exec_rec, record_kind) = resolved_exec.as_ref()?;
        let recorded_outputs = collect_execution_recorded_outputs(
            Some(exec_key.as_str()),
            exec_rec,
            *record_kind,
            artifacts,
            lookup_record,
        );
        let (out_key, out_aref, req_id, req_contradicted) =
            recorded_outputs.into_iter().find(|(k, _, _, _)| k == oid)?;
        if crate::store::validate_sha256_hex(&out_aref.sha256).is_err()
            || crate::store::is_sealed_source_rel_path(&out_aref.path)
        {
            return None;
        }
        let bytes = artifacts.read_verified(&out_aref).ok()?;
        resolved_output = Some(ResolvedExecutionOutput {
            output_key: out_key,
            artifact: out_aref,
            requirement_id: req_id,
            requirement_contradicted: req_contradicted,
            bytes,
            execution_key: exec_key.clone(),
            execution_record: exec_rec,
            record_kind: *record_kind,
        });
        has_verified_binding = true;
    }

    if let Some(read_val) = item_obj.get("reading_id") {
        let rid = read_val.as_str().map(str::trim).filter(|s| !s.is_empty())?;
        let reading = lookup_record("reading", rid)?;
        if let Some(vid) = parse_optional_strict_non_empty_str(item_obj, "version_id").ok()?
            && !matches_exact_evidence_version_id(reading, vid)
        {
            return None;
        }
        if let Some(sid) = parse_optional_strict_non_empty_str(item_obj, "source_id").ok()? {
            let src_rec = lookup_record("source", sid)?;
            let read_vid = reading
                .get("version_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())?;
            if !matches_exact_evidence_version_id(src_rec, read_vid) {
                return None;
            }
        }
        has_verified_binding = true;
    }

    let mut artifact_id_str: Option<String> = None;
    let mut resolved_artifact_id: Option<ResolvedArtifactData> = None;
    if let Some(art_id_val) = item_obj.get("artifact_id") {
        let aid = art_id_val
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        let resolved = resolve_local_or_probe_artifact(aid, artifacts, lookup_record)?;
        artifact_id_str = Some(aid.to_string());
        resolved_artifact_id = Some(resolved);
        has_verified_binding = true;
    }

    let mut explicit_artifact_ref: Option<(ArtifactRef, Vec<u8>)> = None;
    if let Some(art_val) = item_obj.get("artifact") {
        match art_val {
            Value::Object(_) => {
                let aref = serde_json::from_value::<ArtifactRef>(art_val.clone()).ok()?;
                if crate::store::validate_sha256_hex(&aref.sha256).is_err()
                    || crate::store::is_sealed_source_rel_path(&aref.path)
                {
                    return None;
                }
                let bytes = artifacts.read_verified(&aref).ok()?;
                explicit_artifact_ref = Some((aref, bytes));
                has_verified_binding = true;
            }
            Value::String(s) => {
                if is_result_evidence {
                    return None;
                }
                let aid = s.trim();
                if aid.is_empty() {
                    return None;
                }
                if let Some(ref existing_aid) = artifact_id_str
                    && existing_aid != aid
                {
                    return None;
                }
                let resolved = resolve_local_or_probe_artifact(aid, artifacts, lookup_record)?;
                resolved_artifact_id = Some(resolved);
                has_verified_binding = true;
            }
            _ => return None,
        }
    }

    let mut bare_sha256: Option<String> = None;
    if let Some(sha_val) = item_obj.get("sha256") {
        let sha = sha_val.as_str().map(str::trim).filter(|s| !s.is_empty())?;
        let verified_size = artifacts.verify_digest(sha).ok()?;
        if let Some(size_val) = item_obj.get("size").filter(|v| !v.is_null())
            && size_val.as_u64() != Some(verified_size)
        {
            return None;
        }
        bare_sha256 = Some(sha.to_string());
        has_verified_binding = true;
    }

    // Cross-field artifact identity and digest alias consistency (P1-3).
    if let (Some((exp_aref, _)), Some(res_aid)) = (
        explicit_artifact_ref.as_ref(),
        resolved_artifact_id.as_ref(),
    ) {
        match res_aid {
            ResolvedArtifactData::Single(aid_aref, _) if aid_aref == exp_aref => {}
            _ => return None,
        }
    }
    if let Some(ref sha) = bare_sha256 {
        if let Some(ref out) = resolved_output
            && out.artifact.sha256 != *sha
        {
            return None;
        }
        if let Some((exp_aref, _)) = explicit_artifact_ref.as_ref()
            && exp_aref.sha256 != *sha
        {
            return None;
        }
        if let Some(res_aid) = resolved_artifact_id.as_ref() {
            match res_aid {
                ResolvedArtifactData::Single(aid_aref, _) if aid_aref.sha256 == *sha => {}
                _ => return None,
            }
        }
    }

    // Bind cited execution outputs strictly to the cited execution record (P1-3).
    let mut bound_execution_output: Option<ResolvedExecutionOutput<'a>> = None;
    if let Some(out) = resolved_output {
        if let Some((exp_aref, _)) = explicit_artifact_ref.as_ref()
            && *exp_aref != out.artifact
        {
            return None;
        }
        if let Some(res_aid) = resolved_artifact_id.as_ref() {
            match res_aid {
                ResolvedArtifactData::Single(aid_aref, _) if *aid_aref == out.artifact => {}
                _ => return None,
            }
        }
        bound_execution_output = Some(out);
    } else if let Some((exec_key, exec_rec, record_kind)) = resolved_exec {
        let recorded_outputs = collect_execution_recorded_outputs(
            Some(exec_key.as_str()),
            exec_rec,
            record_kind,
            artifacts,
            lookup_record,
        );
        let log_aref = resolve_execution_log_artifact(
            Some(exec_key.as_str()),
            exec_rec,
            record_kind,
            artifacts,
            lookup_record,
        );
        if let Some((exp_aref, exp_bytes)) = explicit_artifact_ref.as_ref() {
            if let Some((out_key, out_aref, req_id, req_contradicted)) = recorded_outputs
                .iter()
                .find(|(_, aref, _, _)| aref == exp_aref)
            {
                bound_execution_output = Some(ResolvedExecutionOutput {
                    output_key: out_key.clone(),
                    artifact: out_aref.clone(),
                    requirement_id: req_id.clone(),
                    requirement_contradicted: *req_contradicted,
                    bytes: exp_bytes.clone(),
                    execution_key: exec_key.clone(),
                    execution_record: exec_rec,
                    record_kind,
                });
            } else if log_aref.as_ref() != Some(exp_aref) {
                return None;
            }
        } else if let Some(res_aid) = resolved_artifact_id.as_ref() {
            match res_aid {
                ResolvedArtifactData::Single(aid_aref, aid_bytes) => {
                    if let Some((out_key, out_aref, req_id, req_contradicted)) = recorded_outputs
                        .iter()
                        .find(|(_, aref, _, _)| aref == aid_aref)
                    {
                        bound_execution_output = Some(ResolvedExecutionOutput {
                            output_key: out_key.clone(),
                            artifact: out_aref.clone(),
                            requirement_id: req_id.clone(),
                            requirement_contradicted: *req_contradicted,
                            bytes: aid_bytes.clone(),
                            execution_key: exec_key.clone(),
                            execution_record: exec_rec,
                            record_kind,
                        });
                    } else if log_aref.as_ref() != Some(aid_aref) {
                        return None;
                    }
                }
                ResolvedArtifactData::Multiple => return None,
            }
        } else if let Some(ref sha) = bare_sha256 {
            if let Some((out_key, out_aref, req_id, req_contradicted)) = recorded_outputs
                .iter()
                .find(|(_, aref, _, _)| aref.sha256 == *sha)
            {
                let bytes = artifacts.read_verified(out_aref).ok()?;
                bound_execution_output = Some(ResolvedExecutionOutput {
                    output_key: out_key.clone(),
                    artifact: out_aref.clone(),
                    requirement_id: req_id.clone(),
                    requirement_contradicted: *req_contradicted,
                    bytes,
                    execution_key: exec_key.clone(),
                    execution_record: exec_rec,
                    record_kind,
                });
            } else if log_aref.as_ref().map(|a| a.sha256.as_str()) != Some(sha.as_str()) {
                return None;
            }
        }
    }

    if is_result_evidence && bound_execution_output.is_none() {
        return None;
    }

    // P1-3: Never accept any locator without actual verified target bytes.
    if item_obj.contains_key("locator") {
        let loc_obj = item_obj.get("locator").and_then(Value::as_object)?;
        let bare_bytes_holder = if bound_execution_output.is_none()
            && explicit_artifact_ref.is_none()
            && !matches!(
                resolved_artifact_id,
                Some(ResolvedArtifactData::Single(_, _))
            ) {
            match bare_sha256.as_deref() {
                Some(sha) => Some(artifacts.read_verified_digest(sha).ok()?),
                None => None,
            }
        } else {
            None
        };
        let target: (Option<&str>, &[u8]) = if let Some(ref out) = bound_execution_output {
            (Some(out.artifact.media_type.as_str()), out.bytes.as_slice())
        } else if let Some((aref, bytes)) = explicit_artifact_ref.as_ref() {
            (Some(aref.media_type.as_str()), bytes.as_slice())
        } else if let Some(ResolvedArtifactData::Single(aref, bytes)) =
            resolved_artifact_id.as_ref()
        {
            (Some(aref.media_type.as_str()), bytes.as_slice())
        } else {
            let bytes = bare_bytes_holder.as_deref()?;
            (None, bytes)
        };
        if !validate_evidence_locator(loc_obj, target) {
            return None;
        }
    }

    let _ = bound_execution_output.as_ref().map(|o| &o.output_key);
    has_verified_binding.then_some(ValidatedEvidenceBinding {
        bound_execution_output,
    })
}

fn validate_structured_evidence_array<'a>(
    arr: &[Value],
    expected_cycle_id: &str,
    declared_exec_ids: &BTreeSet<String>,
    artifacts: &ArtifactStore,
    lookup_record: &mut impl FnMut(&str, &str) -> Option<&'a Value>,
) -> Option<Vec<ValidatedEvidenceBinding<'a>>> {
    if arr.is_empty() {
        return None;
    }
    let mut bindings = Vec::with_capacity(arr.len());
    for item in arr {
        let item_obj = item.as_object()?;
        let bound = validate_structured_evidence_item(
            item_obj,
            expected_cycle_id,
            declared_exec_ids,
            artifacts,
            lookup_record,
        )?;
        bindings.push(bound);
    }
    Some(bindings)
}

const POSITIVE_EVIDENCE_STATUSES: &[&str] = &[
    "passed",
    "pass",
    "verified",
    "completed",
    "ok",
    "succeeded",
    "success",
    "supported",
    "confirmed",
    "valid",
    "resolved",
    "accepted",
    "true",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct EvidenceObjectSignals {
    has_explicit_positive: bool,
    has_numeric_measurement: bool,
}

fn inspect_evidence_object_signals(obj: &Map<String, Value>) -> Option<EvidenceObjectSignals> {
    let mut signals = EvidenceObjectSignals {
        has_explicit_positive: false,
        has_numeric_measurement: false,
    };
    for pos_key in ["ok", "passed", "success", "valid"] {
        match parse_strict_optional_bool(obj, pos_key) {
            Ok(Some(true)) => signals.has_explicit_positive = true,
            Ok(Some(false)) | Err(()) => return None,
            Ok(None) => {}
        }
    }
    for neg_key in ["is_buggy", "buggy", "failed", "invalid", "timed_out"] {
        match parse_strict_optional_bool(obj, neg_key) {
            Ok(Some(true)) | Err(()) => return None,
            Ok(Some(false) | None) => {}
        }
    }
    if let Some(err_val) = obj.get("error").filter(|v| !v.is_null()) {
        let benign_error = match err_val {
            Value::Bool(false) => true,
            Value::String(s) => s.trim().is_empty(),
            _ => false,
        };
        if !benign_error {
            return None;
        }
    }
    for status_key in ["status", "outcome", "disposition", "verdict"] {
        if let Some(st_val) = obj.get(status_key) {
            let st_str = st_val.as_str().map(str::trim).filter(|s| !s.is_empty())?;
            let lower = st_str.to_ascii_lowercase();
            if NON_POSITIVE_OBJECTIVE_STATUSES.contains(&lower.as_str())
                || !POSITIVE_EVIDENCE_STATUSES.contains(&lower.as_str())
            {
                return None;
            }
            signals.has_explicit_positive = true;
        }
    }
    match parse_strict_exit_status_pair(obj) {
        Ok(Some(0)) => signals.has_explicit_positive = true,
        Ok(None) => {}
        Ok(Some(_)) | Err(()) => return None,
    }
    for key in DECLARED_MEASUREMENT_KEYS {
        if let Some(v) = obj.get(*key)
            && v.as_f64().is_some_and(f64::is_finite)
        {
            signals.has_numeric_measurement = true;
            break;
        }
    }
    if let Some(metrics_val) = obj.get("metrics") {
        let m_obj = metrics_val.as_object()?;
        if !m_obj.is_empty()
            && m_obj
                .iter()
                .all(|(mk, mv)| !mk.trim().is_empty() && mv.as_f64().is_some_and(f64::is_finite))
        {
            signals.has_numeric_measurement = true;
        } else {
            return None;
        }
    }
    Some(signals)
}

fn is_positive_assessment_result_object_with_lookup<'a>(
    res_obj: &Map<String, Value>,
    expected_cycle_id: &str,
    declared_exec_ids: &BTreeSet<String>,
    artifacts: &ArtifactStore,
    lookup_record: &mut impl FnMut(&str, &str) -> Option<&'a Value>,
) -> bool {
    if res_obj.is_empty() {
        return false;
    }
    let Some(signals) = inspect_evidence_object_signals(res_obj) else {
        return false;
    };
    let mut has_structured_evidence = false;
    if let Some(ev_val) = res_obj.get("evidence").filter(|v| !v.is_null()) {
        let Some(arr) = ev_val.as_array() else {
            return false;
        };
        if validate_structured_evidence_array(
            arr,
            expected_cycle_id,
            declared_exec_ids,
            artifacts,
            lookup_record,
        )
        .is_none()
        {
            return false;
        }
        if res_obj
            .get("statement")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
        {
            has_structured_evidence = true;
        }
    }
    signals.has_explicit_positive || signals.has_numeric_measurement || has_structured_evidence
}

fn is_imported_execution_result_successful<'a>(
    expected_cycle_id: &str,
    trimmed: &str,
    lookup_record: &mut impl FnMut(&str, &str) -> Option<&'a Value>,
) -> bool {
    let Some(imported) = lookup_record("execution_result", trimmed) else {
        return false;
    };
    let Some(imp_obj) = imported.as_object() else {
        return false;
    };
    if imp_obj
        .get("cycle_id")
        .and_then(Value::as_str)
        .map(str::trim)
        != Some(expected_cycle_id)
    {
        return false;
    }
    if !lookup_record("cycle", expected_cycle_id).is_some_and(is_valid_cycle_record) {
        return false;
    }
    if imported
        .pointer("/origin/kind")
        .and_then(Value::as_str)
        .map(str::trim)
        != Some("imported")
        || imp_obj
            .get("provenance")
            .and_then(Value::as_str)
            .map(str::trim)
            != Some("imported_result")
    {
        return false;
    }
    if imp_obj.get("status").and_then(Value::as_str).map(str::trim) != Some("completed") {
        return false;
    }
    if inspect_evidence_object_signals(imp_obj).is_none() {
        return false;
    }
    // Require strict typed agreement across both exit_code and returncode, resolving to 0 (P1-5, P1-D).
    matches!(parse_strict_exit_status_pair(imp_obj), Ok(Some(0)))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CitedExecutionStanding {
    ManagedSuccess,
    ImportedSuccess,
    InvalidOrFailed,
}

fn classify_cited_execution<'a>(
    expected_cycle_id: &str,
    eid: &str,
    artifacts: &ArtifactStore,
    lookup_record: &mut impl FnMut(&str, &str) -> Option<&'a Value>,
) -> CitedExecutionStanding {
    let trimmed = eid.trim();
    if trimmed.is_empty() {
        return CitedExecutionStanding::InvalidOrFailed;
    }
    if let Some(ok) =
        is_managed_execution_successful(expected_cycle_id, trimmed, artifacts, lookup_record)
    {
        return if ok {
            CitedExecutionStanding::ManagedSuccess
        } else {
            CitedExecutionStanding::InvalidOrFailed
        };
    }
    if is_imported_execution_result_successful(expected_cycle_id, trimmed, lookup_record) {
        return CitedExecutionStanding::ImportedSuccess;
    }
    CitedExecutionStanding::InvalidOrFailed
}

fn is_validity_check_claiming_passed(chk_obj: &Map<String, Value>) -> bool {
    let Some(signals) = inspect_evidence_object_signals(chk_obj) else {
        return false;
    };
    if let Some(st_str) = chk_obj
        .get("status")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && !matches!(st_str.to_ascii_lowercase().as_str(), "passed" | "verified")
    {
        return false;
    }
    signals.has_explicit_positive
}

fn is_positive_validity_check_object_with_lookup<'a>(
    chk_obj: &Map<String, Value>,
    expected_cycle_id: &str,
    declared_exec_ids: &BTreeSet<String>,
    plan_ctx: &AssessmentPlanContext<'_>,
    lookup_record: &mut impl FnMut(&str, &str) -> Option<&'a Value>,
) -> bool {
    let artifacts = plan_ctx.artifacts;
    if !is_validity_check_claiming_passed(chk_obj) {
        return false;
    }
    let declared_req_id = if chk_obj.contains_key("requirement_id") {
        let Some(rid) = chk_obj
            .get("requirement_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return false;
        };
        Some(rid)
    } else {
        None
    };

    let mut bound_outputs: Vec<ResolvedExecutionOutput<'a>> = Vec::new();
    if let Some(ev_val) = chk_obj.get("evidence").filter(|v| !v.is_null()) {
        if let Some(arr) = ev_val.as_array() {
            let Some(bindings) = validate_structured_evidence_array(
                arr,
                expected_cycle_id,
                declared_exec_ids,
                artifacts,
                lookup_record,
            ) else {
                return false;
            };
            for b in bindings {
                if let Some(out) = b.bound_execution_output {
                    bound_outputs.push(out);
                }
            }
        } else if let Some(ev_obj) = ev_val.as_object() {
            let Some(b) = validate_structured_evidence_item(
                ev_obj,
                expected_cycle_id,
                declared_exec_ids,
                artifacts,
                lookup_record,
            ) else {
                return false;
            };
            if let Some(out) = b.bound_execution_output {
                bound_outputs.push(out);
            }
        } else {
            return false;
        }
    } else if chk_obj.contains_key("execution_id") {
        let Some(b) = validate_structured_evidence_item(
            chk_obj,
            expected_cycle_id,
            declared_exec_ids,
            artifacts,
            lookup_record,
        ) else {
            return false;
        };
        if let Some(out) = b.bound_execution_output {
            bound_outputs.push(out);
        }
    } else {
        return false;
    }

    if bound_outputs.is_empty() {
        return false;
    }

    // P1-2: Resolve the authoritative governing prospective plan per cited execution,
    // rejecting contradictory ownership, ambiguity, and post-hoc requirement substitution.
    let cycle_rec = lookup_record("cycle", expected_cycle_id);
    let mut has_matching_validation_output = false;
    for out in &bound_outputs {
        if out.requirement_contradicted {
            return false;
        }
        let Some(out_req_id) = out.requirement_id.as_deref() else {
            return false;
        };
        if let Some(req_id) = declared_req_id
            && out_req_id != req_id
        {
            return false;
        }
        let Some(exec_planned_reqs) = resolve_planned_requirements_for_execution(
            expected_cycle_id,
            cycle_rec,
            plan_ctx,
            ExecutionRecordRef {
                key: Some(out.execution_key.as_str()),
                record: out.execution_record,
                kind: out.record_kind,
            },
            lookup_record,
        ) else {
            return false;
        };
        if exec_planned_reqs.validation_ids.is_empty()
            || !exec_planned_reqs.is_unambiguous_validation_id(out_req_id)
        {
            return false;
        }
        has_matching_validation_output = true;
    }
    has_matching_validation_output
}

fn is_valid_positive_assessment_with_lookup<'a>(
    assessment: &Value,
    expected_cycle_id: &str,
    plan_ctx: &AssessmentPlanContext<'_>,
    mut lookup_record: impl FnMut(&str, &str) -> Option<&'a Value>,
) -> bool {
    let artifacts = plan_ctx.artifacts;
    if assessment
        .get("cycle_id")
        .and_then(Value::as_str)
        .map(str::trim)
        != Some(expected_cycle_id)
    {
        return false;
    }
    let Some(disp) = assessment
        .get("disposition")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return false;
    };
    if !POSITIVE_ASSESSMENT_DISPOSITIONS.contains(&disp.to_ascii_lowercase().as_str()) {
        return false;
    }
    if let Some(obj_status) = assessment
        .get("objective_status")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && NON_POSITIVE_OBJECTIVE_STATUSES.contains(&obj_status.to_ascii_lowercase().as_str())
    {
        return false;
    }
    let mut has_verified_managed_execution = false;
    let mut declared_exec_ids: BTreeSet<String> = BTreeSet::new();
    if let Some(raw_exec_ids) = assessment.get("execution_ids").filter(|v| !v.is_null()) {
        let Some(exec_ids) = raw_exec_ids.as_array() else {
            return false;
        };
        for item in exec_ids {
            let Some(eid) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                return false;
            };
            match classify_cited_execution(expected_cycle_id, eid, artifacts, &mut lookup_record) {
                CitedExecutionStanding::ManagedSuccess => {
                    has_verified_managed_execution = true;
                    declared_exec_ids.insert(eid.to_string());
                }
                CitedExecutionStanding::ImportedSuccess => {
                    declared_exec_ids.insert(eid.to_string());
                }
                CitedExecutionStanding::InvalidOrFailed => {
                    return false;
                }
            }
        }
    }
    let mut has_positive_result = false;
    if let Some(res_val) = assessment.get("result").filter(|v| !v.is_null()) {
        let Some(res_obj) = res_val.as_object() else {
            return false;
        };
        if !is_positive_assessment_result_object_with_lookup(
            res_obj,
            expected_cycle_id,
            &declared_exec_ids,
            artifacts,
            &mut lookup_record,
        ) {
            return false;
        }
        has_positive_result = true;
    }
    let mut has_positive_validity = false;
    if let Some(vc_val) = assessment.get("validity_checks").filter(|v| !v.is_null()) {
        if let Some(checks) = vc_val.as_array() {
            if checks.is_empty() {
                return false;
            }
            for chk in checks {
                let Some(chk_obj) = chk.as_object() else {
                    return false;
                };
                if !is_positive_validity_check_object_with_lookup(
                    chk_obj,
                    expected_cycle_id,
                    &declared_exec_ids,
                    plan_ctx,
                    &mut lookup_record,
                ) {
                    return false;
                }
            }
            has_positive_validity = true;
        } else if let Some(vc_obj) = vc_val.as_object() {
            if !is_positive_validity_check_object_with_lookup(
                vc_obj,
                expected_cycle_id,
                &declared_exec_ids,
                plan_ctx,
                &mut lookup_record,
            ) {
                return false;
            }
            has_positive_validity = true;
        } else if vc_val.as_bool() == Some(true) {
            // Historical boolean validity_checks=true is tolerated for replay compatibility
            // when another verified evidence representation is present, but grants zero
            // standalone readiness credit (P1-4).
        } else {
            return false;
        }
    }
    // Require at least one positively validated evidence representation (P1-B, P1-C, P1-5, P1-2, P1-4).
    // Imported execution_result entries are validated when cited, but cannot substitute on
    // their own for structured assessment result, verified validity_checks, or a full managed execution.
    has_positive_result || has_positive_validity || has_verified_managed_execution
}

fn is_valid_positive_assessment_record(
    snap: &StoreSnapshot,
    artifacts: &ArtifactStore,
    assessment: &Value,
    expected_cycle_id: &str,
) -> bool {
    let plans = snap.list_kind("cycle_plan");
    let admissions = snap.list_kind("execution_admission");
    let plan_ctx = AssessmentPlanContext {
        plans: &plans,
        admissions: &admissions,
        events: &snap.events,
        artifacts,
    };
    is_valid_positive_assessment_with_lookup(
        assessment,
        expected_cycle_id,
        &plan_ctx,
        |kind, id| snap.get_record(kind, id),
    )
}

fn verify_checkpoint_evidence_artifacts(
    artifacts: &ArtifactStore,
    cp_obj: &Map<String, Value>,
) -> CoreResult<bool> {
    let Some(ev_val) = cp_obj.get("evidence_artifacts").filter(|v| !v.is_null()) else {
        return Ok(false);
    };
    let arr = ev_val.as_array().ok_or_else(|| {
        CoreError::Validation(
            "checkpoint_invalid: evidence_artifacts must be a non-empty array of ArtifactRef objects".into(),
        )
    })?;
    if arr.is_empty() {
        return Err(CoreError::Validation(
            "checkpoint_invalid: evidence_artifacts must not be empty".into(),
        ));
    }
    for (idx, item) in arr.iter().enumerate() {
        let aref: ArtifactRef = serde_json::from_value(item.clone()).map_err(|e| {
            CoreError::Validation(format!(
                "checkpoint_invalid: evidence_artifacts[{idx}] is not a valid ArtifactRef: {e}"
            ))
        })?;
        let _ = artifacts.read_verified(&aref).map_err(|e| {
            CoreError::Validation(format!(
                "checkpoint_evidence_missing: evidence_artifacts[{idx}] failed CAS verification: {e}"
            ))
        })?;
    }
    Ok(true)
}

fn has_valid_checkpoint(snap: &StoreSnapshot, artifacts: &ArtifactStore) -> bool {
    snap.records.get("checkpoint").is_some_and(|map| {
        map.values().any(|cp| {
            let Some(cp_obj) = cp.value.as_object() else {
                return false;
            };
            let status_opt = cp_obj
                .get("status")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let positive_marker = match status_opt {
                Some(status) => POSITIVE_CHECKPOINT_STATUSES.contains(&status),
                None => cp_obj.get("select_for_readiness").and_then(Value::as_bool) == Some(true),
            };
            if !positive_marker {
                return false;
            }
            // Never accept self-declared status or unresolved string IDs without resolving real records/artifacts (P1-K).
            let Some(cycle_id) = cp_obj
                .get("cycle_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return false;
            };
            let Some(cycle) = snap.get_record("cycle", cycle_id) else {
                return false;
            };
            if !is_valid_cycle_record(cycle) {
                return false;
            }
            let assessment_id_opt = cp_obj
                .get("assessment_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(aid) = assessment_id_opt {
                return snap.get_record("cycle_assessment", aid).is_some_and(|ass| {
                    is_valid_positive_assessment_record(snap, artifacts, ass, cycle_id)
                });
            }
            verify_checkpoint_evidence_artifacts(artifacts, cp_obj).unwrap_or(false)
        })
    })
}

fn has_valid_direction_decision(snap: &StoreSnapshot) -> bool {
    let has_valid_cycle = snap
        .records
        .get("cycle")
        .is_some_and(|map| map.values().any(|cyc| is_valid_cycle_record(&cyc.value)));
    if has_valid_cycle {
        return true;
    }
    snap.records.get("workspace_decision").is_some_and(|map| {
        map.values().any(|dec| {
            dec.value
                .get("decision")
                .or_else(|| dec.value.get("action"))
                .and_then(Value::as_str)
                .map(str::trim)
                .is_some_and(|outcome| POSITIVE_DIRECTION_OUTCOMES.contains(&outcome))
        })
    })
}

fn validate_publication_bundle_record(bundle: &Value) -> CoreResult<()> {
    let obj = require_object(bundle, "publication_bundle payload")?;
    let _id = require_non_empty_str(obj, "id")?;
    let mut has_valid_content = false;
    if let Some(dig_val) = obj.get("digest").filter(|v| !v.is_null()) {
        let dig = dig_val
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CoreError::Validation(
                    "publication_bundle_invalid: 'digest' must be a valid 64-hex SHA-256 string"
                        .into(),
                )
            })?;
        validate_sha256_hex(dig)?;
        has_valid_content = true;
    }
    if let Some(files_val) = obj.get("files").filter(|v| !v.is_null()) {
        let files_map = files_val.as_object().ok_or_else(|| {
            CoreError::Validation(
                "publication_bundle_invalid: 'files' must be a non-empty JSON object".into(),
            )
        })?;
        if files_map.is_empty() {
            return Err(CoreError::Validation(
                "publication_bundle_invalid: 'files' must not be empty".into(),
            ));
        }
        for (fname, fval) in files_map {
            if fname.trim().is_empty() {
                return Err(CoreError::Validation(
                    "publication_bundle_invalid: 'files' keys must be non-empty".into(),
                ));
            }
            if let Some(sha_str) = fval.as_str() {
                validate_sha256_hex(sha_str.trim())?;
            } else if let Some(fobj) = fval.as_object() {
                let art_val = fobj.get("artifact").unwrap_or(fval);
                let sha = art_val
                    .get("sha256")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .ok_or_else(|| {
                        CoreError::Validation(format!(
                            "publication_bundle_invalid: files['{fname}'] must be a 64-hex SHA-256 string or ArtifactRef object"
                        ))
                    })?;
                validate_sha256_hex(sha)?;
            } else {
                return Err(CoreError::Validation(format!(
                    "publication_bundle_invalid: files['{fname}'] has unsupported value"
                )));
            }
        }
        has_valid_content = true;
    }
    if let Some(units_val) = obj.get("units").filter(|v| !v.is_null()) {
        let units_arr = units_val.as_array().ok_or_else(|| {
            CoreError::Validation(
                "publication_bundle_invalid: 'units' must be a non-empty array".into(),
            )
        })?;
        if units_arr.is_empty() {
            return Err(CoreError::Validation(
                "publication_bundle_invalid: 'units' must not be empty".into(),
            ));
        }
        for (idx, u) in units_arr.iter().enumerate() {
            let uobj = u.as_object().ok_or_else(|| {
                CoreError::Validation(format!(
                    "publication_bundle_invalid: units[{idx}] must be a JSON object"
                ))
            })?;
            let has_id_or_path = uobj
                .get("id")
                .or_else(|| uobj.get("path"))
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            if !has_id_or_path {
                return Err(CoreError::Validation(format!(
                    "publication_bundle_invalid: units[{idx}] requires non-empty 'id' or 'path'"
                )));
            }
        }
        has_valid_content = true;
    }
    if !has_valid_content {
        return Err(CoreError::Validation(
            "publication_bundle_invalid: payload requires non-empty validated 'files', non-empty 'units', or a 64-hex SHA-256 'digest'".into(),
        ));
    }
    Ok(())
}

fn has_matching_bundle_selection(snap: &StoreSnapshot) -> bool {
    // Resolve the CURRENT active selection (matching `draft package`) rather than any historical selection (P1-K).
    let Some(sel) = snap
        .get_record("bundle_selection", "active")
        .or_else(|| snap.find_latest_record("bundle_selection"))
    else {
        return false;
    };
    let Some(bundle_id) = sel
        .get("bundle_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return false;
    };
    let Some(bundle) = snap.get_record("publication_bundle", bundle_id) else {
        return false;
    };
    if validate_publication_bundle_record(bundle).is_err() {
        return false;
    }
    if let Some(sel_dig) = sel
        .get("digest")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if validate_sha256_hex(sel_dig).is_err() {
            return false;
        }
        if let Some(bundle_dig) = bundle
            .get("digest")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && bundle_dig != sel_dig
        {
            return false;
        }
    }
    true
}

pub fn record_cycle(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_object(&payload, "cycle payload")?;
    let _id = require_non_empty_str(obj, "id")?;
    let has_substance = parse_optional_non_empty_str(obj, "hypothesis")?.is_some()
        || parse_optional_non_empty_str(obj, "question")?.is_some()
        || obj.get("objective").is_some_and(Value::is_object);
    if !has_substance {
        return Err(CoreError::Validation(
            "cycle payload requires 'hypothesis', 'question', or an 'objective' object".into(),
        ));
    }
    put_named_record(
        workspace,
        "cycle.record",
        "cycle",
        payload,
        expected_revision,
        request_id,
    )
}

pub fn record_checkpoint(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_object(&payload, "checkpoint payload")?;
    let id = require_non_empty_str(obj, "id")?.to_string();
    let cycle_id = require_non_empty_str(obj, "cycle_id")?.to_string();
    if let Some(status) = parse_optional_non_empty_str(obj, "status")? {
        const ALL_CHECKPOINT_STATUSES: &[&str] = &[
            "valid",
            "accepted",
            "passed",
            "approved",
            "verified",
            "completed",
            "pending",
            "failed",
            "invalidated",
            "rejected",
        ];
        if !ALL_CHECKPOINT_STATUSES.contains(&status.as_str()) {
            return Err(CoreError::Validation(format!(
                "invalid checkpoint status '{status}' (expected one of: {})",
                ALL_CHECKPOINT_STATUSES.join(", ")
            )));
        }
    }
    let is_positive_checkpoint = obj
        .get("status")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| POSITIVE_CHECKPOINT_STATUSES.contains(&s))
        .unwrap_or_else(|| obj.get("select_for_readiness").and_then(Value::as_bool) == Some(true));
    let assessment_id_opt = parse_optional_non_empty_str(obj, "assessment_id")?;
    let store = ResearchStore::open(workspace, false)?;
    let artifacts = store.build_artifact_store();
    let has_verified_artifacts = verify_checkpoint_evidence_artifacts(&artifacts, obj)?;
    // Unresolved/non-positive checkpoints may omit assessment_id and evidence_artifacts (P2-4);
    // validated or readiness-selected checkpoints require positive evidence (P1-8).
    if is_positive_checkpoint && assessment_id_opt.is_none() && !has_verified_artifacts {
        return Err(CoreError::Validation(
            "checkpoint_evidence_required: positive or readiness-selected checkpoint requires resolved 'assessment_id' or verified 'evidence_artifacts'".into(),
        ));
    }
    store.mutate(
        "checkpoint.record",
        payload.clone(),
        expected_revision,
        request_id,
        |tx| {
            let cycle = tx.get_record("cycle", &cycle_id).ok_or_else(|| {
                CoreError::Validation(format!(
                    "checkpoint_cycle_missing: cycle '{cycle_id}' does not exist"
                ))
            })?;
            if !is_valid_cycle_record(cycle) {
                return Err(CoreError::Validation(format!(
                    "checkpoint_cycle_invalid: cycle '{cycle_id}' is not in a valid active state"
                )));
            }
            if let Some(ref aid) = assessment_id_opt {
                let ass = tx
                    .get_record("cycle_assessment", aid)
                    .cloned()
                    .ok_or_else(|| {
                        CoreError::Validation(format!(
                            "checkpoint_assessment_missing: cycle_assessment '{aid}' does not exist"
                        ))
                    })?;
                if ass.get("cycle_id").and_then(Value::as_str).map(str::trim)
                    != Some(cycle_id.as_str())
                {
                    return Err(CoreError::Validation(format!(
                        "checkpoint_assessment_mismatch: cycle_assessment '{aid}' does not belong to cycle '{cycle_id}'"
                    )));
                }
                let plans = tx.list_kind("cycle_plan");
                let admissions = tx.list_kind("execution_admission");
                let plan_ctx = AssessmentPlanContext {
                    plans: &plans,
                    admissions: &admissions,
                    events: tx.events(),
                    artifacts: &artifacts,
                };
                if is_positive_checkpoint
                    && !is_valid_positive_assessment_with_lookup(
                        &ass,
                        &cycle_id,
                        &plan_ctx,
                        |kind, key| tx.get_record(kind, key),
                    )
                {
                    let has_result_evidence_failure = ass
                        .get("result")
                        .and_then(Value::as_object)
                        .is_some_and(|res_obj| {
                            let declared_exec_ids = ass
                                .as_object()
                                .map(collect_declared_execution_ids)
                                .unwrap_or_default();
                            res_obj.get("evidence").is_some_and(|v| !v.is_null())
                                && !is_positive_assessment_result_object_with_lookup(
                                    res_obj,
                                    &cycle_id,
                                    &declared_exec_ids,
                                    &artifacts,
                                    &mut |kind, key| tx.get_record(kind, key),
                                )
                        });
                    if has_result_evidence_failure {
                        return Err(CoreError::Validation(format!(
                            "result_evidence_mismatch: checkpoint_assessment_not_positive: positive checkpoint '{id}' cites cycle_assessment '{aid}' whose structured result evidence failed verification"
                        )));
                    }
                    return Err(CoreError::Validation(format!(
                        "checkpoint_assessment_not_positive: positive checkpoint '{id}' cannot cite non-positive or failed cycle_assessment '{aid}'"
                    )));
                }
            }
            tx.put_record("checkpoint", &id, payload.clone())?;
            Ok(payload)
        },
    )
}

pub fn record_publication_bundle(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    validate_publication_bundle_record(&payload)?;
    put_named_record(
        workspace,
        "publication.bundle",
        "publication_bundle",
        payload,
        expected_revision,
        request_id,
    )
}

pub fn record_bundle_selection(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = require_object(&payload, "bundle_selection payload")?;
    let id = require_non_empty_str(obj, "id")?.to_string();
    let bundle_id = require_non_empty_str(obj, "bundle_id")?.to_string();
    let sel_digest = parse_optional_non_empty_str(obj, "digest")?;
    if let Some(ref dig) = sel_digest {
        validate_sha256_hex(dig)?;
    }
    let store = ResearchStore::open(workspace, false)?;
    store.mutate(
        "publication.select",
        payload.clone(),
        expected_revision,
        request_id,
        |tx| {
            let bundle = tx.get_record("publication_bundle", &bundle_id).ok_or_else(|| {
                CoreError::Validation(format!(
                    "unknown_publication_bundle: publication_bundle '{bundle_id}' does not exist"
                ))
            })?;
            validate_publication_bundle_record(bundle)?;
            if let (Some(sd), Some(bd)) = (
                sel_digest.as_deref(),
                bundle
                    .get("digest")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
            ) && sd != bd
            {
                return Err(CoreError::Validation(format!(
                    "bundle_digest_mismatch: selection digest '{sd}' differs from publication_bundle '{bundle_id}' digest '{bd}'"
                )));
            }
            tx.put_record("bundle_selection", &id, payload.clone())?;
            Ok(payload)
        },
    )
}

pub fn compute_next_action(workspace: &Path) -> CoreResult<Value> {
    let store = ResearchStore::open(workspace, false)?;
    let snap = store.load_snapshot()?;
    let artifacts = store.build_artifact_store();
    let has = |kind: &str| snap.records.get(kind).is_some_and(|m| !m.is_empty());
    let has_problem_meta = crate::problem::has_problem_workspace(&snap);
    if has_problem_meta || crate::problem::find_authoritative_problem_post(&snap).is_some() {
        return Ok(compute_problem_next_action(
            &snap,
            &artifacts,
            has_problem_meta,
        ));
    }

    let (action, reason) = if !has("work") && !has("collection") {
        (
            "collect_cohort",
            "no cohort collection or works recorded yet",
        )
    } else if !has("literature_search") {
        ("record_search", "record at least one literature search")
    } else if !has("reading") {
        ("record_reading", "record structured seven-field readings")
    } else if !has("cycle") && !has("execution_binding") {
        (
            "plan_cycle",
            "create a research cycle and bind an experiment",
        )
    } else if !has("execution_binding") {
        (
            "bind_run",
            "bind an experiment script and outputs with `research bind-run`",
        )
    } else if !has_successful_observation(&snap, &artifacts) {
        (
            "run_experiment",
            "execute a bound experiment with `lab run`",
        )
    } else if !has_matching_bundle_selection(&snap) {
        (
            "select_bundle",
            "record and select a valid publication bundle",
        )
    } else {
        ("package_draft", "workspace is ready to run `draft package`")
    };

    Ok(json!({
        "revision": snap.revision,
        "action": action,
        "reason": reason,
    }))
}

pub fn evaluate_research_gate(workspace: &Path, action: &str) -> CoreResult<Value> {
    if !RESEARCH_GATES.contains(&action) {
        return Err(CoreError::Usage(format!(
            "unknown gate '{action}' (expected one of: {})",
            RESEARCH_GATES.join(", ")
        )));
    }
    let store = ResearchStore::open(workspace, false)?;
    let snap = store.load_snapshot()?;
    let artifacts = store.build_artifact_store();
    if action == "post" && crate::problem::has_problem_workspace(&snap) {
        return crate::problem::assess_problem_post_readiness(workspace);
    }
    let has = |kind: &str| snap.records.get(kind).is_some_and(|m| !m.is_empty());
    let mut reasons: Vec<String> = Vec::new();

    match action {
        "cohort" => {
            if !has("collection") && !has("work") {
                reasons.push("missing cohort collection or work records".into());
            }
        }
        "foundation" | "preparation" => {
            if !has("literature_search") {
                reasons.push("missing literature_search record".into());
            }
            if !has("reading") {
                reasons.push("missing reading record".into());
            }
        }
        "direction" => {
            if !has("literature_search") || !has("reading") {
                reasons.push("foundation literature search and readings incomplete".into());
            }
            if !has_valid_direction_decision(&snap) {
                reasons.push("missing cycle or active workspace_decision record".into());
            }
        }
        "execution" => {
            if !has("execution_binding") {
                reasons.push("missing execution_binding record".into());
            }
        }
        "verification" | "readiness" | "round" => {
            if !has_successful_observation(&snap, &artifacts)
                && !has_valid_checkpoint(&snap, &artifacts)
            {
                reasons.push(
                    "missing successful execution_observation or valid checkpoint record".into(),
                );
            }
        }
        "manuscript-readiness"
        | "manuscript"
        | "publication"
        | "deposited"
        | "submitted"
        | "post" => {
            if !has("publication_bundle") {
                reasons.push("missing publication_bundle record".into());
            }
            if !has_matching_bundle_selection(&snap) {
                reasons.push(
                    "missing bundle_selection referencing an existing publication_bundle".into(),
                );
            }
        }
        _ => {}
    }

    let mut matching_overrides: Vec<(u64, String, Value)> = snap
        .list_kind("gate_override")
        .into_iter()
        .filter(|(key, rec)| match rec.get("gate").and_then(Value::as_str) {
            Some(explicit_gate) => explicit_gate == action,
            None => key == action,
        })
        .map(|(key, rec)| {
            let rev = rec
                .get("recorded_revision")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            (rev, key, rec)
        })
        .collect();
    matching_overrides.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let overrides: Vec<Value> = matching_overrides
        .into_iter()
        .map(|(_, _, rec)| rec)
        .collect();
    let overridden = !overrides.is_empty();
    let ready = reasons.is_empty();
    Ok(json!({
        "gate": action,
        "ready": ready,
        "overridden": overridden,
        "overrides": overrides,
        "reasons": reasons,
        "revision": snap.revision,
    }))
}

pub fn check_claims_currency(workspace: &Path, claims_payload: &Value) -> CoreResult<Value> {
    let claims = if let Some(arr) = claims_payload.as_array() {
        arr
    } else if let Some(arr) = claims_payload.get("claims").and_then(Value::as_array) {
        arr
    } else {
        return Err(CoreError::Validation(
            "claims payload must be a JSON array or an object with a 'claims' array".into(),
        ));
    };

    let store = ResearchStore::open(workspace, false)?;
    let snap = store.load_snapshot()?;
    let mut stale = Vec::new();

    for (idx, claim) in claims.iter().enumerate() {
        let obj = require_object(claim, &format!("claims[{idx}]"))?;
        let claim_id = obj
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string();
        let Some(deps) = obj.get("dependencies").and_then(Value::as_array) else {
            continue;
        };
        for dep in deps {
            let dep_obj = require_object(dep, &format!("claims[{idx}].dependencies"))?;
            let kind = require_non_empty_str(dep_obj, "kind")?;
            let key = require_non_empty_str(dep_obj, "key")?;
            let expected_digest = dep_obj.get("digest").and_then(Value::as_str);

            match snap.records.get(kind).and_then(|m| m.get(key)) {
                None => stale.push(json!({
                    "claim_id": claim_id,
                    "kind": kind,
                    "key": key,
                    "reason": "missing_record",
                })),
                Some(stored) => {
                    if let Some(exp) = expected_digest
                        && stored.digest != exp
                    {
                        stale.push(json!({
                            "claim_id": claim_id,
                            "kind": kind,
                            "key": key,
                            "reason": "digest_mismatch",
                            "expected_digest": exp,
                            "actual_digest": stored.digest,
                        }));
                    }
                }
            }
        }
    }

    Ok(json!({
        "revision": snap.revision,
        "all_current": stale.is_empty(),
        "checked_claims": claims.len(),
        "stale": stale,
    }))
}

pub fn query_population(
    workspace: &Path,
    terms: &[String],
    limit: usize,
    cursor: Option<usize>,
) -> CoreResult<Value> {
    let store = ResearchStore::open(workspace, false)?;
    let snap = store.load_snapshot()?;
    let lowered_terms: Vec<String> = terms
        .iter()
        .map(|t| t.trim().to_lowercase())
        .filter(|t| !t.is_empty())
        .collect();

    let mut matched: Vec<Value> = Vec::new();
    for (key, rec) in snap.list_kind("work") {
        let haystack = encode_canonical_json(&rec)?.to_lowercase();
        let key_lower = key.to_lowercase();
        if lowered_terms
            .iter()
            .all(|term| haystack.contains(term) || key_lower.contains(term))
        {
            matched.push(rec);
        }
    }

    let total = matched.len();
    let page_limit = limit.max(1);
    let offset = cursor.unwrap_or(0).min(total);
    let end = offset.saturating_add(page_limit).min(total);
    let items: Vec<Value> = matched[offset..end].to_vec();
    let next_cursor = if end < total { Some(end) } else { None };

    Ok(json!({
        "total": total,
        "offset": offset,
        "limit": page_limit,
        "next_cursor": next_cursor,
        "items": items,
    }))
}

pub(crate) fn collect_artifact_refs(value: &Value, out: &mut Vec<ArtifactRef>) {
    let mut stack = vec![value];
    while let Some(node) = stack.pop() {
        match node {
            Value::Object(map) => {
                if map.contains_key("path")
                    && map.contains_key("sha256")
                    && map.contains_key("size")
                    && map.contains_key("media_type")
                    && let Some(path) = map.get("path").and_then(Value::as_str)
                    && (path.starts_with("research/sources/objects/")
                        || path.starts_with("research/sources/sealed/"))
                    && let Ok(aref) = serde_json::from_value::<ArtifactRef>(node.clone())
                {
                    out.push(aref);
                }
                for child in map.values() {
                    stack.push(child);
                }
            }
            Value::Array(items) => {
                for child in items {
                    stack.push(child);
                }
            }
            _ => {}
        }
    }
}

pub fn check_store_records(workspace: &Path) -> CoreResult<Value> {
    let store = ResearchStore::open(workspace, false)?;
    let snap = store.load_snapshot()?;
    let artifacts = store.build_artifact_store();

    let mut checked_records = 0usize;
    let mut checked_artifacts = 0usize;
    let mut issues: Vec<Value> = Vec::new();
    let mut seen_refs = BTreeSet::new();

    for (kind, entries) in &snap.records {
        for (key, stored) in entries {
            checked_records += 1;
            let mut refs = Vec::new();
            collect_artifact_refs(&stored.value, &mut refs);
            for aref in refs {
                if !seen_refs.insert((aref.path.clone(), aref.sha256.clone(), aref.size)) {
                    continue;
                }
                checked_artifacts += 1;
                if let Err(err) = artifacts.verify_any(&aref) {
                    issues.push(json!({
                        "kind": kind,
                        "key": key,
                        "path": aref.path,
                        "error": err.to_string(),
                    }));
                }
            }
        }
    }

    Ok(json!({
        "ready": issues.is_empty(),
        "revision": snap.revision,
        "checked_records": checked_records,
        "checked_artifacts": checked_artifacts,
        "issues": issues,
    }))
}

pub fn render_output_views(workspace: &Path) -> CoreResult<Value> {
    let store = ResearchStore::open(workspace, false)?;
    let snap = store.load_snapshot()?;

    let works = snap.list_kind("work");
    let searches = snap.list_kind("literature_search");
    let readings = snap.list_kind("reading");
    let executions = snap.list_kind("execution_observation");

    let mut summary_md = format!(
        "# Workspace Summary\n\n- Revision: {}\n- Works: {}\n- Literature searches: {}\n- Readings: {}\n- Observed executions: {}\n",
        snap.revision,
        works.len(),
        searches.len(),
        readings.len(),
        executions.len()
    );
    if !snap.records.is_empty() {
        summary_md.push_str("\n## Record Counts\n\n");
        for (kind, entries) in &snap.records {
            summary_md.push_str(&format!("- `{kind}`: {}\n", entries.len()));
        }
    }

    let mut inventory_md = format!(
        "# Literature Inventory (Revision {})\n\n## Works\n\n",
        snap.revision
    );
    for (wid, rec) in &works {
        let title = rec
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("(untitled)");
        inventory_md.push_str(&format!("- `{wid}`: {title}\n"));
    }
    inventory_md.push_str("\n## Searches\n\n");
    for (sid, rec) in &searches {
        let purpose = rec.get("purpose").and_then(Value::as_str).unwrap_or("");
        let verdict = rec.get("verdict").and_then(Value::as_str).unwrap_or("");
        inventory_md.push_str(&format!("- `{sid}` ({purpose}): {verdict}\n"));
    }
    inventory_md.push_str("\n## Readings\n\n");
    for (rid, rec) in &readings {
        let vid = rec.get("version_id").and_then(Value::as_str).unwrap_or("");
        let depth = rec.get("depth").and_then(Value::as_str).unwrap_or("");
        inventory_md.push_str(&format!("- `{rid}` -> `{vid}` ({depth})\n"));
    }

    let targets = [
        ("final/SUMMARY.md", summary_md.as_bytes()),
        (
            "intermediate/literature/inventory.md",
            inventory_md.as_bytes(),
        ),
    ];
    let mut files_meta = Vec::new();
    for (rel, bytes) in targets {
        let abs = workspace.join(rel);
        if let Some(parent) = abs.parent() {
            fs::create_dir_all(parent).map_err(|e| CoreError::format_io(parent, e))?;
        }
        write_atomic_bytes(&abs, bytes, false)?;
        files_meta.push(json!({
            "path": rel,
            "sha256": compute_sha256_hex(bytes),
            "size": bytes.len() as u64,
        }));
    }

    let manifest = json!({
        "schema_version": 1,
        "revision": snap.revision,
        "files": files_meta,
    });
    let mut encoded = serde_json::to_string_pretty(&manifest)
        .map_err(|e| CoreError::Json(format!("failed to encode output-views.json: {e}")))?;
    encoded.push('\n');
    let manifest_path = workspace.join(".exactory").join("output-views.json");
    write_atomic_bytes(&manifest_path, encoded.as_bytes(), false)?;

    Ok(manifest)
}

#[cfg(test)]
mod round17_unit_tests {
    use super::is_historical_v1_runtime_version;

    #[test]
    fn historical_v1_runtime_version_requires_strict_semver() {
        for valid in [
            "0.95.0",
            "0.95.0-alpha.11",
            "0.95.0+build.1",
            "0.94.9",
            "0.0.1",
        ] {
            assert!(
                is_historical_v1_runtime_version(valid),
                "expected historical strict SemVer '{valid}' to match"
            );
        }
        for invalid in [
            "0.95.1",
            "0.95.1-alpha.1",
            "0.96.0",
            "1.0.0",
            "0.95.0.1",
            "0.95",
            "0.95.0-",
            "0.95.0+",
            "00.95.0",
            "0.095.0",
            "v0.95.0",
            "0.95.0-alpha..1",
            "",
        ] {
            assert!(
                !is_historical_v1_runtime_version(invalid),
                "expected '{invalid}' NOT to qualify as historical v1 runtime version"
            );
        }
    }
}
