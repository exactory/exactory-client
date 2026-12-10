use std::collections::BTreeSet;
use std::io::{ErrorKind, IsTerminal};
use std::path::PathBuf;
use std::time::Duration;

use console::Style;
use dialoguer::theme::ColorfulTheme;
use dialoguer::{Confirm, Input, Password, Select};
use exactory_core::config::ApiBaseUrl;
use exactory_core::credentials::{WhoamiStatus, inspect_whoami, remove_credentials, save_api_key};
use exactory_core::draft::ZenodoEnvironment;
use exactory_core::error::{CoreError, CoreResult};
use exactory_core::market::{
    AUTH_EMAIL_CODE_KEYS_PATH, AUTH_EMAIL_CODES_PATH, AUTH_PASSWORD_KEYS_PATH,
    AUTH_PASSWORD_SIGNUP_PATH, MarketClient, Method, build_default_key_label,
    extract_issued_api_key,
};
use exactory_core::secret::SecretString;
use exactory_core::settings::{
    AppConfig, ApprovalMode, CANONICAL_AGENT_NAMES, DEFAULT_AGENT_NAME, DEFAULT_CLI_EXEC_MODEL,
    ExecutionTransport, ModelRoute, ProviderId, ThinkingLevel, ZenodoCreator, describe_agent_role,
    effective_agent_routes, format_priority_label, load_app_config, move_agent_route,
    remove_agent_route, save_app_config, upsert_agent_route, validate_agent_name,
};
use exactory_core::vault::{
    EXACTORY_API_KEY_NAME, KNOWN_SECRETS, list_secret_statuses, normalize_secret_key,
    remove_vault_secret, set_vault_secret,
};
use exactory_core::{PRIVACY_URL, TERMS_URL};
use serde_json::json;

use crate::probe::{
    DEFAULT_MODEL_LIST_TIMEOUT, DEFAULT_PROBE_TIMEOUT_SECS, ModelCatalog, ModelCatalogSource,
    ProbeStatus, ProbeTarget, fetch_provider_models, inspect_quick_status, run_live_probe,
};
use crate::ui::{describe_provider_readiness, render_agent_routes_table, render_probe_table};

#[derive(Debug, Clone)]
pub struct CliStoragePaths {
    pub cwd: PathBuf,
    pub api_base_url: ApiBaseUrl,
    pub config_path: PathBuf,
    pub secrets_path: PathBuf,
    pub credentials_path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelPickOutcome {
    SelectedModel(String),
    SwitchRoute(ModelRoute),
    Back,
}

fn require_interactive_tty(action: &str) -> CoreResult<()> {
    if !std::io::stdin().is_terminal() {
        return Err(CoreError::Usage(format!(
            "{action} requires an interactive terminal (pass explicit flags or --stdin / --password-stdin for non-interactive use)"
        )));
    }
    Ok(())
}

fn is_interrupted(err: &dialoguer::Error) -> bool {
    matches!(err, dialoguer::Error::IO(io_err) if io_err.kind() == ErrorKind::Interrupted)
}

fn map_dialog_err(err: dialoguer::Error) -> CoreError {
    CoreError::Validation(format!("interactive prompt aborted: {err}"))
}

const MAX_SELECT_ROWS: usize = 15;

fn select_opt_index<T: std::fmt::Display>(
    prompt: &str,
    items: &[T],
    default: usize,
) -> CoreResult<Option<usize>> {
    let theme = ColorfulTheme::default();
    let bounded = default.min(items.len().saturating_sub(1));
    match Select::with_theme(&theme)
        .with_prompt(format!("{prompt} (Esc/q: back)"))
        .items(items)
        .default(bounded)
        .max_length(MAX_SELECT_ROWS)
        .interact_opt()
    {
        Ok(choice) => Ok(choice),
        Err(err) if is_interrupted(&err) => Ok(None),
        Err(err) => Err(map_dialog_err(err)),
    }
}

fn confirm_opt(prompt: &str, default: bool) -> CoreResult<Option<bool>> {
    let theme = ColorfulTheme::default();
    match Confirm::with_theme(&theme)
        .with_prompt(format!("{prompt} (Esc: back)"))
        .default(default)
        .interact_opt()
    {
        Ok(choice) => Ok(choice),
        Err(err) if is_interrupted(&err) => Ok(None),
        Err(err) => Err(map_dialog_err(err)),
    }
}

pub fn prompt_masked_secret(prompt: &str, confirm: bool) -> CoreResult<SecretString> {
    require_interactive_tty("secret input")?;
    let theme = ColorfulTheme::default();
    let mut widget = Password::with_theme(&theme).with_prompt(prompt);
    if confirm {
        widget = widget.with_confirmation("Confirm value", "Values did not match; try again.");
    }
    let raw = widget.interact().map_err(map_dialog_err)?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CoreError::Usage("input must not be empty".into()));
    }
    Ok(SecretString::new(trimmed))
}

pub fn store_named_secret(
    paths: &CliStoragePaths,
    raw_key: &str,
    value: &SecretString,
    email: Option<&str>,
    label: Option<&str>,
) -> CoreResult<String> {
    let key = normalize_secret_key(raw_key)?;
    if key == EXACTORY_API_KEY_NAME {
        let effective_label = label
            .map(str::to_string)
            .unwrap_or_else(build_default_key_label);
        save_api_key(
            &paths.credentials_path,
            value,
            email.unwrap_or(""),
            &effective_label,
        )?;
        Ok(key)
    } else {
        set_vault_secret(&paths.secrets_path, &key, value)
    }
}

pub fn remove_named_secret(paths: &CliStoragePaths, raw_key: &str) -> CoreResult<(String, bool)> {
    let key = normalize_secret_key(raw_key)?;
    if key == EXACTORY_API_KEY_NAME {
        let removed_creds = remove_credentials(&paths.credentials_path)?.is_some();
        let removed_vault = remove_vault_secret(&paths.secrets_path, &key)?;
        Ok((key, removed_creds || removed_vault))
    } else {
        let removed = remove_vault_secret(&paths.secrets_path, &key)?;
        Ok((key, removed))
    }
}

pub fn run_secret_set_interactive(
    paths: &CliStoragePaths,
    raw_key: Option<&str>,
) -> CoreResult<Option<String>> {
    require_interactive_tty("key entry")?;
    let theme = ColorfulTheme::default();
    let target_key = if let Some(given) = raw_key {
        normalize_secret_key(given)?
    } else {
        let statuses = list_secret_statuses(&paths.secrets_path, &paths.credentials_path, |k| {
            std::env::var(k).ok()
        })?;
        let mut labels: Vec<String> = statuses
            .iter()
            .map(|s| {
                let mark = if s.set { "[set]" } else { "[unset]" };
                format!("{:<26} {:<8} {}", s.key, mark, s.description)
            })
            .collect();
        labels.push("Custom environment variable key...".into());
        labels.push("Back".into());
        let Some(picked) = select_opt_index("Select credential to store (0600)", &labels, 0)?
        else {
            return Ok(None);
        };
        if picked == labels.len() - 1 {
            return Ok(None);
        }
        if picked == labels.len() - 2 {
            let custom: String = Input::with_theme(&theme)
                .with_prompt("Secret key name (A-Z, 0-9, _)")
                .interact_text()
                .map_err(map_dialog_err)?;
            normalize_secret_key(&custom)?
        } else {
            statuses[picked].key.clone()
        }
    };

    if let Some(desc) = KNOWN_SECRETS.iter().find(|d| d.key == target_key)
        && !desc.create_url.is_empty()
    {
        println!(
            "  {}",
            Style::new()
                .dim()
                .apply_to(format!("Create key at: {}", desc.create_url))
        );
    }
    let secret = prompt_masked_secret(&format!("Enter {target_key}"), false)?;
    let stored_key = store_named_secret(paths, &target_key, &secret, None, None)?;
    Ok(Some(stored_key))
}

pub async fn run_exactory_password_signup(
    paths: &CliStoragePaths,
    email: &str,
    password: &SecretString,
) -> CoreResult<()> {
    let client = MarketClient::build(paths.api_base_url.clone(), None, paths.cwd.clone())?;
    let _ = client
        .send_request(
            Method::POST,
            AUTH_PASSWORD_SIGNUP_PATH,
            &[],
            Some(&json!({
                "email": email.trim(),
                "password": password.expose_secret(),
            })),
            false,
        )
        .await?;
    Ok(())
}

pub async fn run_exactory_password_login(
    paths: &CliStoragePaths,
    email: &str,
    password: &SecretString,
    label: Option<&str>,
) -> CoreResult<(String, PathBuf)> {
    let effective_label = label
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(build_default_key_label);
    let client = MarketClient::build(paths.api_base_url.clone(), None, paths.cwd.clone())?;
    let resp = client
        .send_request(
            Method::POST,
            AUTH_PASSWORD_KEYS_PATH,
            &[],
            Some(&json!({
                "email": email.trim(),
                "password": password.expose_secret(),
                "label": effective_label,
            })),
            false,
        )
        .await?;
    let api_key = extract_issued_api_key(&resp.body)?;
    save_api_key(
        &paths.credentials_path,
        &api_key,
        email.trim(),
        &effective_label,
    )?;
    Ok((effective_label, paths.credentials_path.clone()))
}

pub async fn run_exactory_code_request(paths: &CliStoragePaths, email: &str) -> CoreResult<()> {
    let client = MarketClient::build(paths.api_base_url.clone(), None, paths.cwd.clone())?;
    let _ = client
        .send_request(
            Method::POST,
            AUTH_EMAIL_CODES_PATH,
            &[],
            Some(&json!({ "email": email.trim() })),
            false,
        )
        .await?;
    Ok(())
}

pub async fn run_exactory_code_exchange(
    paths: &CliStoragePaths,
    email: &str,
    code: &str,
    label: Option<&str>,
) -> CoreResult<(String, PathBuf)> {
    let effective_label = label
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(build_default_key_label);
    let client = MarketClient::build(paths.api_base_url.clone(), None, paths.cwd.clone())?;
    let resp = client
        .send_request(
            Method::POST,
            AUTH_EMAIL_CODE_KEYS_PATH,
            &[],
            Some(&json!({
                "email": email.trim(),
                "code": code.trim(),
                "label": effective_label,
            })),
            false,
        )
        .await?;
    let api_key = extract_issued_api_key(&resp.body)?;
    save_api_key(
        &paths.credentials_path,
        &api_key,
        email.trim(),
        &effective_label,
    )?;
    Ok((effective_label, paths.credentials_path.clone()))
}

pub async fn run_exactory_auth_menu(paths: &CliStoragePaths) -> CoreResult<()> {
    require_interactive_tty("Exactory account setup")?;
    let theme = ColorfulTheme::default();
    let env_key = std::env::var("EXACTORY_API_KEY").ok();
    match inspect_whoami(env_key.as_deref(), &paths.credentials_path) {
        WhoamiStatus::Environment => {
            println!("  Current auth: EXACTORY_API_KEY from environment.");
        }
        WhoamiStatus::File { email, label, .. } => {
            println!("  Current auth: saved API key ({email}, label: {label}).");
        }
        WhoamiStatus::None => {
            println!("  Current auth: not signed in.");
        }
    }

    let choices = [
        "Sign in with email + password (issues & saves an API key)",
        "Create Exactory account with email + password",
        "Sign in / register with emailed one-time code",
        "Paste an existing EXACTORY_API_KEY",
        "Skip",
    ];
    let Some(picked) = select_opt_index(
        &format!("Exactory account ({})", paths.api_base_url.as_str()),
        &choices,
        0,
    )?
    else {
        return Ok(());
    };

    match picked {
        0 => {
            let email: String = Input::with_theme(&theme)
                .with_prompt("Email")
                .interact_text()
                .map_err(map_dialog_err)?;
            let password = prompt_masked_secret("Password", false)?;
            let label: String = Input::with_theme(&theme)
                .with_prompt("API key label")
                .default(build_default_key_label())
                .interact_text()
                .map_err(map_dialog_err)?;
            let (saved_label, saved_path) =
                run_exactory_password_login(paths, &email, &password, Some(&label)).await?;
            println!(
                "  {} Saved API key '{saved_label}' to {} (mode 0600).",
                Style::new().green().bold().apply_to("ok"),
                saved_path.display()
            );
        }
        1 => {
            println!(
                "  {}",
                Style::new().dim().apply_to(format!(
                    "By registering, you agree to {TERMS_URL} and {PRIVACY_URL}."
                ))
            );
            let email: String = Input::with_theme(&theme)
                .with_prompt("Email")
                .interact_text()
                .map_err(map_dialog_err)?;
            let password = prompt_masked_secret("Password (12 to 72 characters)", true)?;
            run_exactory_password_signup(paths, &email, &password).await?;
            println!(
                "  {} Confirmation email sent to {}. Confirm your address, then sign in with email + password to save an API key.",
                Style::new().green().bold().apply_to("ok"),
                email.trim()
            );
            if confirm_opt(
                "Already confirmed your email and ready to issue the API key now?",
                false,
            )? == Some(true)
            {
                let label: String = Input::with_theme(&theme)
                    .with_prompt("API key label")
                    .default(build_default_key_label())
                    .interact_text()
                    .map_err(map_dialog_err)?;
                let (saved_label, saved_path) =
                    run_exactory_password_login(paths, &email, &password, Some(&label)).await?;
                println!(
                    "  {} Saved API key '{saved_label}' to {} (mode 0600).",
                    Style::new().green().bold().apply_to("ok"),
                    saved_path.display()
                );
            }
        }
        2 => {
            let email: String = Input::with_theme(&theme)
                .with_prompt("Email")
                .interact_text()
                .map_err(map_dialog_err)?;
            run_exactory_code_request(paths, &email).await?;
            println!(
                "  {} One-time code sent to {}.",
                Style::new().green().bold().apply_to("ok"),
                email.trim()
            );
            let code: String = Input::with_theme(&theme)
                .with_prompt("One-time code")
                .interact_text()
                .map_err(map_dialog_err)?;
            let label: String = Input::with_theme(&theme)
                .with_prompt("API key label")
                .default(build_default_key_label())
                .interact_text()
                .map_err(map_dialog_err)?;
            let (saved_label, saved_path) =
                run_exactory_code_exchange(paths, &email, &code, Some(&label)).await?;
            println!(
                "  {} Saved API key '{saved_label}' to {} (mode 0600).",
                Style::new().green().bold().apply_to("ok"),
                saved_path.display()
            );
        }
        3 => {
            let key = prompt_masked_secret("EXACTORY_API_KEY", false)?;
            let label: String = Input::with_theme(&theme)
                .with_prompt("API key label")
                .default(build_default_key_label())
                .interact_text()
                .map_err(map_dialog_err)?;
            let _ = store_named_secret(paths, EXACTORY_API_KEY_NAME, &key, None, Some(&label))?;
            println!(
                "  {} Saved EXACTORY_API_KEY to {} (mode 0600).",
                Style::new().green().bold().apply_to("ok"),
                paths.credentials_path.display()
            );
        }
        _ => {}
    }
    Ok(())
}

pub fn pick_transport_interactive(
    current: Option<ExecutionTransport>,
) -> CoreResult<Option<ExecutionTransport>> {
    require_interactive_tty("transport selection")?;
    let items: Vec<String> = ExecutionTransport::ALL
        .iter()
        .map(|t| format!("{:<13} {}", t.as_str(), t.display_label()))
        .collect();
    let default_idx = current
        .and_then(|cur| ExecutionTransport::ALL.iter().position(|t| *t == cur))
        .unwrap_or(0);
    let Some(picked) = select_opt_index("Connection mode", &items, default_idx)? else {
        return Ok(None);
    };
    Ok(ExecutionTransport::ALL.get(picked).copied())
}

pub fn pick_provider_for_transport(
    paths: &CliStoragePaths,
    transport: ExecutionTransport,
    current: Option<ProviderId>,
) -> CoreResult<Option<ProviderId>> {
    require_interactive_tty("provider selection")?;
    let config = load_app_config(&paths.config_path).unwrap_or_default();
    let pool = transport.providers();
    let items: Vec<String> = pool
        .iter()
        .map(|kind| {
            let (ready, detail) = describe_provider_readiness(*kind, &config, &paths.secrets_path);
            let dot = if ready { "●" } else { "○" };
            format!(
                "{dot} {:<11} [{:<16}] default: {}",
                kind.as_str(),
                detail,
                kind.default_model()
            )
        })
        .collect();
    let default_idx = current
        .and_then(|cur| pool.iter().position(|k| *k == cur))
        .unwrap_or(0);
    let Some(picked) = select_opt_index(
        &format!("Select {} provider", transport.as_str()),
        &items,
        default_idx,
    )?
    else {
        return Ok(None);
    };
    Ok(pool.get(picked).copied())
}

pub fn pick_backend_interactive(
    paths: &CliStoragePaths,
    current: Option<ProviderId>,
) -> CoreResult<Option<ProviderId>> {
    let mut chosen_transport = current.map(ProviderId::transport);
    loop {
        let Some(transport) = pick_transport_interactive(chosen_transport)? else {
            return Ok(None);
        };
        chosen_transport = Some(transport);
        if let Some(provider) = pick_provider_for_transport(paths, transport, current)? {
            return Ok(Some(provider));
        }
    }
}

async fn load_model_catalog_for_paths(paths: &CliStoragePaths, kind: ProviderId) -> ModelCatalog {
    let config = load_app_config(&paths.config_path).unwrap_or_default();
    fetch_provider_models(
        &config,
        None,
        kind,
        &paths.secrets_path,
        DEFAULT_MODEL_LIST_TIMEOUT,
    )
    .await
}

fn format_model_choice_label(kind: ProviderId, model_id: &str) -> String {
    if kind.is_cli_exec() && model_id.eq_ignore_ascii_case(DEFAULT_CLI_EXEC_MODEL) {
        format!("{model_id} (use {} default)", kind.as_str())
    } else {
        model_id.to_string()
    }
}

fn print_model_catalog_status(kind: ProviderId, catalog: &ModelCatalog) {
    let dim = Style::new().dim();
    let message = match &catalog.source {
        ModelCatalogSource::Live => {
            let noun = if catalog.models.len() == 1 {
                "model"
            } else {
                "models"
            };
            format!(
                "Loaded {} live {noun} from {}.",
                catalog.models.len(),
                kind.as_str()
            )
        }
        ModelCatalogSource::Fallback { reason } => format!(
            "Live {} model list is unavailable ({reason}). Showing the fallback default.",
            kind.as_str()
        ),
        ModelCatalogSource::CliDefaults => format!(
            "Select default to use the configured {} model, or enter a model ID.",
            kind.as_str()
        ),
    };
    println!("  {}", dim.apply_to(message));
}

pub async fn pick_model_interactive(
    paths: &CliStoragePaths,
    kind: ProviderId,
    current: Option<&str>,
) -> CoreResult<Option<String>> {
    require_interactive_tty("model selection")?;
    let theme = ColorfulTheme::default();
    let catalog = load_model_catalog_for_paths(paths, kind).await;
    print_model_catalog_status(kind, &catalog);
    let model_ids = compose_model_picker_items(&catalog, current);
    let mut labels: Vec<String> = model_ids
        .iter()
        .map(|id| format_model_choice_label(kind, id))
        .collect();
    labels.push("Enter custom model ID...".into());
    labels.push("Back".into());
    let default_idx = current
        .and_then(|cur| model_ids.iter().position(|s| s == cur))
        .unwrap_or(0);
    let Some(picked) = select_opt_index(
        &format!(
            "Select model ({} via {})",
            kind.as_str(),
            kind.transport().as_str()
        ),
        &labels,
        default_idx,
    )?
    else {
        return Ok(None);
    };
    if picked == labels.len() - 1 {
        return Ok(None);
    }
    if picked == labels.len() - 2 {
        let entered: String = Input::with_theme(&theme)
            .with_prompt("Model ID (blank to go back)")
            .allow_empty(true)
            .default(current.unwrap_or(kind.default_model()).to_string())
            .interact_text()
            .map_err(map_dialog_err)?;
        let trimmed = entered.trim();
        return Ok((!trimmed.is_empty()).then(|| trimmed.to_string()));
    }
    Ok(Some(model_ids[picked].clone()))
}

pub async fn pick_model_or_route_interactive(
    paths: &CliStoragePaths,
    kind: ProviderId,
    catalog: &ModelCatalog,
    current_model: Option<&str>,
    current_thinking: ThinkingLevel,
) -> CoreResult<ModelPickOutcome> {
    require_interactive_tty("model selection")?;
    let theme = ColorfulTheme::default();
    print_model_catalog_status(kind, catalog);
    let model_ids = compose_model_picker_items(catalog, current_model);
    loop {
        let mut labels: Vec<String> = model_ids
            .iter()
            .map(|id| format_model_choice_label(kind, id))
            .collect();
        let custom_idx = labels.len();
        labels.push("Enter custom model ID...".into());
        let switch_idx = labels.len();
        labels.push("Switch transport / provider (api-key vs harness-exec)...".into());
        let back_idx = labels.len();
        labels.push("Back".into());
        let default_idx = current_model
            .and_then(|cur| model_ids.iter().position(|s| s == cur))
            .unwrap_or(0);
        let Some(picked) = select_opt_index(
            &format!(
                "Select model ({} via {})",
                kind.as_str(),
                kind.transport().as_str()
            ),
            &labels,
            default_idx,
        )?
        else {
            return Ok(ModelPickOutcome::Back);
        };
        if picked == back_idx {
            return Ok(ModelPickOutcome::Back);
        }
        if picked == custom_idx {
            let entered: String = Input::with_theme(&theme)
                .with_prompt("Model ID (blank to go back)")
                .allow_empty(true)
                .default(current_model.unwrap_or(kind.default_model()).to_string())
                .interact_text()
                .map_err(map_dialog_err)?;
            let trimmed = entered.trim();
            if !trimmed.is_empty() {
                return Ok(ModelPickOutcome::SelectedModel(trimmed.to_string()));
            }
            continue;
        }
        if picked == switch_idx {
            let seed = ModelRoute {
                transport: kind.transport(),
                provider: kind,
                model: current_model.unwrap_or(kind.default_model()).to_string(),
                thinking_level: current_thinking,
            };
            if let Some(route) = pick_route_interactive(paths, "Session route", Some(&seed)).await?
            {
                return Ok(ModelPickOutcome::SwitchRoute(route));
            }
            continue;
        }
        return Ok(ModelPickOutcome::SelectedModel(model_ids[picked].clone()));
    }
}

#[must_use]
pub fn compose_model_picker_items(catalog: &ModelCatalog, current: Option<&str>) -> Vec<String> {
    let mut items = catalog.models.clone();
    if let Some(cur) = current
        && !cur.trim().is_empty()
        && !items.iter().any(|s| s == cur)
    {
        items.insert(0, cur.to_string());
    }
    items
}

pub fn pick_thinking_interactive(current: ThinkingLevel) -> CoreResult<Option<ThinkingLevel>> {
    require_interactive_tty("thinking level selection")?;
    let items: Vec<&str> = ThinkingLevel::ALL.iter().map(|l| l.as_str()).collect();
    let default_idx = ThinkingLevel::ALL
        .iter()
        .position(|l| *l == current)
        .unwrap_or(3);
    let Some(picked) = select_opt_index("Select thinking level", &items, default_idx)? else {
        return Ok(None);
    };
    Ok(ThinkingLevel::ALL.get(picked).copied())
}

pub fn pick_approval_interactive(current: ApprovalMode) -> CoreResult<Option<ApprovalMode>> {
    require_interactive_tty("approval mode selection")?;
    let items: Vec<String> = ApprovalMode::ALL
        .iter()
        .map(|mode| format!("{:<10}  {}", mode.as_str(), mode.describe()))
        .collect();
    let default_idx = ApprovalMode::ALL
        .iter()
        .position(|m| *m == current)
        .unwrap_or(1);
    let Some(picked) =
        select_opt_index("Select file-edit & bash approval mode", &items, default_idx)?
    else {
        return Ok(None);
    };
    Ok(ApprovalMode::ALL.get(picked).copied())
}

pub async fn pick_route_interactive(
    paths: &CliStoragePaths,
    slot_label: &str,
    current: Option<&ModelRoute>,
) -> CoreResult<Option<ModelRoute>> {
    require_interactive_tty("route configuration")?;
    let mut transport = current.map(|r| r.transport);
    let mut provider = current.map(|r| r.provider);
    let mut model = current.map(|r| r.model.clone());
    let mut thinking = current.map_or(ThinkingLevel::Medium, |r| r.thinking_level);
    let mut step: u8 = 0;

    loop {
        match step {
            0 => {
                println!(
                    "  {}",
                    Style::new()
                        .cyan()
                        .apply_to(format!("Configuring {slot_label}"))
                );
                let Some(chosen) = pick_transport_interactive(transport)? else {
                    return Ok(None);
                };
                if transport != Some(chosen) {
                    provider = None;
                    model = None;
                }
                transport = Some(chosen);
                step = 1;
            }
            1 => {
                let active_transport = transport.unwrap_or(ExecutionTransport::ApiKey);
                let Some(chosen) = pick_provider_for_transport(paths, active_transport, provider)?
                else {
                    step = 0;
                    continue;
                };
                if provider != Some(chosen) {
                    model = None;
                }
                provider = Some(chosen);
                step = 2;
            }
            2 => {
                let active_provider = provider.unwrap_or(ProviderId::OpenAi);
                let Some(chosen) =
                    pick_model_interactive(paths, active_provider, model.as_deref()).await?
                else {
                    step = 1;
                    continue;
                };
                model = Some(chosen);
                step = 3;
            }
            _ => {
                let Some(chosen) = pick_thinking_interactive(thinking)? else {
                    step = 2;
                    continue;
                };
                thinking = chosen;
                let active_provider = provider.unwrap_or(ProviderId::OpenAi);
                let active_transport = transport.unwrap_or_else(|| active_provider.transport());
                let active_model = model.unwrap_or_else(|| active_provider.default_model().into());
                return Ok(Some(ModelRoute::new(
                    active_transport,
                    active_provider,
                    active_model,
                    thinking,
                )?));
            }
        }
    }
}

pub async fn run_agent_config_interactive(
    paths: &CliStoragePaths,
    initial_agent: Option<&str>,
) -> CoreResult<Option<String>> {
    require_interactive_tty("agent route configuration")?;
    let theme = ColorfulTheme::default();
    let config = load_app_config(&paths.config_path)?;

    let agent_name = if let Some(given) = initial_agent {
        validate_agent_name(given)?
    } else {
        let ordered = format_agent_list_names(&config);
        let mut items: Vec<String> = ordered
            .iter()
            .map(|n| {
                let count = effective_agent_routes(&config, n).len();
                let badge = if count == 0 {
                    "auto".into()
                } else {
                    format!("{count} route(s)")
                };
                format!("{:<12} [{:<10}] {}", n, badge, describe_agent_role(n))
            })
            .collect();
        items.push("Create custom agent profile...".into());
        items.push("Back".into());
        let Some(picked) = select_opt_index("Select agent profile", &items, 0)? else {
            return Ok(None);
        };
        if picked == items.len() - 1 {
            return Ok(None);
        }
        if picked == items.len() - 2 {
            let raw: String = Input::with_theme(&theme)
                .with_prompt("New agent name (a-z, 0-9, -, _)")
                .interact_text()
                .map_err(map_dialog_err)?;
            validate_agent_name(&raw)?
        } else {
            ordered[picked].clone()
        }
    };

    let mut modified = false;
    loop {
        let mut cfg = load_app_config(&paths.config_path)?;
        let routes = effective_agent_routes(&cfg, &agent_name);
        let approval = cfg
            .agents
            .get(&agent_name)
            .and_then(|p| p.approval_mode)
            .unwrap_or(cfg.approval_mode);
        let next_label = format_priority_label(routes.len());

        println!(
            "\n  {} {}  {}",
            Style::new().white().bright().bold().apply_to("Agent:"),
            Style::new().cyan().bold().apply_to(&agent_name),
            Style::new()
                .dim()
                .apply_to(format!("(approval: {})", approval.as_str()))
        );
        print!(
            "{}",
            render_agent_routes_table(&cfg, &agent_name, &paths.secrets_path)
        );

        let mut actions = vec![format!(
            "Add {next_label} route (transport, model, thinking)"
        )];
        let has_routes = !routes.is_empty();
        if has_routes {
            actions.push("Edit an existing route".into());
        }
        let can_reorder = routes.len() > 1;
        if can_reorder {
            actions.push("Change route priority order".into());
        }
        if has_routes {
            actions.push("Remove a route".into());
        }
        actions.push(format!("Change approval mode ({})", approval.as_str()));
        actions.push("Done".into());

        let Some(picked) = select_opt_index(&format!("Configure '{agent_name}'"), &actions, 0)?
        else {
            break;
        };
        let selected = actions[picked].as_str();
        if selected == "Done" {
            break;
        }
        let has_own_routes = cfg
            .agents
            .get(&agent_name)
            .is_some_and(|p| !p.routes.is_empty() || p.provider.is_some());
        if selected.starts_with("Add ") {
            if !has_own_routes && !routes.is_empty() {
                cfg.agents.entry(agent_name.clone()).or_default().routes = routes.clone();
            }
            let label = format_priority_label(routes.len());
            if let Some(route) =
                pick_route_interactive(paths, &format!("{agent_name} {label}"), None).await?
            {
                let placed = upsert_agent_route(&mut cfg, &agent_name, None, route.clone())?;
                save_app_config(&paths.config_path, &cfg)?;
                modified = true;
                println!(
                    "  {} Set {} {} -> {} / {} ({}, {}).",
                    Style::new().green().bold().apply_to("ok"),
                    agent_name,
                    format_priority_label(placed),
                    route.provider.as_str(),
                    route.model,
                    route.thinking_level.as_str(),
                    route.transport.as_str(),
                );
            }
        } else if selected == "Edit an existing route" {
            let labels = format_route_choice_labels(&routes);
            if let Some(idx) = select_opt_index("Choose route to edit", &labels, 0)? {
                let slot_label = format!("{agent_name} {}", format_priority_label(idx));
                if let Some(route) =
                    pick_route_interactive(paths, &slot_label, routes.get(idx)).await?
                {
                    if !has_own_routes && !routes.is_empty() {
                        cfg.agents.entry(agent_name.clone()).or_default().routes = routes.clone();
                    }
                    let placed =
                        upsert_agent_route(&mut cfg, &agent_name, Some(idx), route.clone())?;
                    save_app_config(&paths.config_path, &cfg)?;
                    modified = true;
                    println!(
                        "  {} Updated {} {}.",
                        Style::new().green().bold().apply_to("ok"),
                        agent_name,
                        format_priority_label(placed)
                    );
                }
            }
        } else if selected == "Change route priority order" {
            let labels = format_route_choice_labels(&routes);
            if let Some(from) = select_opt_index("Move which route?", &labels, 0)? {
                let targets: Vec<String> = (0..routes.len()).map(format_priority_label).collect();
                if let Some(to) = select_opt_index("Move to priority slot", &targets, from)?
                    && from != to
                {
                    if !has_own_routes && !routes.is_empty() {
                        cfg.agents.entry(agent_name.clone()).or_default().routes = routes.clone();
                    }
                    move_agent_route(&mut cfg, &agent_name, from, to)?;
                    save_app_config(&paths.config_path, &cfg)?;
                    modified = true;
                    println!(
                        "  {} Moved route to {}.",
                        Style::new().green().bold().apply_to("ok"),
                        format_priority_label(to)
                    );
                }
            }
        } else if selected == "Remove a route" {
            let labels = format_route_choice_labels(&routes);
            if let Some(idx) = select_opt_index("Remove which route?", &labels, 0)? {
                if !has_own_routes && !routes.is_empty() {
                    cfg.agents.entry(agent_name.clone()).or_default().routes = routes.clone();
                }
                let removed = remove_agent_route(&mut cfg, &agent_name, idx)?;
                save_app_config(&paths.config_path, &cfg)?;
                modified = true;
                println!(
                    "  {} Removed {} ({} / {}).",
                    Style::new().green().bold().apply_to("ok"),
                    format_priority_label(idx),
                    removed.provider.as_str(),
                    removed.model
                );
            }
        } else if let Some(mode) = pick_approval_interactive(approval)? {
            cfg.agents
                .entry(agent_name.clone())
                .or_default()
                .approval_mode = Some(mode);
            if agent_name == DEFAULT_AGENT_NAME {
                cfg.approval_mode = mode;
            }
            save_app_config(&paths.config_path, &cfg)?;
            modified = true;
            println!(
                "  {} Set approval mode for '{}' to {}.",
                Style::new().green().bold().apply_to("ok"),
                agent_name,
                mode.as_str()
            );
        }
    }

    Ok(modified.then_some(agent_name))
}

fn format_route_choice_labels(routes: &[ModelRoute]) -> Vec<String> {
    routes
        .iter()
        .enumerate()
        .map(|(idx, r)| {
            format!(
                "{:<10} [{}] {} / {} (thinking: {})",
                format_priority_label(idx),
                r.transport.as_str(),
                r.provider.as_str(),
                r.model,
                r.thinking_level.as_str()
            )
        })
        .collect()
}

pub fn run_zenodo_setup_interactive(paths: &CliStoragePaths) -> CoreResult<()> {
    require_interactive_tty("Zenodo setup")?;
    let theme = ColorfulTheme::default();
    let mut config = load_app_config(&paths.config_path)?;

    if confirm_opt("Save or update ZENODO_SANDBOX_TOKEN (0600 vault)?", false)? == Some(true) {
        let tok = prompt_masked_secret("ZENODO_SANDBOX_TOKEN", false)?;
        let _ = set_vault_secret(&paths.secrets_path, "ZENODO_SANDBOX_TOKEN", &tok)?;
    }

    if confirm_opt(
        "Save or update ZENODO_TOKEN (production, 0600 vault)?",
        false,
    )? == Some(true)
    {
        let tok = prompt_masked_secret("ZENODO_TOKEN", false)?;
        let _ = set_vault_secret(&paths.secrets_path, "ZENODO_TOKEN", &tok)?;
    }

    let Some(env_idx) = select_opt_index(
        "Default Zenodo environment",
        &["sandbox", "production"],
        usize::from(config.zenodo.default_environment == ZenodoEnvironment::Production),
    )?
    else {
        return Ok(());
    };
    config.zenodo.default_environment = if env_idx == 1 {
        ZenodoEnvironment::Production
    } else {
        ZenodoEnvironment::Sandbox
    };

    let existing_creator = config.zenodo.default_creators.first().cloned();
    let creator_name: String = Input::with_theme(&theme)
        .with_prompt("Default creator name (blank to keep/skip)")
        .allow_empty(true)
        .default(
            existing_creator
                .as_ref()
                .map_or(String::new(), |c| c.name.clone()),
        )
        .interact_text()
        .map_err(map_dialog_err)?;
    if !creator_name.trim().is_empty() {
        let affiliation: String = Input::with_theme(&theme)
            .with_prompt("Creator affiliation (optional)")
            .allow_empty(true)
            .default(
                existing_creator
                    .as_ref()
                    .and_then(|c| c.affiliation.clone())
                    .unwrap_or_default(),
            )
            .interact_text()
            .map_err(map_dialog_err)?;
        let orcid: String = Input::with_theme(&theme)
            .with_prompt("Creator ORCID (optional, e.g. 0000-0000-0000-0000)")
            .allow_empty(true)
            .default(
                existing_creator
                    .as_ref()
                    .and_then(|c| c.orcid.clone())
                    .unwrap_or_default(),
            )
            .interact_text()
            .map_err(map_dialog_err)?;
        config.zenodo.default_creators = vec![ZenodoCreator {
            name: creator_name.trim().to_string(),
            affiliation: non_empty_opt(&affiliation),
            orcid: non_empty_opt(&orcid),
        }];
    }

    let license: String = Input::with_theme(&theme)
        .with_prompt("Default license (optional, e.g. cc-by-4.0)")
        .allow_empty(true)
        .default(config.zenodo.default_license.clone().unwrap_or_default())
        .interact_text()
        .map_err(map_dialog_err)?;
    config.zenodo.default_license = non_empty_opt(&license);

    let community: String = Input::with_theme(&theme)
        .with_prompt("Default Zenodo community slug (optional)")
        .allow_empty(true)
        .default(config.zenodo.default_community.clone().unwrap_or_default())
        .interact_text()
        .map_err(map_dialog_err)?;
    config.zenodo.default_community = non_empty_opt(&community);

    let keywords_raw: String = Input::with_theme(&theme)
        .with_prompt("Default keywords, comma-separated (optional)")
        .allow_empty(true)
        .default(config.zenodo.default_keywords.join(", "))
        .interact_text()
        .map_err(map_dialog_err)?;
    config.zenodo.default_keywords = keywords_raw
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();

    let contact_email: String = Input::with_theme(&theme)
        .with_prompt("Contact email (optional)")
        .allow_empty(true)
        .default(config.zenodo.contact_email.clone().unwrap_or_default())
        .interact_text()
        .map_err(map_dialog_err)?;
    config.zenodo.contact_email = non_empty_opt(&contact_email);

    save_app_config(&paths.config_path, &config)?;
    println!(
        "  {} Saved Zenodo settings to {}.",
        Style::new().green().bold().apply_to("ok"),
        paths.config_path.display()
    );
    Ok(())
}

pub async fn run_setup_wizard(paths: &CliStoragePaths) -> CoreResult<()> {
    require_interactive_tty("exactory setup")?;
    let theme = ColorfulTheme::default();
    let heading = Style::new().cyan().bold();

    println!("\n{}", heading.apply_to("  [1/5] Exactory Account"));
    if let Err(err) = run_exactory_auth_menu(paths).await {
        eprintln!("  warning: {err}");
    }

    println!("\n{}", heading.apply_to("  [2/5] AI Provider API Keys"));
    loop {
        let mut config = load_app_config(&paths.config_path)?;
        let statuses = list_secret_statuses(&paths.secrets_path, &paths.credentials_path, |k| {
            std::env::var(k).ok()
        })?;
        let ai_items: Vec<_> = statuses
            .into_iter()
            .filter(|s| s.category == "ai")
            .collect();
        let mut labels: Vec<String> = ai_items
            .iter()
            .map(|s| {
                let mark = if s.set {
                    format!("[set: {}]", s.source.as_str())
                } else {
                    "[unset]".into()
                };
                format!("{:<26} {:<19} {}", s.key, mark, s.description)
            })
            .collect();
        labels.push("Configure custom OpenAI-compatible base URL".into());
        labels.push("Continue to agent route priority settings".into());
        let Some(picked) = select_opt_index(
            "Add or update an AI provider key",
            &labels,
            labels.len() - 1,
        )?
        else {
            break;
        };
        if picked == labels.len() - 1 {
            break;
        }
        if picked == labels.len() - 2 {
            let current_url = config
                .providers
                .get("custom")
                .and_then(|p| p.base_url.clone())
                .unwrap_or_default();
            let entered: String = Input::with_theme(&theme)
                .with_prompt("Custom OpenAI-compatible base URL (e.g. http://127.0.0.1:11434/v1)")
                .default(current_url)
                .interact_text()
                .map_err(map_dialog_err)?;
            let parsed = ApiBaseUrl::parse(entered.trim())?;
            config
                .providers
                .entry("custom".into())
                .or_default()
                .base_url = Some(parsed.as_str().to_string());
            save_app_config(&paths.config_path, &config)?;
            println!(
                "  {} Saved custom base URL: {}",
                Style::new().green().bold().apply_to("ok"),
                parsed.as_str()
            );
        } else {
            let key_name = &ai_items[picked].key;
            if let Some(stored) = run_secret_set_interactive(paths, Some(key_name))? {
                println!(
                    "  {} Saved {stored} in 0600 vault.",
                    Style::new().green().bold().apply_to("ok")
                );
            }
        }
    }

    println!(
        "\n{}",
        heading.apply_to("  [3/5] Default Agent Routes (Primary, Secondary, ...) & Approval")
    );
    let _ = run_agent_config_interactive(paths, Some(DEFAULT_AGENT_NAME)).await?;

    println!(
        "\n{}",
        heading.apply_to("  [4/5] Per-Agent Overrides (optional)")
    );
    while confirm_opt(
        "Configure routes for another agent (research, math, writer, reviewer)?",
        false,
    )? == Some(true)
    {
        if run_agent_config_interactive(paths, None).await?.is_none() {
            break;
        }
    }

    println!(
        "\n{}",
        heading.apply_to("  [5/5] Zenodo Credentials & Defaults")
    );
    if confirm_opt("Configure Zenodo tokens and deposit metadata now?", false)? == Some(true) {
        run_zenodo_setup_interactive(paths)?;
    }

    let config = load_app_config(&paths.config_path)?;
    if confirm_opt(
        "Run live connection checks now (including detected harness-exec backends)?",
        true,
    )? == Some(true)
    {
        let timeout = Duration::from_secs(DEFAULT_PROBE_TIMEOUT_SECS);
        let mut reports = Vec::new();
        for target in ProbeTarget::all_targets() {
            let quick = inspect_quick_status(
                target,
                &config,
                &paths.credentials_path,
                &paths.secrets_path,
                &paths.api_base_url,
            );
            if quick.status == ProbeStatus::Configured {
                println!("  probing {}...", target.as_str());
                reports.push(
                    run_live_probe(
                        target,
                        &config,
                        None,
                        &paths.credentials_path,
                        &paths.secrets_path,
                        &paths.api_base_url,
                        timeout,
                    )
                    .await,
                );
            } else {
                reports.push(quick);
            }
        }
        println!("\n{}", render_probe_table(&reports));
    }
    Ok(())
}

fn non_empty_opt(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

pub fn format_agent_list_names(config: &AppConfig) -> Vec<String> {
    let mut names = BTreeSet::new();
    for canonical in CANONICAL_AGENT_NAMES {
        names.insert((*canonical).to_string());
    }
    for key in config.agents.keys() {
        names.insert(key.clone());
    }
    names.into_iter().collect()
}
