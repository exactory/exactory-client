use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use serde_json::{Map, Value, json};

use crate::error::{CoreError, CoreResult};
use crate::fs_atomic::{compute_sha256_hex, write_atomic_bytes};
use crate::problem::{compute_statement_digest, find_current_statement, has_problem_workspace};
use crate::review::{
    assess_assignment_state, collect_refusal_trace_for_assignments, persist_auto_refusal,
    put_immutable_record,
};
use crate::store::{
    ArtifactRef, ArtifactStore, ResearchStore, StoreSnapshot, compute_canonical_digest,
    encode_canonical_json, validate_sha256_hex,
};
use crate::validation::match_normalized_excerpt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DomainOpennessProfile {
    pub profile_id: &'static str,
    pub required_sources: &'static [&'static str],
    pub required_any_of_sources: &'static [&'static str],
    pub deferrable_beta_sources: &'static [&'static str],
}

pub const DOMAIN_OPENNESS_PROFILES: &[DomainOpennessProfile] = &[
    DomainOpennessProfile {
        profile_id: "mathematics",
        required_sources: &["arxiv", "hexagon"],
        required_any_of_sources: &["openalex", "zbmath"],
        deferrable_beta_sources: &["hexagon"],
    },
    DomainOpennessProfile {
        profile_id: "cryptography",
        required_sources: &["arxiv", "hexagon", "iacr"],
        required_any_of_sources: &["openalex", "zbmath"],
        deferrable_beta_sources: &["hexagon"],
    },
];
pub const BETA_VENUE_DEFERRAL_REASON_KIND: &str = "beta_venue_unavailable";
pub const BETA_VENUE_DEFERRED_TAG: &str = "beta_venue_deferred";
pub const BETA_VENUE_RECHECK_OBLIGATION: &str = "openness_beta_venue_recheck_required";
pub const OPENNESS_OUTCOMES: &[&str] = &["supported_open", "already_solved", "unresolved"];
pub const COVERAGE_KINDS: &[&str] = &["complete", "top_k", "bounded_unordered"];
pub const GAP_BASIS_PROTOCOL: &str = "exactory-openness-gap-basis-v1";
const OPENNESS_MINIMUM_SCHEMA_V2_VERSION: u64 = 2;
const OPENNESS_MINIMUM_SCHEMA_V3_VERSION: u64 = 3;
const MATHEMATICS_PROFILE_ID: &str = "mathematics";
const FAILED_HTTP_STATUS_MIN_CODE: u64 = 400;
const DEFERRAL_TARGET_FIELD_NAMES: &[&str] = &["source", "registry", "work_id", "version_id"];
const DEFERRAL_PREFIX_TARGET_FIELD_NAMES: &[&str] = &["work_id", "version_id"];
const GAP_FIELDS_OPTIONAL_STRINGS: &[&str] = &["term", "work_id", "reason", "description"];
const GAP_BASIS_QUOTE_KEYS: &[&str] = &["unit", "text", "handle", "start", "end", "sha256", "kind"];
const GAP_BASIS_METADATA_KEYS: &[&str] = &[
    "work_id",
    "version_id",
    "reading_id",
    "reading_digest",
    "search_id",
    "search_digest",
    "digest",
    "locator",
    "handle",
    "sha256",
    "kind",
];
const GAP_BASIS_METADATA_ID_KEYS: &[&str] = &[
    "reading_id",
    "reading_digest",
    "search_id",
    "search_digest",
    "work_id",
    "version_id",
    "digest",
    "handle",
];
const GAP_BASIS_DIGEST_KEYS: &[&str] = &["sha256", "reading_digest", "search_digest", "digest"];
const RESULT_FINDING_KEYS: &[&str] = &[
    "statement",
    "assumptions",
    "scope",
    "dependencies",
    "policy",
];

fn build_gap_error(
    check: &str,
    path: String,
    reason: impl Into<String>,
    accepted: &[&str],
) -> Value {
    json!({
        "check": check,
        "path": path,
        "reason": reason.into(),
        "accepted_keys": accepted,
    })
}

fn validate_gap_basis_quote(
    entry: &Map<String, Value>,
    path: &str,
    delivered_units: &BTreeMap<String, String>,
) -> Result<(), Value> {
    for key in entry.keys() {
        if !GAP_BASIS_QUOTE_KEYS.contains(&key.as_str()) {
            return Err(build_gap_error(
                "gap_basis",
                path.to_string(),
                format!("unexpected key '{key}' in gap basis quotation"),
                GAP_BASIS_QUOTE_KEYS,
            ));
        }
    }
    let unit = entry
        .get("unit")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            build_gap_error(
                "gap_basis",
                format!("{path}.unit"),
                "gap basis quotation requires non-empty string 'unit'",
                GAP_BASIS_QUOTE_KEYS,
            )
        })?;
    let text = entry
        .get("text")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            build_gap_error(
                "gap_basis",
                format!("{path}.text"),
                "gap basis quotation requires non-empty string 'text'",
                GAP_BASIS_QUOTE_KEYS,
            )
        })?;
    for opt_str in ["handle", "kind"] {
        if let Some(val) = entry.get(opt_str).filter(|v| !v.is_null())
            && val.as_str().is_none_or(|s| s.trim().is_empty())
        {
            return Err(build_gap_error(
                "gap_basis",
                format!("{path}.{opt_str}"),
                format!("optional field '{opt_str}' must be a non-empty string"),
                GAP_BASIS_QUOTE_KEYS,
            ));
        }
    }
    let start = match entry.get("start").filter(|v| !v.is_null()) {
        Some(v) => Some(v.as_u64().ok_or_else(|| {
            build_gap_error(
                "gap_basis",
                format!("{path}.start"),
                "optional field 'start' must be a non-negative integer",
                GAP_BASIS_QUOTE_KEYS,
            )
        })?),
        None => None,
    };
    let end = match entry.get("end").filter(|v| !v.is_null()) {
        Some(v) => Some(v.as_u64().ok_or_else(|| {
            build_gap_error(
                "gap_basis",
                format!("{path}.end"),
                "optional field 'end' must be a non-negative integer",
                GAP_BASIS_QUOTE_KEYS,
            )
        })?),
        None => None,
    };
    if let (Some(s), Some(e)) = (start, end)
        && s > e
    {
        return Err(build_gap_error(
            "gap_basis",
            path.to_string(),
            format!("quotation start {s} exceeds end {e}"),
            GAP_BASIS_QUOTE_KEYS,
        ));
    }
    let declared_sha = match entry.get("sha256").filter(|v| !v.is_null()) {
        Some(v) => {
            let s = v.as_str().ok_or_else(|| {
                build_gap_error(
                    "gap_basis",
                    format!("{path}.sha256"),
                    "optional field 'sha256' must be a 64-char hex string",
                    GAP_BASIS_QUOTE_KEYS,
                )
            })?;
            if validate_sha256_hex(s).is_err() {
                return Err(build_gap_error(
                    "gap_basis",
                    format!("{path}.sha256"),
                    "optional field 'sha256' must be a 64-char lowercase hex string",
                    GAP_BASIS_QUOTE_KEYS,
                ));
            }
            Some(s)
        }
        None => None,
    };
    if !delivered_units.is_empty() {
        let Some(unit_text) = delivered_units.get(unit) else {
            return Err(build_gap_error(
                "gap_basis",
                format!("{path}.unit"),
                format!("unit '{unit}' was not delivered in the openness packet"),
                GAP_BASIS_QUOTE_KEYS,
            ));
        };
        let unit_len = u64::try_from(unit_text.len()).unwrap_or(u64::MAX);
        if let Some(s) = start
            && s > unit_len
        {
            return Err(build_gap_error(
                "gap_basis",
                format!("{path}.start"),
                format!("quotation start {s} exceeds unit '{unit}' byte length {unit_len}"),
                GAP_BASIS_QUOTE_KEYS,
            ));
        }
        if let Some(e) = end
            && e > unit_len
        {
            return Err(build_gap_error(
                "gap_basis",
                format!("{path}.end"),
                format!("quotation end {e} exceeds unit '{unit}' byte length {unit_len}"),
                GAP_BASIS_QUOTE_KEYS,
            ));
        }
        match match_normalized_excerpt(unit_text, text) {
            Ok(span) => {
                let span_start = u64::try_from(span.byte_start).unwrap_or(u64::MAX);
                let span_end = u64::try_from(span.byte_end).unwrap_or(u64::MAX);
                if let Some(s) = start
                    && s != span_start
                {
                    return Err(build_gap_error(
                        "gap_basis",
                        format!("{path}.start"),
                        format!(
                            "quotation start {s} does not match matched byte offset {span_start} in unit '{unit}'"
                        ),
                        GAP_BASIS_QUOTE_KEYS,
                    ));
                }
                if let Some(e) = end
                    && e != span_end
                {
                    return Err(build_gap_error(
                        "gap_basis",
                        format!("{path}.end"),
                        format!(
                            "quotation end {e} does not match matched byte offset {span_end} in unit '{unit}'"
                        ),
                        GAP_BASIS_QUOTE_KEYS,
                    ));
                }
                if let Some(expected_sha) = declared_sha
                    && compute_sha256_hex(unit_text.as_bytes()) != expected_sha
                    && compute_sha256_hex(span.matched_slice.as_bytes()) != expected_sha
                {
                    return Err(build_gap_error(
                        "gap_basis",
                        format!("{path}.sha256"),
                        format!("sha256 does not match delivered unit '{unit}'"),
                        GAP_BASIS_QUOTE_KEYS,
                    ));
                }
            }
            Err(mismatch) => {
                return Err(json!({
                    "check": "gap_basis",
                    "path": path,
                    "reason": format!("quoted text does not match delivered unit '{unit}'"),
                    "accepted_keys": GAP_BASIS_QUOTE_KEYS,
                    "matched_prefix_chars": mismatch.matched_prefix_chars,
                    "unit_window": mismatch.unit_window,
                }));
            }
        }
    }
    Ok(())
}

fn validate_gap_basis_metadata(entry: &Map<String, Value>, path: &str) -> Result<(), Value> {
    for key in entry.keys() {
        if !GAP_BASIS_METADATA_KEYS.contains(&key.as_str()) {
            return Err(json!({
                "check": "gap_basis",
                "path": path,
                "reason": format!("unexpected key '{key}' in gap basis entry"),
                "accepted_keys": GAP_BASIS_QUOTE_KEYS,
                "metadata_keys": GAP_BASIS_METADATA_KEYS,
            }));
        }
    }
    let has_identifier = GAP_BASIS_METADATA_ID_KEYS.iter().any(|k| {
        entry
            .get(*k)
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
    });
    if !has_identifier {
        return Err(json!({
            "check": "gap_basis",
            "path": path,
            "reason": "gap basis entry must supply unit and text or retained reading metadata",
            "accepted_keys": GAP_BASIS_QUOTE_KEYS,
            "metadata_keys": GAP_BASIS_METADATA_KEYS,
        }));
    }
    for (key, val) in entry {
        if val.is_null() {
            continue;
        }
        let Some(s) = val.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
            return Err(build_gap_error(
                "gap_basis",
                format!("{path}.{key}"),
                format!("metadata field '{key}' must be a non-empty string"),
                GAP_BASIS_METADATA_KEYS,
            ));
        };
        if GAP_BASIS_DIGEST_KEYS.contains(&key.as_str()) && validate_sha256_hex(s).is_err() {
            return Err(build_gap_error(
                "gap_basis",
                format!("{path}.{key}"),
                format!("metadata digest field '{key}' must be a 64-char lowercase hex string"),
                GAP_BASIS_METADATA_KEYS,
            ));
        }
    }
    Ok(())
}

pub fn validate_gap_basis_entries(
    gaps: &[Value],
    delivered_units: &BTreeMap<String, String>,
) -> Result<(), Value> {
    for (gi, gap) in gaps.iter().enumerate() {
        let Some(gobj) = gap.as_object() else {
            return Err(build_gap_error(
                "gap_fields",
                format!("gaps[{gi}]"),
                "gap entry must be a JSON object",
                &["formulation", "basis"],
            ));
        };
        for required in ["formulation", "basis"] {
            if !gobj.contains_key(required) {
                return Err(build_gap_error(
                    "gap_fields",
                    format!("gaps[{gi}]"),
                    format!("gap entry missing required field '{required}'"),
                    &["formulation", "basis"],
                ));
            }
        }
        for opt in GAP_FIELDS_OPTIONAL_STRINGS {
            if let Some(val) = gobj.get(*opt).filter(|v| !v.is_null())
                && val.as_str().is_none_or(|s| s.trim().is_empty())
            {
                return Err(build_gap_error(
                    "gap_fields",
                    format!("gaps[{gi}].{opt}"),
                    format!("optional field '{opt}' must be a non-empty string"),
                    &["formulation", "basis"],
                ));
            }
        }
    }

    for (gi, gap) in gaps.iter().enumerate() {
        let ok = gap
            .get("formulation")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
        if !ok {
            return Err(build_gap_error(
                "gap_formulation",
                format!("gaps[{gi}].formulation"),
                "gap formulation must be a non-empty string",
                &["formulation"],
            ));
        }
    }

    for (gi, gap) in gaps.iter().enumerate() {
        let Some(basis_arr) = gap
            .get("basis")
            .and_then(Value::as_array)
            .filter(|a| !a.is_empty())
        else {
            return Err(build_gap_error(
                "gap_basis",
                format!("gaps[{gi}].basis"),
                "gap basis must be a non-empty array",
                GAP_BASIS_QUOTE_KEYS,
            ));
        };
        for (bi, item) in basis_arr.iter().enumerate() {
            let path = format!("gaps[{gi}].basis[{bi}]");
            let Some(bobj) = item.as_object() else {
                return Err(build_gap_error(
                    "gap_basis",
                    path,
                    "gap basis entry must be a JSON object",
                    GAP_BASIS_QUOTE_KEYS,
                ));
            };
            if bobj.contains_key("unit") || bobj.contains_key("text") {
                validate_gap_basis_quote(bobj, &path, delivered_units)?;
            } else {
                validate_gap_basis_metadata(bobj, &path)?;
            }
        }
    }
    Ok(())
}

fn find_store_record<'a>(
    kind: &str,
    id: &str,
    store_map: &'a BTreeMap<String, Value>,
) -> Option<&'a Value> {
    store_map.get(id).or_else(|| {
        if kind == "work" {
            store_map
                .values()
                .find(|rec| rec.get("work_id").and_then(Value::as_str) == Some(id))
        } else {
            None
        }
    })
}

fn collect_record_digests<'a>(
    records: &[(&str, &'a Value)],
    primary_key: &str,
    fallback_key: &str,
) -> Vec<&'a str> {
    let primary: Vec<&str> = records
        .iter()
        .filter_map(|(_, rec)| rec.get(primary_key).and_then(Value::as_str))
        .collect();
    if !primary.is_empty() {
        return primary;
    }
    records
        .iter()
        .filter_map(|(_, rec)| rec.get(fallback_key).and_then(Value::as_str))
        .collect()
}

pub(crate) fn validate_gap_basis_with_store(
    gaps: &[Value],
    delivered_units: &BTreeMap<String, String>,
    snap_readings: &BTreeMap<String, Value>,
    snap_works: &BTreeMap<String, Value>,
    snap_sources: &BTreeMap<String, Value>,
) -> Result<(), Value> {
    validate_gap_basis_entries(gaps, delivered_units)?;
    let reference_maps = [
        ("reading_id", snap_readings, "reading"),
        ("work_id", snap_works, "work"),
        ("source_id", snap_sources, "source"),
    ];
    for (gi, gap) in gaps.iter().enumerate() {
        let Some(basis_arr) = gap.get("basis").and_then(Value::as_array) else {
            continue;
        };
        for (bi, item) in basis_arr.iter().enumerate() {
            let Some(bobj) = item.as_object() else {
                continue;
            };
            if bobj.contains_key("unit") || bobj.contains_key("text") {
                continue;
            }
            let path = format!("gaps[{gi}].basis[{bi}]");
            let mut matched_records: Vec<(&str, &Value)> = Vec::new();
            for (field, store_map, kind) in reference_maps {
                if store_map.is_empty() {
                    continue;
                }
                let Some(id) = bobj
                    .get(field)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let Some(record) = find_store_record(kind, id, store_map) else {
                    return Err(build_gap_error(
                        "gap_basis",
                        format!("{path}.{field}"),
                        format!("referenced {kind} '{id}' does not exist in workspace store"),
                        GAP_BASIS_METADATA_KEYS,
                    ));
                };
                matched_records.push((kind, record));
            }
            if matched_records.is_empty() {
                continue;
            }
            for (digest_field, fallback_field) in [("sha256", "digest"), ("digest", "sha256")] {
                let Some(supplied) = bobj
                    .get(digest_field)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let expected_digests =
                    collect_record_digests(&matched_records, digest_field, fallback_field);
                if !expected_digests.is_empty() && !expected_digests.contains(&supplied) {
                    return Err(build_gap_error(
                        "gap_basis",
                        format!("{path}.{digest_field}"),
                        format!(
                            "metadata {digest_field} does not match referenced workspace record"
                        ),
                        GAP_BASIS_METADATA_KEYS,
                    ));
                }
            }
            if let Some(supplied_reading_digest) = bobj
                .get("reading_digest")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let reading_records: Vec<(&str, &Value)> = matched_records
                    .iter()
                    .copied()
                    .filter(|(kind, _)| *kind == "reading")
                    .collect();
                let expected_digests = collect_record_digests(&reading_records, "digest", "sha256");
                if !expected_digests.is_empty()
                    && !expected_digests.contains(&supplied_reading_digest)
                {
                    return Err(build_gap_error(
                        "gap_basis",
                        format!("{path}.reading_digest"),
                        "metadata reading_digest does not match referenced reading record",
                        GAP_BASIS_METADATA_KEYS,
                    ));
                }
            }
        }
    }
    Ok(())
}

fn insert_units_from_value(node: Option<&Value>, out: &mut BTreeMap<String, String>) {
    match node {
        Some(Value::Object(map)) => {
            for (k, v) in map {
                if let Some(text) = v.as_str() {
                    out.insert(k.clone(), text.to_string());
                }
            }
        }
        Some(Value::Array(arr)) => {
            for item in arr {
                if let Some(uid) = item
                    .get("unit")
                    .or_else(|| item.get("id"))
                    .and_then(Value::as_str)
                    && let Some(text) = item.get("text").and_then(Value::as_str)
                {
                    out.insert(uid.to_string(), text.to_string());
                }
            }
        }
        _ => {}
    }
}

fn extract_delivered_units(packet: &Value) -> BTreeMap<String, String> {
    let mut units = BTreeMap::new();
    insert_units_from_value(packet.get("delivered_units"), &mut units);
    insert_units_from_value(
        packet.pointer("/scientific_context/delivered_units"),
        &mut units,
    );
    insert_units_from_value(packet.get("units"), &mut units);
    units
}

fn record_url_only_id(raw: &str, out: &mut BTreeSet<String>) {
    let trimmed = raw.trim();
    if trimmed.starts_with("url:") {
        out.insert(trimmed.to_string());
    }
}

fn collect_search_url_only_ids(search: &Value, out: &mut BTreeSet<String>) {
    for field in ["found_work_ids", "cited_work_ids", "resolved"] {
        if let Some(arr) = search.get(field).and_then(Value::as_array) {
            for item in arr.iter().filter_map(Value::as_str) {
                record_url_only_id(item, out);
            }
        }
    }
    for (wid, _) in iter_search_dispositions(search) {
        record_url_only_id(&wid, out);
    }
}

fn iter_search_dispositions(search: &Value) -> Vec<(String, String)> {
    let mut out = Vec::new();
    match search.get("dispositions") {
        Some(Value::Object(map)) => {
            for (wid, dval) in map {
                if let Some(d) = dval.as_str() {
                    out.push((wid.clone(), d.to_string()));
                }
            }
        }
        Some(Value::Array(arr)) => {
            for row in arr {
                if let Some(wid) = row.get("work_id").and_then(Value::as_str)
                    && let Some(d) = row.get("disposition").and_then(Value::as_str)
                {
                    out.push((wid.to_string(), d.to_string()));
                }
            }
        }
        _ => {}
    }
    out.sort();
    out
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

fn has_valid_coverage(search: &Value) -> (Vec<String>, Vec<Value>) {
    let queries: Vec<String> = search
        .get("queries")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let coverage = search
        .get("coverage")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let missing: Vec<String> = queries
        .iter()
        .filter(|q| {
            !coverage
                .iter()
                .any(|row| row.get("query").and_then(Value::as_str) == Some(q.as_str()))
        })
        .cloned()
        .collect();
    let invalid: Vec<Value> = coverage
        .into_iter()
        .filter(|row| {
            let q_ok = row
                .get("query")
                .and_then(Value::as_str)
                .is_some_and(|q| queries.iter().any(|x| x == q));
            let kind_ok = row
                .get("kind")
                .and_then(Value::as_str)
                .is_some_and(|k| COVERAGE_KINDS.contains(&k));
            let count_ok = row.get("inspected_count").is_some_and(Value::is_u64);
            !(q_ok && kind_ok && count_ok)
        })
        .collect();
    (missing, invalid)
}

fn find_reassessment<'a>(
    earlier: &Value,
    formulation: &str,
    selected: &'a [(String, String, &'a Value)],
    work_id: Option<&str>,
) -> Option<&'a Value> {
    let earlier_at = earlier
        .get("captured_at")
        .and_then(Value::as_str)
        .unwrap_or("");
    let earlier_queries: BTreeSet<&str> = earlier
        .get("queries")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();

    for (form, _digest, candidate) in selected {
        if form != formulation || candidate.get("id") == earlier.get("id") {
            continue;
        }
        let cand_at = candidate
            .get("captured_at")
            .and_then(Value::as_str)
            .unwrap_or("");
        if cand_at < earlier_at {
            continue;
        }
        let cand_queries: BTreeSet<&str> = candidate
            .get("queries")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        if !earlier_queries.is_subset(&cand_queries) {
            continue;
        }
        let has_gaps = candidate
            .get("gaps")
            .and_then(Value::as_array)
            .is_some_and(|g| !g.is_empty());
        let (missing, invalid) = has_valid_coverage(candidate);
        let has_cov = candidate
            .get("coverage")
            .and_then(Value::as_array)
            .is_some_and(|c| !c.is_empty());
        if has_gaps || !missing.is_empty() || !invalid.is_empty() || !has_cov {
            continue;
        }
        if let Some(wid) = work_id {
            let resolved_ok = candidate
                .get("resolved")
                .and_then(Value::as_array)
                .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some(wid)));
            let final_disp_ok = iter_search_dispositions(candidate).iter().any(|(w, d)| {
                w == wid
                    && matches!(
                        d.as_str(),
                        "relevant" | "contradictory" | "out_of_scope" | "duplicate"
                    )
            });
            if !(resolved_ok && final_disp_ok) {
                continue;
            }
        }
        return Some(*candidate);
    }
    None
}

#[must_use]
pub fn find_domain_openness_profile(profile_id: &str) -> Option<&'static DomainOpennessProfile> {
    let trimmed = profile_id.trim();
    DOMAIN_OPENNESS_PROFILES
        .iter()
        .find(|profile| profile.profile_id.eq_ignore_ascii_case(trimmed))
}

fn parse_openness_schema_version(obj: &Map<String, Value>) -> CoreResult<u64> {
    match obj.get("schema_version").and_then(Value::as_u64) {
        Some(OPENNESS_MINIMUM_SCHEMA_V2_VERSION) => Ok(OPENNESS_MINIMUM_SCHEMA_V2_VERSION),
        Some(OPENNESS_MINIMUM_SCHEMA_V3_VERSION) => Ok(OPENNESS_MINIMUM_SCHEMA_V3_VERSION),
        _ => Err(CoreError::Validation(
            "openness_minimum.schema_version must equal 2 or 3".into(),
        )),
    }
}

fn is_schema_v3_minimum(minimum: &Value) -> bool {
    minimum.get("schema_version").and_then(Value::as_u64)
        == Some(OPENNESS_MINIMUM_SCHEMA_V3_VERSION)
}

fn parse_domain_profiles(
    obj: &Map<String, Value>,
) -> CoreResult<Vec<&'static DomainOpennessProfile>> {
    let entries = obj
        .get("domain_profiles")
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty())
        .ok_or_else(|| {
            CoreError::Validation(
                "openness_minimum.domain_profiles must be a non-empty array".into(),
            )
        })?;
    let mut seen = BTreeSet::new();
    let mut profiles = Vec::with_capacity(entries.len());
    for entry in entries {
        let raw = entry.as_str().ok_or_else(|| {
            CoreError::Validation("openness_minimum.domain_profiles entries must be strings".into())
        })?;
        let trimmed = raw.trim();
        if trimmed.is_empty() || raw != trimmed || trimmed != trimmed.to_ascii_lowercase() {
            return Err(CoreError::Validation(format!(
                "openness_minimum.domain_profiles entry '{raw}' must be a non-empty trimmed lowercase string"
            )));
        }
        let profile = find_domain_openness_profile(trimmed).ok_or_else(|| {
            CoreError::Validation(format!(
                "openness_minimum.domain_profiles contains unknown profile '{trimmed}'"
            ))
        })?;
        if !seen.insert(profile.profile_id) {
            return Err(CoreError::Validation(format!(
                "openness_minimum.domain_profiles contains duplicate profile '{}'",
                profile.profile_id
            )));
        }
        profiles.push(profile);
    }
    Ok(profiles)
}

fn parse_minimum_domain_profiles(
    obj: &Map<String, Value>,
) -> CoreResult<Option<Vec<&'static DomainOpennessProfile>>> {
    if parse_openness_schema_version(obj)? == OPENNESS_MINIMUM_SCHEMA_V2_VERSION {
        if obj.get("domain_profiles").is_some_and(|val| !val.is_null()) {
            return Err(CoreError::Validation(
                "openness_minimum.domain_profiles is only allowed when schema_version is 3".into(),
            ));
        }
        return Ok(None);
    }
    Ok(Some(parse_domain_profiles(obj)?))
}

fn resolve_effective_openness_minimum<'a>(
    packet_minimum: Option<&'a Value>,
    finding: &'a Value,
) -> Option<&'a Value> {
    packet_minimum
        .filter(|val| val.is_object())
        .or_else(|| finding.get("minimum").filter(|val| val.is_object()))
}

struct ProfileCoverageOutcome {
    missing_messages: Vec<String>,
    missing_gaps: Vec<Value>,
    beta_venue_deferrals: Vec<Value>,
}

fn collect_covered_search_sources(minimum: &Value, snapshot: &StoreSnapshot) -> BTreeSet<String> {
    let searches_by_digest = index_searches_by_digest(snapshot);
    let mut covered = BTreeSet::new();
    let Some(items) = minimum.get("searches").and_then(Value::as_array) else {
        return covered;
    };
    for item in items {
        let Some(digest) = item.get("search_digest").and_then(Value::as_str) else {
            continue;
        };
        let Some(search) = searches_by_digest.get(digest) else {
            continue;
        };
        let is_failed = search
            .get("status")
            .and_then(Value::as_str)
            .is_some_and(|status| status.trim().eq_ignore_ascii_case("failed"));
        let has_coverage = search
            .get("coverage")
            .and_then(Value::as_array)
            .is_some_and(|rows| !rows.is_empty());
        let (missing, invalid) = has_valid_coverage(search);
        if is_failed || !has_coverage || !missing.is_empty() || !invalid.is_empty() {
            continue;
        }
        if let Some(source_name) = search
            .get("registry")
            .filter(|val| !val.is_null())
            .or_else(|| search.get("source").filter(|val| !val.is_null()))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|val| !val.is_empty())
            .map(str::to_ascii_lowercase)
        {
            covered.insert(source_name);
        }
    }
    covered
}

fn has_backed_deferral_receipt(
    snapshot: &StoreSnapshot,
    record: &Value,
    required_source: &str,
) -> bool {
    let mut source_ids = Vec::new();
    if let Some(single) = record
        .get("source_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|val| !val.is_empty())
    {
        source_ids.push(single);
    }
    if let Some(many) = record.get("source_ids").and_then(Value::as_array) {
        for entry in many {
            if let Some(id) = entry.as_str().map(str::trim).filter(|val| !val.is_empty()) {
                source_ids.push(id);
            }
        }
    }
    source_ids.iter().any(|source_id| {
        let Some(src) = snapshot.get_record("source", source_id) else {
            return false;
        };
        let has_matching_provider = src
            .get("provider")
            .and_then(Value::as_str)
            .map(str::trim)
            .is_some_and(|provider| {
                !provider.is_empty() && provider.eq_ignore_ascii_case(required_source)
            });
        if !has_matching_provider {
            return false;
        }
        let has_failed_status = src
            .get("status")
            .and_then(Value::as_str)
            .is_some_and(|status| status.trim().eq_ignore_ascii_case("failed"));
        let has_error_http = src
            .get("http_status")
            .and_then(Value::as_u64)
            .is_some_and(|code| code >= FAILED_HTTP_STATUS_MIN_CODE);
        has_failed_status || has_error_http
    })
}

fn find_backed_beta_venue_deferral(
    snapshot: &StoreSnapshot,
    required_source: &str,
) -> Option<String> {
    let deferrals = snapshot.records.get("source_deferral")?;
    let prefix = format!("{required_source}:");
    for (key, stored) in deferrals {
        let record = &stored.value;
        let is_active = record.get("status").and_then(Value::as_str) == Some("active");
        let is_beta_reason = record
            .get("reason_kind")
            .and_then(Value::as_str)
            .is_some_and(|kind| kind.trim() == BETA_VENUE_DEFERRAL_REASON_KIND);
        let mut has_populated_target = false;
        let mut all_targets_match = true;
        for field in DEFERRAL_TARGET_FIELD_NAMES {
            let Some(raw_val) = record.get(*field).filter(|val| !val.is_null()) else {
                continue;
            };
            has_populated_target = true;
            let matches_field = raw_val.as_str().map(str::trim).is_some_and(|val| {
                if val.eq_ignore_ascii_case(required_source) {
                    return true;
                }
                DEFERRAL_PREFIX_TARGET_FIELD_NAMES.contains(field)
                    && val
                        .get(..prefix.len())
                        .is_some_and(|head| head.eq_ignore_ascii_case(&prefix))
                    && val
                        .get(prefix.len()..)
                        .is_some_and(|tail| !tail.trim().is_empty())
            });
            if !matches_field {
                all_targets_match = false;
                break;
            }
        }
        if !is_active
            || !is_beta_reason
            || !has_populated_target
            || !all_targets_match
            || !has_backed_deferral_receipt(snapshot, record, required_source)
        {
            continue;
        }
        let deferral_id = record
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|val| !val.is_empty())
            .unwrap_or(key.as_str());
        return Some(deferral_id.to_string());
    }
    None
}

fn build_recheck_obligations(deferrals: &[Value]) -> Vec<Value> {
    deferrals
        .iter()
        .map(|entry| {
            json!({
                "code": BETA_VENUE_RECHECK_OBLIGATION,
                "source": entry.get("source").cloned().unwrap_or(Value::Null),
                "deferral_id": entry.get("deferral_id").cloned().unwrap_or(Value::Null),
            })
        })
        .collect()
}

fn insert_beta_venue_deferral_fields(target: &mut Map<String, Value>, deferrals: Vec<Value>) {
    if deferrals.is_empty() {
        return;
    }
    let recheck_obligations = build_recheck_obligations(&deferrals);
    target.insert("beta_venue_deferred".into(), Value::Bool(true));
    target.insert("beta_venue_deferrals".into(), Value::Array(deferrals));
    target.insert("deferral_tags".into(), json!([BETA_VENUE_DEFERRED_TAG]));
    target.insert(
        "recheck_obligations".into(),
        Value::Array(recheck_obligations),
    );
}

fn append_recheck_obligations(obligations: &mut Vec<Value>, deferrals: &[Value]) {
    for mut item in build_recheck_obligations(deferrals) {
        if let Some(map) = item.as_object_mut() {
            map.insert("beta_venue_deferred".into(), Value::Bool(true));
            map.insert("tags".into(), json!([BETA_VENUE_DEFERRED_TAG]));
        }
        obligations.push(item);
    }
}

fn evaluate_domain_profiles(
    minimum: &Value,
    statement: &str,
    snapshot: &StoreSnapshot,
) -> CoreResult<ProfileCoverageOutcome> {
    let obj = require_obj(minimum, "openness_minimum")?;
    let Some(profiles) = parse_minimum_domain_profiles(obj)? else {
        return Ok(ProfileCoverageOutcome {
            missing_messages: Vec::new(),
            missing_gaps: Vec::new(),
            beta_venue_deferrals: Vec::new(),
        });
    };
    if has_problem_workspace(snapshot)
        && !profiles
            .iter()
            .any(|profile| profile.profile_id == MATHEMATICS_PROFILE_ID)
    {
        return Err(CoreError::Validation(
            "openness_mathematics_profile_required: problem workspace openness_minimum requires domain profile 'mathematics'"
                .into(),
        ));
    }
    let covered_sources = collect_covered_search_sources(minimum, snapshot);
    let both_outcomes = ["supported_open", "already_solved"];
    let mut missing_messages = Vec::new();
    let mut missing_gaps = Vec::new();
    let mut beta_venue_deferrals = Vec::new();
    let mut seen_deferred: BTreeSet<&'static str> = BTreeSet::new();

    for profile in profiles {
        for req_src in profile.required_sources {
            if !covered_sources.contains(*req_src) {
                let is_deferrable = profile.deferrable_beta_sources.contains(req_src);
                if is_deferrable
                    && let Some(deferral_id) = find_backed_beta_venue_deferral(snapshot, req_src)
                {
                    if seen_deferred.insert(*req_src) {
                        beta_venue_deferrals.push(json!({
                            "source": *req_src,
                            "deferral_id": deferral_id,
                            "reason_kind": BETA_VENUE_DEFERRAL_REASON_KIND,
                            "tag": BETA_VENUE_DEFERRED_TAG,
                            "obligation": BETA_VENUE_RECHECK_OBLIGATION,
                        }));
                    }
                } else {
                    let message = format!(
                        "openness_profile_source_missing: profile '{}' requires valid-coverage search on '{req_src}'",
                        profile.profile_id
                    );
                    missing_messages.push(message.clone());
                    missing_gaps.push(json!({
                        "condition": "profile_required_source_missing",
                        "code": "openness_profile_source_missing",
                        "outcomes": both_outcomes,
                        "formulation": statement,
                        "search_id": Value::Null,
                        "search_digest": Value::Null,
                        "profile_id": profile.profile_id,
                        "source": *req_src,
                        "deferrable_beta": is_deferrable,
                        "reason": message,
                    }));
                }
            }
        }
        if !profile.required_any_of_sources.is_empty()
            && !profile
                .required_any_of_sources
                .iter()
                .any(|src| covered_sources.contains(*src))
        {
            let expected = profile.required_any_of_sources.join(", ");
            let message = format!(
                "openness_profile_source_missing: profile '{}' requires valid-coverage search on at least one of: {expected}",
                profile.profile_id
            );
            missing_messages.push(message.clone());
            missing_gaps.push(json!({
                "condition": "profile_any_of_source_missing",
                "code": "openness_profile_source_missing",
                "outcomes": both_outcomes,
                "formulation": statement,
                "search_id": Value::Null,
                "search_digest": Value::Null,
                "profile_id": profile.profile_id,
                "required_any_of_sources": profile.required_any_of_sources,
                "reason": message,
            }));
        }
    }

    Ok(ProfileCoverageOutcome {
        missing_messages,
        missing_gaps,
        beta_venue_deferrals,
    })
}

pub(crate) fn collect_beta_venue_deferrals(
    snap: &StoreSnapshot,
    minimum: &Value,
    _artifacts: &ArtifactStore,
) -> CoreResult<Vec<Value>> {
    let statement = minimum
        .get("statement")
        .and_then(Value::as_str)
        .unwrap_or("");
    let outcome = evaluate_domain_profiles(minimum, statement, snap)?;
    Ok(outcome.beta_venue_deferrals)
}

pub(crate) fn is_latest_openness_beta_venue_deferred(
    snap: &StoreSnapshot,
    artifacts: &ArtifactStore,
) -> CoreResult<(bool, Vec<Value>)> {
    let Some(statement) = find_current_statement(snap) else {
        return Ok((false, Vec::new()));
    };
    let Some(finding) = snap.find_latest_record("problem_openness") else {
        return Ok((false, Vec::new()));
    };
    let stmt_digest = compute_statement_digest(&statement)?;
    if finding.get("statement_digest").and_then(Value::as_str) != Some(stmt_digest.as_str()) {
        return Ok((false, Vec::new()));
    }
    if finding.get("outcome").and_then(Value::as_str) == Some("already_solved") {
        return Ok((false, Vec::new()));
    }
    if let Some(persisted) = finding
        .get("beta_venue_deferrals")
        .and_then(Value::as_array)
        .filter(|entries| !entries.is_empty())
    {
        return Ok((true, persisted.clone()));
    }
    let packet_minimum = if let Some(assignment_id) =
        finding.get("assignment_id").and_then(Value::as_str)
        && let Some(packet_ref_val) = snap
            .get_record("review_assignment", assignment_id)
            .and_then(|asg| asg.get("context"))
            .and_then(|ctx| ctx.get("native_packet"))
    {
        let packet_ref: ArtifactRef =
            serde_json::from_value(packet_ref_val.clone()).map_err(|e| {
                CoreError::Validation(format!("invalid native_packet ArtifactRef: {e}"))
            })?;
        let packet: Value = serde_json::from_slice(&artifacts.read_verified(&packet_ref)?)
            .map_err(|e| CoreError::Json(format!("invalid native_packet JSON: {e}")))?;
        packet
            .pointer("/scientific_context/openness_minimum")
            .cloned()
    } else {
        None
    };
    if let Some(min) = resolve_effective_openness_minimum(packet_minimum.as_ref(), finding)
        && is_schema_v3_minimum(min)
    {
        let deferrals = collect_beta_venue_deferrals(snap, min, artifacts)?;
        if !deferrals.is_empty() {
            return Ok((true, deferrals));
        }
    }
    let has_deferred_flag =
        finding.get("beta_venue_deferred").and_then(Value::as_bool) == Some(true);
    Ok((has_deferred_flag, Vec::new()))
}

pub fn validate_openness_minimum(minimum: &Value) -> CoreResult<()> {
    let obj = require_obj(minimum, "openness_minimum")?;
    let _ = parse_minimum_domain_profiles(obj)?;
    let statement = require_str(obj, "statement")?;
    let neighbours = obj
        .get("neighbours")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            CoreError::Validation("openness_minimum.neighbours must be an array".into())
        })?;
    let mut seen_neighbours = BTreeSet::new();
    for n in neighbours {
        let s = n
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CoreError::Validation(
                    "openness_minimum.neighbours entries must be non-empty".into(),
                )
            })?;
        if s == statement || !seen_neighbours.insert(s.to_string()) {
            return Err(CoreError::Validation(
                "openness_minimum.neighbours must be distinct and exclude statement".into(),
            ));
        }
    }

    let searches = obj
        .get("searches")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            CoreError::Validation("openness_minimum.searches must be an array".into())
        })?;
    for s in searches {
        let sobj = require_obj(s, "openness_minimum.searches[]")?;
        let _ = require_str(sobj, "formulation")?;
        validate_sha256_hex(require_str(sobj, "search_digest")?)?;
        if let Some(note_val) = sobj.get("coverage_note")
            && !note_val.is_null()
            && note_val.as_str().is_none_or(|s| s.trim().is_empty())
        {
            return Err(CoreError::Validation(
                "openness_minimum.searches[].coverage_note must be a non-empty string when present"
                    .into(),
            ));
        }
    }

    for field in ["reading_digests", "supporting_reading_digests"] {
        if let Some(arr) = obj.get(field) {
            let list = arr.as_array().ok_or_else(|| {
                CoreError::Validation(format!("openness_minimum.{field} must be an array"))
            })?;
            for d in list {
                let s = d.as_str().ok_or_else(|| {
                    CoreError::Validation(format!("openness_minimum.{field} expects hex64 strings"))
                })?;
                validate_sha256_hex(s)?;
            }
        }
    }

    if let Some(settling) = obj.get("settling_work_id")
        && !settling.is_null()
        && settling.as_str().is_none_or(|s| s.trim().is_empty())
    {
        return Err(CoreError::Validation(
            "openness_minimum.settling_work_id must be null or a non-empty string".into(),
        ));
    }

    let mut seen_dups = BTreeSet::new();
    if let Some(dups) = obj.get("duplicate_resolutions").and_then(Value::as_array) {
        for row in dups {
            let robj = require_obj(row, "duplicate_resolutions[]")?;
            let sd = require_str(robj, "search_digest")?;
            validate_sha256_hex(sd)?;
            let wid = require_str(robj, "work_id")?;
            let canon = require_str(robj, "canonical_work_id")?;
            if wid == canon || !seen_dups.insert((sd.to_string(), wid.to_string())) {
                return Err(CoreError::Validation(
                    "duplicate_resolutions must map unique (search_digest, work_id) to a distinct canonical_work_id".into(),
                ));
            }
        }
    }

    let mut seen_family = BTreeSet::new();
    if let Some(fams) = obj.get("family_readings").and_then(Value::as_array) {
        for row in fams {
            let robj = require_obj(row, "family_readings[]")?;
            let sd = require_str(robj, "search_digest")?;
            validate_sha256_hex(sd)?;
            let wid = require_str(robj, "work_id")?;
            let _ = require_str(robj, "version_id")?;
            if !seen_family.insert((sd.to_string(), wid.to_string())) {
                return Err(CoreError::Validation(
                    "family_readings must have unique (search_digest, work_id)".into(),
                ));
            }
        }
    }

    let mut seen_results = BTreeSet::new();
    if let Some(results) = obj.get("results").and_then(Value::as_array) {
        for row in results {
            let robj = require_obj(row, "results[]")?;
            let nad = require_str(robj, "native_attempt_digest")?;
            validate_sha256_hex(nad)?;
            let acc = require_str(robj, "acceptance_id")?;
            let _ = require_str(robj, "result_digest")?;
            if !seen_results.insert((nad.to_string(), acc.to_string())) {
                return Err(CoreError::Validation(
                    "results must have unique (native_attempt_digest, acceptance_id)".into(),
                ));
            }
        }
    }
    Ok(())
}

fn index_searches_by_digest(snapshot: &StoreSnapshot) -> BTreeMap<String, &Value> {
    let mut map = BTreeMap::new();
    if let Some(entries) = snapshot.records.get("literature_search") {
        for stored in entries.values() {
            map.insert(stored.digest.clone(), &stored.value);
        }
    }
    map
}

pub fn validate_minimum_bindings(
    minimum: &Value,
    statement: &str,
    snapshot: &StoreSnapshot,
) -> CoreResult<()> {
    let _ = validate_minimum_bindings_inner(minimum, statement, snapshot, false)?;
    Ok(())
}

fn validate_minimum_bindings_inner(
    minimum: &Value,
    statement: &str,
    snapshot: &StoreSnapshot,
    allow_unsearched: bool,
) -> CoreResult<(Vec<String>, Vec<Value>)> {
    validate_openness_minimum(minimum)?;
    if minimum.get("statement").and_then(Value::as_str) != Some(statement) {
        return Err(CoreError::Validation(
            "openness_statement_mismatch: minimum.statement differs from current core problem_statement.statement (the section before '\\n\\n---\\n\\n' when statement_details is separated)".into(),
        ));
    }
    let mut formulations = BTreeSet::new();
    formulations.insert(statement.to_string());
    if let Some(neigh) = minimum.get("neighbours").and_then(Value::as_array) {
        for n in neigh.iter().filter_map(Value::as_str) {
            formulations.insert(n.to_string());
        }
    }

    let searches_by_digest = index_searches_by_digest(snapshot);
    let mut covered = BTreeSet::new();
    if let Some(items) = minimum.get("searches").and_then(Value::as_array) {
        for item in items {
            let form = item
                .get("formulation")
                .and_then(Value::as_str)
                .unwrap_or("");
            let sd = item
                .get("search_digest")
                .and_then(Value::as_str)
                .unwrap_or("");
            let search = searches_by_digest.get(sd).ok_or_else(|| {
                CoreError::Validation(format!(
                    "openness_search_missing: bound search digest '{sd}' not found"
                ))
            })?;
            if !formulations.contains(form) {
                return Err(CoreError::Validation(format!(
                    "openness_search_missing: formulation '{form}' not in statement or neighbours (match against the core problem_statement.statement section before '\\n\\n---\\n\\n' when statement_details is separated, or an entry of minimum.neighbours)"
                )));
            }
            let form_norm = crate::validation::collapse_whitespace(form);
            let matches_q = search
                .get("question")
                .and_then(Value::as_str)
                .is_some_and(|q| {
                    q == form || crate::validation::collapse_whitespace(q) == form_norm
                });
            let in_queries = search
                .get("queries")
                .and_then(Value::as_array)
                .is_some_and(|qs| {
                    qs.iter().filter_map(Value::as_str).any(|q| {
                        q == form || crate::validation::collapse_whitespace(q) == form_norm
                    })
                });
            let has_explicit_coverage_note = item
                .get("coverage_note")
                .and_then(Value::as_str)
                .is_some_and(|note| !note.trim().is_empty())
                && search
                    .get("queries")
                    .and_then(Value::as_array)
                    .is_some_and(|qs| {
                        qs.iter()
                            .filter_map(Value::as_str)
                            .any(|q| !q.trim().is_empty())
                    });
            if !matches_q && !in_queries && !has_explicit_coverage_note {
                return Err(CoreError::Validation(format!(
                    "openness_statement_mismatch: bound search '{}' does not address formulation '{form}' (an exact or whitespace-normalized string match is required on either literature_search.question or an element of literature_search.queries, or supply a non-empty coverage_note on the minimum.searches[] binding for a short keyword search)",
                    search["id"].as_str().unwrap_or("")
                )));
            }
            covered.insert(form.to_string());
        }
    }
    let unsearched: Vec<String> = formulations.difference(&covered).cloned().collect();
    if !unsearched.is_empty() && !allow_unsearched {
        return Err(CoreError::Validation(format!(
            "openness_search_missing: unsearched formulations: {unsearched:?}"
        )));
    }
    let profile_outcome = evaluate_domain_profiles(minimum, statement, snapshot)?;
    if !allow_unsearched && let Some(first_err) = profile_outcome.missing_messages.first() {
        return Err(CoreError::Validation(first_err.clone()));
    }
    Ok((unsearched, profile_outcome.missing_gaps))
}

fn push_gap(
    gaps: &mut Vec<Value>,
    condition: &str,
    code: &str,
    outcomes: &[&str],
    formulation: &str,
    search: Option<(&str, &str)>,
    work_id: Option<&str>,
) {
    let mut obj = json!({
        "condition": condition,
        "code": code,
        "outcomes": outcomes,
        "formulation": formulation,
        "search_id": search.map(|(sid, _)| sid),
        "search_digest": search.map(|(_, sd)| sd),
    });
    if let (Some(wid), Some(map)) = (work_id, obj.as_object_mut()) {
        map.insert("work_id".into(), Value::String(wid.to_string()));
    }
    gaps.push(obj);
}

pub fn list_minimum_gaps(
    minimum: &Value,
    statement: &str,
    snapshot: &StoreSnapshot,
) -> CoreResult<Vec<Value>> {
    list_minimum_gaps_inner(minimum, statement, snapshot, false)
}

fn list_minimum_gaps_inner(
    minimum: &Value,
    statement: &str,
    snapshot: &StoreSnapshot,
    allow_unsearched: bool,
) -> CoreResult<Vec<Value>> {
    let (unsearched, profile_gaps) =
        validate_minimum_bindings_inner(minimum, statement, snapshot, allow_unsearched)?;
    let searches_by_digest = index_searches_by_digest(snapshot);
    let mut selected: Vec<(String, String, &Value)> = Vec::new();
    if let Some(items) = minimum.get("searches").and_then(Value::as_array) {
        for item in items {
            let form = item
                .get("formulation")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let sd = item
                .get("search_digest")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if let Some(s) = searches_by_digest.get(&sd) {
                selected.push((form, sd, *s));
            }
        }
    }

    let both = ["supported_open", "already_solved"];
    let mut gaps = Vec::new();
    for form in &unsearched {
        push_gap(
            &mut gaps,
            "minimum_search",
            "openness_search_missing",
            &both,
            form,
            None,
            None,
        );
    }
    gaps.extend(profile_gaps);
    let mut required: BTreeMap<String, (String, String, String)> = BTreeMap::new();
    let mut duplicates: BTreeMap<(String, String), (String, String)> = BTreeMap::new();

    for (form, sd, search) in &selected {
        let sid = search.get("id").and_then(Value::as_str).unwrap_or("");
        if find_reassessment(search, form, &selected, None).is_none() {
            if search
                .get("gaps")
                .and_then(Value::as_array)
                .is_some_and(|g| !g.is_empty())
            {
                push_gap(
                    &mut gaps,
                    "search_declared_gap",
                    "openness_search_gap",
                    &both,
                    form,
                    Some((sid, sd)),
                    None,
                );
            }
            let (missing, invalid) = has_valid_coverage(search);
            let empty_cov = search
                .get("coverage")
                .and_then(Value::as_array)
                .is_none_or(Vec::is_empty);
            if empty_cov || !missing.is_empty() || !invalid.is_empty() {
                push_gap(
                    &mut gaps,
                    "search_coverage_unspecified",
                    "openness_search_gap",
                    &both,
                    form,
                    Some((sid, sd)),
                    None,
                );
            }
        }

        for (wid, disp) in iter_search_dispositions(search) {
            if matches!(disp.as_str(), "unresolved" | "potentially_relevant")
                && find_reassessment(search, form, &selected, Some(&wid)).is_none()
            {
                push_gap(
                    &mut gaps,
                    "result_uncertain",
                    "openness_reading_gap",
                    &both,
                    form,
                    Some((sid, sd)),
                    Some(&wid),
                );
            } else if disp == "duplicate" {
                duplicates.insert((sd.clone(), wid), (form.clone(), sid.to_string()));
            } else if matches!(disp.as_str(), "relevant" | "contradictory") {
                required
                    .entry(wid)
                    .or_insert_with(|| (form.clone(), sid.to_string(), sd.clone()));
            }
        }
    }

    let mut resolutions: BTreeMap<(String, String), String> = BTreeMap::new();
    if let Some(rows) = minimum
        .get("duplicate_resolutions")
        .and_then(Value::as_array)
    {
        for row in rows {
            if let (Some(sd), Some(wid), Some(canon)) = (
                row.get("search_digest").and_then(Value::as_str),
                row.get("work_id").and_then(Value::as_str),
                row.get("canonical_work_id").and_then(Value::as_str),
            ) {
                resolutions.insert((sd.to_string(), wid.to_string()), canon.to_string());
            }
        }
    }
    for (key, (form, sid)) in &duplicates {
        if !resolutions.contains_key(key) {
            push_gap(
                &mut gaps,
                "duplicate_unbound",
                "openness_reading_gap",
                &both,
                form,
                Some((sid, &key.0)),
                Some(&key.1),
            );
        }
    }
    for ((sd, wid), canon) in &resolutions {
        if !duplicates.contains_key(&(sd.clone(), wid.clone())) {
            push_gap(
                &mut gaps,
                "duplicate_unbound",
                "openness_reading_gap",
                &both,
                statement,
                None,
                Some(wid),
            );
            continue;
        }
        let decisive = searches_by_digest.get(sd).is_some_and(|s| {
            iter_search_dispositions(s)
                .iter()
                .any(|(w, d)| w == canon && matches!(d.as_str(), "relevant" | "contradictory"))
        });
        if !decisive {
            push_gap(
                &mut gaps,
                "duplicate_source_not_decisive",
                "openness_reading_gap",
                &both,
                statement,
                None,
                Some(wid),
            );
        } else {
            required
                .entry(canon.clone())
                .or_insert_with(|| (statement.to_string(), String::new(), sd.clone()));
        }
    }

    let pinned_reading_digests: BTreeSet<&str> = minimum
        .get("reading_digests")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let mut fulltext_versions = BTreeSet::new();
    if let Some(readings) = snapshot.records.get("reading") {
        for stored in readings.values() {
            if pinned_reading_digests.contains(stored.digest.as_str())
                && stored.value.get("depth").and_then(Value::as_str) == Some("fulltext")
                && let Some(vid) = stored.value.get("version_id").and_then(Value::as_str)
            {
                fulltext_versions.insert(vid.to_string());
            }
        }
    }

    let active_deferred: BTreeSet<String> = snapshot
        .list_kind("source_deferral")
        .values()
        .filter(|d| {
            d.get("status").and_then(Value::as_str) == Some("active")
                && d.get("profile").and_then(Value::as_str) == Some("research")
        })
        .filter_map(|d| {
            d.get("version_id")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect();

    let mut family_map: BTreeMap<(String, String), String> = BTreeMap::new();
    if let Some(fams) = minimum.get("family_readings").and_then(Value::as_array) {
        for row in fams {
            if let (Some(sd), Some(wid), Some(vid)) = (
                row.get("search_digest").and_then(Value::as_str),
                row.get("work_id").and_then(Value::as_str),
                row.get("version_id").and_then(Value::as_str),
            ) {
                family_map.insert((sd.to_string(), wid.to_string()), vid.to_string());
            }
        }
    }

    for (wid, (form, sid, sd)) in &required {
        let target_ver = family_map.get(&(sd.clone(), wid.clone())).unwrap_or(wid);
        if active_deferred.contains(wid) || active_deferred.contains(target_ver) {
            push_gap(
                &mut gaps,
                "reading_deferred",
                "openness_reading_gap",
                &both,
                form,
                Some((sid, sd)),
                Some(wid),
            );
        }
        if !fulltext_versions.contains(target_ver) {
            push_gap(
                &mut gaps,
                "reading_missing",
                "openness_reading_gap",
                &both,
                form,
                Some((sid, sd)),
                Some(wid),
            );
        }
    }

    match minimum.get("settling_work_id").and_then(Value::as_str) {
        None => push_gap(
            &mut gaps,
            "settling_undeclared",
            "openness_settling_source",
            &["already_solved"],
            statement,
            None,
            None,
        ),
        Some(settling) => {
            if let Some((form, sid, sd)) = required.get(settling) {
                push_gap(
                    &mut gaps,
                    "settling_declared",
                    "openness_settling_source",
                    &["supported_open"],
                    form,
                    Some((sid, sd)),
                    Some(settling),
                );
            } else {
                push_gap(
                    &mut gaps,
                    "settling_not_decisive",
                    "openness_settling_source",
                    &both,
                    statement,
                    None,
                    Some(settling),
                );
            }
        }
    }

    Ok(gaps)
}

pub fn forecast_openness_outcomes(gaps: &[Value]) -> Value {
    let is_blocked = |outcome: &str| {
        gaps.iter().any(|g| {
            g.get("outcomes")
                .and_then(Value::as_array)
                .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some(outcome)))
        })
    };
    json!({
        "supported_open": if is_blocked("supported_open") { "blocked" } else { "possible" },
        "already_solved": if is_blocked("already_solved") { "blocked" } else { "possible" },
    })
}

fn parse_strict_iso_calendar_date(raw: &str, label: &str) -> CoreResult<chrono::NaiveDate> {
    let trimmed = raw.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() != 10 || !trimmed.is_ascii() || bytes[4] != b'-' || bytes[7] != b'-' {
        return Err(CoreError::Validation(format!(
            "openness_search_date: {label} '{trimmed}' must be a valid YYYY-MM-DD calendar date"
        )));
    }
    chrono::NaiveDate::parse_from_str(trimmed, "%Y-%m-%d").map_err(|_| {
        CoreError::Validation(format!(
            "openness_search_date: {label} '{trimmed}' is not a valid YYYY-MM-DD calendar date"
        ))
    })
}

pub(crate) fn validate_openness_finding_against_store(
    finding: &Value,
    statement: &str,
    snapshot: &StoreSnapshot,
    delivered: Option<&BTreeSet<String>>,
) -> CoreResult<()> {
    let minimum = finding
        .get("minimum")
        .filter(|v| !v.is_null())
        .ok_or_else(|| {
            CoreError::Validation(
                "openness_minimum_required: resolved openness requires its pinned schema-2 or schema-3 minimum"
                    .into(),
            )
        })?;
    let outcome = match finding.get("outcome") {
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if OPENNESS_OUTCOMES.contains(&trimmed) {
                trimmed
            } else {
                return Err(CoreError::Validation(format!(
                    "openness_outcome_invalid: findings.openness.outcome '{trimmed}' must be one of {OPENNESS_OUTCOMES:?}"
                )));
            }
        }
        _ => {
            return Err(CoreError::Validation(format!(
                "openness_outcome_invalid: findings.openness.outcome is required alongside findings.openness.minimum and must be one of {OPENNESS_OUTCOMES:?}"
            )));
        }
    };
    let gaps = list_minimum_gaps_inner(minimum, statement, snapshot, false)?;
    let bound: BTreeSet<String> = match finding.get("evidence") {
        None | Some(Value::Null) if delivered.is_some() => BTreeSet::new(),
        None | Some(Value::Null) => {
            return Err(CoreError::Validation(
                "openness_evidence_mismatch: findings.openness.evidence is required alongside findings.openness.minimum"
                    .into(),
            ));
        }
        Some(Value::Array(arr)) => {
            let mut set = BTreeSet::new();
            for item in arr {
                let s = item
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        CoreError::Validation(
                            "openness_evidence_mismatch: findings.openness.evidence entries must be non-empty strings"
                                .into(),
                        )
                    })?;
                set.insert(s.to_string());
            }
            set
        }
        Some(_) => {
            return Err(CoreError::Validation(
                "openness_evidence_mismatch: findings.openness.evidence must be an array of digest strings"
                    .into(),
            ));
        }
    };
    let searched_at_raw = match finding.get("searched_at") {
        Some(Value::String(s)) if !s.trim().is_empty() => s.trim(),
        _ => {
            return Err(CoreError::Validation(
                "openness_search_date: findings.openness.searched_at must be a valid YYYY-MM-DD calendar date"
                    .into(),
            ));
        }
    };
    let searched_at_date =
        parse_strict_iso_calendar_date(searched_at_raw, "findings.openness.searched_at")?;
    let searches_by_digest = index_searches_by_digest(snapshot);

    if let Some(items) = minimum.get("searches").and_then(Value::as_array) {
        for item in items {
            let sd = item
                .get("search_digest")
                .and_then(Value::as_str)
                .unwrap_or("");
            if !bound.contains(sd) || delivered.is_some_and(|d| !d.contains(sd)) {
                let reason = if delivered.is_some() {
                    "not delivered and bound"
                } else {
                    "not bound in findings.openness.evidence"
                };
                return Err(CoreError::Validation(format!(
                    "openness_evidence_mismatch: search digest '{sd}' {reason}"
                )));
            }
            if let Some(s) = searches_by_digest.get(sd) {
                let cap_date_raw = s
                    .get("captured_at")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .map(|ts| ts.get(..10).unwrap_or(ts))
                    .unwrap_or("");
                if !cap_date_raw.is_empty() {
                    let cap_date = parse_strict_iso_calendar_date(
                        cap_date_raw,
                        "literature_search.captured_at",
                    )?;
                    if cap_date > searched_at_date {
                        return Err(CoreError::Validation(format!(
                            "openness_search_date: finding date '{searched_at_raw}' predates search capture '{cap_date_raw}'"
                        )));
                    }
                }
            }
        }
    }
    if let Some(rds) = minimum.get("reading_digests").and_then(Value::as_array) {
        for rd in rds.iter().filter_map(Value::as_str) {
            if !bound.contains(rd) || delivered.is_some_and(|d| !d.contains(rd)) {
                let reason = if delivered.is_some() {
                    "not delivered and bound"
                } else {
                    "not bound in findings.openness.evidence"
                };
                return Err(CoreError::Validation(format!(
                    "openness_evidence_mismatch: reading digest '{rd}' {reason}"
                )));
            }
        }
    }
    for gap in &gaps {
        let blocks = gap
            .get("outcomes")
            .and_then(Value::as_array)
            .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some(outcome)));
        if blocks {
            let code = gap
                .get("code")
                .and_then(Value::as_str)
                .unwrap_or("openness_gap");
            let cond = gap
                .get("condition")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            return Err(CoreError::Validation(format!(
                "{code}: condition '{cond}' blocks openness outcome '{outcome}'"
            )));
        }
    }
    if outcome == "supported_open" {
        let beta_deferrals =
            evaluate_domain_profiles(minimum, statement, snapshot)?.beta_venue_deferrals;
        if !beta_deferrals.is_empty() {
            let deferred_sources = beta_deferrals
                .iter()
                .filter_map(|entry| entry.get("source").and_then(Value::as_str))
                .collect::<Vec<&str>>()
                .join(", ");
            return Err(CoreError::Validation(format!(
                "openness_beta_venue_deferred: cannot clear supported_open while beta venue '{deferred_sources}' is deferred; record status 'unresolved' or use override export"
            )));
        }
    }
    Ok(())
}

fn audit_openness_minimum(
    finding: &Value,
    statement: &str,
    snapshot: &StoreSnapshot,
    delivered: &BTreeSet<String>,
) -> CoreResult<()> {
    validate_openness_finding_against_store(finding, statement, snapshot, Some(delivered))
}

pub fn export_openness_packet(
    workspace: &Path,
    spec: Value,
    destination: Option<&Path>,
    accept_gaps: bool,
) -> CoreResult<Value> {
    export_openness_packet_with_options(workspace, spec, destination, accept_gaps, false)
}

pub fn export_openness_packet_with_options(
    workspace: &Path,
    spec: Value,
    destination: Option<&Path>,
    accept_gaps: bool,
    preview: bool,
) -> CoreResult<Value> {
    let obj = require_obj(&spec, "openness export spec")?;
    let assignment_id = if preview {
        obj.get("assignment_id")
            .filter(|v| !v.is_null())
            .map(|_| require_str(obj, "assignment_id").map(str::to_string))
            .transpose()?
    } else {
        Some(require_str(obj, "assignment_id")?.to_string())
    };
    let reviewer_id = if preview {
        obj.get("reviewer_id")
            .filter(|v| !v.is_null())
            .map(|_| require_str(obj, "reviewer_id").map(str::to_string))
            .transpose()?
    } else {
        Some(require_str(obj, "reviewer_id")?.to_string())
    };
    let min_spec = require_obj(
        obj.get("minimum").ok_or_else(|| {
            CoreError::Validation(
                "spec missing 'minimum' object (expected {\"minimum\": {\"searches\": [{\"formulation\": \"...\", \"search_id\": \"...\"}]}}; run `exactory research example problem-openness-export`)"
                    .into(),
            )
        })?,
        "spec.minimum",
    )?;

    let store = ResearchStore::open(workspace, false)?;
    let snap = store.load_snapshot()?;
    let statement_rec = find_current_statement(&snap).ok_or_else(|| {
        CoreError::Validation("problem_statement_missing: no current problem_statement".into())
    })?;
    let statement =
        require_str(require_obj(&statement_rec, "statement")?, "statement")?.to_string();
    let neighbours = statement_rec
        .get("neighbours")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let claim_digest = compute_statement_digest(&statement_rec)?;
    let subject_digest = compute_canonical_digest(&statement_rec)?;

    let mut bound_searches = Vec::new();
    let mut evidence_entries = Vec::new();
    let mut seen_digests = BTreeSet::new();
    let mut max_capture_date = String::new();
    let mut shared_groups: BTreeMap<String, (BTreeSet<String>, BTreeSet<String>)> = BTreeMap::new();
    let mut url_only_ids = BTreeSet::new();

    let spec_searches = min_spec
        .get("searches")
        .and_then(Value::as_array)
        .ok_or_else(|| CoreError::Validation("spec.minimum.searches must be an array".into()))?;
    for entry in spec_searches {
        let eobj = require_obj(entry, "spec.minimum.searches[]")?;
        let formulation = require_str(eobj, "formulation")?.to_string();
        let search_id = require_str(eobj, "search_id")?;
        let stored = snap
            .records
            .get("literature_search")
            .and_then(|m| m.get(search_id))
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "openness_search_missing: unknown search '{search_id}'"
                ))
            })?;
        collect_search_url_only_ids(&stored.value, &mut url_only_ids);
        let search_ev_digest = compute_canonical_digest(&json!({
            "responses": stored.value.get("responses").cloned().unwrap_or_else(|| json!([])),
            "dispositions": stored.value.get("dispositions").cloned().unwrap_or_else(|| json!({})),
        }))?;
        let group = shared_groups.entry(search_ev_digest).or_default();
        group.0.insert(search_id.to_string());
        group.1.insert(formulation.clone());
        if let Some(cap) = stored.value.get("captured_at").and_then(Value::as_str) {
            let d = cap.get(..10).unwrap_or(cap);
            if d > max_capture_date.as_str() {
                max_capture_date = d.to_string();
            }
        }
        let mut bound_entry = json!({
            "formulation": formulation,
            "search_digest": stored.digest,
        });
        if let Some(note_val) = eobj.get("coverage_note")
            && !note_val.is_null()
        {
            let note = note_val.as_str().map(str::trim).filter(|s| !s.is_empty()).ok_or_else(
                || {
                    CoreError::Validation(
                        "spec.minimum.searches[].coverage_note must be a non-empty string when present"
                            .into(),
                    )
                },
            )?;
            if let Some(bobj) = bound_entry.as_object_mut() {
                bobj.insert("coverage_note".into(), Value::String(note.to_string()));
            }
        }
        bound_searches.push(bound_entry);
        if seen_digests.insert(stored.digest.clone()) {
            evidence_entries.push(json!({
                "kind": "literature_search",
                "id": search_id,
                "digest": stored.digest,
            }));
        }
    }

    let mut reading_digests: Vec<String> = min_spec
        .get("reading_digests")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    if reading_digests.is_empty()
        && let Some(readings) = snap.records.get("reading")
    {
        for (rid, stored) in readings {
            if stored.value.get("depth").and_then(Value::as_str) == Some("fulltext") {
                reading_digests.push(stored.digest.clone());
                if seen_digests.insert(stored.digest.clone()) {
                    evidence_entries.push(json!({
                        "kind": "reading",
                        "id": rid,
                        "digest": stored.digest,
                    }));
                }
            }
        }
    } else if let Some(readings) = snap.records.get("reading") {
        for rd in &reading_digests {
            if let Some((rid, _)) = readings.iter().find(|(_, s)| &s.digest == rd)
                && seen_digests.insert(rd.clone())
            {
                evidence_entries.push(json!({
                    "kind": "reading",
                    "id": rid,
                    "digest": rd,
                }));
            }
        }
    }

    let supporting_digests: Vec<String> = if let Some(ids) = min_spec
        .get("supporting_reading_ids")
        .and_then(Value::as_array)
    {
        ids.iter()
            .filter_map(Value::as_str)
            .filter_map(|rid| {
                snap.records
                    .get("reading")?
                    .get(rid)
                    .map(|s| s.digest.clone())
            })
            .collect()
    } else {
        min_spec
            .get("supporting_reading_digests")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    };

    let schema_version_val = min_spec
        .get("schema_version")
        .filter(|val| !val.is_null())
        .cloned()
        .unwrap_or_else(|| json!(OPENNESS_MINIMUM_SCHEMA_V2_VERSION));
    let mut minimum = json!({
        "schema_version": schema_version_val,
        "statement": statement,
        "neighbours": neighbours,
        "searches": bound_searches,
        "reading_digests": reading_digests,
        "settling_work_id": min_spec.get("settling_work_id").cloned().unwrap_or(Value::Null),
        "duplicate_resolutions": min_spec.get("duplicate_resolutions").cloned().unwrap_or_else(|| json!([])),
        "family_readings": min_spec.get("family_readings").cloned().unwrap_or_else(|| json!([])),
        "supporting_reading_digests": supporting_digests,
        "results": min_spec.get("results").cloned().unwrap_or_else(|| json!([])),
    });
    if let Some(domain_profiles) = min_spec.get("domain_profiles").filter(|val| !val.is_null())
        && let Some(min_map) = minimum.as_object_mut()
    {
        min_map.insert("domain_profiles".into(), domain_profiles.clone());
    }

    let artifacts = store.build_artifact_store();
    let gaps = list_minimum_gaps_inner(&minimum, &statement, &snap, preview && accept_gaps)?;
    let beta_venue_deferrals = collect_beta_venue_deferrals(&snap, &minimum, &artifacts)?;
    let mut forecast = forecast_openness_outcomes(&gaps);
    if !accept_gaps
        && forecast["supported_open"] == "blocked"
        && forecast["already_solved"] == "blocked"
    {
        return Err(CoreError::Validation(format!(
            "openness_minimum_blocked: both resolved outcomes are blocked by {} gap(s) (pass --accept-gaps to export anyway)",
            gaps.len()
        )));
    }
    if !beta_venue_deferrals.is_empty()
        && let Some(forecast_map) = forecast.as_object_mut()
    {
        forecast_map.insert("supported_open".into(), json!("blocked"));
    }

    let shared_search_evidence: Vec<Value> = shared_groups
        .into_iter()
        .filter(|(_, (sids, _))| sids.len() > 1)
        .map(|(ev_digest, (sids, forms))| {
            json!({
                "evidence_digest": ev_digest,
                "search_ids": sids.into_iter().collect::<Vec<String>>(),
                "formulations": forms.into_iter().collect::<Vec<String>>(),
            })
        })
        .collect();
    if let Some(readings) = snap.records.get("reading") {
        let included_readings: BTreeSet<&str> = reading_digests
            .iter()
            .chain(supporting_digests.iter())
            .map(String::as_str)
            .collect();
        for stored in readings.values() {
            if included_readings.contains(stored.digest.as_str())
                && let Some(vid) = stored.value.get("version_id").and_then(Value::as_str)
            {
                record_url_only_id(vid, &mut url_only_ids);
            }
        }
    }
    if let Some(settling) = min_spec.get("settling_work_id").and_then(Value::as_str) {
        record_url_only_id(settling, &mut url_only_ids);
    }
    for (field, keys) in [
        (
            "duplicate_resolutions",
            &["work_id", "canonical_work_id"][..],
        ),
        ("family_readings", &["work_id", "version_id"][..]),
    ] {
        if let Some(rows) = min_spec.get(field).and_then(Value::as_array) {
            for row in rows {
                for key in keys {
                    if let Some(val) = row.get(*key).and_then(Value::as_str) {
                        record_url_only_id(val, &mut url_only_ids);
                    }
                }
            }
        }
    }
    let url_only_work_ids: Vec<String> = url_only_ids.into_iter().collect();

    let mut packet = json!({
        "kind": "result",
        "protocol": "exactory-openness-reading-v7",
        "assignment_id": assignment_id,
        "reviewer": reviewer_id,
        "subject": statement_rec,
        "subject_digest": subject_digest,
        "claim_digest": claim_digest,
        "evidence": evidence_entries,
        "shared_search_evidence": shared_search_evidence,
        "url_only_work_ids": url_only_work_ids,
        "scientific_context": {
            "openness_minimum": minimum,
            "minimum_gaps": gaps,
            "audit_forecast": {
                "searched_through": max_capture_date,
                "outcomes": forecast,
            },
        },
    });
    if let Some(sci_map) = packet
        .get_mut("scientific_context")
        .and_then(Value::as_object_mut)
    {
        insert_beta_venue_deferral_fields(sci_map, beta_venue_deferrals);
    }
    if preview && let Some(map) = packet.as_object_mut() {
        map.insert("preview".into(), Value::Bool(true));
    }
    let encoded = encode_canonical_json(&packet)?;
    let artifact = if preview {
        None
    } else {
        Some(artifacts.put_bytes(encoded.as_bytes(), "application/json")?)
    };

    if let Some(dest) = destination {
        fs::create_dir_all(dest).map_err(|e| CoreError::format_io(dest, e))?;
        let mut pretty =
            serde_json::to_string_pretty(&packet).map_err(|e| CoreError::Json(e.to_string()))?;
        pretty.push('\n');
        write_atomic_bytes(&dest.join("packet.json"), pretty.as_bytes(), false)?;
        let mut fc_pretty = serde_json::to_string_pretty(&json!({
            "forecast": forecast,
            "minimum_gaps": gaps,
        }))
        .map_err(|e| CoreError::Json(e.to_string()))?;
        fc_pretty.push('\n');
        write_atomic_bytes(&dest.join("forecast.json"), fc_pretty.as_bytes(), false)?;
    }

    if let Some(art) = artifact {
        Ok(json!({
            "artifact": art,
            "packet": packet,
            "minimum_gaps": gaps,
            "forecast": forecast,
        }))
    } else {
        Ok(json!({
            "preview": true,
            "packet_digest": crate::fs_atomic::compute_sha256_hex(encoded.as_bytes()),
            "packet": packet,
            "minimum_gaps": gaps,
            "forecast": forecast,
        }))
    }
}

fn is_first_question_reported(first_question: Option<&Value>) -> bool {
    let Some(fq) = first_question.and_then(Value::as_object) else {
        return false;
    };
    fq.get("field_has_question").and_then(Value::as_bool) == Some(true)
        || fq.get("status").and_then(Value::as_str) == Some("field_has_question")
        || fq.get("verdict").and_then(Value::as_str) == Some("field_has_question")
}

pub fn record_problem_openness(
    workspace: &Path,
    assignment_id: &str,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    if assignment_id.trim().is_empty() {
        return Err(CoreError::Usage("assignment_id must not be empty".into()));
    }
    let store = ResearchStore::open(workspace, false)?;
    let artifacts = store.build_artifact_store();
    let payload = json!({"assignment_id": assignment_id});
    let mut pending_refusal: Option<(String, String)> = None;

    let result = store.mutate_with_revision(
        "problem.openness",
        payload,
        Some(expected_revision),
        request_id,
        |tx, _rev| {
            let snap = store.load_snapshot()?;
            let asg = snap
                .get_record("review_assignment", assignment_id)
                .ok_or_else(|| {
                    CoreError::Validation(format!("unknown review_assignment '{assignment_id}'"))
                })?;
            if asg.get("role").and_then(Value::as_str) != Some("native_math") {
                return Err(CoreError::Validation(
                    "review_context_unverified: openness requires a native_math review assignment"
                        .into(),
                ));
            }
            let state = assess_assignment_state(&snap, assignment_id)?;
            if state.get("ready").and_then(Value::as_bool) != Some(true) {
                return Err(CoreError::Validation(format!(
                    "review_context_unverified: assignment '{assignment_id}' is not ready"
                )));
            }

            let packet_ref: ArtifactRef = serde_json::from_value(
                asg.get("context")
                    .and_then(|c| c.get("native_packet"))
                    .cloned()
                    .ok_or_else(|| {
                        CoreError::Validation(
                            "native_math assignment missing context.native_packet".into(),
                        )
                    })?,
            )
            .map_err(|e| {
                CoreError::Validation(format!("invalid native_packet ArtifactRef: {e}"))
            })?;
            let packet: Value = serde_json::from_slice(&artifacts.read_verified(&packet_ref)?)
                .map_err(|e| CoreError::Json(format!("invalid native_packet JSON: {e}")))?;

            let out_ref: ArtifactRef =
                serde_json::from_value(state.get("output").cloned().ok_or_else(|| {
                    CoreError::Validation("missing observed review output".into())
                })?)
                .map_err(|e| {
                    CoreError::Validation(format!("invalid review output ArtifactRef: {e}"))
                })?;
            let output: Value = serde_json::from_slice(&artifacts.read_verified(&out_ref)?)
                .map_err(|e| CoreError::Json(format!("invalid review output JSON: {e}")))?;

            let schema_ver = output.get("schema_version").and_then(Value::as_u64);
            let findings = require_obj(
                output.get("findings").ok_or_else(|| {
                    CoreError::Validation("invalid_record: missing findings".into())
                })?,
                "output.findings",
            )?;
            if schema_ver == Some(2) {
                for key in RESULT_FINDING_KEYS {
                    let _ = require_str(findings, key)?;
                }
                if output.get("decision").and_then(Value::as_str) != Some("approve")
                    || output.get("subject_digest") != packet.get("subject_digest")
                    || output.get("claim_digest") != packet.get("claim_digest")
                    || output.get("reviewer") != packet.get("reviewer")
                    || packet.get("kind").and_then(Value::as_str) != Some("result")
                {
                    return Err(CoreError::Validation(
                        "review_packet_mismatch: observed schema-2 native result does not match packet"
                            .into(),
                    ));
                }
            } else if schema_ver != Some(3) {
                return Err(CoreError::Validation(
                    "review_packet_mismatch: expected native result schema_version 2 or 3".into(),
                ));
            }

            let mut finding = findings.get("openness").cloned().ok_or_else(|| {
                CoreError::Validation("invalid_record: missing findings.openness".into())
            })?;
            let fobj = finding.as_object_mut().ok_or_else(|| {
                CoreError::Validation("findings.openness must be an object".into())
            })?;
            if schema_ver == Some(3)
                && let Some(sci) = packet.get("scientific_context")
            {
                fobj.insert(
                    "statement_digest".into(),
                    packet.get("claim_digest").cloned().unwrap_or(Value::Null),
                );
                if let Some(st) = sci
                    .get("audit_forecast")
                    .and_then(|a| a.get("searched_through"))
                {
                    fobj.insert("searched_at".into(), st.clone());
                }
                if let Some(min) = sci.get("openness_minimum") {
                    fobj.insert("minimum".into(), min.clone());
                }
            }

            let outcome = fobj
                .get("outcome")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if !OPENNESS_OUTCOMES.contains(&outcome.as_str()) {
                return Err(CoreError::Validation(format!(
                    "invalid openness outcome '{outcome}' (expected supported_open, already_solved, or unresolved)"
                )));
            }
            let _ = require_str(fobj, "searched_at")?;
            let _ = require_str(fobj, "reason")?;

            let statement_rec = find_current_statement(&snap).ok_or_else(|| {
                CoreError::Validation("openness_statement_mismatch: no current statement".into())
            })?;
            let expected_stmt_digest = compute_statement_digest(&statement_rec)?;
            if fobj.get("statement_digest").and_then(Value::as_str)
                != Some(expected_stmt_digest.as_str())
                || packet.get("claim_digest").and_then(Value::as_str)
                    != Some(expected_stmt_digest.as_str())
            {
                return Err(CoreError::Validation(
                    "openness_statement_mismatch: finding does not match exact current statement digest"
                        .into(),
                ));
            }

            let delivered: BTreeSet<String> = packet
                .get("evidence")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|e| e.get("digest").and_then(Value::as_str).map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            if schema_ver == Some(3) {
                fobj.insert(
                    "evidence".into(),
                    Value::Array(delivered.iter().cloned().map(Value::String).collect()),
                );
            }
            let ev_list: BTreeSet<String> = fobj
                .get("evidence")
                .and_then(Value::as_array)
                .filter(|a| !a.is_empty())
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .ok_or_else(|| {
                    CoreError::Validation(
                        "invalid_record: openness.evidence must be non-empty".into(),
                    )
                })?;
            if !ev_list.is_subset(&delivered) {
                return Err(CoreError::Validation(
                    "openness_evidence_mismatch: openness finding cites undelivered evidence"
                        .into(),
                ));
            }

            let stmt_text = statement_rec
                .get("statement")
                .and_then(Value::as_str)
                .unwrap_or("");
            if outcome != "unresolved" {
                audit_openness_minimum(&finding, stmt_text, &snap, &delivered)?;
                let packet_min = packet
                    .get("scientific_context")
                    .and_then(|s| s.get("openness_minimum"));
                if let Some(pmin) = packet_min
                    && encode_canonical_json(finding.get("minimum").unwrap_or(&Value::Null))?
                        != encode_canonical_json(pmin)?
                {
                    return Err(CoreError::Validation(
                        "openness_evidence_mismatch: finding minimum differs from supplied packet minimum"
                            .into(),
                    ));
                }
            }

            let attempt_id = state
                .get("attempt_id")
                .and_then(Value::as_str)
                .unwrap_or("");
            if let Some(gaps_val) = finding.get("gaps").filter(|v| !v.is_null()) {
                let gap_res = match gaps_val.as_array() {
                    Some(gaps_arr) => {
                        let delivered_units = extract_delivered_units(&packet);
                        let snap_readings = snap.list_kind("reading");
                        let snap_works = snap.list_kind("work");
                        let snap_sources = snap.list_kind("source");
                        validate_gap_basis_with_store(
                            gaps_arr,
                            &delivered_units,
                            &snap_readings,
                            &snap_works,
                            &snap_sources,
                        )
                    }
                    None => Err(build_gap_error(
                        "gap_fields",
                        "gaps".to_string(),
                        "findings.openness.gaps must be an array",
                        &["formulation", "basis"],
                    )),
                };
                if let Err(diag) = gap_res {
                    let detail = diag.to_string();
                    if !attempt_id.is_empty() {
                        pending_refusal = Some((attempt_id.to_string(), detail.clone()));
                    }
                    return Err(CoreError::Validation(format!("openness.finding: {detail}")));
                }
            }

            let first_question_withdrawn = is_first_question_reported(output.get("first_question"))
                || is_first_question_reported(finding.get("first_question"))
                || is_first_question_reported(findings.get("first_question"));
            let refused_attempts = collect_refusal_trace_for_assignments(
                &snap.list_kind("review_output_refusal"),
                &BTreeSet::from([assignment_id.to_string()]),
            );

            let stmt_id = statement_rec
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let effective_minimum = resolve_effective_openness_minimum(
                packet.pointer("/scientific_context/openness_minimum"),
                &finding,
            );
            let beta_venue_deferrals = match effective_minimum {
                Some(min) if is_schema_v3_minimum(min) => {
                    collect_beta_venue_deferrals(&snap, min, &artifacts)?
                }
                _ => Vec::new(),
            };
            let mut rec = finding.as_object().cloned().unwrap_or_default();
            rec.insert("id".into(), Value::String(assignment_id.to_string()));
            rec.insert(
                "assignment_id".into(),
                Value::String(assignment_id.to_string()),
            );
            rec.insert("statement_id".into(), Value::String(stmt_id));
            rec.insert("refused_attempts".into(), Value::Array(refused_attempts));
            insert_beta_venue_deferral_fields(&mut rec, beta_venue_deferrals);
            if first_question_withdrawn {
                rec.insert("first_question_withdrawn".into(), Value::Bool(true));
            }
            rec.insert("review".into(), output);
            let stored = Value::Object(rec);

            put_immutable_record(tx, "problem_openness", assignment_id, stored.clone())?;
            Ok(stored)
        },
    );

    match result {
        Ok(value) => Ok(value),
        Err(err) => {
            if let Some((attempt_id, detail)) = pending_refusal {
                persist_auto_refusal(
                    &store,
                    assignment_id,
                    &attempt_id,
                    "openness.finding",
                    &detail,
                    request_id,
                );
            }
            Err(err)
        }
    }
}

pub fn assess_openness(snapshot: &StoreSnapshot) -> Vec<Value> {
    let Some(statement) = find_current_statement(snapshot) else {
        return vec![json!({"code": "problem_statement_missing"})];
    };
    let latest = snapshot.find_latest_record("problem_openness");
    let Some(finding) = latest else {
        return vec![json!({"code": "problem_openness_missing"})];
    };
    let Ok(stmt_digest) = compute_statement_digest(&statement) else {
        return vec![json!({"code": "problem_openness_stale"})];
    };
    if finding.get("statement_digest").and_then(Value::as_str) != Some(stmt_digest.as_str()) {
        return vec![json!({"code": "problem_openness_stale"})];
    }
    let outcome = finding.get("outcome").and_then(Value::as_str);
    let mut obligations = match outcome {
        Some("supported_open") => Vec::new(),
        Some("already_solved") => vec![json!({"code": "problem_openness_already_solved"})],
        _ => vec![json!({"code": "problem_openness_unresolved"})],
    };
    if outcome != Some("already_solved") {
        if let Some(deferrals) = finding
            .get("beta_venue_deferrals")
            .and_then(Value::as_array)
            .filter(|entries| !entries.is_empty())
        {
            append_recheck_obligations(&mut obligations, deferrals);
        } else if finding.get("beta_venue_deferred").and_then(Value::as_bool) == Some(true) {
            obligations.push(json!({
                "code": BETA_VENUE_RECHECK_OBLIGATION,
                "beta_venue_deferred": true,
                "tags": [BETA_VENUE_DEFERRED_TAG],
            }));
        } else if let Some(min) = finding.get("minimum")
            && is_schema_v3_minimum(min)
            && let Ok(profile_outcome) = evaluate_domain_profiles(
                min,
                statement
                    .get("statement")
                    .and_then(Value::as_str)
                    .unwrap_or(""),
                snapshot,
            )
            && !profile_outcome.beta_venue_deferrals.is_empty()
        {
            append_recheck_obligations(&mut obligations, &profile_outcome.beta_venue_deferrals);
        }
    }
    obligations
}
