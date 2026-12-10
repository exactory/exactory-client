use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use serde_json::{Map, Value, json};

use crate::error::{CoreError, CoreResult};
use crate::fs_atomic::{compute_sha256_hex, write_atomic_bytes};
use crate::problem::{compute_statement_digest, find_current_statement};
use crate::review::{
    assess_assignment_state, collect_refusal_trace_for_assignments, persist_auto_refusal,
    put_immutable_record,
};
use crate::store::{
    ArtifactRef, ResearchStore, StoreSnapshot, compute_canonical_digest, encode_canonical_json,
    validate_sha256_hex,
};
use crate::validation::match_normalized_excerpt;

pub const OPENNESS_OUTCOMES: &[&str] = &["supported_open", "already_solved", "unresolved"];
pub const COVERAGE_KINDS: &[&str] = &["complete", "top_k", "bounded_unordered"];
pub const GAP_BASIS_PROTOCOL: &str = "exactory-openness-gap-basis-v1";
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

pub fn validate_openness_minimum(minimum: &Value) -> CoreResult<()> {
    let obj = require_obj(minimum, "openness_minimum")?;
    if obj.get("schema_version").and_then(Value::as_u64) != Some(2) {
        return Err(CoreError::Validation(
            "openness_minimum.schema_version must equal 2".into(),
        ));
    }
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
) -> CoreResult<Vec<String>> {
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
                    "openness_search_missing: formulation '{form}' not in statement or neighbours"
                )));
            }
            let matches_q = search.get("question").and_then(Value::as_str) == Some(form);
            let in_queries = search
                .get("queries")
                .and_then(Value::as_array)
                .is_some_and(|qs| qs.iter().any(|q| q.as_str() == Some(form)));
            if !matches_q && !in_queries {
                return Err(CoreError::Validation(format!(
                    "openness_statement_mismatch: bound search '{}' does not address formulation '{form}' (an exact string match is required on either literature_search.question or an element of literature_search.queries)",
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
    Ok(unsearched)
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
    let unsearched =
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

fn audit_openness_minimum(
    finding: &Value,
    statement: &str,
    snapshot: &StoreSnapshot,
    delivered: &BTreeSet<String>,
) -> CoreResult<()> {
    let minimum = finding.get("minimum").ok_or_else(|| {
        CoreError::Validation(
            "openness_minimum_required: resolved openness requires its pinned schema-2 minimum"
                .into(),
        )
    })?;
    let outcome = finding.get("outcome").and_then(Value::as_str).unwrap_or("");
    let gaps = list_minimum_gaps(minimum, statement, snapshot)?;
    let bound: BTreeSet<String> = finding
        .get("evidence")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let searched_at = finding
        .get("searched_at")
        .and_then(Value::as_str)
        .unwrap_or("");
    let searches_by_digest = index_searches_by_digest(snapshot);

    if let Some(items) = minimum.get("searches").and_then(Value::as_array) {
        for item in items {
            let sd = item
                .get("search_digest")
                .and_then(Value::as_str)
                .unwrap_or("");
            if !bound.contains(sd) || !delivered.contains(sd) {
                return Err(CoreError::Validation(format!(
                    "openness_evidence_mismatch: search digest '{sd}' not delivered and bound"
                )));
            }
            if let Some(s) = searches_by_digest.get(sd) {
                let cap_date = s
                    .get("captured_at")
                    .and_then(Value::as_str)
                    .map(|ts| ts.get(..10).unwrap_or(ts))
                    .unwrap_or("");
                if !cap_date.is_empty() && cap_date > searched_at {
                    return Err(CoreError::Validation(format!(
                        "openness_search_date: finding date '{searched_at}' predates search capture '{cap_date}'"
                    )));
                }
            }
        }
    }
    if let Some(rds) = minimum.get("reading_digests").and_then(Value::as_array) {
        for rd in rds.iter().filter_map(Value::as_str) {
            if !bound.contains(rd) || !delivered.contains(rd) {
                return Err(CoreError::Validation(format!(
                    "openness_evidence_mismatch: reading digest '{rd}' not delivered and bound"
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
    Ok(())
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
        bound_searches.push(json!({
            "formulation": formulation,
            "search_digest": stored.digest,
        }));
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

    let minimum = json!({
        "schema_version": 2,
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

    let gaps = list_minimum_gaps_inner(&minimum, &statement, &snap, preview && accept_gaps)?;
    let forecast = forecast_openness_outcomes(&gaps);
    if !accept_gaps
        && forecast["supported_open"] == "blocked"
        && forecast["already_solved"] == "blocked"
    {
        return Err(CoreError::Validation(format!(
            "openness_minimum_blocked: both resolved outcomes are blocked by {} gap(s) (pass --accept-gaps to export anyway)",
            gaps.len()
        )));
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
    if preview && let Some(map) = packet.as_object_mut() {
        map.insert("preview".into(), Value::Bool(true));
    }
    let encoded = encode_canonical_json(&packet)?;
    let artifact = if preview {
        None
    } else {
        Some(
            store
                .build_artifact_store()
                .put_bytes(encoded.as_bytes(), "application/json")?,
        )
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
            let mut rec = finding.as_object().cloned().unwrap_or_default();
            rec.insert("id".into(), Value::String(assignment_id.to_string()));
            rec.insert(
                "assignment_id".into(),
                Value::String(assignment_id.to_string()),
            );
            rec.insert("statement_id".into(), Value::String(stmt_id));
            rec.insert("refused_attempts".into(), Value::Array(refused_attempts));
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
    match finding.get("outcome").and_then(Value::as_str) {
        Some("supported_open") => Vec::new(),
        Some("already_solved") => vec![json!({"code": "problem_openness_already_solved"})],
        _ => vec![json!({"code": "problem_openness_unresolved"})],
    }
}
