use std::cmp::Ordering;
use std::collections::HashSet;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use exactory_core::CLI_VERSION_STR;
use exactory_core::config::ApiBaseUrl;
use exactory_core::credentials::{WhoamiStatus, inspect_whoami, load_api_key};
use exactory_core::draft::ZenodoEnvironment;
use exactory_core::http_guard::{
    build_no_redirect_client, send_same_origin_request, truncate_error_body,
};
use exactory_core::secret::SecretString;
use exactory_core::settings::{
    AppConfig, ApprovalMode, DEFAULT_ANTHROPIC_VERSION, ProviderId, resolve_agent_settings,
};
use exactory_core::vault::{SecretSource, resolve_secret_with_source};
use reqwest::Method;
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue};
use serde::Serialize;
use serde_json::Value;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use url::Url;

use crate::provider::{
    build_cli_exec_args, format_command_preview, is_loopback_base_url, redact_inline_secrets,
    resolve_executable_path, resolve_provider_secret,
};
use crate::{AgentError, AgentResult};

pub const DEFAULT_PROBE_TIMEOUT_SECS: u64 = 30;
pub const DEFAULT_MODEL_LIST_TIMEOUT: Duration = Duration::from_secs(5);
const VERSION_TIMEOUT_SECS: u64 = 5;
const MAX_DETAIL_CHARS: usize = 200;
const MAX_PROBE_BODY_BYTES: usize = 256 * 1024;
const MAX_MODEL_LIST_BYTES: usize = 8 * 1024 * 1024;
const ANTHROPIC_MODELS_LIMIT: usize = 100;
const CLI_PROBE_PROMPT: &str = "Reply with exactly: OK\n";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelCatalogSource {
    Live,
    Fallback { reason: String },
    CliDefaults,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelCatalog {
    pub models: Vec<String>,
    pub source: ModelCatalogSource,
}

struct PreparedModelsRequest {
    base: String,
    url: String,
    headers: HeaderMap,
    secret: Option<SecretString>,
    credential_source: SecretSource,
}

enum ModelsRequestFailure {
    Unconfigured {
        endpoint: Option<String>,
        detail: String,
    },
    Failed {
        endpoint: Option<String>,
        credential_source: SecretSource,
        detail: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeTarget {
    Exactory,
    Provider(ProviderId),
    Zenodo(ZenodoEnvironment),
}

impl ProbeTarget {
    #[must_use]
    pub fn all_targets() -> Vec<Self> {
        let mut items = vec![Self::Exactory];
        for kind in ProviderId::ALL {
            items.push(Self::Provider(*kind));
        }
        items.push(Self::Zenodo(ZenodoEnvironment::Sandbox));
        items.push(Self::Zenodo(ZenodoEnvironment::Production));
        items
    }

    pub fn parse_label(raw: &str) -> AgentResult<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "exactory" | "account" => Ok(Self::Exactory),
            "zenodo-sandbox" | "zenodo_sandbox" | "sandbox" => {
                Ok(Self::Zenodo(ZenodoEnvironment::Sandbox))
            }
            "zenodo" | "zenodo-prod" | "zenodo-production" | "zenodo_production" => {
                Ok(Self::Zenodo(ZenodoEnvironment::Production))
            }
            other => ProviderId::parse_label(other)
                .map(Self::Provider)
                .map_err(|_| {
                    AgentError::NotConfigured(format!(
                        "unknown connection target '{other}'; choose exactory, openai, anthropic, gemini, openrouter, custom, codex-cli, claude-cli, zenodo-sandbox, or zenodo-production"
                    ))
                }),
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Exactory => "exactory",
            Self::Provider(kind) => kind.as_str(),
            Self::Zenodo(ZenodoEnvironment::Sandbox) => "zenodo-sandbox",
            Self::Zenodo(ZenodoEnvironment::Production) => "zenodo-production",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeTransport {
    HttpApi,
    CliExec,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeStatus {
    Connected,
    Configured,
    Unconfigured,
    AuthFailed,
    NotInstalled,
    Failed,
    TimedOut,
}

impl ProbeStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Connected => "connected",
            Self::Configured => "configured",
            Self::Unconfigured => "unconfigured",
            Self::AuthFailed => "auth_failed",
            Self::NotInstalled => "not_installed",
            Self::Failed => "failed",
            Self::TimedOut => "timed_out",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ConnectionProbeReport {
    pub target: String,
    pub transport: ProbeTransport,
    pub status: ProbeStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binary_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cli_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command_preview: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking_level: Option<String>,
    pub credential_source: String,
    pub latency_ms: u64,
    pub detail: String,
}

fn resolve_effective_zenodo_url(config: &AppConfig, env: ZenodoEnvironment) -> String {
    let configured = match env {
        ZenodoEnvironment::Sandbox => config.zenodo.sandbox_api_url.as_deref(),
        ZenodoEnvironment::Production => config.zenodo.production_api_url.as_deref(),
    };
    configured
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| env.default_api_url())
        .trim_end_matches('/')
        .to_string()
}

fn resolve_zenodo_env_key(env: ZenodoEnvironment) -> &'static str {
    match env {
        ZenodoEnvironment::Sandbox => "ZENODO_SANDBOX_TOKEN",
        ZenodoEnvironment::Production => "ZENODO_TOKEN",
    }
}

fn resolve_effective_provider_base_url(config: &AppConfig, kind: ProviderId) -> Option<String> {
    let env_name = match kind {
        ProviderId::OpenAi => Some("EXACTORY_OPENAI_BASE_URL"),
        ProviderId::Anthropic => Some("EXACTORY_ANTHROPIC_BASE_URL"),
        ProviderId::Gemini => Some("EXACTORY_GEMINI_BASE_URL"),
        ProviderId::OpenRouter => Some("EXACTORY_OPENROUTER_BASE_URL"),
        ProviderId::Custom => Some("EXACTORY_CUSTOM_BASE_URL"),
        ProviderId::ClaudeCli | ProviderId::CodexCli => None,
    };
    env_name
        .and_then(|name| std::env::var(name).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            config
                .providers
                .get(kind.as_str())
                .and_then(|p| p.base_url.clone())
        })
        .or_else(|| kind.default_base_url().map(str::to_string))
        .map(|u| u.trim_end_matches('/').to_string())
}

fn redact_secret_text(raw: &str, secret: Option<&SecretString>) -> String {
    let cleaned = match secret.map(SecretString::expose_secret) {
        Some(needle) if !needle.is_empty() => raw.replace(needle, "[REDACTED]"),
        _ => raw.to_string(),
    };
    let scrubbed = redact_inline_secrets(&cleaned);
    truncate_error_body(
        &scrubbed.split_whitespace().collect::<Vec<_>>().join(" "),
        MAX_DETAIL_CHARS,
    )
}

fn extract_cli_error_summary(raw: &str) -> String {
    let lines: Vec<&str> = raw
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let prioritized = lines.iter().rev().find(|line| {
        let lower = line.to_ascii_lowercase();
        lower.starts_with("error:") || lower.starts_with("fatal:")
    });
    let chosen = prioritized.or_else(|| lines.last()).copied().unwrap_or(raw);
    redact_secret_text(chosen, None)
}

#[must_use]
pub fn inspect_quick_status(
    target: ProbeTarget,
    config: &AppConfig,
    credentials_path: &Path,
    vault_path: &Path,
    api_base_url: &ApiBaseUrl,
) -> ConnectionProbeReport {
    match target {
        ProbeTarget::Exactory => {
            let env_key = std::env::var("EXACTORY_API_KEY").ok();
            let who = inspect_whoami(env_key.as_deref(), credentials_path);
            let (status, source, detail) = match who {
                WhoamiStatus::Environment => (
                    ProbeStatus::Configured,
                    "environment".into(),
                    "EXACTORY_API_KEY set in environment (run /connect exactory to verify)".into(),
                ),
                WhoamiStatus::File { email, .. } => (
                    ProbeStatus::Configured,
                    "credentials_file".into(),
                    if email.is_empty() {
                        "saved in credentials.json".into()
                    } else {
                        format!("saved for {email}")
                    },
                ),
                WhoamiStatus::None => (
                    ProbeStatus::Unconfigured,
                    "none".into(),
                    "run /exactory or `exactory login`".into(),
                ),
            };
            ConnectionProbeReport {
                target: target.as_str().into(),
                transport: ProbeTransport::HttpApi,
                status,
                binary_path: None,
                cli_version: None,
                command_preview: None,
                endpoint: Some(api_base_url.as_str().into()),
                model: None,
                thinking_level: None,
                credential_source: source,
                latency_ms: 0,
                detail,
            }
        }
        ProbeTarget::Zenodo(env) => {
            let key_name = resolve_zenodo_env_key(env);
            let env_val = std::env::var(key_name).ok();
            let (status, source, detail) =
                match resolve_secret_with_source(key_name, env_val.as_deref(), vault_path) {
                    Ok((Some(_), src)) => (
                        ProbeStatus::Configured,
                        src.as_str().into(),
                        format!("{key_name} ready"),
                    ),
                    Ok((None, _)) => (
                        ProbeStatus::Unconfigured,
                        "none".into(),
                        format!("set {key_name} via /zenodo or `exactory zenodo token set`"),
                    ),
                    Err(err) => (
                        ProbeStatus::Failed,
                        "none".into(),
                        truncate_error_body(&err.to_string(), MAX_DETAIL_CHARS),
                    ),
                };
            ConnectionProbeReport {
                target: target.as_str().into(),
                transport: ProbeTransport::HttpApi,
                status,
                binary_path: None,
                cli_version: None,
                command_preview: None,
                endpoint: Some(resolve_effective_zenodo_url(config, env)),
                model: None,
                thinking_level: None,
                credential_source: source,
                latency_ms: 0,
                detail,
            }
        }
        ProbeTarget::Provider(kind) => {
            let resolved = resolve_agent_settings(config, None, Some(kind), None, None, None);
            let model = resolved
                .model
                .clone()
                .unwrap_or_else(|| kind.default_model().to_string());
            if kind.is_cli_exec() {
                let binary = resolved
                    .binary
                    .clone()
                    .or_else(|| kind.default_binary().map(str::to_string))
                    .unwrap_or_else(|| kind.as_str().into());
                let found = resolve_executable_path(&binary);
                let preview = build_cli_exec_args(
                    kind,
                    &model,
                    Some(resolved.thinking_level),
                    resolved.approval_mode,
                    false,
                )
                .ok()
                .map(|args| format_command_preview(&binary, &args));
                let (status, source, detail) = match &found {
                    Some(_) => (
                        ProbeStatus::Configured,
                        "cli_login".into(),
                        "executable found; run /connect to verify live exec".into(),
                    ),
                    None => (
                        ProbeStatus::NotInstalled,
                        "none".into(),
                        format!("'{binary}' not found on PATH"),
                    ),
                };
                return ConnectionProbeReport {
                    target: kind.as_str().into(),
                    transport: ProbeTransport::CliExec,
                    status,
                    binary_path: found.map(|p| p.display().to_string()),
                    cli_version: None,
                    command_preview: preview,
                    endpoint: None,
                    model: Some(model),
                    thinking_level: Some(resolved.thinking_level.as_str().into()),
                    credential_source: source,
                    latency_ms: 0,
                    detail,
                };
            }
            let base_url = resolve_effective_provider_base_url(config, kind);
            let (secret, source, vault_err) = match resolve_provider_secret(kind, Some(vault_path))
            {
                Ok((s, src)) => (s, src, None),
                Err(err) => (None, SecretSource::None, Some(err.to_string())),
            };
            let (status, detail) = if let Some(err) = vault_err {
                (
                    ProbeStatus::Failed,
                    truncate_error_body(&err, MAX_DETAIL_CHARS),
                )
            } else if base_url.is_none() {
                (
                    ProbeStatus::Unconfigured,
                    "set base_url via `exactory config provider set custom --base-url <url>`"
                        .into(),
                )
            } else if secret.is_some() {
                (ProbeStatus::Configured, "API key ready".into())
            } else if base_url.as_deref().is_some_and(is_loopback_base_url) {
                (ProbeStatus::Configured, "local loopback endpoint".into())
            } else {
                let env_name = kind.api_key_env_name().unwrap_or("API key");
                (
                    ProbeStatus::Unconfigured,
                    format!("set {env_name} via /keys set {}", kind.as_str()),
                )
            };
            ConnectionProbeReport {
                target: kind.as_str().into(),
                transport: ProbeTransport::HttpApi,
                status,
                binary_path: None,
                cli_version: None,
                command_preview: None,
                endpoint: base_url,
                model: Some(model),
                thinking_level: Some(resolved.thinking_level.as_str().into()),
                credential_source: source.as_str().into(),
                latency_ms: 0,
                detail,
            }
        }
    }
}

pub async fn run_live_probe(
    target: ProbeTarget,
    config: &AppConfig,
    agent_name: Option<&str>,
    credentials_path: &Path,
    vault_path: &Path,
    api_base_url: &ApiBaseUrl,
    timeout: Duration,
) -> ConnectionProbeReport {
    match target {
        ProbeTarget::Exactory => {
            probe_exactory_account(api_base_url, credentials_path, timeout).await
        }
        ProbeTarget::Zenodo(env) => probe_zenodo_env(config, env, vault_path, timeout).await,
        ProbeTarget::Provider(kind) if kind.is_cli_exec() => {
            probe_cli_exec_provider(config, agent_name, kind, timeout).await
        }
        ProbeTarget::Provider(kind) => {
            probe_http_provider(config, agent_name, kind, vault_path, timeout).await
        }
    }
}

async fn send_probe_get(
    url_str: &str,
    headers: HeaderMap,
    secret: Option<&SecretString>,
    timeout: Duration,
) -> Result<(u16, String, u64), (ProbeStatus, String, u64)> {
    send_probe_get_capped(
        url_str,
        headers,
        secret,
        timeout,
        MAX_PROBE_BODY_BYTES,
        false,
    )
    .await
}

async fn send_probe_get_capped(
    url_str: &str,
    headers: HeaderMap,
    secret: Option<&SecretString>,
    timeout: Duration,
    max_bytes: usize,
    error_on_overflow: bool,
) -> Result<(u16, String, u64), (ProbeStatus, String, u64)> {
    let started = Instant::now();
    let elapsed_ms = || u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let url = Url::parse(url_str).map_err(|e| {
        (
            ProbeStatus::Failed,
            format!("invalid URL: {e}"),
            elapsed_ms(),
        )
    })?;
    let client = build_no_redirect_client(&format!("exactory-cli/{CLI_VERSION_STR}"), timeout)
        .map_err(|e| (ProbeStatus::Failed, e.to_string(), elapsed_ms()))?;
    let response = match tokio::time::timeout(
        timeout,
        send_same_origin_request(&client, Method::GET, &url, headers, None),
    )
    .await
    {
        Ok(Ok(resp)) => resp,
        Ok(Err(err)) => {
            return Err((
                ProbeStatus::Failed,
                redact_secret_text(&err.to_string(), secret),
                elapsed_ms(),
            ));
        }
        Err(_) => {
            return Err((
                ProbeStatus::TimedOut,
                format!("timed out after {}s", timeout.as_secs()),
                elapsed_ms(),
            ));
        }
    };
    let status = response.status().as_u16();
    let remaining = timeout.saturating_sub(started.elapsed());
    let body = match tokio::time::timeout(
        remaining,
        read_response_text_capped(response, max_bytes, error_on_overflow),
    )
    .await
    {
        Ok(Ok(text)) => text,
        Ok(Err(reason)) => {
            return Err((
                ProbeStatus::Failed,
                redact_secret_text(&reason, secret),
                elapsed_ms(),
            ));
        }
        Err(_) => {
            return Err((
                ProbeStatus::TimedOut,
                format!("timed out after {}s", timeout.as_secs()),
                elapsed_ms(),
            ));
        }
    };
    Ok((status, body, elapsed_ms()))
}

async fn read_response_text_capped(
    mut response: reqwest::Response,
    max_bytes: usize,
    error_on_overflow: bool,
) -> Result<String, String> {
    if error_on_overflow
        && let Some(len) = response.content_length()
        && len > u64::try_from(max_bytes).unwrap_or(u64::MAX)
    {
        return Err(format!("response exceeded {max_bytes} byte limit"));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|err| format!("failed to read response body: {err}"))?
    {
        let available = max_bytes.saturating_sub(bytes.len());
        if chunk.len() > available {
            if error_on_overflow {
                return Err(format!("response exceeded {max_bytes} byte limit"));
            }
            bytes.extend_from_slice(&chunk[..available]);
            break;
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn build_fallback_models(kind: ProviderId) -> Vec<String> {
    kind.suggested_models()
        .iter()
        .map(|s| (*s).to_string())
        .collect()
}

fn prepare_http_models_request(
    config: &AppConfig,
    agent_name: Option<&str>,
    kind: ProviderId,
    vault_path: &Path,
    include_anthropic_limit: bool,
) -> Result<PreparedModelsRequest, ModelsRequestFailure> {
    let resolved = resolve_agent_settings(config, agent_name, Some(kind), None, None, None);
    let Some(base) = resolve_effective_provider_base_url(config, kind) else {
        return Err(ModelsRequestFailure::Unconfigured {
            endpoint: None,
            detail: "base_url is not configured".into(),
        });
    };
    let (secret, credential_source) = match resolve_provider_secret(kind, Some(vault_path)) {
        Ok(pair) => pair,
        Err(err) => {
            return Err(ModelsRequestFailure::Failed {
                endpoint: Some(base),
                credential_source: SecretSource::None,
                detail: truncate_error_body(&err.to_string(), MAX_DETAIL_CHARS),
            });
        }
    };
    if secret.is_none() && !is_loopback_base_url(&base) {
        return Err(ModelsRequestFailure::Unconfigured {
            endpoint: Some(base),
            detail: format!(
                "{} is not set",
                kind.api_key_env_name().unwrap_or("API key")
            ),
        });
    }

    let trimmed_base = base.trim_end_matches('/');
    let mut headers = HeaderMap::new();
    let url = match kind {
        ProviderId::OpenAi => format!("{trimmed_base}/v1/models"),
        ProviderId::Anthropic => {
            let version = std::env::var("EXACTORY_ANTHROPIC_VERSION")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .or(resolved.api_version)
                .unwrap_or_else(|| DEFAULT_ANTHROPIC_VERSION.into());
            if let Ok(hv) = HeaderValue::from_str(&version) {
                headers.insert("anthropic-version", hv);
            }
            if include_anthropic_limit {
                format!("{trimmed_base}/v1/models?limit={ANTHROPIC_MODELS_LIMIT}")
            } else {
                format!("{trimmed_base}/v1/models")
            }
        }
        ProviderId::Gemini | ProviderId::OpenRouter | ProviderId::Custom => {
            format!("{trimmed_base}/models")
        }
        ProviderId::ClaudeCli | ProviderId::CodexCli => trimmed_base.to_string(),
    };
    if let Some(ref key) = secret {
        let header_result = if kind == ProviderId::Anthropic {
            HeaderValue::from_str(key.expose_secret()).map(|hv| ("x-api-key", hv))
        } else {
            HeaderValue::from_str(&format!("Bearer {}", key.expose_secret()))
                .map(|hv| ("authorization", hv))
        };
        match header_result {
            Ok(("x-api-key", hv)) => {
                headers.insert("x-api-key", hv);
            }
            Ok((_, hv)) => {
                headers.insert(AUTHORIZATION, hv);
            }
            Err(_) => {
                return Err(ModelsRequestFailure::Failed {
                    endpoint: Some(base),
                    credential_source,
                    detail: "API key contains invalid header bytes".into(),
                });
            }
        }
    }

    Ok(PreparedModelsRequest {
        base,
        url,
        headers,
        secret,
        credential_source,
    })
}

pub async fn fetch_provider_models(
    config: &AppConfig,
    agent_name: Option<&str>,
    kind: ProviderId,
    vault_path: &Path,
    timeout: Duration,
) -> ModelCatalog {
    if kind.is_cli_exec() {
        return ModelCatalog {
            models: build_fallback_models(kind),
            source: ModelCatalogSource::CliDefaults,
        };
    }
    let req = match prepare_http_models_request(config, agent_name, kind, vault_path, true) {
        Ok(req) => req,
        Err(
            ModelsRequestFailure::Unconfigured { detail, .. }
            | ModelsRequestFailure::Failed { detail, .. },
        ) => {
            return ModelCatalog {
                models: build_fallback_models(kind),
                source: ModelCatalogSource::Fallback { reason: detail },
            };
        }
    };
    match send_probe_get_capped(
        &req.url,
        req.headers,
        req.secret.as_ref(),
        timeout,
        MAX_MODEL_LIST_BYTES,
        true,
    )
    .await
    {
        Ok((200..=299, body, _)) => match parse_provider_models_body(kind, &body) {
            Ok(models) => ModelCatalog {
                models,
                source: ModelCatalogSource::Live,
            },
            Err(reason) => ModelCatalog {
                models: build_fallback_models(kind),
                source: ModelCatalogSource::Fallback { reason },
            },
        },
        Ok((code @ (401 | 403), body, _)) => ModelCatalog {
            models: build_fallback_models(kind),
            source: ModelCatalogSource::Fallback {
                reason: format!(
                    "HTTP {code} auth rejected: {}",
                    redact_secret_text(&body, req.secret.as_ref())
                ),
            },
        },
        Ok((code, body, _)) => ModelCatalog {
            models: build_fallback_models(kind),
            source: ModelCatalogSource::Fallback {
                reason: format!(
                    "HTTP {code}: {}",
                    redact_secret_text(&body, req.secret.as_ref())
                ),
            },
        },
        Err((_, detail, _)) => ModelCatalog {
            models: build_fallback_models(kind),
            source: ModelCatalogSource::Fallback { reason: detail },
        },
    }
}

fn parse_provider_models_body(kind: ProviderId, body: &str) -> Result<Vec<String>, String> {
    let root: Value =
        serde_json::from_str(body).map_err(|_| "response is not valid JSON".to_string())?;
    let rows = root
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| "response missing 'data' array".to_string())?;

    let mut entries: Vec<(String, Option<i64>)> = Vec::with_capacity(rows.len());
    for row in rows {
        let Some(raw_id) = row.get("id").and_then(Value::as_str) else {
            continue;
        };
        let trimmed = raw_id.trim();
        let normalized = if kind == ProviderId::Gemini {
            trimmed.strip_prefix("models/").unwrap_or(trimmed)
        } else {
            trimmed
        };
        if normalized.is_empty()
            || normalized
                .chars()
                .any(|c| c.is_whitespace() || c.is_control())
        {
            continue;
        }
        let created = row.get("created").and_then(Value::as_i64);
        entries.push((normalized.to_string(), created));
    }

    if entries
        .iter()
        .any(|(_, created)| created.is_some_and(|ts| ts > 0))
    {
        entries.sort_by(|(id_a, ts_a), (id_b, ts_b)| {
            ts_b.unwrap_or(0)
                .cmp(&ts_a.unwrap_or(0))
                .then_with(|| id_a.cmp(id_b))
        });
    } else if kind == ProviderId::Gemini {
        entries.sort_by(|(id_a, _), (id_b, _)| compare_ids_version_desc(id_a, id_b));
    }

    let mut seen = HashSet::with_capacity(entries.len());
    let mut unique = Vec::with_capacity(entries.len());
    for (id, _) in entries {
        if seen.insert(id.clone()) {
            unique.push(id);
        }
    }
    if unique.is_empty() {
        return Err("provider returned no models".into());
    }

    let filtered: Vec<String> = unique
        .iter()
        .filter(|id| !is_non_text_utility_model(kind, id))
        .cloned()
        .collect();
    if filtered.is_empty() {
        Ok(unique)
    } else {
        Ok(filtered)
    }
}

fn is_non_text_utility_model(kind: ProviderId, id: &str) -> bool {
    let lower = id.to_ascii_lowercase();
    match kind {
        ProviderId::OpenAi => {
            const PREFIXES: &[&str] = &[
                "text-embedding-",
                "embedding-",
                "whisper-",
                "tts-",
                "dall-e-",
                "gpt-image-",
                "chatgpt-image-",
                "sora-",
                "omni-moderation-",
                "text-moderation-",
                "moderation-",
                "babbage-",
                "davinci-",
            ];
            const SUBSTRINGS: &[&str] = &[
                "-embedding",
                "-tts",
                "-transcribe",
                "-realtime",
                "-audio",
                "-diarize",
                "-search-api",
            ];
            PREFIXES.iter().any(|p| lower.starts_with(p))
                || SUBSTRINGS.iter().any(|s| lower.contains(s))
        }
        ProviderId::Gemini => {
            const PREFIXES: &[&str] = &[
                "embedding-",
                "text-embedding-",
                "gemini-embedding-",
                "imagen-",
                "veo-",
                "lyria-",
                "aqa",
            ];
            PREFIXES.iter().any(|p| lower.starts_with(p))
        }
        ProviderId::OpenRouter => lower.ends_with(":batch"),
        ProviderId::Anthropic
        | ProviderId::Custom
        | ProviderId::CodexCli
        | ProviderId::ClaudeCli => false,
    }
}

fn compare_ids_version_desc(left: &str, right: &str) -> Ordering {
    let lb = left.as_bytes();
    let rb = right.as_bytes();
    let (mut i, mut j) = (0, 0);
    while i < lb.len() && j < rb.len() {
        if lb[i].is_ascii_digit() && rb[j].is_ascii_digit() {
            let l_start = i;
            while i < lb.len() && lb[i].is_ascii_digit() {
                i += 1;
            }
            let r_start = j;
            while j < rb.len() && rb[j].is_ascii_digit() {
                j += 1;
            }
            let l_num = trim_leading_zero_bytes(&lb[l_start..i]);
            let r_num = trim_leading_zero_bytes(&rb[r_start..j]);
            let ord = r_num.len().cmp(&l_num.len()).then_with(|| r_num.cmp(l_num));
            if ord != Ordering::Equal {
                return ord;
            }
        } else {
            let ord = lb[i].to_ascii_lowercase().cmp(&rb[j].to_ascii_lowercase());
            if ord != Ordering::Equal {
                return ord;
            }
            i += 1;
            j += 1;
        }
    }
    lb.len().cmp(&rb.len()).then_with(|| left.cmp(right))
}

fn trim_leading_zero_bytes(digits: &[u8]) -> &[u8] {
    let first_nonzero = digits
        .iter()
        .position(|b| *b != b'0')
        .unwrap_or(digits.len().saturating_sub(1));
    &digits[first_nonzero..]
}

async fn probe_exactory_account(
    api_base_url: &ApiBaseUrl,
    credentials_path: &Path,
    timeout: Duration,
) -> ConnectionProbeReport {
    let env_key = std::env::var("EXACTORY_API_KEY").ok();
    let source = match inspect_whoami(env_key.as_deref(), credentials_path) {
        WhoamiStatus::Environment => "environment",
        WhoamiStatus::File { .. } => "credentials_file",
        WhoamiStatus::None => "none",
    };
    let Some(secret) = load_api_key(env_key.as_deref(), credentials_path) else {
        return ConnectionProbeReport {
            target: "exactory".into(),
            transport: ProbeTransport::HttpApi,
            status: ProbeStatus::Unconfigured,
            binary_path: None,
            cli_version: None,
            command_preview: None,
            endpoint: Some(api_base_url.as_str().into()),
            model: None,
            thinking_level: None,
            credential_source: "none".into(),
            latency_ms: 0,
            detail: "no EXACTORY_API_KEY; run /exactory or `exactory login`".into(),
        };
    };
    let mut headers = HeaderMap::new();
    let Ok(auth) = HeaderValue::from_str(&format!("Bearer {}", secret.expose_secret())) else {
        return ConnectionProbeReport {
            target: "exactory".into(),
            transport: ProbeTransport::HttpApi,
            status: ProbeStatus::Failed,
            binary_path: None,
            cli_version: None,
            command_preview: None,
            endpoint: Some(api_base_url.as_str().into()),
            model: None,
            thinking_level: None,
            credential_source: source.into(),
            latency_ms: 0,
            detail: "EXACTORY_API_KEY contains invalid header bytes".into(),
        };
    };
    headers.insert(AUTHORIZATION, auth);
    let url = format!("{}/api/v1/me", api_base_url.as_str());
    let (status, detail, latency_ms) =
        match send_probe_get(&url, headers, Some(&secret), timeout).await {
            Ok((200..=299, body, ms)) => {
                let name = serde_json::from_str::<Value>(&body)
                    .ok()
                    .and_then(|v| {
                        v.get("displayName")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    })
                    .unwrap_or_else(|| "authenticated".into());
                (ProbeStatus::Connected, format!("signed in as {name}"), ms)
            }
            Ok((401 | 403, body, ms)) => (
                ProbeStatus::AuthFailed,
                format!(
                    "HTTP auth rejected: {}",
                    redact_secret_text(&body, Some(&secret))
                ),
                ms,
            ),
            Ok((code, body, ms)) => (
                ProbeStatus::Failed,
                format!("HTTP {code}: {}", redact_secret_text(&body, Some(&secret))),
                ms,
            ),
            Err(failure) => failure,
        };
    ConnectionProbeReport {
        target: "exactory".into(),
        transport: ProbeTransport::HttpApi,
        status,
        binary_path: None,
        cli_version: None,
        command_preview: None,
        endpoint: Some(api_base_url.as_str().into()),
        model: None,
        thinking_level: None,
        credential_source: source.into(),
        latency_ms,
        detail,
    }
}

async fn probe_zenodo_env(
    config: &AppConfig,
    env: ZenodoEnvironment,
    vault_path: &Path,
    timeout: Duration,
) -> ConnectionProbeReport {
    let target = ProbeTarget::Zenodo(env).as_str().to_string();
    let endpoint = resolve_effective_zenodo_url(config, env);
    let key_name = resolve_zenodo_env_key(env);
    let env_val = std::env::var(key_name).ok();
    let (secret, source) =
        match resolve_secret_with_source(key_name, env_val.as_deref(), vault_path) {
            Ok((Some(s), src)) => (s, src),
            Ok((None, _)) => {
                return ConnectionProbeReport {
                    target,
                    transport: ProbeTransport::HttpApi,
                    status: ProbeStatus::Unconfigured,
                    binary_path: None,
                    cli_version: None,
                    command_preview: None,
                    endpoint: Some(endpoint),
                    model: None,
                    thinking_level: None,
                    credential_source: "none".into(),
                    latency_ms: 0,
                    detail: format!("{key_name} is not set"),
                };
            }
            Err(err) => {
                return ConnectionProbeReport {
                    target,
                    transport: ProbeTransport::HttpApi,
                    status: ProbeStatus::Failed,
                    binary_path: None,
                    cli_version: None,
                    command_preview: None,
                    endpoint: Some(endpoint),
                    model: None,
                    thinking_level: None,
                    credential_source: "none".into(),
                    latency_ms: 0,
                    detail: truncate_error_body(&err.to_string(), MAX_DETAIL_CHARS),
                };
            }
        };
    let mut headers = HeaderMap::new();
    let Ok(auth) = HeaderValue::from_str(&format!("Bearer {}", secret.expose_secret())) else {
        return ConnectionProbeReport {
            target,
            transport: ProbeTransport::HttpApi,
            status: ProbeStatus::Failed,
            binary_path: None,
            cli_version: None,
            command_preview: None,
            endpoint: Some(endpoint),
            model: None,
            thinking_level: None,
            credential_source: source.as_str().into(),
            latency_ms: 0,
            detail: format!("{key_name} contains invalid header bytes"),
        };
    };
    headers.insert(AUTHORIZATION, auth);
    let probe_url = format!("{endpoint}/deposit/depositions?size=1");
    let (status, detail, latency_ms) =
        match send_probe_get(&probe_url, headers, Some(&secret), timeout).await {
            Ok((200..=299, _, ms)) => (
                ProbeStatus::Connected,
                format!("Zenodo {} API accepted token", env.as_str()),
                ms,
            ),
            Ok((401 | 403, body, ms)) => (
                ProbeStatus::AuthFailed,
                format!(
                    "token rejected: {}",
                    redact_secret_text(&body, Some(&secret))
                ),
                ms,
            ),
            Ok((code, body, ms)) => (
                ProbeStatus::Failed,
                format!("HTTP {code}: {}", redact_secret_text(&body, Some(&secret))),
                ms,
            ),
            Err(failure) => failure,
        };
    ConnectionProbeReport {
        target,
        transport: ProbeTransport::HttpApi,
        status,
        binary_path: None,
        cli_version: None,
        command_preview: None,
        endpoint: Some(endpoint),
        model: None,
        thinking_level: None,
        credential_source: source.as_str().into(),
        latency_ms,
        detail,
    }
}

async fn probe_http_provider(
    config: &AppConfig,
    agent_name: Option<&str>,
    kind: ProviderId,
    vault_path: &Path,
    timeout: Duration,
) -> ConnectionProbeReport {
    let resolved = resolve_agent_settings(config, agent_name, Some(kind), None, None, None);
    let model = resolved
        .model
        .clone()
        .unwrap_or_else(|| kind.default_model().to_string());
    let req = match prepare_http_models_request(config, agent_name, kind, vault_path, false) {
        Ok(req) => req,
        Err(ModelsRequestFailure::Unconfigured { endpoint, detail }) => {
            return ConnectionProbeReport {
                target: kind.as_str().into(),
                transport: ProbeTransport::HttpApi,
                status: ProbeStatus::Unconfigured,
                binary_path: None,
                cli_version: None,
                command_preview: None,
                endpoint,
                model: Some(model),
                thinking_level: Some(resolved.thinking_level.as_str().into()),
                credential_source: "none".into(),
                latency_ms: 0,
                detail,
            };
        }
        Err(ModelsRequestFailure::Failed {
            endpoint,
            credential_source,
            detail,
        }) => {
            return ConnectionProbeReport {
                target: kind.as_str().into(),
                transport: ProbeTransport::HttpApi,
                status: ProbeStatus::Failed,
                binary_path: None,
                cli_version: None,
                command_preview: None,
                endpoint,
                model: Some(model),
                thinking_level: Some(resolved.thinking_level.as_str().into()),
                credential_source: credential_source.as_str().into(),
                latency_ms: 0,
                detail,
            };
        }
    };
    let PreparedModelsRequest {
        base,
        url: probe_url,
        headers,
        secret,
        credential_source: source,
    } = req;

    let (status, detail, latency_ms) =
        match send_probe_get(&probe_url, headers, secret.as_ref(), timeout).await {
            Ok((200..=299, _, ms)) => (
                ProbeStatus::Connected,
                "models endpoint reachable".into(),
                ms,
            ),
            Ok((401 | 403, body, ms)) => (
                ProbeStatus::AuthFailed,
                format!(
                    "HTTP auth rejected: {}",
                    redact_secret_text(&body, secret.as_ref())
                ),
                ms,
            ),
            Ok((code, body, ms)) => (
                ProbeStatus::Failed,
                format!(
                    "HTTP {code}: {}",
                    redact_secret_text(&body, secret.as_ref())
                ),
                ms,
            ),
            Err(failure) => failure,
        };
    ConnectionProbeReport {
        target: kind.as_str().into(),
        transport: ProbeTransport::HttpApi,
        status,
        binary_path: None,
        cli_version: None,
        command_preview: None,
        endpoint: Some(base),
        model: Some(model),
        thinking_level: Some(resolved.thinking_level.as_str().into()),
        credential_source: source.as_str().into(),
        latency_ms,
        detail,
    }
}

async fn read_cli_version(binary: &Path) -> Option<String> {
    let fut = Command::new(binary)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(Duration::from_secs(VERSION_TIMEOUT_SECS), fut)
        .await
        .ok()?
        .ok()?;
    let text = if out.stdout.is_empty() {
        String::from_utf8_lossy(&out.stderr).to_string()
    } else {
        String::from_utf8_lossy(&out.stdout).to_string()
    };
    text.lines()
        .next()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
}

async fn probe_cli_exec_provider(
    config: &AppConfig,
    agent_name: Option<&str>,
    kind: ProviderId,
    timeout: Duration,
) -> ConnectionProbeReport {
    let resolved = resolve_agent_settings(config, agent_name, Some(kind), None, None, None);
    let model = resolved
        .model
        .clone()
        .unwrap_or_else(|| kind.default_model().to_string());
    let binary = resolved
        .binary
        .clone()
        .or_else(|| kind.default_binary().map(str::to_string))
        .unwrap_or_else(|| kind.as_str().into());
    let Some(resolved_path) = resolve_executable_path(&binary) else {
        return ConnectionProbeReport {
            target: kind.as_str().into(),
            transport: ProbeTransport::CliExec,
            status: ProbeStatus::NotInstalled,
            binary_path: None,
            cli_version: None,
            command_preview: None,
            endpoint: None,
            model: Some(model),
            thinking_level: Some(resolved.thinking_level.as_str().into()),
            credential_source: "none".into(),
            latency_ms: 0,
            detail: format!("'{binary}' executable was not found on PATH"),
        };
    };

    let cli_version = read_cli_version(&resolved_path).await;
    let args = match build_cli_exec_args(
        kind,
        &model,
        Some(resolved.thinking_level),
        ApprovalMode::ReadOnly,
        true,
    ) {
        Ok(a) => a,
        Err(err) => {
            return ConnectionProbeReport {
                target: kind.as_str().into(),
                transport: ProbeTransport::CliExec,
                status: ProbeStatus::Failed,
                binary_path: Some(resolved_path.display().to_string()),
                cli_version,
                command_preview: None,
                endpoint: None,
                model: Some(model),
                thinking_level: Some(resolved.thinking_level.as_str().into()),
                credential_source: "cli_login".into(),
                latency_ms: 0,
                detail: err.to_string(),
            };
        }
    };
    let preview = format_command_preview(&binary, &args);
    let started = Instant::now();
    let elapsed_ms = || u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

    let mut cmd = Command::new(&resolved_path);
    cmd.args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) => {
            return ConnectionProbeReport {
                target: kind.as_str().into(),
                transport: ProbeTransport::CliExec,
                status: ProbeStatus::Failed,
                binary_path: Some(resolved_path.display().to_string()),
                cli_version,
                command_preview: Some(preview),
                endpoint: None,
                model: Some(model),
                thinking_level: Some(resolved.thinking_level.as_str().into()),
                credential_source: "cli_login".into(),
                latency_ms: elapsed_ms(),
                detail: format!("failed to spawn: {err}"),
            };
        }
    };

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(CLI_PROBE_PROMPT.as_bytes()).await;
        let _ = stdin.shutdown().await;
    }

    let (status, detail, latency_ms) =
        match tokio::time::timeout(timeout, child.wait_with_output()).await {
            Ok(Ok(out)) if out.status.success() => {
                let snippet = String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .rev()
                    .map(str::trim)
                    .find(|l| !l.is_empty())
                    .map(|l| truncate_error_body(l, 80))
                    .unwrap_or_else(|| "empty stdout".into());
                (
                    ProbeStatus::Connected,
                    format!("exec ok (reply: {snippet})"),
                    elapsed_ms(),
                )
            }
            Ok(Ok(out)) => {
                let code = out.status.code().unwrap_or(-1);
                let err_raw = if out.stderr.is_empty() {
                    String::from_utf8_lossy(&out.stdout).to_string()
                } else {
                    String::from_utf8_lossy(&out.stderr).to_string()
                };
                let lowered = err_raw.to_ascii_lowercase();
                let kind_status = if lowered.contains("unauthorized")
                    || lowered.contains("not logged in")
                    || lowered.contains("authentication")
                    || lowered.contains("login")
                {
                    ProbeStatus::AuthFailed
                } else {
                    ProbeStatus::Failed
                };
                (
                    kind_status,
                    format!("exit {code}: {}", extract_cli_error_summary(&err_raw)),
                    elapsed_ms(),
                )
            }
            Ok(Err(err)) => (
                ProbeStatus::Failed,
                format!("wait error: {err}"),
                elapsed_ms(),
            ),
            Err(_) => (
                ProbeStatus::TimedOut,
                format!("exec timed out after {}s", timeout.as_secs()),
                elapsed_ms(),
            ),
        };

    ConnectionProbeReport {
        target: kind.as_str().into(),
        transport: ProbeTransport::CliExec,
        status,
        binary_path: Some(resolved_path.display().to_string()),
        cli_version,
        command_preview: Some(preview),
        endpoint: None,
        model: Some(model),
        thinking_level: Some(resolved.thinking_level.as_str().into()),
        credential_source: "cli_login".into(),
        latency_ms,
        detail,
    }
}
