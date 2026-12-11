use std::collections::HashSet;
use std::fmt;
use std::sync::OnceLock;

use regex::Regex;
use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Number, Value};
use url::Url;

use crate::error::{CoreError, CoreResult};
use crate::sources::{
    SCHOLARLY_SOURCES, ScholarlySourceSpec, extract_source_url_bare_id,
    find_scholarly_source_by_prefix, format_persistent_abs_url, strip_version_suffix,
};

pub const POST_CITATION_LIMIT_COUNT: usize = 50;
pub const POSTED_LINK_MAX_UTF16_LEN: usize = 500;
pub const DEFAULT_JSON_MAX_DEPTH: usize = 128;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CitationEntry {
    pub citation: String,
    pub locator: String,
}

fn compile_static_regex(
    cell: &'static OnceLock<Result<Regex, String>>,
    pattern: &str,
) -> CoreResult<&'static Regex> {
    let entry = cell.get_or_init(|| Regex::new(pattern).map_err(|e| e.to_string()));
    entry
        .as_ref()
        .map_err(|msg| CoreError::Validation(format!("regex compile error: {msg}")))
}

#[must_use]
pub fn is_js_whitespace(ch: char) -> bool {
    matches!(
        ch,
        '\u{0009}'
            | '\u{000a}'
            | '\u{000b}'
            | '\u{000c}'
            | '\u{000d}'
            | '\u{0020}'
            | '\u{00a0}'
            | '\u{1680}'
            | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

#[must_use]
pub fn trim_js_whitespace(raw: &str) -> &str {
    raw.trim_matches(is_js_whitespace)
}

#[must_use]
pub fn normalize_line_breaks(raw: &str) -> String {
    raw.replace("\r\n", "\n").replace('\r', "\n")
}

#[must_use]
pub fn count_utf16_units(raw: &str) -> usize {
    raw.encode_utf16().count()
}

pub(crate) fn is_valid_persistent_bare_id(raw: &str) -> bool {
    !raw.is_empty()
        && !raw.chars().any(|ch| {
            ch.is_whitespace() || is_js_whitespace(ch) || ch.is_control() || is_format_char(ch)
        })
        && !raw.contains(['?', '#', '\\', ':'])
        && find_scholarly_source_by_prefix(raw).is_none()
        && !raw
            .split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
}

pub(crate) fn parse_prefixed_scholarly_work_id(
    raw: &str,
) -> Option<(&'static ScholarlySourceSpec, &str)> {
    let (spec, rest) = find_scholarly_source_by_prefix(raw)?;
    let bare_id = rest.trim();
    (!bare_id.is_empty()).then_some((spec, bare_id))
}

fn parse_prefixed_versioned_source(raw: &str) -> Option<(&'static ScholarlySourceSpec, &str)> {
    let (spec, bare_id) = parse_prefixed_scholarly_work_id(raw)?;
    (spec.is_persistent_locator && spec.has_version_suffix && is_valid_persistent_bare_id(bare_id))
        .then_some((spec, bare_id))
}

pub(crate) fn parse_persistent_source_abs_url(
    raw: &str,
    allow_query_or_fragment: bool,
) -> Option<(&'static ScholarlySourceSpec, String)> {
    let trimmed = raw.trim();
    for spec in SCHOLARLY_SOURCES {
        if !spec.is_persistent_locator || !spec.has_version_suffix {
            continue;
        }
        let allow_root_path = spec.source_id == "hexagon";
        if let Some(bare_id) =
            extract_source_url_bare_id(trimmed, spec, allow_root_path, allow_query_or_fragment)
            && is_valid_persistent_bare_id(&bare_id)
        {
            return Some((spec, bare_id));
        }
    }
    None
}

fn is_valid_https_url(locator: &str) -> bool {
    locator.starts_with("https://")
        && Url::parse(locator).is_ok_and(|parsed| {
            parsed.scheme() == "https"
                && parsed.host_str().is_some_and(|h| !h.is_empty())
                && parsed.port() != Some(0)
        })
        && !locator.starts_with("https:///")
}

#[must_use]
pub fn normalize_paper_identifier(raw: &str) -> String {
    static BARE_ARXIV_RE: OnceLock<Result<Regex, String>> = OnceLock::new();
    if let Some((spec, bare_id)) = parse_prefixed_versioned_source(raw) {
        if spec.source_id == "arxiv" {
            return raw.to_string();
        }
        return format!("{}{}", spec.id_prefix, bare_id.to_ascii_lowercase());
    }
    if let Some((spec, bare_id)) = parse_persistent_source_abs_url(raw, false)
        && spec.source_id != "arxiv"
    {
        return format!("{}{}", spec.id_prefix, bare_id.to_ascii_lowercase());
    }
    let Ok(re) = compile_static_regex(&BARE_ARXIV_RE, r"^([0-9]{4}\.[0-9]{4,5})(?:v[0-9]+)?$")
    else {
        return raw.to_string();
    };
    if let Some(caps) = re.captures(raw)
        && let Some(base) = caps.get(1)
    {
        return format!("10.48550/arxiv.{}", base.as_str());
    }
    raw.to_string()
}

pub fn validate_plain_text(field: &str, text: &str) -> CoreResult<()> {
    for ch in text.chars() {
        let code = ch as u32;
        if (code <= 0x08) || (0x0b..=0x1f).contains(&code) || code == 0x7f {
            return Err(CoreError::Validation(format!(
                "{field} contains disallowed control character U+{code:04X}"
            )));
        }
    }
    Ok(())
}

pub fn validate_utf16_bounds(
    field: &str,
    raw: &str,
    min_len: usize,
    max_len: usize,
    should_trim: bool,
) -> CoreResult<String> {
    let value = if should_trim {
        trim_js_whitespace(raw).to_string()
    } else {
        raw.to_string()
    };
    let len = count_utf16_units(&value);
    if len < min_len || len > max_len {
        return Err(CoreError::Validation(format!(
            "{field} length must be between {min_len} and {max_len} UTF-16 code units (got {len})"
        )));
    }
    Ok(value)
}

pub fn validate_plain_text_bounds(
    field: &str,
    raw: &str,
    min_len: usize,
    max_len: usize,
    should_trim: bool,
) -> CoreResult<String> {
    let normalized = normalize_line_breaks(raw);
    validate_plain_text(field, &normalized)?;
    validate_utf16_bounds(field, &normalized, min_len, max_len, should_trim)
}

pub fn split_math_statement(raw: &str) -> CoreResult<(String, Option<String>)> {
    let normalized = normalize_line_breaks(raw);
    validate_plain_text("statement", &normalized)?;

    let mut separator_indices = Vec::new();
    let lines: Vec<&str> = normalized.split('\n').collect();
    for (idx, line) in lines.iter().enumerate() {
        if line.trim_matches(|c| c == ' ' || c == '\t') == "---" {
            separator_indices.push(idx);
        }
    }

    if separator_indices.len() > 1 {
        return Err(CoreError::Validation(
            "statement may contain at most one '---' separator line".into(),
        ));
    }

    if let Some(&sep_idx) = separator_indices.first() {
        let head = lines[..sep_idx].join("\n");
        let tail = lines[sep_idx + 1..].join("\n");
        let statement = validate_utf16_bounds("statement", &head, 50, 20_000, true)?;
        let details = validate_utf16_bounds("statementDetails", &tail, 1, 20_000, true)?;
        Ok((statement, Some(details)))
    } else {
        let statement = validate_utf16_bounds("statement", &normalized, 50, 20_000, true)?;
        Ok((statement, None))
    }
}

pub fn parse_citations_json(raw: &str) -> CoreResult<Vec<CitationEntry>> {
    let parsed = parse_strict_json(raw, DEFAULT_JSON_MAX_DEPTH)?;
    let items = parsed
        .as_array()
        .ok_or_else(|| CoreError::Validation("citations file must be a JSON array".into()))?;
    if items.is_empty() || items.len() > POST_CITATION_LIMIT_COUNT {
        return Err(CoreError::Validation(format!(
            "citations array must contain between 1 and {POST_CITATION_LIMIT_COUNT} items"
        )));
    }

    let mut entries = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        let obj = item.as_object().ok_or_else(|| {
            CoreError::Validation(format!("citations[{idx}] must be a JSON object"))
        })?;
        if obj.len() != 2 || !obj.contains_key("citation") || !obj.contains_key("locator") {
            return Err(CoreError::Validation(format!(
                "citations[{idx}] must have exact keys 'citation' and 'locator'"
            )));
        }
        let citation_raw = obj.get("citation").and_then(Value::as_str).ok_or_else(|| {
            CoreError::Validation(format!("citations[{idx}].citation must be a string"))
        })?;
        let locator_raw = obj.get("locator").and_then(Value::as_str).ok_or_else(|| {
            CoreError::Validation(format!("citations[{idx}].locator must be a string"))
        })?;

        let citation = validate_plain_text_bounds(
            &format!("citations[{idx}].citation"),
            citation_raw,
            10,
            1000,
            true,
        )?;
        let raw_locator = validate_plain_text_bounds(
            &format!("citations[{idx}].locator"),
            locator_raw,
            0,
            500,
            true,
        )?;
        let locator =
            normalize_citation_locator(&format!("citations[{idx}].locator"), &raw_locator)?;
        entries.push(CitationEntry { citation, locator });
    }
    Ok(entries)
}

pub(crate) fn normalize_citation_locator(field: &str, locator: &str) -> CoreResult<String> {
    static DOI_RE: OnceLock<Result<Regex, String>> = OnceLock::new();
    static ARXIV_RE: OnceLock<Result<Regex, String>> = OnceLock::new();

    if locator.is_empty() {
        return Err(CoreError::Validation(format!(
            "{field} must be a DOI, arXiv or persistent repository identifier, or https:// URL"
        )));
    }
    let has_js_ws = locator.chars().any(is_js_whitespace);
    let doi_candidate = locator
        .get(..4)
        .filter(|prefix| prefix.eq_ignore_ascii_case("doi:"))
        .map_or(locator, |_| &locator[4..]);
    let doi_re = compile_static_regex(&DOI_RE, r"^10\.[0-9]{4,9}/.+$")?;
    if !has_js_ws && doi_re.is_match(doi_candidate) {
        return Ok(doi_candidate.to_string());
    }
    let arxiv_re = compile_static_regex(
        &ARXIV_RE,
        r"(?i)^(?:arxiv:)?(?:[0-9]{4}\.[0-9]{4,5}|[a-z-]+(?:\.[a-z]{2})?/[0-9]{7})(?:v[0-9]+)?$",
    )?;
    if arxiv_re.is_match(locator) {
        return Ok(locator.to_string());
    }
    if !has_js_ws
        && let Some((spec, bare_id)) = parse_prefixed_versioned_source(locator)
            .map(|(spec, bare)| (spec, bare.to_string()))
            .or_else(|| parse_persistent_source_abs_url(locator, false))
        && spec.source_id != "arxiv"
        && let Some(abs_url) = format_persistent_abs_url(spec, &bare_id.to_ascii_lowercase())
        && is_valid_https_url(&abs_url)
    {
        return Ok(abs_url);
    }
    if is_valid_https_url(locator) {
        return Ok(locator.to_string());
    }
    Err(CoreError::Validation(format!(
        "{field} must be a valid DOI (10.xxxx/... or doi:10.xxxx/...), arXiv or persistent repository identifier, or https:// URL"
    )))
}

pub fn validate_math_area(raw: &str) -> CoreResult<String> {
    let trimmed = trim_js_whitespace(raw);
    if !trimmed.to_ascii_lowercase().starts_with("math.") {
        return Err(CoreError::Validation("area must start with 'math.'".into()));
    }
    Ok(raw.to_string())
}

fn validate_posted_link_base(field: &str, raw: &str) -> CoreResult<()> {
    if count_utf16_units(raw) > POSTED_LINK_MAX_UTF16_LEN {
        return Err(CoreError::Validation(format!(
            "{field} exceeds {POSTED_LINK_MAX_UTF16_LEN} UTF-16 code units"
        )));
    }
    for ch in raw.chars() {
        if ch.is_whitespace() || ch.is_control() || is_format_char(ch) {
            return Err(CoreError::Validation(format!(
                "{field} contains disallowed whitespace or control character"
            )));
        }
    }
    Ok(())
}

pub(crate) fn is_format_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{00ad}'
            | '\u{061c}'
            | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{feff}'
    )
}

fn has_github_path_traversal(raw: &str) -> CoreResult<bool> {
    static TRAVERSAL_RE: OnceLock<Result<Regex, String>> = OnceLock::new();
    let re = compile_static_regex(
        &TRAVERSAL_RE,
        r"(?:/(?:\.|%2[eE]){1,2}(?:[/?#\\]|$)|%2[fF]|%5[cC]|%00|\\)",
    )?;
    Ok(re.is_match(raw))
}

pub fn validate_posted_github_url(field: &str, raw: &str) -> CoreResult<String> {
    validate_posted_link_base(field, raw)?;
    if !raw.starts_with("https://github.com/") {
        return Err(CoreError::Validation(format!(
            "{field} must start with https://github.com/"
        )));
    }
    let normalized_slashes = raw.replace('\\', "/");
    let after_host = normalized_slashes
        .strip_prefix("https://github.com/")
        .unwrap_or("");
    let path_only = after_host.split(['?', '#']).next().unwrap_or("");
    let mut stack: Vec<&str> = Vec::new();
    for seg in path_only.split('/') {
        let lower = seg.to_ascii_lowercase();
        if seg.is_empty() || seg == "." || lower == "%2e" {
            continue;
        }
        if seg == ".." || lower == "%2e." || lower == ".%2e" || lower == "%2e%2e" {
            stack.pop();
            continue;
        }
        stack.push(seg);
    }
    if stack.is_empty() {
        return Err(CoreError::Validation(format!(
            "{field} must include a non-empty path after https://github.com/"
        )));
    }
    Ok(raw.to_string())
}

pub(crate) fn validate_pinned_github_url(
    field: &str,
    raw: &str,
    require_subpath: bool,
) -> CoreResult<String> {
    static PINNED_URL_OPTIONAL_PATH_RE: OnceLock<Result<Regex, String>> = OnceLock::new();
    static PINNED_URL_REQUIRED_PATH_RE: OnceLock<Result<Regex, String>> = OnceLock::new();
    validate_posted_link_base(field, raw)?;
    if has_github_path_traversal(raw)? {
        return Err(CoreError::Validation(format!(
            "{field} contains forbidden path traversal segment"
        )));
    }
    let (cache, pattern, expectation) = if require_subpath {
        (
            &PINNED_URL_REQUIRED_PATH_RE,
            r"^https://github\.com/[A-Za-z0-9](?:[A-Za-z0-9-]{0,37}[A-Za-z0-9])?/[A-Za-z0-9._-]{1,100}/(?:blob|tree)/[0-9a-f]{40}(?:/[^\s?#/]+)+(?:#L[0-9]+(?:-L[0-9]+)?)?$",
            "a pinned GitHub blob/tree URL with a 40-char lowercase commit SHA and non-empty path",
        )
    } else {
        (
            &PINNED_URL_OPTIONAL_PATH_RE,
            r"^https://github\.com/[A-Za-z0-9](?:[A-Za-z0-9-]{0,37}[A-Za-z0-9])?/[A-Za-z0-9._-]{1,100}/(?:blob|tree)/[0-9a-f]{40}(?:/[^\s?#/]+)*(?:#L[0-9]+(?:-L[0-9]+)?)?$",
            "a pinned GitHub blob/tree URL with a 40-char lowercase commit SHA",
        )
    };
    let re = compile_static_regex(cache, pattern)?;
    if !re.is_match(raw) {
        return Err(CoreError::Validation(format!(
            "{field} must be {expectation}"
        )));
    }
    Ok(raw.to_string())
}

pub fn validate_lean_source_url(field: &str, raw: &str) -> CoreResult<String> {
    validate_pinned_github_url(field, raw, false)
}

pub fn validate_evidence_url(field: &str, raw: &str) -> CoreResult<String> {
    static EVIDENCE_URL_RE: OnceLock<Result<Regex, String>> = OnceLock::new();
    validate_posted_link_base(field, raw)?;
    if has_github_path_traversal(raw)? {
        return Err(CoreError::Validation(format!(
            "{field} contains forbidden path traversal segment"
        )));
    }
    let re = compile_static_regex(
        &EVIDENCE_URL_RE,
        r"^https://github\.com/[A-Za-z0-9](?:[A-Za-z0-9-]{0,37}[A-Za-z0-9])?/[A-Za-z0-9._-]{1,100}/(?:actions/runs/[0-9]+(?:/job/[0-9]+)?|blob/[0-9a-f]{40}(?:/[^\s?#/]+)+(?:#L[0-9]+(?:-L[0-9]+)?)?)$",
    )?;
    if !re.is_match(raw) {
        return Err(CoreError::Validation(format!(
            "{field} must be a GitHub Actions run URL or pinned blob file URL"
        )));
    }
    Ok(raw.to_string())
}

pub fn validate_lean_theorem_name(raw: &str) -> CoreResult<String> {
    let len = count_utf16_units(raw);
    if len == 0 || len > 200 {
        return Err(CoreError::Validation(
            "lean theorem name must be 1..200 UTF-16 code units".into(),
        ));
    }
    for atom in raw.split('.') {
        let mut chars = atom.chars();
        let Some(first) = chars.next() else {
            return Err(CoreError::Validation(
                "lean theorem name contains an empty dot-separated segment".into(),
            ));
        };
        if !(first == '_' || first.is_alphabetic()) {
            return Err(CoreError::Validation(format!(
                "invalid start character in lean theorem segment '{atom}'"
            )));
        }
        if !chars
            .all(|c| c.is_alphabetic() || c.is_numeric() || matches!(c, '_' | '\'' | '!' | '?'))
        {
            return Err(CoreError::Validation(format!(
                "invalid character in lean theorem segment '{atom}'"
            )));
        }
    }
    Ok(raw.to_string())
}

pub fn validate_versioned_writeup(raw: &str) -> CoreResult<String> {
    static UNVERSIONED_BARE_RE: OnceLock<Result<Regex, String>> = OnceLock::new();
    static UNVERSIONED_URL_RE: OnceLock<Result<Regex, String>> = OnceLock::new();
    static UNVERSIONED_DOI_RE: OnceLock<Result<Regex, String>> = OnceLock::new();

    let trimmed = trim_js_whitespace(raw);
    if trimmed.is_empty() {
        return Err(CoreError::Validation("writeup must not be empty".into()));
    }
    let require_version_suffix =
        |spec: &ScholarlySourceSpec, bare_id: &str| -> CoreResult<String> {
            let bare_lower = bare_id.to_ascii_lowercase();
            if strip_version_suffix(&bare_lower) == bare_lower {
                return Err(CoreError::Validation(format!(
                    "{} writeup must pin an explicit version suffix (for example v2)",
                    spec.source_id
                )));
            }
            Ok(trimmed.to_string())
        };
    if let Some((spec, rest)) = find_scholarly_source_by_prefix(trimmed)
        && spec.is_persistent_locator
        && spec.has_version_suffix
    {
        let before_query = rest.trim().split(['?', '#']).next().unwrap_or("").trim();
        let bare_id = before_query.strip_suffix('/').unwrap_or(before_query);
        if bare_id.is_empty() {
            return Err(CoreError::Validation(format!(
                "{} writeup identifier must not be empty",
                spec.source_id
            )));
        }
        if spec.source_id != "arxiv" {
            if !is_valid_persistent_bare_id(bare_id) {
                return Err(CoreError::Validation(format!(
                    "{} writeup identifier is invalid",
                    spec.source_id
                )));
            }
            return require_version_suffix(spec, bare_id);
        }
    }
    if let Some((spec, bare_id)) = parse_persistent_source_abs_url(trimmed, true)
        && spec.source_id != "arxiv"
    {
        return require_version_suffix(spec, &bare_id);
    }
    let bare = compile_static_regex(
        &UNVERSIONED_BARE_RE,
        r"(?i)^(?:arxiv:)?(?:[0-9]{4}\.[0-9]{4,5}|[a-z-]+(?:\.[a-z]{2})?/[0-9]{7})$",
    )?;
    let abs_url = compile_static_regex(
        &UNVERSIONED_URL_RE,
        r"(?i)^https?://(?:www\.)?arxiv\.org/abs/(?:[0-9]{4}\.[0-9]{4,5}|[a-z-]+(?:\.[a-z]{2})?/[0-9]{7})/?$",
    )?;
    let doi = compile_static_regex(
        &UNVERSIONED_DOI_RE,
        r"(?i)^(?:https?://(?:dx\.)?doi\.org/)?10\.48550/arxiv\.(?:[0-9]{4}\.[0-9]{4,5}|[a-z-]+(?:\.[a-z]{2})?/[0-9]{7})$",
    )?;
    if bare.is_match(trimmed) || abs_url.is_match(trimmed) || doi.is_match(trimmed) {
        return Err(CoreError::Validation(
            "arXiv writeup must pin an explicit version suffix (for example v2)".into(),
        ));
    }
    Ok(trimmed.to_string())
}

pub fn validate_uuid(field: &str, raw: &str) -> CoreResult<String> {
    static UUID_RE: OnceLock<Result<Regex, String>> = OnceLock::new();
    let re = compile_static_regex(
        &UUID_RE,
        r"(?i)^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
    )?;
    if !re.is_match(raw) {
        return Err(CoreError::Usage(format!("{field} must be a valid UUID")));
    }
    Ok(raw.to_string())
}

#[must_use]
pub fn encode_uri_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(*byte as char);
        } else {
            out.push('%');
            out.push(to_upper_hex_nibble(byte >> 4));
            out.push(to_upper_hex_nibble(byte & 0x0f));
        }
    }
    out
}

fn to_upper_hex_nibble(nibble: u8) -> char {
    match nibble {
        0..=9 => (b'0' + nibble) as char,
        10..=15 => (b'A' + (nibble - 10)) as char,
        _ => '0',
    }
}

pub fn build_api_path(segments: &[&str]) -> CoreResult<String> {
    let mut path = String::from("/api/v1");
    for seg in segments {
        if seg.is_empty() || *seg == "." || *seg == ".." {
            return Err(CoreError::Validation(format!(
                "invalid API path segment '{seg}'"
            )));
        }
        path.push('/');
        path.push_str(&encode_uri_component(seg));
    }
    Ok(path)
}

pub fn encode_identifier_path(identifier: &str) -> CoreResult<String> {
    let mut parts = Vec::new();
    for seg in identifier.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(CoreError::Validation(format!(
                "invalid identifier path segment '{seg}' in '{identifier}'"
            )));
        }
        parts.push(encode_uri_component(seg));
    }
    Ok(parts.join("/"))
}

struct StrictJsonSeed {
    depth: usize,
    max_depth: usize,
}

impl<'de> DeserializeSeed<'de> for StrictJsonSeed {
    type Value = Value;

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_any(StrictJsonVisitor {
            depth: self.depth,
            max_depth: self.max_depth,
        })
    }
}

struct StrictJsonVisitor {
    depth: usize,
    max_depth: usize,
}

impl<'de> Visitor<'de> for StrictJsonVisitor {
    type Value = Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a strict JSON value without duplicate object keys")
    }

    fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
        Ok(Value::Bool(v))
    }

    fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
        Ok(Value::Number(v.into()))
    }

    fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
        Ok(Value::Number(v.into()))
    }

    fn visit_f64<E>(self, v: f64) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Number::from_f64(v)
            .map(Value::Number)
            .ok_or_else(|| de::Error::custom("non-finite JSON number"))
    }

    fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
        Ok(Value::String(v.to_string()))
    }

    fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
        Ok(Value::String(v))
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(Value::Null)
    }

    fn visit_none<E>(self) -> Result<Self::Value, E> {
        Ok(Value::Null)
    }

    fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        let next_depth = self.depth + 1;
        if next_depth > self.max_depth {
            return Err(de::Error::custom(format!(
                "JSON nesting depth exceeds maximum {}",
                self.max_depth
            )));
        }
        let mut items = Vec::new();
        while let Some(elem) = seq.next_element_seed(StrictJsonSeed {
            depth: next_depth,
            max_depth: self.max_depth,
        })? {
            items.push(elem);
        }
        Ok(Value::Array(items))
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let next_depth = self.depth + 1;
        if next_depth > self.max_depth {
            return Err(de::Error::custom(format!(
                "JSON nesting depth exceeds maximum {}",
                self.max_depth
            )));
        }
        let mut seen = HashSet::new();
        let mut entries = Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if !seen.insert(key.clone()) {
                return Err(de::Error::custom(format!("duplicate JSON key '{key}'")));
            }
            let val = map.next_value_seed(StrictJsonSeed {
                depth: next_depth,
                max_depth: self.max_depth,
            })?;
            entries.insert(key, val);
        }
        Ok(Value::Object(entries))
    }
}

pub fn parse_strict_json(raw: &str, max_depth: usize) -> CoreResult<Value> {
    let mut de = serde_json::Deserializer::from_str(raw);
    let value = StrictJsonSeed {
        depth: 0,
        max_depth,
    }
    .deserialize(&mut de)
    .map_err(|e| CoreError::Json(e.to_string()))?;
    de.end().map_err(|e| CoreError::Json(e.to_string()))?;
    Ok(value)
}

const EXCERPT_MISMATCH_WINDOW_MAX_CHARS: usize = 120;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedSpan {
    pub byte_start: usize,
    pub byte_end: usize,
    pub matched_slice: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExcerptMismatch {
    pub matched_prefix_chars: usize,
    pub unit_window: String,
}

fn is_excerpt_whitespace(ch: char) -> bool {
    ch.is_whitespace() || is_js_whitespace(ch)
}

fn normalize_with_byte_spans(raw: &str) -> (Vec<char>, Vec<(usize, usize)>) {
    let mut chars = Vec::new();
    let mut spans: Vec<(usize, usize)> = Vec::new();
    for (byte_start, ch) in raw.char_indices() {
        let byte_end = byte_start + ch.len_utf8();
        if is_excerpt_whitespace(ch) {
            if chars.last() == Some(&' ') {
                if let Some(last_span) = spans.last_mut() {
                    last_span.1 = byte_end;
                }
            } else {
                chars.push(' ');
                spans.push((byte_start, byte_end));
            }
        } else {
            chars.push(ch);
            spans.push((byte_start, byte_end));
        }
    }
    (chars, spans)
}

pub fn match_normalized_excerpt(
    unit_text: &str,
    query: &str,
) -> Result<NormalizedSpan, ExcerptMismatch> {
    let (raw_query_chars, _) = normalize_with_byte_spans(query);
    let start_trim = usize::from(raw_query_chars.first() == Some(&' '));
    let end_trim = raw_query_chars
        .len()
        .saturating_sub(usize::from(raw_query_chars.last() == Some(&' ')));
    let query_chars = if start_trim < end_trim {
        &raw_query_chars[start_trim..end_trim]
    } else {
        &[]
    };
    if query_chars.is_empty() {
        return Err(ExcerptMismatch {
            matched_prefix_chars: 0,
            unit_window: String::new(),
        });
    }

    let (unit_chars, unit_spans) = normalize_with_byte_spans(unit_text);
    let query_len = query_chars.len();
    let mut best_prefix: usize = 0;
    let mut best_diverge_idx: usize = 0;

    for start in 0..unit_chars.len() {
        let matched = unit_chars[start..]
            .iter()
            .zip(query_chars.iter())
            .take_while(|(unit_ch, query_ch)| unit_ch == query_ch)
            .count();
        if matched == query_len {
            let byte_start = unit_spans[start].0;
            let byte_end = unit_spans[start + query_len - 1].1;
            return Ok(NormalizedSpan {
                byte_start,
                byte_end,
                matched_slice: unit_text[byte_start..byte_end].to_string(),
            });
        }
        if matched > best_prefix {
            best_prefix = matched;
            best_diverge_idx = start + matched;
        }
    }

    let diverge_byte = unit_spans
        .get(best_diverge_idx)
        .map_or(unit_text.len(), |span| span.0);
    let unit_window: String = unit_text[diverge_byte..]
        .chars()
        .take(EXCERPT_MISMATCH_WINDOW_MAX_CHARS)
        .collect();
    Err(ExcerptMismatch {
        matched_prefix_chars: best_prefix,
        unit_window,
    })
}

/// Returns non-blocking encoding warnings when metadata text contains Unicode replacement
/// characters (`U+FFFD`) or common UTF-8-decoded-as-Latin-1/CP1252 mojibake sequences.
#[must_use]
pub fn detect_text_encoding_warnings(label: &str, text: &str) -> Vec<String> {
    let mut warnings = Vec::new();
    let replacement_count = text.chars().filter(|&ch| ch == '\u{fffd}').count();
    if replacement_count > 0 {
        warnings.push(format!(
            "{label} contains {replacement_count} Unicode replacement character(s) (U+FFFD); verify upstream encoding or record UTF-8 metadata via `exactory problem citation-metadata`"
        ));
    }
    let has_mojibake = text.contains("\u{00c2}\u{00a0}")
        || text.contains("\u{00c2} ")
        || text.contains("â€")
        || text
            .chars()
            .zip(text.chars().skip(1))
            .any(|(first, second)| {
                first == '\u{00c3}' && ('\u{0080}'..='\u{00bf}').contains(&second)
            });
    if has_mojibake {
        warnings.push(format!(
            "{label} contains suspected Latin-1/UTF-8 mojibake sequence (for example 'Â\\u{{00a0}}' or 'Ã…'); verify upstream encoding or record UTF-8 metadata via `exactory problem citation-metadata`"
        ));
    }
    warnings
}

/// Checks whether a `--paper` identifier matches the backend's `arxiv` or `zenodo` sources
/// (`apps/web/src/server/sources/{arxiv,zenodo}.ts`).
#[must_use]
pub fn is_supported_math_paper_identifier(raw: &str) -> bool {
    let lowered = raw.trim().to_ascii_lowercase();
    if lowered.is_empty() {
        return false;
    }
    if let Some(rest) = lowered.strip_prefix("10.5281/zenodo.") {
        return !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit());
    }
    for prefix in [
        "https://zenodo.org/records/",
        "https://www.zenodo.org/records/",
        "http://zenodo.org/records/",
        "http://www.zenodo.org/records/",
        "https://zenodo.org/record/",
        "https://www.zenodo.org/record/",
        "http://zenodo.org/record/",
        "http://www.zenodo.org/record/",
    ] {
        if let Some(rest) = lowered.strip_prefix(prefix) {
            let trimmed = rest.strip_suffix('/').unwrap_or(rest);
            return !trimmed.is_empty() && trimmed.bytes().all(|b| b.is_ascii_digit());
        }
    }
    let without_host = [
        "https://arxiv.org/abs/",
        "https://www.arxiv.org/abs/",
        "http://arxiv.org/abs/",
        "http://www.arxiv.org/abs/",
    ]
    .iter()
    .find_map(|prefix| lowered.strip_prefix(prefix))
    .unwrap_or(&lowered);
    let without_prefix = without_host
        .strip_prefix("10.48550/arxiv.")
        .or_else(|| without_host.strip_prefix("arxiv:"))
        .unwrap_or(without_host);
    let base = strip_version_suffix(without_prefix);
    is_valid_arxiv_bare_base(&base)
}

fn is_valid_arxiv_bare_base(base: &str) -> bool {
    if let Some((yymm, number)) = base.split_once('.') {
        return yymm.len() == 4
            && yymm.bytes().all(|b| b.is_ascii_digit())
            && (4..=5).contains(&number.len())
            && number.bytes().all(|b| b.is_ascii_digit());
    }
    if let Some((archive, number)) = base.split_once('/') {
        let valid_number = number.len() == 7 && number.bytes().all(|b| b.is_ascii_digit());
        if !valid_number || archive.is_empty() {
            return false;
        }
        return match archive.split_once('.') {
            Some((group, subject)) => {
                !group.is_empty()
                    && group.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
                    && subject.len() == 2
                    && subject.bytes().all(|b| b.is_ascii_lowercase())
            }
            None => archive.bytes().all(|b| b.is_ascii_lowercase() || b == b'-'),
        };
    }
    false
}

/// Collapses runs of Unicode whitespace to single ASCII spaces and trims leading/trailing space.
#[must_use]
pub fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_multiline_and_unicode_whitespace_excerpt() -> Result<(), Box<dyn std::error::Error>>
    {
        let prefix = "Intro:  ";
        let expected = "line one\r\n\t  line\u{00a0}\u{3000}two";
        let unit = format!("{prefix}{expected}  outro");
        let span = match_normalized_excerpt(&unit, " \n line   one\tline two  ")
            .map_err(|mismatch| format!("expected match, got mismatch: {mismatch:?}"))?;
        assert_eq!(span.byte_start, prefix.len());
        assert_eq!(span.byte_end, prefix.len() + expected.len());
        assert_eq!(span.matched_slice, expected);
        assert_eq!(&unit[span.byte_start..span.byte_end], expected);
        Ok(())
    }

    #[test]
    fn tracks_exact_multibyte_utf8_byte_offsets() -> Result<(), Box<dyn std::error::Error>> {
        let prefix = "前文 ";
        let expected = "α\n  café\tβ";
        let unit = format!("{prefix}{expected} 後文");
        let span = match_normalized_excerpt(&unit, "α café β")
            .map_err(|mismatch| format!("expected match, got mismatch: {mismatch:?}"))?;
        assert_eq!(span.byte_start, 7);
        assert_eq!(span.byte_end, 20);
        assert_eq!(span.matched_slice, expected);
        assert_eq!(&unit[span.byte_start..span.byte_end], expected);
        Ok(())
    }

    #[test]
    fn reports_empty_query_and_longest_prefix_mismatch_window()
    -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(
            match_normalized_excerpt("some unit text", "  \r\n\t\u{feff} "),
            Err(ExcerptMismatch {
                matched_prefix_chars: 0,
                unit_window: String::new(),
            })
        );

        let unit = "alpha beta; then alpha\n  beta gamma delta tail";
        let Err(mismatch) = match_normalized_excerpt(unit, "alpha beta gamma epsilon") else {
            return Err("expected mismatch for divergent excerpt".into());
        };
        assert_eq!(mismatch.matched_prefix_chars, 17);
        assert_eq!(mismatch.unit_window, "delta tail");

        let long_suffix = "é".repeat(150);
        let long_unit = format!("prefix {long_suffix}");
        let Err(long_mismatch) = match_normalized_excerpt(&long_unit, "prefix X") else {
            return Err("expected mismatch for long multibyte suffix".into());
        };
        assert_eq!(long_mismatch.matched_prefix_chars, 7);
        assert_eq!(long_mismatch.unit_window.chars().count(), 120);
        assert_eq!(long_mismatch.unit_window, "é".repeat(120));
        Ok(())
    }

    #[test]
    fn validates_shared_pinned_github_urls() -> Result<(), Box<dyn std::error::Error>> {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let root_tree = format!("https://github.com/org/repo/tree/{sha}");
        let anchored_blob = format!("https://github.com/org/repo/blob/{sha}/Main.lean#L1-L5");
        assert_eq!(validate_lean_source_url("lean-url", &root_tree)?, root_tree);
        assert_eq!(
            validate_lean_source_url("lean-url", &anchored_blob)?,
            anchored_blob
        );
        assert!(validate_pinned_github_url("proof-github-link url", &root_tree, true).is_err());
        assert_eq!(
            validate_pinned_github_url("proof-github-link url", &anchored_blob, true)?,
            anchored_blob
        );
        for rejected in [
            format!("https://github.com/org/repo/blob/{sha}/a%5cb.lean"),
            format!("https://github.com/org/repo/blob/{sha}/a%5Cb.lean"),
            format!("https://github.com/org/repo/blob/{sha}/a%00b.lean"),
            format!("https://github.com/org/repo/blob/{sha}/Main.lean?plain=1"),
            format!("https://github.com/org/repo/blob/{sha}/Main.lean#readme"),
            format!("https://github.com/-org/repo/blob/{sha}/Main.lean"),
            format!("https://github.com/org/bad$repo/blob/{sha}/Main.lean"),
        ] {
            assert!(
                validate_lean_source_url("lean-url", &rejected).is_err(),
                "expected lean url rejection for {rejected}"
            );
            assert!(
                validate_pinned_github_url("proof-github-link url", &rejected, true).is_err(),
                "expected proof url rejection for {rejected}"
            );
        }
        Ok(())
    }

    #[test]
    fn normalizes_hexagon_identifiers_and_urls_disjoint_from_arxiv()
    -> Result<(), Box<dyn std::error::Error>> {
        let canonical = "hexagon:2612.01095v1";
        let canonical_url = "https://hexagonmath.org/abs/2612.01095v1";
        for input in [
            "hexagon:2612.01095v1",
            "HEXAGON:2612.01095V1",
            "https://hexagonmath.org/abs/2612.01095v1",
            "http://hexagonmath.org/abs/2612.01095v1",
            "https://www.hexagonmath.org/abs/2612.01095v1/",
            "https://hexagonmath.org/2612.01095v1",
            "http://hexagonmath.org/2612.01095v1",
        ] {
            assert_eq!(
                normalize_paper_identifier(input),
                canonical,
                "input={input}"
            );
            assert_eq!(
                normalize_citation_locator("citation.locator", input)?,
                canonical_url,
                "input={input}"
            );
        }

        assert_eq!(
            normalize_paper_identifier("arxiv:2612.01095v1"),
            "arxiv:2612.01095v1"
        );
        assert_eq!(
            normalize_paper_identifier("arXiv:2301.00001"),
            "arXiv:2301.00001"
        );
        assert_eq!(
            normalize_paper_identifier("https://arxiv.org/abs/2612.01095v1"),
            "https://arxiv.org/abs/2612.01095v1"
        );
        assert_ne!(normalize_paper_identifier("2612.01095v1"), canonical);
        assert_eq!(
            normalize_citation_locator("citation.locator", "arXiv:2612.01095v1")?,
            "arXiv:2612.01095v1"
        );
        for rejected_locator in [
            "hexagon:",
            "hexagon:arxiv:2612.01095v1",
            "hexagon:https://example.org/2612.01095v1",
        ] {
            assert!(
                normalize_citation_locator("citation.locator", rejected_locator).is_err(),
                "expected rejection for {rejected_locator}"
            );
        }
        assert_eq!(
            normalize_paper_identifier("hexagon:arxiv:2612.01095v1"),
            "hexagon:arxiv:2612.01095v1"
        );

        assert_eq!(validate_versioned_writeup(canonical)?, canonical);
        assert_eq!(validate_versioned_writeup(canonical_url)?, canonical_url);
        assert_eq!(
            validate_versioned_writeup("https://hexagonmath.org/2612.01095v1")?,
            "https://hexagonmath.org/2612.01095v1"
        );
        let unversioned_err = match validate_versioned_writeup("hexagon:2612.01095") {
            Ok(val) => return Err(format!("expected version error, got {val}").into()),
            Err(err) => err.to_string(),
        };
        assert!(!unversioned_err.to_ascii_lowercase().contains("arxiv"));
        for rejected_writeup in [
            "hexagon:",
            "hexagon:   ",
            "hexagon:2612.01095?x=1",
            "https://hexagonmath.org/abs/2612.01095",
            "https://hexagonmath.org/abs/2612.01095?ref=atom",
            "https://hexagonmath.org/2612.01095",
        ] {
            assert!(
                validate_versioned_writeup(rejected_writeup).is_err(),
                "expected writeup rejection for {rejected_writeup}"
            );
        }
        Ok(())
    }
}
