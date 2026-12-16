use std::collections::{BTreeMap, BTreeSet};
use std::net::{Ipv4Addr, Ipv6Addr};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::Duration;

use chrono::{Duration as ChronoDuration, NaiveDate, NaiveDateTime, SecondsFormat, Utc};
use regex::Regex;
use reqwest::Method;
use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderMap, HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use url::{Host, Url};

use crate::CLI_VERSION_STR;
use crate::check::{RegistryEndpoints, clean_doi, clean_markup_title, extract_crossref_authors};
use crate::cohort::CohortDefinition;
use crate::error::{CoreError, CoreResult};
use crate::fs_atomic::{compute_sha256_hex, read_regular_file_capped};
use crate::http_guard::{
    DEFAULT_ERROR_BODY_MAX_CHARS, build_no_redirect_client, send_same_origin_request,
    truncate_error_body,
};
use crate::research::{
    CLI_CAPTURED_PROVENANCE_STR, CLI_CAPTURED_UNSCREENED_VERDICT_STR,
    record_literature_search_with_policy,
};
use crate::sources::{
    self, SCHOLARLY_SOURCES, ScholarlySourceSpec, build_atom_id_query_url,
    format_persistent_abs_url, matches_atom_entry_id, require_scholarly_source,
    strip_ascii_prefix_ignore_case,
};
use crate::store::{
    ArtifactRef, ResearchStore, StoreSnapshot, compute_canonical_digest, compute_derived_id,
    validate_media_type,
};
use crate::validation::{
    DEFAULT_JSON_MAX_DEPTH, encode_uri_component, is_valid_persistent_bare_id, parse_strict_json,
};

pub(crate) const EXTRA_FULLTEXT_IMPORT_PREFIX_STR: &str = "url:";
pub const ARXIV_QUERY_CEILING_COUNT: u64 = 10_000;
pub const DEFAULT_COHORT_PAGE_SIZE: usize = 100;
pub const MAX_COHORT_PAGE_SIZE: usize = 2000;
pub const MAX_FULLTEXT_IMPORT_BYTES: u64 = 128 * 1024 * 1024;
const ACQUISITION_TIMEOUT_SECS: u64 = 120;
const MAX_LIVE_QUERY_LIMIT_COUNT: u32 = 100;
const MAX_LIVE_QUERY_RESPONSE_BYTES: usize = 32 * 1024 * 1024;
const MAX_LIVE_QUERY_ERROR_BODY_BYTES: usize = DEFAULT_ERROR_BODY_MAX_CHARS * 4;
const STORE_MISSING_ERR_PREFIX: &str = "store_missing:";
const REQUEST_ID_CONFLICT_ERR_PREFIX: &str = "request_id_conflict:";
const LIVE_QUERY_WORKS_ENDPOINT_STR: &str = "works";
const LIVE_QUERY_HEXAGON_WORKS_PATH_STR: &str = "/api/v1/works";
const LIVE_QUERY_REST_WORKS_PATH_STR: &str = "/works";
const LIVE_QUERY_ATOM_PATH_STR: &str = "/api/query";
const LIVE_QUERY_SEARCH_PROFILE_ID: &str = "live_query";
const LIVE_QUERY_SEARCH_PURPOSE_STR: &str = "direct";
const LIVE_QUERY_COVERAGE_KIND_STR: &str = "bounded_unordered";
const LIVE_QUERY_UNSCREENED_DISPOSITION_STR: &str = "unresolved";
const MAX_LIVE_QUERY_AUTO_RETRY_SECS: u64 = 5;
const HEXAGON_LIVE_SEARCH_PATTERN_WARN_BYTES: usize = 32;
const LIVE_QUERY_DEFAULT_IMPACT_MSG: &str =
    "Live query response captured; results are not yet screened.";
const PDFTOTEXT_BIN_NAME: &str = if cfg!(windows) {
    "pdftotext.exe"
} else {
    "pdftotext"
};
const PDF_TEXT_REMEDIATION: &str = "Extract UTF-8 plain text with pdftotext and import that file, or pass --visual-inspection-required for scanned PDFs without embedded text.";

#[derive(Debug)]
pub struct SourceQueryClient {
    client: reqwest::Client,
    pace_ms: u64,
    last_request_at: Option<tokio::time::Instant>,
}

impl SourceQueryClient {
    pub fn build(user_agent: &str, timeout: Duration, pace_ms: u64) -> CoreResult<Self> {
        let client = build_no_redirect_client(user_agent, timeout)?;
        Ok(Self {
            client,
            pace_ms,
            last_request_at: None,
        })
    }

    pub async fn send_paced_get(&mut self, url: &Url) -> CoreResult<reqwest::Response> {
        if self.pace_ms > 0
            && let Some(prev) = self.last_request_at
            && let Some(next_allowed) = prev.checked_add(Duration::from_millis(self.pace_ms))
            && let Some(remaining) =
                next_allowed.checked_duration_since(tokio::time::Instant::now())
        {
            tokio::time::sleep(remaining).await;
        }
        self.last_request_at = Some(tokio::time::Instant::now());
        send_same_origin_request(&self.client, Method::GET, url, HeaderMap::new(), None).await
    }
}

#[derive(Debug, Clone)]
pub struct LiveQueryRequest {
    pub provider: String,
    pub endpoint: String,
    pub q: Option<String>,
    pub title: Option<String>,
    pub author: Option<String>,
    pub r#abstract: Option<String>,
    pub sponsor: Option<String>,
    pub identifier: Option<String>,
    pub tool: Option<String>,
    pub msc: Option<String>,
    pub limit: Option<u32>,
    pub cursor: Option<String>,
    pub search_id: String,
    pub question: String,
    pub base_url_override: Option<String>,
    pub pace_ms_override: Option<u64>,
}

struct LiveQueryIdentity<'a> {
    search_id: &'a str,
    registry: &'a str,
    endpoint: &'a str,
    question: &'a str,
    query_string: &'a str,
    url: &'a str,
}

fn is_loopback_host(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(addr)) => addr == Ipv4Addr::LOCALHOST,
        Some(Host::Ipv6(addr)) => addr == Ipv6Addr::LOCALHOST,
        None => false,
    }
}

fn format_enabled_live_query_providers() -> String {
    SCHOLARLY_SOURCES
        .iter()
        .filter(|spec| spec.allows_live_query)
        .map(|spec| spec.source_id)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Returns capability metadata for every registered scholarly source used by `research query`.
#[must_use]
pub fn list_live_query_providers() -> Value {
    Value::Array(
        SCHOLARLY_SOURCES
            .iter()
            .map(|spec| {
                json!({
                    "source_id": spec.source_id,
                    "allows_live_query": spec.allows_live_query,
                    "default_endpoint": spec.allows_live_query.then(|| sources::default_live_query_endpoint(spec.source_id)),
                    "endpoints": sources::live_query_endpoints_for_source(spec.source_id),
                    "default_pace_ms": spec.default_pace_ms,
                    "max_filter_value_bytes": spec.max_filter_value_bytes,
                })
            })
            .collect(),
    )
}

fn collect_live_query_warnings(
    spec: &ScholarlySourceSpec,
    filter_params: &[(&str, &str)],
) -> Vec<String> {
    if spec.source_id != "hexagon" {
        return Vec::new();
    }
    let mut warnings = Vec::new();
    for (key, value) in filter_params {
        if value.contains(['-', '\u{2013}', '\u{2014}']) || value.chars().any(char::is_whitespace) {
            warnings.push(format!(
                "hexagon filter '{key}' contains punctuation or multiple whitespace-separated terms ('{value}'); Hexagon applies literal contiguous substring matching without Unicode punctuation folding, so broad single-token queries improve recall"
            ));
        }
        if value.len() > HEXAGON_LIVE_SEARCH_PATTERN_WARN_BYTES {
            warnings.push(format!(
                "hexagon filter '{key}' is {} UTF-8 bytes; the client limit is 50 bytes, but the live Hexagon server may reject search patterns longer than {HEXAGON_LIVE_SEARCH_PATTERN_WARN_BYTES} characters with HTTP 400",
                value.len()
            ));
        }
    }
    warnings
}

fn parse_retry_after_header_seconds(response: &reqwest::Response) -> Option<u64> {
    response
        .headers()
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()
}

fn resolve_live_query_base_url(
    spec: &ScholarlySourceSpec,
    override_url: Option<&str>,
) -> CoreResult<Url> {
    let raw_base = match override_url {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(CoreError::Validation(
                    "invalid base_url_override: value must not be blank".into(),
                ));
            }
            trimmed.to_string()
        }
        None => {
            let defaults = RegistryEndpoints::default();
            match spec.source_id {
                "hexagon" => defaults.hexagon_base,
                "arxiv" => defaults.arxiv_base,
                "crossref" => defaults.crossref_base,
                "openalex" => defaults.openalex_base,
                other => {
                    return Err(CoreError::Validation(format!(
                        "live_query_unsupported: source '{other}' has no configured live query base URL (enabled providers: {}; use `exactory research acquire` for single-record fetches)",
                        format_enabled_live_query_providers()
                    )));
                }
            }
        }
    };
    let parsed = Url::parse(&raw_base)
        .map_err(|err| CoreError::Validation(format!("invalid base_url_override: {err}")))?;
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.has_host()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.path() != "/"
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(CoreError::Validation(
            "invalid base_url_override: expected an http:// or https:// origin without path, credentials, query, or fragment"
                .into(),
        ));
    }
    if override_url.is_some() && !is_loopback_host(&parsed) {
        return Err(CoreError::Validation(
            "invalid base_url_override: host must be loopback ('localhost', '127.0.0.1', or '::1')"
                .into(),
        ));
    }
    Ok(parsed)
}

fn build_live_query_url(
    spec: &ScholarlySourceSpec,
    endpoint: &str,
    filter_params: &[(&str, &str)],
    limit: Option<u32>,
    cursor: Option<&str>,
    base_url_override: Option<&str>,
) -> CoreResult<Url> {
    let mut url = resolve_live_query_base_url(spec, base_url_override)?;
    if endpoint == LIVE_QUERY_WORKS_ENDPOINT_STR {
        sources::validate_filter_byte_limits(spec, filter_params)?;
        let contact_email = RegistryEndpoints::default().contact_email;
        match spec.source_id {
            "hexagon" => {
                url.set_path(LIVE_QUERY_HEXAGON_WORKS_PATH_STR);
                let mut pairs = url.query_pairs_mut();
                for (key, value) in filter_params {
                    pairs.append_pair(key, value);
                }
                if let Some(max_items) = limit {
                    pairs.append_pair("limit", &max_items.to_string());
                }
                if let Some(cursor_val) = cursor {
                    pairs.append_pair("cursor", cursor_val);
                }
            }
            "crossref" => {
                url.set_path(LIVE_QUERY_REST_WORKS_PATH_STR);
                let mut pairs = url.query_pairs_mut();
                for (key, value) in filter_params {
                    match *key {
                        "q" => pairs.append_pair("query", value),
                        "title" => pairs.append_pair("query.title", value),
                        "author" => pairs.append_pair("query.author", value),
                        "abstract" => pairs.append_pair("query.bibliographic", value),
                        "identifier" => {
                            pairs.append_pair("filter", &format!("doi:{}", clean_doi(value)))
                        }
                        other => {
                            return Err(CoreError::Validation(format!(
                                "filter parameter '{other}' is not supported for provider 'crossref'"
                            )));
                        }
                    };
                }
                if let Some(max_items) = limit {
                    pairs.append_pair("rows", &max_items.to_string());
                }
                if let Some(cursor_val) = cursor {
                    pairs.append_pair("cursor", cursor_val);
                }
                if let Some(email) = contact_email.as_deref().filter(|s| !s.trim().is_empty()) {
                    pairs.append_pair("mailto", email.trim());
                }
            }
            "openalex" => {
                url.set_path(LIVE_QUERY_REST_WORKS_PATH_STR);
                let mut oa_filters = Vec::new();
                let mut pairs = url.query_pairs_mut();
                for (key, value) in filter_params {
                    match *key {
                        "q" => {
                            pairs.append_pair("search", value);
                        }
                        "title" => oa_filters.push(format!("title.search:{value}")),
                        "author" => oa_filters.push(format!("raw_author_name.search:{value}")),
                        "abstract" => oa_filters.push(format!("abstract.search:{value}")),
                        "identifier" => oa_filters.push(format!("doi:{}", clean_doi(value))),
                        other => {
                            return Err(CoreError::Validation(format!(
                                "filter parameter '{other}' is not supported for provider 'openalex'"
                            )));
                        }
                    }
                }
                if !oa_filters.is_empty() {
                    pairs.append_pair("filter", &oa_filters.join(","));
                }
                if let Some(max_items) = limit {
                    pairs.append_pair("per-page", &max_items.to_string());
                }
                if let Some(cursor_val) = cursor {
                    pairs.append_pair("cursor", cursor_val);
                }
                if let Some(email) = contact_email.as_deref().filter(|s| !s.trim().is_empty()) {
                    pairs.append_pair("mailto", email.trim());
                }
            }
            other => {
                return Err(CoreError::Validation(format!(
                    "invalid_query_endpoint: endpoint '{endpoint}' is not supported for provider '{other}' (supported endpoints: {})",
                    sources::live_query_endpoints_for_source(other).join(", ")
                )));
            }
        }
        return Ok(url);
    }
    if cursor.is_some() {
        return Err(CoreError::Validation(
            "filter parameter 'cursor' is only supported for the 'works' endpoint".into(),
        ));
    }
    sources::validate_filter_byte_limits(spec, filter_params)?;
    let mut clauses = Vec::with_capacity(filter_params.len());
    for (key, value) in filter_params {
        let prefix = match *key {
            "q" => "all:",
            "title" => "ti:",
            "author" => "au:",
            "abstract" => "abs:",
            "identifier" => "id:",
            other => {
                return Err(CoreError::Validation(format!(
                    "filter parameter '{other}' is only supported for the 'works' endpoint"
                )));
            }
        };
        if value.chars().any(|ch| ch == '"' || ch.is_control()) {
            return Err(CoreError::Validation(format!(
                "invalid_atom_filter_value: filter parameter '{key}' must not contain double quotes or control characters"
            )));
        }
        let needs_quotes = value
            .chars()
            .any(|ch| ch.is_whitespace() || matches!(ch, '+' | '(' | ')' | ':'));
        if needs_quotes {
            clauses.push(format!("{prefix}\"{value}\""));
        } else {
            clauses.push(format!("{prefix}{value}"));
        }
    }
    let search_query = clauses.join(" AND ");
    sources::validate_filter_byte_limits(spec, &[("search_query", search_query.as_str())])?;
    url.set_path(LIVE_QUERY_ATOM_PATH_STR);
    let mut pairs = url.query_pairs_mut();
    pairs.append_pair("search_query", &search_query);
    if let Some(max_items) = limit {
        let limit_str = max_items.to_string();
        pairs.append_pair("max_results", &limit_str);
    }
    drop(pairs);
    Ok(url)
}

fn find_committed_live_query_receipt(
    snapshot: &StoreSnapshot,
    request_id: &str,
    identity: &LiveQueryIdentity<'_>,
) -> CoreResult<Option<Value>> {
    let Some(existing_receipt) = snapshot.receipts.get(request_id) else {
        return Ok(None);
    };
    let matching_event = snapshot
        .events
        .iter()
        .find(|ev| ev.request_id == request_id)
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "store integrity error: receipt '{request_id}' missing matching event"
            ))
        })?;
    let payload = &matching_event.payload;
    let first_response_url = payload
        .get("responses")
        .and_then(Value::as_array)
        .filter(|arr| arr.len() == 1)
        .and_then(|arr| arr.first())
        .and_then(|entry| entry.get("url"))
        .and_then(Value::as_str);
    let matches_queries = payload
        .get("queries")
        .and_then(Value::as_array)
        .is_some_and(|queries| {
            queries.len() == 1
                && queries.first().and_then(Value::as_str) == Some(identity.query_string)
        });
    let matches_request = matching_event.operation == "literature.search"
        && payload.get("provenance").and_then(Value::as_str) == Some(CLI_CAPTURED_PROVENANCE_STR)
        && payload.get("id").and_then(Value::as_str) == Some(identity.search_id)
        && payload.get("registry").and_then(Value::as_str) == Some(identity.registry)
        && payload.get("endpoint").and_then(Value::as_str) == Some(identity.endpoint)
        && payload.get("question").and_then(Value::as_str) == Some(identity.question)
        && matches_queries
        && first_response_url == Some(identity.url);
    if matches_request {
        return Ok(Some(existing_receipt.response.clone()));
    }
    Err(CoreError::Validation(format!(
        "request_id_conflict: '{request_id}' was already committed with a different operation or payload"
    )))
}

async fn read_bounded_response_bytes(
    mut response: reqwest::Response,
    max_bytes: usize,
) -> CoreResult<Vec<u8>> {
    let max_bytes_u64 = u64::try_from(max_bytes).unwrap_or(u64::MAX);
    if let Some(declared_len) = response.content_length()
        && declared_len > max_bytes_u64
    {
        return Err(CoreError::Validation(format!(
            "response_too_large: live query response declared {declared_len} bytes, exceeding maximum size of {max_bytes} bytes"
        )));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|err| CoreError::Network(format!("failed reading provider body: {err}")))?
    {
        if bytes.len().saturating_add(chunk.len()) > max_bytes {
            return Err(CoreError::Validation(format!(
                "response_too_large: live query response exceeded maximum size of {max_bytes} bytes"
            )));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

async fn read_error_response_prefix_bytes(
    mut response: reqwest::Response,
    max_bytes: usize,
) -> CoreResult<(Vec<u8>, bool)> {
    let mut bytes = Vec::new();
    let mut was_truncated = false;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|err| CoreError::Network(format!("failed reading provider body: {err}")))?
    {
        let remaining = max_bytes.saturating_sub(bytes.len());
        if chunk.len() > remaining {
            if let Some(prefix) = chunk.get(..remaining) {
                bytes.extend_from_slice(prefix);
            }
            was_truncated = true;
            break;
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok((bytes, was_truncated))
}

fn extract_live_query_work_ids(
    spec: &ScholarlySourceSpec,
    endpoint: &str,
    text: &str,
) -> CoreResult<Vec<String>> {
    if endpoint == LIVE_QUERY_WORKS_ENDPOINT_STR {
        let json_body = parse_strict_json(text, DEFAULT_JSON_MAX_DEPTH).map_err(|err| {
            CoreError::Validation(format!(
                "invalid_works_response: failed to parse JSON body: {err}"
            ))
        })?;
        return match spec.source_id {
            "crossref" => sources::extract_crossref_works_json_ids(&json_body),
            "openalex" => sources::extract_openalex_works_json_ids(&json_body),
            _ => sources::extract_hexagon_works_json_ids(&json_body),
        };
    }
    let feed = sources::parse_atom_feed(text, spec)?;
    let mut seen = BTreeSet::new();
    let mut ids = Vec::new();
    for entry in feed.entries {
        if !entry.canonical_id.is_empty() && seen.insert(entry.canonical_id.to_ascii_lowercase()) {
            ids.push(entry.canonical_id);
        }
    }
    Ok(ids)
}

/// Validates a `LiveQueryRequest` and store `expected_rev` without sending HTTP requests or
/// creating/mutating `.exactory/store-v2.json`.
pub fn preview_live_source_query(
    workspace: &Path,
    req: &LiveQueryRequest,
    expected_rev: u64,
) -> CoreResult<Value> {
    let provider_trimmed = req.provider.trim();
    let spec = sources::find_scholarly_source(provider_trimmed)
        .filter(|candidate| candidate.allows_live_query)
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "live_query_unsupported: live queries are not enabled for provider '{provider_trimmed}' (enabled providers: {}; use `exactory research acquire` for single-record fetches)",
                format_enabled_live_query_providers()
            ))
        })?;
    let endpoint = req.endpoint.trim().to_ascii_lowercase();
    let allowed_endpoints = sources::live_query_endpoints_for_source(spec.source_id);
    if !allowed_endpoints.contains(&endpoint.as_str()) {
        return Err(CoreError::Validation(format!(
            "invalid_query_endpoint: unsupported endpoint '{endpoint}' for provider '{}' (expected: {})",
            spec.source_id,
            allowed_endpoints.join(", ")
        )));
    }
    if let Some(limit) = req.limit
        && (limit == 0 || limit > MAX_LIVE_QUERY_LIMIT_COUNT)
    {
        return Err(CoreError::Validation(format!(
            "invalid query limit {limit}: must be between 1 and {MAX_LIVE_QUERY_LIMIT_COUNT}"
        )));
    }
    let cursor = match req.cursor.as_deref() {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(CoreError::Validation(
                    "filter parameter 'cursor' must not be blank".into(),
                ));
            }
            Some(trimmed)
        }
        None => None,
    };
    let filter_params = collect_live_query_filter_params(req)?;
    let url = build_live_query_url(
        spec,
        &endpoint,
        &filter_params,
        req.limit,
        cursor,
        req.base_url_override.as_deref(),
    )?;
    match ResearchStore::open(workspace, false) {
        Ok(store) => {
            let snapshot = store.load_snapshot()?;
            if snapshot.revision != expected_rev {
                return Err(CoreError::Validation(format!(
                    "revision_conflict: expected revision {expected_rev}, actual revision {}",
                    snapshot.revision
                )));
            }
        }
        Err(CoreError::Validation(msg)) if msg.starts_with(STORE_MISSING_ERR_PREFIX) => {
            if expected_rev != 0 {
                return Err(CoreError::Validation(format!(
                    "revision_conflict: expected revision {expected_rev}, actual revision 0"
                )));
            }
        }
        Err(err) => return Err(err),
    }
    let warnings = collect_live_query_warnings(spec, &filter_params);
    let mut out = json!({
        "valid": true,
        "check_only": true,
        "provider": spec.source_id,
        "endpoint": endpoint,
        "url": url.as_str(),
        "question": req.question.trim(),
        "expected_revision": expected_rev,
    });
    if !warnings.is_empty()
        && let Some(obj) = out.as_object_mut()
    {
        obj.insert("warnings".into(), json!(warnings));
    }
    Ok(out)
}

fn collect_live_query_filter_params(req: &LiveQueryRequest) -> CoreResult<Vec<(&str, &str)>> {
    let raw_filters: [(&str, Option<&str>); 8] = [
        ("q", req.q.as_deref()),
        ("title", req.title.as_deref()),
        ("author", req.author.as_deref()),
        ("abstract", req.r#abstract.as_deref()),
        ("sponsor", req.sponsor.as_deref()),
        ("identifier", req.identifier.as_deref()),
        ("tool", req.tool.as_deref()),
        ("msc", req.msc.as_deref()),
    ];
    let mut filter_params = Vec::new();
    for (key, maybe_val) in raw_filters {
        if let Some(raw_val) = maybe_val {
            let trimmed = raw_val.trim();
            if trimmed.is_empty() {
                return Err(CoreError::Validation(format!(
                    "filter parameter '{key}' must not be blank"
                )));
            }
            filter_params.push((key, trimmed));
        }
    }
    if filter_params.is_empty() {
        return Err(CoreError::Validation(
            "at least one search filter parameter is required".into(),
        ));
    }
    Ok(filter_params)
}

pub async fn execute_live_source_query(
    workspace: &Path,
    req: LiveQueryRequest,
    expected_rev: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let search_id = req.search_id.trim();
    if search_id.is_empty() {
        return Err(CoreError::Validation(
            "missing or empty string field 'search_id'".into(),
        ));
    }
    let question = req.question.trim();
    if question.is_empty() {
        return Err(CoreError::Validation(
            "missing or empty string field 'question'".into(),
        ));
    }
    if request_id.trim().is_empty() {
        return Err(CoreError::Validation("request_id must not be empty".into()));
    }
    let provider_trimmed = req.provider.trim();
    let spec = sources::find_scholarly_source(provider_trimmed)
        .filter(|candidate| candidate.allows_live_query)
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "live_query_unsupported: live queries are not enabled for provider '{provider_trimmed}' (enabled providers: {}; use `exactory research acquire` for single-record fetches)",
                format_enabled_live_query_providers()
            ))
        })?;
    let endpoint = req.endpoint.trim().to_ascii_lowercase();
    let allowed_endpoints = sources::live_query_endpoints_for_source(spec.source_id);
    if !allowed_endpoints.contains(&endpoint.as_str()) {
        return Err(CoreError::Validation(format!(
            "invalid_query_endpoint: unsupported endpoint '{endpoint}' for provider '{}' (expected: {})",
            spec.source_id,
            allowed_endpoints.join(", ")
        )));
    }
    if let Some(limit) = req.limit
        && (limit == 0 || limit > MAX_LIVE_QUERY_LIMIT_COUNT)
    {
        return Err(CoreError::Validation(format!(
            "invalid query limit {limit}: must be between 1 and {MAX_LIVE_QUERY_LIMIT_COUNT}"
        )));
    }
    let cursor = match req.cursor.as_deref() {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(CoreError::Validation(
                    "filter parameter 'cursor' must not be blank".into(),
                ));
            }
            Some(trimmed)
        }
        None => None,
    };
    let filter_params = collect_live_query_filter_params(&req)?;
    let query_warnings = collect_live_query_warnings(spec, &filter_params);
    let url = build_live_query_url(
        spec,
        &endpoint,
        &filter_params,
        req.limit,
        cursor,
        req.base_url_override.as_deref(),
    )?;
    let query_string = url.query().unwrap_or("").to_string();
    let identity = LiveQueryIdentity {
        search_id,
        registry: spec.source_id,
        endpoint: &endpoint,
        question,
        query_string: &query_string,
        url: url.as_str(),
    };
    match ResearchStore::open(workspace, false) {
        Ok(existing_store) => {
            let snapshot = existing_store.load_snapshot()?;
            if let Some(replayed) =
                find_committed_live_query_receipt(&snapshot, request_id, &identity)?
            {
                return Ok(replayed);
            }
            if snapshot.revision != expected_rev {
                return Err(CoreError::Validation(format!(
                    "stale_revision: expected revision {expected_rev}, current revision is {}",
                    snapshot.revision
                )));
            }
        }
        Err(CoreError::Validation(msg)) if msg.starts_with(STORE_MISSING_ERR_PREFIX) => {
            if expected_rev != 0 {
                return Err(CoreError::Validation(format!(
                    "stale_revision: expected revision {expected_rev}, current revision is 0"
                )));
            }
        }
        Err(err) => return Err(err),
    }

    let user_agent = format!("exactory-client/{CLI_VERSION_STR}");
    let pace_ms = req.pace_ms_override.unwrap_or(spec.default_pace_ms);
    let mut client = SourceQueryClient::build(
        &user_agent,
        Duration::from_secs(ACQUISITION_TIMEOUT_SECS),
        pace_ms,
    )?;
    let mut response = client.send_paced_get(&url).await?;
    if response.status().as_u16() == 429
        && let Some(delay_secs) = parse_retry_after_header_seconds(&response)
        && delay_secs <= MAX_LIVE_QUERY_AUTO_RETRY_SECS
    {
        if delay_secs > 0 {
            tokio::time::sleep(Duration::from_secs(delay_secs)).await;
        }
        response = client.send_paced_get(&url).await?;
    }
    let http_status = response.status().as_u16();
    if http_status != 200 {
        let retry_after_seconds = parse_retry_after_header_seconds(&response);
        let (error_bytes, was_truncated) =
            read_error_response_prefix_bytes(response, MAX_LIVE_QUERY_ERROR_BODY_BYTES).await?;
        let mut detail = truncate_error_body(
            &String::from_utf8_lossy(&error_bytes),
            DEFAULT_ERROR_BODY_MAX_CHARS,
        );
        if was_truncated && !detail.ends_with("...[truncated]") {
            detail.push_str("...[truncated]");
        }
        let retry_suffix = retry_after_seconds
            .map(|secs| format!("; retry after {secs} seconds"))
            .unwrap_or_default();
        return Err(CoreError::Http {
            status: http_status,
            message: format!(
                "{} live query failed on endpoint '{endpoint}' (HTTP {http_status}){retry_suffix}",
                spec.source_id
            ),
            detail,
            error_code: None,
            successor_id: None,
            retry_after_seconds,
        });
    }
    let raw_bytes = read_bounded_response_bytes(response, MAX_LIVE_QUERY_RESPONSE_BYTES).await?;
    let media_type = if endpoint == LIVE_QUERY_WORKS_ENDPOINT_STR {
        "application/json"
    } else {
        "application/atom+xml"
    };
    let text = std::str::from_utf8(&raw_bytes).map_err(|err| {
        CoreError::Validation(format!(
            "invalid UTF-8 in {} live query response: {err}",
            spec.source_id
        ))
    })?;
    let captured_work_ids = extract_live_query_work_ids(spec, &endpoint, text)?;

    let store = ResearchStore::open(workspace, true)?;
    let capture_artifact_ref = store
        .build_artifact_store()
        .put_bytes(&raw_bytes, media_type)?;
    let captured_at_utc = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
    let dispositions: Map<String, Value> = captured_work_ids
        .iter()
        .map(|work_id| {
            (
                work_id.clone(),
                Value::String(LIVE_QUERY_UNSCREENED_DISPOSITION_STR.to_string()),
            )
        })
        .collect();
    let verdict = CLI_CAPTURED_UNSCREENED_VERDICT_STR;
    let search_payload = json!({
        "id": search_id,
        "profile": LIVE_QUERY_SEARCH_PROFILE_ID,
        "purpose": LIVE_QUERY_SEARCH_PURPOSE_STR,
        "question": question,
        "source": spec.source_id,
        "endpoint": endpoint,
        "queries": [query_string],
        "coverage": [
            {
                "query": query_string,
                "kind": LIVE_QUERY_COVERAGE_KIND_STR,
                "inspected_count": captured_work_ids.len(),
            }
        ],
        "responses": [
            {
                "query": query_string,
                "url": url.as_str(),
                "endpoint": endpoint,
                "http_status": http_status,
                "work_ids": captured_work_ids,
            }
        ],
        "captured_at": captured_at_utc,
        "found_work_ids": captured_work_ids,
        "verdict": verdict,
        "cited_work_ids": [],
        "impact": LIVE_QUERY_DEFAULT_IMPACT_MSG,
        "gaps": [],
        "dispositions": dispositions,
        "registry": spec.source_id,
        "provenance": CLI_CAPTURED_PROVENANCE_STR,
        "capture_artifact_ref": capture_artifact_ref,
        "http_status": http_status,
        "captured_at_utc": captured_at_utc,
        "captured_work_ids": captured_work_ids,
    });
    match record_literature_search_with_policy(
        workspace,
        search_payload,
        expected_rev,
        request_id,
        true,
    ) {
        Ok(mut receipt) => {
            if !query_warnings.is_empty()
                && let Some(obj) = receipt.as_object_mut()
            {
                obj.insert("warnings".into(), json!(query_warnings));
            }
            Ok(receipt)
        }
        Err(CoreError::Validation(msg)) if msg.starts_with(REQUEST_ID_CONFLICT_ERR_PREFIX) => {
            let snapshot = ResearchStore::open(workspace, false)?.load_snapshot()?;
            if let Some(replayed) =
                find_committed_live_query_receipt(&snapshot, request_id, &identity)?
            {
                return Ok(replayed);
            }
            Err(CoreError::Validation(msg))
        }
        Err(err) => Err(err),
    }
}

#[derive(Debug, Clone)]
pub struct CollectCohortOptions {
    pub definition: CohortDefinition,
    pub request_id: String,
    pub expected_revision: u64,
    pub max_requests: Option<usize>,
    pub page_size: usize,
    pub arxiv_base_url: String,
    pub pace_ms: u64,
}

#[derive(Debug, Clone)]
pub struct ResumeCohortOptions {
    pub collection_id: String,
    pub request_id: String,
    pub expected_revision: u64,
    pub max_requests: Option<usize>,
    pub recheck: bool,
    pub arxiv_base_url: String,
    pub pace_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FulltextOrigin {
    pub saved_by: String,
    pub obtained_from: String,
    pub obtained_at: String,
    pub statement: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FulltextImportOptions {
    pub check_only: bool,
    pub ocr: bool,
    pub visual_inspection_required: bool,
}

#[derive(Default)]
struct ParsedWorkMetadata {
    title: Option<String>,
    authors: Vec<String>,
    summary: Option<String>,
    published: Option<String>,
    updated: Option<String>,
    doi: Option<String>,
    version_id: Option<String>,
    url: Option<String>,
    primary_category: Option<String>,
}

struct AtomAcquisitionTarget {
    spec: &'static ScholarlySourceSpec,
    bare_id: String,
    query_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CohortPartition {
    id: String,
    start: String,
    end: String,
    offset: u64,
    total: Option<u64>,
    seen_count: u64,
    entries_seen: u64,
    epoch: u64,
    status: String,
    restart: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CollectionRecord {
    id: String,
    definition: CohortDefinition,
    page_size: usize,
    active_operation: String,
    sequence: u64,
    source_count: u64,
    returned_count: u64,
    extraction_failures: u64,
    pending: Vec<Value>,
    last_attempt_at: Option<String>,
    next_eligible_at: Option<String>,
    partitions: Vec<CohortPartition>,
}

fn collect_allowed_fulltext_import_prefixes() -> Vec<&'static str> {
    let mut prefixes: Vec<&'static str> = SCHOLARLY_SOURCES
        .iter()
        .filter(|spec| spec.allows_fulltext_import)
        .map(|spec| spec.id_prefix)
        .collect();
    prefixes.push(EXTRA_FULLTEXT_IMPORT_PREFIX_STR);
    prefixes
}

fn format_prefix_list(prefixes: &[&str]) -> String {
    match prefixes {
        [] => String::new(),
        [only] => format!("'{only}'"),
        [first, second] => format!("'{first}' or '{second}'"),
        [head @ .., last] => {
            let joined = head
                .iter()
                .map(|prefix| format!("'{prefix}'"))
                .collect::<Vec<_>>()
                .join(", ");
            format!("{joined}, or '{last}'")
        }
    }
}

fn validate_fulltext_import_identifier(trimmed_id: &str) -> CoreResult<()> {
    let allowed_prefixes = collect_allowed_fulltext_import_prefixes();
    if let Some((spec, rest)) = sources::find_scholarly_source_by_prefix(trimmed_id) {
        if !spec.allows_fulltext_import {
            return Err(CoreError::Validation(format!(
                "fulltext import is not allowed for '{}' identifiers; identifier must start with a non-empty {} value",
                spec.id_prefix,
                format_prefix_list(&allowed_prefixes)
            )));
        }
        let remainder = rest.trim();
        if remainder.is_empty() {
            return Err(CoreError::Validation(format!(
                "identifier must start with a non-empty {} value",
                format_prefix_list(&allowed_prefixes)
            )));
        }
        if let Some((nested_spec, _)) = sources::find_scholarly_source_by_prefix(remainder) {
            return Err(CoreError::Validation(format!(
                "identifier '{trimmed_id}' must not nest prefix '{}' inside '{}'",
                nested_spec.id_prefix, spec.id_prefix
            )));
        }
        return Ok(());
    }
    let is_valid_url = strip_ascii_prefix_ignore_case(trimmed_id, EXTRA_FULLTEXT_IMPORT_PREFIX_STR)
        .is_some_and(|rest| !rest.trim().is_empty());
    if !is_valid_url {
        return Err(CoreError::Validation(format!(
            "identifier must start with a non-empty {} value",
            format_prefix_list(&allowed_prefixes)
        )));
    }
    Ok(())
}

pub(crate) fn normalize_atom_provider_identifier(
    spec: &ScholarlySourceSpec,
    raw: &str,
) -> CoreResult<String> {
    let trimmed = raw.trim();
    let (stripped_own_prefix, bare) = match strip_ascii_prefix_ignore_case(trimmed, spec.id_prefix)
    {
        Some(rest) => (true, rest.trim()),
        None => (false, trimmed),
    };
    if stripped_own_prefix && strip_ascii_prefix_ignore_case(bare, spec.id_prefix).is_some() {
        return Err(CoreError::Validation(format!(
            "identifier '{trimmed}' contains duplicate '{}' prefix",
            spec.id_prefix
        )));
    }
    if let Some((other_spec, _)) = sources::find_scholarly_source_by_prefix(bare) {
        return Err(CoreError::Validation(format!(
            "identifier '{trimmed}' carries prefix '{}' which is invalid for provider '{}'",
            other_spec.id_prefix, spec.source_id
        )));
    }
    if bare.is_empty() {
        return Err(CoreError::Validation(format!(
            "identifier for provider '{}' must not be empty",
            spec.source_id
        )));
    }
    if strip_ascii_prefix_ignore_case(bare, EXTRA_FULLTEXT_IMPORT_PREFIX_STR).is_some()
        || bare.contains("://")
        || bare.contains(':')
        || !is_valid_persistent_bare_id(bare)
    {
        return Err(CoreError::Validation(format!(
            "identifier '{trimmed}' is not a valid '{}' identifier",
            spec.source_id
        )));
    }
    Ok(bare.to_string())
}

fn resolve_atom_acquisition_target(
    provider: &str,
    trimmed_identifier: &str,
    endpoints: &RegistryEndpoints,
) -> CoreResult<AtomAcquisitionTarget> {
    let spec = require_scholarly_source(provider)?;
    let bare_id = normalize_atom_provider_identifier(spec, trimmed_identifier)?;
    let base_url = match spec.source_id {
        "arxiv" => endpoints.arxiv_base.as_str(),
        "hexagon" => endpoints.hexagon_base.as_str(),
        other => {
            return Err(CoreError::Usage(format!(
                "unsupported Atom acquisition provider '{other}'"
            )));
        }
    };
    let query_url = build_atom_id_query_url(base_url, spec, &bare_id);
    Ok(AtomAcquisitionTarget {
        spec,
        bare_id,
        query_url,
    })
}

fn parse_atom_work_metadata(
    spec: &ScholarlySourceSpec,
    bare_id: &str,
    work_key: &str,
    body: &[u8],
) -> CoreResult<ParsedWorkMetadata> {
    let body_text = std::str::from_utf8(body).map_err(|err| {
        CoreError::Validation(format!(
            "invalid UTF-8 in {} Atom feed for '{bare_id}': {err}",
            spec.source_id
        ))
    })?;
    let feed = sources::parse_atom_feed(body_text, spec)?;
    if feed.entries.is_empty() {
        return Err(CoreError::Validation(format!(
            "source_not_found: {} returned HTTP 200 with zero Atom entries for '{bare_id}'",
            spec.source_id
        )));
    }
    let entry = feed
        .entries
        .into_iter()
        .find(|item| matches_atom_entry_id(spec, item, work_key))
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "source_not_found: {} returned HTTP 200 with no Atom entry matching '{work_key}'",
                spec.source_id
            ))
        })?;
    let title = collapse_whitespace(&entry.title);
    let summary = collapse_whitespace(&entry.summary);
    let published = entry
        .published
        .map(|val| val.trim().to_string())
        .filter(|val| !val.is_empty());
    let updated = entry
        .updated
        .map(|val| val.trim().to_string())
        .filter(|val| !val.is_empty());
    let doi = entry
        .doi
        .map(|val| clean_doi(&val))
        .filter(|val| !val.is_empty());
    Ok(ParsedWorkMetadata {
        title: (!title.is_empty()).then_some(title),
        authors: entry.authors,
        summary: (!summary.is_empty()).then_some(summary),
        published,
        updated,
        doi,
        version_id: (!entry.canonical_id.is_empty()).then_some(entry.canonical_id),
        url: format_persistent_abs_url(spec, bare_id),
        primary_category: entry
            .primary_category
            .map(|val| val.trim().to_string())
            .filter(|val| !val.is_empty()),
    })
}

fn validate_cohort_definition(def: &CohortDefinition) -> CoreResult<(NaiveDate, NaiveDate)> {
    static CAT_RE: OnceLock<Result<Regex, String>> = OnceLock::new();
    if def.corpus != "arxiv" {
        return Err(CoreError::Validation(format!(
            "unsupported_corpus: expected 'arxiv', got '{}'",
            def.corpus
        )));
    }
    let cat_re = CAT_RE
        .get_or_init(|| Regex::new(r"^[A-Za-z][A-Za-z0-9.-]*$").map_err(|e| e.to_string()))
        .as_ref()
        .map_err(|e| CoreError::Validation(e.clone()))?;
    if !cat_re.is_match(&def.primary_category) {
        return Err(CoreError::Validation(format!(
            "invalid primaryCategory '{}'",
            def.primary_category
        )));
    }
    let start = NaiveDate::parse_from_str(&def.window_start, "%Y-%m-%d").map_err(|_| {
        CoreError::Validation(format!("invalid windowStart '{}'", def.window_start))
    })?;
    let end = NaiveDate::parse_from_str(&def.window_end, "%Y-%m-%d")
        .map_err(|_| CoreError::Validation(format!("invalid windowEnd '{}'", def.window_end)))?;
    if start > end {
        return Err(CoreError::Validation(
            "windowStart must be less than or equal to windowEnd".into(),
        ));
    }
    Ok((start, end))
}

fn format_arxiv_minute(dt: NaiveDateTime) -> String {
    dt.format("%Y%m%d%H%M").to_string()
}

fn parse_arxiv_minute(raw: &str) -> CoreResult<NaiveDateTime> {
    NaiveDateTime::parse_from_str(raw, "%Y%m%d%H%M")
        .map_err(|_| CoreError::Validation(format!("invalid partition timestamp '{raw}'")))
}

fn split_partition(
    part: &CohortPartition,
) -> CoreResult<Option<(CohortPartition, CohortPartition)>> {
    let start_dt = parse_arxiv_minute(&part.start)?;
    let end_dt = parse_arxiv_minute(&part.end)?;
    if start_dt >= end_dt {
        return Ok(None);
    }
    let span_secs = (end_dt - start_dt).num_seconds();
    let half_minutes = span_secs / 120;
    let mid_dt = start_dt + ChronoDuration::minutes(half_minutes);
    let next_dt = mid_dt + ChronoDuration::minutes(1);
    let left = CohortPartition {
        id: format!("{}.0", part.id),
        start: format_arxiv_minute(start_dt),
        end: format_arxiv_minute(mid_dt),
        offset: 0,
        total: None,
        seen_count: 0,
        entries_seen: 0,
        epoch: 0,
        status: "pending".into(),
        restart: false,
    };
    let right = CohortPartition {
        id: format!("{}.1", part.id),
        start: format_arxiv_minute(next_dt),
        end: format_arxiv_minute(end_dt),
        offset: 0,
        total: None,
        seen_count: 0,
        entries_seen: 0,
        epoch: 0,
        status: "pending".into(),
        restart: false,
    };
    Ok(Some((left, right)))
}

pub async fn collect_cohort(workspace: &Path, options: &CollectCohortOptions) -> CoreResult<Value> {
    if options.page_size == 0 || options.page_size > MAX_COHORT_PAGE_SIZE {
        return Err(CoreError::Usage(format!(
            "page_size must be in 1..={MAX_COHORT_PAGE_SIZE}"
        )));
    }
    let (start_date, end_date) = validate_cohort_definition(&options.definition)?;
    let def_val =
        serde_json::to_value(&options.definition).map_err(|e| CoreError::Json(e.to_string()))?;
    let collection_id = format!("cohort:{}", compute_canonical_digest(&def_val)?);
    let begin_payload = json!({
        "definition": def_val,
        "page_size": options.page_size,
        "max_requests": options.max_requests,
    });
    let store = ResearchStore::open(workspace, true)?;

    if let Some(replayed) = store.read_committed_request_checked(
        &options.request_id,
        "cohort.collect",
        &begin_payload,
    )? {
        return Ok(replayed["result"].clone());
    }

    let initial_rec = CollectionRecord {
        id: collection_id.clone(),
        definition: options.definition.clone(),
        page_size: options.page_size,
        active_operation: options.request_id.clone(),
        sequence: 0,
        source_count: 0,
        returned_count: 0,
        extraction_failures: 0,
        pending: Vec::new(),
        last_attempt_at: None,
        next_eligible_at: None,
        partitions: vec![CohortPartition {
            id: "0".into(),
            start: format!("{}0000", start_date.format("%Y%m%d")),
            end: format!("{}2359", end_date.format("%Y%m%d")),
            offset: 0,
            total: None,
            seen_count: 0,
            entries_seen: 0,
            epoch: 0,
            status: "pending".into(),
            restart: false,
        }],
    };

    let expected = options.expected_revision;
    let cid_clone = collection_id.clone();
    let req_id_clone = options.request_id.clone();
    store.mutate_serialized(
        "cohort.collect",
        begin_payload,
        &options.request_id,
        |tx, next_rev| {
            if expected >= next_rev {
                return Err(CoreError::Validation(format!(
                    "stale_revision: expected_revision {expected} is ahead of store revision {}",
                    next_rev - 1
                )));
            }
            if tx.get_record("collection", &cid_clone).is_some() {
                return Err(CoreError::Validation(format!(
                    "collection_exists: {cid_clone}"
                )));
            }
            tx.put_record(
                "collection",
                &cid_clone,
                serde_json::to_value(&initial_rec).map_err(|e| CoreError::Json(e.to_string()))?,
            )?;
            tx.put_record(
                "acquisition_operation",
                &req_id_clone,
                json!({
                    "operation": "cohort.collect",
                    "state": "admitted",
                    "target": cid_clone,
                    "admission_revision": next_rev,
                }),
            )?;
            Ok(json!({"collection_id": cid_clone, "state": "admitted"}))
        },
    )?;

    drive_cohort_pages(
        &store,
        &collection_id,
        &options.request_id,
        options.max_requests,
        &options.arxiv_base_url,
        options.pace_ms,
    )
    .await
}

pub async fn resume_cohort(workspace: &Path, options: &ResumeCohortOptions) -> CoreResult<Value> {
    let store = ResearchStore::open(workspace, false)?;
    let resume_payload = json!({
        "collection_id": options.collection_id,
        "max_requests": options.max_requests,
        "recheck": options.recheck,
    });
    if let Some(replayed) = store.read_committed_request_checked(
        &options.request_id,
        "cohort.resume",
        &resume_payload,
    )? {
        return Ok(replayed["result"].clone());
    }

    let expected = options.expected_revision;
    let cid = options.collection_id.clone();
    let req_id = options.request_id.clone();
    let recheck = options.recheck;
    store.mutate_serialized(
        "cohort.resume",
        resume_payload,
        &options.request_id,
        |tx, next_rev| {
            if expected >= next_rev {
                return Err(CoreError::Validation(format!(
                    "stale_revision: expected_revision {expected} is ahead of store revision {}",
                    next_rev - 1
                )));
            }
            let raw_col = tx
                .get_record("collection", &cid)
                .cloned()
                .ok_or_else(|| CoreError::Validation(format!("unknown collection '{cid}'")))?;
            let mut rec: CollectionRecord =
                serde_json::from_value(raw_col).map_err(|e| CoreError::Json(e.to_string()))?;

            if !rec.active_operation.is_empty()
                && let Some(mut prior) = tx
                    .get_record("acquisition_operation", &rec.active_operation)
                    .cloned()
                && prior.get("state").and_then(Value::as_str) == Some("admitted")
                && let Some(obj) = prior.as_object_mut()
            {
                obj.insert("state".into(), Value::String("superseded".into()));
                tx.put_record("acquisition_operation", &rec.active_operation, prior)?;
            }

            if recheck {
                rec.pending.clear();
                for p in &mut rec.partitions {
                    if p.offset > 0 && p.status != "complete" {
                        p.restart = true;
                    }
                }
            } else {
                rec.pending.retain(|item| {
                    item.get("code").and_then(Value::as_str) == Some("query_ceiling")
                });
            }

            for p in &mut rec.partitions {
                if p.restart {
                    p.offset = 0;
                    p.total = None;
                    p.seen_count = 0;
                    p.entries_seen = 0;
                    p.epoch += 1;
                    p.status = "pending".into();
                    p.restart = false;
                }
            }
            rec.active_operation.clone_from(&req_id);
            tx.put_record(
                "collection",
                &cid,
                serde_json::to_value(&rec).map_err(|e| CoreError::Json(e.to_string()))?,
            )?;
            tx.put_record(
                "acquisition_operation",
                &req_id,
                json!({
                    "operation": "cohort.resume",
                    "state": "admitted",
                    "target": cid,
                    "admission_revision": next_rev,
                }),
            )?;
            Ok(json!({"collection_id": cid, "state": "admitted"}))
        },
    )?;

    drive_cohort_pages(
        &store,
        &options.collection_id,
        &options.request_id,
        options.max_requests,
        &options.arxiv_base_url,
        options.pace_ms,
    )
    .await
}

async fn drive_cohort_pages(
    store: &ResearchStore,
    collection_id: &str,
    request_id: &str,
    max_requests: Option<usize>,
    arxiv_base_url: &str,
    pace_ms: u64,
) -> CoreResult<Value> {
    let arxiv_spec = require_scholarly_source("arxiv")?;
    let ua = format!("exactory-cohort/{CLI_VERSION_STR}");
    let client = build_no_redirect_client(&ua, Duration::from_secs(ACQUISITION_TIMEOUT_SECS))?;
    let artifacts = store.build_artifact_store();
    let mut attempts_used: usize = 0;

    loop {
        if let Some(cap) = max_requests
            && attempts_used >= cap
        {
            break;
        }
        let snap = store.load_snapshot()?;
        let Some(raw_col) = snap.get_record("collection", collection_id) else {
            return Err(CoreError::Validation(format!(
                "missing collection '{collection_id}'"
            )));
        };
        let rec: CollectionRecord =
            serde_json::from_value(raw_col.clone()).map_err(|e| CoreError::Json(e.to_string()))?;

        let Some(part_idx) = rec.partitions.iter().position(|p| p.status == "pending") else {
            break;
        };
        let part = rec.partitions[part_idx].clone();
        if pace_ms > 0 && attempts_used > 0 {
            tokio::time::sleep(Duration::from_millis(pace_ms)).await;
        }

        let remaining_ceiling = ARXIV_QUERY_CEILING_COUNT.saturating_sub(part.offset);
        let req_max = (rec.page_size as u64).min(remaining_ceiling);
        let search_query = format!(
            "cat:{} AND submittedDate:[{} TO {}]",
            rec.definition.primary_category, part.start, part.end
        );
        let query_url_str = format!(
            "{}/api/query?search_query={}&start={}&max_results={}&sortBy=submittedDate&sortOrder=ascending",
            arxiv_base_url.trim_end_matches('/'),
            encode_uri_component(&search_query),
            part.offset,
            req_max
        );
        let query_url = Url::parse(&query_url_str)
            .map_err(|e| CoreError::Validation(format!("invalid arXiv query URL: {e}")))?;

        let captured_at = Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
        attempts_used += 1;
        let attempt_ordinal = attempts_used as u64;
        let source_id = compute_derived_id(request_id, "source", Some(json!(attempt_ordinal)))?;

        let (http_status, raw_bytes, fetch_err) = match send_same_origin_request(
            &client,
            Method::GET,
            &query_url,
            HeaderMap::new(),
            None,
        )
        .await
        {
            Ok(resp) => {
                let st = resp.status().as_u16();
                match resp.bytes().await {
                    Ok(b) => (Some(st), Some(b.to_vec()), None),
                    Err(e) => (Some(st), None, Some(e.to_string())),
                }
            }
            Err(e) => (None, None, Some(e.to_string())),
        };
        let received_at = Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();

        let resp_artifact: Option<ArtifactRef> = match &raw_bytes {
            Some(bytes) => Some(artifacts.put_bytes(bytes, "application/atom+xml")?),
            None => None,
        };

        let mut updated_rec = rec.clone();
        updated_rec.sequence += 1;
        let seq = updated_rec.sequence;
        updated_rec.source_count += 1;
        updated_rec.last_attempt_at = Some(received_at.clone());

        let page_req_id = compute_derived_id(request_id, "page", Some(json!(seq)))?;
        let page_key = compute_derived_id(collection_id, "page", Some(json!(seq)))?;
        let source_record = json!({
            "id": source_id,
            "provider": "arxiv",
            "operation_id": request_id,
            "attempt_ordinal": attempt_ordinal,
            "requested_identifier": search_query,
            "url": query_url_str,
            "captured_at": captured_at,
            "response_received_at": received_at,
            "next_eligible_at": null,
            "capture_method": "http",
            "content_scope": "response",
            "origin_verified": true,
            "http_status": http_status,
            "status": if http_status == Some(200) && raw_bytes.is_some() { "captured" } else { "failed" },
            "response_complete": http_status == Some(200) && raw_bytes.is_some(),
            "response": resp_artifact,
            "error": fetch_err,
        });

        let mut work_puts: Vec<(String, Value)> = Vec::new();
        let mut member_puts: Vec<(String, Value)> = Vec::new();
        let mut excl_puts: Vec<(String, Value)> = Vec::new();
        let mut disposition = "accepted".to_string();
        let mut reported_total: Option<u64> = None;
        let mut returned_count: u64 = 0;
        let mut failures: Vec<String> = Vec::new();

        if let (Some(200), Some(bytes)) = (http_status, raw_bytes.as_deref()) {
            let xml = String::from_utf8_lossy(bytes);
            match sources::parse_atom_feed(&xml, arxiv_spec) {
                Ok(mut feed) => {
                    feed.entries.retain(|entry| {
                        !entry.canonical_id.is_empty() && !entry.base_id.is_empty()
                    });
                    let tot_opt = feed.total_results;
                    let entries = feed.entries;
                    reported_total = tot_opt;
                    returned_count = entries.len() as u64;
                    updated_rec.returned_count += returned_count;

                    if tot_opt.is_some_and(|t| t > ARXIV_QUERY_CEILING_COUNT)
                        || part.offset >= ARXIV_QUERY_CEILING_COUNT
                    {
                        if let Some((left, right)) = split_partition(&part)? {
                            updated_rec.partitions.remove(part_idx);
                            updated_rec.partitions.insert(part_idx, right);
                            updated_rec.partitions.insert(part_idx, left);
                            disposition = "split".into();
                        } else {
                            updated_rec.partitions[part_idx].status = "blocked".into();
                            updated_rec.pending.push(json!({
                                "code": "query_ceiling",
                                "partition_id": part.id,
                                "reported_total": tot_opt,
                                "partition": { "start": part.start, "end": part.end },
                                "adapter_ceiling": ARXIV_QUERY_CEILING_COUNT,
                                "retryable_with_same_configuration": false,
                            }));
                            disposition = "failed".into();
                            failures.push("query_ceiling".into());
                        }
                    } else {
                        let effective_total = tot_opt.unwrap_or(part.offset + returned_count);
                        if let Some(prev_tot) = part.total
                            && prev_tot != effective_total
                        {
                            updated_rec.partitions[part_idx].restart = true;
                            updated_rec.partitions[part_idx].status = "pending".into();
                            failures.push("changed_total".into());
                            disposition = "failed".into();
                        } else if returned_count == 0 && effective_total > part.offset {
                            failures.push("empty_page".into());
                            disposition = "failed".into();
                        } else {
                            for entry in entries {
                                let title = collapse_whitespace(&entry.title);
                                let summary = collapse_whitespace(&entry.summary);
                                let published = entry.published.unwrap_or_default();
                                let doi = entry
                                    .doi
                                    .map(|raw| clean_doi(&raw))
                                    .filter(|cleaned| !cleaned.is_empty());
                                let abs_artifact = if summary.is_empty() {
                                    None
                                } else {
                                    Some(artifacts.put_bytes(summary.as_bytes(), "text/plain")?)
                                };
                                work_puts.push((
                                    entry.canonical_id.clone(),
                                    json!({
                                        "id": entry.canonical_id,
                                        "work_id": entry.base_id,
                                        "provider": "arxiv",
                                        "title": title,
                                        "authors": entry.authors,
                                        "published": published,
                                        "primary_category": entry.primary_category,
                                        "doi": doi,
                                        "abstract_artifact": abs_artifact,
                                        "source_id": source_id,
                                    }),
                                ));

                                let mut reasons = Vec::new();
                                if let Some(date_prefix) = published.get(..10)
                                    && (date_prefix < rec.definition.window_start.as_str()
                                        || date_prefix > rec.definition.window_end.as_str())
                                {
                                    reasons.push("out_of_scope_date");
                                }
                                match entry.primary_category.as_deref() {
                                    None => reasons.push("missing_primary_category"),
                                    Some(cat) if cat != rec.definition.primary_category => {
                                        reasons.push("other_primary_category");
                                    }
                                    _ => {}
                                }
                                let mk = compute_canonical_digest(&json!([
                                    collection_id,
                                    entry.base_id
                                ]))?;
                                if reasons.is_empty() {
                                    member_puts.push((
                                        mk,
                                        json!({
                                            "collection_id": collection_id,
                                            "work_id": entry.base_id,
                                            "version_ids": [entry.canonical_id],
                                            "source_ids": [source_id],
                                        }),
                                    ));
                                } else {
                                    excl_puts.push((
                                        mk,
                                        json!({
                                            "collection_id": collection_id,
                                            "work_id": entry.base_id,
                                            "version_ids": [entry.canonical_id],
                                            "source_ids": [source_id],
                                            "exclusion_reasons": reasons,
                                        }),
                                    ));
                                }
                            }

                            let p_mut = &mut updated_rec.partitions[part_idx];
                            p_mut.total = Some(effective_total);
                            p_mut.offset += returned_count;
                            p_mut.seen_count += returned_count;
                            p_mut.entries_seen += returned_count;
                            if p_mut.offset >= effective_total {
                                p_mut.status = "complete".into();
                            }
                        }
                    }
                }
                Err(e) => {
                    updated_rec.extraction_failures += 1;
                    disposition = "failed".into();
                    failures.push(e.to_string());
                }
            }
        } else {
            disposition = "failed".into();
            failures.push(
                fetch_err
                    .clone()
                    .unwrap_or_else(|| format!("HTTP {}", http_status.unwrap_or(0))),
            );
        }

        let page_rec = json!({
            "collection_id": collection_id,
            "sequence": seq,
            "requested": query_url_str,
            "source_ids": [source_id],
            "reported_total": reported_total,
            "returned_count": returned_count,
            "disposition": disposition,
            "failures": failures,
        });
        let col_val =
            serde_json::to_value(&updated_rec).map_err(|e| CoreError::Json(e.to_string()))?;
        let should_stop_on_failure = disposition == "failed";
        store.mutate_serialized(
            "cohort.page",
            json!({ "collection_id": collection_id, "sequence": seq }),
            &page_req_id,
            |tx, _| {
                tx.put_record("source", &source_id, source_record)?;
                tx.put_record("collection_page", &page_key, page_rec)?;
                for (wk, wv) in work_puts {
                    tx.put_record("work", &wk, wv)?;
                }
                for (mk, mv) in member_puts {
                    tx.put_record("cohort_member", &mk, mv)?;
                }
                for (ek, ev) in excl_puts {
                    tx.put_record("cohort_exclusion", &ek, ev)?;
                }
                tx.put_record("collection", collection_id, col_val)?;
                Ok(json!({ "sequence": seq, "disposition": disposition }))
            },
        )?;

        if should_stop_on_failure {
            break;
        }
    }

    let final_snap = store.load_snapshot()?;
    let mut summary = build_collection_summary(&final_snap, collection_id)?;
    let finish_req_id = compute_derived_id(request_id, "finish", None)?;
    let finished = store.mutate_serialized(
        "acquisition.finish",
        json!({ "operation_id": request_id, "attempts_used": attempts_used }),
        &finish_req_id,
        |tx, next_rev| {
            tx.put_record(
                "acquisition_operation",
                request_id,
                json!({
                    "operation": "cohort",
                    "state": "finished",
                    "target": collection_id,
                    "attempts_used": attempts_used,
                    "finished_revision": next_rev,
                }),
            )?;
            if let Some(obj) = summary.as_object_mut() {
                obj.insert("attempts_used".into(), json!(attempts_used));
                obj.insert("request_id".into(), Value::String(request_id.to_string()));
                obj.insert("revision".into(), json!(next_rev));
            }
            Ok(summary.clone())
        },
    )?;

    Ok(finished["result"].clone())
}

fn build_collection_summary(snap: &StoreSnapshot, collection_id: &str) -> CoreResult<Value> {
    let raw = snap
        .get_record("collection", collection_id)
        .ok_or_else(|| CoreError::Validation(format!("unknown collection '{collection_id}'")))?;
    let rec: CollectionRecord =
        serde_json::from_value(raw.clone()).map_err(|e| CoreError::Json(e.to_string()))?;

    let mut members = Vec::new();
    let mut unique_ids = BTreeSet::new();
    for val in snap.list_kind("cohort_member").values() {
        if val.get("collection_id").and_then(Value::as_str) == Some(collection_id) {
            if let Some(wid) = val.get("work_id").and_then(Value::as_str) {
                unique_ids.insert(wid.to_string());
            }
            members.push(val.clone());
        }
    }

    let mut exclusion_count: usize = 0;
    let mut exclusion_reasons: BTreeMap<String, usize> = BTreeMap::new();
    for val in snap.list_kind("cohort_exclusion").values() {
        if val.get("collection_id").and_then(Value::as_str) == Some(collection_id) {
            exclusion_count += 1;
            if let Some(wid) = val.get("work_id").and_then(Value::as_str) {
                unique_ids.insert(wid.to_string());
            }
            if let Some(reasons) = val.get("exclusion_reasons").and_then(Value::as_array) {
                for r in reasons.iter().filter_map(Value::as_str) {
                    *exclusion_reasons.entry(r.to_string()).or_insert(0) += 1;
                }
            }
        }
    }

    let pending_parts: Vec<&CohortPartition> = rec
        .partitions
        .iter()
        .filter(|p| p.status != "complete")
        .collect();
    let mut pending = rec.pending.clone();
    if !pending_parts.is_empty() {
        let part_ids: Vec<&str> = pending_parts.iter().map(|p| p.id.as_str()).collect();
        pending.push(json!({
            "code": "collection_incomplete",
            "partitions": part_ids,
        }));
    }

    let mut reading_obligations = Vec::new();
    let existing_readings = snap.list_kind("reading");
    let read_versions: BTreeSet<String> = existing_readings
        .values()
        .filter_map(|r| {
            r.get("version_id")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect();

    for m in &members {
        let wid = m.get("work_id").and_then(Value::as_str).unwrap_or("");
        let vid = m
            .get("version_ids")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(Value::as_str)
            .unwrap_or(wid);
        if read_versions.contains(vid) {
            continue;
        }
        let artifact = snap
            .get_record("work", vid)
            .and_then(|w| w.get("abstract_artifact"))
            .cloned()
            .unwrap_or(Value::Null);
        let source_ids = m.get("source_ids").cloned().unwrap_or_else(|| json!([]));
        reading_obligations.push(json!({
            "work_id": wid,
            "version_id": vid,
            "depth": "abstract",
            "artifact": artifact,
            "source_ids": source_ids,
        }));
    }

    let next_abstract = reading_obligations
        .iter()
        .find(|o| !o["artifact"].is_null())
        .cloned()
        .unwrap_or(Value::Null);
    let status = if pending.is_empty() {
        "complete"
    } else {
        "paused"
    };

    Ok(json!({
        "collection_id": collection_id,
        "definition": rec.definition,
        "status": status,
        "pending": pending,
        "source_count": rec.source_count,
        "returned_count": rec.returned_count,
        "unique_count": unique_ids.len(),
        "member_count": members.len(),
        "exclusion_count": exclusion_count,
        "exclusion_reasons": exclusion_reasons,
        "extraction_failures": rec.extraction_failures,
        "pending_partitions": pending_parts.len(),
        "next_eligible_at": rec.next_eligible_at,
        "reading_obligations": reading_obligations,
        "next_abstract": next_abstract,
    }))
}

pub fn read_collection_status(workspace: &Path, collection_id: Option<&str>) -> CoreResult<Value> {
    let store = ResearchStore::open(workspace, false)?;
    let snap = store.load_snapshot()?;
    if let Some(cid) = collection_id {
        let mut summary = build_collection_summary(&snap, cid)?;
        if let Some(obj) = summary.as_object_mut() {
            obj.insert("revision".into(), json!(snap.revision));
        }
        return Ok(summary);
    }
    let mut collections = Vec::new();
    for cid in snap.list_kind("collection").keys() {
        collections.push(build_collection_summary(&snap, cid)?);
    }
    Ok(json!({
        "revision": snap.revision,
        "collections": collections,
    }))
}

fn attach_fulltext_import_hint(err: CoreError) -> CoreError {
    match err {
        CoreError::RefusedRedirect(msg) => CoreError::RefusedRedirect(format!(
            "{msg}. Use `exactory research import-fulltext` to register a locally acquired file."
        )),
        other => other,
    }
}

fn collapse_whitespace(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn parse_work_metadata(provider: &str, body: &[u8]) -> ParsedWorkMetadata {
    let Ok(root) = serde_json::from_slice::<Value>(body) else {
        return ParsedWorkMetadata::default();
    };
    match provider {
        "crossref" => {
            let msg = root.get("message").unwrap_or(&root);
            let title = msg
                .get("title")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(Value::as_str)
                .or_else(|| msg.get("title").and_then(Value::as_str))
                .map(clean_markup_title)
                .filter(|s| !s.is_empty());
            let authors = extract_crossref_authors(msg);
            let doi = msg
                .get("DOI")
                .or_else(|| msg.get("doi"))
                .and_then(Value::as_str)
                .map(clean_doi)
                .filter(|s| !s.is_empty());
            let version_id = msg
                .get("version")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let primary_category = msg
                .get("subject")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            ParsedWorkMetadata {
                title,
                authors,
                doi,
                version_id,
                primary_category,
                ..ParsedWorkMetadata::default()
            }
        }
        "datacite" => {
            let data = root.get("data");
            let attrs = data.and_then(|d| d.get("attributes"));
            let title = attrs
                .and_then(|a| a.get("titles"))
                .and_then(Value::as_array)
                .and_then(|arr| {
                    arr.iter()
                        .find_map(|t| t.get("title").and_then(Value::as_str))
                })
                .map(collapse_whitespace)
                .filter(|s| !s.is_empty());
            let authors = attrs
                .and_then(|a| a.get("creators"))
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|c| {
                            let given = c.get("givenName").and_then(Value::as_str).unwrap_or("");
                            let family = c.get("familyName").and_then(Value::as_str).unwrap_or("");
                            if !family.trim().is_empty() {
                                Some(
                                    format!("{} {}", given.trim(), family.trim())
                                        .trim()
                                        .to_string(),
                                )
                            } else {
                                let is_org = c.get("nameType").and_then(Value::as_str)
                                    == Some("Organizational");
                                c.get("name")
                                    .and_then(Value::as_str)
                                    .map(|s| {
                                        if !is_org && let Some((last, first)) = s.split_once(',') {
                                            format!("{} {}", first.trim(), last.trim())
                                                .trim()
                                                .to_string()
                                        } else {
                                            s.trim().to_string()
                                        }
                                    })
                                    .filter(|s| !s.is_empty())
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            let doi = attrs
                .and_then(|a| a.get("doi"))
                .or_else(|| data.and_then(|d| d.get("id")))
                .and_then(Value::as_str)
                .map(clean_doi)
                .filter(|s| !s.is_empty());
            let version_id = attrs
                .and_then(|a| a.get("version"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let primary_category = attrs
                .and_then(|a| a.get("subjects"))
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(|item| {
                    item.get("subject")
                        .and_then(Value::as_str)
                        .or_else(|| item.as_str())
                })
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            ParsedWorkMetadata {
                title,
                authors,
                doi,
                version_id,
                primary_category,
                ..ParsedWorkMetadata::default()
            }
        }
        "openalex" => {
            let title = root
                .get("display_name")
                .or_else(|| root.get("title"))
                .and_then(Value::as_str)
                .map(collapse_whitespace)
                .filter(|s| !s.is_empty());
            let authors = root
                .get("authorships")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|au| {
                            au.get("author")
                                .and_then(|a| a.get("display_name"))
                                .or_else(|| au.get("raw_author_name"))
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                        })
                        .collect()
                })
                .unwrap_or_default();
            let doi = root
                .get("doi")
                .and_then(Value::as_str)
                .map(clean_doi)
                .filter(|s| !s.is_empty());
            let version_id = root
                .get("primary_location")
                .and_then(|loc| loc.get("version"))
                .or_else(|| root.get("version"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let primary_category = root
                .get("primary_topic")
                .and_then(|topic| topic.get("display_name"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            ParsedWorkMetadata {
                title,
                authors,
                doi,
                version_id,
                primary_category,
                ..ParsedWorkMetadata::default()
            }
        }
        _ => ParsedWorkMetadata::default(),
    }
}

pub async fn acquire_work(
    workspace: &Path,
    provider: &str,
    identifier: &str,
    request_id: &str,
    expected_revision: u64,
    endpoints: &RegistryEndpoints,
) -> CoreResult<Value> {
    let trimmed_provider = provider.trim();
    let trimmed = identifier.trim();
    let payload = json!({ "provider": trimmed_provider, "identifier": trimmed });
    let store = ResearchStore::open(workspace, true)?;
    if let Some(replayed) =
        store.read_committed_request_checked(request_id, "source.acquire", &payload)?
    {
        return Ok(replayed);
    }

    let ua = format!("exactory-client/{CLI_VERSION_STR}");
    let client = build_no_redirect_client(&ua, Duration::from_secs(ACQUISITION_TIMEOUT_SECS))?;
    let mut active_provider = trimmed_provider.to_ascii_lowercase();

    let (atom_spec, normalized_identifier, url_str, accept, media_type, extra_auth) =
        match active_provider.as_str() {
            "arxiv" | "hexagon" => {
                let target = resolve_atom_acquisition_target(&active_provider, trimmed, endpoints)?;
                (
                    Some(target.spec),
                    target.bare_id,
                    target.query_url,
                    "application/atom+xml",
                    "application/atom+xml",
                    None,
                )
            }
            "crossref" => (
                None,
                trimmed.to_string(),
                format!(
                    "{}/works/{}",
                    endpoints.crossref_base.trim_end_matches('/'),
                    encode_uri_component(&clean_doi(trimmed))
                ),
                "application/json",
                "application/json",
                None,
            ),
            "datacite" => (
                None,
                trimmed.to_string(),
                format!(
                    "{}/dois/{}",
                    endpoints.datacite_base.trim_end_matches('/'),
                    encode_uri_component(&clean_doi(trimmed))
                ),
                "application/json",
                "application/json",
                None,
            ),
            "openalex" => (
                None,
                trimmed.to_string(),
                format!(
                    "{}/works/{}",
                    endpoints.openalex_base.trim_end_matches('/'),
                    encode_uri_component(trimmed)
                ),
                "application/json",
                "application/json",
                endpoints
                    .openalex_api_key
                    .as_deref()
                    .map(|k| format!("Bearer {k}")),
            ),
            other => {
                return Err(CoreError::Usage(format!(
                    "unsupported provider '{other}'; choose arxiv, hexagon, crossref, datacite, or openalex"
                )));
            }
        };

    let mut headers = HeaderMap::new();
    if let Ok(hv) = HeaderValue::from_str(accept) {
        headers.insert(ACCEPT, hv);
    }
    if let Some(auth) = extra_auth
        && let Ok(hv) = HeaderValue::from_str(&auth)
    {
        headers.insert(AUTHORIZATION, hv);
    }

    let mut final_url = url_str.clone();
    let parsed_url = Url::parse(&final_url)
        .map_err(|e| CoreError::Validation(format!("invalid provider URL: {e}")))?;
    let captured_at = Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let mut resp =
        send_same_origin_request(&client, Method::GET, &parsed_url, headers.clone(), None)
            .await
            .map_err(attach_fulltext_import_hint)?;
    let mut status = resp.status().as_u16();

    // Crossref 404 falls back to DataCite matching acquisition.py contract.
    let mut used_datacite_fallback = false;
    if active_provider == "crossref" && status == 404 {
        used_datacite_fallback = true;
        active_provider = "datacite".into();
        final_url = format!(
            "{}/dois/{}",
            endpoints.datacite_base.trim_end_matches('/'),
            encode_uri_component(&clean_doi(trimmed))
        );
        let dc_url = Url::parse(&final_url)
            .map_err(|e| CoreError::Validation(format!("invalid DataCite URL: {e}")))?;
        resp = send_same_origin_request(&client, Method::GET, &dc_url, headers, None)
            .await
            .map_err(attach_fulltext_import_hint)?;
        status = resp.status().as_u16();
    }

    let body = resp
        .bytes()
        .await
        .map_err(|e| CoreError::Network(format!("failed reading provider body: {e}")))?
        .to_vec();
    if status != 200 {
        let message = if used_datacite_fallback {
            format!(
                "crossref returned HTTP 404 and datacite fallback returned HTTP {status} for '{trimmed}'"
            )
        } else {
            format!("{active_provider} acquisition failed for '{trimmed}' (HTTP {status})")
        };
        let detail = truncate_error_body(
            &String::from_utf8_lossy(&body),
            DEFAULT_ERROR_BODY_MAX_CHARS,
        );
        return Err(CoreError::Http {
            status,
            message,
            detail,
            error_code: None,
            successor_id: None,
            retry_after_seconds: None,
        });
    }
    let work_key = match atom_spec {
        Some(spec) => format!("{}{normalized_identifier}", spec.id_prefix),
        None => format!("{active_provider}:{normalized_identifier}"),
    };
    let parsed_meta = match atom_spec.filter(|spec| spec.is_empty_200_atom_feed) {
        Some(spec) => parse_atom_work_metadata(spec, &normalized_identifier, &work_key, &body)?,
        None => parse_work_metadata(&active_provider, &body),
    };
    let received_at = Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let artifacts = store.build_artifact_store();
    let artifact = artifacts.put_bytes(&body, media_type)?;
    let source_id = compute_derived_id(request_id, "source", Some(json!(1)))?;

    store.mutate(
        "source.acquire",
        payload,
        expected_revision,
        request_id,
        |tx| {
            tx.put_record(
                "source",
                &source_id,
                json!({
                    "id": source_id,
                    "provider": active_provider,
                    "operation_id": request_id,
                    "attempt_ordinal": 1,
                    "requested_identifier": trimmed,
                    "url": final_url,
                    "captured_at": captured_at,
                    "response_received_at": received_at,
                    "capture_method": "http",
                    "content_scope": "response",
                    "origin_verified": true,
                    "http_status": status,
                    "status": if status == 200 { "captured" } else { "failed" },
                    "response_complete": status == 200,
                    "response": artifact,
                }),
            )?;
            if status == 200 {
                let mut work_record = json!({
                    "id": work_key,
                    "provider": active_provider,
                    "identifier": normalized_identifier,
                    "source_id": source_id,
                    "response": artifact,
                });
                if let Some(obj) = work_record.as_object_mut() {
                    if let Some(url) = parsed_meta.url {
                        obj.insert("url".into(), Value::String(url));
                    }
                    if let Some(title) = parsed_meta.title {
                        obj.insert("title".into(), Value::String(title));
                    }
                    if !parsed_meta.authors.is_empty() {
                        obj.insert("authors".into(), json!(parsed_meta.authors));
                    }
                    if let Some(summary) = parsed_meta.summary {
                        obj.insert("summary".into(), Value::String(summary));
                    }
                    if let Some(published) = parsed_meta.published {
                        obj.insert("published".into(), Value::String(published));
                    }
                    if let Some(updated) = parsed_meta.updated {
                        obj.insert("updated".into(), Value::String(updated));
                    }
                    if let Some(doi) = parsed_meta.doi {
                        obj.insert("doi".into(), Value::String(doi));
                    }
                    if let Some(version_id) = parsed_meta.version_id {
                        obj.insert("version_id".into(), Value::String(version_id));
                    }
                }
                tx.put_record("work", &work_key, work_record)?;
            }
            let mut result_summary = json!({
                "source_id": source_id,
                "work_id": work_key,
                "provider": active_provider,
                "http_status": status,
                "artifact": artifact,
            });
            let mut encoding_warnings = Vec::new();
            if status == 200
                && let Some(obj) = result_summary.as_object_mut()
                && let Some(stored_work) = tx.get_record("work", &work_key)
            {
                if let Some(title) = stored_work.get("title").and_then(Value::as_str) {
                    encoding_warnings.extend(crate::validation::detect_text_encoding_warnings(
                        "title", title,
                    ));
                    obj.insert("title".into(), Value::String(title.to_string()));
                }
                if let Some(authors) = stored_work.get("authors").and_then(Value::as_array)
                    && !authors.is_empty()
                {
                    for (idx, author) in authors.iter().enumerate() {
                        if let Some(name) = author.as_str() {
                            encoding_warnings.extend(
                                crate::validation::detect_text_encoding_warnings(
                                    &format!("authors[{idx}]"),
                                    name,
                                ),
                            );
                        }
                    }
                    obj.insert("authors".into(), Value::Array(authors.clone()));
                }
                if let Some(category) = parsed_meta.primary_category.as_deref() {
                    obj.insert(
                        "primary_category".into(),
                        Value::String(category.to_string()),
                    );
                }
                if !encoding_warnings.is_empty() {
                    obj.insert("encoding_warnings".into(), json!(encoding_warnings));
                }
            }
            Ok(result_summary)
        },
    )
}

fn apply_fulltext_import_option_fields(target: &mut Value, options: FulltextImportOptions) {
    let Some(obj) = target.as_object_mut() else {
        return;
    };
    if options.ocr {
        obj.insert("extraction_options".into(), json!({ "ocr": true }));
    }
    if options.visual_inspection_required {
        obj.insert("visual_inspection_required".into(), Value::Bool(true));
    }
}

pub(crate) fn extract_normalized_doi(identifier: &str) -> Option<String> {
    let trimmed = identifier.trim();
    let lower = trimmed.to_ascii_lowercase();
    for prefix in ["doi:", "crossref:", "datacite:"] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            let candidate = rest.trim();
            if candidate.starts_with("10.") && candidate.contains('/') {
                return Some(candidate.to_string());
            }
        }
    }
    None
}

fn resolve_fulltext_work_identifier(works: &BTreeMap<String, Value>, raw_id: &str) -> String {
    if works.contains_key(raw_id) {
        return raw_id.to_string();
    }
    let Some(target_doi) = extract_normalized_doi(raw_id) else {
        return raw_id.to_string();
    };
    let mut fallback: Option<String> = None;
    for (work_key, work_val) in works {
        let key_matches = extract_normalized_doi(work_key).as_deref() == Some(target_doi.as_str());
        let field_matches = work_val
            .get("doi")
            .and_then(Value::as_str)
            .is_some_and(|doi| doi.trim().eq_ignore_ascii_case(&target_doi));
        if key_matches || field_matches {
            if work_key.starts_with("crossref:") {
                return work_key.clone();
            }
            if fallback.is_none() {
                fallback = Some(work_key.clone());
            }
        }
    }
    fallback.unwrap_or_else(|| raw_id.to_string())
}

fn is_tex_source_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ext.eq_ignore_ascii_case("tex")
                || ext.eq_ignore_ascii_case("ltx")
                || ext.eq_ignore_ascii_case("sty")
                || ext.eq_ignore_ascii_case("bbl")
        })
}

fn contains_disallowed_binary_control_byte(bytes: &[u8]) -> bool {
    bytes
        .iter()
        .any(|&b| b == 0 || (b < 0x20 && !matches!(b, b'\t' | b'\n' | b'\r' | 0x0c)))
}

struct ValidatedFulltextFile {
    raw_bytes: Vec<u8>,
    utf8_text_bytes: Option<Vec<u8>>,
    source_encoding: Option<&'static str>,
    media_type: &'static str,
    sha256: String,
}

fn reject_html_fulltext(text: &str) -> CoreResult<()> {
    let head = text.trim_start().to_ascii_lowercase();
    if head.starts_with("<!doctype html") || head.starts_with("<html") || head.contains("<html ") {
        return Err(CoreError::Validation(
            "HTML files are rejected for supplied fulltext import".into(),
        ));
    }
    Ok(())
}

fn decode_plain_text_fulltext(
    path: &Path,
    bytes: &[u8],
) -> CoreResult<(Option<Vec<u8>>, Option<&'static str>)> {
    if let Ok(text) = std::str::from_utf8(bytes) {
        reject_html_fulltext(text)?;
        return Ok((None, None));
    }
    if is_tex_source_path(path) && !contains_disallowed_binary_control_byte(bytes) {
        let decoded: String = bytes.iter().copied().map(char::from).collect();
        reject_html_fulltext(&decoded)?;
        return Ok((Some(decoded.into_bytes()), Some("iso-8859-1")));
    }
    Err(CoreError::Validation(
        "fulltext import requires a PDF (%PDF-) or valid UTF-8 plain text file (for legacy non-UTF-8 arXiv TeX sources, supply a .tex file or import the official compiled PDF)".into(),
    ))
}

fn read_and_validate_fulltext_file(
    workspace: Option<&Path>,
    path: &Path,
    expected_media_type: Option<&str>,
) -> CoreResult<ValidatedFulltextFile> {
    if let Some(other) = expected_media_type
        && other != "application/pdf"
        && other != "text/plain"
    {
        return Err(CoreError::Validation(format!(
            "unsupported fulltext media_type '{other}'; expected 'application/pdf' or 'text/plain'"
        )));
    }
    let raw_bytes = if let Some(ws) = workspace {
        let cwd = std::env::current_dir().map_err(|e| CoreError::format_io(Path::new("."), e))?;
        let (_resolved, bytes) = crate::store::read_non_sealed_regular_file_capped(
            ws,
            &cwd,
            path,
            MAX_FULLTEXT_IMPORT_BYTES,
            "fulltext import",
        )?;
        bytes
    } else {
        let cwd = std::env::current_dir().map_err(|e| CoreError::format_io(Path::new("."), e))?;
        let resolved =
            crate::store::reject_sealed_path_with_base(None, &cwd, path, "fulltext import")?;
        read_regular_file_capped(&resolved, MAX_FULLTEXT_IMPORT_BYTES)?
    };
    let is_pdf = raw_bytes.starts_with(b"%PDF-");
    let (media_type, utf8_text_bytes, source_encoding) = match expected_media_type {
        Some("application/pdf") => {
            if !is_pdf {
                return Err(CoreError::Validation(
                    "fulltext import requires %PDF- magic bytes for media_type 'application/pdf'"
                        .into(),
                ));
            }
            ("application/pdf", None, None)
        }
        Some("text/plain") => {
            if is_pdf {
                return Err(CoreError::Validation(
                    "PDF content does not match expected media_type 'text/plain'".into(),
                ));
            }
            let (transcoded, encoding) = decode_plain_text_fulltext(path, &raw_bytes)?;
            ("text/plain", transcoded, encoding)
        }
        Some(other) => {
            return Err(CoreError::Validation(format!(
                "unsupported fulltext media_type '{other}'; expected 'application/pdf' or 'text/plain'"
            )));
        }
        None => {
            if is_pdf {
                ("application/pdf", None, None)
            } else {
                let (transcoded, encoding) = decode_plain_text_fulltext(path, &raw_bytes)?;
                ("text/plain", transcoded, encoding)
            }
        }
    };
    let sha256 = compute_sha256_hex(&raw_bytes);
    Ok(ValidatedFulltextFile {
        raw_bytes,
        utf8_text_bytes,
        source_encoding,
        media_type,
        sha256,
    })
}

pub fn validate_fulltext_import(path: &Path, media_type: &str) -> CoreResult<Value> {
    let trimmed_media_type = media_type.trim();
    validate_media_type(trimmed_media_type)?;
    let base_media_type = trimmed_media_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let validated = read_and_validate_fulltext_file(None, path, Some(base_media_type.as_str()))?;
    let mut out = json!({
        "valid": true,
        "check_only": true,
        "media_type": trimmed_media_type,
        "size": validated.raw_bytes.len() as u64,
        "sha256": validated.sha256,
    });
    if let Some(encoding) = validated.source_encoding
        && let Some(obj) = out.as_object_mut()
    {
        obj.insert("source_encoding".into(), Value::String(encoding.into()));
    }
    Ok(out)
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn find_pdftotext_binary() -> Option<PathBuf> {
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(PDFTOTEXT_BIN_NAME);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }
    for fallback in ["/opt/homebrew/bin/pdftotext", "/usr/local/bin/pdftotext"] {
        let candidate = PathBuf::from(fallback);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn extract_pdf_text(path: &Path) -> CoreResult<Vec<u8>> {
    let binary = find_pdftotext_binary().ok_or_else(|| {
        CoreError::Validation(format!(
            "Cannot extract PDF text because pdftotext is not installed. {PDF_TEXT_REMEDIATION}"
        ))
    })?;
    let output = Command::new(&binary)
        .args(["-enc", "UTF-8"])
        .arg(path)
        .arg("-")
        .output()
        .map_err(|err| {
            CoreError::Validation(format!(
                "Failed to run pdftotext at {}: {err}. {PDF_TEXT_REMEDIATION}",
                binary.display()
            ))
        })?;
    if !output.status.success() {
        let stderr = truncate_error_body(
            &String::from_utf8_lossy(&output.stderr),
            DEFAULT_ERROR_BODY_MAX_CHARS,
        );
        let trimmed_stderr = stderr.trim();
        let detail = if trimmed_stderr.is_empty() {
            format!("pdftotext exited with status {}", output.status)
        } else {
            format!(
                "pdftotext exited with status {}: {trimmed_stderr}",
                output.status
            )
        };
        return Err(CoreError::Validation(format!(
            "Failed to extract text from PDF ({detail}). {PDF_TEXT_REMEDIATION}"
        )));
    }
    if (output.stdout.len() as u64) > MAX_FULLTEXT_IMPORT_BYTES {
        return Err(CoreError::Validation(format!(
            "Extracted PDF text exceeds the {MAX_FULLTEXT_IMPORT_BYTES}-byte import limit. {PDF_TEXT_REMEDIATION}"
        )));
    }
    let text = String::from_utf8(output.stdout).map_err(|err| {
        CoreError::Validation(format!(
            "Extracted PDF text is not valid UTF-8: {err}. {PDF_TEXT_REMEDIATION}"
        ))
    })?;
    if text.trim().is_empty() {
        return Err(CoreError::Validation(format!(
            "PDF contains no extractable text. {PDF_TEXT_REMEDIATION}"
        )));
    }
    Ok(text.into_bytes())
}

pub fn import_fulltext_file(
    workspace: &Path,
    identifier: &str,
    file_path: &Path,
    origin: &FulltextOrigin,
    request_id: &str,
    expected_revision: u64,
) -> CoreResult<Value> {
    import_fulltext_file_with_options(
        workspace,
        identifier,
        file_path,
        origin,
        request_id,
        expected_revision,
        FulltextImportOptions::default(),
    )
}

pub fn import_fulltext_file_with_options(
    workspace: &Path,
    identifier: &str,
    file_path: &Path,
    origin: &FulltextOrigin,
    request_id: &str,
    expected_revision: u64,
    options: FulltextImportOptions,
) -> CoreResult<Value> {
    let trimmed_id = identifier.trim();
    validate_fulltext_import_identifier(trimmed_id)?;
    let validated = read_and_validate_fulltext_file(Some(workspace), file_path, None)?;
    let is_pdf = validated.media_type == "application/pdf";
    let pdf_text_bytes = if is_pdf {
        if options.visual_inspection_required {
            extract_pdf_text(file_path).ok()
        } else {
            Some(extract_pdf_text(file_path)?)
        }
    } else {
        None
    };

    if options.check_only {
        let resolved_id = ResearchStore::open(workspace, false)
            .and_then(|s| s.load_snapshot())
            .map_or_else(
                |_| trimmed_id.to_string(),
                |snap| resolve_fulltext_work_identifier(&snap.list_kind("work"), trimmed_id),
            );
        let mut summary = json!({
            "valid": true,
            "check_only": true,
            "imported": false,
            "identifier": resolved_id,
            "requested_identifier": trimmed_id,
            "media_type": validated.media_type,
            "size": validated.raw_bytes.len() as u64,
            "sha256": validated.sha256,
        });
        if let Some(encoding) = validated.source_encoding
            && let Some(obj) = summary.as_object_mut()
        {
            obj.insert("source_encoding".into(), Value::String(encoding.into()));
        }
        apply_fulltext_import_option_fields(&mut summary, options);
        return Ok(summary);
    }

    let store = ResearchStore::open(workspace, true)?;
    let artifacts = store.build_artifact_store();
    let artifact = artifacts.put_bytes(&validated.raw_bytes, validated.media_type)?;
    let text_artifact = if let Some(ref extracted_bytes) = pdf_text_bytes {
        Some(artifacts.put_bytes(extracted_bytes, "text/plain")?)
    } else if is_pdf {
        None
    } else if let Some(ref utf8_bytes) = validated.utf8_text_bytes {
        Some(artifacts.put_bytes(utf8_bytes, "text/plain")?)
    } else {
        Some(artifact.clone())
    };
    let source_id = compute_derived_id(request_id, "source", Some(json!(1)))?;
    let now = Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let supplied_note = format!(
        "Supplied file saved by '{}' and imported locally; origin was not independently fetched over HTTP.",
        origin.saved_by
    );

    let mut payload = json!({
        "identifier": trimmed_id,
        "sha256": artifact.sha256,
        "media_type": validated.media_type,
        "origin": origin,
    });
    if let Some(encoding) = validated.source_encoding
        && let Some(obj) = payload.as_object_mut()
    {
        obj.insert("source_encoding".into(), Value::String(encoding.into()));
    }
    apply_fulltext_import_option_fields(&mut payload, options);
    store.mutate(
        "source.import_fulltext",
        payload,
        expected_revision,
        request_id,
        |tx| {
            let capture_key = resolve_fulltext_work_identifier(&tx.list_kind("work"), trimmed_id);
            let mut record = json!({
                "id": source_id,
                "provider": "fulltext",
                "requested_identifier": trimmed_id,
                "captured_at": now,
                "capture_method": "supplied_file",
                "content_scope": "representation",
                "origin_verified": false,
                "imported": true,
                "http_status": null,
                "status": "captured",
                "response_complete": true,
                "original": artifact,
                "text": text_artifact.as_ref().map_or(Value::Null, |a| json!(a)),
                "availability": "available",
                "supplied": {
                    "saved_by": origin.saved_by,
                    "obtained_from": origin.obtained_from,
                    "obtained_at": origin.obtained_at,
                    "statement": origin.statement,
                    "evidence": "reported_by_agent",
                    "note": supplied_note,
                }
            });
            if let Some(obj) = record.as_object_mut() {
                obj.insert("version_id".into(), Value::String(capture_key.clone()));
            }
            if let Some(encoding) = validated.source_encoding
                && let Some(obj) = record.as_object_mut()
            {
                obj.insert("source_encoding".into(), Value::String(encoding.into()));
            }
            apply_fulltext_import_option_fields(&mut record, options);
            tx.put_record("source", &source_id, record.clone())?;
            tx.put_record("fulltext_capture", &capture_key, record.clone())?;
            let mut result_record = record;
            if let Some(work_rec) = tx.get_record("work", &capture_key)
                && let Some(obj) = result_record.as_object_mut()
            {
                if let Some(title) = work_rec.get("title").and_then(Value::as_str) {
                    obj.insert("title".into(), Value::String(title.to_string()));
                }
                if let Some(authors) = work_rec.get("authors").and_then(Value::as_array)
                    && !authors.is_empty()
                {
                    obj.insert("authors".into(), Value::Array(authors.clone()));
                }
            }
            Ok(result_record)
        },
    )
}
