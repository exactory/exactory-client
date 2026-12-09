use std::collections::HashSet;
use std::fmt;
use std::sync::OnceLock;

use regex::Regex;
use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Number, Value};
use url::Url;

use crate::error::{CoreError, CoreResult};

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

#[must_use]
pub fn normalize_paper_identifier(raw: &str) -> String {
    static BARE_ARXIV_RE: OnceLock<Result<Regex, String>> = OnceLock::new();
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
        let locator = validate_plain_text_bounds(
            &format!("citations[{idx}].locator"),
            locator_raw,
            0,
            500,
            true,
        )?;
        validate_citation_locator(&format!("citations[{idx}].locator"), &locator)?;
        entries.push(CitationEntry { citation, locator });
    }
    Ok(entries)
}

fn validate_citation_locator(field: &str, locator: &str) -> CoreResult<()> {
    static DOI_RE: OnceLock<Result<Regex, String>> = OnceLock::new();
    static ARXIV_RE: OnceLock<Result<Regex, String>> = OnceLock::new();

    if locator.is_empty() {
        return Err(CoreError::Validation(format!(
            "{field} must be a DOI, arXiv identifier, or https:// URL"
        )));
    }
    let has_js_ws = locator.chars().any(is_js_whitespace);
    let doi_re = compile_static_regex(&DOI_RE, r"^10\.[0-9]{4,9}/.+$")?;
    if !has_js_ws && doi_re.is_match(locator) {
        return Ok(());
    }
    let arxiv_re = compile_static_regex(
        &ARXIV_RE,
        r"(?i)^(?:arxiv:)?(?:[0-9]{4}\.[0-9]{4,5}|[a-z-]+(?:\.[a-z]{2})?/[0-9]{7})(?:v[0-9]+)?$",
    )?;
    if arxiv_re.is_match(locator) {
        return Ok(());
    }
    if locator.starts_with("https://")
        && let Ok(parsed) = Url::parse(locator)
        && parsed.scheme() == "https"
        && parsed.host_str().is_some_and(|h| !h.is_empty())
        && parsed.port() != Some(0)
        && !locator.starts_with("https:///")
    {
        return Ok(());
    }
    Err(CoreError::Validation(format!(
        "{field} must be a valid DOI, arXiv identifier, or https:// URL"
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

fn is_format_char(ch: char) -> bool {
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
        r"(?:/(?:\.|%2[eE]){1,2}(?:[/?#\\]|$)|%2[fF]|\\)",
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

pub fn validate_lean_source_url(field: &str, raw: &str) -> CoreResult<String> {
    static LEAN_URL_RE: OnceLock<Result<Regex, String>> = OnceLock::new();
    validate_posted_link_base(field, raw)?;
    if has_github_path_traversal(raw)? {
        return Err(CoreError::Validation(format!(
            "{field} contains forbidden path traversal segment"
        )));
    }
    let re = compile_static_regex(
        &LEAN_URL_RE,
        r"^https://github\.com/[A-Za-z0-9](?:[A-Za-z0-9-]{0,37}[A-Za-z0-9])?/[A-Za-z0-9._-]{1,100}/(?:blob|tree)/[0-9a-f]{40}(?:/[^\s?#/]+)*(?:#L[0-9]+(?:-L[0-9]+)?)?$",
    )?;
    if !re.is_match(raw) {
        return Err(CoreError::Validation(format!(
            "{field} must be a pinned GitHub blob/tree URL with a 40-char lowercase commit SHA"
        )));
    }
    Ok(raw.to_string())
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
