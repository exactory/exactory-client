use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use chrono::Utc;
use regex::Regex;
use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderMap, HeaderValue};
use reqwest::{Client, Method};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use unicode_normalization::UnicodeNormalization;
use url::Url;

use crate::CLI_VERSION_STR;
use crate::error::{CoreError, CoreResult};
use crate::fs_atomic::{compute_sha256_hex, read_regular_file, write_atomic_bytes};
use crate::http_guard::{build_no_redirect_client, send_same_origin_request};
use crate::sources::{
    ScholarlySourceSpec, build_atom_id_query_url, extract_source_url_bare_id,
    find_scholarly_source, find_scholarly_source_by_prefix, matches_atom_entry_id, parse_atom_feed,
    require_scholarly_source, strip_ascii_prefix_ignore_case, strip_version_suffix,
};
use crate::validation::{DEFAULT_JSON_MAX_DEPTH, encode_uri_component, parse_strict_json};

const CHECK_HTTP_TIMEOUT_SECS: u64 = 30;
const MAX_HTTP_RETRIES_COUNT: usize = 3;
const MAX_RETRY_WAIT_SECS: f64 = 8.0;
const TITLE_MATCH_THRESHOLD: f64 = 0.97;
const AUTHOR_MATCH_THRESHOLD: f64 = 0.93;
const CACHE_SCHEMA_VERSION: u32 = 3;
const REPORT_SCHEMA_VERSION: u32 = 2;
const STOP_WORDS: &[&str] = &[
    "a", "an", "the", "of", "on", "in", "to", "for", "and", "or", "with", "by", "from", "at", "as",
    "into", "about", "over", "under", "toward", "towards", "via",
];
const VALID_STATUSES: &[&str] = &[
    "verified",
    "not_found",
    "unresolved",
    "title_mismatch",
    "author_mismatch",
    "year_mismatch",
    "incomplete",
    "no_query",
    "network_error",
    "search_incomplete",
];
const ARXIV_SOURCE_ID: &str = "arxiv";
const ARXIV_ID_PREFIX: &str = "arxiv:";
const HEXAGON_SOURCE_ID: &str = "hexagon";
const HEXAGON_ID_PREFIX: &str = "hexagon:";
const URL_SCHEME_PREFIX: &str = "url:";
const TRAILING_LOCATOR_CHARS: &[char] = &['/', '.', ',', ';', ')'];
const HEXAGON_LOCATOR_FIELDS: &[&str] = &["eprint", "url", "howpublished", "note", "doi"];
const ENTRY_SEARCH_FIELDS: &[&str] = &["eprint", "url", "doi", "journal", "note", "howpublished"];
const ACCEPTED_REFS_JSON_KEYS: &[&str] = &[
    "arxivId",
    "hexagonId",
    "doi",
    "title",
    "pmid",
    "year",
    "authors",
];

#[derive(Debug, Clone)]
pub struct RegistryEndpoints {
    pub crossref_base: String,
    pub datacite_base: String,
    pub arxiv_base: String,
    pub hexagon_base: String,
    pub openalex_base: String,
    pub pubmed_base: String,
    pub contact_email: Option<String>,
    pub crossref_api_key: Option<String>,
    pub openalex_api_key: Option<String>,
    pub default_pace_ms: u64,
    pub arxiv_pace_ms: u64,
}

impl Default for RegistryEndpoints {
    fn default() -> Self {
        Self {
            crossref_base: "https://api.crossref.org".into(),
            datacite_base: "https://api.datacite.org".into(),
            arxiv_base: "https://export.arxiv.org".into(),
            hexagon_base: "https://hexagonmath.org".into(),
            openalex_base: "https://api.openalex.org".into(),
            pubmed_base: "https://eutils.ncbi.nlm.nih.gov".into(),
            contact_email: None,
            crossref_api_key: None,
            openalex_api_key: None,
            default_pace_ms: 600,
            arxiv_pace_ms: 3000,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BibEntry {
    pub entry_type: String,
    pub key: String,
    pub fields: BTreeMap<String, String>,
    pub structured_authors: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SearchCoverage {
    pub provider: String,
    pub pages: usize,
    pub inspected_count: usize,
    pub reported_total: Option<u64>,
    pub omitted_count: Option<u64>,
    pub complete: bool,
    pub next_cursor: Option<String>,
    pub termination_reason: String,
    pub continuation: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CitationEntryReport {
    pub key: String,
    pub doi: String,
    pub arxiv_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub record_id: String,
    pub title: String,
    pub status: String,
    pub detail: String,
    #[serde(default)]
    pub searches: Vec<SearchCoverage>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct CitationCounts {
    pub verified: usize,
    pub blocking: usize,
    pub warning: usize,
    pub incomplete: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PriorArtFinding {
    pub file: String,
    pub line: usize,
    pub sentence: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct ManuscriptReport {
    pub main: Option<String>,
    pub tex_sha256: BTreeMap<String, String>,
    pub uncited_keys: Vec<String>,
    pub prior_art_without_citation: Vec<PriorArtFinding>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CitationReport {
    pub version: u32,
    pub bib_sha256: String,
    pub checked_at: String,
    pub entries: Vec<CitationEntryReport>,
    pub counts: CitationCounts,
    pub incomplete_keys: Vec<String>,
    pub lookup_complete: bool,
    pub all_verified: bool,
    pub nothing_verified: bool,
    pub blocking: usize,
    pub ok: bool,
    pub manuscript: ManuscriptReport,
}

#[derive(Debug, Clone)]
pub enum LookupSource {
    Bib {
        path: PathBuf,
        main_rel: Option<String>,
    },
    RefsJson {
        path: PathBuf,
    },
}

#[derive(Debug, Clone)]
pub struct LookupOptions {
    pub source: LookupSource,
    pub out_path: PathBuf,
    pub cache_path: Option<PathBuf>,
    pub search_pages: usize,
    pub endpoints: RegistryEndpoints,
}

#[derive(Debug, Clone)]
pub enum AddTarget {
    Doi(String),
    Arxiv { id: String, keep_preprint: bool },
}

#[derive(Debug, Clone)]
pub struct AddOptions {
    pub target: AddTarget,
    pub bib_path: PathBuf,
    pub search_pages: usize,
    pub endpoints: RegistryEndpoints,
}

#[derive(Debug, Clone)]
pub struct AddCitationOutcome {
    pub key: String,
    pub bibtex: String,
    pub notice: Option<String>,
    pub searches: Vec<SearchCoverage>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GatePassSummary {
    pub warnings: usize,
    pub all_verified: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RegistryRecord {
    source: String,
    #[serde(default)]
    registry_title: String,
    #[serde(default)]
    titles: Vec<String>,
    #[serde(default)]
    authors: Vec<String>,
    year: Option<i32>,
    #[serde(default)]
    doi: String,
    #[serde(default)]
    arxiv_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    record_id: String,
    #[serde(default)]
    published_doi: String,
    #[serde(default)]
    work_type: String,
    #[serde(default)]
    venue: String,
    #[serde(default)]
    volume: String,
    #[serde(default)]
    issue: String,
    #[serde(default)]
    pages: String,
    #[serde(default)]
    publisher: String,
    #[serde(default)]
    primary_class: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CitationCache {
    version: u32,
    records: BTreeMap<String, RegistryRecord>,
}

fn compile_regex(cell: &'static OnceLock<Option<Regex>>, pat: &str) -> Option<&'static Regex> {
    cell.get_or_init(|| Regex::new(pat).ok()).as_ref()
}

#[must_use]
pub fn parse_bibtex(raw: &str) -> Vec<BibEntry> {
    let mut entries = Vec::new();
    let chars: Vec<char> = raw.chars().collect();
    let len = chars.len();
    let mut i = 0;

    while i < len {
        if chars[i] != '@' {
            i += 1;
            continue;
        }
        i += 1;
        while i < len && chars[i].is_whitespace() {
            i += 1;
        }
        let type_start = i;
        while i < len && (chars[i].is_ascii_alphanumeric() || chars[i] == '_' || chars[i] == '-') {
            i += 1;
        }
        let entry_type: String = chars[type_start..i]
            .iter()
            .collect::<String>()
            .to_ascii_lowercase();
        while i < len && chars[i].is_whitespace() {
            i += 1;
        }
        if i >= len || (chars[i] != '{' && chars[i] != '(') {
            continue;
        }
        let open_delim = chars[i];
        let close_delim = if open_delim == '{' { '}' } else { ')' };
        i += 1;
        let body_start = i;
        let mut depth: usize = 1;
        let mut in_quotes = false;
        while i < len && depth > 0 {
            let c = chars[i];
            if c == '\\' && i + 1 < len {
                i += 2;
                continue;
            }
            if c == '"' && depth == 1 {
                in_quotes = !in_quotes;
            } else if !in_quotes {
                if c == '{' || (open_delim == '(' && c == '(') {
                    depth += 1;
                } else if (c == '}' || (open_delim == '(' && c == ')'))
                    && (c == close_delim || depth > 1)
                {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        break;
                    }
                }
            }
            i += 1;
        }
        if depth != 0 {
            break;
        }
        let body: String = chars[body_start..i].iter().collect();
        i += 1;

        if matches!(entry_type.as_str(), "comment" | "string" | "preamble" | "") {
            continue;
        }
        let Some((key_raw, fields_raw)) = body.split_once(',') else {
            continue;
        };
        let key = key_raw.trim().to_string();
        let fields = parse_bibtex_fields(fields_raw);
        entries.push(BibEntry {
            entry_type,
            key,
            fields,
            structured_authors: None,
        });
    }
    entries
}

fn parse_bibtex_fields(raw: &str) -> BTreeMap<String, String> {
    let mut fields = BTreeMap::new();
    let chars: Vec<char> = raw.chars().collect();
    let len = chars.len();
    let mut i = 0;

    while i < len {
        while i < len && (chars[i].is_whitespace() || chars[i] == ',') {
            i += 1;
        }
        if i >= len {
            break;
        }
        let name_start = i;
        while i < len && (chars[i].is_ascii_alphanumeric() || matches!(chars[i], '_' | '-' | ':')) {
            i += 1;
        }
        let field_name: String = chars[name_start..i]
            .iter()
            .collect::<String>()
            .to_ascii_lowercase();
        while i < len && chars[i].is_whitespace() {
            i += 1;
        }
        if i >= len || chars[i] != '=' {
            while i < len && chars[i] != ',' {
                i += 1;
            }
            continue;
        }
        i += 1;
        while i < len && chars[i].is_whitespace() {
            i += 1;
        }
        if i >= len {
            break;
        }

        let value_raw = if chars[i] == '{' {
            i += 1;
            let start = i;
            let mut depth = 1usize;
            while i < len && depth > 0 {
                if chars[i] == '{' {
                    depth += 1;
                } else if chars[i] == '}' {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                i += 1;
            }
            let s: String = chars[start..i].iter().collect();
            if i < len {
                i += 1;
            }
            s
        } else if chars[i] == '"' {
            i += 1;
            let start = i;
            let mut brace_depth = 0usize;
            while i < len {
                if chars[i] == '{' {
                    brace_depth += 1;
                } else if chars[i] == '}' && brace_depth > 0 {
                    brace_depth -= 1;
                } else if chars[i] == '"' && brace_depth == 0 {
                    break;
                }
                i += 1;
            }
            let s: String = chars[start..i].iter().collect();
            if i < len {
                i += 1;
            }
            s
        } else {
            let start = i;
            while i < len && chars[i] != ',' {
                i += 1;
            }
            chars[start..i]
                .iter()
                .collect::<String>()
                .trim()
                .to_string()
        };

        if !field_name.is_empty() {
            let stored = if field_name == "title" {
                value_raw.trim().to_string()
            } else {
                value_raw
                    .replace(['{', '}'], "")
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            fields.insert(field_name, stored);
        }
    }
    fields
}

#[must_use]
pub fn clean_doi(raw: &str) -> String {
    static PREFIX_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let trimmed = raw.trim();
    let stripped = compile_regex(&PREFIX_RE, r"(?i)^https?://(?:dx\.)?doi\.org/").map_or_else(
        || trimmed.to_string(),
        |re| re.replace(trimmed, "").to_string(),
    );
    stripped.trim().trim_end_matches('.').to_string()
}

#[must_use]
pub fn extract_entry_doi(entry: &BibEntry) -> String {
    static DOI_FIND_RE: OnceLock<Option<Regex>> = OnceLock::new();
    if let Some(raw) = entry.fields.get("doi") {
        let cleaned = clean_doi(raw);
        if !cleaned.is_empty() {
            return cleaned;
        }
    }
    let Some(re) = compile_regex(&DOI_FIND_RE, r#"10\.[0-9]{4,9}/[^\s{}"]+"#) else {
        return String::new();
    };
    for key in ["url", "eprint", "note"] {
        if let Some(val) = entry.fields.get(key)
            && let Some(m) = re.find(val)
        {
            return clean_doi(m.as_str());
        }
    }
    String::new()
}

fn read_entry_archive_prefix(entry: &BibEntry) -> &str {
    entry
        .fields
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case("archiveprefix"))
        .map(|(_, value)| value.trim())
        .unwrap_or("")
}

fn strip_ascii_prefix_repeated<'a>(raw: &'a str, prefix: &str) -> &'a str {
    let mut current = raw.trim();
    while let Some(rest) = strip_ascii_prefix_ignore_case(current, prefix) {
        current = rest.trim_start();
    }
    current.trim()
}

fn starts_with_hexagon_prefix(raw: &str) -> bool {
    strip_ascii_prefix_ignore_case(raw.trim(), HEXAGON_ID_PREFIX).is_some()
}

fn normalize_bare_hexagon_id(raw: &str) -> Option<String> {
    let bare = strip_ascii_prefix_repeated(raw, HEXAGON_ID_PREFIX)
        .trim_end_matches(TRAILING_LOCATOR_CHARS)
        .trim();
    if bare.is_empty()
        || bare.contains("://")
        || strip_ascii_prefix_ignore_case(bare, URL_SCHEME_PREFIX).is_some()
        || find_scholarly_source_by_prefix(bare).is_some()
    {
        return None;
    }
    Some(bare.to_string())
}

fn extract_hexagon_id_from_url(raw: &str) -> Option<String> {
    static HTTP_URL_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let hex_spec = find_scholarly_source(HEXAGON_SOURCE_ID)?;
    let re = compile_regex(&HTTP_URL_RE, r#"(?i)https?://[^\s{}"<>\]\[]+"#)?;
    for matched in re.find_iter(raw) {
        let candidate = matched.as_str().trim_end_matches(TRAILING_LOCATOR_CHARS);
        if let Some(bare) = extract_source_url_bare_id(candidate, hex_spec, true, true)
            && let Some(cleaned) = normalize_bare_hexagon_id(&bare)
        {
            return Some(cleaned);
        }
    }
    None
}

fn extract_hexagon_id_from_text(raw: &str) -> Option<String> {
    static HEXAGON_PREFIX_RE: OnceLock<Option<Regex>> = OnceLock::new();
    if let Some(from_url) = extract_hexagon_id_from_url(raw) {
        return Some(from_url);
    }
    let re = compile_regex(
        &HEXAGON_PREFIX_RE,
        r#"(?i)\b(?:hexagon:\s*)+([^\s,;){\]}"]+)"#,
    )?;
    for captures in re.captures_iter(raw) {
        if let Some(matched) = captures.get(1)
            && let Some(cleaned) = normalize_bare_hexagon_id(matched.as_str())
        {
            return Some(cleaned);
        }
    }
    None
}

fn contains_hexagon_locator(raw: &str) -> bool {
    static HEXAGON_HOST_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let has_hexagon_host = compile_regex(
        &HEXAGON_HOST_RE,
        r"(?i)(?:^|[^a-z0-9-])(?:www\.)?hexagonmath\.org(?:/|$|[^a-z0-9-])",
    )
    .is_some_and(|re| re.is_match(raw));
    has_hexagon_host
        || starts_with_hexagon_prefix(raw)
        || extract_hexagon_id_from_text(raw).is_some()
}

#[must_use]
pub fn extract_entry_hexagon_id(entry: &BibEntry) -> String {
    let archive_prefix = read_entry_archive_prefix(entry);
    let is_explicit_hexagon = archive_prefix.eq_ignore_ascii_case(HEXAGON_SOURCE_ID);
    if !archive_prefix.is_empty() && !is_explicit_hexagon {
        return String::new();
    }
    let eprint = entry
        .fields
        .get("eprint")
        .map(String::as_str)
        .unwrap_or("")
        .trim()
        .trim_end_matches(TRAILING_LOCATOR_CHARS)
        .trim();
    if !eprint.is_empty() && (is_explicit_hexagon || starts_with_hexagon_prefix(eprint)) {
        if let Some(from_url) = extract_hexagon_id_from_url(eprint) {
            return from_url;
        }
        return normalize_bare_hexagon_id(eprint).unwrap_or_default();
    }
    for key in ["eprint", "url", "journal", "note", "howpublished"] {
        if let Some(val) = entry.fields.get(key)
            && let Some(found) = extract_hexagon_id_from_text(val)
        {
            return found;
        }
    }
    String::new()
}

#[must_use]
pub fn extract_entry_arxiv_id(entry: &BibEntry) -> String {
    static NEW_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static OLD_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let archive_prefix = read_entry_archive_prefix(entry);
    let is_explicit_arxiv = archive_prefix.eq_ignore_ascii_case(ARXIV_SOURCE_ID);
    if !archive_prefix.is_empty() && !is_explicit_arxiv {
        return String::new();
    }
    if !is_explicit_arxiv
        && (!extract_entry_hexagon_id(entry).is_empty()
            || HEXAGON_LOCATOR_FIELDS.iter().any(|key| {
                entry
                    .fields
                    .get(*key)
                    .is_some_and(|v| contains_hexagon_locator(v))
            }))
    {
        return String::new();
    }
    let raw_eprint = entry
        .fields
        .get("eprint")
        .map(String::as_str)
        .unwrap_or("")
        .trim();
    let eprint = strip_ascii_prefix_repeated(raw_eprint, ARXIV_ID_PREFIX);

    if is_explicit_arxiv
        && !raw_eprint.is_empty()
        && !contains_hexagon_locator(raw_eprint)
        && !eprint.is_empty()
    {
        return eprint.to_string();
    }
    let new_re = compile_regex(&NEW_RE, r"\b([0-9]{4}\.[0-9]{4,5}(?:v[0-9]+)?)\b");
    let old_re = compile_regex(
        &OLD_RE,
        r"\b([a-z-]+(?:\.[A-Z]{2})?/[0-9]{7}(?:v[0-9]+)?)\b",
    );
    let mentions_arxiv = is_explicit_arxiv
        || ENTRY_SEARCH_FIELDS.iter().any(|k| {
            entry.fields.get(*k).is_some_and(|v| {
                !contains_hexagon_locator(v) && v.to_ascii_lowercase().contains("arxiv")
            })
        });
    if mentions_arxiv {
        for key in ENTRY_SEARCH_FIELDS {
            if let Some(val) = entry.fields.get(*key)
                && !contains_hexagon_locator(val)
            {
                if let Some(m) = new_re.and_then(|r| r.find(val)) {
                    return strip_ascii_prefix_repeated(m.as_str(), ARXIV_ID_PREFIX).to_string();
                }
                if let Some(m) = old_re.and_then(|r| r.find(val)) {
                    return strip_ascii_prefix_repeated(m.as_str(), ARXIV_ID_PREFIX).to_string();
                }
            }
        }
    }
    if !eprint.is_empty()
        && !contains_hexagon_locator(raw_eprint)
        && (new_re.is_some_and(|r| r.find(eprint).is_some_and(|m| m.as_str() == eprint))
            || old_re.is_some_and(|r| r.find(eprint).is_some_and(|m| m.as_str() == eprint)))
    {
        return eprint.to_string();
    }
    String::new()
}

fn strip_html_tags(raw: &str) -> String {
    static TAG_RE: OnceLock<Option<Regex>> = OnceLock::new();
    compile_regex(&TAG_RE, r"<[^>]+>").map_or_else(
        || raw.to_string(),
        |re| re.replace_all(raw, " ").to_string(),
    )
}

#[must_use]
pub(crate) fn clean_markup_title(raw: &str) -> String {
    let mut stripped = String::with_capacity(raw.len());
    let mut math_depth: usize = 0;
    let mut rest = raw;
    while let Some(lt_idx) = rest.find('<') {
        stripped.push_str(&rest[..lt_idx]);
        let after_lt = &rest[lt_idx + 1..];
        let Some(gt_idx) = after_lt.find('>') else {
            stripped.push('<');
            rest = after_lt;
            continue;
        };
        let tag_inner = &after_lt[..gt_idx];
        let starts_like_tag = tag_inner
            .as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_alphabetic() || matches!(b, b'/' | b'!' | b'?'));
        if !starts_like_tag {
            stripped.push('<');
            rest = after_lt;
            continue;
        }
        let trimmed_tag = tag_inner.trim();
        let is_self_closing = trimmed_tag.ends_with('/');
        let (is_closing, after_slash) = trimmed_tag
            .strip_prefix('/')
            .map_or((false, trimmed_tag), |tail| (true, tail.trim_start()));
        let tag_name = after_slash
            .split(|ch: char| ch.is_ascii_whitespace() || ch == '/')
            .next()
            .unwrap_or("");
        if tag_name.eq_ignore_ascii_case("math") || tag_name.eq_ignore_ascii_case("mml:math") {
            if is_closing {
                math_depth = math_depth.saturating_sub(1);
            } else if !is_self_closing {
                math_depth = math_depth.saturating_add(1);
            }
            stripped.push(' ');
        } else if math_depth == 0 {
            stripped.push(' ');
        }
        rest = &after_lt[gt_idx + 1..];
    }
    stripped.push_str(rest);

    let mut decoded = String::with_capacity(stripped.len());
    let mut entity_rest = stripped.as_str();
    while let Some(amp_idx) = entity_rest.find('&') {
        decoded.push_str(&entity_rest[..amp_idx]);
        let after_amp = &entity_rest[amp_idx + 1..];
        if let Some(semi_idx) = after_amp.find(';') {
            let entity = &after_amp[..semi_idx];
            let replacement = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ => entity.strip_prefix('#').and_then(|num| {
                    let code = num
                        .strip_prefix('x')
                        .or_else(|| num.strip_prefix('X'))
                        .map_or_else(
                            || num.parse::<u32>().ok(),
                            |hex| u32::from_str_radix(hex, 16).ok(),
                        )?;
                    char::from_u32(code)
                }),
            };
            if let Some(ch) = replacement {
                decoded.push(ch);
                entity_rest = &after_amp[semi_idx + 1..];
                continue;
            }
        }
        decoded.push('&');
        entity_rest = after_amp;
    }
    decoded.push_str(entity_rest);
    decoded.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[must_use]
pub(crate) fn extract_crossref_authors(msg: &Value) -> Vec<String> {
    let Some(arr) = msg.get("author").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut personal = Vec::new();
    let mut named = Vec::new();
    for entry in arr {
        let given = entry
            .get("given")
            .and_then(Value::as_str)
            .map_or("", str::trim);
        let family = entry
            .get("family")
            .and_then(Value::as_str)
            .map_or("", str::trim);
        if !given.is_empty() || !family.is_empty() {
            personal.push(format!("{given} {family}").trim().to_string());
        } else if let Some(name) = entry
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            named.push(name.to_string());
        }
    }
    if personal.is_empty() { named } else { personal }
}

fn transliterate_special_chars(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            'ß' => out.push_str("ss"),
            'æ' | 'Æ' => out.push_str("ae"),
            'œ' | 'Œ' => out.push_str("oe"),
            'ø' | 'Ø' => out.push('o'),
            'ł' | 'Ł' => out.push('l'),
            'đ' | 'Đ' | 'ð' | 'Ð' => out.push('d'),
            'þ' | 'Þ' => out.push_str("th"),
            'α' | 'Α' => out.push_str(" alpha "),
            'β' | 'Β' => out.push_str(" beta "),
            'γ' | 'Γ' => out.push_str(" gamma "),
            'δ' | 'Δ' => out.push_str(" delta "),
            'ε' | 'ϵ' | 'Ε' => out.push_str(" epsilon "),
            'ζ' | 'Ζ' => out.push_str(" zeta "),
            'η' | 'Η' => out.push_str(" eta "),
            'θ' | 'ϑ' | 'Θ' => out.push_str(" theta "),
            'κ' | 'Κ' => out.push_str(" kappa "),
            'λ' | 'Λ' => out.push_str(" lambda "),
            'μ' | 'Μ' => out.push_str(" mu "),
            'ν' | 'Ν' => out.push_str(" nu "),
            'ξ' | 'Ξ' => out.push_str(" xi "),
            'π' | 'Π' => out.push_str(" pi "),
            'ρ' | 'ϱ' | 'Ρ' => out.push_str(" rho "),
            'σ' | 'ς' | 'Σ' => out.push_str(" sigma "),
            'τ' | 'Τ' => out.push_str(" tau "),
            'φ' | 'ϕ' | 'Φ' => out.push_str(" phi "),
            'χ' | 'Χ' => out.push_str(" chi "),
            'ψ' | 'Ψ' => out.push_str(" psi "),
            'ω' | 'Ω' => out.push_str(" omega "),
            other => out.push(other),
        }
    }
    out
}

#[must_use]
pub fn normalize_title_for_match(raw: &str) -> String {
    static ACCENT_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static TEX_CMD_RE: OnceLock<Option<Regex>> = OnceLock::new();

    let mut text = strip_html_tags(raw);
    for (pat, rep) in [
        (r"\varepsilon", " epsilon "),
        (r"\varphi", " phi "),
        (r"\vartheta", " theta "),
        (r"\varrho", " rho "),
        (r"\varsigma", " sigma "),
        (r"\varkappa", " kappa "),
    ] {
        text = text.replace(pat, rep);
    }
    if let Some(re) = compile_regex(&ACCENT_RE, r#"\\['`"^~=.uvHcdb]\{?([A-Za-z])\}?"#) {
        text = re.replace_all(&text, "$1").to_string();
    }
    if let Some(re) = compile_regex(&TEX_CMD_RE, r"\\([A-Za-z]+)") {
        text = re.replace_all(&text, " $1 ").to_string();
    }
    text = transliterate_special_chars(&text);

    let mut folded = String::with_capacity(text.len());
    let mut prev_space = true;
    for ch in text.nfkd() {
        if ch.is_ascii_alphanumeric() {
            folded.push(ch.to_ascii_lowercase());
            prev_space = false;
        } else if !prev_space {
            folded.push(' ');
            prev_space = true;
        }
    }
    folded.trim().to_string()
}

#[must_use]
pub fn compute_sequence_ratio(left: &str, right: &str) -> f64 {
    let a: Vec<char> = left.chars().collect();
    let b: Vec<char> = right.chars().collect();
    let total = a.len() + b.len();
    if total == 0 {
        return 1.0;
    }
    let mut stack = vec![(0usize, a.len(), 0usize, b.len())];
    let mut matched = 0usize;

    while let Some((alo, ahi, blo, bhi)) = stack.pop() {
        let (bi, bj, size) = find_longest_match(&a, &b, alo, ahi, blo, bhi);
        if size > 0 {
            matched += size;
            if alo < bi && blo < bj {
                stack.push((alo, bi, blo, bj));
            }
            if bi + size < ahi && bj + size < bhi {
                stack.push((bi + size, ahi, bj + size, bhi));
            }
        }
    }
    (2.0 * matched as f64) / (total as f64)
}

fn find_longest_match(
    a: &[char],
    b: &[char],
    alo: usize,
    ahi: usize,
    blo: usize,
    bhi: usize,
) -> (usize, usize, usize) {
    let blen = bhi.saturating_sub(blo);
    if alo >= ahi || blen == 0 {
        return (alo, blo, 0);
    }
    let mut prev = vec![0usize; blen + 1];
    let mut curr = vec![0usize; blen + 1];
    let mut best_i = alo;
    let mut best_j = blo;
    let mut best_size = 0usize;

    for (offset_i, &ch_a) in a[alo..ahi].iter().enumerate() {
        let i = alo + offset_i;
        curr.fill(0);
        for (j, &ch_b) in b[blo..bhi].iter().enumerate() {
            if ch_a == ch_b {
                let len = prev[j] + 1;
                curr[j + 1] = len;
                if len > best_size {
                    best_size = len;
                    best_i = i + 1 - len;
                    best_j = blo + j + 1 - len;
                }
            }
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    (best_i, best_j, best_size)
}

fn parse_entry_authors(entry: &BibEntry) -> (Vec<String>, bool) {
    static AND_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let raw_list: Vec<String> = if let Some(ref structured) = entry.structured_authors {
        structured.clone()
    } else if let Some(author_str) = entry.fields.get("author") {
        match compile_regex(&AND_RE, r"(?i)\s+and\s+") {
            Some(re) => re
                .split(author_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
            None => vec![author_str.trim().to_string()],
        }
    } else {
        return (Vec::new(), false);
    };

    let mut is_truncated = false;
    let mut normalized = Vec::new();
    for raw in raw_list {
        let lower = raw.trim().to_ascii_lowercase();
        if matches!(lower.as_str(), "others" | "et al" | "et al.") {
            is_truncated = true;
            continue;
        }
        if let Some((last, first)) = raw.split_once(',') {
            normalized.push(
                format!("{} {}", first.trim(), last.trim())
                    .trim()
                    .to_string(),
            );
        } else {
            normalized.push(raw.trim().to_string());
        }
    }
    (normalized, is_truncated)
}

fn match_single_author(left: &str, right: &str) -> bool {
    if left.trim() == right.trim() {
        return true;
    }
    let lf = normalize_title_for_match(left);
    let rf = normalize_title_for_match(right);
    if lf.is_empty() || rf.is_empty() {
        return false;
    }
    if lf == rf {
        return true;
    }
    let ltoks: Vec<&str> = lf.split_whitespace().collect();
    let rtoks: Vec<&str> = rf.split_whitespace().collect();
    if let (Some(l_fam), Some(r_fam)) = (ltoks.last(), rtoks.last())
        && l_fam == r_fam
    {
        let lg = &ltoks[..ltoks.len() - 1];
        let rg = &rtoks[..rtoks.len() - 1];
        if lg.is_empty() || rg.is_empty() {
            return true;
        }
        let given_match = lg.iter().zip(rg.iter()).all(|(a, b)| {
            a == b || (a.len() == 1 && b.starts_with(a)) || (b.len() == 1 && a.starts_with(b))
        });
        if given_match {
            return true;
        }
    }
    compute_sequence_ratio(&ltoks.join(""), &rtoks.join("")) >= AUTHOR_MATCH_THRESHOLD
}

#[must_use]
pub fn match_author_lists(entry: &BibEntry, registry_authors: &[String]) -> bool {
    if registry_authors.is_empty() {
        return true;
    }
    let (bib_authors, is_truncated) = parse_entry_authors(entry);
    if bib_authors.is_empty() {
        return true;
    }
    if is_truncated {
        if bib_authors.len() > registry_authors.len() {
            return false;
        }
    } else if bib_authors.len() != registry_authors.len() {
        return false;
    }
    bib_authors
        .iter()
        .zip(registry_authors.iter())
        .all(|(a, b)| match_single_author(a, b))
}

fn extract_year_from_str(raw: &str) -> Option<i32> {
    static YEAR_RE: OnceLock<Option<Regex>> = OnceLock::new();
    compile_regex(&YEAR_RE, r"[0-9]{4}")?
        .find(raw)?
        .as_str()
        .parse()
        .ok()
}

fn build_check_client(endpoints: &RegistryEndpoints) -> CoreResult<Client> {
    let ua = match endpoints
        .contact_email
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(email) => format!("exactory-check/{CLI_VERSION_STR} (mailto:{email})"),
        None => format!("exactory-check/{CLI_VERSION_STR}"),
    };
    build_no_redirect_client(&ua, Duration::from_secs(CHECK_HTTP_TIMEOUT_SECS))
}

async fn fetch_with_retry(
    client: &Client,
    url: &str,
    accept: &str,
    extra_header: Option<(&str, &str)>,
    pace_ms: u64,
) -> CoreResult<(u16, String)> {
    let parsed_url =
        Url::parse(url).map_err(|e| CoreError::Validation(format!("invalid registry URL: {e}")))?;
    if pace_ms > 0 {
        tokio::time::sleep(Duration::from_millis(pace_ms)).await;
    }
    let mut backoff = 1.0_f64;
    for attempt in 0..=MAX_HTTP_RETRIES_COUNT {
        let mut headers = HeaderMap::new();
        if let Ok(hv) = HeaderValue::from_str(accept) {
            headers.insert(ACCEPT, hv);
        }
        if let Some((k, v)) = extra_header
            && let (Ok(hn), Ok(hv)) = (
                reqwest::header::HeaderName::from_bytes(k.as_bytes()),
                HeaderValue::from_str(v),
            )
        {
            headers.insert(hn, hv);
        }
        let resp =
            send_same_origin_request(client, Method::GET, &parsed_url, headers, None).await?;
        let status = resp.status().as_u16();
        if matches!(status, 429 | 503) && attempt < MAX_HTTP_RETRIES_COUNT {
            let retry_after = resp
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse::<f64>().ok())
                .filter(|v| v.is_finite() && *v >= 0.0)
                .unwrap_or(backoff);
            let wait_secs = retry_after.min(MAX_RETRY_WAIT_SECS);
            let wait_dur = Duration::try_from_secs_f64(wait_secs).unwrap_or(Duration::from_secs(1));
            tokio::time::sleep(wait_dur).await;
            backoff *= 2.0;
            continue;
        }
        let text = resp
            .text()
            .await
            .map_err(|e| CoreError::Network(format!("failed to read registry response: {e}")))?;
        return Ok((status, text));
    }
    Err(CoreError::Network(
        "exhausted registry request retry attempts".into(),
    ))
}

fn parse_crossref_work(msg: &Value) -> RegistryRecord {
    let raw_title = msg
        .get("title")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_str)
        .map(clean_markup_title)
        .unwrap_or_default();
    let mut titles = Vec::new();
    if !raw_title.is_empty() {
        titles.push(raw_title.clone());
        if let Some(sub) = msg
            .get("subtitle")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(Value::as_str)
            .map(clean_markup_title)
            .filter(|s| !s.is_empty())
        {
            titles.push(format!("{raw_title}: {sub}"));
        }
    }
    let authors = extract_crossref_authors(msg);

    let year = [
        "published-print",
        "published-online",
        "published",
        "issued",
        "created",
    ]
    .iter()
    .find_map(|key| {
        msg.get(*key)?
            .get("date-parts")?
            .as_array()?
            .first()?
            .as_array()?
            .first()?
            .as_i64()
            .map(|y| y as i32)
    });

    RegistryRecord {
        source: "crossref".into(),
        registry_title: raw_title,
        titles,
        authors,
        year,
        doi: msg
            .get("DOI")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        arxiv_id: String::new(),
        record_id: String::new(),
        published_doi: String::new(),
        work_type: msg
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        venue: msg
            .get("container-title")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        volume: msg
            .get("volume")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        issue: msg
            .get("issue")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        pages: msg
            .get("page")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        publisher: msg
            .get("publisher")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        primary_class: String::new(),
    }
}

fn parse_datacite_work(data: &Value) -> RegistryRecord {
    let attrs = data.get("attributes").unwrap_or(&Value::Null);
    let titles: Vec<String> = attrs
        .get("titles")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|t| t.get("title").and_then(Value::as_str).map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let authors: Vec<String> = attrs
        .get("creators")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|c| {
                    let g = c.get("givenName").and_then(Value::as_str).unwrap_or("");
                    let f = c.get("familyName").and_then(Value::as_str).unwrap_or("");
                    if !f.is_empty() {
                        Some(format!("{g} {f}").trim().to_string())
                    } else {
                        c.get("name").and_then(Value::as_str).map(|s| {
                            if let Some((last, first)) = s.split_once(',') {
                                format!("{} {}", first.trim(), last.trim())
                                    .trim()
                                    .to_string()
                            } else {
                                s.trim().to_string()
                            }
                        })
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    let registry_title = titles.first().cloned().unwrap_or_default();
    RegistryRecord {
        source: "datacite".into(),
        registry_title,
        titles,
        authors,
        year: attrs
            .get("publicationYear")
            .and_then(Value::as_i64)
            .map(|y| y as i32),
        doi: attrs
            .get("doi")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        arxiv_id: String::new(),
        record_id: String::new(),
        published_doi: String::new(),
        work_type: attrs
            .get("types")
            .and_then(|t| t.get("citeproc"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        venue: attrs
            .get("publisher")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        volume: String::new(),
        issue: String::new(),
        pages: String::new(),
        publisher: attrs
            .get("publisher")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        primary_class: String::new(),
    }
}

fn parse_atom_record(
    xml: &str,
    spec: &ScholarlySourceSpec,
    requested_id: &str,
) -> CoreResult<Option<RegistryRecord>> {
    let feed = parse_atom_feed(xml, spec)?;
    let Some(entry) = feed
        .entries
        .into_iter()
        .find(|entry| matches_atom_entry_id(spec, entry, requested_id))
    else {
        return Ok(None);
    };
    let clean_title = entry.title.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean_title.is_empty() {
        return Ok(None);
    }
    let canonical_tail = strip_ascii_prefix_repeated(&entry.canonical_id, spec.id_prefix);
    if canonical_tail.is_empty()
        || canonical_tail.contains("://")
        || find_scholarly_source_by_prefix(canonical_tail).is_some()
    {
        return Ok(None);
    }
    let record_id = format!("{}{canonical_tail}", spec.id_prefix);
    let authors = entry
        .authors
        .into_iter()
        .map(|author| author.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|author| !author.is_empty())
        .collect();
    let arxiv_id = if spec.source_id == ARXIV_SOURCE_ID {
        requested_id.to_string()
    } else {
        String::new()
    };
    Ok(Some(RegistryRecord {
        source: spec.source_id.to_string(),
        registry_title: clean_title.clone(),
        titles: vec![clean_title],
        authors,
        year: entry.published.as_deref().and_then(extract_year_from_str),
        doi: String::new(),
        arxiv_id,
        record_id,
        published_doi: entry.doi.as_deref().map(clean_doi).unwrap_or_default(),
        work_type: "preprint".into(),
        venue: String::new(),
        volume: String::new(),
        issue: String::new(),
        pages: String::new(),
        publisher: String::new(),
        primary_class: entry
            .primary_category
            .map(|category| category.trim().to_string())
            .unwrap_or_default(),
    }))
}

enum FetchOutcome {
    Found(Box<RegistryRecord>),
    NotFound,
    RefusedRedirect(String),
    NetworkError,
}

async fn fetch_by_doi(client: &Client, ep: &RegistryEndpoints, doi: &str) -> FetchOutcome {
    let encoded = encode_uri_component(doi);
    let cr_url = format!("{}/works/{encoded}", ep.crossref_base.trim_end_matches('/'));
    match fetch_with_retry(
        client,
        &cr_url,
        "application/json",
        None,
        ep.default_pace_ms,
    )
    .await
    {
        Ok((200, body)) => {
            if let Ok(val) = serde_json::from_str::<Value>(&body)
                && let Some(msg) = val.get("message")
            {
                let mut rec = parse_crossref_work(msg);
                if rec.doi.is_empty() {
                    rec.doi = doi.to_string();
                }
                return FetchOutcome::Found(Box::new(rec));
            }
            FetchOutcome::NetworkError
        }
        Ok((404, _)) => {
            let dc_url = format!("{}/dois/{encoded}", ep.datacite_base.trim_end_matches('/'));
            match fetch_with_retry(
                client,
                &dc_url,
                "application/json",
                None,
                ep.default_pace_ms,
            )
            .await
            {
                Ok((200, body)) => {
                    if let Ok(val) = serde_json::from_str::<Value>(&body)
                        && let Some(data) = val.get("data")
                    {
                        let mut rec = parse_datacite_work(data);
                        if rec.doi.is_empty() {
                            rec.doi = doi.to_string();
                        }
                        return FetchOutcome::Found(Box::new(rec));
                    }
                    FetchOutcome::NetworkError
                }
                Ok((404, _)) => FetchOutcome::NotFound,
                Err(CoreError::RefusedRedirect(msg)) => FetchOutcome::RefusedRedirect(msg),
                _ => FetchOutcome::NetworkError,
            }
        }
        Err(CoreError::RefusedRedirect(msg)) => FetchOutcome::RefusedRedirect(msg),
        _ => FetchOutcome::NetworkError,
    }
}

async fn fetch_by_atom_source(
    client: &Client,
    base_url: &str,
    pace_ms: u64,
    source_id: &str,
    requested_id: &str,
) -> FetchOutcome {
    let Ok(spec) = require_scholarly_source(source_id) else {
        return FetchOutcome::NetworkError;
    };
    let url = build_atom_id_query_url(base_url, spec, requested_id);
    match fetch_with_retry(client, &url, "application/atom+xml", None, pace_ms).await {
        Ok((200, xml)) => match parse_atom_record(&xml, spec, requested_id) {
            Ok(Some(rec)) => FetchOutcome::Found(Box::new(rec)),
            Ok(None) => FetchOutcome::NotFound,
            Err(_) => FetchOutcome::NetworkError,
        },
        Ok((404, _)) => FetchOutcome::NotFound,
        Err(CoreError::RefusedRedirect(msg)) => FetchOutcome::RefusedRedirect(msg),
        _ => FetchOutcome::NetworkError,
    }
}

async fn fetch_by_arxiv(client: &Client, ep: &RegistryEndpoints, arxiv_id: &str) -> FetchOutcome {
    fetch_by_atom_source(
        client,
        &ep.arxiv_base,
        ep.arxiv_pace_ms,
        ARXIV_SOURCE_ID,
        arxiv_id,
    )
    .await
}

async fn fetch_by_hexagon(
    client: &Client,
    ep: &RegistryEndpoints,
    hexagon_id: &str,
) -> FetchOutcome {
    fetch_by_atom_source(
        client,
        &ep.hexagon_base,
        ep.default_pace_ms,
        HEXAGON_SOURCE_ID,
        hexagon_id,
    )
    .await
}

async fn fetch_by_pmid(client: &Client, ep: &RegistryEndpoints, pmid: &str) -> FetchOutcome {
    let mut url = format!(
        "{}/entrez/eutils/esummary.fcgi?db=pubmed&retmode=json&id={}",
        ep.pubmed_base.trim_end_matches('/'),
        encode_uri_component(pmid)
    );
    if let Some(email) = ep
        .contact_email
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        url.push_str("&tool=exactory-check&email=");
        url.push_str(&encode_uri_component(email));
    }
    match fetch_with_retry(client, &url, "application/json", None, ep.default_pace_ms).await {
        Ok((200, body)) => {
            let Ok(val) = serde_json::from_str::<Value>(&body) else {
                return FetchOutcome::NetworkError;
            };
            let Some(item) = val.get("result").and_then(|r| r.get(pmid)) else {
                return FetchOutcome::NotFound;
            };
            if item.get("error").is_some() {
                return FetchOutcome::NotFound;
            }
            let title = item
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let authors = item
                .get("authors")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|a| a.get("name").and_then(Value::as_str).map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let year = item
                .get("pubdate")
                .and_then(Value::as_str)
                .and_then(extract_year_from_str);
            FetchOutcome::Found(Box::new(RegistryRecord {
                source: "pubmed".into(),
                registry_title: title.clone(),
                titles: if title.is_empty() {
                    vec![]
                } else {
                    vec![title]
                },
                authors,
                year,
                doi: String::new(),
                arxiv_id: String::new(),
                record_id: String::new(),
                published_doi: String::new(),
                work_type: "journal-article".into(),
                venue: String::new(),
                volume: String::new(),
                issue: String::new(),
                pages: String::new(),
                publisher: String::new(),
                primary_class: String::new(),
            }))
        }
        Ok((404, _)) => FetchOutcome::NotFound,
        Err(CoreError::RefusedRedirect(msg)) => FetchOutcome::RefusedRedirect(msg),
        _ => FetchOutcome::NetworkError,
    }
}

fn compare_entry_with_record(entry: &BibEntry, rec: &RegistryRecord) -> (String, String) {
    let raw_title = entry.fields.get("title").map_or("", String::as_str);
    let norm_bib = normalize_title_for_match(raw_title);
    if norm_bib.is_empty() && !rec.titles.is_empty() {
        return (
            "incomplete".into(),
            "entry title is missing; cannot verify against registry title".into(),
        );
    }
    if !norm_bib.is_empty() && !rec.titles.is_empty() {
        let title_matches = rec.titles.iter().any(|cand| {
            let nc = normalize_title_for_match(cand);
            nc == norm_bib || compute_sequence_ratio(&norm_bib, &nc) >= TITLE_MATCH_THRESHOLD
        });
        if !title_matches {
            return (
                "title_mismatch".into(),
                format!("registry title '{}' does not match", rec.registry_title),
            );
        }
    }
    if !match_author_lists(entry, &rec.authors) {
        return (
            "author_mismatch".into(),
            format!("registry authors do not match ({})", rec.source),
        );
    }
    if let (Some(bib_year), Some(reg_year)) = (
        entry
            .fields
            .get("year")
            .and_then(|y| extract_year_from_str(y)),
        rec.year,
    ) && bib_year != reg_year
    {
        return (
            "year_mismatch".into(),
            format!("year {bib_year} differs from registry year {reg_year}"),
        );
    }
    ("verified".into(), format!("verified via {}", rec.source))
}

async fn search_by_title(
    client: &Client,
    ep: &RegistryEndpoints,
    provider: &str,
    title: &str,
    author_hint: Option<&str>,
    max_pages: usize,
) -> (Vec<RegistryRecord>, SearchCoverage) {
    let mut records = Vec::new();
    let mut cursor = "*".to_string();
    let mut seen_cursors = HashSet::new();
    let mut pages_read = 0usize;
    let mut reported_total: Option<u64> = None;
    let mut termination = "page_limit".to_string();
    let mut complete = false;

    for _ in 0..max_pages {
        if !seen_cursors.insert(cursor.clone()) {
            termination = "repeated_cursor".into();
            break;
        }
        let (url, auth_header) = if provider == "crossref" {
            let mut u = format!(
                "{}/works?query.bibliographic={}&cursor={}&rows=5",
                ep.crossref_base.trim_end_matches('/'),
                encode_uri_component(title),
                encode_uri_component(&cursor)
            );
            if let Some(a) = author_hint.filter(|s| !s.is_empty()) {
                u.push_str("&query.author=");
                u.push_str(&encode_uri_component(a));
            }
            let h = ep
                .crossref_api_key
                .as_deref()
                .map(|k| ("Crossref-Plus-API-Token", format!("Bearer {k}")));
            (u, h)
        } else {
            let u = format!(
                "{}/works?search={}&cursor={}&per_page=5",
                ep.openalex_base.trim_end_matches('/'),
                encode_uri_component(title),
                encode_uri_component(&cursor)
            );
            let h = ep
                .openalex_api_key
                .as_deref()
                .map(|k| (AUTHORIZATION.as_str(), format!("Bearer {k}")));
            (u, h)
        };

        let header_ref = auth_header.as_ref().map(|(k, v)| (*k, v.as_str()));
        let body = match fetch_with_retry(
            client,
            &url,
            "application/json",
            header_ref,
            ep.default_pace_ms,
        )
        .await
        {
            Ok((200, body)) => body,
            Ok((429, _)) => {
                termination = "rate_limited".into();
                break;
            }
            _ => {
                termination = "network_error".into();
                break;
            }
        };
        let Ok(val) = parse_strict_json(&body, DEFAULT_JSON_MAX_DEPTH) else {
            termination = "malformed_response".into();
            break;
        };
        pages_read += 1;

        let (items, next_c, total) = if provider == "crossref" {
            let msg = val.get("message").unwrap_or(&Value::Null);
            let arr = msg
                .get("items")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let nc = msg
                .get("next-cursor")
                .and_then(Value::as_str)
                .map(str::to_string);
            let tot = msg.get("total-results").and_then(Value::as_u64);
            (arr, nc, tot)
        } else {
            let meta = val.get("meta").unwrap_or(&Value::Null);
            let arr = val
                .get("results")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let nc = meta
                .get("next_cursor")
                .and_then(Value::as_str)
                .map(str::to_string);
            let tot = meta.get("count").and_then(Value::as_u64);
            (arr, nc, tot)
        };

        if reported_total.is_none() {
            reported_total = total;
        }
        if items.is_empty() {
            termination = "exhausted".into();
            complete = true;
            break;
        }

        for item in &items {
            if provider == "crossref" {
                records.push(parse_crossref_work(item));
            } else {
                let t = item
                    .get("display_name")
                    .or_else(|| item.get("title"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let authors = item
                    .get("authorships")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(|au| {
                                au.get("author")?
                                    .get("display_name")?
                                    .as_str()
                                    .map(str::to_string)
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                records.push(RegistryRecord {
                    source: "openalex".into(),
                    registry_title: t.clone(),
                    titles: if t.is_empty() { vec![] } else { vec![t] },
                    authors,
                    year: item
                        .get("publication_year")
                        .and_then(Value::as_i64)
                        .map(|y| y as i32),
                    doi: clean_doi(item.get("doi").and_then(Value::as_str).unwrap_or("")),
                    arxiv_id: String::new(),
                    record_id: String::new(),
                    published_doi: String::new(),
                    work_type: item
                        .get("type")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    venue: String::new(),
                    volume: String::new(),
                    issue: String::new(),
                    pages: String::new(),
                    publisher: String::new(),
                    primary_class: String::new(),
                });
            }
        }

        if let Some(tot) = reported_total
            && records.len() as u64 >= tot
        {
            termination = "exhausted".into();
            complete = true;
            break;
        }

        match next_c {
            Some(nc) if !nc.is_empty() => cursor = nc,
            _ => {
                termination = if reported_total.is_some_and(|t| (records.len() as u64) < t) {
                    "missing_cursor".into()
                } else {
                    complete = true;
                    "exhausted".into()
                };
                break;
            }
        }
    }

    let omitted_count = reported_total.map(|t| t.saturating_sub(records.len() as u64));
    let continuation = if complete {
        None
    } else {
        Some(format!(
            "exactory check lookup --search-pages {}",
            max_pages * 2
        ))
    };
    let cov = SearchCoverage {
        provider: provider.into(),
        pages: pages_read,
        inspected_count: records.len(),
        reported_total,
        omitted_count,
        complete,
        next_cursor: (!complete).then_some(cursor),
        termination_reason: termination,
        continuation,
    };
    (records, cov)
}

fn load_positive_cache(path: &Path) -> CitationCache {
    let Ok(bytes) = read_regular_file(path) else {
        return CitationCache {
            version: CACHE_SCHEMA_VERSION,
            records: BTreeMap::new(),
        };
    };
    match serde_json::from_slice::<CitationCache>(&bytes) {
        Ok(cache) if cache.version == CACHE_SCHEMA_VERSION => cache,
        _ => CitationCache {
            version: CACHE_SCHEMA_VERSION,
            records: BTreeMap::new(),
        },
    }
}

fn compute_cache_key(doi: &str, arxiv_id: &str, hexagon_id: &str, title: &str) -> Option<String> {
    if !doi.is_empty() {
        return Some(format!("doi:{}", doi.to_ascii_lowercase()));
    }
    if !arxiv_id.is_empty() {
        let base_id = strip_version_suffix(arxiv_id.trim()).to_ascii_lowercase();
        if !base_id.is_empty() {
            return Some(format!("{ARXIV_SOURCE_ID}:{base_id}"));
        }
    }
    if !hexagon_id.is_empty() {
        let base_id = strip_version_suffix(hexagon_id.trim()).to_ascii_lowercase();
        if !base_id.is_empty() {
            return Some(format!("{HEXAGON_SOURCE_ID}:{base_id}"));
        }
    }
    let norm = normalize_title_for_match(title);
    if !norm.is_empty() {
        return Some(format!("title:{norm}"));
    }
    None
}

fn resolve_entry_record_id(hexagon_id: &str, record: Option<&RegistryRecord>) -> String {
    match record {
        Some(rec) if rec.source == HEXAGON_SOURCE_ID => {
            if !rec.record_id.is_empty() {
                rec.record_id.clone()
            } else if !hexagon_id.is_empty() {
                format!("{HEXAGON_ID_PREFIX}{hexagon_id}")
            } else {
                String::new()
            }
        }
        Some(_) => String::new(),
        None if !hexagon_id.is_empty() => format!("{HEXAGON_ID_PREFIX}{hexagon_id}"),
        None => String::new(),
    }
}

fn collect_bib_entry_encoding_warnings(entry: &BibEntry) -> Vec<String> {
    let mut warnings = Vec::new();
    for (field, value) in &entry.fields {
        warnings.extend(crate::validation::detect_text_encoding_warnings(
            &format!("field '{field}'"),
            value,
        ));
    }
    for (idx, author) in entry.structured_authors.iter().flatten().enumerate() {
        warnings.extend(crate::validation::detect_text_encoding_warnings(
            &format!("authors[{idx}]"),
            author,
        ));
    }
    warnings
}

fn summarize_entries(
    entries: &[CitationEntryReport],
    uncited_count: usize,
) -> (CitationCounts, Vec<String>, bool, bool, bool, usize, bool) {
    let mut counts = CitationCounts::default();
    let mut year_mismatch_count = 0usize;
    let mut incomplete_keys = Vec::new();
    for entry in entries {
        match entry.status.as_str() {
            "verified" => counts.verified += 1,
            "not_found" | "unresolved" | "title_mismatch" | "author_mismatch" => {
                counts.blocking += 1;
            }
            "year_mismatch" => {
                counts.warning += 1;
                year_mismatch_count += 1;
            }
            _ => {
                counts.incomplete += 1;
                incomplete_keys.push(entry.key.clone());
            }
        }
        counts.warning += entry.warnings.len();
    }
    let lookup_complete = counts.incomplete == 0;
    let all_verified = !entries.is_empty() && counts.verified == entries.len();
    let nothing_verified = counts.verified == 0 && year_mismatch_count == 0;
    let blocking = counts.blocking + uncited_count;
    let ok = blocking == 0 && !nothing_verified && lookup_complete;
    (
        counts,
        incomplete_keys,
        lookup_complete,
        all_verified,
        nothing_verified,
        blocking,
        ok,
    )
}

fn strip_latex_ignored_regions(raw: &str) -> String {
    static COMMENT_ENV_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static VERB_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static URL_RE: OnceLock<Option<Regex>> = OnceLock::new();

    let mut text = raw.to_string();
    if let Some(re) = compile_regex(
        &COMMENT_ENV_RE,
        r"(?s)\\begin\{comment\}.*?\\end\{comment\}",
    ) {
        text = re.replace_all(&text, "\n").to_string();
    }
    if let Some(re) = compile_regex(&VERB_RE, r"\\verb\*?([^\s])[^\n]*?[^\n]") {
        let _ = re; // Keep simple per-line comment & verb stripping below.
    }
    if let Some(re) = compile_regex(
        &URL_RE,
        r"\\(?:url|nolinkurl)\{[^}]*\}|\\href\{[^}]*\}\{[^}]*\}",
    ) {
        text = re.replace_all(&text, " ").to_string();
    }

    let mut out_lines = Vec::new();
    let mut in_iffalse = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with(r"\iffalse") {
            in_iffalse = true;
            out_lines.push(String::new());
            continue;
        }
        if in_iffalse {
            if trimmed.starts_with(r"\fi") || trimmed.starts_with(r"\else") {
                in_iffalse = false;
            }
            out_lines.push(String::new());
            continue;
        }
        let mut clean = String::new();
        let mut chars = line.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\\' {
                clean.push(c);
                if let Some(n) = chars.next() {
                    clean.push(n);
                }
            } else if c == '%' {
                break;
            } else {
                clean.push(c);
            }
        }
        out_lines.push(clean);
    }
    out_lines.join("\n")
}

fn discover_tex_files(
    bib_dir: &Path,
    main_rel: Option<&str>,
) -> CoreResult<(Option<String>, Vec<PathBuf>)> {
    if let Some(rel) = main_rel {
        let candidate = bib_dir.join(rel);
        if !candidate.is_file() {
            return Err(CoreError::Usage(format!(
                "specified --main file not found: {}",
                candidate.display()
            )));
        }
        let collected = collect_transitive_tex(bib_dir, &candidate);
        return Ok((Some(rel.replace('\\', "/")), collected));
    }

    let default_paper = bib_dir.join("paper.tex");
    if default_paper.is_file() {
        return Ok((
            Some("paper.tex".into()),
            collect_transitive_tex(bib_dir, &default_paper),
        ));
    }

    let mut all_tex = Vec::new();
    if let Ok(entries) = fs::read_dir(bib_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("tex"))
            {
                all_tex.push(p);
            }
        }
    }
    all_tex.sort();
    if all_tex.is_empty() {
        return Ok((None, Vec::new()));
    }
    let mains: Vec<PathBuf> = all_tex
        .iter()
        .filter(|p| {
            fs::read_to_string(p)
                .ok()
                .is_some_and(|s| s.contains(r"\documentclass"))
        })
        .cloned()
        .collect();
    if mains.len() == 1 {
        let m = &mains[0];
        let rel = m
            .strip_prefix(bib_dir)
            .ok()
            .map(|r| r.to_string_lossy().replace('\\', "/"));
        return Ok((rel, collect_transitive_tex(bib_dir, m)));
    }
    Ok((None, all_tex))
}

fn collect_transitive_tex(root: &Path, start: &Path) -> Vec<PathBuf> {
    static INPUT_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let mut visited = BTreeSet::new();
    let mut queue = vec![start.to_path_buf()];
    let mut ordered = Vec::new();
    let input_re = compile_regex(&INPUT_RE, r"\\(?:input|include|subfile)\{([^}]+)\}");

    while let Some(current) = queue.pop() {
        if !visited.insert(current.clone()) || !current.is_file() {
            continue;
        }
        ordered.push(current.clone());
        if let (Some(re), Ok(content)) = (input_re, fs::read_to_string(&current)) {
            let cleaned = strip_latex_ignored_regions(&content);
            for cap in re.captures_iter(&cleaned) {
                if let Some(m) = cap.get(1) {
                    let target_name = m.as_str().trim();
                    let mut child = root.join(target_name);
                    if !child.is_file() && child.extension().is_none() {
                        child.set_extension("tex");
                    }
                    if child.is_file() {
                        queue.push(child);
                    }
                }
            }
        }
    }
    ordered.sort();
    ordered
}

fn extract_cited_keys_from_tex(cleaned: &str) -> HashSet<String> {
    static CITE_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let mut cited = HashSet::new();
    let Some(re) = compile_regex(&CITE_RE, r"\\([A-Za-z]*[Cc]ite[A-Za-z]*)\*?") else {
        return cited;
    };
    let bytes = cleaned.as_bytes();
    for cap in re.captures_iter(cleaned) {
        let Some(cmd) = cap.get(1).map(|m| m.as_str()) else {
            continue;
        };
        if cmd.eq_ignore_ascii_case("nocite") {
            continue;
        }
        let Some(full) = cap.get(0) else {
            continue;
        };
        let mut pos = full.end();
        while pos < bytes.len() {
            while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }
            if pos >= bytes.len() {
                break;
            }
            match bytes[pos] {
                b'[' | b'(' | b'<' => {
                    let close = match bytes[pos] {
                        b'[' => b']',
                        b'(' => b')',
                        _ => b'>',
                    };
                    pos += 1;
                    while pos < bytes.len() && bytes[pos] != close {
                        pos += 1;
                    }
                    if pos < bytes.len() {
                        pos += 1;
                    }
                }
                b'{' => {
                    pos += 1;
                    let start = pos;
                    while pos < bytes.len() && bytes[pos] != b'}' {
                        pos += 1;
                    }
                    if let Some(slice) = cleaned.get(start..pos) {
                        for key in slice.split(',') {
                            let k = key.trim();
                            if !k.is_empty() {
                                cited.insert(k.to_string());
                            }
                        }
                    }
                    if pos < bytes.len() {
                        pos += 1;
                    }
                }
                _ => break,
            }
        }
    }
    cited
}

fn find_prior_art_warnings(rel_path: &str, cleaned: &str) -> Vec<PriorArtFinding> {
    static ABSTRACT_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static PRIOR_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static HAS_CITE_RE: OnceLock<Option<Regex>> = OnceLock::new();

    let body = compile_regex(&ABSTRACT_RE, r"(?s)\\begin\{abstract\}.*?\\end\{abstract\}")
        .map_or_else(
            || cleaned.to_string(),
            |re| re.replace_all(cleaned, "").to_string(),
        );
    let Some(prior_re) = compile_regex(
        &PRIOR_RE,
        r"(?i)\b(?:classical|well-known|established|previously|prior\s+(?:work|studies)|earlier\s+(?:work|studies)|(?:has|have)\s+been\s+(?:studied|proposed|reported|shown|demonstrated|treated|derived)|(?:is|are)\s+(?:well\s+)?known|not\s+new)\b",
    ) else {
        return Vec::new();
    };
    let cite_re = compile_regex(&HAS_CITE_RE, r"\\[A-Za-z]*[Cc]ite[A-Za-z]*\*?");

    let mut findings = Vec::new();
    for (idx, line) in body.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('\\') {
            continue;
        }
        if prior_re.is_match(trimmed) && !cite_re.is_some_and(|r| r.is_match(trimmed)) {
            let truncated: String = trimmed.chars().take(300).collect();
            findings.push(PriorArtFinding {
                file: rel_path.to_string(),
                line: idx + 1,
                sentence: truncated,
            });
        }
    }
    findings
}

pub fn scan_manuscript(
    bib_dir: &Path,
    main_rel: Option<&str>,
    bib_keys: &[String],
) -> CoreResult<ManuscriptReport> {
    let (main, tex_files) = discover_tex_files(bib_dir, main_rel)?;
    let mut tex_sha256 = BTreeMap::new();
    let mut all_cited = HashSet::new();
    let mut prior_art = Vec::new();

    for tex_path in &tex_files {
        let bytes = read_regular_file(tex_path)?;
        let rel = tex_path
            .strip_prefix(bib_dir)
            .unwrap_or(tex_path)
            .to_string_lossy()
            .replace('\\', "/");
        tex_sha256.insert(rel.clone(), compute_sha256_hex(&bytes));
        let text = String::from_utf8_lossy(&bytes);
        let cleaned = strip_latex_ignored_regions(&text);
        all_cited.extend(extract_cited_keys_from_tex(&cleaned));
        prior_art.extend(find_prior_art_warnings(&rel, &cleaned));
    }

    let uncited_keys = if tex_files.is_empty() {
        Vec::new()
    } else {
        bib_keys
            .iter()
            .filter(|k| !all_cited.contains(k.as_str()))
            .cloned()
            .collect()
    };

    Ok(ManuscriptReport {
        main,
        tex_sha256,
        uncited_keys,
        prior_art_without_citation: prior_art,
    })
}

fn read_refs_json_source_id(
    bib: &serde_json::Map<String, Value>,
    idx: usize,
    field_name: &str,
    expected_source_id: &str,
    expected_prefix: &str,
) -> CoreResult<Option<String>> {
    let Some(raw_value) = bib.get(field_name) else {
        return Ok(None);
    };
    if raw_value.is_null() {
        return Ok(None);
    }
    let Some(raw_str) = raw_value.as_str() else {
        return Err(CoreError::Usage(format!(
            "refs[{idx}].bibliography.{field_name} must be a string"
        )));
    };
    let trimmed = raw_str.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let remainder = strip_ascii_prefix_repeated(trimmed, expected_prefix);
    if let Some((foreign_spec, _)) = find_scholarly_source_by_prefix(remainder)
        && foreign_spec.source_id != expected_source_id
    {
        return Err(CoreError::Usage(format!(
            "refs[{idx}].bibliography.{field_name} must not use foreign namespace prefix '{}'",
            foreign_spec.id_prefix
        )));
    }
    if expected_source_id == ARXIV_SOURCE_ID && contains_hexagon_locator(remainder) {
        return Err(CoreError::Usage(format!(
            "refs[{idx}].bibliography.{field_name} must not contain a Hexagon locator"
        )));
    }
    if expected_source_id == HEXAGON_SOURCE_ID
        && let Some(arxiv_spec) = find_scholarly_source(ARXIV_SOURCE_ID)
        && extract_source_url_bare_id(remainder, arxiv_spec, false, true).is_some()
    {
        return Err(CoreError::Usage(format!(
            "refs[{idx}].bibliography.{field_name} must not contain an arXiv locator"
        )));
    }
    Ok(Some(trimmed.to_string()))
}

fn parse_refs_json(raw: &str) -> CoreResult<Vec<BibEntry>> {
    let parsed = parse_strict_json(raw, DEFAULT_JSON_MAX_DEPTH)
        .map_err(|e| CoreError::Usage(format!("invalid --refs-json: {e}")))?;
    let arr = parsed
        .as_array()
        .ok_or_else(|| CoreError::Usage("--refs-json must contain a JSON array".into()))?;
    let mut entries = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let obj = item
            .as_object()
            .ok_or_else(|| CoreError::Usage(format!("refs[{idx}] must be a JSON object")))?;
        let bib = obj
            .get("bibliography")
            .and_then(Value::as_object)
            .ok_or_else(|| {
                CoreError::Usage(format!(
                    "refs[{idx}] must contain a 'bibliography' object (expected JSON array of {{\"bibliography\": {{\"title\": \"...\", \"authors\": [...], \"doi\": \"...\", \"arxivId\": \"...\"}}}})"
                ))
            })?;
        for key in bib.keys() {
            if !ACCEPTED_REFS_JSON_KEYS.contains(&key.as_str()) {
                let hint = if key.eq_ignore_ascii_case("arxiv_id")
                    || key.eq_ignore_ascii_case("arxiv")
                    || key.eq_ignore_ascii_case("eprint")
                {
                    " (use 'arxivId' instead)"
                } else if key.eq_ignore_ascii_case("hexagon_id")
                    || key.eq_ignore_ascii_case("hexagon")
                {
                    " (use 'hexagonId' instead)"
                } else {
                    ""
                };
                return Err(CoreError::Usage(format!(
                    "refs[{idx}].bibliography contains unknown field '{key}'{hint}; accepted keys: {}",
                    ACCEPTED_REFS_JSON_KEYS.join(", ")
                )));
            }
        }
        let arxiv_id =
            read_refs_json_source_id(bib, idx, "arxivId", ARXIV_SOURCE_ID, ARXIV_ID_PREFIX)?;
        let hexagon_id =
            read_refs_json_source_id(bib, idx, "hexagonId", HEXAGON_SOURCE_ID, HEXAGON_ID_PREFIX)?;
        if arxiv_id.is_some() && hexagon_id.is_some() {
            return Err(CoreError::Usage(format!(
                "refs[{idx}].bibliography cannot specify both 'arxivId' and 'hexagonId'"
            )));
        }
        let mut fields = BTreeMap::new();
        for (src, dst) in [("doi", "doi"), ("title", "title"), ("pmid", "pmid")] {
            if let Some(s) = bib.get(src).and_then(Value::as_str)
                && !s.trim().is_empty()
            {
                fields.insert(dst.into(), s.trim().to_string());
            }
        }
        if let Some(id) = arxiv_id {
            fields.insert("eprint".into(), id);
            fields.insert("archiveprefix".into(), "arXiv".into());
        } else if let Some(id) = hexagon_id {
            fields.insert("eprint".into(), id);
            fields.insert("archiveprefix".into(), "Hexagon".into());
        }
        if let Some(year) = bib.get("year") {
            let y_str = year
                .as_i64()
                .map(|n| n.to_string())
                .or_else(|| year.as_str().map(str::to_string));
            if let Some(y) = y_str {
                fields.insert("year".into(), y);
            }
        }
        let structured_authors = bib.get("authors").and_then(Value::as_array).map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        });
        let entry_key = ["key", "id"]
            .iter()
            .find_map(|field| {
                obj.get(*field)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            })
            .unwrap_or_else(|| format!("ref-{}", idx + 1));
        entries.push(BibEntry {
            entry_type: "misc".into(),
            key: entry_key,
            fields,
            structured_authors,
        });
    }
    Ok(entries)
}

pub async fn lookup_citations(options: &LookupOptions) -> CoreResult<CitationReport> {
    if options.search_pages == 0 {
        return Err(CoreError::Usage(
            "--search-pages must be a positive integer".into(),
        ));
    }

    let (entries, bib_sha256, manuscript) = match &options.source {
        LookupSource::Bib { path, main_rel } => {
            if !path.is_file() {
                return Err(CoreError::Usage(format!(
                    "bibliography file not found: {}",
                    path.display()
                )));
            }
            let bytes = read_regular_file(path)?;
            let digest = compute_sha256_hex(&bytes);
            let raw = String::from_utf8_lossy(&bytes);
            let parsed = parse_bibtex(&raw);
            let keys: Vec<String> = parsed.iter().map(|e| e.key.clone()).collect();
            let bib_dir = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            let ms = scan_manuscript(bib_dir, main_rel.as_deref(), &keys)?;
            (parsed, digest, ms)
        }
        LookupSource::RefsJson { path } => {
            if !path.is_file() {
                return Err(CoreError::Usage(format!(
                    "refs-json file not found: {}",
                    path.display()
                )));
            }
            let bytes = read_regular_file(path)?;
            let digest = compute_sha256_hex(&bytes);
            let raw = String::from_utf8(bytes)
                .map_err(|e| CoreError::Usage(format!("--refs-json is not valid UTF-8: {e}")))?;
            (parse_refs_json(&raw)?, digest, ManuscriptReport::default())
        }
    };

    let out_parent = options
        .out_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(out_parent).map_err(|e| CoreError::format_io(out_parent, e))?;

    let cache_path = options
        .cache_path
        .clone()
        .unwrap_or_else(|| out_parent.join("citation-cache.json"));
    if let Some(cache_parent) = cache_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(cache_parent).map_err(|e| CoreError::format_io(cache_parent, e))?;
    }
    let mut cache = load_positive_cache(&cache_path);
    let client = build_check_client(&options.endpoints)?;

    let mut entry_reports = Vec::with_capacity(entries.len());
    for entry in &entries {
        let doi = extract_entry_doi(entry);
        let arxiv_id = extract_entry_arxiv_id(entry);
        let hexagon_id = extract_entry_hexagon_id(entry);
        let pmid = entry.fields.get("pmid").cloned().unwrap_or_default();
        let title = entry.fields.get("title").cloned().unwrap_or_default();
        let cache_key = compute_cache_key(&doi, &arxiv_id, &hexagon_id, &title);

        if let Some(ref ck) = cache_key
            && let Some(cached) = cache.records.get(ck)
        {
            let (status, detail) = match compare_entry_with_record(entry, cached) {
                (st, _) if st == "title_mismatch" && !doi.is_empty() => {
                    try_match_doi_without_articles(entry, &title, cached).unwrap_or_else(|| {
                        (
                            st,
                            format!("registry title '{}' does not match", cached.registry_title),
                        )
                    })
                }
                other => other,
            };
            if !(status == "title_mismatch" && cached.registry_title.is_empty()) {
                let record_id = resolve_entry_record_id(&hexagon_id, Some(cached));
                let warnings = collect_bib_entry_encoding_warnings(entry);
                entry_reports.push(CitationEntryReport {
                    key: entry.key.clone(),
                    doi,
                    arxiv_id,
                    record_id,
                    title,
                    status,
                    detail,
                    searches: Vec::new(),
                    warnings,
                });
                continue;
            }
        }

        let query = EntryLookupQuery {
            doi: &doi,
            arxiv_id: &arxiv_id,
            hexagon_id: &hexagon_id,
            pmid: &pmid,
            title: &title,
            search_pages: options.search_pages,
        };
        let (status, detail, searches, positive_rec) =
            resolve_entry_cascade(&client, &options.endpoints, entry, &query).await;
        let record_id = resolve_entry_record_id(&hexagon_id, positive_rec.as_ref());

        if matches!(status.as_str(), "verified" | "year_mismatch")
            && let (Some(ck), Some(rec)) = (cache_key, positive_rec)
        {
            cache.records.insert(ck, rec);
        }

        let warnings = collect_bib_entry_encoding_warnings(entry);
        entry_reports.push(CitationEntryReport {
            key: entry.key.clone(),
            doi,
            arxiv_id,
            record_id,
            title,
            status,
            detail,
            searches,
            warnings,
        });
    }

    let (counts, incomplete_keys, lookup_complete, all_verified, nothing_verified, blocking, ok) =
        summarize_entries(&entry_reports, manuscript.uncited_keys.len());

    let report = CitationReport {
        version: REPORT_SCHEMA_VERSION,
        bib_sha256,
        checked_at: Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
        entries: entry_reports,
        counts,
        incomplete_keys,
        lookup_complete,
        all_verified,
        nothing_verified,
        blocking,
        ok,
        manuscript,
    };

    let mut cache_json =
        serde_json::to_string_pretty(&cache).map_err(|e| CoreError::Json(e.to_string()))?;
    cache_json.push('\n');
    write_atomic_bytes(&cache_path, cache_json.as_bytes(), false)?;

    let mut report_json =
        serde_json::to_string_pretty(&report).map_err(|e| CoreError::Json(e.to_string()))?;
    report_json.push('\n');
    write_atomic_bytes(&options.out_path, report_json.as_bytes(), false)?;

    Ok(report)
}

fn try_match_doi_without_articles(
    entry: &BibEntry,
    title: &str,
    rec: &RegistryRecord,
) -> Option<(String, String)> {
    if rec.authors.is_empty() || !match_author_lists(entry, &rec.authors) {
        return None;
    }
    let norm_bib = normalize_title_for_match(title);
    let bib_tokens: Vec<&str> = norm_bib
        .split_whitespace()
        .filter(|tok| !matches!(*tok, "a" | "an" | "the"))
        .collect();
    let matches_without_articles = bib_tokens.len() >= 3
        && rec.titles.iter().any(|cand| {
            let norm_cand = normalize_title_for_match(cand);
            let cand_tokens: Vec<&str> = norm_cand
                .split_whitespace()
                .filter(|tok| !matches!(*tok, "a" | "an" | "the"))
                .collect();
            cand_tokens == bib_tokens
        });
    if !matches_without_articles {
        return None;
    }
    if let (Some(bib_year), Some(reg_year)) = (
        entry
            .fields
            .get("year")
            .and_then(|y| extract_year_from_str(y)),
        rec.year,
    ) && bib_year != reg_year
    {
        return Some((
            "year_mismatch".into(),
            format!("year {bib_year} differs from registry year {reg_year}"),
        ));
    }
    Some(("verified".into(), format!("verified via {}", rec.source)))
}

struct EntryLookupQuery<'a> {
    doi: &'a str,
    arxiv_id: &'a str,
    hexagon_id: &'a str,
    pmid: &'a str,
    title: &'a str,
    search_pages: usize,
}

async fn resolve_entry_cascade(
    client: &Client,
    ep: &RegistryEndpoints,
    entry: &BibEntry,
    query: &EntryLookupQuery<'_>,
) -> (String, String, Vec<SearchCoverage>, Option<RegistryRecord>) {
    let doi = query.doi;
    let arxiv_id = query.arxiv_id;
    let hexagon_id = query.hexagon_id;
    let pmid = query.pmid;
    let title = query.title;
    let search_pages = query.search_pages;
    if !doi.is_empty() {
        match fetch_by_doi(client, ep, doi).await {
            FetchOutcome::Found(doi_rec) => {
                let (st, det) = compare_entry_with_record(entry, &doi_rec);
                if st == "title_mismatch" {
                    let doi_authors_match =
                        !doi_rec.authors.is_empty() && match_author_lists(entry, &doi_rec.authors);
                    if !arxiv_id.is_empty()
                        && let FetchOutcome::Found(ax_rec) =
                            fetch_by_arxiv(client, ep, arxiv_id).await
                    {
                        let (ax_st, ax_det) = compare_entry_with_record(entry, &ax_rec);
                        let links_same_doi = !ax_rec.published_doi.is_empty()
                            && clean_doi(&ax_rec.published_doi)
                                .eq_ignore_ascii_case(&clean_doi(doi));
                        if matches!(ax_st.as_str(), "verified" | "year_mismatch")
                            && (links_same_doi || doi_authors_match)
                        {
                            return (
                                ax_st,
                                format!("{ax_det} (cross-checked DOI {})", doi_rec.doi),
                                Vec::new(),
                                Some(*ax_rec),
                            );
                        }
                    }
                    if let Some((matched_st, matched_det)) =
                        try_match_doi_without_articles(entry, title, &doi_rec)
                    {
                        return (matched_st, matched_det, Vec::new(), Some(*doi_rec));
                    }
                }
                return (st, det, Vec::new(), Some(*doi_rec));
            }
            FetchOutcome::RefusedRedirect(msg) => {
                return (
                    "network_error".into(),
                    format!("refused redirect: {msg}"),
                    Vec::new(),
                    None,
                );
            }
            FetchOutcome::NetworkError => {
                return (
                    "network_error".into(),
                    "DOI registry lookup failed".into(),
                    Vec::new(),
                    None,
                );
            }
            FetchOutcome::NotFound => {
                if arxiv_id.is_empty()
                    && hexagon_id.is_empty()
                    && pmid.is_empty()
                    && title.trim().is_empty()
                {
                    return (
                        "not_found".into(),
                        format!("DOI '{doi}' not found"),
                        Vec::new(),
                        None,
                    );
                }
            }
        }
    }

    if !arxiv_id.is_empty() {
        match fetch_by_arxiv(client, ep, arxiv_id).await {
            FetchOutcome::Found(rec) => {
                let (st, det) = compare_entry_with_record(entry, &rec);
                return (st, det, Vec::new(), Some(*rec));
            }
            FetchOutcome::RefusedRedirect(msg) => {
                return (
                    "network_error".into(),
                    format!("refused redirect: {msg}"),
                    Vec::new(),
                    None,
                );
            }
            FetchOutcome::NetworkError => {
                return (
                    "network_error".into(),
                    "arXiv lookup failed".into(),
                    Vec::new(),
                    None,
                );
            }
            FetchOutcome::NotFound => {
                if hexagon_id.is_empty() && pmid.is_empty() && title.trim().is_empty() {
                    return (
                        "not_found".into(),
                        format!("arXiv ID '{arxiv_id}' not found"),
                        Vec::new(),
                        None,
                    );
                }
            }
        }
    }

    if !hexagon_id.is_empty() {
        match fetch_by_hexagon(client, ep, hexagon_id).await {
            FetchOutcome::Found(rec) => {
                let (st, det) = compare_entry_with_record(entry, &rec);
                return (st, det, Vec::new(), Some(*rec));
            }
            FetchOutcome::RefusedRedirect(msg) => {
                return (
                    "network_error".into(),
                    format!("refused redirect: {msg}"),
                    Vec::new(),
                    None,
                );
            }
            FetchOutcome::NetworkError => {
                return (
                    "network_error".into(),
                    "Hexagon lookup failed".into(),
                    Vec::new(),
                    None,
                );
            }
            FetchOutcome::NotFound => {
                if pmid.is_empty() {
                    return (
                        "not_found".into(),
                        format!("Hexagon ID '{HEXAGON_ID_PREFIX}{hexagon_id}' not found"),
                        Vec::new(),
                        None,
                    );
                }
            }
        }
    }

    if !pmid.is_empty() {
        match fetch_by_pmid(client, ep, pmid).await {
            FetchOutcome::Found(rec) => {
                let (st, det) = compare_entry_with_record(entry, &rec);
                return (st, det, Vec::new(), Some(*rec));
            }
            FetchOutcome::RefusedRedirect(msg) => {
                return (
                    "network_error".into(),
                    format!("refused redirect: {msg}"),
                    Vec::new(),
                    None,
                );
            }
            FetchOutcome::NetworkError => {
                return (
                    "network_error".into(),
                    "PubMed lookup failed".into(),
                    Vec::new(),
                    None,
                );
            }
            FetchOutcome::NotFound => {
                if title.trim().is_empty() {
                    return (
                        "not_found".into(),
                        format!("PMID '{pmid}' not found"),
                        Vec::new(),
                        None,
                    );
                }
            }
        }
    }

    if title.trim().is_empty() {
        return (
            "no_query".into(),
            "entry has no DOI, arXiv ID, Hexagon ID, PMID, or title".into(),
            Vec::new(),
            None,
        );
    }

    let mut searches = Vec::new();
    let mut near_miss: Option<(String, String)> = None;
    for provider in ["crossref", "openalex"] {
        let (recs, mut cov) =
            search_by_title(client, ep, provider, title, None, search_pages).await;
        for rec in recs {
            let (st, det) = compare_entry_with_record(entry, &rec);
            if matches!(st.as_str(), "verified" | "year_mismatch") {
                cov.complete = true;
                cov.termination_reason = "match".into();
                cov.continuation = None;
                searches.push(cov);
                return (st, det, searches, Some(rec));
            }
            if st == "author_mismatch" && near_miss.is_none() {
                near_miss = Some((st, det));
            }
        }
        searches.push(cov);
    }

    if searches
        .iter()
        .all(|s| s.termination_reason == "network_error")
    {
        return (
            "network_error".into(),
            "all title searches failed with network errors".into(),
            searches,
            None,
        );
    }
    if searches.iter().any(|s| !s.complete) {
        return (
            "search_incomplete".into(),
            "title search did not exhaust available pages".into(),
            searches,
            None,
        );
    }
    if let Some((st, det)) = near_miss {
        return (st, det, searches, None);
    }
    (
        "unresolved".into(),
        "no matching record found in Crossref or OpenAlex".into(),
        searches,
        None,
    )
}

fn escape_bibtex_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_backslash = false;
    for ch in raw.chars() {
        if matches!(ch, '&' | '%' | '#') && !prev_backslash {
            out.push('\\');
        }
        out.push(ch);
        prev_backslash = ch == '\\' && !prev_backslash;
    }
    out
}

fn generate_citation_key(rec: &RegistryRecord, existing: &HashSet<String>) -> CoreResult<String> {
    let family = rec
        .authors
        .first()
        .and_then(|a| {
            normalize_title_for_match(a)
                .split_whitespace()
                .last()
                .map(str::to_string)
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "anon".into());
    let year_part = rec.year.map_or_else(String::new, |y| y.to_string());
    let word = normalize_title_for_match(&rec.registry_title)
        .split_whitespace()
        .find(|w| !STOP_WORDS.contains(w))
        .map_or_else(|| "untitled".into(), str::to_string);
    let base = format!("{family}{year_part}{word}");
    if !existing.contains(&base) {
        return Ok(base);
    }
    for suffix in 'b'..='z' {
        let candidate = format!("{base}{suffix}");
        if !existing.contains(&candidate) {
            return Ok(candidate);
        }
    }
    Err(CoreError::Validation(format!(
        "too many colliding citation keys for base '{base}'"
    )))
}

fn render_bibtex_entry(key: &str, rec: &RegistryRecord, arxiv_eprint: Option<&str>) -> String {
    let entry_type = if rec.source == "arxiv" && rec.doi.is_empty() {
        "misc"
    } else {
        match rec.work_type.as_str() {
            "journal-article" => "article",
            "proceedings-article" => "inproceedings",
            "book-chapter" => "incollection",
            "book" | "monograph" => "book",
            _ => "misc",
        }
    };
    let mut lines = vec![format!("@{entry_type}{{{key},")];
    if !rec.authors.is_empty() {
        lines.push(format!(
            "  author = {{{}}},",
            escape_bibtex_text(&rec.authors.join(" and "))
        ));
    }
    if !rec.registry_title.is_empty() {
        lines.push(format!(
            "  title = {{{}}},",
            escape_bibtex_text(&strip_html_tags(&rec.registry_title))
        ));
    }
    if !rec.venue.is_empty() {
        let venue_field = if entry_type == "inproceedings" || entry_type == "incollection" {
            "booktitle"
        } else {
            "journal"
        };
        lines.push(format!(
            "  {venue_field} = {{{}}},",
            escape_bibtex_text(&rec.venue)
        ));
    }
    if let Some(y) = rec.year {
        lines.push(format!("  year = {{{y}}},"));
    }
    if !rec.volume.is_empty() {
        lines.push(format!(
            "  volume = {{{}}},",
            escape_bibtex_text(&rec.volume)
        ));
    }
    if !rec.issue.is_empty() {
        lines.push(format!(
            "  number = {{{}}},",
            escape_bibtex_text(&rec.issue)
        ));
    }
    if !rec.pages.is_empty() {
        lines.push(format!("  pages = {{{}}},", escape_bibtex_text(&rec.pages)));
    }
    if !rec.doi.is_empty() {
        lines.push(format!("  doi = {{{}}},", rec.doi));
    }
    if let Some(ep) = arxiv_eprint.filter(|s| !s.is_empty()) {
        lines.push(format!("  eprint = {{{ep}}},"));
        lines.push("  archivePrefix = {arXiv},".into());
        if !rec.primary_class.is_empty() {
            lines.push(format!("  primaryClass = {{{}}},", rec.primary_class));
        }
    }
    if let Some(last) = lines.last_mut()
        && last.ends_with(',')
    {
        last.pop();
    }
    lines.push("}".into());
    lines.join("\n")
}

pub async fn add_citation(options: &AddOptions) -> CoreResult<AddCitationOutcome> {
    if options.search_pages == 0 {
        return Err(CoreError::Usage(
            "--search-pages must be a positive integer".into(),
        ));
    }
    let client = build_check_client(&options.endpoints)?;
    let existing_raw = if options.bib_path.exists() {
        String::from_utf8_lossy(&read_regular_file(&options.bib_path)?).to_string()
    } else {
        String::new()
    };
    let existing_entries = parse_bibtex(&existing_raw);
    let existing_keys: HashSet<String> = existing_entries.iter().map(|e| e.key.clone()).collect();
    let existing_dois: HashSet<String> = existing_entries
        .iter()
        .map(extract_entry_doi)
        .filter(|d| !d.is_empty())
        .map(|d| d.to_ascii_lowercase())
        .collect();
    let existing_arxiv: HashSet<String> = existing_entries
        .iter()
        .map(extract_entry_arxiv_id)
        .filter(|a| !a.is_empty())
        .map(|a| strip_version_suffix(&a).to_ascii_lowercase())
        .collect();

    let (record, arxiv_eprint, notice, searches) = match &options.target {
        AddTarget::Doi(raw_doi) => {
            let doi = clean_doi(raw_doi);
            if existing_dois.contains(&doi.to_ascii_lowercase()) {
                return Err(CoreError::Validation(format!(
                    "duplicate bibliography entry for DOI '{doi}'"
                )));
            }
            match fetch_by_doi(&client, &options.endpoints, &doi).await {
                FetchOutcome::Found(rec) => (*rec, None, None, Vec::new()),
                FetchOutcome::NotFound => {
                    return Err(CoreError::Validation(format!("DOI '{doi}' not found")));
                }
                FetchOutcome::RefusedRedirect(msg) => {
                    return Err(CoreError::RefusedRedirect(msg));
                }
                FetchOutcome::NetworkError => {
                    return Err(CoreError::Network(format!("failed to fetch DOI '{doi}'")));
                }
            }
        }
        AddTarget::Arxiv { id, keep_preprint } => {
            let base_id = strip_version_suffix(id.trim());
            if existing_arxiv.contains(&base_id.to_ascii_lowercase()) {
                return Err(CoreError::Validation(format!(
                    "duplicate bibliography entry for arXiv '{base_id}'"
                )));
            }
            let preprint = match fetch_by_arxiv(&client, &options.endpoints, &base_id).await {
                FetchOutcome::Found(rec) => *rec,
                FetchOutcome::NotFound => {
                    return Err(CoreError::Validation(format!(
                        "arXiv '{base_id}' not found"
                    )));
                }
                FetchOutcome::RefusedRedirect(msg) => {
                    return Err(CoreError::RefusedRedirect(msg));
                }
                FetchOutcome::NetworkError => {
                    return Err(CoreError::Network(format!(
                        "failed to fetch arXiv '{base_id}'"
                    )));
                }
            };
            if !preprint.published_doi.is_empty()
                && existing_dois.contains(&preprint.published_doi.to_ascii_lowercase())
            {
                return Err(CoreError::Validation(format!(
                    "duplicate bibliography entry for published DOI '{}'",
                    preprint.published_doi
                )));
            }

            if *keep_preprint {
                (
                    preprint,
                    Some(base_id),
                    Some("Recorded as arXiv preprint (--preprint).".into()),
                    Vec::new(),
                )
            } else if !preprint.published_doi.is_empty()
                && !preprint
                    .published_doi
                    .to_ascii_lowercase()
                    .starts_with("10.48550/")
                && let FetchOutcome::Found(mut pub_rec) =
                    fetch_by_doi(&client, &options.endpoints, &preprint.published_doi).await
                && is_published_upgrade_valid(&preprint, &pub_rec, false)
            {
                pub_rec.primary_class = preprint.primary_class.clone();
                let note = format!(
                    "Resolved published version via DOI {} (retaining arXiv eprint {base_id}).",
                    pub_rec.doi
                );
                (*pub_rec, Some(base_id), Some(note), Vec::new())
            } else {
                let first_author = preprint.authors.first().map(String::as_str);
                let (cands, cov) = search_by_title(
                    &client,
                    &options.endpoints,
                    "crossref",
                    &preprint.registry_title,
                    first_author,
                    options.search_pages,
                )
                .await;
                let matches: Vec<RegistryRecord> = cands
                    .into_iter()
                    .filter(|c| is_published_upgrade_valid(&preprint, c, true))
                    .collect();
                if matches.len() == 1 {
                    let mut pub_rec = matches[0].clone();
                    pub_rec.primary_class = preprint.primary_class.clone();
                    let note = format!(
                        "Resolved unique published version {} (retaining arXiv eprint {base_id}).",
                        pub_rec.doi
                    );
                    (pub_rec, Some(base_id), Some(note), vec![cov])
                } else {
                    (preprint, Some(base_id), None, vec![cov])
                }
            }
        }
    };

    if !record.doi.is_empty() && existing_dois.contains(&record.doi.to_ascii_lowercase()) {
        return Err(CoreError::Validation(format!(
            "duplicate bibliography entry for DOI '{}'",
            record.doi
        )));
    }

    let key = generate_citation_key(&record, &existing_keys)?;
    let bibtex = render_bibtex_entry(&key, &record, arxiv_eprint.as_deref());

    if let Some(parent) = options
        .bib_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
    {
        fs::create_dir_all(parent).map_err(|e| CoreError::format_io(parent, e))?;
    }
    let mut updated = existing_raw;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    if !updated.is_empty() {
        updated.push('\n');
    }
    updated.push_str(&bibtex);
    updated.push('\n');
    write_atomic_bytes(&options.bib_path, updated.as_bytes(), true)?;

    Ok(AddCitationOutcome {
        key,
        bibtex,
        notice,
        searches,
    })
}

fn is_published_upgrade_valid(
    preprint: &RegistryRecord,
    candidate: &RegistryRecord,
    require_exact_title: bool,
) -> bool {
    if !matches!(
        candidate.work_type.as_str(),
        "journal-article" | "proceedings-article" | "book-chapter"
    ) {
        return false;
    }
    if candidate.doi.is_empty() || candidate.doi.to_ascii_lowercase().starts_with("10.48550/") {
        return false;
    }
    if let (Some(py), Some(cy)) = (preprint.year, candidate.year)
        && cy < py - 1
    {
        return false;
    }
    if preprint.authors.len() != candidate.authors.len()
        || !preprint
            .authors
            .iter()
            .zip(candidate.authors.iter())
            .all(|(a, b)| match_single_author(a, b))
    {
        return false;
    }
    if require_exact_title {
        let pt = normalize_title_for_match(&preprint.registry_title);
        return candidate
            .titles
            .iter()
            .any(|t| normalize_title_for_match(t) == pt);
    }
    true
}

pub fn find_draft_workspace(start: &Path) -> CoreResult<PathBuf> {
    for anc in start.ancestors() {
        if anc.join(".exactory").join("draft.json").is_file() {
            return Ok(anc.to_path_buf());
        }
    }
    Err(CoreError::Usage(
        "no draft workspace found (missing .exactory/draft.json)".into(),
    ))
}

pub fn verify_citation_gate(workspace: &Path) -> CoreResult<GatePassSummary> {
    if !workspace.join(".exactory").join("draft.json").is_file() {
        return Err(CoreError::Usage(format!(
            "missing .exactory/draft.json under {}",
            workspace.display()
        )));
    }
    let bib_path = workspace.join("draft").join("references.bib");
    if !bib_path.is_file() {
        return Err(CoreError::Validation(format!(
            "missing {}",
            bib_path.display()
        )));
    }
    let report_path = workspace.join(".exactory").join("citation-check.json");
    if !report_path.is_file() {
        return Err(CoreError::Validation(format!(
            "missing {}; run `exactory check lookup`",
            report_path.display()
        )));
    }

    let report_bytes = read_regular_file(&report_path)?;
    let report_val: Value = serde_json::from_slice(&report_bytes)
        .map_err(|e| CoreError::Validation(format!("invalid citation-check.json: {e}")))?;
    if report_val.get("version").and_then(Value::as_u64) != Some(u64::from(REPORT_SCHEMA_VERSION)) {
        return Err(CoreError::Validation(
            "citation-check.json must have integer version 2".into(),
        ));
    }
    let report: CitationReport = serde_json::from_value(report_val)
        .map_err(|e| CoreError::Validation(format!("invalid citation-check.json schema: {e}")))?;

    let bib_bytes = read_regular_file(&bib_path)?;
    let live_bib_sha = compute_sha256_hex(&bib_bytes);
    if report.bib_sha256 != live_bib_sha {
        return Err(CoreError::Validation(
            "citation-check.json is stale: draft/references.bib digest changed".into(),
        ));
    }

    let parsed_bib = parse_bibtex(&String::from_utf8_lossy(&bib_bytes));
    let bib_keys: Vec<String> = parsed_bib.iter().map(|e| e.key.clone()).collect();
    let live_ms = scan_manuscript(
        &workspace.join("draft"),
        report.manuscript.main.as_deref(),
        &bib_keys,
    )?;
    if report.manuscript.main != live_ms.main || report.manuscript.tex_sha256 != live_ms.tex_sha256
    {
        return Err(CoreError::Validation(
            "citation-check.json is stale: manuscript .tex files changed".into(),
        ));
    }

    if report.blocking != 0 {
        return Err(CoreError::Validation(format!(
            "citation gate failed: {} blocking issue(s)",
            report.blocking
        )));
    }

    let report_keys: Vec<String> = report.entries.iter().map(|e| e.key.clone()).collect();
    if report_keys != bib_keys {
        return Err(CoreError::Validation(
            "citation-check.json entry keys do not match draft/references.bib order".into(),
        ));
    }
    if report
        .entries
        .iter()
        .any(|e| !VALID_STATUSES.contains(&e.status.as_str()))
    {
        return Err(CoreError::Validation(
            "citation-check.json contains an unknown entry status".into(),
        ));
    }

    let (counts, incomplete_keys, lookup_complete, all_verified, nothing_verified, blocking, _) =
        summarize_entries(&report.entries, report.manuscript.uncited_keys.len());
    if counts != report.counts
        || incomplete_keys != report.incomplete_keys
        || lookup_complete != report.lookup_complete
        || all_verified != report.all_verified
        || nothing_verified != report.nothing_verified
        || blocking != report.blocking
    {
        return Err(CoreError::Validation(
            "citation-check.json summary fields do not match recomputed entry totals".into(),
        ));
    }

    if !lookup_complete || counts.blocking != 0 {
        return Err(CoreError::Validation(
            "citation gate failed: lookup is incomplete or has blocking entries".into(),
        ));
    }
    if nothing_verified {
        return Err(CoreError::Validation(
            "citation gate failed: zero verified references".into(),
        ));
    }

    Ok(GatePassSummary {
        warnings: counts.warning,
        all_verified,
    })
}

#[must_use]
pub fn format_lookup_report(report: &CitationReport, out_path: &Path) -> String {
    let mut lines = vec![
        format!(
            "Verified: {}  Blocking: {}  Warnings: {}  Incomplete: {}",
            report.counts.verified,
            report.counts.blocking,
            report.counts.warning,
            report.counts.incomplete
        ),
        format!(
            "Lookup complete: {}  All verified: {}",
            report.lookup_complete, report.all_verified
        ),
    ];
    for entry in &report.entries {
        for s in &entry.searches {
            if !s.complete {
                lines.push(format!(
                    "Search coverage: {}",
                    json!({ "key": entry.key, "search": s })
                ));
            }
        }
        match entry.status.as_str() {
            "verified" => {}
            "year_mismatch" => {
                lines.push(format!("[warning] {}: {}", entry.key, entry.detail));
            }
            "incomplete" | "no_query" | "network_error" | "search_incomplete" => {
                lines.push(format!("[incomplete] {}: {}", entry.key, entry.detail));
            }
            _ => {
                lines.push(format!(
                    "[blocking] {}: {} ({})",
                    entry.key, entry.status, entry.detail
                ));
            }
        }
        for warning in &entry.warnings {
            lines.push(format!("[warning] {}: {warning}", entry.key));
        }
    }
    if !report.manuscript.tex_sha256.is_empty() {
        lines.push(format!(
            "Manuscript files: {}  Uncited keys: {}  Prior-art notices: {}",
            report.manuscript.tex_sha256.len(),
            report.manuscript.uncited_keys.len(),
            report.manuscript.prior_art_without_citation.len()
        ));
        for key in &report.manuscript.uncited_keys {
            lines.push(format!("[blocking] uncited key: {key}"));
        }
        for pa in &report.manuscript.prior_art_without_citation {
            lines.push(format!(
                "[warning] prior art without citation ({}:{}): {}",
                pa.file, pa.line, pa.sentence
            ));
        }
    }
    lines.push(format!("Report written to {}", out_path.display()));
    lines.join("\n")
}

#[must_use]
pub fn format_gate_pass(summary: &GatePassSummary) -> String {
    format!(
        "Citation gate: pass (lookup complete; {} warnings; all verified: {})",
        summary.warnings, summary.all_verified
    )
}
