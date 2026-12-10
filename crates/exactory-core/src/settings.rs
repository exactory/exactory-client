use std::collections::BTreeMap;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::config::ApiBaseUrl;
use crate::draft::ZenodoEnvironment;
use crate::error::{CoreError, CoreResult};
use crate::fs_atomic::{ensure_private_dir, read_regular_file_capped, write_atomic_bytes};

pub const CONFIG_SCHEMA_VERSION: u32 = 1;
pub const DEFAULT_AGENT_NAME: &str = "default";
pub const CANONICAL_AGENT_NAMES: &[&str] = &["default", "research", "math", "writer", "reviewer"];
const MAX_CONFIG_FILE_BYTES: u64 = 512 * 1024;
const MAX_AGENT_NAME_LEN: usize = 48;

pub const DEFAULT_OPENAI_BASE_URL: &str = "https://api.openai.com";
pub const DEFAULT_OPENAI_MODEL: &str = "gpt-6-astra";
pub const DEFAULT_ANTHROPIC_BASE_URL: &str = "https://api.anthropic.com";
pub const DEFAULT_ANTHROPIC_MODEL: &str = "claude-opus-5-5";
pub const DEFAULT_ANTHROPIC_VERSION: &str = "2026-10-21";
pub const DEFAULT_GEMINI_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta/openai";
pub const DEFAULT_GEMINI_MODEL: &str = "gemini-2.5-pro";
pub const DEFAULT_OPENROUTER_BASE_URL: &str = "https://openrouter.ai/api/v1";
pub const DEFAULT_OPENROUTER_MODEL: &str = "openai/gpt-6-astra";
pub const DEFAULT_CUSTOM_MODEL: &str = "default";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderId {
    OpenAi,
    Anthropic,
    Gemini,
    OpenRouter,
    Custom,
    ClaudeCli,
    CodexCli,
}

impl ProviderId {
    pub const ALL: &'static [Self] = &[
        Self::OpenAi,
        Self::Anthropic,
        Self::Gemini,
        Self::OpenRouter,
        Self::Custom,
        Self::CodexCli,
        Self::ClaudeCli,
    ];

    pub fn parse_label(raw: &str) -> CoreResult<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "openai"
            | "open-ai"
            | "openai_responses"
            | "openai_responses_v1"
            | "openai-responses" => Ok(Self::OpenAi),
            "anthropic" | "claude" | "anthropic_messages" | "anthropic-messages" => {
                Ok(Self::Anthropic)
            }
            "gemini" | "google" | "google-gemini" => Ok(Self::Gemini),
            "openrouter" | "open-router" => Ok(Self::OpenRouter),
            "custom" | "openai-compatible" | "openai_compatible" | "local" | "ollama" => {
                Ok(Self::Custom)
            }
            "claude-cli" | "claude_cli" | "claude_cli_v1" => Ok(Self::ClaudeCli),
            "codex-cli" | "codex_cli" | "codex_cli_v1" | "codex" => Ok(Self::CodexCli),
            other => Err(CoreError::Usage(format!(
                "unknown provider '{other}'; choose openai, anthropic, gemini, openrouter, custom, codex-cli, or claude-cli"
            ))),
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::Anthropic => "anthropic",
            Self::Gemini => "gemini",
            Self::OpenRouter => "openrouter",
            Self::Custom => "custom",
            Self::ClaudeCli => "claude-cli",
            Self::CodexCli => "codex-cli",
        }
    }

    #[must_use]
    pub const fn runtime_name(self) -> &'static str {
        match self {
            Self::OpenAi => "openai_responses",
            Self::Anthropic => "anthropic_messages",
            Self::Gemini => "gemini_openai_compat",
            Self::OpenRouter => "openrouter_openai_compat",
            Self::Custom => "openai_compatible",
            Self::ClaudeCli => "claude_cli_v1",
            Self::CodexCli => "codex_cli_v1",
        }
    }

    #[must_use]
    pub const fn api_key_env_name(self) -> Option<&'static str> {
        match self {
            Self::OpenAi => Some("OPENAI_API_KEY"),
            Self::Anthropic => Some("ANTHROPIC_API_KEY"),
            Self::Gemini => Some("GEMINI_API_KEY"),
            Self::OpenRouter => Some("OPENROUTER_API_KEY"),
            Self::Custom => Some("OPENAI_COMPATIBLE_API_KEY"),
            Self::ClaudeCli | Self::CodexCli => None,
        }
    }

    #[must_use]
    pub const fn default_base_url(self) -> Option<&'static str> {
        match self {
            Self::OpenAi => Some(DEFAULT_OPENAI_BASE_URL),
            Self::Anthropic => Some(DEFAULT_ANTHROPIC_BASE_URL),
            Self::Gemini => Some(DEFAULT_GEMINI_BASE_URL),
            Self::OpenRouter => Some(DEFAULT_OPENROUTER_BASE_URL),
            Self::Custom | Self::ClaudeCli | Self::CodexCli => None,
        }
    }

    #[must_use]
    pub const fn default_model(self) -> &'static str {
        match self {
            Self::OpenAi | Self::CodexCli => DEFAULT_OPENAI_MODEL,
            Self::Anthropic | Self::ClaudeCli => DEFAULT_ANTHROPIC_MODEL,
            Self::Gemini => DEFAULT_GEMINI_MODEL,
            Self::OpenRouter => DEFAULT_OPENROUTER_MODEL,
            Self::Custom => DEFAULT_CUSTOM_MODEL,
        }
    }

    #[must_use]
    pub const fn suggested_models(self) -> &'static [&'static str] {
        match self {
            Self::OpenAi => &["gpt-6-astra", "gpt-6.1-sol", "o3", "gpt-4.1"],
            Self::Anthropic => &[
                "claude-opus-5-5",
                "claude-sonnet-4-5",
                "claude-opus-4-1",
                "claude-haiku-4-5",
            ],
            Self::Gemini => &["gemini-2.5-pro", "gemini-2.5-flash"],
            Self::OpenRouter => &[
                "openai/gpt-6-astra",
                "anthropic/claude-opus-5-5",
                "google/gemini-2.5-pro",
            ],
            Self::Custom => &["default", "llama3.3", "qwen2.5:32b"],
            Self::CodexCli => &["gpt-6-astra", "gpt-6.1-sol", "o3"],
            Self::ClaudeCli => &["claude-opus-5-5", "claude-sonnet-4-5", "opus", "sonnet"],
        }
    }

    #[must_use]
    pub const fn default_binary(self) -> Option<&'static str> {
        match self {
            Self::ClaudeCli => Some("claude"),
            Self::CodexCli => Some("codex"),
            Self::OpenAi | Self::Anthropic | Self::Gemini | Self::OpenRouter | Self::Custom => None,
        }
    }

    #[must_use]
    pub const fn is_cli_exec(self) -> bool {
        matches!(self, Self::ClaudeCli | Self::CodexCli)
    }

    #[must_use]
    pub const fn transport(self) -> ExecutionTransport {
        if self.is_cli_exec() {
            ExecutionTransport::HarnessExec
        } else {
            ExecutionTransport::ApiKey
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExecutionTransport {
    ApiKey,
    HarnessExec,
}

impl ExecutionTransport {
    pub const ALL: &'static [Self] = &[Self::ApiKey, Self::HarnessExec];

    pub const API_KEY_PROVIDERS: &'static [ProviderId] = &[
        ProviderId::OpenAi,
        ProviderId::Anthropic,
        ProviderId::Gemini,
        ProviderId::OpenRouter,
        ProviderId::Custom,
    ];

    pub const HARNESS_EXEC_PROVIDERS: &'static [ProviderId] =
        &[ProviderId::CodexCli, ProviderId::ClaudeCli];

    pub fn parse_label(raw: &str) -> CoreResult<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "api-key" | "api_key" | "apikey" | "api" | "http" => Ok(Self::ApiKey),
            "harness-exec" | "harness_exec" | "harness" | "cli-exec" | "cli_exec" | "cli"
            | "exec" => Ok(Self::HarnessExec),
            other => Err(CoreError::Usage(format!(
                "unknown transport '{other}'; choose api-key or harness-exec"
            ))),
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ApiKey => "api-key",
            Self::HarnessExec => "harness-exec",
        }
    }

    #[must_use]
    pub const fn display_label(self) -> &'static str {
        match self {
            Self::ApiKey => "API key (direct HTTP API)",
            Self::HarnessExec => "Harness CLI exec (codex exec / claude -p)",
        }
    }

    #[must_use]
    pub const fn providers(self) -> &'static [ProviderId] {
        match self {
            Self::ApiKey => Self::API_KEY_PROVIDERS,
            Self::HarnessExec => Self::HARNESS_EXEC_PROVIDERS,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelRoute {
    pub transport: ExecutionTransport,
    pub provider: ProviderId,
    pub model: String,
    #[serde(default)]
    pub thinking_level: ThinkingLevel,
}

impl ModelRoute {
    pub fn new(
        transport: ExecutionTransport,
        provider: ProviderId,
        model: String,
        thinking_level: ThinkingLevel,
    ) -> CoreResult<Self> {
        let route = Self {
            transport,
            provider,
            model: model.trim().to_string(),
            thinking_level,
        };
        route.validate()?;
        Ok(route)
    }

    pub fn validate(&self) -> CoreResult<()> {
        if self.model.trim().is_empty() {
            return Err(CoreError::Usage("route model must not be empty".into()));
        }
        let expected = self.provider.transport();
        if self.transport != expected {
            return Err(CoreError::Usage(format!(
                "provider '{}' uses transport '{}', not '{}'",
                self.provider.as_str(),
                expected.as_str(),
                self.transport.as_str()
            )));
        }
        Ok(())
    }
}

#[must_use]
pub fn format_priority_label(index: usize) -> String {
    match index {
        0 => "Primary".into(),
        1 => "Secondary".into(),
        2 => "Tertiary".into(),
        other => format!("#{}", other + 1),
    }
}

pub fn parse_priority_index(raw: &str) -> CoreResult<usize> {
    let normalized = raw.trim().to_ascii_lowercase();
    let stripped = normalized.strip_prefix('#').unwrap_or(&normalized);
    match stripped {
        "primary" => Ok(0),
        "secondary" => Ok(1),
        "tertiary" => Ok(2),
        digits => {
            let one_based = digits.parse::<usize>().map_err(|_| {
                CoreError::Usage(format!(
                    "invalid priority '{raw}'; use primary, secondary, tertiary, or a positive integer (1, 2, 3, ...)"
                ))
            })?;
            one_based
                .checked_sub(1)
                .ok_or_else(|| CoreError::Usage("priority must be at least 1 (Primary)".into()))
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThinkingLevel {
    Off,
    Minimal,
    Low,
    #[default]
    Medium,
    High,
    Xhigh,
    Max,
}

impl ThinkingLevel {
    pub const ALL: &'static [Self] = &[
        Self::Off,
        Self::Minimal,
        Self::Low,
        Self::Medium,
        Self::High,
        Self::Xhigh,
        Self::Max,
    ];

    pub fn parse_label(raw: &str) -> CoreResult<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" | "none" | "0" => Ok(Self::Off),
            "minimal" | "min" => Ok(Self::Minimal),
            "low" => Ok(Self::Low),
            "medium" | "med" => Ok(Self::Medium),
            "high" => Ok(Self::High),
            "xhigh" | "extra-high" | "extra_high" => Ok(Self::Xhigh),
            "max" => Ok(Self::Max),
            other => Err(CoreError::Usage(format!(
                "unknown thinking level '{other}'; choose off, minimal, low, medium, high, xhigh, or max"
            ))),
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
        }
    }

    #[must_use]
    pub const fn as_openai_effort(self) -> Option<&'static str> {
        match self {
            Self::Off => None,
            Self::Minimal => Some("minimal"),
            Self::Low => Some("low"),
            Self::Medium => Some("medium"),
            Self::High => Some("high"),
            Self::Xhigh | Self::Max => Some("xhigh"),
        }
    }

    #[must_use]
    pub const fn as_openai_compat_effort(self) -> Option<&'static str> {
        match self {
            Self::Off => None,
            Self::Minimal => Some("minimal"),
            Self::Low => Some("low"),
            Self::Medium => Some("medium"),
            Self::High | Self::Xhigh | Self::Max => Some("high"),
        }
    }

    #[must_use]
    pub const fn as_codex_effort(self) -> Option<&'static str> {
        match self {
            Self::Off => None,
            Self::Minimal => Some("minimal"),
            Self::Low => Some("low"),
            Self::Medium => Some("medium"),
            Self::High => Some("high"),
            Self::Xhigh => Some("xhigh"),
            Self::Max => Some("max"),
        }
    }

    #[must_use]
    pub const fn as_claude_effort(self) -> Option<&'static str> {
        match self {
            Self::Off => None,
            Self::Minimal | Self::Low => Some("low"),
            Self::Medium => Some("medium"),
            Self::High => Some("high"),
            Self::Xhigh => Some("xhigh"),
            Self::Max => Some("max"),
        }
    }

    #[must_use]
    pub const fn as_anthropic_budget_tokens(self) -> Option<u32> {
        match self {
            Self::Off => None,
            Self::Minimal => Some(1_024),
            Self::Low => Some(2_048),
            Self::Medium => Some(8_192),
            Self::High => Some(16_384),
            Self::Xhigh => Some(24_576),
            Self::Max => Some(32_768),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ApprovalMode {
    ReadOnly,
    #[default]
    Ask,
    Auto,
}

impl ApprovalMode {
    pub const ALL: &'static [Self] = &[Self::ReadOnly, Self::Ask, Self::Auto];

    pub fn parse_label(raw: &str) -> CoreResult<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "read-only" | "readonly" | "read_only" | "ro" => Ok(Self::ReadOnly),
            "ask" | "confirm" | "manual" => Ok(Self::Ask),
            "auto" => Ok(Self::Auto),
            other => Err(CoreError::Usage(format!(
                "unknown approval mode '{other}'; choose read-only, ask, or auto"
            ))),
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read-only",
            Self::Ask => "ask",
            Self::Auto => "auto",
        }
    }

    #[must_use]
    pub const fn describe(self) -> &'static str {
        match self {
            Self::ReadOnly => "Read files and list folders only; block edits and shell commands",
            Self::Ask => "Prompt before every file write, edit, and shell command",
            Self::Auto => {
                "Run normal file edits and shell commands automatically (safety gates stay active)"
            }
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UpdateMode {
    #[default]
    Auto,
    Ask,
    Off,
}

impl UpdateMode {
    pub const ALL: &'static [Self] = &[Self::Auto, Self::Ask, Self::Off];

    pub fn parse_label(raw: &str) -> CoreResult<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "ask" | "prompt" | "confirm" => Ok(Self::Ask),
            "off" | "disabled" | "none" | "manual" => Ok(Self::Off),
            other => Err(CoreError::Usage(format!(
                "unknown update mode '{other}'; choose auto, ask, or off"
            ))),
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Ask => "ask",
            Self::Off => "off",
        }
    }

    #[must_use]
    pub const fn describe(self) -> &'static str {
        match self {
            Self::Auto => "Download, verify, and install updates automatically in the background",
            Self::Ask => "Check for updates and confirm interactively before replacing the binary",
            Self::Off => "Skip automatic update checks (manual exactory update remains available)",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_level: Option<ThinkingLevel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_version: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentProfile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<ProviderId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_level: Option<ThinkingLevel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_mode: Option<ApprovalMode>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub routes: Vec<ModelRoute>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZenodoCreator {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub affiliation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orcid: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZenodoSettings {
    #[serde(default)]
    pub default_environment: ZenodoEnvironment,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox_api_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub production_api_url: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub default_creators: Vec<ZenodoCreator>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_license: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_community: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_upload_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_access_right: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub default_keywords: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contact_email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orcid_id: Option<String>,
}

fn default_schema_version() -> u32 {
    CONFIG_SCHEMA_VERSION
}

fn default_agent_field() -> String {
    DEFAULT_AGENT_NAME.to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default = "default_schema_version")]
    pub version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_provider: Option<ProviderId>,
    #[serde(default = "default_agent_field")]
    pub default_agent: String,
    #[serde(default)]
    pub approval_mode: ApprovalMode,
    #[serde(default)]
    pub update_mode: UpdateMode,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub providers: BTreeMap<String, ProviderSettings>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub agents: BTreeMap<String, AgentProfile>,
    #[serde(default)]
    pub zenodo: ZenodoSettings,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            version: CONFIG_SCHEMA_VERSION,
            api_base_url: None,
            default_provider: None,
            default_agent: DEFAULT_AGENT_NAME.to_string(),
            approval_mode: ApprovalMode::Ask,
            update_mode: UpdateMode::Auto,
            providers: BTreeMap::new(),
            agents: BTreeMap::new(),
            zenodo: ZenodoSettings::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ResolvedAgentSettings {
    pub agent_name: String,
    pub transport: Option<ExecutionTransport>,
    pub provider: Option<ProviderId>,
    pub model: Option<String>,
    pub thinking_level: ThinkingLevel,
    pub approval_mode: ApprovalMode,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub routes: Vec<ModelRoute>,
    pub base_url: Option<String>,
    pub binary: Option<String>,
    pub api_version: Option<String>,
    #[serde(skip_serializing)]
    pub provider_settings: BTreeMap<String, ProviderSettings>,
}

pub fn validate_agent_name(raw: &str) -> CoreResult<String> {
    let normalized = raw.trim().to_ascii_lowercase();
    if normalized.is_empty() || normalized.len() > MAX_AGENT_NAME_LEN {
        return Err(CoreError::Usage(format!(
            "agent name must be 1..={MAX_AGENT_NAME_LEN} lowercase ASCII letters, digits, hyphens, or underscores"
        )));
    }
    let is_valid = normalized.bytes().enumerate().all(|(idx, b)| match b {
        b'a'..=b'z' | b'0'..=b'9' => true,
        b'-' | b'_' => idx > 0,
        _ => false,
    });
    if !is_valid {
        return Err(CoreError::Usage(format!(
            "invalid agent name '{raw}'; start with a letter or digit and use only a-z, 0-9, '-', or '_'"
        )));
    }
    Ok(normalized)
}

fn validate_optional_url(label: &str, value: Option<&str>) -> CoreResult<()> {
    if let Some(raw) = value {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            ApiBaseUrl::parse(trimmed)
                .map_err(|_| CoreError::Usage(format!("invalid URL for {label}: {trimmed}")))?;
        }
    }
    Ok(())
}

pub fn validate_app_config(config: &AppConfig) -> CoreResult<()> {
    if config.version != CONFIG_SCHEMA_VERSION {
        return Err(CoreError::Validation(format!(
            "unsupported config schema version {}; expected {CONFIG_SCHEMA_VERSION}",
            config.version
        )));
    }
    validate_agent_name(&config.default_agent)?;
    validate_optional_url("api_base_url", config.api_base_url.as_deref())?;
    validate_optional_url(
        "zenodo.sandbox_api_url",
        config.zenodo.sandbox_api_url.as_deref(),
    )?;
    validate_optional_url(
        "zenodo.production_api_url",
        config.zenodo.production_api_url.as_deref(),
    )?;
    for (provider_key, entry) in &config.providers {
        ProviderId::parse_label(provider_key)?;
        validate_optional_url(
            &format!("providers.{provider_key}.base_url"),
            entry.base_url.as_deref(),
        )?;
    }
    for (agent_name, profile) in &config.agents {
        validate_agent_name(agent_name)?;
        for route in &profile.routes {
            route.validate()?;
        }
    }
    Ok(())
}

pub fn load_app_config(path: &Path) -> CoreResult<AppConfig> {
    let bytes = match read_regular_file_capped(path, MAX_CONFIG_FILE_BYTES) {
        Ok(data) => data,
        Err(CoreError::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => {
            return Ok(AppConfig::default());
        }
        Err(err) => return Err(err),
    };
    let config: AppConfig = serde_json::from_slice(&bytes)
        .map_err(|e| CoreError::Json(format!("failed to parse {}: {e}", path.display())))?;
    validate_app_config(&config)?;
    Ok(config)
}

pub fn save_app_config(path: &Path, config: &AppConfig) -> CoreResult<()> {
    validate_app_config(config)?;
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        ensure_private_dir(parent)?;
    }
    let mut rendered = serde_json::to_string_pretty(config)
        .map_err(|e| CoreError::Json(format!("failed to serialize config: {e}")))?;
    rendered.push('\n');
    write_atomic_bytes(path, rendered.as_bytes(), true)
}

fn sync_legacy_agent_fields(config: &mut AppConfig, agent_name: &str) {
    let first = config
        .agents
        .get(agent_name)
        .and_then(|profile| profile.routes.first().cloned());
    if let Some(profile) = config.agents.get_mut(agent_name) {
        if let Some(ref primary) = first {
            profile.provider = Some(primary.provider);
            profile.model = Some(primary.model.clone());
            profile.thinking_level = Some(primary.thinking_level);
        } else {
            profile.provider = None;
            profile.model = None;
            profile.thinking_level = None;
        }
    }
    if agent_name == DEFAULT_AGENT_NAME {
        config.default_provider = first.map(|route| route.provider);
    }
}

fn ensure_legacy_route_seeded(config: &mut AppConfig, agent_name: &str) {
    let existing_legacy = config.agents.get(agent_name).and_then(|profile| {
        if !profile.routes.is_empty() {
            return None;
        }
        let provider = profile.provider?;
        let provider_cfg = config.providers.get(provider.as_str());
        let model = profile
            .model
            .clone()
            .or_else(|| provider_cfg.and_then(|p| p.default_model.clone()))
            .unwrap_or_else(|| provider.default_model().to_string());
        let thinking = profile
            .thinking_level
            .or_else(|| provider_cfg.and_then(|p| p.thinking_level))
            .unwrap_or_default();
        Some(ModelRoute {
            transport: provider.transport(),
            provider,
            model,
            thinking_level: thinking,
        })
    });
    if let Some(route) = existing_legacy
        && let Some(profile) = config.agents.get_mut(agent_name)
    {
        profile.routes.push(route);
    }
}

pub fn upsert_agent_route(
    config: &mut AppConfig,
    raw_agent: &str,
    index: Option<usize>,
    route: ModelRoute,
) -> CoreResult<usize> {
    let agent_name = validate_agent_name(raw_agent)?;
    route.validate()?;
    ensure_legacy_route_seeded(config, &agent_name);
    let profile = config.agents.entry(agent_name.clone()).or_default();
    let placed_at = match index {
        None => {
            profile.routes.push(route);
            profile.routes.len() - 1
        }
        Some(idx) if idx < profile.routes.len() => {
            profile.routes[idx] = route;
            idx
        }
        Some(idx) if idx == profile.routes.len() => {
            profile.routes.push(route);
            idx
        }
        Some(idx) => {
            return Err(CoreError::Usage(format!(
                "priority {} skips empty slot(s); agent '{}' currently has {} route(s) (next valid slot is {})",
                idx + 1,
                agent_name,
                profile.routes.len(),
                profile.routes.len() + 1
            )));
        }
    };
    sync_legacy_agent_fields(config, &agent_name);
    Ok(placed_at)
}

pub fn move_agent_route(
    config: &mut AppConfig,
    raw_agent: &str,
    from: usize,
    to: usize,
) -> CoreResult<()> {
    let agent_name = validate_agent_name(raw_agent)?;
    ensure_legacy_route_seeded(config, &agent_name);
    let len = config
        .agents
        .get(&agent_name)
        .map_or(0, |profile| profile.routes.len());
    if len == 0 || from >= len || to >= len {
        return Err(CoreError::Usage(format!(
            "priority out of range for agent '{}' ({len} configured route(s))",
            agent_name
        )));
    }
    if let Some(profile) = config.agents.get_mut(&agent_name) {
        let item = profile.routes.remove(from);
        profile.routes.insert(to, item);
    }
    sync_legacy_agent_fields(config, &agent_name);
    Ok(())
}

pub fn remove_agent_route(
    config: &mut AppConfig,
    raw_agent: &str,
    index: usize,
) -> CoreResult<ModelRoute> {
    let agent_name = validate_agent_name(raw_agent)?;
    ensure_legacy_route_seeded(config, &agent_name);
    let len = config
        .agents
        .get(&agent_name)
        .map_or(0, |profile| profile.routes.len());
    if index >= len {
        return Err(CoreError::Usage(format!(
            "no route at priority {} for agent '{}' ({len} configured route(s))",
            index + 1,
            agent_name
        )));
    }
    let removed = config
        .agents
        .get_mut(&agent_name)
        .map(|profile| profile.routes.remove(index))
        .ok_or_else(|| CoreError::Usage(format!("agent '{agent_name}' not found")))?;
    sync_legacy_agent_fields(config, &agent_name);
    Ok(removed)
}

#[must_use]
pub fn effective_agent_routes(config: &AppConfig, agent_name: &str) -> Vec<ModelRoute> {
    let profile = config.agents.get(agent_name);
    if let Some(prof) = profile
        && !prof.routes.is_empty()
    {
        return prof.routes.clone();
    }
    let fallback_provider = profile
        .and_then(|p| p.provider)
        .or_else(|| {
            config
                .agents
                .get(DEFAULT_AGENT_NAME)
                .and_then(|p| p.routes.first().map(|r| r.provider).or(p.provider))
        })
        .or(config.default_provider);
    if profile.is_none_or(|p| p.provider.is_none())
        && let Some(default_prof) = config.agents.get(DEFAULT_AGENT_NAME)
        && !default_prof.routes.is_empty()
    {
        return default_prof.routes.clone();
    }
    let Some(provider) = fallback_provider else {
        return Vec::new();
    };
    let provider_cfg = config.providers.get(provider.as_str());
    let model = profile
        .and_then(|p| p.model.clone())
        .or_else(|| provider_cfg.and_then(|p| p.default_model.clone()))
        .unwrap_or_else(|| provider.default_model().to_string());
    let thinking_level = profile
        .and_then(|p| p.thinking_level)
        .or_else(|| provider_cfg.and_then(|p| p.thinking_level))
        .unwrap_or_default();
    vec![ModelRoute {
        transport: provider.transport(),
        provider,
        model,
        thinking_level,
    }]
}

#[must_use]
pub fn resolve_agent_settings(
    config: &AppConfig,
    agent_override: Option<&str>,
    provider_override: Option<ProviderId>,
    model_override: Option<&str>,
    thinking_override: Option<ThinkingLevel>,
    approval_override: Option<ApprovalMode>,
) -> ResolvedAgentSettings {
    let agent_name = agent_override
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| config.default_agent.clone());
    let profile = config.agents.get(&agent_name);
    let mut routes = effective_agent_routes(config, &agent_name);
    let has_model_override = model_override.is_some_and(|s| !s.trim().is_empty());

    let primary_from_routes = routes.first().cloned();
    let provider = provider_override.or_else(|| primary_from_routes.as_ref().map(|r| r.provider));
    let provider_cfg = provider.and_then(|p| config.providers.get(p.as_str()));

    let model = model_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            if provider_override.is_some()
                && primary_from_routes
                    .as_ref()
                    .is_some_and(|r| Some(r.provider) != provider_override)
            {
                provider_cfg.and_then(|p| p.default_model.clone())
            } else {
                primary_from_routes.as_ref().map(|r| r.model.clone())
            }
        });
    let thinking_level = thinking_override
        .or_else(|| primary_from_routes.as_ref().map(|r| r.thinking_level))
        .or_else(|| provider_cfg.and_then(|p| p.thinking_level))
        .unwrap_or_default();
    let approval_mode = approval_override
        .or_else(|| profile.and_then(|p| p.approval_mode))
        .unwrap_or(config.approval_mode);

    if let Some(active_provider) = provider
        && (provider_override.is_some() || has_model_override || thinking_override.is_some())
    {
        let override_route = ModelRoute {
            transport: active_provider.transport(),
            provider: active_provider,
            model: model
                .clone()
                .unwrap_or_else(|| active_provider.default_model().to_string()),
            thinking_level,
        };
        if let Some(first) = routes.first_mut()
            && first.provider == active_provider
        {
            *first = override_route;
        } else {
            routes.insert(0, override_route);
        }
    }

    ResolvedAgentSettings {
        agent_name,
        transport: provider.map(ProviderId::transport),
        provider,
        model,
        thinking_level,
        approval_mode,
        routes,
        base_url: provider_cfg.and_then(|p| p.base_url.clone()),
        binary: provider_cfg.and_then(|p| p.binary.clone()),
        api_version: provider_cfg.and_then(|p| p.api_version.clone()),
        provider_settings: config.providers.clone(),
    }
}

#[must_use]
pub fn format_zenodo_creator_names(settings: &ZenodoSettings) -> Vec<String> {
    settings
        .default_creators
        .iter()
        .map(|c| c.name.trim().to_string())
        .filter(|n| !n.is_empty())
        .collect()
}

#[must_use]
pub fn describe_agent_role(agent_name: &str) -> &'static str {
    match agent_name {
        "default" => "General interactive workspace session",
        "research" => "Study orchestration, cohorts, and literature review",
        "math" => "Math solver attacks and open-problem conjecturing",
        "writer" => "Paper drafting, citation checks, and Zenodo deposit",
        "reviewer" => "Independent evaluation and paper verification",
        _ => "Custom user-defined agent profile",
    }
}

#[cfg(test)]
mod update_mode_tests {
    use super::*;

    #[test]
    fn parses_update_mode_labels_and_defaults_missing_config_field_to_auto() -> CoreResult<()> {
        assert_eq!(UpdateMode::default(), UpdateMode::Auto);
        assert_eq!(UpdateMode::parse_label("auto")?, UpdateMode::Auto);
        assert_eq!(UpdateMode::parse_label("ask")?, UpdateMode::Ask);
        assert_eq!(UpdateMode::parse_label("prompt")?, UpdateMode::Ask);
        assert_eq!(UpdateMode::parse_label("CONFIRM")?, UpdateMode::Ask);
        assert_eq!(UpdateMode::parse_label("off")?, UpdateMode::Off);
        assert_eq!(UpdateMode::parse_label("disabled")?, UpdateMode::Off);
        assert_eq!(UpdateMode::parse_label("none")?, UpdateMode::Off);
        assert_eq!(UpdateMode::parse_label("manual")?, UpdateMode::Off);
        assert_eq!(UpdateMode::Auto.as_str(), "auto");
        assert_eq!(UpdateMode::Ask.as_str(), "ask");
        assert_eq!(UpdateMode::Off.as_str(), "off");
        assert!(UpdateMode::parse_label("weekly").is_err());

        let legacy_json = r#"{"version":1,"default_agent":"default","approval_mode":"ask"}"#;
        let parsed: AppConfig = serde_json::from_str(legacy_json)
            .map_err(|e| CoreError::Json(e.to_string()))?;
        assert_eq!(parsed.version, CONFIG_SCHEMA_VERSION);
        assert_eq!(parsed.update_mode, UpdateMode::Auto);
        assert_eq!(AppConfig::default().update_mode, UpdateMode::Auto);

        let serialized =
            serde_json::to_value(&parsed).map_err(|e| CoreError::Json(e.to_string()))?;
        assert_eq!(serialized.get("update_mode").and_then(|v| v.as_str()), Some("auto"));
        Ok(())
    }
}
