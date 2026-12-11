use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use regex::{Regex, RegexBuilder};
use serde_json::{Map, Value, json};
use url::Url;

use crate::config::{resolve_home_dir, resolve_state_dir};
use crate::error::{CoreError, CoreResult, EXIT_CODE_RESPONSE_ECHO_MISMATCH};
use crate::fs_atomic::{compute_sha256_hex, read_regular_file, write_atomic_bytes};
use crate::market::{MarketClient, Method, check_public_write_override_guard};
use crate::validation::{build_api_path, count_utf16_units, parse_strict_json, trim_js_whitespace};

pub const MATH_PREFLIGHT_PROTOCOL: &str = "exactory-math-render-preflight-v1";
pub const MATH_RECEIPT_PROTOCOL: &str = "exactory-math-submission-receipt-v1";
pub const MATH_VERIFICATION_SCOPE: &str = "submitted-content-and-ssr-html";
pub const MATH_CSS_VERIFIED_OFFLINE: &str = "verified_offline";
pub const MATH_CSS_UNVERIFIED_OFFLINE: &str = "unverified_offline";
pub const MATH_MAX_SIZE_EM: f64 = 10.0;

const REQUIRED_TEXT_FIELDS: &[&str] = &[
    "title",
    "area",
    "statement",
    "motivation",
    "currentState",
    "resolutionCriteria",
];
const OPTIONAL_TEXT_FIELDS: &[&str] = &["statementDetails", "changesIfResolved"];
const MATH_RENDERED_FIELDS: &[&str] = &[
    "statement",
    "statementDetails",
    "motivation",
    "currentState",
    "resolutionCriteria",
];
const MATH_COMPARISON_FIELDS: &[&str] = &[
    "id",
    "title",
    "statement",
    "statementDetails",
    "area",
    "status",
    "removed",
    "motivation",
    "currentState",
    "resolutionCriteria",
    "changesIfResolved",
    "citations",
];
const CHANGES_IF_RESOLVED_UNSTORED_ERR_MSG: &str = "The answer of the server does not hold the text of What a resolution would change that this command sent. A server that does not know the field changesIfResolved stores the problem without it.";

const OFFSET_LIMITS: &[(&str, f64)] = &[
    ("top", 6.0),
    ("vertical-align", 2.0),
    ("margin-left", 1.0),
    ("margin-right", 1.0),
    ("padding-left", 1.0),
    ("padding-right", 1.0),
];
const VOID_TAGS: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];
const RAW_TEXT_TAGS: &[&str] = &["script", "style", "textarea", "title"];
const INERT_TAGS: &[&str] = &["template", "noscript", "script", "textarea", "title"];
const INVISIBLE_TAGS: &[&str] = &[
    "script", "style", "template", "noscript", "textarea", "title", "head",
];
const HIDDEN_CLASSES: &[&str] = &[
    "hidden",
    "sr-only",
    "visually-hidden",
    "invisible",
    "d-none",
    "display-none",
    "opacity-0",
];
const GEOMETRY_PROPS: &[&str] = &[
    "height",
    "min-width",
    "width",
    "top",
    "vertical-align",
    "margin-top",
    "margin-right",
    "margin-left",
    "margin-bottom",
    "padding-left",
    "border-bottom-width",
];
const SIGNED_GEOMETRY_PROPS: &[&str] = &[
    "top",
    "vertical-align",
    "margin-top",
    "margin-right",
    "margin-left",
    "margin-bottom",
];

static RECEIPT_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MathFormula {
    pub tex: String,
    pub display: bool,
    pub start: usize,
    pub end: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MathPageCheck {
    pub errors: Vec<String>,
    pub css_warnings: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct MathVerificationOutcome {
    pub public_id: String,
    pub receipt_path: PathBuf,
    pub verification: Value,
    pub css_warnings: Vec<String>,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct MathPostOutcome {
    pub creation_response: Value,
    pub receipt_path: PathBuf,
    pub exit_code: i32,
    pub css_warnings: Vec<String>,
    pub error_message: Option<String>,
}

#[must_use]
pub fn build_expected_math_renderer() -> Value {
    json!({
        "tokenizer": "exactory-math-text-v1",
        "katex_version": "0.18.4",
        "options": {
            "throwOnError": false,
            "maxSize": 10,
            "trust": false,
        }
    })
}

pub fn format_canonical_json(value: &Value) -> CoreResult<String> {
    let mut out = String::new();
    write_canonical_json_value(value, &mut out)?;
    Ok(out)
}

fn write_canonical_json_value(value: &Value, out: &mut String) -> CoreResult<()> {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(flag) => out.push_str(if *flag { "true" } else { "false" }),
        Value::Number(num) => {
            if let Some(f) = num.as_f64()
                && !f.is_finite()
            {
                return Err(CoreError::Json("nonfinite JSON number is forbidden".into()));
            }
            let encoded = serde_json::to_string(num)
                .map_err(|e| CoreError::Json(format!("failed to encode number: {e}")))?;
            out.push_str(&encoded);
        }
        Value::String(text) => write_ascii_json_string(text, out),
        Value::Array(items) => {
            out.push('[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                write_canonical_json_value(item, out)?;
            }
            out.push(']');
        }
        Value::Object(map) => {
            let sorted: BTreeMap<&str, &Value> = map.iter().map(|(k, v)| (k.as_str(), v)).collect();
            out.push('{');
            for (idx, (key, val)) in sorted.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                write_ascii_json_string(key, out);
                out.push(':');
                write_canonical_json_value(val, out)?;
            }
            out.push('}');
        }
    }
    Ok(())
}

fn write_ascii_json_string(text: &str, out: &mut String) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c if c.is_ascii() => out.push(c),
            c => {
                let mut units = [0u16; 2];
                for unit in c.encode_utf16(&mut units) {
                    let _ = write!(out, "\\u{unit:04x}");
                }
            }
        }
    }
    out.push('"');
}

pub fn compute_math_payload_digest(payload: &Value) -> CoreResult<String> {
    let canonical = format_canonical_json(payload)?;
    Ok(compute_sha256_hex(canonical.as_bytes()))
}

#[must_use]
pub fn extract_math_formulas(text: &str) -> Vec<MathFormula> {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut formulas = Vec::new();
    let mut pos = 0usize;

    while pos < len {
        let Some(rel) = bytes[pos..].iter().position(|b| *b == b'$') else {
            break;
        };
        let dollar = pos + rel;
        if bytes.get(dollar + 1) == Some(&b'$') {
            let mut j = dollar + 2;
            while j < len && bytes[j] != b'$' {
                j += 1;
            }
            if j > dollar + 2 && bytes.get(j) == Some(&b'$') && bytes.get(j + 1) == Some(&b'$') {
                let expr = &text[dollar + 2..j];
                let trimmed = trim_js_whitespace(expr);
                if !trimmed.is_empty() {
                    let end_byte = j + 2;
                    formulas.push(MathFormula {
                        tex: trimmed.to_string(),
                        display: true,
                        start: count_utf16_units(&text[..dollar]),
                        end: count_utf16_units(&text[..end_byte]),
                    });
                    pos = end_byte;
                    continue;
                }
            }
            pos = dollar + 1;
            continue;
        }

        let mut j = dollar + 1;
        while j < len && bytes[j] != b'$' && bytes[j] != b'\n' {
            j += 1;
        }
        if j > dollar + 1 && bytes.get(j) == Some(&b'$') {
            let expr = &text[dollar + 1..j];
            let trimmed = trim_js_whitespace(expr);
            if !trimmed.is_empty() && trimmed == expr {
                let end_byte = j + 1;
                formulas.push(MathFormula {
                    tex: trimmed.to_string(),
                    display: false,
                    start: count_utf16_units(&text[..dollar]),
                    end: count_utf16_units(&text[..end_byte]),
                });
                pos = end_byte;
                continue;
            }
        }
        pos = dollar + 1;
    }

    formulas
}

pub fn validate_math_preflight(report: &Value, payload: &Value) -> CoreResult<()> {
    let Some(payload_obj) = payload.as_object() else {
        return Err(CoreError::Validation(
            "The submitted payload must be an object with the required text and citation fields."
                .into(),
        ));
    };
    let required_ok = REQUIRED_TEXT_FIELDS
        .iter()
        .all(|f| payload_obj.get(*f).is_some_and(Value::is_string));
    let citations_ok = payload_obj.get("citations").is_some_and(Value::is_array);
    let optional_ok = OPTIONAL_TEXT_FIELDS
        .iter()
        .all(|f| payload_obj.get(*f).is_none_or(Value::is_string));
    if !required_ok || !citations_ok || !optional_ok {
        return Err(CoreError::Validation(
            "The submitted payload must be an object with the required text and citation fields."
                .into(),
        ));
    }

    let Some(report_obj) = report.as_object() else {
        return Err(CoreError::Validation(
            "The preflight report has an unsupported protocol.".into(),
        ));
    };
    if report_obj.get("protocol").and_then(Value::as_str) != Some(MATH_PREFLIGHT_PROTOCOL) {
        return Err(CoreError::Validation(
            "The preflight report has an unsupported protocol.".into(),
        ));
    }
    let _ = format_canonical_json(report)?;

    let empty_arr = Value::Array(Vec::new());
    if report_obj.get("unsupported_fields") != Some(&empty_arr)
        || report_obj.get("valid") != Some(&Value::Bool(true))
        || report_obj.get("errors") != Some(&empty_arr)
    {
        let summary = format_canonical_json(&json!({
            "unsupported_fields": report_obj.get("unsupported_fields").cloned().unwrap_or(Value::Null),
            "errors": report_obj.get("errors").cloned().unwrap_or(Value::Null),
            "valid": report_obj.get("valid").cloned().unwrap_or(Value::Null),
        }))?;
        return Err(CoreError::Validation(format!(
            "Preflight refused the supplied content: {summary}"
        )));
    }

    let got_renderer = format_canonical_json(report_obj.get("renderer").unwrap_or(&Value::Null))?;
    let want_renderer = format_canonical_json(&build_expected_math_renderer())?;
    if got_renderer != want_renderer {
        return Err(CoreError::Validation(
            "The preflight renderer metadata is incompatible with this client.".into(),
        ));
    }

    let Some(declared_arr) = report_obj.get("math_fields").and_then(Value::as_array) else {
        return Err(CoreError::Validation(
            "The preflight report has incomplete declared field coverage.".into(),
        ));
    };
    let mut declared_set = HashSet::new();
    let mut declared_list = Vec::with_capacity(declared_arr.len());
    for item in declared_arr {
        let Some(field) = item.as_str() else {
            return Err(CoreError::Validation(
                "The preflight report has incomplete declared field coverage.".into(),
            ));
        };
        if !declared_set.insert(field) {
            return Err(CoreError::Validation(
                "The preflight report has incomplete declared field coverage.".into(),
            ));
        }
        declared_list.push(field);
    }
    let supported: HashSet<&str> = MATH_RENDERED_FIELDS
        .iter()
        .copied()
        .chain(std::iter::once("changesIfResolved"))
        .collect();
    let required_set: HashSet<&str> = MATH_RENDERED_FIELDS.iter().copied().collect();
    let Some(entries) = report_obj.get("fields").and_then(Value::as_object) else {
        return Err(CoreError::Validation(
            "The preflight report has incomplete declared field coverage.".into(),
        ));
    };
    let entry_keys: HashSet<&str> = entries.keys().map(String::as_str).collect();
    let changes_covered = !payload_obj.contains_key("changesIfResolved")
        || declared_set.contains("changesIfResolved");
    if !required_set.is_subset(&declared_set)
        || !declared_set.is_subset(&supported)
        || entry_keys != declared_set
        || !changes_covered
    {
        return Err(CoreError::Validation(
            "The preflight report has incomplete declared field coverage.".into(),
        ));
    }

    for field in declared_list {
        let text = payload_obj.get(field).and_then(Value::as_str).unwrap_or("");
        let formulas_json: Vec<Value> = extract_math_formulas(text)
            .into_iter()
            .map(|f| {
                json!({
                    "tex": f.tex,
                    "display": f.display,
                    "start": f.start,
                    "end": f.end,
                })
            })
            .collect();
        let expected = json!({
            "present": payload_obj.contains_key(field),
            "formulas": formulas_json,
        });
        let actual = entries.get(field).unwrap_or(&Value::Null);
        if format_canonical_json(actual)? != format_canonical_json(&expected)? {
            return Err(CoreError::Validation(format!(
                "The preflight manifest does not cover the submitted {field} exactly."
            )));
        }
    }
    Ok(())
}

pub fn format_origin(base_url: &str) -> CoreResult<String> {
    let parsed = Url::parse(base_url)
        .map_err(|e| CoreError::Validation(format!("invalid API base URL '{base_url}': {e}")))?;
    Ok(parsed.origin().ascii_serialization())
}

fn resolve_default_receipt_path(payload_sha256: &str) -> CoreResult<PathBuf> {
    let xdg_state = std::env::var("XDG_STATE_HOME").ok();
    let home_dir = resolve_home_dir();
    let state_base =
        resolve_state_dir(xdg_state.as_deref(), home_dir.as_deref()).map_err(|_| {
            CoreError::Validation(
                "HOME and XDG_STATE_HOME are unset or empty; pass --receipt-file explicitly."
                    .into(),
            )
        })?;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let pid = std::process::id();
    let seq = RECEIPT_COUNTER.fetch_add(1, Ordering::Relaxed);
    let unique = compute_sha256_hex(format!("{payload_sha256}:{nanos}:{pid}:{seq}").as_bytes());
    let file_name = format!("{}.json", &unique[..32]);
    Ok(state_base.join("math-posts").join(file_name))
}

fn expand_receipt_path(path_arg: &Path) -> CoreResult<PathBuf> {
    let raw = path_arg.to_string_lossy();
    let expanded = if let Some(rest) = raw.strip_prefix("~/") {
        let home = resolve_home_dir().ok_or_else(|| {
            CoreError::Validation(
                "HOME is unset or empty; pass an absolute --receipt-file path.".into(),
            )
        })?;
        home.join(rest)
    } else if raw == "~" {
        resolve_home_dir().ok_or_else(|| {
            CoreError::Validation(
                "HOME is unset or empty; pass an absolute --receipt-file path.".into(),
            )
        })?
    } else {
        path_arg.to_path_buf()
    };
    if expanded.is_absolute() {
        Ok(expanded)
    } else {
        let cwd = std::env::current_dir().map_err(|e| CoreError::format_io(Path::new("."), e))?;
        Ok(cwd.join(expanded))
    }
}

fn sync_directory_strict(dir: &Path) -> CoreResult<()> {
    let handle = File::open(dir).map_err(|e| CoreError::format_io(dir, e))?;
    match handle.sync_all() {
        Ok(()) => Ok(()),
        // Some virtual root filesystems return EINVAL for fsync on directory descriptors.
        Err(err) if err.kind() == io::ErrorKind::InvalidInput => Ok(()),
        Err(err) => Err(CoreError::format_io(dir, err)),
    }
}

fn ensure_private_dir_chain(target: &Path) -> CoreResult<()> {
    let mut missing = Vec::new();
    let mut cursor = target;
    while !cursor.exists() {
        missing.push(cursor.to_path_buf());
        match cursor.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => cursor = parent,
            _ => break,
        }
    }
    let mut builder = DirBuilder::new();
    #[cfg(unix)]
    builder.mode(0o700);
    for dir in missing.into_iter().rev() {
        match builder.create(&dir) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(CoreError::format_io(&dir, err)),
        }
    }
    let target_meta = fs::symlink_metadata(target).map_err(|e| CoreError::format_io(target, e))?;
    if target_meta.file_type().is_symlink() || !target_meta.is_dir() {
        return Err(CoreError::Validation(format!(
            "refusing symlink or non-directory receipt directory: {}",
            target.display()
        )));
    }
    let canonical_target = fs::canonicalize(target).map_err(|e| CoreError::format_io(target, e))?;
    for ancestor in canonical_target.ancestors() {
        if ancestor.as_os_str().is_empty() {
            continue;
        }
        sync_directory_strict(ancestor)?;
    }
    Ok(())
}

pub fn write_math_receipt(path: &Path, receipt: &Value) -> CoreResult<()> {
    let mut encoded = format_canonical_json(receipt)?;
    encoded.push('\n');
    write_atomic_bytes(path, encoded.as_bytes(), true)?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    sync_directory_strict(parent)
}

pub fn prepare_math_receipt(
    path_arg: Option<&Path>,
    origin: &str,
    payload: &Value,
    report: &Value,
) -> CoreResult<(PathBuf, Value)> {
    let payload_sha256 = compute_math_payload_digest(payload)?;
    let path = match path_arg {
        Some(p) => expand_receipt_path(p)?,
        None => resolve_default_receipt_path(&payload_sha256)?,
    };
    let parent = path.parent().ok_or_else(|| {
        CoreError::Validation(format!(
            "Cannot prepare submission receipt {}: path has no parent directory. No creation request was sent.",
            path.display()
        ))
    })?;
    let renderer = report.get("renderer").cloned().unwrap_or(Value::Null);
    let receipt = json!({
        "protocol": MATH_RECEIPT_PROTOCOL,
        "origin": origin,
        "payload": payload,
        "payload_sha256": payload_sha256,
        "preflight": report,
        "renderer": renderer,
        "submission_state": "outcome_unknown",
        "public_id": Value::Null,
        "creation_response": Value::Null,
        "verification": { "status": "not_run" },
    });

    let reserve_result = (|| -> CoreResult<()> {
        ensure_private_dir_chain(parent)?;
        if is_reusable_rate_limited_receipt(&path) {
            return write_math_receipt(&path, &receipt);
        }
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        opts.mode(0o600);
        let file = opts
            .open(&path)
            .map_err(|e| CoreError::format_io(&path, e))?;
        drop(file);
        write_math_receipt(&path, &receipt)
    })();
    if let Err(err) = reserve_result {
        return Err(CoreError::Validation(format!(
            "Cannot prepare submission receipt {}: {err}. No creation request was sent.",
            path.display()
        )));
    }
    Ok((path, receipt))
}

fn is_reusable_rate_limited_receipt(path: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.file_type().is_file() {
        return false;
    }
    let Ok(raw) = std::fs::read_to_string(path) else {
        return false;
    };
    let Ok(parsed) = serde_json::from_str::<Value>(&raw) else {
        return false;
    };
    parsed.get("submission_state").and_then(Value::as_str) == Some("rejected_rate_limited")
        && parsed.get("public_id") == Some(&Value::Null)
}

fn quote_shell_arg(raw: &str) -> String {
    if !raw.is_empty()
        && raw.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(c, '_' | '@' | '%' | '+' | '=' | ':' | ',' | '.' | '/' | '-')
        })
    {
        raw.to_string()
    } else {
        format!("'{}'", raw.replace('\'', "'\"'\"'"))
    }
}

#[must_use]
pub fn format_retry_advice(public_id: &str, path: &Path, allow_binding: bool) -> String {
    let command = format!(
        "exactory verify-problem {} --receipt-file {}",
        quote_shell_arg(public_id),
        quote_shell_arg(&path.display().to_string()),
    );
    let binding = if allow_binding {
        format!(
            " If the receipt still has no public ID, bind the reported ID and verify only: {command} --bind-public-id"
        )
    } else {
        String::new()
    };
    format!(
        "The problem already exists with public ID {public_id}. Do not post the problem again. Receipt: {}. Retry verification only: {command}{binding}",
        path.display()
    )
}

fn format_uncertain_advice(path: &Path) -> String {
    format!(
        "The creation outcome is uncertain. Receipt: {}. Reconcile the public post before taking another action. Do not post the problem again automatically.",
        path.display()
    )
}

fn get_or_compile_regex(
    slot: &'static OnceLock<Regex>,
    pattern: &str,
    case_insensitive: bool,
) -> CoreResult<&'static Regex> {
    if let Some(re) = slot.get() {
        return Ok(re);
    }
    let compiled = RegexBuilder::new(pattern)
        .case_insensitive(case_insensitive)
        .dot_matches_new_line(true)
        .build()
        .map_err(|e| CoreError::Validation(format!("internal regex error: {e}")))?;
    Ok(slot.get_or_init(|| compiled))
}

fn strip_css_comments(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0usize;
    while i < len {
        if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            if i + 1 < len {
                i += 2;
            } else {
                break;
            }
        } else if let Some(ch) = raw[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

pub fn has_hiding_css(style: &str) -> CoreResult<bool> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let cleaned = strip_css_comments(style);
    let pattern = r"(?:^|[;{])\s*(?:display\s*:\s*none|visibility\s*:\s*(?:hidden|collapse)|content-visibility\s*:\s*hidden|opacity\s*:\s*[+-]?(?:0+(?:\.0+)?|\.0+)(?:e[+-]?[0-9]+)?%?)\s*(?:!important\s*)?(?:[;}]|$)";
    Ok(get_or_compile_regex(&RE, pattern, true)?.is_match(&cleaned))
}

fn lookup_offset_limit(prop: &str) -> Option<f64> {
    OFFSET_LIMITS
        .iter()
        .find_map(|(k, v)| (*k == prop).then_some(*v))
}

fn is_allowed_literal(prop: &str, value: &str) -> bool {
    match prop {
        "display" => matches!(
            value,
            "block"
                | "inline"
                | "inline-block"
                | "flex"
                | "inline-flex"
                | "grid"
                | "inline-grid"
                | "flow-root"
                | "contents"
                | "table"
                | "inline-table"
                | "table-row"
                | "table-cell"
                | "list-item"
        ),
        "visibility" | "content-visibility" | "overflow" | "overflow-x" | "overflow-y" => {
            value == "visible"
        }
        "animation" | "animation-name" | "transition" | "transition-property" => value == "none",
        "position" => value == "static",
        "box-sizing" => matches!(value, "border-box" | "content-box"),
        "white-space" => matches!(
            value,
            "normal" | "nowrap" | "pre" | "pre-wrap" | "pre-line" | "break-spaces"
        ),
        "font-style" => matches!(value, "normal" | "italic" | "oblique"),
        "text-align" => matches!(
            value,
            "left" | "right" | "center" | "justify" | "start" | "end"
        ),
        _ => false,
    }
}

fn lookup_katex_allowed_geometry(sorted_classes: &[&str]) -> &'static [&'static str] {
    match sorted_classes {
        [] => &["top", "margin-left", "margin-right"],
        ["arraycolsep"] => &["width"],
        ["frac-line"] => &["border-bottom-width"],
        ["hide-tail"] => &["height", "min-width"],
        ["delimcenter", "mclose"] | ["delimcenter", "mopen"] | ["svg-align"] => &["top"],
        ["mop", "op-symbol", "small-op"] => &["position", "top"],
        ["mord"] => &["padding-left"],
        ["mathnormal", "mord"] | ["mathnormal", "mord", "mtight"] | ["mspace"] => &["margin-right"],
        ["pstrut"] | ["vlist"] => &["height"],
        _ => &[],
    }
}

fn is_css_unverifiable(
    tree: &HtmlTree,
    style: &str,
    katex_layout_node: Option<usize>,
    is_katex_strut: bool,
) -> CoreResult<bool> {
    static NAME_RE: OnceLock<Regex> = OnceLock::new();
    static IMPORTANT_RE: OnceLock<Regex> = OnceLock::new();
    static LENGTH_RE: OnceLock<Regex> = OnceLock::new();
    static PERCENT_RE: OnceLock<Regex> = OnceLock::new();
    static SIGNED_EM_RE: OnceLock<Regex> = OnceLock::new();
    static PLAIN_EM_RE: OnceLock<Regex> = OnceLock::new();
    static WEIGHT_RE: OnceLock<Regex> = OnceLock::new();
    static ANCESTOR_OFFSET_RE: OnceLock<Regex> = OnceLock::new();

    let cleaned = strip_css_comments(style);
    if cleaned.chars().any(|c| matches!(c, '\\' | '@' | '{' | '}')) || has_hiding_css(&cleaned)? {
        return Ok(true);
    }

    let name_re = get_or_compile_regex(&NAME_RE, r"^[a-zA-Z-]+$", false)?;
    let important_re = get_or_compile_regex(&IMPORTANT_RE, r"\s*!important\s*$", true)?;
    let length_re = get_or_compile_regex(
        &LENGTH_RE,
        r"^([+]?(?:[0-9]+(?:\.[0-9]*)?|\.[0-9]+)(?:e[+-]?[0-9]+)?)(?:em|rem|ex|ch|px|pt|pc|in|cm|mm|q|vh|vw|vmin|vmax|%)?$",
        true,
    )?;
    let percent_re = get_or_compile_regex(
        &PERCENT_RE,
        r"^([+]?(?:[0-9]+(?:\.[0-9]*)?|\.[0-9]+)(?:e[+-]?[0-9]+)?)%?$",
        true,
    )?;
    let signed_em_re = get_or_compile_regex(
        &SIGNED_EM_RE,
        r"^([+-]?(?:[0-9]+(?:\.[0-9]*)?|\.[0-9]+)(?:e[+-]?[0-9]+)?)em$",
        true,
    )?;
    let plain_em_re = get_or_compile_regex(
        &PLAIN_EM_RE,
        r"^([+-]?(?:[0-9]+(?:\.[0-9]*)?|\.[0-9]+))em$",
        false,
    )?;
    let weight_re = get_or_compile_regex(&WEIGHT_RE, r"^[1-9][0-9]{0,2}$", false)?;

    let mut classes: Vec<&str> = katex_layout_node
        .and_then(|id| tree.attr(id, "class"))
        .map(|raw| raw.split_whitespace().collect())
        .unwrap_or_default();
    classes.sort_unstable();
    let allowed_geometry = match katex_layout_node {
        Some(id) if tree.nodes[id].tag == "span" => lookup_katex_allowed_geometry(&classes),
        _ => &[],
    };

    let mut layout_seen: HashSet<String> = HashSet::new();
    let mut strut_height: Option<f64> = None;
    let mut strut_valign: Option<f64> = None;

    for declaration in cleaned.split(';') {
        if declaration.trim().is_empty() {
            continue;
        }
        let Some((raw_name, raw_val)) = declaration.split_once(':') else {
            return Ok(true);
        };
        let trimmed_name = raw_name.trim();
        if !name_re.is_match(trimmed_name) {
            return Ok(true);
        }
        let name = trimmed_name.to_ascii_lowercase();
        let value = important_re
            .replace(raw_val.trim(), "")
            .trim()
            .to_ascii_lowercase();
        if name.starts_with("--") {
            continue;
        }
        if matches!(
            name.as_str(),
            "opacity" | "font-size" | "zoom" | "line-height"
        ) {
            if name == "line-height" && value == "normal" {
                continue;
            }
            let re = if matches!(name.as_str(), "font-size" | "line-height") {
                length_re
            } else {
                percent_re
            };
            let Some(caps) = re.captures(&value) else {
                return Ok(true);
            };
            let Ok(num) = caps[1].parse::<f64>() else {
                return Ok(true);
            };
            if !(num > 0.0 && num.is_finite()) {
                return Ok(true);
            }
            if (katex_layout_node.is_some() || is_katex_strut) && name == "opacity" {
                let threshold = if value.ends_with('%') { 100.0 } else { 1.0 };
                if num < threshold {
                    return Ok(true);
                }
            }
        } else if is_katex_strut && matches!(name.as_str(), "height" | "vertical-align") {
            let Some(caps) = signed_em_re.captures(&value) else {
                return Ok(true);
            };
            let target_slot = if name == "height" {
                &mut strut_height
            } else {
                &mut strut_valign
            };
            if target_slot.is_some() {
                return Ok(true);
            }
            let Ok(size) = caps[1].parse::<f64>() else {
                return Ok(true);
            };
            let limit = lookup_offset_limit(&name).unwrap_or(MATH_MAX_SIZE_EM);
            if !(-limit..=limit).contains(&size) {
                return Ok(true);
            }
            *target_slot = Some(size);
        } else if let Some(layout_id) = katex_layout_node
            && (GEOMETRY_PROPS.contains(&name.as_str()) || name == "position")
        {
            if !allowed_geometry.contains(&name.as_str()) {
                return Ok(true);
            }
            if classes.is_empty() || classes.as_slice() == ["svg-align"] {
                let parent_is_vlist = tree.nodes[layout_id].parent.is_some_and(|pid| {
                    tree.nodes[pid].tag == "span"
                        && tree
                            .attr(pid, "class")
                            .map(|c| c.split_whitespace().collect::<Vec<_>>())
                            .is_some_and(|v| v == ["vlist"])
                });
                if !parent_is_vlist {
                    return Ok(true);
                }
            }
            if name == "position" {
                if value != "relative" {
                    return Ok(true);
                }
                continue;
            }
            let Some(caps) = plain_em_re.captures(&value) else {
                return Ok(true);
            };
            if !layout_seen.insert(name.clone()) {
                return Ok(true);
            }
            let Ok(size) = caps[1].parse::<f64>() else {
                return Ok(true);
            };
            let limit = lookup_offset_limit(&name).unwrap_or(MATH_MAX_SIZE_EM);
            let min_bound = if SIGNED_GEOMETRY_PROPS.contains(&name.as_str()) {
                -limit
            } else {
                0.0
            };
            if !(min_bound..=limit).contains(&size) {
                return Ok(true);
            }
            if name == "top"
                && !classes.is_empty()
                && classes.as_slice() != ["svg-align"]
                && size != 0.0
            {
                return Ok(true);
            }
        } else if name == "font-weight" {
            if !matches!(value.as_str(), "normal" | "bold" | "bolder" | "lighter")
                && !weight_re.is_match(&value)
            {
                return Ok(true);
            }
        } else if !is_allowed_literal(&name, &value) {
            return Ok(true);
        }
    }

    if strut_height.is_some() || strut_valign.is_some() {
        let height = strut_height.unwrap_or(0.0);
        let valign = strut_valign.unwrap_or(0.0);
        if !(height > 0.0 && (-height..=0.0).contains(&valign)) {
            return Ok(true);
        }
    }

    if let Some(layout_id) = katex_layout_node {
        let offset_re = get_or_compile_regex(
            &ANCESTOR_OFFSET_RE,
            r"(?:^|;)\s*(top|vertical-align|margin-left|margin-right|padding-left|padding-right)\s*:\s*([+-]?(?:[0-9]+(?:\.[0-9]*)?|\.[0-9]+)(?:e[+-]?[0-9]+)?)em\s*(?:!important\s*)?(?:;|$)",
            true,
        )?;
        let mut sums: BTreeMap<String, f64> = OFFSET_LIMITS
            .iter()
            .map(|(k, _)| ((*k).to_string(), 0.0))
            .collect();
        let mut chain = tree.ancestors(layout_id);
        chain.reverse();
        let mut inside = false;
        for anc in chain {
            inside = inside || tree.has_class(anc, "katex-html");
            if !inside {
                continue;
            }
            let anc_style = strip_css_comments(tree.attr(anc, "style").unwrap_or(""));
            for part in anc_style.split(';') {
                if let Some(caps) = offset_re.captures(part) {
                    let prop = caps[1].to_ascii_lowercase();
                    let val = caps[2].parse::<f64>().unwrap_or(f64::INFINITY).abs();
                    if let (Some(total), Some(limit)) =
                        (sums.get_mut(&prop), lookup_offset_limit(&prop))
                    {
                        *total += val;
                        if *total > limit {
                            return Ok(true);
                        }
                    }
                }
            }
        }
    }

    Ok(false)
}

fn is_stylesheet_unverifiable(tree: &HtmlTree, sheet: &str) -> CoreResult<bool> {
    static RULE_RE: OnceLock<Regex> = OnceLock::new();
    let cleaned = strip_css_comments(sheet);
    if cleaned.contains('@') || cleaned.contains('\\') {
        return Ok(true);
    }
    let rule_re = get_or_compile_regex(&RULE_RE, r"[^{}]+\{([^{}]*)\}", false)?;
    let mut pos = 0usize;
    for caps in rule_re.captures_iter(&cleaned) {
        let Some(full) = caps.get(0) else {
            continue;
        };
        if !cleaned[pos..full.start()].trim().is_empty() {
            return Ok(true);
        }
        let body = caps.get(1).map_or("", |m| m.as_str());
        if is_css_unverifiable(tree, body, None, false)? {
            return Ok(true);
        }
        pos = full.end();
    }
    Ok(!cleaned[pos..].trim().is_empty())
}

#[derive(Debug, Clone)]
enum HtmlChild {
    Element(usize),
    Text(String),
}

#[derive(Debug, Clone)]
struct HtmlNode {
    tag: String,
    attrs: BTreeMap<String, String>,
    parent: Option<usize>,
    children: Vec<HtmlChild>,
}

struct HtmlTree {
    nodes: Vec<HtmlNode>,
}

impl HtmlTree {
    fn parse(html: &str) -> Self {
        let mut nodes = vec![HtmlNode {
            tag: "document".into(),
            attrs: BTreeMap::new(),
            parent: None,
            children: Vec::new(),
        }];
        let mut current = 0usize;
        let bytes = html.as_bytes();
        let len = bytes.len();
        let mut i = 0usize;

        while i < len {
            let Some(rel) = bytes[i..].iter().position(|b| *b == b'<') else {
                let text = decode_html_entities(&html[i..]);
                nodes[current].children.push(HtmlChild::Text(text));
                break;
            };
            if rel > 0 {
                let text = decode_html_entities(&html[i..i + rel]);
                nodes[current].children.push(HtmlChild::Text(text));
                i += rel;
            }
            if html[i..].starts_with("<!--") {
                if let Some(end_rel) = html[i + 4..].find("-->") {
                    i += 4 + end_rel + 3;
                } else {
                    break;
                }
                continue;
            }
            if html[i..].starts_with("<!") || html[i..].starts_with("<?") {
                if let Some(end_rel) = bytes[i + 2..].iter().position(|b| *b == b'>') {
                    i += 2 + end_rel + 1;
                } else {
                    break;
                }
                continue;
            }
            if html[i..].starts_with("</") {
                let mut j = i + 2;
                while j < len && is_ascii_tag_char(bytes[j]) {
                    j += 1;
                }
                if j > i + 2 {
                    let close_tag = html[i + 2..j].to_ascii_lowercase();
                    if let Some(gt_rel) = bytes[j..].iter().position(|b| *b == b'>') {
                        let mut cursor = Some(current);
                        while let Some(nid) = cursor {
                            if nodes[nid].tag == close_tag {
                                current = nodes[nid].parent.unwrap_or(0);
                                break;
                            }
                            cursor = nodes[nid].parent;
                        }
                        i = j + gt_rel + 1;
                        continue;
                    }
                    break;
                }
                nodes[current].children.push(HtmlChild::Text("<".into()));
                i += 1;
                continue;
            }
            if bytes.get(i + 1).is_some_and(|b| b.is_ascii_alphabetic()) {
                let mut j = i + 1;
                while j < len && is_ascii_tag_char(bytes[j]) {
                    j += 1;
                }
                let tag = html[i + 1..j].to_ascii_lowercase();
                let (attrs, is_self_closing, next_i) = parse_html_attrs(html, j);
                let new_id = nodes.len();
                nodes.push(HtmlNode {
                    tag: tag.clone(),
                    attrs,
                    parent: Some(current),
                    children: Vec::new(),
                });
                nodes[current].children.push(HtmlChild::Element(new_id));
                i = next_i;
                if !is_self_closing && !VOID_TAGS.contains(&tag.as_str()) {
                    if RAW_TEXT_TAGS.contains(&tag.as_str()) {
                        let (raw_end, after_close) = find_raw_text_close(html, i, &tag);
                        let raw_slice = &html[i..raw_end];
                        let content = if tag == "script" || tag == "style" {
                            raw_slice.to_string()
                        } else {
                            decode_html_entities(raw_slice)
                        };
                        if !content.is_empty() {
                            nodes[new_id].children.push(HtmlChild::Text(content));
                        }
                        i = after_close;
                    } else {
                        current = new_id;
                    }
                }
                continue;
            }
            nodes[current].children.push(HtmlChild::Text("<".into()));
            i += 1;
        }

        Self { nodes }
    }

    fn attr(&self, id: usize, name: &str) -> Option<&str> {
        self.nodes[id].attrs.get(name).map(String::as_str)
    }

    fn has_attr(&self, id: usize, name: &str) -> bool {
        self.nodes[id].attrs.contains_key(name)
    }

    fn has_class(&self, id: usize, class_name: &str) -> bool {
        self.attr(id, "class")
            .is_some_and(|raw| raw.split_whitespace().any(|c| c == class_name))
    }

    fn ancestors(&self, id: usize) -> Vec<usize> {
        let mut out = Vec::new();
        let mut cursor = Some(id);
        while let Some(nid) = cursor {
            out.push(nid);
            cursor = self.nodes[nid].parent;
        }
        out
    }

    fn is_descendant_of(&self, id: usize, ancestor: usize) -> bool {
        let mut cursor = Some(id);
        while let Some(nid) = cursor {
            if nid == ancestor {
                return true;
            }
            cursor = self.nodes[nid].parent;
        }
        false
    }

    fn is_visible(&self, id: usize) -> CoreResult<bool> {
        for anc in self.ancestors(id) {
            let node = &self.nodes[anc];
            if INVISIBLE_TAGS.contains(&node.tag.as_str())
                || node.attrs.contains_key("hidden")
                || node.attrs.contains_key("inert")
                || node
                    .attrs
                    .get("data-placeholder")
                    .is_some_and(|v| v != "false")
                || HIDDEN_CLASSES.iter().any(|c| self.has_class(anc, c))
                || has_hiding_css(node.attrs.get("style").map_or("", String::as_str))?
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn has_presentation(&self, root_id: usize) -> CoreResult<bool> {
        static DIM_RE: OnceLock<Regex> = OnceLock::new();
        let dim_re = get_or_compile_regex(
            &DIM_RE,
            r"(?:width|margin-right|border-(?:right|top|bottom)-width)\s*:\s*([+-]?(?:[0-9]*\.)?[0-9]+)(?:em|ex|px|pt)",
            false,
        )?;
        let mut stack = vec![root_id];
        while let Some(id) = stack.pop() {
            if !self.is_visible(id)? {
                continue;
            }
            let node = &self.nodes[id];
            if node.tag == "path" && node.attrs.get("d").is_some_and(|d| !d.trim().is_empty()) {
                return Ok(true);
            }
            if matches!(
                node.tag.as_str(),
                "line" | "rect" | "circle" | "ellipse" | "polygon" | "polyline"
            ) && ["x2", "width", "r", "rx", "points"]
                .iter()
                .any(|attr| node.attrs.get(*attr).is_some_and(|v| !v.is_empty()))
            {
                return Ok(true);
            }
            if ["mspace", "rule", "hline"]
                .iter()
                .any(|c| self.has_class(id, c))
            {
                let style = node.attrs.get("style").map_or("", String::as_str);
                for caps in dim_re.captures_iter(style) {
                    if caps[1].parse::<f64>().is_ok_and(|v| v != 0.0) {
                        return Ok(true);
                    }
                }
            }
            for child in node.children.iter().rev() {
                match child {
                    HtmlChild::Text(t) => {
                        if t.chars().any(is_visible_glyph) {
                            return Ok(true);
                        }
                    }
                    HtmlChild::Element(cid) => stack.push(*cid),
                }
            }
        }
        Ok(false)
    }

    fn collect_text(
        &self,
        root_id: usize,
        field_owner: Option<usize>,
        include_invisible_self: bool,
    ) -> CoreResult<String> {
        let mut out = String::new();
        let mut stack: Vec<(Option<usize>, Option<&str>, bool)> =
            vec![(Some(root_id), None, include_invisible_self)];
        while let Some((node_opt, text_opt, is_root)) = stack.pop() {
            if let Some(t) = text_opt {
                out.push_str(t);
                continue;
            }
            let Some(id) = node_opt else {
                continue;
            };
            if let Some(owner) = field_owner
                && self.has_attr(id, "data-math-field")
                && id != owner
            {
                continue;
            }
            if !is_root && !self.is_visible(id)? {
                continue;
            }
            for child in self.nodes[id].children.iter().rev() {
                match child {
                    HtmlChild::Text(t) => stack.push((None, Some(t.as_str()), false)),
                    HtmlChild::Element(cid) => stack.push((Some(*cid), None, false)),
                }
            }
        }
        Ok(out)
    }
}

fn is_ascii_tag_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':')
}

fn parse_html_attrs(html: &str, start: usize) -> (BTreeMap<String, String>, bool, usize) {
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut i = start;
    let mut attrs = BTreeMap::new();
    let mut is_self_closing = false;

    while i < len {
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len {
            return (attrs, is_self_closing, len);
        }
        if bytes[i] == b'>' {
            return (attrs, is_self_closing, i + 1);
        }
        if bytes[i] == b'/' {
            is_self_closing = true;
            i += 1;
            continue;
        }
        let name_start = i;
        while i < len && !bytes[i].is_ascii_whitespace() && !matches!(bytes[i], b'=' | b'>' | b'/')
        {
            i += 1;
        }
        if i == name_start {
            i += 1;
            continue;
        }
        let name = html[name_start..i].to_ascii_lowercase();
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let value = if i < len && bytes[i] == b'=' {
            i += 1;
            while i < len && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < len && matches!(bytes[i], b'"' | b'\'') {
                let quote = bytes[i];
                i += 1;
                let val_start = i;
                while i < len && bytes[i] != quote {
                    i += 1;
                }
                let decoded = decode_html_entities(&html[val_start..i]);
                if i < len {
                    i += 1;
                }
                decoded
            } else {
                let val_start = i;
                while i < len && !bytes[i].is_ascii_whitespace() && !matches!(bytes[i], b'>' | b'/')
                {
                    i += 1;
                }
                decode_html_entities(&html[val_start..i])
            }
        } else {
            String::new()
        };
        is_self_closing = false;
        attrs.insert(name, value);
    }

    (attrs, is_self_closing, len)
}

fn find_raw_text_close(html: &str, start: usize, tag: &str) -> (usize, usize) {
    let bytes = html.as_bytes();
    let tag_bytes = tag.as_bytes();
    let len = bytes.len();
    let mut i = start;
    while i + 2 + tag_bytes.len() <= len {
        if bytes[i] == b'<'
            && bytes[i + 1] == b'/'
            && bytes[i + 2..i + 2 + tag_bytes.len()].eq_ignore_ascii_case(tag_bytes)
        {
            let after_name = i + 2 + tag_bytes.len();
            if after_name < len
                && (bytes[after_name] == b'>'
                    || bytes[after_name].is_ascii_whitespace()
                    || bytes[after_name] == b'/')
                && let Some(gt_rel) = bytes[after_name..].iter().position(|b| *b == b'>')
            {
                return (i, after_name + gt_rel + 1);
            }
        }
        i += 1;
    }
    (len, len)
}

fn decode_html_entities(raw: &str) -> String {
    if !raw.contains('&') {
        return raw.to_string();
    }
    let bytes = raw.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0usize;
    while i < len {
        if bytes[i] == b'&'
            && let Some((decoded, next_i)) = parse_html_entity_at(raw, bytes, i)
        {
            out.push_str(&decoded);
            i = next_i;
            continue;
        }
        if let Some(ch) = raw[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn parse_html_entity_at(raw: &str, bytes: &[u8], amp: usize) -> Option<(String, usize)> {
    let len = bytes.len();
    if bytes.get(amp + 1) == Some(&b'#') {
        let mut cursor = amp + 2;
        let is_hex = matches!(bytes.get(cursor), Some(b'x' | b'X'));
        if is_hex {
            cursor += 1;
        }
        let digit_start = cursor;
        let mut code: u32 = 0;
        let radix: u32 = if is_hex { 16 } else { 10 };
        while cursor < len {
            let Some(d) = (bytes[cursor] as char).to_digit(radix) else {
                break;
            };
            code = code.saturating_mul(radix).saturating_add(d);
            cursor += 1;
        }
        if cursor == digit_start {
            return None;
        }
        if bytes.get(cursor) == Some(&b';') {
            cursor += 1;
        }
        let ch = if code == 0 || code > 0x10_FFFF {
            '\u{FFFD}'
        } else {
            char::from_u32(code).unwrap_or('\u{FFFD}')
        };
        return Some((ch.to_string(), cursor));
    }
    let mut cursor = amp + 1;
    let max_end = (amp + 48).min(len);
    while cursor < max_end && bytes[cursor].is_ascii_alphanumeric() {
        cursor += 1;
    }
    if cursor > amp + 1 && bytes.get(cursor) == Some(&b';') {
        let entity = &raw[amp + 1..cursor];
        if let Some(mapped) = resolve_named_html_entity(entity) {
            return Some((mapped.to_string(), cursor + 1));
        }
    }
    None
}

fn resolve_named_html_entity(entity: &str) -> Option<&'static str> {
    let mapped = match entity {
        "amp" | "AMP" => "&",
        "lt" | "LT" => "<",
        "gt" | "GT" => ">",
        "quot" | "QUOT" => "\"",
        "apos" => "'",
        "colon" => ":",
        "semi" => ";",
        "Tab" | "tab" => "\t",
        "NewLine" | "newline" => "\n",
        "excl" => "!",
        "num" => "#",
        "dollar" => "$",
        "percnt" => "%",
        "lpar" => "(",
        "rpar" => ")",
        "ast" => "*",
        "plus" => "+",
        "comma" => ",",
        "period" => ".",
        "sol" => "/",
        "bsol" => "\\",
        "equals" => "=",
        "quest" => "?",
        "commat" => "@",
        "lbrack" => "[",
        "rbrack" => "]",
        "Hat" => "^",
        "lowbar" => "_",
        "grave" => "`",
        "lbrace" | "lcub" => "{",
        "verbar" | "vert" => "|",
        "rbrace" | "rcub" => "}",
        "tilde" => "~",
        "nbsp" => "\u{00a0}",
        "ensp" => "\u{2002}",
        "emsp" => "\u{2003}",
        "thinsp" => "\u{2009}",
        "zwnj" => "\u{200c}",
        "zwj" => "\u{200d}",
        "minus" => "\u{2212}",
        "times" => "\u{00d7}",
        "cdot" => "\u{00b7}",
        "plusmn" => "\u{00b1}",
        "le" | "leq" => "\u{2264}",
        "ge" | "geq" => "\u{2265}",
        "ne" => "\u{2260}",
        "equiv" => "\u{2261}",
        "approx" => "\u{2248}",
        "sim" => "\u{223c}",
        "cong" => "\u{2245}",
        "prop" => "\u{221d}",
        "infin" => "\u{221e}",
        "larr" => "\u{2190}",
        "rarr" => "\u{2192}",
        "harr" => "\u{2194}",
        "forall" => "\u{2200}",
        "exist" => "\u{2203}",
        "empty" => "\u{2205}",
        "nabla" => "\u{2207}",
        "isin" => "\u{2208}",
        "notin" => "\u{2209}",
        "prod" => "\u{220f}",
        "sum" => "\u{2211}",
        "part" => "\u{2202}",
        "int" => "\u{222b}",
        "and" => "\u{2227}",
        "or" => "\u{2228}",
        "cap" => "\u{2229}",
        "cup" => "\u{222a}",
        "sub" => "\u{2282}",
        "sup" => "\u{2283}",
        "sube" => "\u{2286}",
        "supe" => "\u{2287}",
        "perp" => "\u{22a5}",
        "not" => "\u{00ac}",
        "deg" => "\u{00b0}",
        "prime" => "\u{2032}",
        "Prime" => "\u{2033}",
        "alpha" => "\u{03b1}",
        "beta" => "\u{03b2}",
        "gamma" => "\u{03b3}",
        "delta" => "\u{03b4}",
        "epsilon" => "\u{03b5}",
        "lambda" => "\u{03bb}",
        "mu" => "\u{03bc}",
        "pi" => "\u{03c0}",
        "sigma" => "\u{03c3}",
        "omega" => "\u{03c9}",
        "Gamma" => "\u{0393}",
        "Delta" => "\u{0394}",
        "Lambda" => "\u{039b}",
        "Pi" => "\u{03a0}",
        "Sigma" => "\u{03a3}",
        "Omega" => "\u{03a9}",
        "eacute" => "\u{00e9}",
        "egrave" => "\u{00e8}",
        "aacute" => "\u{00e1}",
        "oacute" => "\u{00f3}",
        "uacute" => "\u{00fa}",
        "ouml" => "\u{00f6}",
        "uuml" => "\u{00fc}",
        "auml" => "\u{00e4}",
        "ndash" => "\u{2013}",
        "mdash" => "\u{2014}",
        "lsquo" => "\u{2018}",
        "rsquo" => "\u{2019}",
        "ldquo" => "\u{201c}",
        "rdquo" => "\u{201d}",
        "hellip" => "\u{2026}",
        _ => return None,
    };
    Some(mapped)
}

fn is_unicode_format_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x00AD
            | 0x0600..=0x0605
            | 0x061C
            | 0x06DD
            | 0x070F
            | 0x0890..=0x0891
            | 0x08E2
            | 0x180E
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x2064
            | 0x2066..=0x206F
            | 0xFEFF
            | 0xFFF9..=0xFFFB
            | 0x110BD
            | 0x110CD
            | 0x13430..=0x1343F
            | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A
            | 0xE0001
            | 0xE0020..=0xE007F
    )
}

fn is_visible_glyph(ch: char) -> bool {
    !ch.is_whitespace() && !ch.is_control() && !is_unicode_format_char(ch)
}

pub fn check_math_page(
    page_html: &str,
    public_id: &str,
    receipt: &Value,
) -> CoreResult<MathPageCheck> {
    static SVG_EM_RE: OnceLock<Regex> = OnceLock::new();
    let tree = HtmlTree::parse(page_html);
    let element_ids: Vec<usize> = (1..tree.nodes.len()).collect();
    let mut visible_nodes = Vec::new();
    for &id in &element_ids {
        if tree.is_visible(id)? {
            visible_nodes.push(id);
        }
    }
    let mut errors = Vec::new();
    let mut css_warnings = Vec::new();

    let active: Vec<usize> = element_ids
        .iter()
        .copied()
        .filter(|&id| {
            !tree
                .ancestors(id)
                .into_iter()
                .any(|anc| INERT_TAGS.contains(&tree.nodes[anc].tag.as_str()))
        })
        .collect();
    let has_linked_stylesheet = active.iter().any(|&id| {
        tree.nodes[id].tag == "link"
            && tree.attr(id, "rel").is_some_and(|rel| {
                rel.split_whitespace()
                    .any(|token| token.eq_ignore_ascii_case("stylesheet"))
            })
    });
    if has_linked_stylesheet {
        css_warnings.push(
            "Linked stylesheet retrieval was skipped during offline HTML verification; this informational notice does not indicate hidden problem content on the site, and computed CSS visibility remains unverified offline."
                .into(),
        );
    }

    let identity_nodes: HashSet<usize> = active
        .iter()
        .copied()
        .filter(|&id| tree.has_attr(id, "data-math-problem-id"))
        .collect();
    let mut identity_ancestors = HashSet::new();
    for &id in &identity_nodes {
        for anc in tree.ancestors(id) {
            identity_ancestors.insert(anc);
        }
    }
    let evidence: Vec<usize> = active
        .iter()
        .copied()
        .filter(|&id| {
            identity_ancestors.contains(&id)
                || tree
                    .ancestors(id)
                    .into_iter()
                    .any(|anc| identity_nodes.contains(&anc))
        })
        .collect();
    let mut has_inline_hiding = false;
    for &id in &evidence {
        if has_hiding_css(tree.attr(id, "style").unwrap_or(""))? {
            has_inline_hiding = true;
            break;
        }
    }
    if has_inline_hiding {
        errors.push(
            "The public page has explicit inline hiding CSS on problem content or mathematics."
                .into(),
        );
    }

    let mut strict_ancestors = HashSet::new();
    for &id in &active {
        if tree.has_attr(id, "data-math-problem-id")
            || tree.has_attr(id, "data-math-field")
            || tree.has_class(id, "katex")
            || tree.has_class(id, "katex-display")
        {
            for anc in tree.ancestors(id) {
                strict_ancestors.insert(anc);
            }
        }
    }
    let layout_nodes: HashSet<usize> = evidence
        .iter()
        .copied()
        .filter(|&id| {
            !strict_ancestors.contains(&id)
                && tree.nodes[id].parent.is_some_and(|pid| {
                    tree.ancestors(pid)
                        .into_iter()
                        .any(|anc| tree.has_class(anc, "katex-html"))
                })
        })
        .collect();
    let struts: HashSet<usize> = layout_nodes
        .iter()
        .copied()
        .filter(|&id| {
            tree.nodes[id].tag == "span"
                && tree
                    .attr(id, "class")
                    .map(|c| c.split_whitespace().collect::<Vec<_>>())
                    .is_some_and(|v| v == ["katex-strut"])
        })
        .collect();
    let svg_em_re = get_or_compile_regex(
        &SVG_EM_RE,
        r"^([+]?(?:[0-9]+(?:\.[0-9]*)?|\.[0-9]+))em$",
        false,
    )?;
    let bad_svg = layout_nodes
        .iter()
        .copied()
        .filter(|&id| tree.nodes[id].tag == "svg")
        .any(|id| {
            ["width", "height"].iter().any(|dim| {
                let raw = tree.attr(id, dim).unwrap_or("").trim();
                let Some(caps) = svg_em_re.captures(raw) else {
                    return true;
                };
                !caps[1]
                    .parse::<f64>()
                    .is_ok_and(|v| v > 0.0 && v.is_finite())
            })
        });
    let non_empty_strut = struts.iter().any(|&id| !tree.nodes[id].children.is_empty());
    let mut has_unverifiable_sheet = false;
    for &id in &active {
        if tree.nodes[id].tag == "style" {
            let sheet_text = tree.collect_text(id, None, true)?;
            if is_stylesheet_unverifiable(&tree, &sheet_text)? {
                has_unverifiable_sheet = true;
                break;
            }
        }
    }
    let mut has_unverifiable_inline = false;
    for &id in &evidence {
        let style = tree.attr(id, "style").unwrap_or("");
        let layout_arg = layout_nodes.contains(&id).then_some(id);
        let is_strut = struts.contains(&id);
        if is_css_unverifiable(&tree, style, layout_arg, is_strut)? {
            has_unverifiable_inline = true;
            break;
        }
    }
    if bad_svg || non_empty_strut || has_unverifiable_sheet || has_unverifiable_inline {
        css_warnings.push(
            "The public page uses CSS declarations or layout attributes outside the offline literal CSS parser subset; this does not by itself indicate hidden problem content, and computed CSS visibility remains unverified offline."
                .into(),
        );
    }

    let identities: Vec<usize> = visible_nodes
        .iter()
        .copied()
        .filter(|&id| tree.has_attr(id, "data-math-problem-id"))
        .collect();
    if identities.len() != 1 || tree.attr(identities[0], "data-math-problem-id") != Some(public_id)
    {
        errors.push(
            "The public page identity is absent or does not match the retained public ID.".into(),
        );
        return Ok(MathPageCheck {
            errors,
            css_warnings,
        });
    }
    let identity = identities[0];
    let page_renderer = tree
        .attr(identity, "data-math-renderer")
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .unwrap_or(Value::Null);
    let receipt_renderer = receipt.get("renderer");
    if !receipt_renderer.is_some_and(Value::is_object)
        || !page_renderer.is_object()
        || format_canonical_json(&page_renderer)?
            != format_canonical_json(receipt_renderer.unwrap_or(&Value::Null))?
    {
        errors.push(
            "The public page renderer metadata is absent or incompatible with preflight.".into(),
        );
    }

    let scoped: Vec<usize> = visible_nodes
        .iter()
        .copied()
        .filter(|&id| tree.is_descendant_of(id, identity))
        .collect();
    let annotations: Vec<usize> = scoped
        .iter()
        .copied()
        .filter(|&id| {
            tree.nodes[id].tag == "annotation"
                && tree.attr(id, "encoding") == Some("application/x-tex")
        })
        .collect();
    let presentations: Vec<usize> = visible_nodes
        .iter()
        .copied()
        .filter(|&id| tree.has_class(id, "katex-html"))
        .collect();

    let expected_title = receipt
        .pointer("/payload/title")
        .and_then(Value::as_str)
        .unwrap_or("");
    let mut title_matched = false;
    for &id in &scoped {
        if tree.nodes[id].tag == "h1" && tree.collect_text(id, None, true)?.trim() == expected_title
        {
            title_matched = true;
            break;
        }
    }
    if !title_matched {
        errors.push("The public page has no matching visible title.".into());
    }

    for &id in &visible_nodes {
        if tree.has_class(id, "katex-error") {
            let field = tree
                .ancestors(id)
                .into_iter()
                .find_map(|anc| tree.attr(anc, "data-math-field"))
                .unwrap_or("unknown field");
            let expr = tree.collect_text(id, None, true)?;
            let diag = tree.attr(id, "title").unwrap_or("");
            errors.push(format!(
                "{field}: katex-error expression {expr}; diagnostic {diag}"
            ));
        }
    }

    let Some(fields_map) = receipt
        .pointer("/preflight/fields")
        .and_then(Value::as_object)
    else {
        errors.push("The receipt preflight fields manifest is absent or invalid.".into());
        return Ok(MathPageCheck {
            errors,
            css_warnings,
        });
    };
    {
        for (field, entry) in fields_map {
            if entry.get("present") != Some(&Value::Bool(true)) {
                continue;
            }
            let containers: Vec<usize> = scoped
                .iter()
                .copied()
                .filter(|&id| tree.attr(id, "data-math-field") == Some(field.as_str()))
                .collect();
            if containers.len() != 1 {
                errors.push(format!(
                    "{field}: expected one visible data-math-field container, found {}.",
                    containers.len()
                ));
                continue;
            }
            let container = containers[0];
            let mut found_formulas: Vec<(String, bool)> = Vec::new();
            for &id in &scoped {
                if !tree.has_class(id, "katex") || !tree.is_descendant_of(id, container) {
                    continue;
                }
                let owner = tree
                    .ancestors(id)
                    .into_iter()
                    .find(|&anc| tree.has_attr(anc, "data-math-field"));
                if owner != Some(container) {
                    continue;
                }
                let formula_annotations: Vec<usize> = annotations
                    .iter()
                    .copied()
                    .filter(|&cand| {
                        let ancs = tree.ancestors(cand);
                        ancs.contains(&id)
                            && ancs.iter().any(|&a| tree.nodes[a].tag == "math")
                            && ancs.iter().any(|&a| tree.has_class(a, "katex-mathml"))
                    })
                    .collect();
                if formula_annotations.len() != 1 {
                    errors.push(format!(
                        "{field}: a rendered formula has no unique TeX annotation."
                    ));
                    continue;
                }
                let formula_presentations: Vec<usize> = presentations
                    .iter()
                    .copied()
                    .filter(|&cand| tree.is_descendant_of(cand, id))
                    .collect();
                if formula_presentations.len() != 1
                    || !tree.has_presentation(formula_presentations[0])?
                {
                    errors.push(format!(
                        "{field}: a formula has no visible KaTeX presentation."
                    ));
                    continue;
                }
                let display = tree
                    .ancestors(id)
                    .into_iter()
                    .any(|anc| tree.has_class(anc, "katex-display"));
                let tex = tree.collect_text(formula_annotations[0], None, true)?;
                found_formulas.push((tex, display));
            }
            let expected_formulas: Vec<(String, bool)> = entry
                .get("formulas")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .map(|f| {
                            (
                                f.get("tex")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string(),
                                f.get("display").and_then(Value::as_bool).unwrap_or(false),
                            )
                        })
                        .collect()
                })
                .unwrap_or_default();
            if found_formulas != expected_formulas {
                errors.push(format!(
                    "{field}: ordered rendered formulas or display modes differ from preflight."
                ));
            }
            let submitted_nonempty = receipt
                .pointer(&format!("/payload/{field}"))
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty());
            if submitted_nonempty
                && found_formulas.is_empty()
                && !tree
                    .collect_text(container, Some(container), true)?
                    .chars()
                    .any(is_visible_glyph)
            {
                errors.push(format!(
                    "{field}: the nonempty submitted field has no visible content."
                ));
            }
        }
    }

    Ok(MathPageCheck {
        errors,
        css_warnings,
    })
}

fn build_expected_detail(receipt: &Value) -> Map<String, Value> {
    let mut expected = Map::new();
    if let Some(payload) = receipt.get("payload").and_then(Value::as_object) {
        for field in MATH_COMPARISON_FIELDS {
            if let Some(val) = payload.get(*field) {
                expected.insert((*field).to_string(), val.clone());
            }
        }
    }
    expected.insert(
        "id".into(),
        receipt.get("public_id").cloned().unwrap_or(Value::Null),
    );
    expected.insert("status".into(), Value::String("open".into()));
    expected.insert("removed".into(), Value::Bool(false));
    expected.entry("statementDetails").or_insert(Value::Null);
    let has_changes_field = receipt
        .pointer("/preflight/math_fields")
        .and_then(Value::as_array)
        .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some("changesIfResolved")));
    if has_changes_field {
        expected.entry("changesIfResolved").or_insert(Value::Null);
    }
    expected
}

fn format_field_presence(obj: &Map<String, Value>, field: &str) -> Value {
    match obj.get(field) {
        Some(value) => json!({ "present": true, "value": value }),
        None => json!({ "present": false }),
    }
}

pub async fn verify_math_receipt(
    client: &MarketClient,
    path: &Path,
    receipt: &mut Value,
) -> CoreResult<MathVerificationOutcome> {
    let public_id = receipt
        .get("public_id")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CoreError::Validation("Receipt does not contain a string public_id.".into())
        })?
        .to_string();
    let expected = build_expected_detail(receipt);
    let mut comparisons = Map::new();
    let mut errors: Vec<String> = Vec::new();
    let mut css_warnings: Vec<String> = Vec::new();
    let mut css_visibility = MATH_CSS_UNVERIFIED_OFFLINE;
    let mut page_http_status: Option<u16> = None;

    let readback_result: CoreResult<()> = async {
        let api_path = build_api_path(&["math-problems", &public_id])?;
        let detail_resp = client
            .send_request(Method::GET, &api_path, &[], None, true)
            .await?;
        if detail_resp.status != 200 || !detail_resp.body.is_object() {
            errors.push("The API detail is not an HTTP 200 JSON object.".into());
        } else if let Some(detail_obj) = detail_resp.body.as_object() {
            let declared_changes = receipt
                .pointer("/preflight/math_fields")
                .and_then(Value::as_array)
                .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some("changesIfResolved")));
            for field in MATH_COMPARISON_FIELDS {
                let want = format_field_presence(&expected, field);
                let actual = format_field_presence(detail_obj, field);
                let equal = format_canonical_json(&want)? == format_canonical_json(&actual)?;
                let supported = *field != "changesIfResolved" || declared_changes;
                let status = if supported {
                    if equal { "matched" } else { "mismatch" }
                } else {
                    "unsupported"
                };
                comparisons.insert(
                    (*field).to_string(),
                    json!({
                        "expected": want,
                        "actual": actual,
                        "supported": supported,
                        "equal": if supported { Value::Bool(equal) } else { Value::Null },
                        "status": status,
                    }),
                );
                if !equal {
                    errors.push(format!(
                        "API field {field} differs from the submitted payload and creation semantics."
                    ));
                }
            }
        }

        let (status, html) = client.fetch_public_math_page(&public_id).await?;
        page_http_status = Some(status);
        if status != 200 {
            errors.push(format!("The public HTML page returned HTTP {status}."));
        } else {
            let page_check = check_math_page(&html, &public_id, receipt)?;
            let is_clean = page_check.errors.is_empty() && page_check.css_warnings.is_empty();
            errors.extend(page_check.errors);
            css_warnings = page_check.css_warnings;
            if is_clean {
                css_visibility = MATH_CSS_VERIFIED_OFFLINE;
            }
        }
        Ok(())
    }
    .await;

    if let Err(err) = readback_result {
        errors.push(format!("Readback could not be completed: {err}."));
    }

    let status_label = if errors.is_empty() {
        "verified"
    } else {
        "failed"
    };
    let all_supported = comparisons.len() == MATH_COMPARISON_FIELDS.len()
        && comparisons
            .values()
            .all(|entry| entry.get("supported") == Some(&Value::Bool(true)));
    let historical_comparison = if all_supported {
        if errors.is_empty() {
            "complete"
        } else {
            "failed"
        }
    } else {
        "incomplete"
    };

    let mut observation = json!({
        "status": status_label,
        "scope": MATH_VERIFICATION_SCOPE,
        "css_visibility": css_visibility,
        "css_warnings": css_warnings,
        "historical_comparison": historical_comparison,
        "comparisons": comparisons,
        "errors": errors,
    });
    if let (Some(status), Some(obj)) = (page_http_status, observation.as_object_mut()) {
        obj.insert("page_http_status".into(), json!(status));
    }
    if let Some(obj) = receipt.as_object_mut() {
        obj.insert("verification".into(), observation.clone());
    }
    if let Err(err) = write_math_receipt(path, receipt) {
        return Err(CoreError::Validation(format!(
            "Cannot save verification observations: {err}. {}",
            format_retry_advice(&public_id, path, false)
        )));
    }

    Ok(MathVerificationOutcome {
        public_id,
        receipt_path: path.to_path_buf(),
        verification: observation,
        css_warnings,
        errors,
    })
}

pub fn load_math_receipt_for_verify(
    path_arg: &Path,
    origin: &str,
    problem_id: &str,
    bind_public_id: bool,
) -> CoreResult<(PathBuf, Value)> {
    let path = expand_receipt_path(path_arg)?;
    let validated = (|| -> CoreResult<Value> {
        if problem_id.trim().is_empty() || matches!(problem_id, "." | "..") {
            return Err(CoreError::Validation(
                "The public ID must be a nonempty routable identifier.".into(),
            ));
        }
        let raw_bytes = read_regular_file(&path)?;
        let raw_text = String::from_utf8(raw_bytes)
            .map_err(|e| CoreError::Validation(format!("receipt is invalid UTF-8: {e}")))?;
        let mut receipt = parse_strict_json(&raw_text, 64)?;
        let Some(obj) = receipt.as_object() else {
            return Err(CoreError::Validation(
                "The ID, origin, state, protocol, payload digest or renderer does not match the receipt."
                    .into(),
            ));
        };
        let payload = obj
            .get("payload")
            .ok_or_else(|| CoreError::Validation("Receipt is missing the payload field.".into()))?;
        let preflight = obj.get("preflight").ok_or_else(|| {
            CoreError::Validation("Receipt is missing the preflight field.".into())
        })?;
        let expected_digest = compute_math_payload_digest(payload)?;
        let renderer_matches = format_canonical_json(obj.get("renderer").unwrap_or(&Value::Null))?
            == format_canonical_json(preflight.get("renderer").unwrap_or(&Value::Null))?;
        if obj.get("protocol").and_then(Value::as_str) != Some(MATH_RECEIPT_PROTOCOL)
            || obj.get("origin").and_then(Value::as_str) != Some(origin)
            || obj.get("payload_sha256").and_then(Value::as_str) != Some(expected_digest.as_str())
            || !renderer_matches
        {
            return Err(CoreError::Validation(
                "The ID, origin, state, protocol, payload digest or renderer does not match the receipt."
                    .into(),
            ));
        }
        if bind_public_id {
            if obj.get("public_id") != Some(&Value::Null)
                || obj.get("submission_state").and_then(Value::as_str) != Some("outcome_unknown")
            {
                return Err(CoreError::Validation(
                    "ID binding requires a receipt with a null public ID and outcome_unknown state."
                        .into(),
                ));
            }
        } else if obj.get("public_id").and_then(Value::as_str) != Some(problem_id)
            || obj.get("submission_state").and_then(Value::as_str) != Some("created")
        {
            return Err(CoreError::Validation(
                "The ID or state does not match the receipt.".into(),
            ));
        }
        validate_math_preflight(preflight, payload)?;
        if bind_public_id && let Some(mut_obj) = receipt.as_object_mut() {
            mut_obj.insert("public_id".into(), Value::String(problem_id.to_string()));
            mut_obj.insert("submission_state".into(), Value::String("created".into()));
            mut_obj.insert(
                "public_id_source".into(),
                Value::String("explicit-recovery".into()),
            );
        }
        Ok(receipt)
    })();
    let receipt = validated.map_err(|err| {
        CoreError::Validation(format!(
            "Cannot verify with receipt {}: {err}. No request was sent.",
            path.display()
        ))
    })?;
    if bind_public_id && let Err(err) = write_math_receipt(&path, &receipt) {
        return Err(CoreError::Validation(format!(
            "Cannot save the public ID binding in receipt {}: {err}. No request was sent. {}",
            path.display(),
            format_retry_advice(problem_id, &path, true)
        )));
    }
    Ok((path, receipt))
}

fn extract_created_public_id(answer: &Value) -> Option<String> {
    let first = match answer {
        Value::Array(items) => items.first()?,
        other => other,
    };
    let id = first.get("id")?.as_str()?;
    (!id.trim().is_empty()).then(|| id.to_string())
}

/// Runs only the remote math-render preflight contract for `post-problem` without reserving
/// a submission receipt file or sending a creation request.
pub async fn run_math_problem_preflight_only(
    client: &MarketClient,
    payload: &Value,
) -> CoreResult<Value> {
    let preflight_resp = client.post_math_preflight(payload).await?;
    if preflight_resp.status != 200 {
        return Err(CoreError::Validation(format!(
            "Preflight returned HTTP {} instead of HTTP 200. No creation request was sent. Check the deployed preflight contract.",
            preflight_resp.status
        )));
    }
    validate_math_preflight(&preflight_resp.body, payload).map_err(|err| {
        CoreError::Validation(format!(
            "{err} No creation request was sent. Check the deployed preflight contract."
        ))
    })?;
    Ok(json!({
        "preflight_only": true,
        "valid": true,
        "preflight": preflight_resp.body,
    }))
}

pub async fn post_math_problem_with_receipt(
    client: &MarketClient,
    payload: &Value,
    receipt_file: Option<&Path>,
) -> CoreResult<MathPostOutcome> {
    let origin = format_origin(client.base_url().as_str())?;
    let preflight_resp = client.post_math_preflight(payload).await?;
    if preflight_resp.status != 200 {
        return Err(CoreError::Validation(format!(
            "Preflight returned HTTP {} instead of HTTP 200. No creation request was sent. Check the deployed preflight contract.",
            preflight_resp.status
        )));
    }
    validate_math_preflight(&preflight_resp.body, payload).map_err(|err| {
        CoreError::Validation(format!(
            "{err} No creation request was sent. Check the deployed preflight contract."
        ))
    })?;

    // Run the public-write override guard before reserving an outcome_unknown receipt on disk.
    check_public_write_override_guard(client.cwd(), Some("post"), "POST /api/v1/math-problems")?;

    let (path, mut receipt) =
        prepare_math_receipt(receipt_file, &origin, payload, &preflight_resp.body)?;
    let advice = format_uncertain_advice(&path);
    let create_resp = match client
        .send_request(
            Method::POST,
            "/api/v1/math-problems",
            &[],
            Some(payload),
            true,
        )
        .await
    {
        Ok(resp) => resp,
        Err(
            err @ (CoreError::GateDenied(_)
            | CoreError::AuthMissing(_)
            | CoreError::Usage(_)
            | CoreError::Validation(_)
            | CoreError::Json(_)
            | CoreError::RefusedRedirect(_)),
        ) => return Err(err),
        Err(err @ CoreError::Http { status, .. })
            if (400..500).contains(&status) && !matches!(status, 408 | 409 | 425 | 429) =>
        {
            return Err(err);
        }
        Err(err) => {
            if let CoreError::Http {
                status: 429,
                error_code,
                retry_after_seconds,
                ..
            } = &err
            {
                let is_definite_rate_limit = error_code.as_deref() == Some("rate_limited");
                let retry_after_secs = *retry_after_seconds;
                let submission_state = if is_definite_rate_limit {
                    "rejected_rate_limited"
                } else {
                    "outcome_unknown"
                };
                if let Some(obj) = receipt.as_object_mut() {
                    obj.insert("creation_http_status".into(), json!(429));
                    obj.insert(
                        "retry_after_seconds".into(),
                        retry_after_secs.map_or(Value::Null, |secs| json!(secs)),
                    );
                    obj.insert(
                        "submission_state".into(),
                        Value::String(submission_state.into()),
                    );
                }
                let save_err = write_math_receipt(&path, &receipt).err();
                let wait_hint = retry_after_secs
                    .map_or_else(String::new, |secs| format!(" Retry after {secs} seconds."));
                let mut msg = if is_definite_rate_limit {
                    format!(
                        "{err}.{wait_hint} The rate-limit gate rejected the request before creation. Receipt: {}.",
                        path.display()
                    )
                } else {
                    format!("{err}.{wait_hint} {advice}")
                };
                if let Some(write_err) = save_err {
                    let _ = write!(
                        msg,
                        " Cannot save rate-limit status in receipt {}: {write_err}.",
                        path.display()
                    );
                }
                return Err(CoreError::Validation(msg));
            }
            return Err(CoreError::Validation(format!("{err}. {advice}")));
        }
    };
    let answer = create_resp.body;
    let public_id = extract_created_public_id(&answer);

    if let Some(obj) = receipt.as_object_mut() {
        obj.insert(
            "public_id".into(),
            public_id
                .as_ref()
                .map_or(Value::Null, |id| Value::String(id.clone())),
        );
        obj.insert("creation_http_status".into(), json!(create_resp.status));
        obj.insert(
            "submission_state".into(),
            Value::String(if public_id.is_some() {
                "created".into()
            } else {
                "outcome_unknown".into()
            }),
        );
    }
    if let Err(err) = write_math_receipt(&path, &receipt) {
        let retry = public_id
            .as_deref()
            .map_or_else(|| advice.clone(), |id| format_retry_advice(id, &path, true));
        return Err(CoreError::Validation(format!(
            "The creation response arrived but receipt storage failed: {err}. {retry} Creation response: {answer}"
        )));
    }
    if let Some(obj) = receipt.as_object_mut() {
        obj.insert("creation_response".into(), answer.clone());
    }
    if let Err(err) = write_math_receipt(&path, &receipt) {
        let retry = public_id.as_deref().map_or_else(
            || advice.clone(),
            |id| format_retry_advice(id, &path, false),
        );
        return Err(CoreError::Validation(format!(
            "The public ID was retained but the creation response could not be saved: {err}. {retry} Creation response: {answer}"
        )));
    }

    if let Some(sent_changes) = payload.get("changesIfResolved")
        && answer.get("changesIfResolved") != Some(sent_changes)
    {
        if let Some(obj) = receipt.as_object_mut() {
            obj.insert(
                "verification".into(),
                json!({
                    "status": "failed",
                    "errors": [CHANGES_IF_RESOLVED_UNSTORED_ERR_MSG],
                }),
            );
        }
        let mut msg = CHANGES_IF_RESOLVED_UNSTORED_ERR_MSG.to_string();
        if let Err(err) = write_math_receipt(&path, &receipt) {
            let _ = write!(
                msg,
                " Cannot save field-validation failure in receipt {}: {err}.",
                path.display()
            );
        }
        let retry = public_id.as_deref().map_or_else(
            || advice.clone(),
            |id| format_retry_advice(id, &path, false),
        );
        let _ = write!(msg, " {retry}");
        return Ok(MathPostOutcome {
            creation_response: answer,
            receipt_path: path,
            exit_code: EXIT_CODE_RESPONSE_ECHO_MISMATCH,
            css_warnings: Vec::new(),
            error_message: Some(msg),
        });
    }

    let Some(pid) = public_id else {
        return Ok(MathPostOutcome {
            creation_response: answer,
            receipt_path: path,
            exit_code: 1,
            css_warnings: Vec::new(),
            error_message: Some(format!(
                "The creation response did not identify the public problem. {advice}"
            )),
        });
    };

    match verify_math_receipt(client, &path, &mut receipt).await {
        Ok(outcome) => {
            let error_message = if outcome.errors.is_empty() {
                None
            } else {
                Some(format!(
                    "{}\n{}",
                    outcome.errors.join("\n"),
                    format_retry_advice(&pid, &path, false)
                ))
            };
            Ok(MathPostOutcome {
                creation_response: answer,
                receipt_path: path,
                exit_code: i32::from(error_message.is_some()),
                css_warnings: outcome.css_warnings,
                error_message,
            })
        }
        Err(err) => Ok(MathPostOutcome {
            creation_response: answer,
            receipt_path: path,
            exit_code: 1,
            css_warnings: Vec::new(),
            error_message: Some(err.to_string()),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_inline_and_display_math_with_utf16_offsets() {
        let text = "😀 $x+1$ and $$\\sum_{i=1}^n i$$ plus $ spaced $ and price $5.";
        let got = extract_math_formulas(text);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].tex, "x+1");
        assert!(!got[0].display);
        assert_eq!(got[0].start, 3);
        assert_eq!(got[0].end, 8);
        assert_eq!(got[1].tex, "\\sum_{i=1}^n i");
        assert!(got[1].display);
    }

    #[test]
    fn falls_back_from_unclosed_double_dollar_to_inline_match() {
        let got = extract_math_formulas("$$abc$def$");
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].tex, "abc");
        assert!(!got[0].display);
        assert_eq!(got[0].start, 1);
        assert_eq!(got[0].end, 6);
    }

    #[test]
    fn formats_canonical_json_matching_python_ascii_sorting() -> CoreResult<()> {
        let val = json!({"b": "café😀", "a": [true, 1, null]});
        assert_eq!(
            format_canonical_json(&val)?,
            r#"{"a":[true,1,null],"b":"caf\u00e9\ud83d\ude00"}"#
        );
        Ok(())
    }

    #[test]
    fn ignores_tags_inside_raw_script_elements_and_splits_css_warnings() -> CoreResult<()> {
        let payload = json!({
            "title": "Sample Problem",
            "area": "math.CO",
            "statement": "Let $x > 0$.",
            "motivation": "M",
            "currentState": "C",
            "resolutionCriteria": "R",
            "citations": [],
        });
        let renderer = build_expected_math_renderer();
        let receipt = json!({
            "renderer": renderer,
            "payload": payload,
            "preflight": {
                "fields": {
                    "statement": {
                        "present": true,
                        "formulas": [{"tex": "x > 0", "display": false, "start": 4, "end": 11}]
                    },
                    "statementDetails": {"present": false, "formulas": []},
                    "motivation": {"present": true, "formulas": []},
                    "currentState": {"present": true, "formulas": []},
                    "resolutionCriteria": {"present": true, "formulas": []},
                }
            }
        });
        let html = r#"<!doctype html><html><head><link rel="stylesheet" href="/_next/static/a.css"><script>self.__next_f.push([1,"<span class=\"katex-error\">fake</span>"])</script></head><body><article data-math-problem-id="p1" data-math-renderer='{"katex_version":"0.18.4","options":{"maxSize":10,"throwOnError":false,"trust":false},"tokenizer":"exactory-math-text-v1"}'><h1>Sample Problem</h1><div data-math-field="statement">Let <span class="katex"><span class="katex-mathml"><math><semantics><annotation encoding="application/x-tex">x &gt; 0</annotation></semantics></math></span><span class="katex-html">x &gt; 0</span></span>.</div><div data-math-field="motivation">M</div><div data-math-field="currentState">C</div><div data-math-field="resolutionCriteria">R</div></article></body></html>"#;
        let check = check_math_page(html, "p1", &receipt)?;
        assert!(
            check.errors.is_empty(),
            "unexpected errors: {:?}",
            check.errors
        );
        assert_eq!(check.css_warnings.len(), 1);
        Ok(())
    }
}
