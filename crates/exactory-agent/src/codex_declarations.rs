use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use exactory_core::fs_atomic::{compute_sha256_hex, read_regular_file};
use exactory_core::store::compute_canonical_digest;
use serde_json::{Map, Value, json};

use crate::{AgentError, AgentResult};

pub const CODEX_INPUT_CONTRACT: &str = "observed-exec-rollout-v1";
pub const OUTPUT_GUARD_CONTRACT: &str = "provider-output-guard-v1";
pub const DELIVERED_INSTRUCTIONS_ID: &str = "request.instructions";
pub const MODEL_LISTING_HEADER: &str =
    "Available model overrides (optional; inherited parent model is preferred):\n";
pub const MODEL_LISTING_PLACEHOLDER: &str = "{MODEL_LISTING}\n";

pub const CODEX_CLEAN_ENV_KEYS: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "LANG",
    "TMPDIR",
    "CODEX_HOME",
];
pub const CLAUDE_CLEAN_ENV_KEYS: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "LANG",
    "TMPDIR",
    "CLAUDE_CONFIG_DIR",
];

pub const CLAUDE_ISOLATION_FLAGS: &[&str] = &[
    "-p",
    "--safe-mode",
    "--tools",
    "",
    "--strict-mcp-config",
    "--mcp-config",
    "{\"mcpServers\":{}}",
    "--disable-slash-commands",
    "--no-session-persistence",
    "--permission-prompts",
    "none",
    "--output-format",
    "text",
];

pub const CODEX_EXEC_CONTROLS: &[&str] = &[
    "project_doc_max_bytes=0",
    "developer_instructions=\"\"",
    "features.memories=false",
    "features.external_agent_memory_import=false",
    "features.plugins=false",
    "features.apps=false",
    "features.hooks=false",
    "features.shell_tool=false",
    "features.multi_agent=false",
    "features.code_mode=false",
    "features.code_mode_host=false",
    "features.code_mode_only=false",
    "features.js_repl=false",
    "features.js_repl_tools_only=false",
    "features.browser_use=false",
    "features.computer_use=false",
    "features.skip_host_skill_discovery=true",
    "features.skill_search=false",
    "web_search=\"disabled\"",
    "mcp_servers={}",
];

pub const NATIVE_ENVIRONMENTS: &[&str] =
    &["722c613b0eff734b92f076c866ff2eb55f6298c54180d9d414868d070a6c3ae8"];

pub const NATIVE_DECLARATIONS: &[&str; 3] = &[
    "dfc8dfcb5cdb5a5382ea269f65f676cfb16dcde606c2c222beedb90c17505402",
    "47091490938505958b0c22ff42db6fd79b272a2af6923166f4c2cc53c4fe0df4",
    "6ded806e3cdbb35599ecaf8742574bc5274908472b1729090010c404c2151e8e",
];

pub const NATIVE_DECLARATIONS_0162: &[&str; 3] = &[
    "696b6c75d877084ce308423c72f77f2e8cdb93a2f4ac9ede6e1c3379e7ea8bab",
    "3edd51083129388f52e881435e93e4b981e00c5ee3d62ab5d32e22c428fd504b",
    "6ded806e3cdbb35599ecaf8742574bc5274908472b1729090010c404c2151e8e",
];

pub const NATIVE_TOOL_DECLARATIONS_0167: &str =
    "a066e4e81a2d3e62b1ac3cd628a56afce8ff553b858fa78cb294ea87bfcfe68d";

pub const NATIVE_DECLARATIONS_0167: &[&str; 5] = &[
    NATIVE_TOOL_DECLARATIONS_0167,
    DELIVERED_INSTRUCTIONS_ID,
    NATIVE_DECLARATIONS_0162[0],
    NATIVE_DECLARATIONS_0162[1],
    NATIVE_DECLARATIONS_0162[2],
];

pub const NATIVE_DECLARATION_SETS: &[&[&str]] = &[
    NATIVE_DECLARATIONS.as_slice(),
    NATIVE_DECLARATIONS_0162.as_slice(),
    NATIVE_DECLARATIONS_0167.as_slice(),
];

/// Complete audited listing-free developer declaration tuples (matched tuple-wise, never Cartesian).
/// Historical unaudited `0.172.0` and alternating `0.167.0` tuples are intentionally excluded.
pub const LISTING_FREE_DECLARATION_SETS: &[&[&str; 5]] = &[
    // Codex 0.167.0 (2026-11-10)
    &[
        "2ec7b8ab66029a8461afbc5b08ac79b1fb01c8c9e0fdbfb6b1454757d081ed4c",
        DELIVERED_INSTRUCTIONS_ID,
        "696b6c75d877084ce308423c72f77f2e8cdb93a2f4ac9ede6e1c3379e7ea8bab",
        "3edd51083129388f52e881435e93e4b981e00c5ee3d62ab5d32e22c428fd504b",
        "6ded806e3cdbb35599ecaf8742574bc5274908472b1729090010c404c2151e8e",
    ],
    // Codex 0.167.0 with gpt-6.2-astra / gpt-6.2-sol (2026-11-22)
    &[
        "8788734479b727bef02c931404bff0aee9a54b5c888073e3dec166f1903d66a1",
        DELIVERED_INSTRUCTIONS_ID,
        "696b6c75d877084ce308423c72f77f2e8cdb93a2f4ac9ede6e1c3379e7ea8bab",
        "7069a9f039694cd8325c7e2e3dc61f6da1eead8f92d0d42b606edda70ad42515",
        "6ded806e3cdbb35599ecaf8742574bc5274908472b1729090010c404c2151e8e",
    ],
    // Codex 0.174.0 with gpt-6-astra (audited 2026-12-09 against codesign-verified OpenAI binary
    // SHA-256 5a636cfee64f3f39399a37ba9808fdeb737c6d90c5534dfa90deab7b8b9126c7, rollout digest
    // e7402431546f78a81973403cd67082e022626efe3870ddcc4ddf06a9cb56aaf8)
    &[
        "d451eeda429d3ca027dc38779b6110f2fd94fc5632a8bed4f1f6dd1b68335631",
        DELIVERED_INSTRUCTIONS_ID,
        "0b54823acb41a07e05e30f29587c5aeab82a926e7e23a1c86ec93496dc0702b5",
        "3edd51083129388f52e881435e93e4b981e00c5ee3d62ab5d32e22c428fd504b",
        "6ded806e3cdbb35599ecaf8742574bc5274908472b1729090010c404c2151e8e",
    ],
    // Codex 0.177.4 with gpt-6.3-astra / gpt-6.2-astra / gpt-6.2-sol (audited 2026-12-18 against
    // codesign-verified OpenAI OpCo, LLC (2DC432GLL2) binary SHA-256
    // 6d04966587a2a8e4673cb93d1e2ea42c750b272b30abfa03c69e70a32012dd53, rollout digests
    // 5eb96a8817d9b5a7313ce543e41fe9d342bf4b8aa144154421f07f4358b96792,
    // bc54ae5926d729e91c9e3a4f85e348b65588da0412e6b94a1be03725d7063f1c,
    // 2977814876cbc0436abebdc7df88636247380df2dc748ff7375111df7ae37c25,
    // 5b4631b3238a3d1d4a27cccbcba667ee2dd74bacf3a4b14c4c52ed43422848f5)
    &[
        "bc64d32260603f089d008ebd9ff735ab455d1566822f533f743813bbbfbbef71",
        DELIVERED_INSTRUCTIONS_ID,
        "0012549658c200578e5c90b7abe861386022b4b4182738cd04f59ae9545e6d99",
        "7069a9f039694cd8325c7e2e3dc61f6da1eead8f92d0d42b606edda70ad42515",
        "6ded806e3cdbb35599ecaf8742574bc5274908472b1729090010c404c2151e8e",
    ],
    // Codex 0.177.4 with gpt-6-astra / gpt-6.1-sol (audited 2026-12-18 against codesign-verified
    // OpenAI OpCo, LLC (2DC432GLL2) binary SHA-256
    // 6d04966587a2a8e4673cb93d1e2ea42c750b272b30abfa03c69e70a32012dd53, rollout digests
    // 6a02f748e1100f323d8d31a1c9ea985cd831d9919e393912c7545ecbe4beff3c,
    // fb27fb214cd1c07a65524487437bb7c09cbec2c4cd3c570d28aed3149fd8ec14)
    &[
        "edb033006a633e50a076e3e4ffb9c06e089f78ea843c0a9e607c8044301bebbb",
        DELIVERED_INSTRUCTIONS_ID,
        "0012549658c200578e5c90b7abe861386022b4b4182738cd04f59ae9545e6d99",
        "3edd51083129388f52e881435e93e4b981e00c5ee3d62ab5d32e22c428fd504b",
        "6ded806e3cdbb35599ecaf8742574bc5274908472b1729090010c404c2151e8e",
    ],
];

pub struct RolloutCheckInput<'a> {
    pub events: &'a [Value],
    pub expected_instructions: &'a str,
    pub expected_user_packet: &'a str,
    pub expected_model: Option<&'a str>,
    pub thread_id: &'a str,
    pub workspace_dir: &'a Path,
    pub home_dir: Option<&'a Path>,
    pub excluded_controls: &'a [String],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RolloutInspection {
    pub input_verified: bool,
    pub issues: Vec<String>,
    pub request_digest: String,
    pub packet_digest: String,
    pub rollout_digest: String,
    pub thread_id: String,
    pub developer_digests: Vec<String>,
    pub listing_free_digests: Vec<String>,
    pub environment_digests: Vec<String>,
    pub assistant_output_digest: String,
    pub excluded_controls: Vec<String>,
    pub observed_events: usize,
}

impl RolloutInspection {
    #[must_use]
    pub fn into_evidence_value(self) -> Value {
        json!({
            "input_contract": CODEX_INPUT_CONTRACT,
            "input_verified": self.input_verified,
            "issues": self.issues,
            "request_digest": self.request_digest,
            "packet_digest": self.packet_digest,
            "rollout_digest": self.rollout_digest,
            "thread_id": self.thread_id,
            "developer_digests": self.developer_digests,
            "environment_digests": self.environment_digests,
            "assistant_output_digest": self.assistant_output_digest,
            "excluded_controls": self.excluded_controls,
            "observed_events": self.observed_events,
        })
    }
}

#[must_use]
pub fn remove_model_listing(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(remove_model_listing).collect()),
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (key, val) in map {
                let updated = match (key.as_str(), val) {
                    ("description", Value::String(text)) => {
                        Value::String(strip_model_listing_text(text))
                    }
                    _ => remove_model_listing(val),
                };
                out.insert(key.clone(), updated);
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

fn strip_model_listing_text(text: &str) -> String {
    if !text.contains(MODEL_LISTING_HEADER) {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut pos = 0usize;
    while let Some(rel) = text[pos..].find(MODEL_LISTING_HEADER) {
        let header_end = pos + rel + MODEL_LISTING_HEADER.len();
        out.push_str(&text[pos..header_end]);
        let mut cursor = header_end;
        let mut matched_count = 0usize;
        while let Some(next_cursor) = match_model_override_line(text, cursor) {
            cursor = next_cursor;
            matched_count += 1;
        }
        if matched_count > 0 {
            out.push_str(MODEL_LISTING_PLACEHOLDER);
        }
        pos = cursor;
    }
    out.push_str(&text[pos..]);
    out
}

fn match_model_override_line(text: &str, start: usize) -> Option<usize> {
    let rest = text.get(start..)?;
    let nl_pos = rest.find('\n')?;
    let line = &rest[..nl_pos];
    let after_prefix = line.strip_prefix("- `")?;
    let tick_end = after_prefix.find("`: ")?;
    let model_id = &after_prefix[..tick_end];
    if model_id.is_empty()
        || !model_id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-'))
    {
        return None;
    }
    let after_model = &after_prefix[tick_end + 3..];
    let (_, after_efforts_label) = after_model.split_once(". Reasoning efforts: ")?;
    let (efforts, after_tiers_label) = after_efforts_label.split_once(". Service tiers: ")?;
    let tiers = after_tiers_label.strip_suffix('.')?;
    let efforts_ok = !efforts.is_empty()
        && efforts
            .bytes()
            .all(|b| b.is_ascii_lowercase() || matches!(b, b' ' | b',' | b'(' | b')'));
    let tiers_ok = !tiers.is_empty()
        && tiers
            .bytes()
            .all(|b| b.is_ascii_lowercase() || matches!(b, b' ' | b','));
    if efforts_ok && tiers_ok {
        Some(start + nl_pos + 1)
    } else {
        None
    }
}

/// Encode JSON matching Python's `json.dumps(value, sort_keys=True)` (`", "` and `": "`, ASCII escaped).
#[must_use]
pub fn encode_python_default_json(value: &Value) -> String {
    let mut out = String::new();
    write_python_json(value, &mut out);
    out
}

fn write_python_json(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(flag) => out.push_str(if *flag { "true" } else { "false" }),
        Value::Number(num) => {
            if let Ok(encoded) = serde_json::to_string(num) {
                out.push_str(&encoded);
            }
        }
        Value::String(text) => {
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
        Value::Array(items) => {
            out.push('[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push_str(", ");
                }
                write_python_json(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let sorted: BTreeMap<&str, &Value> = map.iter().map(|(k, v)| (k.as_str(), v)).collect();
            out.push('{');
            for (idx, (key, val)) in sorted.iter().enumerate() {
                if idx > 0 {
                    out.push_str(", ");
                }
                write_python_json(&Value::String((*key).to_string()), out);
                out.push_str(": ");
                write_python_json(val, out);
            }
            out.push('}');
        }
    }
}

fn normalize_xml_tag_value(
    text: &str,
    open_tag: &str,
    close_tag: &str,
    replacement_inner: &str,
    is_valid_inner: impl Fn(&str) -> bool,
) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pos = 0usize;
    while let Some(rel) = text[pos..].find(open_tag) {
        let inner_start = pos + rel + open_tag.len();
        if let Some(close_rel) = text[inner_start..].find(close_tag) {
            let inner = &text[inner_start..inner_start + close_rel];
            if is_valid_inner(inner) {
                out.push_str(&text[pos..inner_start]);
                out.push_str(replacement_inner);
                out.push_str(close_tag);
                pos = inner_start + close_rel + close_tag.len();
                continue;
            }
        }
        out.push_str(&text[pos..inner_start]);
        pos = inner_start;
    }
    out.push_str(&text[pos..]);
    out
}

fn is_iso_date(raw: &str) -> bool {
    let b = raw.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && [0, 1, 2, 3, 5, 6, 8, 9]
            .iter()
            .all(|&idx| b[idx].is_ascii_digit())
}

fn is_timezone_token(raw: &str) -> bool {
    !raw.is_empty()
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'-' | b'/'))
}

#[must_use]
pub fn compute_native_digest(
    text: &str,
    workspace_dir: &Path,
    home_dir: Option<&Path>,
    is_environment: bool,
) -> String {
    let mut normalized = text.to_string();
    if let Ok(canon) = fs::canonicalize(workspace_dir)
        && let Some(canon_str) = canon.to_str()
        && !canon_str.is_empty()
    {
        normalized = normalized.replace(canon_str, "{WORKSPACE}");
    }
    if let Some(raw_str) = workspace_dir.to_str()
        && !raw_str.is_empty()
    {
        normalized = normalized.replace(raw_str, "{WORKSPACE}");
    }
    if let Some(home) = home_dir
        && let Some(home_str) = home.to_str()
        && !home_str.is_empty()
    {
        normalized = normalized.replace(home_str, "{HOME}");
    }
    if is_environment {
        normalized = normalize_xml_tag_value(
            &normalized,
            "<current_date>",
            "</current_date>",
            "{DATE}",
            is_iso_date,
        );
        normalized = normalize_xml_tag_value(
            &normalized,
            "<timezone>",
            "</timezone>",
            "{TIMEZONE}",
            is_timezone_token,
        );
    }
    compute_sha256_hex(normalized.as_bytes())
}

#[must_use]
pub fn is_admitted_developer_tuple(
    developer_digests: &[String],
    listing_free_digests: &[String],
) -> bool {
    let raw_match = NATIVE_DECLARATION_SETS.iter().any(|allowed| {
        allowed.len() == developer_digests.len()
            && allowed
                .iter()
                .zip(developer_digests.iter())
                .all(|(want, got)| *want == got.as_str())
    });
    if raw_match {
        return true;
    }
    LISTING_FREE_DECLARATION_SETS.iter().any(|allowed| {
        allowed.len() == listing_free_digests.len()
            && allowed
                .iter()
                .zip(listing_free_digests.iter())
                .all(|(want, got)| *want == got.as_str())
    })
}

pub fn find_and_read_rollout(thread_id: &str, codex_home: &Path) -> AgentResult<Vec<Value>> {
    if thread_id.is_empty()
        || thread_id.contains('/')
        || thread_id.contains('\\')
        || thread_id.contains("..")
    {
        return Err(AgentError::InvalidResponse(
            "invalid Codex thread identifier".into(),
        ));
    }
    let sessions_dir = codex_home.join("sessions");
    let mut stack = vec![sessions_dir];
    let mut matches: Vec<PathBuf> = Vec::new();
    while let Some(dir) = stack.pop() {
        let Ok(meta) = fs::symlink_metadata(&dir) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_dir() {
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(child_meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if child_meta.file_type().is_symlink() {
                continue;
            }
            if child_meta.is_dir() {
                stack.push(path);
            } else if child_meta.is_file()
                && let Some(name) = path.file_name().and_then(|n| n.to_str())
                && name.contains(thread_id)
                && name.ends_with(".jsonl")
            {
                matches.push(path);
            }
        }
    }
    if matches.len() != 1 {
        return Err(AgentError::InvalidResponse(format!(
            "expected exactly one rollout for thread {thread_id}, found {}",
            matches.len()
        )));
    }
    let raw = read_regular_file(&matches[0]).map_err(|e| AgentError::Io(e.to_string()))?;
    let text = String::from_utf8(raw)
        .map_err(|e| AgentError::InvalidResponse(format!("rollout is not valid UTF-8: {e}")))?;
    let mut events = Vec::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let parsed: Value = serde_json::from_str(line)
            .map_err(|e| AgentError::InvalidResponse(format!("invalid rollout JSON line: {e}")))?;
        if !parsed.is_object() {
            return Err(AgentError::InvalidResponse(
                "rollout JSON line must be an object".into(),
            ));
        }
        events.push(parsed);
    }
    Ok(events)
}

fn extract_rollout_message_text(item: &Value) -> Option<String> {
    let content = item.get("content")?.as_array()?;
    let mut parts = Vec::with_capacity(content.len());
    for entry in content {
        let kind = entry.get("type")?.as_str()?;
        if !matches!(kind, "input_text" | "output_text") {
            return None;
        }
        parts.push(entry.get("text")?.as_str()?);
    }
    Some(parts.join("\n"))
}

fn is_truthy_optional(val: Option<&Value>) -> bool {
    match val {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

#[must_use]
pub fn inspect_codex_rollout(input: &RolloutCheckInput<'_>) -> RolloutInspection {
    let mut issues = BTreeSet::new();
    let mut developer_digests = Vec::new();
    let mut listing_free_digests = Vec::new();
    let mut environment_digests = Vec::new();
    let mut users = Vec::new();
    let mut outputs = Vec::new();
    let mut session_metas = Vec::new();
    let mut packet_seen = false;

    for event in input.events {
        match event.get("type").and_then(Value::as_str) {
            Some("session_meta") => {
                if let Some(payload) = event.get("payload") {
                    session_metas.push(payload);
                }
            }
            Some("turn_context") => {
                if let Some(want_model) = input.expected_model
                    && event.pointer("/payload/model").and_then(Value::as_str) != Some(want_model)
                {
                    issues.insert("turn_model".to_string());
                }
            }
            Some("compacted") => {
                issues.insert("uninspected_compaction".to_string());
            }
            Some("response_item") => {
                let item = event.get("payload").unwrap_or(&Value::Null);
                let serialized_item = encode_python_default_json(item);
                if input
                    .excluded_controls
                    .iter()
                    .any(|tok| !tok.is_empty() && serialized_item.contains(tok.as_str()))
                {
                    issues.insert("excluded_control_exposed".to_string());
                }
                let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
                if item_type == "custom_tool_call" {
                    let name = item
                        .get("name")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("unknown");
                    issues.insert(format!("tool_call:{name}"));
                    continue;
                }
                if item_type == "additional_tools"
                    && item.get("role").and_then(Value::as_str) == Some("developer")
                    && let Some(tools) = item.get("tools").filter(|v| v.is_array())
                {
                    if packet_seen {
                        issues.insert("late_developer_input".to_string());
                    }
                    let raw_encoded = encode_python_default_json(tools);
                    let stripped = remove_model_listing(tools);
                    let stripped_encoded = encode_python_default_json(&stripped);
                    developer_digests.push(compute_native_digest(
                        &raw_encoded,
                        input.workspace_dir,
                        input.home_dir,
                        false,
                    ));
                    listing_free_digests.push(compute_native_digest(
                        &stripped_encoded,
                        input.workspace_dir,
                        input.home_dir,
                        false,
                    ));
                    continue;
                }
                if !matches!(item_type, "message" | "reasoning") {
                    issues.insert("unknown_or_tool_input".to_string());
                    continue;
                }
                if item_type == "reasoning" {
                    if !packet_seen {
                        issues.insert("inherited_reasoning".to_string());
                    }
                    continue;
                }
                let role = item.get("role").and_then(Value::as_str).unwrap_or("");
                if !matches!(role, "developer" | "user" | "assistant") {
                    issues.insert("unknown_input_role".to_string());
                    continue;
                }
                let Some(text) = extract_rollout_message_text(item) else {
                    issues.insert("unknown_message_content".to_string());
                    continue;
                };
                match role {
                    "developer" => {
                        if packet_seen {
                            issues.insert("late_developer_input".to_string());
                        }
                        let digest = if text == input.expected_instructions {
                            DELIVERED_INSTRUCTIONS_ID.to_string()
                        } else {
                            compute_native_digest(&text, input.workspace_dir, input.home_dir, false)
                        };
                        developer_digests.push(digest.clone());
                        listing_free_digests.push(digest);
                    }
                    "assistant" => {
                        if !packet_seen {
                            issues.insert("inherited_assistant_history".to_string());
                        }
                        outputs.push(Value::String(text));
                    }
                    "user" => {
                        if text.starts_with("<environment_context>")
                            && text.ends_with("</environment_context>")
                        {
                            let env_digest = compute_native_digest(
                                &text,
                                input.workspace_dir,
                                input.home_dir,
                                true,
                            );
                            if !NATIVE_ENVIRONMENTS.contains(&env_digest.as_str()) {
                                issues.insert("unexpected_environment".to_string());
                            }
                            environment_digests.push(env_digest);
                        } else {
                            if text == input.expected_user_packet {
                                packet_seen = true;
                            }
                            users.push(text);
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    let meta_valid = session_metas.len() == 1 && {
        let meta = session_metas[0];
        meta.get("id").and_then(Value::as_str) == Some(input.thread_id)
            && meta.get("source").and_then(Value::as_str) == Some("exec")
            && meta
                .pointer("/base_instructions/text")
                .and_then(Value::as_str)
                == Some(input.expected_instructions)
            && !is_truthy_optional(meta.get("forked_from_id"))
            && !is_truthy_optional(meta.get("parent_thread_id"))
    };
    if !meta_valid {
        issues.insert("session_identity_or_instructions".to_string());
    }
    if !is_admitted_developer_tuple(&developer_digests, &listing_free_digests) {
        issues.insert("unknown_developer_input".to_string());
    }
    if environment_digests.len() > 1 {
        issues.insert("repeated_environment_input".to_string());
    }
    if users.len() != 1 || users[0] != input.expected_user_packet {
        issues.insert("packet_or_history_mismatch".to_string());
    }

    let request_val = json!({
        "instructions": input.expected_instructions,
        "input": input.expected_user_packet,
        "model": input.expected_model,
    });
    let request_digest = compute_canonical_digest(&request_val).unwrap_or_else(|_| {
        compute_sha256_hex(encode_python_default_json(&request_val).as_bytes())
    });
    let packet_digest = compute_sha256_hex(input.expected_user_packet.as_bytes());
    let rollout_val = Value::Array(input.events.to_vec());
    let rollout_digest = compute_canonical_digest(&rollout_val).unwrap_or_else(|_| {
        compute_sha256_hex(encode_python_default_json(&rollout_val).as_bytes())
    });
    let outputs_val = Value::Array(outputs);
    let assistant_output_digest = compute_canonical_digest(&outputs_val).unwrap_or_else(|_| {
        compute_sha256_hex(encode_python_default_json(&outputs_val).as_bytes())
    });

    let sorted_issues: Vec<String> = issues.into_iter().collect();
    RolloutInspection {
        input_verified: sorted_issues.is_empty(),
        issues: sorted_issues,
        request_digest,
        packet_digest,
        rollout_digest,
        thread_id: input.thread_id.to_string(),
        developer_digests,
        listing_free_digests,
        environment_digests,
        assistant_output_digest,
        excluded_controls: input.excluded_controls.to_vec(),
        observed_events: input.events.len(),
    }
}

#[must_use]
pub fn format_unverified_reasons(
    is_completed: bool,
    issues: &[String],
    has_excluded_control: bool,
    has_control_mismatch: bool,
) -> Vec<String> {
    let mut reasons = Vec::new();
    if !is_completed {
        reasons.push("call_incomplete".to_string());
    }
    for issue in issues {
        reasons.push(format!("context:{issue}"));
    }
    if has_excluded_control {
        reasons.push("excluded_control".to_string());
    }
    if has_control_mismatch {
        reasons.push("control_mismatch".to_string());
    }
    reasons
}

/// SRC-13/T608 safeguard: detect ASCII email-like tokens emitted by a reviewer outside supplied source evidence.
/// When `output_text` is valid JSON, string leaf values are inspected directly so JSON string quotes do not bypass detection.
#[must_use]
pub fn find_unquoted_leaked_emails(output_text: &str, allowed_source_text: &str) -> Vec<String> {
    let mut allowed_tokens = BTreeSet::new();
    if let Ok(parsed_src) = serde_json::from_str::<Value>(allowed_source_text.trim()) {
        extract_emails_from_json(&parsed_src, &mut allowed_tokens);
    } else {
        extract_emails_from_str(allowed_source_text, &mut allowed_tokens);
    }
    let mut emitted_tokens = BTreeSet::new();
    if let Ok(parsed_out) = serde_json::from_str::<Value>(output_text.trim()) {
        extract_emails_from_json(&parsed_out, &mut emitted_tokens);
    } else {
        extract_emails_from_str(output_text, &mut emitted_tokens);
    }
    emitted_tokens
        .difference(&allowed_tokens)
        .cloned()
        .collect()
}

fn extract_emails_from_json(value: &Value, found: &mut BTreeSet<String>) {
    match value {
        Value::String(text) => extract_emails_from_str(text, found),
        Value::Array(items) => {
            for item in items {
                extract_emails_from_json(item, found);
            }
        }
        Value::Object(map) => {
            for (key, val) in map {
                extract_emails_from_str(key, found);
                extract_emails_from_json(val, found);
            }
        }
        _ => {}
    }
}

fn extract_emails_from_str(text: &str, found: &mut BTreeSet<String>) {
    let bytes = text.as_bytes();
    let len = bytes.len();
    for (at_idx, &b) in bytes.iter().enumerate() {
        if b != b'@' {
            continue;
        }
        let mut left = at_idx;
        while left > 0 && is_email_local_byte(bytes[left - 1]) {
            left -= 1;
        }
        let mut right = at_idx + 1;
        while right < len && is_email_domain_byte(bytes[right]) {
            right += 1;
        }
        let local = text[left..at_idx].trim_matches('.');
        let domain = text[at_idx + 1..right].trim_matches(|c| c == '.' || c == '-');
        if is_plausible_email(local, domain) {
            found.insert(format!("{local}@{domain}").to_ascii_lowercase());
        }
    }
}

fn is_email_local_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'%' | b'+' | b'-')
}

fn is_email_domain_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-')
}

fn is_plausible_email(local: &str, domain: &str) -> bool {
    if local.is_empty() || !domain.contains('.') {
        return false;
    }
    let labels: Vec<&str> = domain.split('.').collect();
    if labels
        .iter()
        .any(|l| l.is_empty() || l.starts_with('-') || l.ends_with('-'))
    {
        return false;
    }
    labels
        .last()
        .is_some_and(|tld| tld.len() >= 2 && tld.bytes().all(|b| b.is_ascii_alphabetic()))
}
