use std::borrow::Cow;
use std::collections::HashSet;
use std::fmt::Display;

use quick_xml::escape::resolve_xml_entity;
use quick_xml::events::{BytesStart, Event};
use quick_xml::name::ResolveResult;
use quick_xml::{NsReader, XmlVersion};
use serde_json::{Map, Value};
use url::Url;

use crate::error::{CoreError, CoreResult};
use crate::validation::encode_uri_component;

const ATOM_ROOT_TAG_NAME: &str = "feed";
const ATOM_NAMESPACE_URI: &str = "http://www.w3.org/2005/Atom";
const OPENSEARCH_1_1_NAMESPACE_URI: &str = "http://a9.com/-/spec/opensearch/1.1/";
const OPENSEARCH_1_0_NAMESPACE_URI: &str = "http://a9.com/-/spec/opensearchrss/1.0/";
const ARXIV_ATOM_NAMESPACE_URI: &str = "http://arxiv.org/schemas/atom";
const HTTPS_SCHEME_PREFIX: &str = "https://";
const HTTP_SCHEME_PREFIX: &str = "http://";
const URL_ID_PREFIX: &str = "url:";
const SCHEME_SEPARATOR_STR: &str = "://";
const WWW_HOST_PREFIX: &str = "www.";
const ARXIV_EXPORT_HOST: &str = "export.arxiv.org";
const RESERVED_ROOT_PATH_SEGMENTS: &[&str] = &[
    "api", "pdf", "about", "terms", "licenses", "legal", "docs", "policies", "privacy", "search",
    "query", "works",
];
const ATOM_SEARCH_QUERY_PARAM_KEY: &str = "search_query";
const ATOM_BOOLEAN_KEYWORDS: &[&str] = &["AND", "OR", "ANDNOT"];
const ATOM_SEARCH_FIELD_PREFIXES: &[&str] = &[
    "all:",
    "ti:",
    "au:",
    "abs:",
    "id:",
    "cat:",
    "co:",
    "jr:",
    "rn:",
    "submittedDate:",
];
const HEXAGON_WORKS_ARRAY_KEYS: &[&str] = &["data", "works", "items", "results"];

pub const HEXAGON_WORKS_TEXT_FILTER_KEYS: &[&str] = &[
    "q",
    "title",
    "author",
    "abstract",
    "sponsor",
    "identifier",
    "tool",
    "msc",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScholarlySourceSpec {
    pub source_id: &'static str,
    pub id_prefix: &'static str,
    pub has_version_suffix: bool,
    pub is_empty_200_atom_feed: bool,
    pub allows_fulltext_import: bool,
    pub allows_automated_fulltext_fetch: bool,
    pub allows_live_query: bool,
    pub is_persistent_locator: bool,
    pub abs_base_url: Option<&'static str>,
    pub default_pace_ms: u64,
    pub max_filter_value_bytes: Option<usize>,
    pub license_policy_note: &'static str,
}

pub const SCHOLARLY_SOURCES: &[ScholarlySourceSpec] = &[
    ScholarlySourceSpec {
        source_id: "arxiv",
        id_prefix: "arxiv:",
        has_version_suffix: true,
        is_empty_200_atom_feed: true,
        allows_fulltext_import: true,
        allows_automated_fulltext_fetch: false,
        allows_live_query: true,
        is_persistent_locator: true,
        abs_base_url: Some("https://arxiv.org/abs/"),
        default_pace_ms: 3000,
        max_filter_value_bytes: None,
        license_policy_note: "Metadata is retrieved via the arXiv Atom API; full text must be imported explicitly under the submission license.",
    },
    ScholarlySourceSpec {
        source_id: "hexagon",
        id_prefix: "hexagon:",
        has_version_suffix: true,
        is_empty_200_atom_feed: true,
        allows_fulltext_import: true,
        allows_automated_fulltext_fetch: false,
        allows_live_query: true,
        is_persistent_locator: true,
        abs_base_url: Some("https://hexagonmath.org/abs/"),
        default_pace_ms: 500,
        max_filter_value_bytes: Some(50),
        license_policy_note: "Metadata is retrieved via the Hexagon Atom API; full text must be imported explicitly under the preprint license.",
    },
    ScholarlySourceSpec {
        source_id: "crossref",
        id_prefix: "crossref:",
        has_version_suffix: false,
        is_empty_200_atom_feed: false,
        allows_fulltext_import: true,
        allows_automated_fulltext_fetch: false,
        allows_live_query: true,
        is_persistent_locator: true,
        abs_base_url: Some("https://doi.org/"),
        default_pace_ms: 500,
        max_filter_value_bytes: None,
        license_policy_note: "Metadata is retrieved via the Crossref API; full text must be imported explicitly under the publisher license.",
    },
    ScholarlySourceSpec {
        source_id: "datacite",
        id_prefix: "datacite:",
        has_version_suffix: false,
        is_empty_200_atom_feed: false,
        allows_fulltext_import: true,
        allows_automated_fulltext_fetch: false,
        allows_live_query: false,
        is_persistent_locator: true,
        abs_base_url: Some("https://doi.org/"),
        default_pace_ms: 0,
        max_filter_value_bytes: None,
        license_policy_note: "Metadata is retrieved via the DataCite API; full text must be imported explicitly under the record license.",
    },
    ScholarlySourceSpec {
        source_id: "doi",
        id_prefix: "doi:",
        has_version_suffix: false,
        is_empty_200_atom_feed: false,
        allows_fulltext_import: true,
        allows_automated_fulltext_fetch: false,
        allows_live_query: false,
        is_persistent_locator: true,
        abs_base_url: Some("https://doi.org/"),
        default_pace_ms: 0,
        max_filter_value_bytes: None,
        license_policy_note: "Persistent DOI locator resolving through doi.org; full text must be imported explicitly under the work license.",
    },
    ScholarlySourceSpec {
        source_id: "openalex",
        id_prefix: "openalex:",
        has_version_suffix: false,
        is_empty_200_atom_feed: false,
        allows_fulltext_import: true,
        allows_automated_fulltext_fetch: false,
        allows_live_query: true,
        is_persistent_locator: true,
        abs_base_url: None,
        default_pace_ms: 500,
        max_filter_value_bytes: None,
        license_policy_note: "Metadata is retrieved via the OpenAlex API; full text must be imported explicitly under the work license.",
    },
    ScholarlySourceSpec {
        source_id: "pubmed",
        id_prefix: "pubmed:",
        has_version_suffix: false,
        is_empty_200_atom_feed: false,
        allows_fulltext_import: false,
        allows_automated_fulltext_fetch: false,
        allows_live_query: false,
        is_persistent_locator: true,
        abs_base_url: Some("https://pubmed.ncbi.nlm.nih.gov/"),
        default_pace_ms: 0,
        max_filter_value_bytes: None,
        license_policy_note: "Metadata is retrieved via PubMed; direct full-text import under the pubmed prefix is disabled.",
    },
    ScholarlySourceSpec {
        source_id: "iacr",
        id_prefix: "iacr:",
        has_version_suffix: false,
        is_empty_200_atom_feed: false,
        allows_fulltext_import: false,
        allows_automated_fulltext_fetch: false,
        allows_live_query: false,
        is_persistent_locator: true,
        abs_base_url: Some("https://eprint.iacr.org/"),
        default_pace_ms: 0,
        max_filter_value_bytes: None,
        license_policy_note: "Metadata-only IACR Cryptology ePrint Archive locator; live querying and direct full-text import under the iacr prefix are disabled.",
    },
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AtomEntry {
    pub canonical_id: String,
    pub base_id: String,
    pub raw_id: String,
    pub title: String,
    pub summary: String,
    pub authors: Vec<String>,
    pub published: Option<String>,
    pub updated: Option<String>,
    pub primary_category: Option<String>,
    pub doi: Option<String>,
    pub links: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AtomFeed {
    pub total_results: Option<u64>,
    pub entries: Vec<AtomEntry>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LeafField {
    TotalResults,
    EntryId,
    EntryTitle,
    EntrySummary,
    EntryPublished,
    EntryUpdated,
    EntryDoi,
    AuthorName,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ElementKind {
    Feed,
    Entry,
    Author,
    Leaf(LeafField),
    Other,
}

struct ElementFrame {
    local_name: String,
    kind: ElementKind,
}

#[derive(Default)]
struct AtomEntryBuilder {
    raw_id: Option<String>,
    title: Option<String>,
    summary: Option<String>,
    authors: Vec<String>,
    current_author: Option<String>,
    published: Option<Option<String>>,
    updated: Option<Option<String>>,
    primary_category: Option<String>,
    doi: Option<Option<String>>,
    links: Vec<String>,
}

impl AtomEntryBuilder {
    fn build_entry(self, spec: &ScholarlySourceSpec) -> AtomEntry {
        let raw_id = self
            .raw_id
            .as_deref()
            .map_or_else(String::new, |raw| extract_atom_entry_raw_id(raw, spec));
        let canonical_id = if raw_id.is_empty() {
            String::new()
        } else {
            format!("{}{raw_id}", spec.id_prefix)
        };
        let base_id = if raw_id.is_empty() {
            String::new()
        } else if spec.has_version_suffix {
            format!("{}{}", spec.id_prefix, strip_version_suffix(&raw_id))
        } else {
            canonical_id.clone()
        };
        AtomEntry {
            canonical_id,
            base_id,
            raw_id,
            title: self.title.unwrap_or_default(),
            summary: self.summary.unwrap_or_default(),
            authors: self.authors,
            published: self.published.flatten(),
            updated: self.updated.flatten(),
            primary_category: self.primary_category,
            doi: self.doi.flatten(),
            links: self.links,
        }
    }
}

#[must_use]
pub fn is_valid_iacr_bare_id(bare_id: &str) -> bool {
    let trimmed = bare_id.trim();
    let Some((year, num)) = trimmed.split_once('/') else {
        return false;
    };
    year.len() == 4
        && year.bytes().all(|b| b.is_ascii_digit())
        && num.len() >= 3
        && num.bytes().all(|b| b.is_ascii_digit())
}

#[must_use]
pub fn find_scholarly_source(source_id: &str) -> Option<&'static ScholarlySourceSpec> {
    let trimmed = source_id.trim();
    SCHOLARLY_SOURCES
        .iter()
        .find(|spec| spec.source_id.eq_ignore_ascii_case(trimmed))
}

pub(crate) fn require_scholarly_source(
    source_id: &str,
) -> CoreResult<&'static ScholarlySourceSpec> {
    find_scholarly_source(source_id)
        .ok_or_else(|| CoreError::Validation(format!("unknown scholarly source '{source_id}'")))
}

#[must_use]
pub fn find_scholarly_source_by_prefix(
    work_id: &str,
) -> Option<(&'static ScholarlySourceSpec, &str)> {
    let trimmed = work_id.trim();
    SCHOLARLY_SOURCES.iter().find_map(|spec| {
        strip_ascii_prefix_ignore_case(trimmed, spec.id_prefix).map(|rest| (spec, rest))
    })
}

#[must_use]
pub(crate) fn strip_ascii_prefix_ignore_case<'a>(value: &'a str, prefix: &str) -> Option<&'a str> {
    let head = value.get(..prefix.len())?;
    if head.eq_ignore_ascii_case(prefix) {
        value.get(prefix.len()..)
    } else {
        None
    }
}

#[must_use]
pub(crate) fn matches_atom_entry_id(
    spec: &ScholarlySourceSpec,
    entry: &AtomEntry,
    requested_id: &str,
) -> bool {
    if entry.canonical_id.is_empty() {
        return false;
    }
    match_versioned_work_id(spec, &entry.canonical_id, requested_id)
}

#[must_use]
pub(crate) fn extract_source_url_bare_id(
    raw_url: &str,
    spec: &ScholarlySourceSpec,
    allow_root_path: bool,
    allow_query_or_fragment: bool,
) -> Option<String> {
    extract_source_url_candidate(
        raw_url,
        spec,
        allow_root_path,
        allow_query_or_fragment,
        false,
    )
}

#[must_use]
pub(crate) fn build_atom_id_query_url(
    base_url: &str,
    spec: &ScholarlySourceSpec,
    bare_id: &str,
) -> String {
    let suffix = if spec.source_id == "arxiv" {
        "&max_results=1"
    } else {
        ""
    };
    format!(
        "{}/api/query?id_list={}{suffix}",
        base_url.trim_end_matches('/'),
        encode_uri_component(bare_id),
    )
}

#[must_use]
pub fn strip_version_suffix(raw_id: &str) -> String {
    let trimmed = raw_id.trim();
    if let Some((stem, version)) = trimmed.rsplit_once(['v', 'V'])
        && let Some(prev_byte) = stem.as_bytes().last()
        && !prev_byte.is_ascii_whitespace()
        && !version.is_empty()
        && version.bytes().all(|byte| byte.is_ascii_digit())
    {
        return stem.to_string();
    }
    trimmed.to_string()
}

#[must_use]
pub fn extract_atom_entry_raw_id(entry_id: &str, spec: &ScholarlySourceSpec) -> String {
    let trimmed = entry_id.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if strip_http_scheme(trimmed).is_some() {
        return extract_source_url_candidate(
            trimmed,
            spec,
            spec.source_id == "hexagon",
            true,
            true,
        )
        .unwrap_or_default();
    }
    let peeled = peel_repeated_source_prefix(trimmed, spec.id_prefix);
    let before_query = peeled.split(['?', '#']).next().unwrap_or(peeled);
    let candidate = before_query.trim().trim_end_matches('/').trim();
    if is_clean_bare_id(candidate, allows_bare_id_colon(spec)) {
        candidate.to_string()
    } else {
        String::new()
    }
}

pub fn parse_atom_feed(xml: &str, spec: &ScholarlySourceSpec) -> CoreResult<AtomFeed> {
    let mut reader = NsReader::from_str(xml);
    let mut xml_version = XmlVersion::Implicit1_0;
    let mut saw_decl = false;
    let mut saw_root = false;
    let mut element_stack: Vec<ElementFrame> = Vec::new();
    let mut current_text = String::new();
    let mut total_results: Option<Option<u64>> = None;
    let mut current_entry: Option<AtomEntryBuilder> = None;
    let mut entries = Vec::new();

    loop {
        match reader.read_resolved_event() {
            Ok((_, Event::Decl(decl))) => {
                if saw_decl || saw_root {
                    return Err(format_invalid_atom_feed("unexpected XML declaration"));
                }
                saw_decl = true;
                xml_version = decl.xml_version().map_err(format_invalid_atom_feed)?;
            }
            Ok((_, Event::DocType(_))) => {
                return Err(format_invalid_atom_feed(
                    "DOCTYPE declarations are not allowed",
                ));
            }
            Ok((ns, Event::Start(element))) => {
                let local_name = element.local_name().as_ref().to_string();
                let kind = if element_stack.is_empty() {
                    validate_root_tag(&ns, &local_name, &mut saw_root)?;
                    ElementKind::Feed
                } else {
                    let resolved_kind = classify_element_kind(&element_stack, &ns, &local_name);
                    match resolved_kind {
                        ElementKind::Entry => current_entry = Some(AtomEntryBuilder::default()),
                        ElementKind::Author => {
                            if let Some(entry) = current_entry.as_mut() {
                                entry.current_author = None;
                            }
                        }
                        ElementKind::Leaf(_) => current_text.clear(),
                        ElementKind::Other => {
                            if is_inside_entry(&element_stack)
                                && let Some(entry) = current_entry.as_mut()
                            {
                                apply_entry_element_attributes(
                                    &element,
                                    &ns,
                                    &local_name,
                                    xml_version,
                                    entry,
                                )?;
                            }
                        }
                        ElementKind::Feed => {}
                    }
                    resolved_kind
                };
                element_stack.push(ElementFrame { local_name, kind });
            }
            Ok((ns, Event::Empty(element))) => {
                let local_name = element.local_name();
                let local_name_str = local_name.as_ref();
                if element_stack.is_empty() {
                    validate_root_tag(&ns, local_name_str, &mut saw_root)?;
                } else {
                    match classify_element_kind(&element_stack, &ns, local_name_str) {
                        ElementKind::Entry => {
                            entries.push(AtomEntryBuilder::default().build_entry(spec));
                        }
                        ElementKind::Leaf(field) => {
                            commit_leaf_field(
                                field,
                                String::new(),
                                &mut total_results,
                                &mut current_entry,
                            );
                        }
                        ElementKind::Other => {
                            if is_inside_entry(&element_stack)
                                && let Some(entry) = current_entry.as_mut()
                            {
                                apply_entry_element_attributes(
                                    &element,
                                    &ns,
                                    local_name_str,
                                    xml_version,
                                    entry,
                                )?;
                            }
                        }
                        ElementKind::Feed | ElementKind::Author => {}
                    }
                }
            }
            Ok((_, Event::Text(text))) => {
                let content = text.xml_content(xml_version);
                if element_stack.is_empty() {
                    if !content
                        .bytes()
                        .all(|byte| matches!(byte, b' ' | b'\t' | b'\r' | b'\n'))
                    {
                        return Err(format_invalid_atom_feed(
                            "unexpected text outside root element",
                        ));
                    }
                } else if is_leaf_active(&element_stack) {
                    current_text.push_str(&content);
                }
            }
            Ok((_, Event::CData(cdata))) => {
                if element_stack.is_empty() {
                    return Err(format_invalid_atom_feed(
                        "unexpected CDATA outside root element",
                    ));
                }
                if is_leaf_active(&element_stack) {
                    let content = cdata.xml_content(xml_version);
                    current_text.push_str(&content);
                }
            }
            Ok((_, Event::GeneralRef(reference))) => {
                if element_stack.is_empty() {
                    return Err(format_invalid_atom_feed(
                        "unexpected entity reference outside root element",
                    ));
                }
                let decoded = if let Some(ch) = reference
                    .resolve_char_ref()
                    .map_err(format_invalid_atom_feed)?
                {
                    Cow::Owned(ch.to_string())
                } else if let Some(entity) = resolve_xml_entity(reference.as_ref()) {
                    Cow::Borrowed(entity)
                } else {
                    return Err(format_invalid_atom_feed(format!(
                        "unrecognized entity '&{};'",
                        reference.as_ref()
                    )));
                };
                if is_leaf_active(&element_stack) {
                    current_text.push_str(&decoded);
                }
            }
            Ok((_, Event::End(element))) => {
                let local_name = element.local_name();
                let local_name_str = local_name.as_ref();
                let Some(frame) = element_stack.pop() else {
                    return Err(format_invalid_atom_feed(format!(
                        "unexpected closing tag '{local_name_str}'"
                    )));
                };
                if frame.local_name != local_name_str {
                    return Err(format_invalid_atom_feed(format!(
                        "mismatched closing tag: expected '{}', found '{local_name_str}'",
                        frame.local_name
                    )));
                }
                match frame.kind {
                    ElementKind::Entry => {
                        if let Some(entry) = current_entry.take() {
                            entries.push(entry.build_entry(spec));
                        }
                    }
                    ElementKind::Author => {
                        if let Some(entry) = current_entry.as_mut()
                            && let Some(name) = entry.current_author.take()
                            && !name.is_empty()
                        {
                            entry.authors.push(name);
                        }
                    }
                    ElementKind::Leaf(field) => {
                        let raw_text = std::mem::take(&mut current_text);
                        commit_leaf_field(field, raw_text, &mut total_results, &mut current_entry);
                    }
                    ElementKind::Feed | ElementKind::Other => {}
                }
            }
            Ok((_, Event::Comment(_) | Event::PI(_))) => {}
            Ok((_, Event::Eof)) => break,
            Err(err) => return Err(format_invalid_atom_feed(err)),
        }
    }

    if !saw_root {
        return Err(format_invalid_atom_feed("missing root 'feed' element"));
    }
    if !element_stack.is_empty() {
        let joined = element_stack
            .iter()
            .map(|frame| frame.local_name.as_str())
            .collect::<Vec<_>>()
            .join("/");
        return Err(format_invalid_atom_feed(format!(
            "unclosed element(s): {joined}"
        )));
    }
    Ok(AtomFeed {
        total_results: total_results.flatten(),
        entries,
    })
}

#[must_use]
pub fn match_versioned_work_id(spec: &ScholarlySourceSpec, left: &str, right: &str) -> bool {
    let (Some(norm_left), Some(norm_right)) = (
        normalize_comparable_work_id(spec, left),
        normalize_comparable_work_id(spec, right),
    ) else {
        return false;
    };
    norm_left.eq_ignore_ascii_case(&norm_right)
}

/// Compares two scholarly identifiers for version-bound evidence agreement while preserving
/// explicit revision suffixes (such as `arxiv:2401.00001v1` vs `arxiv:2401.00001v2` and
/// `hexagon:2612.01095v1` vs `hexagon:2612.01095v2`).
#[must_use]
pub fn match_exact_evidence_version_id(
    spec: &ScholarlySourceSpec,
    left: &str,
    right: &str,
) -> bool {
    let (Some(norm_left), Some(norm_right)) = (
        normalize_comparable_evidence_version_id(spec, left),
        normalize_comparable_evidence_version_id(spec, right),
    ) else {
        return false;
    };
    norm_left.eq_ignore_ascii_case(&norm_right)
}

pub fn validate_filter_byte_limits(
    spec: &ScholarlySourceSpec,
    params: &[(&str, &str)],
) -> CoreResult<()> {
    let Some(limit) = spec.max_filter_value_bytes else {
        return Ok(());
    };
    for (name, value) in params {
        let normalized_name = name.to_ascii_lowercase();
        if HEXAGON_WORKS_TEXT_FILTER_KEYS.contains(&normalized_name.as_str()) {
            let byte_len = value.len();
            if byte_len > limit {
                return Err(CoreError::Validation(format!(
                    "filter_value_too_long: parameter '{name}' is {byte_len} UTF-8 bytes, exceeding limit of {limit} bytes for source '{}'",
                    spec.source_id
                )));
            }
        } else if normalized_name == ATOM_SEARCH_QUERY_PARAM_KEY {
            for term in split_search_query_terms(value) {
                let byte_len = term.len();
                if byte_len > limit {
                    return Err(CoreError::Validation(format!(
                        "filter_value_too_long: parameter '{name}' contains a term of {byte_len} UTF-8 bytes, exceeding limit of {limit} bytes for source '{}'",
                        spec.source_id
                    )));
                }
            }
        }
    }
    Ok(())
}

fn read_optional_works_id_field<'a>(
    obj: &'a Map<String, Value>,
    field: &str,
    idx: usize,
) -> CoreResult<Option<&'a str>> {
    match obj.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(raw)) => {
            let trimmed = raw.trim();
            Ok((!trimmed.is_empty()).then_some(trimmed))
        }
        Some(_) => Err(CoreError::Validation(format!(
            "invalid_works_response: item at index {idx} field '{field}' must be a string or null"
        ))),
    }
}

/// Returns the query endpoints supported by `execute_live_source_query` for a registered source.
#[must_use]
pub fn live_query_endpoints_for_source(source_id: &str) -> &'static [&'static str] {
    match source_id.trim().to_ascii_lowercase().as_str() {
        "arxiv" => &["atom"],
        "hexagon" => &["works", "atom"],
        "crossref" | "openalex" => &["works"],
        _ => &[],
    }
}

/// Returns the default query endpoint for a registered scholarly source.
#[must_use]
pub fn default_live_query_endpoint(source_id: &str) -> &'static str {
    match source_id.trim().to_ascii_lowercase().as_str() {
        "arxiv" => "atom",
        _ => "works",
    }
}

pub(crate) fn extract_crossref_works_json_ids(body: &Value) -> CoreResult<Vec<String>> {
    let items = body
        .get("message")
        .and_then(|m| m.get("items"))
        .and_then(Value::as_array)
        .ok_or_else(|| {
            CoreError::Validation(
                "invalid_works_response: expected Crossref JSON object with array 'message.items'"
                    .into(),
            )
        })?;
    let mut seen = HashSet::new();
    let mut ids = Vec::new();
    for (idx, item) in items.iter().enumerate() {
        let Some(obj) = item.as_object() else {
            return Err(CoreError::Validation(format!(
                "invalid_works_response: Crossref item at index {idx} must be a JSON object"
            )));
        };
        let Some(raw_doi) = obj.get("DOI").and_then(Value::as_str).map(str::trim) else {
            continue;
        };
        if raw_doi.is_empty() {
            continue;
        }
        let lower_doi = raw_doi.to_ascii_lowercase();
        let canonical = format!("crossref:{lower_doi}");
        if seen.insert(lower_doi) {
            ids.push(canonical);
        }
    }
    Ok(ids)
}

pub(crate) fn extract_openalex_works_json_ids(body: &Value) -> CoreResult<Vec<String>> {
    let items = body
        .get("results")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            CoreError::Validation(
                "invalid_works_response: expected OpenAlex JSON object with array 'results'".into(),
            )
        })?;
    let mut seen = HashSet::new();
    let mut ids = Vec::new();
    for (idx, item) in items.iter().enumerate() {
        let Some(obj) = item.as_object() else {
            return Err(CoreError::Validation(format!(
                "invalid_works_response: OpenAlex item at index {idx} must be a JSON object"
            )));
        };
        let Some(raw_id) = obj.get("id").and_then(Value::as_str).map(str::trim) else {
            continue;
        };
        if raw_id.is_empty() {
            continue;
        }
        let canonical = if raw_id.to_ascii_lowercase().starts_with("openalex:") {
            raw_id.to_string()
        } else {
            format!("openalex:{raw_id}")
        };
        if seen.insert(canonical.to_ascii_lowercase()) {
            ids.push(canonical);
        }
    }
    Ok(ids)
}

pub(crate) fn extract_hexagon_works_json_ids(body: &Value) -> CoreResult<Vec<String>> {
    let hex_spec = require_scholarly_source("hexagon")?;
    let items = extract_hexagon_works_array(body)?;
    let mut seen = HashSet::new();
    let mut ids = Vec::new();
    for (idx, item) in items.iter().enumerate() {
        let Some(obj) = item.as_object() else {
            return Err(CoreError::Validation(format!(
                "invalid_works_response: item at index {idx} must be a JSON object"
            )));
        };
        let id_val = read_optional_works_id_field(obj, "id", idx)?;
        let hexagon_id_val = read_optional_works_id_field(obj, "hexagon_id", idx)?;
        let Some(raw) = id_val.or(hexagon_id_val) else {
            continue;
        };
        let bare_id = extract_atom_entry_raw_id(raw, hex_spec);
        if !bare_id.is_empty() {
            let canonical = format!("{}{bare_id}", hex_spec.id_prefix);
            if seen.insert(canonical.to_ascii_lowercase()) {
                ids.push(canonical);
            }
        }
    }
    Ok(ids)
}

fn is_search_query_delimiter(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '+' | '(' | ')')
}

fn is_search_field_prefix(token: &str) -> bool {
    ATOM_SEARCH_FIELD_PREFIXES
        .iter()
        .any(|prefix| token.eq_ignore_ascii_case(prefix))
}

fn strip_search_field_prefix(token: &str) -> &str {
    for prefix in ATOM_SEARCH_FIELD_PREFIXES {
        if let Some(rest) = strip_ascii_prefix_ignore_case(token, prefix) {
            return rest;
        }
    }
    token
}

fn split_search_query_terms(raw: &str) -> Vec<&str> {
    let mut terms = Vec::new();
    let mut cursor = 0;
    while let Some(rest) = raw.get(cursor..) {
        let trimmed_offset = rest
            .find(|ch: char| !is_search_query_delimiter(ch))
            .unwrap_or(rest.len());
        cursor += trimmed_offset;
        let Some(tail) = raw.get(cursor..) else {
            break;
        };
        if tail.is_empty() {
            break;
        }
        if let Some(after_open) = tail.strip_prefix('"') {
            let close_offset = after_open.find('"').unwrap_or(after_open.len());
            if let Some(phrase) = after_open.get(..close_offset)
                && !phrase.is_empty()
            {
                terms.push(phrase);
            }
            cursor += 1 + close_offset + usize::from(close_offset < after_open.len());
            continue;
        }
        let end_offset = tail
            .find(|ch: char| is_search_query_delimiter(ch) || ch == '"')
            .unwrap_or(tail.len());
        let Some(token) = tail.get(..end_offset) else {
            break;
        };
        cursor += end_offset;
        if raw.get(cursor..).is_some_and(|rem| rem.starts_with('"'))
            && is_search_field_prefix(token)
        {
            continue;
        }
        if ATOM_BOOLEAN_KEYWORDS.contains(&token) {
            continue;
        }
        let stripped = strip_search_field_prefix(token);
        if !stripped.is_empty() {
            terms.push(stripped);
        }
    }
    terms
}

fn extract_hexagon_works_array(body: &Value) -> CoreResult<&[Value]> {
    if let Some(items) = body.as_array() {
        return Ok(items.as_slice());
    }
    let Some(obj) = body.as_object() else {
        return Err(CoreError::Validation(
            "invalid_works_response: expected a JSON array or object".into(),
        ));
    };
    for key in HEXAGON_WORKS_ARRAY_KEYS {
        if let Some(field_val) = obj.get(*key) {
            return field_val.as_array().map(Vec::as_slice).ok_or_else(|| {
                CoreError::Validation(format!(
                    "invalid_works_response: field '{key}' must be a JSON array"
                ))
            });
        }
    }
    Err(CoreError::Validation(
        "invalid_works_response: expected a top-level array or an object with 'data', 'works', 'items', or 'results'"
            .into(),
    ))
}

#[must_use]
pub fn format_persistent_abs_url(spec: &ScholarlySourceSpec, bare_id: &str) -> Option<String> {
    let trimmed = bare_id.trim();
    if trimmed.is_empty() {
        return None;
    }
    spec.abs_base_url.map(|base| format!("{base}{trimmed}"))
}

fn extract_source_url_candidate(
    raw_url: &str,
    spec: &ScholarlySourceSpec,
    allow_root_path: bool,
    allow_query_or_fragment: bool,
    peel_spec_prefix: bool,
) -> Option<String> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
        return None;
    }
    let after_scheme = strip_http_scheme(trimmed)?;
    let before_query = after_scheme.split(['?', '#']).next()?;
    if before_query.contains('\\') {
        return None;
    }
    let raw_path = before_query
        .find('/')
        .and_then(|idx| before_query.get(idx + 1..))?;
    if raw_path.split('/').any(|segment| {
        segment == ".."
            || segment.eq_ignore_ascii_case("%2e%2e")
            || segment.eq_ignore_ascii_case(".%2e")
            || segment.eq_ignore_ascii_case("%2e.")
    }) {
        return None;
    }

    let parsed = Url::parse(trimmed).ok()?;
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.port().is_some()
    {
        return None;
    }
    if !allow_query_or_fragment && (parsed.query().is_some() || parsed.fragment().is_some()) {
        return None;
    }

    let base_url = Url::parse(spec.abs_base_url?).ok()?;
    let raw_host = parsed.host_str()?;
    let base_host = base_url.host_str()?;
    let norm_host = strip_ascii_prefix_ignore_case(raw_host, WWW_HOST_PREFIX).unwrap_or(raw_host);
    let norm_base_host =
        strip_ascii_prefix_ignore_case(base_host, WWW_HOST_PREFIX).unwrap_or(base_host);
    let host_matches = norm_host.eq_ignore_ascii_case(norm_base_host)
        || (spec.source_id == "arxiv" && raw_host.eq_ignore_ascii_case(ARXIV_EXPORT_HOST));
    if !host_matches {
        return None;
    }

    let segments: Vec<&str> = parsed
        .path()
        .split('/')
        .filter(|segment| !segment.is_empty() && *segment != ".")
        .collect();
    let normalized_path = segments.join("/");
    if normalized_path.is_empty() {
        return None;
    }

    let base_prefix = base_url.path().trim_matches('/');
    let first_segment = segments.first().copied();
    let extracted = if base_prefix.is_empty() {
        if segments.len() == 1 && first_segment.is_some_and(is_reserved_root_segment) {
            return None;
        }
        normalized_path.as_str()
    } else if normalized_path.eq_ignore_ascii_case(base_prefix) {
        return None;
    } else if let Some(rest) = normalized_path
        .strip_prefix(base_prefix)
        .and_then(|tail| tail.strip_prefix('/'))
    {
        rest
    } else if allow_root_path
        && segments.len() == 1
        && first_segment.is_some_and(|segment| !is_reserved_root_segment(segment))
    {
        normalized_path.as_str()
    } else {
        return None;
    };

    let trimmed_extracted = extracted.trim().trim_end_matches('/').trim();
    let candidate = if peel_spec_prefix {
        peel_repeated_source_prefix(trimmed_extracted, spec.id_prefix)
            .trim_end_matches('/')
            .trim()
    } else {
        trimmed_extracted
    };
    is_clean_bare_id(candidate, allows_bare_id_colon(spec)).then(|| candidate.to_string())
}

fn allows_bare_id_colon(spec: &ScholarlySourceSpec) -> bool {
    matches!(spec.source_id, "doi" | "crossref" | "datacite")
}

fn peel_repeated_source_prefix<'a>(mut value: &'a str, id_prefix: &str) -> &'a str {
    if id_prefix.is_empty() {
        return value.trim();
    }
    loop {
        let trimmed = value.trim();
        let Some(rest) = strip_ascii_prefix_ignore_case(trimmed, id_prefix) else {
            return trimmed;
        };
        value = rest;
    }
}

fn is_clean_bare_id(candidate: &str, allow_colon: bool) -> bool {
    !candidate.is_empty()
        && !candidate.chars().any(char::is_whitespace)
        && (allow_colon || !candidate.contains(':'))
        && !candidate.contains(SCHEME_SEPARATOR_STR)
        && strip_ascii_prefix_ignore_case(candidate, URL_ID_PREFIX).is_none()
        && find_scholarly_source_by_prefix(candidate).is_none()
}

fn is_reserved_root_segment(segment: &str) -> bool {
    let lower = segment.to_ascii_lowercase();
    RESERVED_ROOT_PATH_SEGMENTS.contains(&lower.as_str())
}

fn strip_http_scheme(value: &str) -> Option<&str> {
    strip_ascii_prefix_ignore_case(value, HTTPS_SCHEME_PREFIX)
        .or_else(|| strip_ascii_prefix_ignore_case(value, HTTP_SCHEME_PREFIX))
}

fn normalize_collapsed_whitespace(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn normalize_optional_trimmed(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn normalize_comparable_evidence_version_id(
    spec: &ScholarlySourceSpec,
    raw_id: &str,
) -> Option<String> {
    let trimmed = raw_id.trim();
    let remainder = strip_ascii_prefix_ignore_case(trimmed, spec.id_prefix).unwrap_or(trimmed);
    let bare = remainder.trim().trim_end_matches('/').trim();
    if !is_clean_bare_id(bare, allows_bare_id_colon(spec)) {
        return None;
    }
    Some(bare.to_string())
}

fn normalize_comparable_work_id(spec: &ScholarlySourceSpec, raw_id: &str) -> Option<String> {
    let bare = normalize_comparable_evidence_version_id(spec, raw_id)?;
    if spec.has_version_suffix {
        Some(strip_version_suffix(&bare))
    } else {
        Some(bare)
    }
}

fn is_atom_namespace(ns: &ResolveResult<'_>) -> bool {
    matches!(ns, ResolveResult::Bound(bound) if bound.as_ref() == ATOM_NAMESPACE_URI)
}

fn is_arxiv_namespace(ns: &ResolveResult<'_>) -> bool {
    matches!(ns, ResolveResult::Bound(bound) if bound.as_ref() == ARXIV_ATOM_NAMESPACE_URI)
}

fn is_inside_entry(stack: &[ElementFrame]) -> bool {
    matches!(
        stack,
        [feed, entry] if feed.kind == ElementKind::Feed && entry.kind == ElementKind::Entry
    )
}

fn is_leaf_active(stack: &[ElementFrame]) -> bool {
    matches!(
        stack.last().map(|frame| frame.kind),
        Some(ElementKind::Leaf(_))
    )
}

fn validate_root_tag(
    ns: &ResolveResult<'_>,
    local_name: &str,
    saw_root: &mut bool,
) -> CoreResult<()> {
    if *saw_root {
        return Err(format_invalid_atom_feed("multiple root elements"));
    }
    if local_name != ATOM_ROOT_TAG_NAME {
        return Err(format_invalid_atom_feed(format!(
            "expected root element '{ATOM_ROOT_TAG_NAME}', found '{local_name}'"
        )));
    }
    if !is_atom_namespace(ns) {
        return Err(format_invalid_atom_feed(format!(
            "expected Atom namespace '{ATOM_NAMESPACE_URI}'"
        )));
    }
    *saw_root = true;
    Ok(())
}

fn classify_element_kind(
    stack: &[ElementFrame],
    ns: &ResolveResult<'_>,
    local_name: &str,
) -> ElementKind {
    if is_inside_entry(stack) {
        if is_atom_namespace(ns) {
            return match local_name {
                "author" => ElementKind::Author,
                "id" => ElementKind::Leaf(LeafField::EntryId),
                "title" => ElementKind::Leaf(LeafField::EntryTitle),
                "summary" => ElementKind::Leaf(LeafField::EntrySummary),
                "published" => ElementKind::Leaf(LeafField::EntryPublished),
                "updated" => ElementKind::Leaf(LeafField::EntryUpdated),
                _ => ElementKind::Other,
            };
        }
        if is_arxiv_namespace(ns) && local_name == "doi" {
            return ElementKind::Leaf(LeafField::EntryDoi);
        }
        return ElementKind::Other;
    }
    match stack {
        [feed] if feed.kind == ElementKind::Feed => {
            if is_atom_namespace(ns) && local_name == "entry" {
                ElementKind::Entry
            } else if matches!(
                ns,
                ResolveResult::Bound(bound)
                    if matches!(
                        bound.as_ref(),
                        OPENSEARCH_1_1_NAMESPACE_URI | OPENSEARCH_1_0_NAMESPACE_URI
                    )
            ) && local_name == "totalResults"
            {
                ElementKind::Leaf(LeafField::TotalResults)
            } else {
                ElementKind::Other
            }
        }
        [feed, entry, author]
            if feed.kind == ElementKind::Feed
                && entry.kind == ElementKind::Entry
                && author.kind == ElementKind::Author =>
        {
            if is_atom_namespace(ns) && local_name == "name" {
                ElementKind::Leaf(LeafField::AuthorName)
            } else {
                ElementKind::Other
            }
        }
        _ => ElementKind::Other,
    }
}

fn commit_leaf_field(
    field: LeafField,
    raw_text: String,
    total_results: &mut Option<Option<u64>>,
    current_entry: &mut Option<AtomEntryBuilder>,
) {
    if field == LeafField::TotalResults {
        if total_results.is_none() {
            *total_results = Some(raw_text.trim().parse::<u64>().ok());
        }
        return;
    }
    let Some(entry) = current_entry.as_mut() else {
        return;
    };
    match field {
        LeafField::TotalResults => {}
        LeafField::EntryId => {
            if entry.raw_id.is_none() {
                entry.raw_id = Some(raw_text);
            }
        }
        LeafField::EntryTitle => {
            if entry.title.is_none() {
                entry.title = Some(normalize_collapsed_whitespace(&raw_text));
            }
        }
        LeafField::EntrySummary => {
            if entry.summary.is_none() {
                entry.summary = Some(normalize_collapsed_whitespace(&raw_text));
            }
        }
        LeafField::EntryPublished => {
            if entry.published.is_none() {
                entry.published = Some(normalize_optional_trimmed(&raw_text));
            }
        }
        LeafField::EntryUpdated => {
            if entry.updated.is_none() {
                entry.updated = Some(normalize_optional_trimmed(&raw_text));
            }
        }
        LeafField::EntryDoi => {
            if entry.doi.is_none() {
                entry.doi = Some(normalize_optional_trimmed(&raw_text));
            }
        }
        LeafField::AuthorName => {
            if entry.current_author.is_none() {
                entry.current_author = Some(normalize_collapsed_whitespace(&raw_text));
            }
        }
    }
}

fn apply_entry_element_attributes(
    element: &BytesStart<'_>,
    ns: &ResolveResult<'_>,
    local_name: &str,
    xml_version: XmlVersion,
    entry: &mut AtomEntryBuilder,
) -> CoreResult<()> {
    if is_arxiv_namespace(ns)
        && local_name == "primary_category"
        && entry.primary_category.is_none()
    {
        entry.primary_category = read_decoded_attribute(element, "term", xml_version)?;
    } else if is_atom_namespace(ns)
        && local_name == "link"
        && let Some(href) = read_decoded_attribute(element, "href", xml_version)?
    {
        entry.links.push(href);
    }
    Ok(())
}

fn read_decoded_attribute(
    element: &BytesStart<'_>,
    attr_name: &str,
    xml_version: XmlVersion,
) -> CoreResult<Option<String>> {
    for attr_result in element.attributes() {
        let attr = attr_result.map_err(format_invalid_atom_feed)?;
        if attr.key.as_ref() == attr_name {
            let decoded = attr
                .normalized_value(xml_version)
                .map_err(format_invalid_atom_feed)?;
            let trimmed = decoded.trim();
            if !trimmed.is_empty() {
                return Ok(Some(trimmed.to_string()));
            }
        }
    }
    Ok(None)
}

fn format_invalid_atom_feed(detail: impl Display) -> CoreError {
    CoreError::Validation(format!("invalid_atom_feed: {detail}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_atom_feed_decodes_cdata_entities_and_total_results_with_prefix() -> CoreResult<()> {
        let hexagon = require_scholarly_source("HEXAGON")?;
        let xml = "\u{feff}<?xml version=\"1.0\" encoding=\"UTF-8\"?>
<feed xmlns=\"http://www.w3.org/2005/Atom\" xmlns:opensearch=\"http://a9.com/-/spec/opensearch/1.1/\" xmlns:arxiv=\"http://arxiv.org/schemas/atom\" xmlns:ext=\"http://example.com/ext\">
  <id>https://hexagonmath.org/api/query</id>
  <title>Feed Title Must Not Leak</title>
  <updated>2026-12-10T00:00:00Z</updated>
  <link href=\"https://hexagonmath.org/feed.xml\" />
  <opensearch:totalResults>7</opensearch:totalResults>
  <opensearch:totalResults>99</opensearch:totalResults>
  <entry>
    <ext:id>https://hexagonmath.org/abs/0000.00000v1</ext:id>
    <id>https://hexagonmath.org/abs/2612.01095v1?ref=atom#top</id>
    <id>https://hexagonmath.org/abs/9999.99999v9</id>
    <ext:title>Foreign Title Ignored</ext:title>
    <title><![CDATA[Sharp Bounds for ]]>
      A &amp; B &#x2264; &#67;</title>
    <title>Duplicate Title Ignored</title>
    <summary>  Line one
      <![CDATA[<x & y>]]> and &quot;quoted&quot;  </summary>
    <author><name>  Ada   Lovelace </name><name>Second Name Ignored</name><affiliation>London</affiliation></author>
    <contributor><name>Ignored Contributor</name></contributor>
    <published> 2026-12-01T12:00:00Z </published>
    <updated> 2026-12-02T12:00:00Z </updated>
    <arxiv:primary_category term=\"math.NT\" />
    <arxiv:doi> 10.1234/hex.2612.01095 </arxiv:doi>
    <link rel=\"alternate\" href=\"https://hexagonmath.org/abs/2612.01095v1?a=1&amp;b=2\" />
    <opensearch:totalResults>999</opensearch:totalResults>
  </entry>
</feed>";
        let feed = parse_atom_feed(xml, hexagon)?;
        assert_eq!(feed.total_results, Some(7));
        let entry = feed
            .entries
            .first()
            .ok_or_else(|| CoreError::Validation("expected one Atom entry".into()))?;
        assert_eq!(feed.entries.len(), 1);
        assert_eq!(entry.raw_id, "2612.01095v1");
        assert_eq!(entry.canonical_id, "hexagon:2612.01095v1");
        assert_eq!(entry.base_id, "hexagon:2612.01095");
        assert!(matches_atom_entry_id(hexagon, entry, "2612.01095"));
        assert_eq!(entry.title, "Sharp Bounds for A & B \u{2264} C");
        assert_eq!(entry.summary, "Line one <x & y> and \"quoted\"");
        assert_eq!(entry.authors, vec!["Ada Lovelace".to_string()]);
        assert_eq!(entry.published.as_deref(), Some("2026-12-01T12:00:00Z"));
        assert_eq!(entry.updated.as_deref(), Some("2026-12-02T12:00:00Z"));
        assert_eq!(entry.primary_category.as_deref(), Some("math.NT"));
        assert_eq!(entry.doi.as_deref(), Some("10.1234/hex.2612.01095"));
        assert_eq!(
            entry.links,
            vec!["https://hexagonmath.org/abs/2612.01095v1?a=1&b=2".to_string()]
        );
        Ok(())
    }

    #[test]
    fn parse_atom_feed_returns_empty_entries_on_valid_zero_hit_feed() -> CoreResult<()> {
        let arxiv = require_scholarly_source("arxiv")?;
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom" xmlns:opensearch="http://a9.com/-/spec/opensearch/1.1/">
  <title>ArXiv Query</title>
  <opensearch:totalResults>0</opensearch:totalResults>
</feed>"#;
        let feed = parse_atom_feed(xml, arxiv)?;
        assert_eq!(feed.total_results, Some(0));
        assert!(feed.entries.is_empty());

        for minimal in [
            r#"<feed xmlns="http://www.w3.org/2005/Atom" />"#,
            "\u{feff}<feed xmlns=\"http://www.w3.org/2005/Atom\" />",
            r#"<atom:feed xmlns:atom="http://www.w3.org/2005/Atom" />"#,
        ] {
            let parsed = parse_atom_feed(minimal, arxiv)?;
            assert_eq!(parsed.total_results, None);
            assert!(parsed.entries.is_empty());
        }
        Ok(())
    }

    #[test]
    fn parse_atom_feed_rejects_html_and_non_atom_xml() -> CoreResult<()> {
        let hexagon = require_scholarly_source("hexagon")?;
        let invalid_inputs = [
            "",
            "   \n\t ",
            "<!DOCTYPE html><html><body>502 Bad Gateway</body></html>",
            r#"<!DOCTYPE feed><feed xmlns="http://www.w3.org/2005/Atom" />"#,
            r#"<?xml version="1.0"?><?xml version="1.0"?><feed xmlns="http://www.w3.org/2005/Atom" />"#,
            r#"<feed xmlns="http://www.w3.org/2005/Atom"><?xml version="1.0"?></feed>"#,
            "<feed />",
            r#"<feed xmlns="http://example.com/not-atom" />"#,
            "<foo:feed />",
            "\u{feff}\u{feff}<feed xmlns=\"http://www.w3.org/2005/Atom\" />",
            r#"<rss version="2.0"><channel><title>Not Atom</title></channel></rss>"#,
            r#"<feed xmlns="http://www.w3.org/2005/Atom"><entry><title>Truncated</title>"#,
            r#"<feed xmlns="http://www.w3.org/2005/Atom"><entry><title>Mismatch</summary></entry></feed>"#,
            r#"<feed xmlns="http://www.w3.org/2005/Atom"><entry><title>&unknown;</title></entry></feed>"#,
            r#"<feed xmlns="http://www.w3.org/2005/Atom" /><feed xmlns="http://www.w3.org/2005/Atom" />"#,
        ];
        for sample in invalid_inputs {
            let err = match parse_atom_feed(sample, hexagon) {
                Ok(_) => {
                    return Err(CoreError::Validation(format!(
                        "expected invalid Atom input to fail: {sample:?}"
                    )));
                }
                Err(err) => err,
            };
            assert!(err.to_string().starts_with("invalid_atom_feed:"));
        }
        Ok(())
    }

    #[test]
    fn strip_version_suffix_handles_new_and_old_ids() -> CoreResult<()> {
        let arxiv = require_scholarly_source("arxiv")?;
        let hexagon = require_scholarly_source("hexagon")?;
        assert_eq!(strip_version_suffix("2612.01095v1"), "2612.01095");
        assert_eq!(strip_version_suffix("2612.01095V12"), "2612.01095");
        assert_eq!(strip_version_suffix("2612.01095"), "2612.01095");
        assert_eq!(strip_version_suffix("2612.01095 v1"), "2612.01095 v1");
        assert_eq!(strip_version_suffix("2612.01095\tv2"), "2612.01095\tv2");
        assert_eq!(strip_version_suffix(" math/0601001v2 "), "math/0601001");
        assert_eq!(strip_version_suffix("math/0601001"), "math/0601001");
        assert_eq!(strip_version_suffix("v2"), "v2");
        assert_eq!(strip_version_suffix("2612.01095v"), "2612.01095v");
        assert_eq!(strip_version_suffix("2612.01095v1v2"), "2612.01095v1");

        assert_eq!(
            extract_atom_entry_raw_id("https://hexagonmath.org/2612.01095v1/", hexagon),
            "2612.01095v1"
        );
        assert_eq!(
            extract_atom_entry_raw_id("https://www.hexagonmath.org:443/abs/2612.01095v1", hexagon),
            "2612.01095v1"
        );
        assert_eq!(
            extract_atom_entry_raw_id(
                "https://hexagonmath.org/abs/hexagon:HEXAGON:2612.01095v1",
                hexagon,
            ),
            "2612.01095v1"
        );
        assert_eq!(
            extract_atom_entry_raw_id("http://arxiv.org/abs/math/0601001v2", arxiv),
            "math/0601001v2"
        );
        assert_eq!(
            extract_atom_entry_raw_id("http://export.arxiv.org/abs/2401.00001v3", arxiv),
            "2401.00001v3"
        );
        assert_eq!(
            extract_atom_entry_raw_id("HEXAGON:2612.01095v1", hexagon),
            "2612.01095v1"
        );
        assert_eq!(extract_atom_entry_raw_id("arxiv:2612.01095v1", hexagon), "");
        assert_eq!(
            extract_atom_entry_raw_id("https://arxiv.org/abs/2612.01095v1", hexagon),
            ""
        );
        assert_eq!(
            extract_atom_entry_raw_id("https://hexagonmath.org/abs/arxiv:2612.01095v1", hexagon),
            ""
        );
        assert_eq!(
            extract_atom_entry_raw_id("https://hexagonmath.org/abs/../2612.01095v1", hexagon),
            ""
        );
        assert_eq!(
            extract_atom_entry_raw_id("https://hexagonmath.org/api", hexagon),
            ""
        );
        assert_eq!(
            extract_atom_entry_raw_id("https://hexagonmath.org/abs/", hexagon),
            ""
        );

        assert_eq!(
            extract_source_url_bare_id(
                "https://www.hexagonmath.org:443/abs/2612.01095v1",
                hexagon,
                false,
                false,
            ),
            Some("2612.01095v1".to_string())
        );
        assert_eq!(
            extract_source_url_bare_id(
                "http://www.arxiv.org:80//abs/./2401.00001v2/",
                arxiv,
                false,
                false,
            ),
            Some("2401.00001v2".to_string())
        );
        assert_eq!(
            extract_source_url_bare_id(
                "https://hexagonmath.org:8443/abs/2612.01095v1",
                hexagon,
                false,
                false,
            ),
            None
        );
        assert_eq!(
            extract_source_url_bare_id(
                "https://www.www.hexagonmath.org/abs/2612.01095v1",
                hexagon,
                false,
                false,
            ),
            None
        );
        assert_eq!(
            extract_source_url_bare_id(
                "https://user@hexagonmath.org/abs/2612.01095v1",
                hexagon,
                false,
                false,
            ),
            None
        );
        assert_eq!(
            extract_source_url_bare_id(
                "https://hexagonmath.org/abs/2612.01095v1?a=1",
                hexagon,
                false,
                false,
            ),
            None
        );
        assert_eq!(
            extract_source_url_bare_id(
                "https://hexagonmath.org/abs/2612.01095v1?a=1",
                hexagon,
                false,
                true,
            ),
            Some("2612.01095v1".to_string())
        );
        assert_eq!(
            extract_source_url_bare_id(
                "https://hexagonmath.org/abs/foo/../2612.01095v1",
                hexagon,
                true,
                true,
            ),
            None
        );
        assert_eq!(
            extract_source_url_bare_id(
                "https://hexagonmath.org/abs/%2e%2e/2612.01095v1",
                hexagon,
                true,
                true,
            ),
            None
        );
        assert_eq!(
            extract_source_url_bare_id(
                "https://hexagonmath.org/abs/hexagon:2612.01095v1",
                hexagon,
                false,
                false,
            ),
            None
        );
        assert_eq!(
            extract_source_url_bare_id(
                "https://hexagonmath.org/2612.01095v1",
                hexagon,
                true,
                false
            ),
            Some("2612.01095v1".to_string())
        );
        assert_eq!(
            extract_source_url_bare_id(
                "https://hexagonmath.org/2612.01095v1",
                hexagon,
                false,
                false,
            ),
            None
        );
        assert_eq!(
            extract_source_url_bare_id("https://hexagonmath.org/pdf", hexagon, true, false),
            None
        );
        assert_eq!(
            build_atom_id_query_url("https://arxiv.org/", arxiv, "2401.00001v1"),
            "https://arxiv.org/api/query?id_list=2401.00001v1&max_results=1"
        );
        assert_eq!(
            build_atom_id_query_url("https://hexagonmath.org/", hexagon, "2612.01095v1"),
            "https://hexagonmath.org/api/query?id_list=2612.01095v1"
        );
        assert_eq!(
            find_scholarly_source_by_prefix("  Hexagon:2612.01095v1 "),
            Some((hexagon, "2612.01095v1"))
        );
        assert_eq!(
            format_persistent_abs_url(hexagon, " 2612.01095v1 "),
            Some("https://hexagonmath.org/abs/2612.01095v1".to_string())
        );
        assert_eq!(format_persistent_abs_url(hexagon, "   "), None);
        Ok(())
    }

    #[test]
    fn match_versioned_work_id_respects_has_version_suffix() -> CoreResult<()> {
        let arxiv = require_scholarly_source("arxiv")?;
        let hexagon = require_scholarly_source("hexagon")?;
        let doi = require_scholarly_source("doi")?;
        assert!(match_versioned_work_id(
            arxiv,
            "arxiv:2401.00001v1",
            "2401.00001V2"
        ));
        assert!(match_versioned_work_id(
            hexagon,
            "hexagon:2612.01095v1/",
            "hexagon:2612.01095"
        ));
        assert!(!match_versioned_work_id(
            hexagon,
            "arxiv:2612.01095v1",
            "hexagon:2612.01095v1"
        ));
        assert!(!match_versioned_work_id(
            arxiv,
            "arxiv:2612.01095v1",
            "hexagon:2612.01095v1"
        ));
        assert!(!match_versioned_work_id(
            hexagon,
            "hexagon:hexagon:2612.01095v1",
            "hexagon:2612.01095v1"
        ));
        assert!(!match_versioned_work_id(
            hexagon,
            "hexagon:arxiv:2612.01095v1",
            "hexagon:2612.01095v1"
        ));
        assert!(!match_versioned_work_id(
            hexagon,
            "url:2612.01095v1",
            "2612.01095v1"
        ));
        assert!(!match_versioned_work_id(
            hexagon,
            "https://hexagonmath.org/abs/2612.01095v1",
            "2612.01095v1"
        ));
        assert!(!match_versioned_work_id(
            hexagon,
            "2612.01095 v1",
            "2612.01095"
        ));
        assert!(!match_versioned_work_id(
            doi,
            "doi:10.1000/test.v1",
            "doi:10.1000/test.v2"
        ));
        assert!(match_versioned_work_id(
            doi,
            "DOI:10.1000/Test.v1",
            "10.1000/test.v1"
        ));
        assert!(match_versioned_work_id(
            doi,
            "doi:10.1002/foo:bar",
            "10.1002/FOO:bar"
        ));
        assert_eq!(extract_atom_entry_raw_id("zbmath:1234.56789", hexagon), "");
        assert!(!match_versioned_work_id(arxiv, "arxiv:  ", "arxiv:"));

        let empty_entry = AtomEntryBuilder::default().build_entry(hexagon);
        assert!(!matches_atom_entry_id(
            hexagon,
            &empty_entry,
            "2612.01095v1"
        ));
        Ok(())
    }

    #[test]
    fn match_exact_evidence_version_id_preserves_explicit_revisions() -> CoreResult<()> {
        let arxiv = require_scholarly_source("arxiv")?;
        let hexagon = require_scholarly_source("hexagon")?;
        let doi = require_scholarly_source("doi")?;
        assert!(match_exact_evidence_version_id(
            arxiv,
            "arxiv:2401.00001v1",
            "ARXIV:2401.00001V1/"
        ));
        assert!(!match_exact_evidence_version_id(
            arxiv,
            "arxiv:2401.00001v1",
            "arxiv:2401.00001v2"
        ));
        assert!(!match_exact_evidence_version_id(
            arxiv,
            "arxiv:2401.00001v1",
            "arxiv:2401.00001"
        ));
        assert!(match_exact_evidence_version_id(
            hexagon,
            "hexagon:2612.01095v2",
            "HEXAGON:2612.01095V2"
        ));
        assert!(!match_exact_evidence_version_id(
            hexagon,
            "hexagon:2612.01095v1",
            "hexagon:2612.01095v2"
        ));
        assert!(!match_exact_evidence_version_id(
            hexagon,
            "hexagon:2612.01095v1",
            "hexagon:2612.01095"
        ));
        assert!(!match_exact_evidence_version_id(
            arxiv,
            "arxiv:2401.00001v1",
            "hexagon:2401.00001v1"
        ));
        assert!(match_exact_evidence_version_id(
            doi,
            "DOI:10.1000/Test.v1",
            "10.1000/test.v1"
        ));
        assert!(!match_exact_evidence_version_id(
            doi,
            "doi:10.1000/test.v1",
            "doi:10.1000/test.v2"
        ));
        Ok(())
    }

    #[test]
    fn scholarly_sources_excludes_pubmed_and_iacr_from_fulltext_import() -> CoreResult<()> {
        assert_eq!(SCHOLARLY_SOURCES.len(), 8);
        let pubmed = require_scholarly_source("pubmed")?;
        assert!(!pubmed.allows_fulltext_import);
        assert_eq!(
            pubmed.abs_base_url,
            Some("https://pubmed.ncbi.nlm.nih.gov/")
        );
        let iacr = require_scholarly_source("iacr")?;
        assert!(!iacr.allows_fulltext_import);
        assert!(!iacr.allows_live_query);
        assert!(!iacr.allows_automated_fulltext_fetch);
        assert!(iacr.is_persistent_locator);
        assert_eq!(iacr.abs_base_url, Some("https://eprint.iacr.org/"));
        assert!(is_valid_iacr_bare_id("2024/123"));
        assert!(is_valid_iacr_bare_id("2025/1234"));
        assert!(!is_valid_iacr_bare_id("24/123"));
        assert!(!is_valid_iacr_bare_id("2024/12"));
        assert!(!is_valid_iacr_bare_id("2024/12a4"));
        assert!(!is_valid_iacr_bare_id("2024/1234/v1"));
        assert_eq!(
            extract_source_url_bare_id("https://eprint.iacr.org/2024/1234", iacr, false, false),
            Some("2024/1234".into())
        );
        for source_id in [
            "arxiv", "hexagon", "crossref", "datacite", "doi", "openalex",
        ] {
            assert!(require_scholarly_source(source_id)?.allows_fulltext_import);
        }
        assert_eq!(require_scholarly_source("arxiv")?.default_pace_ms, 3000);
        assert_eq!(require_scholarly_source("hexagon")?.default_pace_ms, 500);
        assert_eq!(
            require_scholarly_source("hexagon")?.max_filter_value_bytes,
            Some(50)
        );
        assert_eq!(
            require_scholarly_source("doi")?.abs_base_url,
            Some("https://doi.org/")
        );
        for spec in SCHOLARLY_SOURCES {
            assert!(!spec.allows_automated_fulltext_fetch);
            assert_eq!(
                spec.allows_live_query,
                matches!(
                    spec.source_id,
                    "arxiv" | "crossref" | "hexagon" | "openalex"
                )
            );
            assert!(spec.is_persistent_locator);
            assert!(!spec.license_policy_note.is_empty());
        }
        Ok(())
    }

    #[test]
    fn validate_filter_byte_limits_enforces_utf8_byte_budget() -> CoreResult<()> {
        let hexagon = require_scholarly_source("hexagon")?;
        let arxiv = require_scholarly_source("arxiv")?;

        let exact_ascii = "a".repeat(50);
        validate_filter_byte_limits(hexagon, &[("q", &exact_ascii)])?;

        let over_ascii = "a".repeat(51);
        validate_filter_byte_limits(arxiv, &[("q", &over_ascii)])?;
        let ascii_err = match validate_filter_byte_limits(hexagon, &[("q", &over_ascii)]) {
            Ok(()) => {
                return Err(CoreError::Validation(
                    "expected 51-byte ASCII filter to fail".into(),
                ));
            }
            Err(err) => err.to_string(),
        };
        assert!(ascii_err.contains("filter_value_too_long:"));
        assert!(ascii_err.contains("'q'"));
        assert!(ascii_err.contains("51"));
        assert!(ascii_err.contains("50"));

        let within_utf8 = "\u{3042}".repeat(16);
        assert_eq!(within_utf8.len(), 48);
        validate_filter_byte_limits(hexagon, &[("title", &within_utf8)])?;

        let over_utf8 = format!("{within_utf8}\u{3042}");
        assert_eq!(over_utf8.len(), 51);
        let utf8_err = match validate_filter_byte_limits(hexagon, &[("title", &over_utf8)]) {
            Ok(()) => {
                return Err(CoreError::Validation(
                    "expected 51-byte multibyte UTF-8 filter to fail".into(),
                ));
            }
            Err(err) => err.to_string(),
        };
        assert!(utf8_err.contains("filter_value_too_long:"));
        assert!(utf8_err.contains("'title'"));
        assert!(utf8_err.contains("51"));
        assert!(utf8_err.contains("50"));

        let combined_ok = format!("ti:{} AND au:{}", "a".repeat(30), "b".repeat(30));
        validate_filter_byte_limits(hexagon, &[("search_query", &combined_ok)])?;

        let grouped_ok = format!(
            "(all:{}+OR+abs:{}) ANDNOT cat:math.NT",
            "a".repeat(30),
            "b".repeat(30)
        );
        validate_filter_byte_limits(hexagon, &[("search_query", &grouped_ok)])?;

        let prefixed_exact = format!("ti:{}", "a".repeat(50));
        validate_filter_byte_limits(hexagon, &[("search_query", &prefixed_exact)])?;

        let prefixed_over = format!("ti:{}", "a".repeat(51));
        let query_err =
            match validate_filter_byte_limits(hexagon, &[("search_query", &prefixed_over)]) {
                Ok(()) => {
                    return Err(CoreError::Validation(
                        "expected 51-byte search_query term to fail".into(),
                    ));
                }
                Err(err) => err.to_string(),
            };
        assert!(query_err.contains("filter_value_too_long:"));
        assert!(query_err.contains("search_query"));
        assert!(query_err.contains("51"));
        assert!(query_err.contains("50"));

        let quoted_over = format!("ti:\"{} {}\"", "a".repeat(25), "b".repeat(25));
        let quoted_err =
            match validate_filter_byte_limits(hexagon, &[("search_query", &quoted_over)]) {
                Ok(()) => {
                    return Err(CoreError::Validation(
                        "expected 51-byte quoted search_query phrase to fail".into(),
                    ));
                }
                Err(err) => err.to_string(),
            };
        assert!(quoted_err.contains("search_query"));
        assert!(quoted_err.contains("51"));

        let upper_key_err = match validate_filter_byte_limits(hexagon, &[("TITLE", &over_ascii)]) {
            Ok(()) => {
                return Err(CoreError::Validation(
                    "expected uppercase 51-byte filter key to fail".into(),
                ));
            }
            Err(err) => err.to_string(),
        };
        assert!(upper_key_err.contains("'TITLE'"));
        assert!(upper_key_err.contains("51"));

        let upper_query_err =
            match validate_filter_byte_limits(hexagon, &[("SEARCH_QUERY", &prefixed_over)]) {
                Ok(()) => {
                    return Err(CoreError::Validation(
                        "expected uppercase search_query key to fail".into(),
                    ));
                }
                Err(err) => err.to_string(),
            };
        assert!(upper_query_err.contains("SEARCH_QUERY"));
        assert!(upper_query_err.contains("51"));
        Ok(())
    }

    #[test]
    fn extract_hexagon_works_json_ids_handles_envelopes_dedup_and_invalid_shapes() -> CoreResult<()>
    {
        let payload = serde_json::json!({
            "data": [
                { "id": "2612.01095v1" },
                { "id": "https://hexagonmath.org/abs/2612.01095V1" },
                { "hexagon_id": "HEXAGON:2612.01096v2" },
                { "id": null, "hexagon_id": "2612.01098v1" },
                { "id": "" },
                { "id": "arxiv:2401.00001v1" },
                { "id": "zbmath:1234.56789" },
                { "id": "2612.01097v1" }
            ]
        });
        assert_eq!(
            extract_hexagon_works_json_ids(&payload)?,
            vec![
                "hexagon:2612.01095v1".to_string(),
                "hexagon:2612.01096v2".to_string(),
                "hexagon:2612.01098v1".to_string(),
                "hexagon:2612.01097v1".to_string(),
            ]
        );

        for envelope in [
            serde_json::json!({ "works": [{ "id": "2612.00001v1" }] }),
            serde_json::json!({ "items": [{ "id": "2612.00001v1" }] }),
            serde_json::json!({ "results": [{ "id": "2612.00001v1" }] }),
            serde_json::json!([{ "id": "2612.00001v1" }]),
        ] {
            assert_eq!(
                extract_hexagon_works_json_ids(&envelope)?,
                vec!["hexagon:2612.00001v1".to_string()]
            );
        }

        for invalid in [
            serde_json::json!(null),
            serde_json::json!("not-an-array"),
            serde_json::json!({ "unexpected": [] }),
            serde_json::json!({ "data": "not-an-array" }),
            serde_json::json!(["bare-string"]),
            serde_json::json!([{ "id": 123 }]),
            serde_json::json!([{ "id": "2612.00001v1", "hexagon_id": true }]),
        ] {
            let err = match extract_hexagon_works_json_ids(&invalid) {
                Ok(_) => {
                    return Err(CoreError::Validation(format!(
                        "expected invalid works payload to fail: {invalid}"
                    )));
                }
                Err(err) => err.to_string(),
            };
            assert!(err.starts_with("invalid_works_response:"));
        }
        Ok(())
    }
}
