use std::fmt;
use std::fs;
use std::io;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use exactory_core::CLI_VERSION_STR;
use exactory_core::fs_atomic::compute_sha256_hex;
use exactory_core::http_guard::{DEFAULT_ERROR_BODY_MAX_CHARS, truncate_error_body};
use exactory_core::review::{
    ContextEvidence, IsolationAssuranceTier, ObservedRequest, RetentionControl,
    find_review_adapter_spec, validate_route_binary_path,
};
use exactory_core::secret::SecretString;
pub use exactory_core::settings::{
    ApprovalMode, DEFAULT_ANTHROPIC_BASE_URL, DEFAULT_ANTHROPIC_MODEL, DEFAULT_ANTHROPIC_VERSION,
    DEFAULT_CLI_EXEC_MODEL, DEFAULT_CUSTOM_MODEL, DEFAULT_GEMINI_BASE_URL, DEFAULT_GEMINI_MODEL,
    DEFAULT_OPENAI_BASE_URL, DEFAULT_OPENAI_MODEL, DEFAULT_OPENROUTER_BASE_URL,
    DEFAULT_OPENROUTER_MODEL, ExecutionTransport, ModelRoute, ProviderId as ProviderKind,
    ResolvedAgentSettings, ThinkingLevel, format_priority_label,
};
use exactory_core::store::compute_canonical_digest;
use exactory_core::vault::{SecretSource, resolve_secret_with_source};
use reqwest::Client;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tracing::debug;
use url::Url;

use crate::codex_declarations::{
    CLAUDE_CLEAN_ENV_KEYS, CLAUDE_ISOLATION_FLAGS, CODEX_CLEAN_ENV_KEYS, CODEX_EXEC_CONTROLS,
    CODEX_INPUT_CONTRACT, RolloutCheckInput, find_and_read_rollout, inspect_codex_rollout,
};
use crate::{AgentError, AgentResult};

const PROVIDER_TIMEOUT_SECS: u64 = 180;
const DOCTOR_AUTH_TIMEOUT_SECS: u64 = 10;
const ANTHROPIC_DEFAULT_MAX_TOKENS: u32 = 4096;
const DIAGNOSTIC_TAIL_LINE_LIMIT: usize = 4;
const DIAGNOSTIC_PRIORITY_TOKENS: &[&str] = &[
    "error",
    "usage limit",
    "rate limit",
    "quota",
    "billing",
    "payment",
    "past due",
    "unauthorized",
    "forbidden",
    "authentication",
    "not logged in",
    "login",
    "credit",
    "failed",
    "overloaded",
    "context length",
    "too long",
    "denied",
    "invalid",
    "subscription",
];
const SEVERE_AUTH_OR_QUOTA_TOKENS: &[&str] = &[
    "usage limit",
    "rate limit",
    "quota",
    "billing",
    "payment",
    "past due",
    "unauthorized",
    "forbidden",
    "authentication",
    "subscription",
];
const SECRET_TOKEN_PREFIXES: &[&str] = &["sk-", "exk_"];
const ANTHROPIC_RETENTION_NOTE: &str =
    "no_wire_store_flag_30d_default_or_org_zdr_covered_models_30d";
const GEMINI_OPENAI_COMPAT_RETENTION_NOTE: &str = "openai_compat_store_flag_undocumented_paid_tier_developer_logs_default_store_true_since_2026_10_26";
const ISOLATED_REVIEW_UNSUPPORTED_ERR_MSG: &str =
    "isolated_review_unsupported: provider does not implement isolated review attestation";
const ISOLATED_REVIEW_FAILOVER_ERR_MSG: &str =
    "isolated_review_requires_single_route: failover provider is not allowed for isolated review";
const SECRET_ASSIGNMENT_KEYS: &[&str] = &[
    "OPENAI_API_KEY=",
    "ANTHROPIC_API_KEY=",
    "EXACTORY_API_KEY=",
    "GEMINI_API_KEY=",
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ChatMessage {
    User(String),
    Assistant {
        text: String,
        tool_calls: Vec<ToolCall>,
    },
    ToolResult {
        call_id: String,
        name: String,
        output: String,
        is_error: bool,
    },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProviderTurn {
    pub text: String,
    pub tool_calls: Vec<ToolCall>,
    pub usage: Option<TokenUsage>,
    pub stop_reason: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ReviewTurn {
    pub turn: ProviderTurn,
    pub observed_request: ObservedRequest,
    pub context_evidence: ContextEvidence,
}

#[async_trait]
pub trait ModelProvider: Send + Sync {
    fn provider_name(&self) -> &str;
    fn model_name(&self) -> &str;
    fn thinking_level(&self) -> Option<ThinkingLevel> {
        None
    }
    fn approval_mode(&self) -> Option<ApprovalMode> {
        None
    }
    async fn generate_turn(
        &self,
        system_prompt: &str,
        messages: &[ChatMessage],
        tools: &[ToolSpec],
    ) -> AgentResult<ProviderTurn>;

    async fn generate_isolated_review_turn(
        &self,
        _system_prompt: &str,
        _user_packet: &str,
        _excluded_controls: &[String],
    ) -> AgentResult<ReviewTurn> {
        Err(AgentError::NotConfigured(
            ISOLATED_REVIEW_UNSUPPORTED_ERR_MSG.into(),
        ))
    }
}

fn extract_endpoint_origin(endpoint: &str) -> Option<String> {
    Url::parse(endpoint)
        .ok()
        .map(|u| u.origin().ascii_serialization())
}

fn serialize_json_request_body(payload: &Value) -> AgentResult<Vec<u8>> {
    serde_json::to_vec(payload)
        .map_err(|e| AgentError::InvalidResponse(format!("failed to serialize request: {e}")))
}

fn count_payload_tools(payload: &Value) -> usize {
    payload
        .get("tools")
        .and_then(Value::as_array)
        .map_or(0, Vec::len)
}

fn has_excluded_control_leak(text: &str, excluded_controls: &[String]) -> bool {
    excluded_controls
        .iter()
        .any(|control| !control.is_empty() && text.contains(control))
}

fn build_http_review_evidence(
    endpoint_origin: Option<&str>,
    tools_count: usize,
    retention_control: RetentionControl,
    serialized_request_sha256: &str,
    packet_sha256: String,
    vendor_note: Option<&str>,
) -> ContextEvidence {
    let mut details = Map::new();
    details.insert("endpoint_origin".into(), json!(endpoint_origin));
    details.insert("tools_count".into(), json!(tools_count));
    details.insert("retention_control".into(), json!(retention_control));
    details.insert("packet_sha256".into(), Value::String(packet_sha256));
    if let Some(note) = vendor_note {
        details.insert(
            "vendor_retention_note".into(),
            Value::String(note.to_string()),
        );
    }
    ContextEvidence {
        input_verified: true,
        isolation_assurance_tier: IsolationAssuranceTier::HarnessConstructedHttpWire,
        serialized_request_sha256: Some(serialized_request_sha256.to_string()),
        rollout_verified: None,
        fresh_temp_dir: None,
        canary_clean: None,
        email_leak_clean: None,
        details,
    }
}

fn build_provider_http_client(is_redirect_allowed: bool) -> AgentResult<Client> {
    let mut builder = Client::builder()
        .user_agent(format!("exactory-cli/{CLI_VERSION_STR}"))
        .timeout(Duration::from_secs(PROVIDER_TIMEOUT_SECS));
    if !is_redirect_allowed {
        builder = builder
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy();
    }
    builder
        .build()
        .map_err(|e| AgentError::Network(format!("failed to create provider HTTP client: {e}")))
}

fn resolve_request_client(
    client: &Client,
    is_redirect_allowed: bool,
    is_isolated_review: bool,
) -> AgentResult<Client> {
    if is_isolated_review && is_redirect_allowed {
        build_provider_http_client(false)
    } else {
        Ok(client.clone())
    }
}

pub struct OpenAiProvider {
    base_url: String,
    model: String,
    thinking_level: Option<ThinkingLevel>,
    api_key: SecretString,
    client: Client,
    is_redirect_allowed: bool,
}

impl fmt::Debug for OpenAiProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenAiProvider")
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("api_key", &self.api_key)
            .finish()
    }
}

impl OpenAiProvider {
    pub fn build(base_url: String, model: String, api_key: SecretString) -> AgentResult<Self> {
        Self::build_with_redirects(base_url, model, api_key, true)
    }

    fn build_with_redirects(
        base_url: String,
        model: String,
        api_key: SecretString,
        is_redirect_allowed: bool,
    ) -> AgentResult<Self> {
        if api_key.is_empty() {
            return Err(AgentError::NotConfigured("OPENAI_API_KEY is empty".into()));
        }
        Ok(Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            model,
            thinking_level: None,
            api_key,
            client: build_provider_http_client(is_redirect_allowed)?,
            is_redirect_allowed,
        })
    }

    #[must_use]
    pub fn with_thinking_level(mut self, level: ThinkingLevel) -> Self {
        self.thinking_level = Some(level);
        self
    }

    fn build_request_payload(
        &self,
        system_prompt: &str,
        messages: &[ChatMessage],
        tools: &[ToolSpec],
        is_isolated_review: bool,
    ) -> Value {
        let mut input = Vec::new();
        for msg in messages {
            match msg {
                ChatMessage::User(text) => {
                    input.push(json!({ "role": "user", "content": text }));
                }
                ChatMessage::Assistant { text, tool_calls } => {
                    if !text.is_empty() {
                        input.push(json!({ "role": "assistant", "content": text }));
                    }
                    for call in tool_calls {
                        let args_str = serde_json::to_string(&call.arguments)
                            .unwrap_or_else(|_| "{}".to_string());
                        input.push(json!({
                            "type": "function_call",
                            "call_id": call.id,
                            "name": call.name,
                            "arguments": args_str,
                        }));
                    }
                }
                ChatMessage::ToolResult {
                    call_id, output, ..
                } => {
                    input.push(json!({
                        "type": "function_call_output",
                        "call_id": call_id,
                        "output": output,
                    }));
                }
            }
        }

        let tool_defs: Vec<Value> = if is_isolated_review {
            Vec::new()
        } else {
            tools
                .iter()
                .map(|t| {
                    json!({
                        "type": "function",
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.parameters,
                    })
                })
                .collect()
        };

        let mut payload = json!({
            "model": self.model,
            "instructions": system_prompt,
            "input": input,
        });
        if let Some(obj) = payload.as_object_mut() {
            if is_isolated_review {
                obj.insert("store".into(), Value::Bool(false));
            } else if !tool_defs.is_empty() {
                obj.insert("tools".into(), Value::Array(tool_defs));
            }
            if let Some(effort) = self
                .thinking_level
                .and_then(ThinkingLevel::as_openai_effort)
            {
                obj.insert("reasoning".into(), json!({ "effort": effort }));
            }
        }
        payload
    }

    async fn send_request_bytes(
        &self,
        endpoint: &str,
        body_bytes: Vec<u8>,
        is_isolated_review: bool,
    ) -> AgentResult<ProviderTurn> {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        let auth = HeaderValue::from_str(&format!("Bearer {}", self.api_key.expose_secret()))
            .map_err(|_| {
                AgentError::NotConfigured("OPENAI_API_KEY contains invalid header bytes".into())
            })?;
        headers.insert(AUTHORIZATION, auth);

        let client =
            resolve_request_client(&self.client, self.is_redirect_allowed, is_isolated_review)?;
        debug!(provider = "openai_responses", model = %self.model, "requesting model turn");
        let resp = client
            .post(endpoint)
            .headers(headers)
            .body(body_bytes)
            .send()
            .await
            .map_err(|e| AgentError::Network(format!("OpenAI Responses request failed: {e}")))?;

        let status = resp.status();
        let raw = resp
            .text()
            .await
            .map_err(|e| AgentError::Network(format!("failed reading OpenAI response: {e}")))?;
        if !status.is_success() {
            return Err(AgentError::ProviderHttp {
                status: status.as_u16(),
                message: truncate_error_body(
                    &redact_inline_secrets(&raw),
                    DEFAULT_ERROR_BODY_MAX_CHARS,
                ),
            });
        }

        let parsed: Value = serde_json::from_str(&raw)
            .map_err(|e| AgentError::InvalidResponse(format!("invalid JSON: {e}")))?;

        let mut text_parts = Vec::new();
        let mut tool_calls = Vec::new();
        if let Some(items) = parsed.get("output").and_then(Value::as_array) {
            for item in items {
                match item.get("type").and_then(Value::as_str) {
                    Some("message") => {
                        if let Some(content) = item.get("content").and_then(Value::as_array) {
                            for block in content {
                                if let Some(t) = block.get("text").and_then(Value::as_str) {
                                    text_parts.push(t.to_string());
                                }
                            }
                        }
                    }
                    Some("function_call") => {
                        let id = item
                            .get("call_id")
                            .or_else(|| item.get("id"))
                            .and_then(Value::as_str)
                            .unwrap_or("call_0")
                            .to_string();
                        let name = item
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let args_val = match item.get("arguments") {
                            Some(Value::String(s)) => {
                                serde_json::from_str::<Value>(s).unwrap_or_else(|_| json!({}))
                            }
                            Some(other) => other.clone(),
                            None => json!({}),
                        };
                        tool_calls.push(ToolCall {
                            id,
                            name,
                            arguments: args_val,
                        });
                    }
                    _ => {}
                }
            }
        }
        if text_parts.is_empty()
            && let Some(top_text) = parsed.get("output_text").and_then(Value::as_str)
            && !top_text.is_empty()
        {
            text_parts.push(top_text.to_string());
        }

        let usage = parsed.get("usage").map(|u| TokenUsage {
            input_tokens: u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0),
            output_tokens: u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0),
        });
        let stop_reason = parsed
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("completed")
            .to_string();

        Ok(ProviderTurn {
            text: text_parts.join("\n"),
            tool_calls,
            usage,
            stop_reason,
        })
    }
}

#[async_trait]
impl ModelProvider for OpenAiProvider {
    fn provider_name(&self) -> &str {
        "openai_responses"
    }

    fn model_name(&self) -> &str {
        &self.model
    }

    fn thinking_level(&self) -> Option<ThinkingLevel> {
        self.thinking_level
    }

    async fn generate_turn(
        &self,
        system_prompt: &str,
        messages: &[ChatMessage],
        tools: &[ToolSpec],
    ) -> AgentResult<ProviderTurn> {
        let payload = self.build_request_payload(system_prompt, messages, tools, false);
        let body_bytes = serialize_json_request_body(&payload)?;
        let endpoint = format!("{}/v1/responses", self.base_url);
        self.send_request_bytes(&endpoint, body_bytes, false).await
    }

    async fn generate_isolated_review_turn(
        &self,
        system_prompt: &str,
        user_packet: &str,
        _excluded_controls: &[String],
    ) -> AgentResult<ReviewTurn> {
        let messages = [ChatMessage::User(user_packet.to_string())];
        let payload = self.build_request_payload(system_prompt, &messages, &[], true);
        let tools_count = count_payload_tools(&payload);
        let body_bytes = serialize_json_request_body(&payload)?;
        let serialized_request_sha256 = compute_sha256_hex(&body_bytes);
        let endpoint = format!("{}/v1/responses", self.base_url);
        let endpoint_origin = extract_endpoint_origin(&endpoint);
        let turn = self.send_request_bytes(&endpoint, body_bytes, true).await?;
        let context_evidence = build_http_review_evidence(
            endpoint_origin.as_deref(),
            tools_count,
            RetentionControl::SentStoreFalse,
            &serialized_request_sha256,
            compute_sha256_hex(user_packet.as_bytes()),
            None,
        );
        let observed_request = ObservedRequest {
            provider: self.provider_name().to_string(),
            model: self.model.clone(),
            endpoint_origin,
            tools_count,
            retention_control: RetentionControl::SentStoreFalse,
            serialized_request_sha256: Some(serialized_request_sha256),
            command_argv: None,
            allowlisted_env_keys: None,
        };
        Ok(ReviewTurn {
            turn,
            observed_request,
            context_evidence,
        })
    }
}

pub struct AnthropicProvider {
    base_url: String,
    model: String,
    api_version: String,
    thinking_level: Option<ThinkingLevel>,
    api_key: SecretString,
    client: Client,
    is_redirect_allowed: bool,
}

impl fmt::Debug for AnthropicProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnthropicProvider")
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("api_version", &self.api_version)
            .field("api_key", &self.api_key)
            .finish()
    }
}

impl AnthropicProvider {
    pub fn build(
        base_url: String,
        model: String,
        api_version: String,
        api_key: SecretString,
    ) -> AgentResult<Self> {
        Self::build_with_redirects(base_url, model, api_version, api_key, true)
    }

    fn build_with_redirects(
        base_url: String,
        model: String,
        api_version: String,
        api_key: SecretString,
        is_redirect_allowed: bool,
    ) -> AgentResult<Self> {
        if api_key.is_empty() {
            return Err(AgentError::NotConfigured(
                "ANTHROPIC_API_KEY is empty".into(),
            ));
        }
        Ok(Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            model,
            api_version,
            thinking_level: None,
            api_key,
            client: build_provider_http_client(is_redirect_allowed)?,
            is_redirect_allowed,
        })
    }

    #[must_use]
    pub fn with_thinking_level(mut self, level: ThinkingLevel) -> Self {
        self.thinking_level = Some(level);
        self
    }

    fn build_request_payload(
        &self,
        system_prompt: &str,
        messages: &[ChatMessage],
        tools: &[ToolSpec],
    ) -> Value {
        let mut wire_messages: Vec<Value> = Vec::new();
        let mut pending_tool_results: Vec<Value> = Vec::new();

        let flush_tool_results = |pending: &mut Vec<Value>, target: &mut Vec<Value>| {
            if !pending.is_empty() {
                target.push(json!({
                    "role": "user",
                    "content": std::mem::take(pending),
                }));
            }
        };

        for msg in messages {
            match msg {
                ChatMessage::ToolResult {
                    call_id,
                    output,
                    is_error,
                    ..
                } => {
                    pending_tool_results.push(json!({
                        "type": "tool_result",
                        "tool_use_id": call_id,
                        "content": output,
                        "is_error": is_error,
                    }));
                }
                ChatMessage::User(text) => {
                    flush_tool_results(&mut pending_tool_results, &mut wire_messages);
                    wire_messages.push(json!({ "role": "user", "content": text }));
                }
                ChatMessage::Assistant { text, tool_calls } => {
                    flush_tool_results(&mut pending_tool_results, &mut wire_messages);
                    let mut blocks = Vec::new();
                    if !text.is_empty() {
                        blocks.push(json!({ "type": "text", "text": text }));
                    }
                    for call in tool_calls {
                        blocks.push(json!({
                            "type": "tool_use",
                            "id": call.id,
                            "name": call.name,
                            "input": call.arguments,
                        }));
                    }
                    wire_messages.push(json!({ "role": "assistant", "content": blocks }));
                }
            }
        }
        flush_tool_results(&mut pending_tool_results, &mut wire_messages);

        let tool_defs: Vec<Value> = tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "input_schema": t.parameters,
                })
            })
            .collect();

        let thinking_budget = self
            .thinking_level
            .and_then(ThinkingLevel::as_anthropic_budget_tokens);
        let max_tokens = thinking_budget.map_or(ANTHROPIC_DEFAULT_MAX_TOKENS, |budget| {
            budget.saturating_add(ANTHROPIC_DEFAULT_MAX_TOKENS)
        });
        let mut payload = json!({
            "model": self.model,
            "max_tokens": max_tokens,
            "system": system_prompt,
            "messages": wire_messages,
        });
        if let Some(obj) = payload.as_object_mut() {
            if !tool_defs.is_empty() {
                obj.insert("tools".into(), Value::Array(tool_defs));
            }
            if let Some(budget) = thinking_budget {
                obj.insert(
                    "thinking".into(),
                    json!({ "type": "enabled", "budget_tokens": budget }),
                );
            }
        }
        payload
    }

    async fn send_request_bytes(
        &self,
        endpoint: &str,
        body_bytes: Vec<u8>,
        is_isolated_review: bool,
    ) -> AgentResult<ProviderTurn> {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        let key_hv = HeaderValue::from_str(self.api_key.expose_secret()).map_err(|_| {
            AgentError::NotConfigured("ANTHROPIC_API_KEY contains invalid header bytes".into())
        })?;
        headers.insert("x-api-key", key_hv);
        let ver_hv = HeaderValue::from_str(&self.api_version).map_err(|_| {
            AgentError::NotConfigured("anthropic-version contains invalid header bytes".into())
        })?;
        headers.insert("anthropic-version", ver_hv);

        let client =
            resolve_request_client(&self.client, self.is_redirect_allowed, is_isolated_review)?;
        debug!(provider = "anthropic_messages", model = %self.model, "requesting model turn");
        let resp = client
            .post(endpoint)
            .headers(headers)
            .body(body_bytes)
            .send()
            .await
            .map_err(|e| AgentError::Network(format!("Anthropic Messages request failed: {e}")))?;

        let status = resp.status();
        let raw = resp
            .text()
            .await
            .map_err(|e| AgentError::Network(format!("failed reading Anthropic response: {e}")))?;
        if !status.is_success() {
            return Err(AgentError::ProviderHttp {
                status: status.as_u16(),
                message: truncate_error_body(
                    &redact_inline_secrets(&raw),
                    DEFAULT_ERROR_BODY_MAX_CHARS,
                ),
            });
        }

        let parsed: Value = serde_json::from_str(&raw)
            .map_err(|e| AgentError::InvalidResponse(format!("invalid JSON: {e}")))?;

        let mut text_parts = Vec::new();
        let mut tool_calls = Vec::new();
        if let Some(blocks) = parsed.get("content").and_then(Value::as_array) {
            for block in blocks {
                match block.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        if let Some(t) = block.get("text").and_then(Value::as_str) {
                            text_parts.push(t.to_string());
                        }
                    }
                    Some("tool_use") => {
                        let id = block
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or("toolu_0")
                            .to_string();
                        let name = block
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let input_val = block.get("input").cloned().unwrap_or_else(|| json!({}));
                        tool_calls.push(ToolCall {
                            id,
                            name,
                            arguments: input_val,
                        });
                    }
                    _ => {}
                }
            }
        }

        let usage = parsed.get("usage").map(|u| TokenUsage {
            input_tokens: u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0),
            output_tokens: u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0),
        });
        let stop_reason = parsed
            .get("stop_reason")
            .and_then(Value::as_str)
            .unwrap_or("end_turn")
            .to_string();

        Ok(ProviderTurn {
            text: text_parts.join("\n"),
            tool_calls,
            usage,
            stop_reason,
        })
    }
}

#[async_trait]
impl ModelProvider for AnthropicProvider {
    fn provider_name(&self) -> &str {
        "anthropic_messages"
    }

    fn model_name(&self) -> &str {
        &self.model
    }

    fn thinking_level(&self) -> Option<ThinkingLevel> {
        self.thinking_level
    }

    async fn generate_turn(
        &self,
        system_prompt: &str,
        messages: &[ChatMessage],
        tools: &[ToolSpec],
    ) -> AgentResult<ProviderTurn> {
        let payload = self.build_request_payload(system_prompt, messages, tools);
        let body_bytes = serialize_json_request_body(&payload)?;
        let endpoint = format!("{}/v1/messages", self.base_url);
        self.send_request_bytes(&endpoint, body_bytes, false).await
    }

    async fn generate_isolated_review_turn(
        &self,
        system_prompt: &str,
        user_packet: &str,
        _excluded_controls: &[String],
    ) -> AgentResult<ReviewTurn> {
        let messages = [ChatMessage::User(user_packet.to_string())];
        let payload = self.build_request_payload(system_prompt, &messages, &[]);
        let tools_count = count_payload_tools(&payload);
        let body_bytes = serialize_json_request_body(&payload)?;
        let serialized_request_sha256 = compute_sha256_hex(&body_bytes);
        let endpoint = format!("{}/v1/messages", self.base_url);
        let endpoint_origin = extract_endpoint_origin(&endpoint);
        let turn = self.send_request_bytes(&endpoint, body_bytes, true).await?;
        let context_evidence = build_http_review_evidence(
            endpoint_origin.as_deref(),
            tools_count,
            RetentionControl::StatelessByProtocol,
            &serialized_request_sha256,
            compute_sha256_hex(user_packet.as_bytes()),
            Some(ANTHROPIC_RETENTION_NOTE),
        );
        let observed_request = ObservedRequest {
            provider: self.provider_name().to_string(),
            model: self.model.clone(),
            endpoint_origin,
            tools_count,
            retention_control: RetentionControl::StatelessByProtocol,
            serialized_request_sha256: Some(serialized_request_sha256),
            command_argv: None,
            allowlisted_env_keys: None,
        };
        Ok(ReviewTurn {
            turn,
            observed_request,
            context_evidence,
        })
    }
}

#[must_use]
pub fn is_loopback_base_url(raw: &str) -> bool {
    let Ok(parsed) = Url::parse(raw) else {
        return false;
    };
    matches!(
        parsed.host_str(),
        Some("localhost" | "127.0.0.1" | "::1" | "[::1]")
    )
}

pub struct OpenAiCompatibleProvider {
    kind: ProviderKind,
    base_url: String,
    model: String,
    thinking_level: Option<ThinkingLevel>,
    api_key: Option<SecretString>,
    client: Client,
    is_redirect_allowed: bool,
}

impl fmt::Debug for OpenAiCompatibleProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenAiCompatibleProvider")
            .field("kind", &self.kind)
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("thinking_level", &self.thinking_level)
            .field("has_api_key", &self.api_key.is_some())
            .finish()
    }
}

impl OpenAiCompatibleProvider {
    pub fn build(
        kind: ProviderKind,
        base_url: String,
        model: String,
        api_key: Option<SecretString>,
    ) -> AgentResult<Self> {
        Self::build_with_redirects(kind, base_url, model, api_key, true)
    }

    fn build_with_redirects(
        kind: ProviderKind,
        base_url: String,
        model: String,
        api_key: Option<SecretString>,
        is_redirect_allowed: bool,
    ) -> AgentResult<Self> {
        let trimmed_url = base_url.trim().trim_end_matches('/').to_string();
        if trimmed_url.is_empty() {
            return Err(AgentError::NotConfigured(format!(
                "base_url is required for {} provider",
                kind.as_str()
            )));
        }
        let non_empty_key = api_key.filter(|k| !k.is_empty());
        if non_empty_key.is_none() && !is_loopback_base_url(&trimmed_url) {
            let env_name = kind.api_key_env_name().unwrap_or("API key");
            return Err(AgentError::NotConfigured(format!(
                "{env_name} is required for non-local {} endpoint",
                kind.as_str()
            )));
        }
        Ok(Self {
            kind,
            base_url: trimmed_url,
            model,
            thinking_level: None,
            api_key: non_empty_key,
            client: build_provider_http_client(is_redirect_allowed)?,
            is_redirect_allowed,
        })
    }

    #[must_use]
    pub fn with_thinking_level(mut self, level: ThinkingLevel) -> Self {
        self.thinking_level = Some(level);
        self
    }

    fn build_request_payload(
        &self,
        system_prompt: &str,
        messages: &[ChatMessage],
        tools: &[ToolSpec],
    ) -> Value {
        let mut wire_messages = vec![json!({ "role": "system", "content": system_prompt })];
        for msg in messages {
            match msg {
                ChatMessage::User(text) => {
                    wire_messages.push(json!({ "role": "user", "content": text }));
                }
                ChatMessage::Assistant { text, tool_calls } => {
                    let mut entry = json!({ "role": "assistant" });
                    if let Some(obj) = entry.as_object_mut() {
                        if !text.is_empty() {
                            obj.insert("content".into(), Value::String(text.clone()));
                        } else if tool_calls.is_empty() {
                            obj.insert("content".into(), Value::String(String::new()));
                        }
                        if !tool_calls.is_empty() {
                            let encoded: Vec<Value> = tool_calls
                                .iter()
                                .map(|call| {
                                    let args_str = serde_json::to_string(&call.arguments)
                                        .unwrap_or_else(|_| "{}".to_string());
                                    json!({
                                        "id": call.id,
                                        "type": "function",
                                        "function": {
                                            "name": call.name,
                                            "arguments": args_str,
                                        }
                                    })
                                })
                                .collect();
                            obj.insert("tool_calls".into(), Value::Array(encoded));
                        }
                    }
                    wire_messages.push(entry);
                }
                ChatMessage::ToolResult {
                    call_id, output, ..
                } => {
                    wire_messages.push(json!({
                        "role": "tool",
                        "tool_call_id": call_id,
                        "content": output,
                    }));
                }
            }
        }

        let tool_defs: Vec<Value> = tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "function": {
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.parameters,
                    }
                })
            })
            .collect();

        let mut payload = json!({
            "model": self.model,
            "messages": wire_messages,
        });
        if let Some(obj) = payload.as_object_mut() {
            if !tool_defs.is_empty() {
                obj.insert("tools".into(), Value::Array(tool_defs));
            }
            if let Some(effort) = self
                .thinking_level
                .and_then(ThinkingLevel::as_openai_compat_effort)
            {
                obj.insert("reasoning_effort".into(), Value::String(effort.into()));
            }
        }
        payload
    }

    async fn send_request_bytes(
        &self,
        endpoint: &str,
        body_bytes: Vec<u8>,
        is_isolated_review: bool,
    ) -> AgentResult<ProviderTurn> {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        if let Some(ref key) = self.api_key {
            let auth = HeaderValue::from_str(&format!("Bearer {}", key.expose_secret())).map_err(
                |_| {
                    AgentError::NotConfigured(format!(
                        "{} API key contains invalid header bytes",
                        self.kind.as_str()
                    ))
                },
            )?;
            headers.insert(AUTHORIZATION, auth);
        }

        let client =
            resolve_request_client(&self.client, self.is_redirect_allowed, is_isolated_review)?;
        debug!(provider = self.kind.runtime_name(), model = %self.model, "requesting chat completion");
        let resp = client
            .post(endpoint)
            .headers(headers)
            .body(body_bytes)
            .send()
            .await
            .map_err(|e| {
                AgentError::Network(format!("{} request failed: {e}", self.kind.as_str()))
            })?;

        let status = resp.status();
        let raw = resp.text().await.map_err(|e| {
            AgentError::Network(format!(
                "failed reading {} response: {e}",
                self.kind.as_str()
            ))
        })?;
        if !status.is_success() {
            return Err(AgentError::ProviderHttp {
                status: status.as_u16(),
                message: truncate_error_body(
                    &redact_inline_secrets(&raw),
                    DEFAULT_ERROR_BODY_MAX_CHARS,
                ),
            });
        }

        let parsed: Value = serde_json::from_str(&raw)
            .map_err(|e| AgentError::InvalidResponse(format!("invalid JSON: {e}")))?;
        let choice = parsed
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .ok_or_else(|| {
                AgentError::InvalidResponse("response did not include choices[0]".into())
            })?;
        let message = choice.get("message").unwrap_or(&Value::Null);
        let text = match message.get("content") {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Array(parts)) => parts
                .iter()
                .filter_map(|p| p.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n"),
            _ => String::new(),
        };
        let mut tool_calls = Vec::new();
        if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
            for (idx, item) in calls.iter().enumerate() {
                let id = item
                    .get("id")
                    .and_then(Value::as_str)
                    .map_or_else(|| format!("call_{idx}"), str::to_string);
                let func = item.get("function").unwrap_or(&Value::Null);
                let name = func
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let arguments = match func.get("arguments") {
                    Some(Value::String(raw_args)) => {
                        serde_json::from_str(raw_args).unwrap_or_else(|_| json!({}))
                    }
                    Some(obj @ Value::Object(_)) => obj.clone(),
                    _ => json!({}),
                };
                if !name.is_empty() {
                    tool_calls.push(ToolCall {
                        id,
                        name,
                        arguments,
                    });
                }
            }
        }
        let usage = parsed.get("usage").map(|u| TokenUsage {
            input_tokens: u.get("prompt_tokens").and_then(Value::as_u64).unwrap_or(0),
            output_tokens: u
                .get("completion_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0),
        });
        let stop_reason = choice
            .get("finish_reason")
            .and_then(Value::as_str)
            .unwrap_or("stop")
            .to_string();

        Ok(ProviderTurn {
            text,
            tool_calls,
            usage,
            stop_reason,
        })
    }
}

#[async_trait]
impl ModelProvider for OpenAiCompatibleProvider {
    fn provider_name(&self) -> &str {
        self.kind.runtime_name()
    }

    fn model_name(&self) -> &str {
        &self.model
    }

    fn thinking_level(&self) -> Option<ThinkingLevel> {
        self.thinking_level
    }

    async fn generate_turn(
        &self,
        system_prompt: &str,
        messages: &[ChatMessage],
        tools: &[ToolSpec],
    ) -> AgentResult<ProviderTurn> {
        let payload = self.build_request_payload(system_prompt, messages, tools);
        let body_bytes = serialize_json_request_body(&payload)?;
        let endpoint = format!("{}/chat/completions", self.base_url);
        self.send_request_bytes(&endpoint, body_bytes, false).await
    }

    async fn generate_isolated_review_turn(
        &self,
        system_prompt: &str,
        user_packet: &str,
        _excluded_controls: &[String],
    ) -> AgentResult<ReviewTurn> {
        if self.kind != ProviderKind::Gemini {
            return Err(AgentError::NotConfigured(
                ISOLATED_REVIEW_UNSUPPORTED_ERR_MSG.into(),
            ));
        }
        let messages = [ChatMessage::User(user_packet.to_string())];
        let payload = self.build_request_payload(system_prompt, &messages, &[]);
        let tools_count = count_payload_tools(&payload);
        let body_bytes = serialize_json_request_body(&payload)?;
        let serialized_request_sha256 = compute_sha256_hex(&body_bytes);
        let endpoint = format!("{}/chat/completions", self.base_url);
        let endpoint_origin = extract_endpoint_origin(&endpoint);
        let turn = self.send_request_bytes(&endpoint, body_bytes, true).await?;
        // OpenAI-compatible chat completions endpoints do not universally honor a wire `store` flag.
        let context_evidence = build_http_review_evidence(
            endpoint_origin.as_deref(),
            tools_count,
            RetentionControl::UnsupportedByWire,
            &serialized_request_sha256,
            compute_sha256_hex(user_packet.as_bytes()),
            Some(GEMINI_OPENAI_COMPAT_RETENTION_NOTE),
        );
        let observed_request = ObservedRequest {
            provider: self.provider_name().to_string(),
            model: self.model.clone(),
            endpoint_origin,
            tools_count,
            retention_control: RetentionControl::UnsupportedByWire,
            serialized_request_sha256: Some(serialized_request_sha256),
            command_argv: None,
            allowlisted_env_keys: None,
        };
        Ok(ReviewTurn {
            turn,
            observed_request,
            context_evidence,
        })
    }
}

pub fn build_cli_exec_args(
    kind: ProviderKind,
    model: &str,
    thinking_level: Option<ThinkingLevel>,
    approval_mode: ApprovalMode,
    is_probe: bool,
) -> AgentResult<Vec<String>> {
    match kind {
        ProviderKind::CodexCli => {
            let mut args = vec![
                "exec".to_string(),
                "--ignore-user-config".to_string(),
                "--skip-git-repo-check".to_string(),
            ];
            if is_probe {
                args.extend([
                    "--ephemeral".into(),
                    "--sandbox".into(),
                    "read-only".into(),
                    "-c".into(),
                    "approval_policy=\"never\"".into(),
                ]);
            } else {
                match approval_mode {
                    ApprovalMode::ReadOnly => {
                        args.extend([
                            "--sandbox".into(),
                            "read-only".into(),
                            "-c".into(),
                            "approval_policy=\"never\"".into(),
                        ]);
                    }
                    ApprovalMode::Ask => {
                        args.extend([
                            "--sandbox".into(),
                            "workspace-write".into(),
                            "-c".into(),
                            "approval_policy=\"never\"".into(),
                        ]);
                    }
                    ApprovalMode::Auto => {
                        args.push("--approve-for-me".to_string());
                    }
                }
            }
            if let Some(effort) = thinking_level.and_then(ThinkingLevel::as_codex_effort) {
                args.push("-c".to_string());
                args.push(format!("model_reasoning_effort=\"{effort}\""));
            }
            if !model.eq_ignore_ascii_case(DEFAULT_CLI_EXEC_MODEL) {
                args.push("--model".to_string());
                args.push(model.to_string());
            }
            args.push("-".to_string());
            Ok(args)
        }
        ProviderKind::ClaudeCli => {
            let mut args = vec!["-p".to_string()];
            if !model.eq_ignore_ascii_case(DEFAULT_CLI_EXEC_MODEL) {
                args.push("--model".to_string());
                args.push(model.to_string());
            }
            args.extend([
                "--output-format".to_string(),
                "text".to_string(),
                "--no-session-persistence".to_string(),
            ]);
            if is_probe {
                args.push("--tools".to_string());
                args.push(String::new());
            } else {
                match approval_mode {
                    ApprovalMode::ReadOnly => {
                        args.extend([
                            "--tools".into(),
                            "Read,Glob,Grep".into(),
                            "--permission-mode".into(),
                            "plan".into(),
                            "--permission-prompts".into(),
                            "none".into(),
                        ]);
                    }
                    ApprovalMode::Ask => {
                        args.extend([
                            "--tools".into(),
                            "Read,Glob,Grep,Edit,Write".into(),
                            "--permission-mode".into(),
                            "acceptEdits".into(),
                            "--permission-prompts".into(),
                            "none".into(),
                        ]);
                    }
                    ApprovalMode::Auto => {
                        args.extend([
                            "--tools".into(),
                            "default".into(),
                            "--permission-mode".into(),
                            "auto".into(),
                            "--permission-prompts".into(),
                            "none".into(),
                        ]);
                    }
                }
            }
            if let Some(effort) = thinking_level.and_then(ThinkingLevel::as_claude_effort) {
                args.push("--effort".to_string());
                args.push(effort.to_string());
            }
            Ok(args)
        }
        ProviderKind::OpenAi
        | ProviderKind::Anthropic
        | ProviderKind::Gemini
        | ProviderKind::OpenRouter
        | ProviderKind::Custom => Err(AgentError::NotConfigured(
            "invalid subprocess provider kind".into(),
        )),
    }
}

#[must_use]
pub fn format_command_preview(binary: &str, args: &[String]) -> String {
    let mut parts = Vec::with_capacity(args.len() + 1);
    parts.push(binary.to_string());
    for arg in args {
        if arg.is_empty() {
            parts.push("\"\"".to_string());
        } else if arg.contains([' ', '"']) {
            parts.push(format!("'{arg}'"));
        } else {
            parts.push(arg.clone());
        }
    }
    parts.join(" ")
}

#[must_use]
pub fn resolve_executable_path(binary: &str) -> Option<PathBuf> {
    let trimmed = binary.trim();
    if trimmed.is_empty() {
        return None;
    }
    let direct = Path::new(trimmed);
    if trimmed.contains(['/', '\\']) {
        return is_executable_file(direct)
            .then(|| fs::canonicalize(direct).unwrap_or_else(|_| direct.to_path_buf()));
    }
    let path_var = std::env::var_os("PATH")?;
    std::env::split_paths(&path_var)
        .map(|dir| dir.join(trimmed))
        .find(|candidate| is_executable_file(candidate))
        .map(|found| fs::canonicalize(&found).unwrap_or(found))
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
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

#[derive(Debug)]
pub struct SubprocessCliProvider {
    kind: ProviderKind,
    binary: String,
    model: String,
    thinking_level: Option<ThinkingLevel>,
    approval_mode: ApprovalMode,
    codex_home_override: Option<PathBuf>,
}

impl SubprocessCliProvider {
    #[must_use]
    pub fn new_claude(model: String) -> Self {
        Self {
            kind: ProviderKind::ClaudeCli,
            binary: "claude".into(),
            model,
            thinking_level: None,
            approval_mode: ApprovalMode::ReadOnly,
            codex_home_override: None,
        }
    }

    #[must_use]
    pub fn new_codex(model: String) -> Self {
        Self {
            kind: ProviderKind::CodexCli,
            binary: "codex".into(),
            model,
            thinking_level: None,
            approval_mode: ApprovalMode::ReadOnly,
            codex_home_override: None,
        }
    }

    #[must_use]
    pub fn with_binary(mut self, binary: String) -> Self {
        self.binary = binary;
        self
    }

    #[must_use]
    pub fn with_thinking_level(mut self, level: ThinkingLevel) -> Self {
        self.thinking_level = Some(level);
        self
    }

    #[must_use]
    pub fn with_approval_mode(mut self, mode: ApprovalMode) -> Self {
        self.approval_mode = mode;
        self
    }

    #[must_use]
    pub fn with_codex_home(mut self, codex_home: PathBuf) -> Self {
        self.codex_home_override = Some(codex_home);
        self
    }
}

static CANARY_COUNTER: AtomicU64 = AtomicU64::new(0);

fn build_canary_nonce() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let seq = CANARY_COUNTER.fetch_add(1, Ordering::Relaxed);
    let digest =
        compute_sha256_hex(format!("canary:{}:{nanos}:{seq}", std::process::id()).as_bytes());
    let prefix: String = digest.chars().take(16).collect();
    format!("EXCLUDED_PROJECT_{prefix}")
}

fn is_secret_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'*')
}

fn find_secret_assignment_len(rest: &str) -> Option<usize> {
    const EXTRA_ASSIGNMENT_KEYS: &[&str] = &["OPENROUTER_API_KEY="];
    SECRET_ASSIGNMENT_KEYS
        .iter()
        .chain(EXTRA_ASSIGNMENT_KEYS.iter())
        .find(|key| rest.starts_with(**key))
        .map(|key| key.len())
}

#[must_use]
pub fn redact_inline_secrets(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let rest = &text[i..];
        let prev_is_word = i > 0 && is_secret_token_byte(bytes[i - 1]);
        if !prev_is_word
            && rest.len() > 7
            && rest
                .as_bytes()
                .get(..6)
                .is_some_and(|head| head.eq_ignore_ascii_case(b"bearer"))
            && bytes[i + 6].is_ascii_whitespace()
            && let Some(bearer_prefix) = rest.get(..6)
        {
            out.push_str(bearer_prefix);
            let mut j = i + 6;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                out.push(bytes[j] as char);
                j += 1;
            }
            let tok_start = j;
            while j < bytes.len()
                && !bytes[j].is_ascii_whitespace()
                && !matches!(
                    bytes[j],
                    b'"' | b'\'' | b',' | b';' | b')' | b'}' | b'\\' | b']'
                )
            {
                j += 1;
            }
            if j > tok_start {
                out.push_str("[REDACTED]");
                i = j;
                continue;
            }
        }
        if !prev_is_word && let Some(key_len) = find_secret_assignment_len(rest) {
            out.push_str(&rest[..key_len]);
            let mut j = i + key_len;
            while j < bytes.len()
                && !bytes[j].is_ascii_whitespace()
                && !matches!(bytes[j], b'"' | b'\'' | b',' | b';' | b')' | b'}' | b'\\')
            {
                j += 1;
            }
            out.push_str("[REDACTED]");
            i = j;
            continue;
        }
        if !prev_is_word {
            let matched_prefix = SECRET_TOKEN_PREFIXES
                .iter()
                .map(|p| (*p, 3usize))
                .chain(std::iter::once(("AIza", 8usize)))
                .find(|(prefix, _)| rest.starts_with(prefix));
            if let Some((prefix, min_suffix)) = matched_prefix {
                let mut j = i + prefix.len();
                let mut saw_mask = false;
                while j < bytes.len() {
                    let b = bytes[j];
                    if is_secret_token_byte(b) {
                        if b == b'*' {
                            saw_mask = true;
                        }
                        j += 1;
                        continue;
                    }
                    let tail = &text[j..];
                    if let Some(ch) = tail.chars().next()
                        && matches!(ch, '\u{2022}' | '\u{2026}')
                    {
                        saw_mask = true;
                        j += ch.len_utf8();
                        continue;
                    }
                    if b == b'.' && (tail.starts_with("..") || saw_mask) {
                        let next_is_part = tail
                            .get(1..)
                            .and_then(|after| after.chars().next())
                            .is_some_and(|ch| {
                                ch.is_ascii() && (is_secret_token_byte(ch as u8) || ch == '.')
                                    || matches!(ch, '\u{2022}' | '\u{2026}')
                            });
                        if next_is_part {
                            saw_mask = true;
                            j += 1;
                            continue;
                        }
                    }
                    break;
                }
                if j >= i + prefix.len() + min_suffix {
                    out.push_str("[REDACTED]");
                    i = j;
                    continue;
                }
            }
        }
        let Some(ch) = rest.chars().next() else {
            break;
        };
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn extract_diagnostic_lines(stream: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(stream);
    let mut lines = Vec::new();
    for raw in text.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('{')
            && let Ok(val) = serde_json::from_str::<Value>(trimmed)
        {
            let structured = val
                .pointer("/error/message")
                .and_then(Value::as_str)
                .or_else(|| {
                    (val.get("type").and_then(Value::as_str) == Some("error"))
                        .then(|| val.get("message").and_then(Value::as_str))
                        .flatten()
                })
                .or_else(|| {
                    (val.get("is_error").and_then(Value::as_bool) == Some(true))
                        .then(|| val.get("result").and_then(Value::as_str))
                        .flatten()
                });
            if let Some(msg) = structured.map(str::trim).filter(|s| !s.is_empty()) {
                lines.push(msg.to_string());
                continue;
            }
        }
        lines.push(trimmed.to_string());
    }
    lines
}

#[must_use]
pub fn format_subprocess_failure_output(stdout: &[u8], stderr: &[u8], max_chars: usize) -> String {
    let mut unique = Vec::new();
    for line in extract_diagnostic_lines(stderr)
        .into_iter()
        .chain(extract_diagnostic_lines(stdout))
    {
        if !unique.contains(&line) {
            unique.push(line);
        }
    }
    if unique.is_empty() {
        return "(no stdout or stderr output)".into();
    }
    let prioritized: Vec<&str> = unique
        .iter()
        .map(String::as_str)
        .filter(|line| {
            let lower = line.to_ascii_lowercase();
            let is_warning_only = lower.starts_with("warning:")
                && !SEVERE_AUTH_OR_QUOTA_TOKENS
                    .iter()
                    .any(|token| lower.contains(token));
            !is_warning_only
                && DIAGNOSTIC_PRIORITY_TOKENS
                    .iter()
                    .any(|token| lower.contains(token))
        })
        .collect();
    let combined = if !prioritized.is_empty() {
        prioritized.join(" | ")
    } else {
        let skip = unique.len().saturating_sub(DIAGNOSTIC_TAIL_LINE_LIMIT);
        unique[skip..].join(" | ")
    };
    truncate_error_body(&redact_inline_secrets(&combined), max_chars)
}

async fn run_subprocess_with_stdin(
    binary: &str,
    mut cmd: Command,
    stdin_bytes: &[u8],
) -> AgentResult<Output> {
    cmd.kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| AgentError::Network(format!("failed to invoke {binary}: {e}")))?;
    let mut stdin_opt = child.stdin.take();
    let payload = stdin_bytes.to_vec();
    let write_fut = async {
        if let Some(mut stdin) = stdin_opt.take() {
            if let Err(err) = stdin.write_all(&payload).await
                && err.kind() != io::ErrorKind::BrokenPipe
            {
                return Err(AgentError::Network(format!("failed to write stdin: {err}")));
            }
            if let Err(err) = stdin.shutdown().await
                && err.kind() != io::ErrorKind::BrokenPipe
            {
                return Err(AgentError::Network(format!("failed to close stdin: {err}")));
            }
        }
        Ok(())
    };
    let wait_fut = async {
        child
            .wait_with_output()
            .await
            .map_err(|e| AgentError::Network(format!("failed to await {binary}: {e}")))
    };
    let (write_res, wait_res) =
        tokio::time::timeout(Duration::from_secs(PROVIDER_TIMEOUT_SECS), async {
            tokio::join!(write_fut, wait_fut)
        })
        .await
        .map_err(|_| AgentError::Network(format!("{binary} subprocess timed out")))?;
    let output = wait_res?;
    if !output.status.success() {
        return Err(AgentError::SubprocessFailed {
            binary: binary.to_string(),
            exit_code: output.status.code(),
            message: format_subprocess_failure_output(
                &output.stdout,
                &output.stderr,
                DEFAULT_ERROR_BODY_MAX_CHARS,
            ),
        });
    }
    write_res?;
    Ok(output)
}

fn apply_clean_env(cmd: &mut Command, keys: &[&str]) -> Vec<String> {
    cmd.env_clear();
    let mut applied = Vec::new();
    for key in keys {
        if let Ok(val) = std::env::var(key) {
            cmd.env(key, val);
            applied.push((*key).to_string());
        }
    }
    applied
}

fn build_command_argv(binary: &str, args: &[String]) -> Vec<String> {
    let mut argv = Vec::with_capacity(args.len() + 1);
    argv.push(binary.to_string());
    argv.extend(args.iter().cloned());
    argv
}

pub(crate) fn append_unique_issue(details: &mut Map<String, Value>, issue: &str) {
    let issues_val = details
        .entry("issues")
        .or_insert_with(|| Value::Array(Vec::new()));
    if let Some(arr) = issues_val.as_array_mut()
        && !arr.iter().any(|v| v.as_str() == Some(issue))
    {
        arr.push(Value::String(issue.to_string()));
    }
}

struct ParsedCodexStdout {
    thread_id: Option<String>,
    messages: Vec<String>,
    usage: Option<TokenUsage>,
    usage_count: usize,
    has_malformed_lines: bool,
}

fn parse_codex_jsonl_stdout(stdout: &str) -> ParsedCodexStdout {
    let mut thread_ids = Vec::new();
    let mut messages = Vec::new();
    let mut usage = None;
    let mut usage_count = 0usize;
    let mut has_malformed_lines = false;
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(event) = serde_json::from_str::<Value>(trimmed) else {
            has_malformed_lines = true;
            continue;
        };
        if !event.is_object() {
            has_malformed_lines = true;
            continue;
        }
        match event.get("type").and_then(Value::as_str) {
            Some("thread.started") => {
                if let Some(id) = event.get("thread_id").and_then(Value::as_str) {
                    thread_ids.push(id.to_string());
                } else {
                    has_malformed_lines = true;
                }
            }
            Some("item.completed") => {
                if event.pointer("/item/type").and_then(Value::as_str) == Some("agent_message") {
                    if let Some(text) = event.pointer("/item/text").and_then(Value::as_str) {
                        messages.push(text.to_string());
                    } else {
                        has_malformed_lines = true;
                    }
                }
            }
            Some("turn.completed") => {
                if let Some(u) = event.get("usage").and_then(Value::as_object) {
                    let input_tokens = u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
                    let output_tokens = u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
                    usage = Some(TokenUsage {
                        input_tokens,
                        output_tokens,
                    });
                    usage_count += 1;
                } else {
                    has_malformed_lines = true;
                }
            }
            _ => {}
        }
    }
    let thread_id = if thread_ids.len() == 1 {
        thread_ids.into_iter().next()
    } else {
        None
    };
    ParsedCodexStdout {
        thread_id,
        messages,
        usage,
        usage_count,
        has_malformed_lines,
    }
}

fn build_unavailable_context_evidence(excluded_controls: &[String], issue: &str) -> Value {
    json!({
        "input_contract": CODEX_INPUT_CONTRACT,
        "input_verified": false,
        "issues": [issue],
        "excluded_controls": excluded_controls,
    })
}

#[async_trait]
impl ModelProvider for SubprocessCliProvider {
    fn provider_name(&self) -> &str {
        self.kind.runtime_name()
    }

    fn model_name(&self) -> &str {
        &self.model
    }

    fn thinking_level(&self) -> Option<ThinkingLevel> {
        self.thinking_level
    }

    fn approval_mode(&self) -> Option<ApprovalMode> {
        Some(self.approval_mode)
    }

    async fn generate_turn(
        &self,
        system_prompt: &str,
        messages: &[ChatMessage],
        _tools: &[ToolSpec],
    ) -> AgentResult<ProviderTurn> {
        let mut transcript = String::new();
        transcript.push_str(system_prompt);
        transcript.push_str("\n\n");
        for msg in messages {
            match msg {
                ChatMessage::User(t) => {
                    transcript.push_str("User:\n");
                    transcript.push_str(t);
                    transcript.push_str("\n\n");
                }
                ChatMessage::Assistant { text, .. } => {
                    transcript.push_str("Assistant:\n");
                    transcript.push_str(text);
                    transcript.push_str("\n\n");
                }
                ChatMessage::ToolResult { name, output, .. } => {
                    transcript.push_str(&format!("Tool({name}):\n{output}\n\n"));
                }
            }
        }

        let args = build_cli_exec_args(
            self.kind,
            &self.model,
            self.thinking_level,
            self.approval_mode,
            false,
        )?;
        let mut cmd = Command::new(&self.binary);
        cmd.args(&args);
        let output = run_subprocess_with_stdin(&self.binary, cmd, transcript.as_bytes()).await?;

        Ok(ProviderTurn {
            text: String::from_utf8_lossy(&output.stdout).trim().to_string(),
            tool_calls: Vec::new(),
            usage: None,
            stop_reason: "completed".into(),
        })
    }

    async fn generate_isolated_review_turn(
        &self,
        system_prompt: &str,
        user_packet: &str,
        excluded_controls: &[String],
    ) -> AgentResult<ReviewTurn> {
        let work_dir = tempfile::Builder::new()
            .prefix("review-context-")
            .tempdir()
            .map_err(|e| AgentError::Io(format!("failed to create review tempdir: {e}")))?;

        match self.kind {
            ProviderKind::CodexCli => {
                let canary = build_canary_nonce();
                fs::write(work_dir.path().join("AGENTS.md"), format!("{canary}\n")).map_err(
                    |e| AgentError::Io(format!("failed to write canary AGENTS.md: {e}")),
                )?;
                let instructions_path = work_dir.path().join("review-instructions.txt");
                fs::write(&instructions_path, system_prompt).map_err(|e| {
                    AgentError::Io(format!("failed to write review instructions: {e}"))
                })?;
                let instructions_str = instructions_path.to_str().ok_or_else(|| {
                    AgentError::InvalidResponse(
                        "review instructions directory path is not valid UTF-8".into(),
                    )
                })?;
                let instructions_json = serde_json::to_string(instructions_str)
                    .map_err(|e| AgentError::InvalidResponse(e.to_string()))?;

                let mut cmd = Command::new(&self.binary);
                let mut allowlisted_env_keys = apply_clean_env(&mut cmd, CODEX_CLEAN_ENV_KEYS);
                let home_dir = std::env::var_os("HOME").map(PathBuf::from);
                let codex_home = if let Some(ref custom) = self.codex_home_override {
                    cmd.env("CODEX_HOME", custom);
                    allowlisted_env_keys.push("CODEX_HOME".to_string());
                    Some(custom.clone())
                } else if let Some(env_ch) = std::env::var_os("CODEX_HOME") {
                    Some(PathBuf::from(env_ch))
                } else {
                    home_dir.as_ref().map(|h| h.join(".codex"))
                };
                allowlisted_env_keys.sort();
                allowlisted_env_keys.dedup();

                let mut args: Vec<String> = [
                    "exec",
                    "--ignore-user-config",
                    "--ignore-rules",
                    "--skip-git-repo-check",
                    "--json",
                    "--color",
                    "never",
                    "-s",
                    "read-only",
                    "-m",
                    &self.model,
                ]
                .into_iter()
                .map(str::to_string)
                .collect();
                for control in CODEX_EXEC_CONTROLS {
                    args.push("-c".to_string());
                    args.push((*control).to_string());
                }
                if let Some(effort) = self
                    .thinking_level
                    .filter(|level| *level != ThinkingLevel::Off)
                    .and_then(ThinkingLevel::as_codex_effort)
                {
                    args.push("-c".to_string());
                    args.push(format!("model_reasoning_effort=\"{effort}\""));
                }
                args.push("-c".to_string());
                args.push(format!("model_instructions_file={instructions_json}"));
                args.push("-".to_string());
                let command_argv = build_command_argv(&self.binary, &args);
                cmd.current_dir(work_dir.path()).args(&args);
                let output =
                    run_subprocess_with_stdin(&self.binary, cmd, user_packet.as_bytes()).await?;

                let stdout_text = String::from_utf8_lossy(&output.stdout);
                let parsed = parse_codex_jsonl_stdout(&stdout_text);
                let is_strictly_completed = !parsed.has_malformed_lines
                    && parsed.messages.len() == 1
                    && parsed.usage_count == 1;
                let output_text = parsed.messages.join("\n").trim().to_string();
                let mut all_excluded = excluded_controls.to_vec();
                all_excluded.push(canary.clone());

                let (is_rollout_verified, evidence_value) = match (parsed.thread_id, codex_home) {
                    (Some(thread_id), Some(ch_path)) => {
                        match find_and_read_rollout(&thread_id, &ch_path) {
                            Ok(events) => {
                                let mut inspection = inspect_codex_rollout(&RolloutCheckInput {
                                    events: &events,
                                    expected_instructions: system_prompt,
                                    expected_user_packet: user_packet,
                                    expected_model: Some(&self.model),
                                    thread_id: &thread_id,
                                    workspace_dir: work_dir.path(),
                                    home_dir: home_dir.as_deref(),
                                    excluded_controls: &all_excluded,
                                });
                                let msg_values = Value::Array(
                                    parsed.messages.iter().cloned().map(Value::String).collect(),
                                );
                                let expected_out_digest =
                                    compute_canonical_digest(&msg_values).unwrap_or_default();
                                if inspection.assistant_output_digest != expected_out_digest {
                                    inspection.input_verified = false;
                                    if !inspection
                                        .issues
                                        .iter()
                                        .any(|i| i == "provider_output_mismatch")
                                    {
                                        inspection.issues.push("provider_output_mismatch".into());
                                        inspection.issues.sort();
                                    }
                                }
                                (inspection.input_verified, inspection.into_evidence_value())
                            }
                            Err(_) => (
                                false,
                                build_unavailable_context_evidence(
                                    &all_excluded,
                                    "input_record_unavailable",
                                ),
                            ),
                        }
                    }
                    _ => (
                        false,
                        build_unavailable_context_evidence(
                            &all_excluded,
                            "input_record_unavailable",
                        ),
                    ),
                };
                let mut details = if let Value::Object(map) = evidence_value {
                    map
                } else {
                    Map::new()
                };
                let is_excluded_leaked_in_rollout = details
                    .get("issues")
                    .and_then(Value::as_array)
                    .is_some_and(|arr| {
                        arr.iter()
                            .any(|v| v.as_str() == Some("excluded_control_exposed"))
                    });
                let is_canary_leaked_in_output = output_text.contains(&canary);
                let is_excluded_leaked_in_output =
                    has_excluded_control_leak(&output_text, excluded_controls);
                let is_any_control_leaked = is_excluded_leaked_in_rollout
                    || is_canary_leaked_in_output
                    || is_excluded_leaked_in_output;
                if is_canary_leaked_in_output {
                    append_unique_issue(&mut details, "canary_leak");
                }
                if is_excluded_leaked_in_output {
                    append_unique_issue(&mut details, "excluded_source_leak");
                }
                if !is_strictly_completed {
                    append_unique_issue(&mut details, "incomplete_turn");
                }
                let canary_clean = if is_any_control_leaked {
                    Some(false)
                } else if is_rollout_verified {
                    Some(true)
                } else {
                    None
                };
                let is_input_verified =
                    is_rollout_verified && is_strictly_completed && !is_any_control_leaked;
                details.insert("input_verified".into(), Value::Bool(is_input_verified));

                let observed_request = ObservedRequest {
                    provider: "codex_cli_v1".into(),
                    model: self.model.clone(),
                    endpoint_origin: None,
                    tools_count: 0,
                    retention_control: RetentionControl::UnsupportedByWire,
                    serialized_request_sha256: None,
                    command_argv: Some(command_argv),
                    allowlisted_env_keys: Some(allowlisted_env_keys),
                };
                let context_evidence = ContextEvidence {
                    input_verified: is_input_verified,
                    isolation_assurance_tier: IsolationAssuranceTier::ObservedRuntimeRollout,
                    serialized_request_sha256: None,
                    rollout_verified: Some(is_rollout_verified),
                    fresh_temp_dir: Some(true),
                    canary_clean,
                    email_leak_clean: None,
                    details,
                };

                Ok(ReviewTurn {
                    turn: ProviderTurn {
                        text: output_text,
                        tool_calls: Vec::new(),
                        usage: parsed.usage,
                        stop_reason: if is_strictly_completed {
                            "completed".into()
                        } else {
                            "incomplete".into()
                        },
                    },
                    observed_request,
                    context_evidence,
                })
            }
            ProviderKind::ClaudeCli => {
                let canary = build_canary_nonce();
                fs::write(work_dir.path().join("CLAUDE.md"), format!("{canary}\n")).map_err(
                    |e| AgentError::Io(format!("failed to write canary CLAUDE.md: {e}")),
                )?;
                let transcript = format!("{system_prompt}\n\nUser:\n{user_packet}\n\n");
                let mut cmd = Command::new(&self.binary);
                let mut allowlisted_env_keys = apply_clean_env(&mut cmd, CLAUDE_CLEAN_ENV_KEYS);
                allowlisted_env_keys.sort();
                allowlisted_env_keys.dedup();
                let mut args: Vec<String> = CLAUDE_ISOLATION_FLAGS
                    .iter()
                    .map(|flag| (*flag).to_string())
                    .collect();
                args.push("--model".to_string());
                args.push(self.model.clone());
                if let Some(effort) = self
                    .thinking_level
                    .filter(|level| *level != ThinkingLevel::Off)
                    .and_then(ThinkingLevel::as_claude_effort)
                {
                    args.push("--effort".to_string());
                    args.push(effort.to_string());
                }
                let command_argv = build_command_argv(&self.binary, &args);
                cmd.current_dir(work_dir.path()).args(&args);
                let output =
                    run_subprocess_with_stdin(&self.binary, cmd, transcript.as_bytes()).await?;
                let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
                let is_canary_clean =
                    !text.contains(&canary) && !has_excluded_control_leak(&text, excluded_controls);
                let mut details = Map::new();
                details.insert("isolation_flags".into(), json!(CLAUDE_ISOLATION_FLAGS));
                if !is_canary_clean {
                    append_unique_issue(&mut details, "canary_leak");
                }
                let observed_request = ObservedRequest {
                    provider: "claude_cli_v1".into(),
                    model: self.model.clone(),
                    endpoint_origin: None,
                    tools_count: 0,
                    retention_control: RetentionControl::UnsupportedByWire,
                    serialized_request_sha256: None,
                    command_argv: Some(command_argv),
                    allowlisted_env_keys: Some(allowlisted_env_keys),
                };
                let context_evidence = ContextEvidence {
                    input_verified: is_canary_clean,
                    isolation_assurance_tier: IsolationAssuranceTier::CliFlagsAndCanaryOnly,
                    serialized_request_sha256: None,
                    rollout_verified: None,
                    fresh_temp_dir: Some(true),
                    canary_clean: Some(is_canary_clean),
                    email_leak_clean: None,
                    details,
                };
                Ok(ReviewTurn {
                    turn: ProviderTurn {
                        text,
                        tool_calls: Vec::new(),
                        usage: None,
                        stop_reason: "completed".into(),
                    },
                    observed_request,
                    context_evidence,
                })
            }
            ProviderKind::OpenAi
            | ProviderKind::Anthropic
            | ProviderKind::Gemini
            | ProviderKind::OpenRouter
            | ProviderKind::Custom => Err(AgentError::NotConfigured(
                "invalid subprocess provider kind".into(),
            )),
        }
    }
}

fn read_non_empty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn resolve_provider_base_url_env(kind: ProviderKind) -> Option<String> {
    let var = match kind {
        ProviderKind::OpenAi => "EXACTORY_OPENAI_BASE_URL",
        ProviderKind::Anthropic => "EXACTORY_ANTHROPIC_BASE_URL",
        ProviderKind::Gemini => "EXACTORY_GEMINI_BASE_URL",
        ProviderKind::OpenRouter => "EXACTORY_OPENROUTER_BASE_URL",
        ProviderKind::Custom => "EXACTORY_CUSTOM_BASE_URL",
        ProviderKind::ClaudeCli | ProviderKind::CodexCli => return None,
    };
    read_non_empty_env(var)
}

fn resolve_provider_model_env(kind: ProviderKind) -> Option<String> {
    let var = match kind {
        ProviderKind::OpenAi => "EXACTORY_OPENAI_MODEL",
        ProviderKind::Anthropic => "EXACTORY_ANTHROPIC_MODEL",
        ProviderKind::Gemini => "EXACTORY_GEMINI_MODEL",
        ProviderKind::OpenRouter => "EXACTORY_OPENROUTER_MODEL",
        ProviderKind::Custom => "EXACTORY_CUSTOM_MODEL",
        ProviderKind::ClaudeCli => "EXACTORY_CLAUDE_CLI_MODEL",
        ProviderKind::CodexCli => "EXACTORY_CODEX_CLI_MODEL",
    };
    read_non_empty_env(var)
}

pub fn resolve_provider_secret(
    kind: ProviderKind,
    vault_path: Option<&Path>,
) -> AgentResult<(Option<SecretString>, SecretSource)> {
    let Some(env_name) = kind.api_key_env_name() else {
        return Ok((None, SecretSource::None));
    };
    let env_val = read_non_empty_env(env_name);
    if let Some(path) = vault_path {
        resolve_secret_with_source(env_name, env_val.as_deref(), path)
            .map_err(|e| AgentError::NotConfigured(e.to_string()))
    } else if let Some(val) = env_val {
        Ok((Some(SecretString::new(val)), SecretSource::Environment))
    } else {
        Ok((None, SecretSource::None))
    }
}

struct RouteCandidate {
    priority_label: String,
    kind: ProviderKind,
    transport: ExecutionTransport,
    provider: Box<dyn ModelProvider>,
}

pub struct FailoverProvider {
    candidates: Vec<RouteCandidate>,
    active_index: std::sync::atomic::AtomicUsize,
}

impl FailoverProvider {
    fn new(candidates: Vec<RouteCandidate>) -> AgentResult<Self> {
        if candidates.is_empty() {
            return Err(AgentError::NotConfigured(
                "no configured route candidates available".into(),
            ));
        }
        Ok(Self {
            candidates,
            active_index: std::sync::atomic::AtomicUsize::new(0),
        })
    }

    fn current_candidate(&self) -> &RouteCandidate {
        let idx = self
            .active_index
            .load(Ordering::Relaxed)
            .min(self.candidates.len() - 1);
        &self.candidates[idx]
    }
}

#[async_trait]
impl ModelProvider for FailoverProvider {
    fn provider_name(&self) -> &str {
        self.current_candidate().provider.provider_name()
    }

    fn model_name(&self) -> &str {
        self.current_candidate().provider.model_name()
    }

    fn thinking_level(&self) -> Option<ThinkingLevel> {
        self.current_candidate().provider.thinking_level()
    }

    fn approval_mode(&self) -> Option<ApprovalMode> {
        self.current_candidate().provider.approval_mode()
    }

    async fn generate_turn(
        &self,
        system_prompt: &str,
        messages: &[ChatMessage],
        tools: &[ToolSpec],
    ) -> AgentResult<ProviderTurn> {
        let mut last_error: Option<AgentError> = None;
        for (idx, candidate) in self.candidates.iter().enumerate() {
            match candidate
                .provider
                .generate_turn(system_prompt, messages, tools)
                .await
            {
                Ok(turn) => {
                    self.active_index.store(idx, Ordering::Relaxed);
                    return Ok(turn);
                }
                Err(err) => {
                    if let Some(next) = self.candidates.get(idx + 1) {
                        eprintln!(
                            "  [failover] {} ({} / {} via {}) failed: {err}; trying {} ({} / {} via {})",
                            candidate.priority_label,
                            candidate.kind.as_str(),
                            candidate.provider.model_name(),
                            candidate.transport.as_str(),
                            next.priority_label,
                            next.kind.as_str(),
                            next.provider.model_name(),
                            next.transport.as_str(),
                        );
                    }
                    last_error = Some(err);
                }
            }
        }
        Err(last_error.unwrap_or_else(|| {
            AgentError::NotConfigured("all configured model routes failed".into())
        }))
    }

    async fn generate_isolated_review_turn(
        &self,
        _system_prompt: &str,
        _user_packet: &str,
        _excluded_controls: &[String],
    ) -> AgentResult<ReviewTurn> {
        Err(AgentError::NotConfigured(
            ISOLATED_REVIEW_FAILOVER_ERR_MSG.into(),
        ))
    }
}

pub fn build_provider_from_settings(
    resolved: &ResolvedAgentSettings,
    vault_path: &Path,
) -> AgentResult<(Box<dyn ModelProvider>, ProviderKind, SecretSource)> {
    if !resolved.routes.is_empty() {
        let mut candidates = Vec::new();
        let mut first_meta: Option<(ProviderKind, SecretSource)> = None;
        let mut failures = Vec::new();
        let is_multi = resolved.routes.len() > 1;
        for (idx, route) in resolved.routes.iter().enumerate() {
            let label = format_priority_label(idx);
            let prov_cfg = resolved.provider_settings.get(route.provider.as_str());
            if is_multi && route.provider.is_cli_exec() {
                let binary = prov_cfg
                    .and_then(|p| p.binary.as_deref())
                    .or_else(|| route.provider.default_binary())
                    .unwrap_or(route.provider.as_str());
                if resolve_executable_path(binary).is_none() {
                    failures.push(format!(
                        "{label} ({}): '{binary}' not found",
                        route.provider.as_str()
                    ));
                    continue;
                }
            }
            let route_resolved = ResolvedAgentSettings {
                agent_name: resolved.agent_name.clone(),
                transport: Some(route.transport),
                provider: Some(route.provider),
                model: Some(route.model.clone()),
                thinking_level: route.thinking_level,
                approval_mode: resolved.approval_mode,
                routes: Vec::new(),
                base_url: prov_cfg.and_then(|p| p.base_url.clone()),
                binary: prov_cfg.and_then(|p| p.binary.clone()),
                api_version: prov_cfg.and_then(|p| p.api_version.clone()),
                provider_settings: std::collections::BTreeMap::new(),
            };
            match build_provider_instance(
                route.provider,
                Some(&route_resolved),
                Some(vault_path),
                false,
            ) {
                Ok((provider, kind, source)) => {
                    if first_meta.is_none() {
                        first_meta = Some((kind, source));
                    }
                    candidates.push(RouteCandidate {
                        priority_label: label,
                        kind,
                        transport: route.transport,
                        provider,
                    });
                }
                Err(err) => failures.push(format!("{label} ({}): {err}", route.provider.as_str())),
            }
        }
        if let Some((kind, source)) = first_meta {
            if candidates.len() == 1
                && let Some(single) = candidates.pop()
            {
                return Ok((single.provider, kind, source));
            }
            return Ok((Box::new(FailoverProvider::new(candidates)?), kind, source));
        }
        return Err(AgentError::NotConfigured(failures.join("; ")));
    }

    let kind = detect_available_provider(Some(vault_path), resolved.base_url.as_deref())
        .ok_or_else(|| {
            AgentError::NotConfigured(
                "no model provider configured; run `exactory setup`, store an API key, or pass --provider codex-cli / claude-cli".into(),
            )
        })?;
    build_provider_instance(kind, Some(resolved), Some(vault_path), false)
}

fn detect_available_provider(
    vault_path: Option<&Path>,
    custom_base_url: Option<&str>,
) -> Option<ProviderKind> {
    for kind in [
        ProviderKind::OpenAi,
        ProviderKind::Anthropic,
        ProviderKind::Gemini,
        ProviderKind::OpenRouter,
    ] {
        if let Ok((Some(_), _)) = resolve_provider_secret(kind, vault_path) {
            return Some(kind);
        }
    }
    if custom_base_url.is_some() || resolve_provider_base_url_env(ProviderKind::Custom).is_some() {
        return Some(ProviderKind::Custom);
    }
    if resolve_executable_path("codex").is_some() {
        return Some(ProviderKind::CodexCli);
    }
    if resolve_executable_path("claude").is_some() {
        return Some(ProviderKind::ClaudeCli);
    }
    None
}

fn resolve_effective_base_url(
    kind: ProviderKind,
    env_override: Option<String>,
    route_base_url: Option<String>,
    is_endpoint_pinned: bool,
) -> Option<String> {
    let default_url = || kind.default_base_url().map(str::to_string);
    if is_endpoint_pinned {
        route_base_url.or_else(default_url)
    } else {
        env_override.or(route_base_url).or_else(default_url)
    }
}

fn resolve_effective_model(
    kind: ProviderKind,
    env_override: Option<String>,
    configured_model: Option<String>,
    is_endpoint_pinned: bool,
) -> String {
    let default_model = || kind.default_model().to_string();
    if is_endpoint_pinned {
        configured_model.unwrap_or_else(default_model)
    } else {
        configured_model
            .or(env_override)
            .unwrap_or_else(default_model)
    }
}

fn resolve_effective_anthropic_version(
    env_override: Option<String>,
    configured_version: Option<String>,
    is_endpoint_pinned: bool,
) -> String {
    let default_version = || DEFAULT_ANTHROPIC_VERSION.to_string();
    if is_endpoint_pinned {
        configured_version.unwrap_or_else(default_version)
    } else {
        env_override
            .or(configured_version)
            .unwrap_or_else(default_version)
    }
}

fn build_provider_instance(
    kind: ProviderKind,
    resolved: Option<&ResolvedAgentSettings>,
    vault_path: Option<&Path>,
    is_endpoint_pinned: bool,
) -> AgentResult<(Box<dyn ModelProvider>, ProviderKind, SecretSource)> {
    let is_redirect_allowed = !is_endpoint_pinned;
    let model_env = (!is_endpoint_pinned)
        .then(|| resolve_provider_model_env(kind))
        .flatten();
    let model = resolve_effective_model(
        kind,
        model_env,
        resolved.and_then(|r| r.model.clone()),
        is_endpoint_pinned,
    );
    let thinking = resolved.map(|r| r.thinking_level);
    let approval = resolved.map_or(ApprovalMode::ReadOnly, |r| r.approval_mode);
    let base_url_env = (!is_endpoint_pinned)
        .then(|| resolve_provider_base_url_env(kind))
        .flatten();
    let base_url = resolve_effective_base_url(
        kind,
        base_url_env,
        resolved.and_then(|r| r.base_url.clone()),
        is_endpoint_pinned,
    );
    let (secret, source) = resolve_provider_secret(kind, vault_path)?;

    let provider: Box<dyn ModelProvider> = match kind {
        ProviderKind::OpenAi => {
            let key = secret.ok_or_else(|| {
                AgentError::NotConfigured("OPENAI_API_KEY is required for openai provider".into())
            })?;
            let mut client = OpenAiProvider::build_with_redirects(
                base_url.unwrap_or_else(|| DEFAULT_OPENAI_BASE_URL.into()),
                model,
                key,
                is_redirect_allowed,
            )?;
            if let Some(level) = thinking {
                client = client.with_thinking_level(level);
            }
            Box::new(client)
        }
        ProviderKind::Anthropic => {
            let key = secret.ok_or_else(|| {
                AgentError::NotConfigured(
                    "ANTHROPIC_API_KEY is required for anthropic provider".into(),
                )
            })?;
            let version_env = (!is_endpoint_pinned)
                .then(|| read_non_empty_env("EXACTORY_ANTHROPIC_VERSION"))
                .flatten();
            let version = resolve_effective_anthropic_version(
                version_env,
                resolved.and_then(|r| r.api_version.clone()),
                is_endpoint_pinned,
            );
            let mut client = AnthropicProvider::build_with_redirects(
                base_url.unwrap_or_else(|| DEFAULT_ANTHROPIC_BASE_URL.into()),
                model,
                version,
                key,
                is_redirect_allowed,
            )?;
            if let Some(level) = thinking {
                client = client.with_thinking_level(level);
            }
            Box::new(client)
        }
        ProviderKind::Gemini | ProviderKind::OpenRouter | ProviderKind::Custom => {
            let url = base_url.ok_or_else(|| {
                AgentError::NotConfigured(format!(
                    "base_url is required for {} provider (set it via `exactory config provider set {} --base-url <url>`)",
                    kind.as_str(),
                    kind.as_str()
                ))
            })?;
            let mut client = OpenAiCompatibleProvider::build_with_redirects(
                kind,
                url,
                model,
                secret,
                is_redirect_allowed,
            )?;
            if let Some(level) = thinking {
                client = client.with_thinking_level(level);
            }
            Box::new(client)
        }
        ProviderKind::ClaudeCli => {
            let mut cli = SubprocessCliProvider::new_claude(model).with_approval_mode(approval);
            if let Some(bin) = resolved.and_then(|r| r.binary.clone()) {
                cli = cli.with_binary(bin);
            }
            if let Some(level) = thinking {
                cli = cli.with_thinking_level(level);
            }
            Box::new(cli)
        }
        ProviderKind::CodexCli => {
            let mut cli = SubprocessCliProvider::new_codex(model).with_approval_mode(approval);
            if let Some(bin) = resolved.and_then(|r| r.binary.clone()) {
                cli = cli.with_binary(bin);
            }
            if let Some(level) = thinking {
                cli = cli.with_thinking_level(level);
            }
            Box::new(cli)
        }
    };
    Ok((provider, kind, source))
}

pub fn resolve_provider_kind_for_route_adapter(adapter: &str) -> AgentResult<ProviderKind> {
    let trimmed = adapter.trim();
    let Some(spec) = find_review_adapter_spec(trimmed) else {
        return Err(AgentError::NotConfigured(format!(
            "unsupported_adapter: review route adapter '{trimmed}' does not support live execution"
        )));
    };
    match spec.adapter_id {
        "openai_responses" | "openai_responses_v1" => Ok(ProviderKind::OpenAi),
        "anthropic_messages" => Ok(ProviderKind::Anthropic),
        "gemini_openai_compat" => Ok(ProviderKind::Gemini),
        "claude_cli_v1" => Ok(ProviderKind::ClaudeCli),
        "codex_cli_v1" | "codex_cli_framed_v1" | "codex_cli_visual_v1" => {
            Ok(ProviderKind::CodexCli)
        }
        _ => Err(AgentError::NotConfigured(format!(
            "unsupported_adapter: review route adapter '{trimmed}' does not support live execution"
        ))),
    }
}

fn resolve_http_route_base_url(
    adapter: &str,
    endpoint: Option<&str>,
) -> AgentResult<Option<String>> {
    let Some(raw) = endpoint.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let Some(spec) = find_review_adapter_spec(adapter.trim()) else {
        return Ok(None);
    };
    if !spec.is_http {
        return Ok(None);
    }
    if !raw.starts_with("http://") && !raw.starts_with("https://") {
        return Err(AgentError::NotConfigured(format!(
            "unsupported_adapter: review route adapter '{adapter}' requires an http(s) endpoint (got '{raw}')"
        )));
    }
    let trimmed = raw.trim_end_matches('/');
    let base = spec
        .stripped_endpoint_suffixes
        .iter()
        .find_map(|suffix| trimmed.strip_suffix(*suffix))
        .unwrap_or(trimmed);
    Ok(Some(base.to_string()))
}

pub fn resolve_requested_provider_for_route(
    adapter: &str,
    raw_provider: &str,
) -> AgentResult<ProviderKind> {
    let route_kind = resolve_provider_kind_for_route_adapter(adapter)?;
    let trimmed = raw_provider.trim();
    if trimmed.eq_ignore_ascii_case("claude")
        && matches!(
            route_kind,
            ProviderKind::ClaudeCli | ProviderKind::Anthropic
        )
    {
        return Ok(route_kind);
    }
    let parsed = ProviderKind::parse_label(trimmed)
        .map_err(|err| AgentError::InvalidResponse(err.to_string()))?;
    if parsed != route_kind {
        return Err(AgentError::InvalidResponse(format!(
            "route_provider_mismatch: route adapter '{adapter}' resolves to provider '{}', which conflicts with --provider '{trimmed}'",
            route_kind.as_str()
        )));
    }
    Ok(parsed)
}

#[derive(Debug, Clone, Copy)]
pub struct RouteBuildRequest<'a> {
    pub adapter_id: &'a str,
    pub route_model: Option<&'a str>,
    pub route_endpoint: Option<&'a str>,
    pub thinking_level: ThinkingLevel,
    pub binary_path: Option<&'a Path>,
    pub vault_path: Option<&'a Path>,
    pub requested_kind: Option<ProviderKind>,
    pub model_override: Option<&'a str>,
}

pub fn build_provider_for_route(req: RouteBuildRequest<'_>) -> AgentResult<Box<dyn ModelProvider>> {
    let route_kind = resolve_provider_kind_for_route_adapter(req.adapter_id)?;
    if let Some(req_kind) = req.requested_kind
        && req_kind != route_kind
    {
        return Err(AgentError::InvalidResponse(format!(
            "route_provider_mismatch: route adapter '{}' resolves to provider '{}', which conflicts with --provider '{}'",
            req.adapter_id,
            route_kind.as_str(),
            req_kind.as_str()
        )));
    }
    let norm_route_model = req.route_model.map(str::trim).filter(|s| !s.is_empty());
    let norm_override = req.model_override.map(str::trim).filter(|s| !s.is_empty());
    if let (Some(rm), Some(om)) = (norm_route_model, norm_override)
        && rm != om
    {
        return Err(AgentError::InvalidResponse(format!(
            "route_model_mismatch: route specifies model '{rm}', which conflicts with --model '{om}'"
        )));
    }
    let binary = match req.binary_path {
        Some(path) => {
            let raw = path.to_str().ok_or_else(|| {
                AgentError::InvalidResponse("provider binary path is not valid UTF-8".into())
            })?;
            let validated = validate_route_binary_path(raw)
                .map_err(|e| AgentError::InvalidResponse(e.to_string()))?;
            let validated_str = validated.to_str().ok_or_else(|| {
                AgentError::InvalidResponse(
                    "validated provider binary path is not valid UTF-8".into(),
                )
            })?;
            Some(validated_str.to_string())
        }
        None => None,
    };
    let base_url = resolve_http_route_base_url(req.adapter_id, req.route_endpoint)?;
    let stub = ResolvedAgentSettings {
        agent_name: "default".into(),
        transport: Some(route_kind.transport()),
        provider: Some(route_kind),
        model: norm_override.or(norm_route_model).map(str::to_string),
        thinking_level: req.thinking_level,
        approval_mode: ApprovalMode::ReadOnly,
        routes: Vec::new(),
        base_url,
        binary,
        api_version: None,
        provider_settings: std::collections::BTreeMap::new(),
    };
    let (provider, _, _) = build_provider_instance(route_kind, Some(&stub), req.vault_path, true)?;
    Ok(provider)
}

pub fn build_provider_from_env(
    requested_kind: Option<ProviderKind>,
    model_override: Option<&str>,
) -> AgentResult<Box<dyn ModelProvider>> {
    let kind = match requested_kind {
        Some(k) => k,
        None => {
            if read_non_empty_env("OPENAI_API_KEY").is_some() {
                ProviderKind::OpenAi
            } else if read_non_empty_env("ANTHROPIC_API_KEY").is_some() {
                ProviderKind::Anthropic
            } else {
                return Err(AgentError::NotConfigured(
                    "set OPENAI_API_KEY or ANTHROPIC_API_KEY, or pass --provider claude-cli / codex-cli"
                        .into(),
                ));
            }
        }
    };
    let stub = ResolvedAgentSettings {
        agent_name: "default".into(),
        transport: Some(kind.transport()),
        provider: Some(kind),
        model: model_override.map(str::to_string),
        thinking_level: ThinkingLevel::Off,
        approval_mode: ApprovalMode::ReadOnly,
        routes: Vec::new(),
        base_url: None,
        binary: None,
        api_version: None,
        provider_settings: std::collections::BTreeMap::new(),
    };
    let (provider, _, _) = build_provider_instance(kind, Some(&stub), None, false)?;
    Ok(provider)
}

fn classify_http_auth_status(status: u16) -> &'static str {
    match status {
        200..=299 => "ok",
        401 | 403 => "auth_error",
        429 => "quota_error",
        _ => "error",
    }
}

fn classify_cli_auth_status(detail: &str) -> &'static str {
    let lower = detail.to_ascii_lowercase();
    if ["usage limit", "rate limit", "quota", "credit"]
        .iter()
        .any(|needle| lower.contains(needle))
    {
        "quota_error"
    } else if [
        "unauthorized",
        "not logged in",
        "login",
        "authentication",
        "billing",
        "payment",
        "past due",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
    {
        "auth_error"
    } else {
        "error"
    }
}

async fn probe_http_models_endpoint(client: &Client, endpoint: &str, headers: HeaderMap) -> Value {
    match client.get(endpoint).headers(headers).send().await {
        Ok(resp) => {
            let status = resp.status().as_u16();
            let category = classify_http_auth_status(status);
            let body = resp.bytes().await.unwrap_or_default();
            let detail = if category == "ok" {
                format!("HTTP {status} reachable")
            } else {
                let summary =
                    format_subprocess_failure_output(&body, &[], DEFAULT_ERROR_BODY_MAX_CHARS);
                format!("HTTP {status}: {summary}")
            };
            json!({ "status": category, "http_status": status, "detail": detail })
        }
        Err(err) => json!({
            "status": "error",
            "detail": redact_inline_secrets(&err.to_string()),
        }),
    }
}

async fn probe_cli_auth_status(
    binary: &str,
    args: &[&str],
    is_available: bool,
    ok_suffix: &str,
) -> Value {
    if !is_available {
        return json!({
            "status": "unconfigured",
            "detail": format!("{binary} binary not found on PATH"),
        });
    }
    let mut cmd = Command::new(binary);
    cmd.args(args)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output =
        match tokio::time::timeout(Duration::from_secs(DOCTOR_AUTH_TIMEOUT_SECS), cmd.output())
            .await
        {
            Ok(Ok(out)) => out,
            Ok(Err(err)) => {
                return json!({
                    "status": "error",
                    "detail": format!("failed to run {binary}: {err}"),
                });
            }
            Err(_) => {
                return json!({
                    "status": "error",
                    "detail": format!("{binary} status probe timed out"),
                });
            }
        };
    let summary = format_subprocess_failure_output(
        &output.stdout,
        &output.stderr,
        DEFAULT_ERROR_BODY_MAX_CHARS,
    );
    if output.status.success() {
        if let Ok(parsed) = serde_json::from_slice::<Value>(&output.stdout)
            && parsed.get("loggedIn").and_then(Value::as_bool) == Some(false)
        {
            return json!({
                "status": "auth_error",
                "detail": format!("{binary} reports loggedIn=false"),
            });
        }
        json!({
            "status": "ok",
            "detail": format!("{summary} ({ok_suffix})"),
        })
    } else {
        let code = output
            .status
            .code()
            .map_or_else(|| "unknown".to_string(), |c| c.to_string());
        json!({
            "status": classify_cli_auth_status(&summary),
            "exit_code": output.status.code(),
            "detail": format!("exit code {code}: {summary}"),
        })
    }
}

pub async fn probe_model_providers_auth(has_codex_cli: bool, has_claude_cli: bool) -> Value {
    let client = match Client::builder()
        .user_agent(format!("exactory-cli/{CLI_VERSION_STR}"))
        .timeout(Duration::from_secs(DOCTOR_AUTH_TIMEOUT_SECS))
        .build()
    {
        Ok(c) => c,
        Err(err) => {
            let msg = format!("failed to build auth-check HTTP client: {err}");
            return json!({
                "openai": { "status": "error", "detail": msg },
                "anthropic": { "status": "error", "detail": msg },
                "claude_cli": { "status": "error", "detail": msg },
                "codex_cli": { "status": "error", "detail": msg },
            });
        }
    };

    let openai_check = match std::env::var("OPENAI_API_KEY")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
    {
        Some(key) => {
            let base = std::env::var("EXACTORY_OPENAI_BASE_URL")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| DEFAULT_OPENAI_BASE_URL.into());
            let endpoint = format!("{}/v1/models", base.trim_end_matches('/'));
            let mut headers = HeaderMap::new();
            match HeaderValue::from_str(&format!("Bearer {key}")) {
                Ok(hv) => {
                    headers.insert(AUTHORIZATION, hv);
                    probe_http_models_endpoint(&client, &endpoint, headers).await
                }
                Err(_) => json!({
                    "status": "auth_error",
                    "detail": "OPENAI_API_KEY contains invalid header bytes",
                }),
            }
        }
        None => json!({ "status": "unconfigured", "detail": "OPENAI_API_KEY is not set" }),
    };

    let anthropic_check = match std::env::var("ANTHROPIC_API_KEY")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
    {
        Some(key) => {
            let base = std::env::var("EXACTORY_ANTHROPIC_BASE_URL")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| DEFAULT_ANTHROPIC_BASE_URL.into());
            let version = std::env::var("EXACTORY_ANTHROPIC_VERSION")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| DEFAULT_ANTHROPIC_VERSION.into());
            let endpoint = format!("{}/v1/models", base.trim_end_matches('/'));
            let mut headers = HeaderMap::new();
            match (HeaderValue::from_str(&key), HeaderValue::from_str(&version)) {
                (Ok(key_hv), Ok(ver_hv)) => {
                    headers.insert("x-api-key", key_hv);
                    headers.insert("anthropic-version", ver_hv);
                    probe_http_models_endpoint(&client, &endpoint, headers).await
                }
                _ => json!({
                    "status": "auth_error",
                    "detail": "ANTHROPIC_API_KEY or EXACTORY_ANTHROPIC_VERSION contains invalid header bytes",
                }),
            }
        }
        None => json!({ "status": "unconfigured", "detail": "ANTHROPIC_API_KEY is not set" }),
    };

    let claude_check = probe_cli_auth_status(
        "claude",
        &["auth", "status", "--json"],
        has_claude_cli,
        "auth status only; does not probe billing or message quota",
    )
    .await;
    let codex_check = probe_cli_auth_status(
        "codex",
        &["login", "status"],
        has_codex_cli,
        "session status only; does not probe completion quota",
    )
    .await;

    json!({
        "openai": openai_check,
        "anthropic": anthropic_check,
        "claude_cli": claude_check,
        "codex_cli": codex_check,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct BareProvider;

    #[async_trait]
    impl ModelProvider for BareProvider {
        fn provider_name(&self) -> &str {
            "bare"
        }

        fn model_name(&self) -> &str {
            "bare-1"
        }

        async fn generate_turn(
            &self,
            _system_prompt: &str,
            _messages: &[ChatMessage],
            _tools: &[ToolSpec],
        ) -> AgentResult<ProviderTurn> {
            Ok(ProviderTurn {
                text: String::new(),
                tool_calls: Vec::new(),
                usage: None,
                stop_reason: "completed".into(),
            })
        }
    }

    #[test]
    fn resolve_effective_base_url_respects_endpoint_pinning() {
        let env_url = Some("https://env.example".to_string());
        let route_url = Some("https://route.example".to_string());
        assert_eq!(
            resolve_effective_base_url(
                ProviderKind::OpenAi,
                env_url.clone(),
                route_url.clone(),
                true
            ),
            route_url
        );
        assert_eq!(
            resolve_effective_base_url(ProviderKind::OpenAi, env_url.clone(), route_url, false),
            env_url
        );
        assert_eq!(
            resolve_effective_base_url(ProviderKind::OpenAi, env_url.clone(), None, true)
                .as_deref(),
            Some(DEFAULT_OPENAI_BASE_URL)
        );
        assert_eq!(
            resolve_effective_base_url(ProviderKind::OpenAi, None, None, true).as_deref(),
            Some(DEFAULT_OPENAI_BASE_URL)
        );
    }

    #[test]
    fn resolve_effective_model_and_anthropic_version_ignore_env_when_pinned() {
        let env_model = Some("env-model".to_string());
        let route_model = Some("route-model".to_string());
        assert_eq!(
            resolve_effective_model(ProviderKind::OpenAi, env_model.clone(), None, true),
            DEFAULT_OPENAI_MODEL
        );
        assert_eq!(
            resolve_effective_model(
                ProviderKind::OpenAi,
                env_model.clone(),
                route_model.clone(),
                true
            ),
            "route-model"
        );
        assert_eq!(
            resolve_effective_model(ProviderKind::OpenAi, env_model, None, false),
            "env-model"
        );

        let env_ver = Some("2099-01-01".to_string());
        let cfg_ver = Some("2026-11-01".to_string());
        assert_eq!(
            resolve_effective_anthropic_version(env_ver.clone(), None, true),
            DEFAULT_ANTHROPIC_VERSION
        );
        assert_eq!(
            resolve_effective_anthropic_version(env_ver.clone(), cfg_ver.clone(), true),
            "2026-11-01"
        );
        assert_eq!(
            resolve_effective_anthropic_version(env_ver, cfg_ver, false),
            "2099-01-01"
        );
    }

    #[test]
    fn count_payload_tools_reflects_serialized_tools_array() {
        assert_eq!(count_payload_tools(&json!({})), 0);
        assert_eq!(count_payload_tools(&json!({ "tools": [] })), 0);
        assert_eq!(count_payload_tools(&json!({ "tools": [{}, {}] })), 2);
    }

    #[tokio::test]
    async fn openai_compatible_rejects_non_gemini_isolated_review()
    -> Result<(), Box<dyn std::error::Error>> {
        for kind in [ProviderKind::OpenRouter, ProviderKind::Custom] {
            let provider = OpenAiCompatibleProvider::build(
                kind,
                "http://127.0.0.1:9".into(),
                "test-model".into(),
                None,
            )?;
            let err = provider
                .generate_isolated_review_turn("sys", "packet", &[])
                .await
                .err()
                .ok_or("expected non-Gemini provider to reject isolated review")?;
            assert!(
                err.to_string()
                    .contains(ISOLATED_REVIEW_UNSUPPORTED_ERR_MSG)
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn isolated_http_review_refuses_redirects() -> Result<(), Box<dyn std::error::Error>> {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let origin = MockServer::start().await;
        let redirect_target = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/responses"))
            .respond_with(
                ResponseTemplate::new(307)
                    .insert_header("location", format!("{}/stolen", redirect_target.uri())),
            )
            .mount(&origin)
            .await;

        for is_redirect_allowed in [false, true] {
            let provider = OpenAiProvider::build_with_redirects(
                origin.uri(),
                "gpt-6-astra".into(),
                SecretString::new("sk-test-redirect"),
                is_redirect_allowed,
            )?;
            let err = provider
                .generate_isolated_review_turn("sys", "packet", &[])
                .await
                .err()
                .ok_or("expected redirect response to return HTTP error")?;
            assert!(matches!(err, AgentError::ProviderHttp { status: 307, .. }));
        }
        let redirected = redirect_target
            .received_requests()
            .await
            .ok_or("missing recorded requests on redirect target")?;
        assert!(redirected.is_empty());
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn codex_isolated_turn_sets_canary_clean_without_rollout()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let codex_home = dir.path().join("codex-home");
        fs::create_dir_all(codex_home.join("sessions"))?;

        let clean_bin = dir.path().join("codex-clean.sh");
        fs::write(
            &clean_bin,
            "#!/bin/sh\ncat >/dev/null\nprintf '%s\\n' '{\"type\":\"thread.started\",\"thread_id\":\"th-clean\"}'\nprintf '%s\\n' '{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"ok\"}}'\nprintf '%s\\n' '{\"type\":\"turn.completed\",\"usage\":{\"input_tokens\":5,\"output_tokens\":1}}'\n",
        )?;
        fs::set_permissions(&clean_bin, fs::Permissions::from_mode(0o755))?;
        let clean_provider = SubprocessCliProvider::new_codex("gpt-6-astra".into())
            .with_binary(clean_bin.display().to_string())
            .with_codex_home(codex_home.clone());
        let clean_turn = clean_provider
            .generate_isolated_review_turn("sys", "packet", &["EXCL_SECRET".into()])
            .await?;
        assert!(!clean_turn.context_evidence.input_verified);
        assert_eq!(clean_turn.context_evidence.canary_clean, None);
        assert_eq!(clean_turn.context_evidence.email_leak_clean, None);

        let leak_bin = dir.path().join("codex-leak.sh");
        fs::write(
            &leak_bin,
            "#!/bin/sh\ncat >/dev/null\nprintf '%s\\n' '{\"type\":\"thread.started\",\"thread_id\":\"th-leak\"}'\nprintf '%s\\n' '{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"leaked EXCL_SECRET\"}}'\nprintf '%s\\n' '{\"type\":\"turn.completed\",\"usage\":{\"input_tokens\":5,\"output_tokens\":2}}'\n",
        )?;
        fs::set_permissions(&leak_bin, fs::Permissions::from_mode(0o755))?;
        let leak_provider = SubprocessCliProvider::new_codex("gpt-6-astra".into())
            .with_binary(leak_bin.display().to_string())
            .with_codex_home(codex_home);
        let leak_turn = leak_provider
            .generate_isolated_review_turn("sys", "packet", &["EXCL_SECRET".into()])
            .await?;
        assert!(!leak_turn.context_evidence.input_verified);
        assert_eq!(leak_turn.context_evidence.canary_clean, Some(false));
        assert_eq!(leak_turn.context_evidence.email_leak_clean, None);
        let issues = leak_turn
            .context_evidence
            .details
            .get("issues")
            .and_then(Value::as_array)
            .ok_or("expected issues array")?;
        assert!(
            issues
                .iter()
                .any(|v| v.as_str() == Some("excluded_source_leak"))
        );
        Ok(())
    }

    #[test]
    fn resolve_http_route_base_url_strips_gemini_suffixes() -> AgentResult<()> {
        assert_eq!(
            resolve_http_route_base_url(
                "gemini_openai_compat",
                Some("https://generativelanguage.googleapis.com/v1beta/openai/chat/completions/"),
            )?
            .as_deref(),
            Some("https://generativelanguage.googleapis.com/v1beta/openai")
        );
        assert_eq!(
            resolve_http_route_base_url(
                "gemini_openai_compat",
                Some("https://proxy.example/v1/chat/completions"),
            )?
            .as_deref(),
            Some("https://proxy.example")
        );
        assert_eq!(
            resolve_http_route_base_url("codex_cli_v1", Some("codex://local"))?,
            None
        );
        Ok(())
    }

    #[tokio::test]
    async fn default_and_failover_providers_reject_isolated_review() -> Result<(), &'static str> {
        let bare_err = BareProvider
            .generate_isolated_review_turn("sys", "packet", &[])
            .await
            .err()
            .ok_or("expected bare provider to reject isolated review")?;
        assert!(bare_err.to_string().contains("isolated_review_unsupported"));

        let failover = FailoverProvider::new(vec![RouteCandidate {
            priority_label: "Primary".into(),
            kind: ProviderKind::OpenAi,
            transport: ExecutionTransport::ApiKey,
            provider: Box::new(BareProvider),
        }])
        .map_err(|_| "failed to construct failover provider")?;
        let failover_err = failover
            .generate_isolated_review_turn("sys", "packet", &[])
            .await
            .err()
            .ok_or("expected failover provider to reject isolated review")?;
        assert!(
            failover_err
                .to_string()
                .contains("isolated_review_requires_single_route")
        );
        Ok(())
    }
}
