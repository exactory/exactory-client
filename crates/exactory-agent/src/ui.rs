use std::collections::BTreeSet;
use std::io::{self, Write};
use std::path::Path;

use console::{Style, Term};
use dialoguer::Confirm;
use exactory_core::CLI_VERSION_STR;
use exactory_core::assets::compute_constitution_sha256;
use exactory_core::config::ApiBaseUrl;
use exactory_core::credentials::{WhoamiStatus, inspect_whoami};
use exactory_core::draft::ZenodoEnvironment;
use exactory_core::error::{CoreError, CoreResult};
use exactory_core::settings::{
    AppConfig, ApprovalMode, CANONICAL_AGENT_NAMES, ModelRoute, ProviderId, ThinkingLevel,
    UpdateMode, ZenodoSettings, describe_agent_role, effective_agent_routes, format_priority_label,
    resolve_agent_settings,
};
use exactory_core::vault::{SecretSource, SecretStatus};

use crate::probe::{
    ConnectionProbeReport, ProbeStatus, ProbeTarget, ProbeTransport, inspect_quick_status,
};
use crate::provider::{
    ToolCall, is_loopback_base_url, resolve_executable_path, resolve_provider_secret,
};
use crate::tools::ApprovalReply;

const LOGO_LINES: &[&str] = &[
    "  ▄█████ ██  ██  █████   ██████ ██████  █████  ██████  ██  ██",
    "  ██▄▄   ▀████▀ ██▄▄▄██ ██        ██   ██   ██ ██   ██ ▀████▀",
    "  ██▀▀   ▄████▄ ██▀▀▀██ ██        ██   ██   ██ ██████    ██  ",
    "  ▀█████ ██  ██ ██   ██  ██████   ██    █████  ██   ██   ██  ",
];

const MAX_APPROVAL_PREVIEW_CHARS: usize = 320;

pub struct BannerState<'a> {
    pub cwd: &'a Path,
    pub api_base_url: &'a ApiBaseUrl,
    pub config: &'a AppConfig,
    pub credentials_path: &'a Path,
    pub secrets_path: &'a Path,
    pub active_agent: &'a str,
    pub active_provider: Option<ProviderId>,
    pub active_model: Option<&'a str>,
    pub active_source: SecretSource,
    pub thinking_level: ThinkingLevel,
    pub approval_mode: ApprovalMode,
    pub update_mode: UpdateMode,
    pub update_notice: Option<&'a str>,
    pub active_routes: &'a [ModelRoute],
    pub active_skill: Option<&'a str>,
}

#[must_use]
pub fn format_logo() -> String {
    let palette = [
        Style::new().cyan().bright().bold(),
        Style::new().cyan().bold(),
        Style::new().blue().bright().bold(),
        Style::new().blue().bold(),
    ];
    let mut out = String::new();
    for (idx, line) in LOGO_LINES.iter().enumerate() {
        let style = &palette[idx.min(palette.len() - 1)];
        out.push_str(&format!("{}\n", style.apply_to(line)));
    }
    out
}

#[must_use]
pub fn shorten_home_path(path: &Path) -> String {
    let raw = path.display().to_string();
    if let Some(home) = std::env::var_os("HOME").map(|h| h.to_string_lossy().into_owned())
        && !home.is_empty()
        && let Some(rest) = raw.strip_prefix(&home)
    {
        if rest.is_empty() {
            return "~".into();
        }
        if rest.starts_with('/') {
            return format!("~{rest}");
        }
    }
    raw
}

#[must_use]
pub fn format_approval_badge(mode: ApprovalMode) -> String {
    match mode {
        ApprovalMode::ReadOnly => Style::new().cyan().bold().apply_to("READ-ONLY").to_string(),
        ApprovalMode::Ask => Style::new()
            .yellow()
            .bold()
            .apply_to("ASK (confirm edits & bash)")
            .to_string(),
        ApprovalMode::Auto => Style::new()
            .green()
            .bold()
            .apply_to("AUTO (safety gates active)")
            .to_string(),
    }
}

#[must_use]
pub fn format_update_mode_badge(mode: UpdateMode) -> String {
    match mode {
        UpdateMode::Auto => Style::new()
            .green()
            .bold()
            .apply_to("AUTO (background self-update)")
            .to_string(),
        UpdateMode::Ask => Style::new()
            .yellow()
            .bold()
            .apply_to("ASK (confirm before replacing)")
            .to_string(),
        UpdateMode::Off => Style::new().dim().apply_to("OFF (manual only)").to_string(),
    }
}

pub fn prompt_update_confirmation(prompt: &str, default_yes: bool) -> CoreResult<bool> {
    Confirm::new()
        .with_prompt(prompt)
        .default(default_yes)
        .interact_on(&Term::stderr())
        .map_err(|e| CoreError::Validation(format!("failed reading confirmation prompt: {e}")))
}

#[must_use]
pub fn format_status_tag(status: ProbeStatus) -> String {
    match status {
        ProbeStatus::Connected => Style::new()
            .green()
            .bold()
            .apply_to("● connected    ")
            .to_string(),
        ProbeStatus::Configured => Style::new().cyan().apply_to("◐ configured   ").to_string(),
        ProbeStatus::Unconfigured => Style::new().dim().apply_to("○ unconfigured ").to_string(),
        ProbeStatus::AuthFailed => Style::new()
            .red()
            .bold()
            .apply_to("✕ auth failed  ")
            .to_string(),
        ProbeStatus::NotInstalled => Style::new().dim().apply_to("✕ not installed").to_string(),
        ProbeStatus::TimedOut => Style::new()
            .yellow()
            .bold()
            .apply_to("▲ timed out    ")
            .to_string(),
        ProbeStatus::Failed => Style::new()
            .red()
            .bold()
            .apply_to("✕ failed       ")
            .to_string(),
    }
}

#[must_use]
pub fn describe_provider_readiness(
    kind: ProviderId,
    config: &AppConfig,
    vault_path: &Path,
) -> (bool, String) {
    if kind.is_cli_exec() {
        let binary = config
            .providers
            .get(kind.as_str())
            .and_then(|p| p.binary.as_deref())
            .or_else(|| kind.default_binary())
            .unwrap_or(kind.as_str());
        return if resolve_executable_path(binary).is_some() {
            (true, "installed".into())
        } else {
            (false, format!("missing '{binary}'"))
        };
    }
    let base_url = config
        .providers
        .get(kind.as_str())
        .and_then(|p| p.base_url.as_deref())
        .or_else(|| kind.default_base_url());
    match resolve_provider_secret(kind, Some(vault_path)) {
        Ok((Some(_), src)) => (true, format!("key: {}", src.as_str())),
        Ok((None, _)) => {
            if base_url.is_some_and(is_loopback_base_url) {
                (true, "local loopback".into())
            } else if base_url.is_none() {
                (false, "no base_url".into())
            } else {
                (false, "key unset".into())
            }
        }
        Err(_) => (false, "vault error".into()),
    }
}

#[must_use]
pub fn render_startup_banner(state: &BannerState<'_>) -> String {
    let dim = Style::new().dim();
    let label = Style::new().white().dim();
    let strong = Style::new().white().bright().bold();
    let green_dot = Style::new().green().apply_to("●").to_string();
    let dim_dot = Style::new().dim().apply_to("○").to_string();

    let sha = compute_constitution_sha256();
    let short_sha: String = sha.chars().take(12).collect();
    let env_key = std::env::var("EXACTORY_API_KEY").ok();
    let account_text = match inspect_whoami(env_key.as_deref(), state.credentials_path) {
        WhoamiStatus::Environment => format!(
            "{green_dot} signed in {} {}",
            dim.apply_to("(environment)"),
            dim.apply_to(state.api_base_url.as_str())
        ),
        WhoamiStatus::File { email, .. } => {
            let who = if email.is_empty() {
                "credentials file".to_string()
            } else {
                email
            };
            format!("{green_dot} {who} {}", dim.apply_to("(saved)"))
        }
        WhoamiStatus::None => format!(
            "{dim_dot} signed out {}",
            Style::new().yellow().apply_to("run /exactory or /setup")
        ),
    };

    let model_text = match (state.active_provider, state.active_model) {
        (Some(kind), Some(model)) => {
            let transport_tag = if kind.is_cli_exec() {
                kind.transport().as_str().to_string()
            } else {
                format!(
                    "{} · {}",
                    kind.transport().as_str(),
                    state.active_source.as_str()
                )
            };
            format!(
                "{} {} {} {} {} {}",
                strong.apply_to(kind.as_str()),
                dim.apply_to("·"),
                strong.apply_to(model),
                dim.apply_to("·"),
                Style::new()
                    .magenta()
                    .apply_to(format!("thinking:{}", state.thinking_level.as_str())),
                Style::new().cyan().apply_to(format!("[{transport_tag}]")),
            )
        }
        _ => Style::new()
            .yellow()
            .apply_to("unconfigured  (run /setup or /routes to configure API key or harness exec)")
            .to_string(),
    };

    let routes_text = if state.active_routes.len() > 1 {
        let chain: Vec<String> = state
            .active_routes
            .iter()
            .enumerate()
            .map(|(idx, route)| {
                format!(
                    "{}: {}/{} ({}, {})",
                    format_priority_label(idx),
                    route.provider.as_str(),
                    route.model,
                    route.thinking_level.as_str(),
                    route.transport.as_str()
                )
            })
            .collect();
        Some(chain.join(" -> "))
    } else {
        None
    };

    let agent_text = match state.active_skill {
        Some(skill) => format!(
            "{}  {}",
            strong.apply_to(state.active_agent),
            Style::new().cyan().apply_to(format!("[skill:{skill}]"))
        ),
        None => format!(
            "{}  {}",
            strong.apply_to(state.active_agent),
            dim.apply_to(describe_agent_role(state.active_agent))
        ),
    };

    let mut provider_dots = Vec::with_capacity(ProviderId::ALL.len());
    for kind in ProviderId::ALL {
        let report = inspect_quick_status(
            ProbeTarget::Provider(*kind),
            state.config,
            state.credentials_path,
            state.secrets_path,
            state.api_base_url,
        );
        let ready = matches!(
            report.status,
            ProbeStatus::Configured | ProbeStatus::Connected
        );
        let dot = if ready { &green_dot } else { &dim_dot };
        let name = if ready {
            kind.as_str().to_string()
        } else {
            dim.apply_to(kind.as_str()).to_string()
        };
        provider_dots.push(format!("{dot} {name}"));
    }

    let z_sbx = inspect_quick_status(
        ProbeTarget::Zenodo(ZenodoEnvironment::Sandbox),
        state.config,
        state.credentials_path,
        state.secrets_path,
        state.api_base_url,
    );
    let z_prod = inspect_quick_status(
        ProbeTarget::Zenodo(ZenodoEnvironment::Production),
        state.config,
        state.credentials_path,
        state.secrets_path,
        state.api_base_url,
    );
    let sbx_dot = if z_sbx.status == ProbeStatus::Configured {
        &green_dot
    } else {
        &dim_dot
    };
    let prod_dot = if z_prod.status == ProbeStatus::Configured {
        &green_dot
    } else {
        &dim_dot
    };
    let zenodo_text = format!(
        "{sbx_dot} sandbox  {prod_dot} production  {}",
        dim.apply_to(format!(
            "(default: {})",
            state.config.zenodo.default_environment.as_str()
        ))
    );

    let rule = dim.apply_to("─".repeat(66));
    let bar = dim.apply_to("│");
    let mut out = String::new();
    out.push('\n');
    out.push_str(&format_logo());
    out.push_str(&format!(
        "  {}\n",
        dim.apply_to(format!(
            "standalone research cli · v{CLI_VERSION_STR} · constitution sha256:{short_sha}"
        ))
    ));
    if let Some(notice) = state.update_notice {
        out.push_str(&format!(
            "  {}\n",
            Style::new().green().dim().apply_to(notice)
        ));
    }
    out.push('\n');
    out.push_str(&format!(
        "  {}{}\n",
        dim.apply_to("╭─ session "),
        dim.apply_to("─".repeat(56))
    ));
    out.push_str(&format!(
        "  {bar} {:<11} {}\n",
        label.apply_to("workspace"),
        shorten_home_path(state.cwd)
    ));
    out.push_str(&format!(
        "  {bar} {:<11} {agent_text}\n",
        label.apply_to("agent")
    ));
    out.push_str(&format!(
        "  {bar} {:<11} {model_text}\n",
        label.apply_to("model")
    ));
    if let Some(chain) = routes_text {
        out.push_str(&format!(
            "  {bar} {:<11} {}\n",
            label.apply_to("routes"),
            dim.apply_to(chain)
        ));
    }
    out.push_str(&format!(
        "  {bar} {:<11} {}\n",
        label.apply_to("approval"),
        format_approval_badge(state.approval_mode)
    ));
    out.push_str(&format!(
        "  {bar} {:<11} {}\n",
        label.apply_to("update"),
        format_update_mode_badge(state.update_mode)
    ));
    out.push_str(&format!(
        "  {bar} {:<11} {account_text}\n",
        label.apply_to("exactory")
    ));
    out.push_str(&format!(
        "  {bar} {:<11} {zenodo_text}\n",
        label.apply_to("zenodo")
    ));
    out.push_str(&format!(
        "  {bar} {:<11} {}\n",
        label.apply_to("providers"),
        provider_dots.join("  ")
    ));
    out.push_str(&format!("  {}{}\n", dim.apply_to("╰"), rule));
    out.push_str(&format!(
        "  {}\n\n",
        dim.apply_to(
            "/setup  /routes  /connect  /keys  /provider  /model  /thinking  /agent  /mode  /auto  /update  /exactory  /zenodo  /help"
        )
    ));
    out
}

#[must_use]
pub fn render_agent_routes_table(
    config: &AppConfig,
    agent_name: &str,
    vault_path: &Path,
) -> String {
    let dim = Style::new().dim();
    let header = Style::new().white().bright().bold();
    let routes = effective_agent_routes(config, agent_name);
    let mut out = String::new();
    out.push_str(&format!(
        "  {:<11} {:<14} {:<12} {:<24} {:<10} {}\n",
        header.apply_to("PRIORITY"),
        header.apply_to("TRANSPORT"),
        header.apply_to("PROVIDER"),
        header.apply_to("MODEL"),
        header.apply_to("THINKING"),
        header.apply_to("STATE")
    ));
    out.push_str(&format!("  {}\n", dim.apply_to("─".repeat(92))));
    if routes.is_empty() {
        out.push_str(&format!(
            "  {}\n",
            dim.apply_to("(no routes configured; falls back to auto-detection)")
        ));
        return out;
    }
    for (idx, route) in routes.iter().enumerate() {
        let (ready, detail) = describe_provider_readiness(route.provider, config, vault_path);
        let state = if ready {
            format!(
                "{} {}",
                Style::new().green().bold().apply_to("●"),
                dim.apply_to(detail)
            )
        } else {
            format!(
                "{} {}",
                Style::new().yellow().apply_to("○"),
                dim.apply_to(detail)
            )
        };
        out.push_str(&format!(
            "  {:<11} {:<14} {:<12} {:<24} {:<10} {state}\n",
            format_priority_label(idx),
            Style::new().cyan().apply_to(route.transport.as_str()),
            route.provider.as_str(),
            truncate_chars(&route.model, 24),
            route.thinking_level.as_str(),
        ));
    }
    out
}

#[must_use]
pub fn render_probe_table(reports: &[ConnectionProbeReport]) -> String {
    let dim = Style::new().dim();
    let header = Style::new().white().bright().bold();
    let mut out = String::new();
    out.push_str(&format!(
        "  {:<18} {:<15} {:<13} {:<26} {:<11} {:>7}  {}\n",
        header.apply_to("TARGET"),
        header.apply_to("STATUS"),
        header.apply_to("TRANSPORT"),
        header.apply_to("MODEL / THINKING"),
        header.apply_to("SOURCE"),
        header.apply_to("TIME"),
        header.apply_to("DETAIL")
    ));
    out.push_str(&format!("  {}\n", dim.apply_to("─".repeat(114))));
    for report in reports {
        let via = match report.transport {
            ProbeTransport::HttpApi => "api-key",
            ProbeTransport::CliExec => "harness-exec",
        };
        let model_col = match (&report.model, &report.thinking_level) {
            (Some(m), Some(t)) => format!("{m} ({t})"),
            (Some(m), None) => m.clone(),
            _ => "-".into(),
        };
        let time_col = if report.latency_ms > 0 {
            format!("{}ms", report.latency_ms)
        } else {
            "-".into()
        };
        let source_short = match report.credential_source.as_str() {
            "credentials_file" => "creds-file",
            "environment" => "env",
            other => other,
        };
        out.push_str(&format!(
            "  {:<18} {} {:<13} {:<26} {:<11} {:>7}  {}\n",
            report.target,
            format_status_tag(report.status),
            dim.apply_to(via),
            truncate_chars(&model_col, 26),
            dim.apply_to(source_short),
            dim.apply_to(time_col),
            report.detail,
        ));
        if report.transport == ProbeTransport::CliExec {
            if let Some(ref bin) = report.binary_path {
                let ver = report
                    .cli_version
                    .as_deref()
                    .map(|v| format!(" ({v})"))
                    .unwrap_or_default();
                out.push_str(&format!(
                    "    {}\n",
                    dim.apply_to(format!("bin: {bin}{ver}"))
                ));
            }
            if let Some(ref cmd) = report.command_preview {
                out.push_str(&format!("    {}\n", dim.apply_to(format!("cmd: {cmd}"))));
            }
        }
    }
    out
}

#[must_use]
pub fn render_secrets_table(
    statuses: &[SecretStatus],
    vault_path: &Path,
    credentials_path: &Path,
) -> String {
    let dim = Style::new().dim();
    let header = Style::new().white().bright().bold();
    let mut out = String::new();
    out.push_str(&format!(
        "  {:<26} {:<9} {:<8} {:<17} {}\n",
        header.apply_to("KEY"),
        header.apply_to("GROUP"),
        header.apply_to("STATE"),
        header.apply_to("SOURCE"),
        header.apply_to("PURPOSE")
    ));
    out.push_str(&format!("  {}\n", dim.apply_to("─".repeat(96))));
    for item in statuses {
        let state = if item.set {
            Style::new().green().bold().apply_to("● set   ").to_string()
        } else {
            Style::new().dim().apply_to("○ unset ").to_string()
        };
        out.push_str(&format!(
            "  {:<26} {:<9} {} {:<17} {}\n",
            item.key,
            dim.apply_to(&item.category),
            state,
            dim.apply_to(item.source.as_str()),
            dim.apply_to(&item.description),
        ));
    }
    out.push_str(&format!(
        "\n  {}\n  {}\n",
        dim.apply_to(format!(
            "vault (0600):       {}",
            shorten_home_path(vault_path)
        )),
        dim.apply_to(format!(
            "credentials (0600): {}",
            shorten_home_path(credentials_path)
        )),
    ));
    out
}

#[must_use]
pub fn render_agents_table(config: &AppConfig, active_agent: &str) -> String {
    let dim = Style::new().dim();
    let header = Style::new().white().bright().bold();
    let mut names = BTreeSet::new();
    for canonical in CANONICAL_AGENT_NAMES {
        names.insert((*canonical).to_string());
    }
    for custom in config.agents.keys() {
        names.insert(custom.clone());
    }
    names.insert(config.default_agent.clone());

    let mut out = String::new();
    out.push_str(&format!(
        "    {:<12} {:<13} {:<11} {:<20} {:<9} {:<9} {}\n",
        header.apply_to("AGENT"),
        header.apply_to("TRANSPORT"),
        header.apply_to("PRIMARY"),
        header.apply_to("MODEL"),
        header.apply_to("THINKING"),
        header.apply_to("ROUTES"),
        header.apply_to("APPROVAL")
    ));
    out.push_str(&format!("  {}\n", dim.apply_to("─".repeat(94))));
    for name in names {
        let resolved = resolve_agent_settings(config, Some(&name), None, None, None, None);
        let marker = if name == active_agent {
            Style::new().cyan().bold().apply_to("▸").to_string()
        } else {
            " ".into()
        };
        let transport_str = resolved.transport.map_or("auto", |t| t.as_str());
        let provider_str = resolved.provider.map_or("auto", ProviderId::as_str);
        let model_str = resolved
            .model
            .or_else(|| resolved.provider.map(|p| p.default_model().to_string()))
            .unwrap_or_else(|| "default".into());
        let route_count = if resolved.routes.is_empty() {
            "-".into()
        } else {
            format!("{}", resolved.routes.len())
        };
        out.push_str(&format!(
            "  {marker} {:<12} {:<13} {:<11} {:<20} {:<9} {:<9} {}\n",
            name,
            dim.apply_to(transport_str),
            provider_str,
            truncate_chars(&model_str, 20),
            resolved.thinking_level.as_str(),
            route_count,
            resolved.approval_mode.as_str(),
        ));
    }
    out
}

#[must_use]
pub fn render_zenodo_summary(
    settings: &ZenodoSettings,
    sandbox_source: SecretSource,
    production_source: SecretSource,
) -> String {
    let dim = Style::new().dim();
    let format_tok = |src: SecretSource| {
        if src == SecretSource::None {
            Style::new().dim().apply_to("○ unset").to_string()
        } else {
            format!(
                "{} {}",
                Style::new().green().bold().apply_to("● set"),
                dim.apply_to(format!("({})", src.as_str()))
            )
        }
    };
    let creators = if settings.default_creators.is_empty() {
        "-".to_string()
    } else {
        settings
            .default_creators
            .iter()
            .map(|c| {
                let mut entry = c.name.clone();
                if let Some(ref aff) = c.affiliation {
                    entry.push_str(&format!(" [{aff}]"));
                }
                if let Some(ref orcid) = c.orcid {
                    entry.push_str(&format!(" (ORCID:{orcid})"));
                }
                entry
            })
            .collect::<Vec<_>>()
            .join("; ")
    };
    let keywords = if settings.default_keywords.is_empty() {
        "-".to_string()
    } else {
        settings.default_keywords.join(", ")
    };
    let mut out = String::new();
    let rows = [
        (
            "default env",
            settings.default_environment.as_str().to_string(),
        ),
        ("sandbox token", format_tok(sandbox_source)),
        ("prod token", format_tok(production_source)),
        (
            "sandbox url",
            settings
                .sandbox_api_url
                .clone()
                .unwrap_or_else(|| ZenodoEnvironment::Sandbox.default_api_url().into()),
        ),
        (
            "prod url",
            settings
                .production_api_url
                .clone()
                .unwrap_or_else(|| ZenodoEnvironment::Production.default_api_url().into()),
        ),
        ("creators", creators),
        (
            "license",
            settings
                .default_license
                .clone()
                .unwrap_or_else(|| "-".into()),
        ),
        (
            "community",
            settings
                .default_community
                .clone()
                .unwrap_or_else(|| "-".into()),
        ),
        (
            "upload type",
            settings
                .default_upload_type
                .clone()
                .unwrap_or_else(|| "publication".into()),
        ),
        (
            "access right",
            settings
                .default_access_right
                .clone()
                .unwrap_or_else(|| "open".into()),
        ),
        ("keywords", keywords),
        (
            "contact email",
            settings.contact_email.clone().unwrap_or_else(|| "-".into()),
        ),
        (
            "orcid id",
            settings.orcid_id.clone().unwrap_or_else(|| "-".into()),
        ),
    ];
    for (k, v) in rows {
        out.push_str(&format!("  {:<15} {v}\n", dim.apply_to(k)));
    }
    out
}

#[must_use]
pub fn render_tool_approval_card(call: &ToolCall) -> String {
    let border = Style::new().yellow();
    let summary = match call.name.as_str() {
        "run_command" => {
            let cmd = call
                .arguments
                .get("command")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            format!(
                "command: {}",
                truncate_chars(cmd, MAX_APPROVAL_PREVIEW_CHARS)
            )
        }
        "write_file" => {
            let path = call
                .arguments
                .get("path")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let bytes = call
                .arguments
                .get("content")
                .and_then(|v| v.as_str())
                .map_or(0, str::len);
            format!("write: {path} ({bytes} bytes)")
        }
        "edit_file" => {
            let path = call
                .arguments
                .get("path")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let target = call
                .arguments
                .get("target")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            format!("edit: {path}  (match: {})", truncate_chars(target, 120))
        }
        other => format!(
            "{other}: {}",
            truncate_chars(&call.arguments.to_string(), 200)
        ),
    };
    format!(
        "\n  {} {} {}\n  {} {}\n  {}\n",
        border.apply_to("╭─ approval required:"),
        Style::new().yellow().bold().apply_to(&call.name),
        border.apply_to("─────────────────────────────"),
        border.apply_to("│"),
        summary,
        border.apply_to("╰─────────────────────────────────────────────────────────"),
    )
}

#[must_use]
pub fn prompt_terminal_approval(call: &ToolCall) -> ApprovalReply {
    eprint!("{}", render_tool_approval_card(call));
    prompt_approval_choice("  Allow? [y] once / [a] auto for session / [N] deny: ")
}

#[must_use]
pub fn prompt_cli_exec_approval(command_preview: &str) -> ApprovalReply {
    let border = Style::new().yellow();
    eprintln!(
        "\n  {}\n  {} {}\n  {}",
        border.apply_to("╭─ harness-exec invocation (ask mode) ────────────────────"),
        border.apply_to("│"),
        command_preview,
        border.apply_to("╰─────────────────────────────────────────────────────────"),
    );
    prompt_approval_choice("  Run CLI subprocess? [y] once / [a] auto for session / [N] cancel: ")
}

fn prompt_approval_choice(prompt: &str) -> ApprovalReply {
    eprint!("{prompt}");
    let _ = io::stderr().flush();
    let mut line = String::new();
    if io::stdin().read_line(&mut line).is_err() {
        return ApprovalReply::Deny;
    }
    match line.trim().to_ascii_lowercase().as_str() {
        "y" | "yes" => ApprovalReply::AllowOnce,
        "a" | "auto" | "always" => ApprovalReply::AllowSessionAuto,
        _ => ApprovalReply::Deny,
    }
}

#[must_use]
pub fn render_help_text() -> String {
    let section = Style::new().cyan().bold();
    let dim = Style::new().dim();
    format!(
        "\n{}\n\
         \x20 {:<28} {}\n\
         \x20 {:<28} {}\n\
         \x20 {:<28} {}\n\
         \x20 {:<28} {}\n\
         \x20 {:<28} {}\n\
         \x20 {:<28} {}\n\
         \x20 {:<28} {}\n\n\
         {}\n\
         \x20 {:<28} {}\n\
         \x20 {:<28} {}\n\
         \x20 {:<28} {}\n\
         \x20 {:<28} {}\n\
         \x20 {:<28} {}\n\
         \x20 {:<28} {}\n\
         \x20 {:<28} {}\n\n\
         {}\n\
         \x20 {:<28} {}\n\
         \x20 {:<28} {}\n\
         \x20 {:<28} {}\n\
         \x20 {:<28} {}\n\
         \x20 {:<28} {}\n\
         \x20 {:<28} {}\n\n\
         \x20 {}\n",
        section.apply_to("  Setup, Credentials & Connections"),
        "/setup",
        dim.apply_to("Launch the guided interactive setup wizard"),
        "/connect [target|all|--quick]",
        dim.apply_to("Inspect or run live api-key and harness-exec probes"),
        "/keys [list|set|remove]",
        dim.apply_to("Manage API keys and tokens in the 0600 vault"),
        "/exactory [status|login|...]",
        dim.apply_to("Register or sign in (email + password or email code)"),
        "/zenodo [status|setup|verify]",
        dim.apply_to("Configure Zenodo tokens and metadata, or verify access"),
        "/config [show|path]",
        dim.apply_to("Show non-secret config JSON and file locations"),
        "/update [check|mode|<ver>]",
        dim.apply_to("Check, install, or configure automatic CLI updates (auto, ask, off)"),
        section.apply_to("  Models, Priority Routes & Approval"),
        "/routes [agent|list]",
        dim.apply_to(
            "View or edit prioritized Primary/Secondary routes (transport, model, thinking)"
        ),
        "/provider [name]",
        dim.apply_to("Pick transport (api-key vs harness-exec) and provider"),
        "/model [model-id]",
        dim.apply_to("Switch model or jump to transport/provider picker"),
        "/thinking [level]",
        dim.apply_to("Set thinking level: off, minimal, low, medium, high, xhigh, max"),
        "/agent [name|list|set]",
        dim.apply_to("Switch agent profile or edit its priority routes and approval mode"),
        "/mode [read-only|ask|auto]",
        dim.apply_to("Switch file-edit and bash approval mode"),
        "/auto",
        dim.apply_to("Toggle between auto mode (safety gates active) and ask mode"),
        section.apply_to("  Research & Session"),
        "/skills",
        dim.apply_to("List all 17 embedded Exactory workflow skills"),
        "/skill <name>",
        dim.apply_to("Activate an embedded workflow skill for this session"),
        "/gates <command>",
        dim.apply_to("Test a shell command against fail-closed Exactory safety gates"),
        "/status",
        dim.apply_to("Show banner overview and session token counters"),
        "/clear",
        dim.apply_to("Clear conversation history"),
        "/exit",
        dim.apply_to("Quit interactive session"),
        dim.apply_to("Tip: press Esc or q inside interactive pickers to go back."),
    )
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    let keep = max_chars.saturating_sub(3);
    let prefix: String = text.chars().take(keep).collect();
    format!("{prefix}...")
}

#[cfg(test)]
mod update_ui_tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn renders_update_row_notice_and_help_entry() -> Result<(), Box<dyn std::error::Error>> {
        let cfg = AppConfig::default();
        let api_url = ApiBaseUrl::parse("https://www.exactory.ai")?;
        let cwd = PathBuf::from("/tmp/ws");
        let banner = render_startup_banner(&BannerState {
            cwd: &cwd,
            api_base_url: &api_url,
            config: &cfg,
            credentials_path: &cwd.join("credentials.json"),
            secrets_path: &cwd.join("secrets.json"),
            active_agent: "default",
            active_provider: None,
            active_model: None,
            active_source: SecretSource::None,
            thinking_level: ThinkingLevel::Medium,
            approval_mode: ApprovalMode::Ask,
            update_mode: UpdateMode::Ask,
            update_notice: Some("updated to v0.95.0-alpha.5"),
            active_routes: &[],
            active_skill: None,
        });
        let plain = console::strip_ansi_codes(&banner);
        assert!(plain.contains("updated to v0.95.0-alpha.5"));
        assert!(plain.contains("update"));
        assert!(plain.contains("ASK"));
        assert!(plain.contains("/update"));

        let raw_help = render_help_text();
        let help = console::strip_ansi_codes(&raw_help);
        assert!(help.contains("/update"));
        Ok(())
    }
}
