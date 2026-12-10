use std::collections::BTreeSet;
use std::io::IsTerminal;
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
    AgentProfile, AppConfig, ApprovalMode, CANONICAL_AGENT_NAMES, ProviderId, ThinkingLevel,
    ZenodoCreator, describe_agent_role, load_app_config, resolve_agent_settings, save_app_config,
    validate_agent_name,
};
use exactory_core::vault::{
    EXACTORY_API_KEY_NAME, KNOWN_SECRETS, list_secret_statuses, normalize_secret_key,
    remove_vault_secret, set_vault_secret,
};
use exactory_core::{PRIVACY_URL, TERMS_URL};
use serde_json::json;

use crate::probe::{
    DEFAULT_PROBE_TIMEOUT_SECS, ProbeStatus, ProbeTarget, inspect_quick_status, run_live_probe,
};
use crate::ui::render_probe_table;

#[derive(Debug, Clone)]
pub struct CliStoragePaths {
    pub cwd: PathBuf,
    pub api_base_url: ApiBaseUrl,
    pub config_path: PathBuf,
    pub secrets_path: PathBuf,
    pub credentials_path: PathBuf,
}

fn require_interactive_tty(action: &str) -> CoreResult<()> {
    if !std::io::stdin().is_terminal() {
        return Err(CoreError::Usage(format!(
            "{action} requires an interactive terminal (pass explicit flags or --stdin / --password-stdin for non-interactive use)"
        )));
    }
    Ok(())
}

fn map_dialog_err(err: dialoguer::Error) -> CoreError {
    CoreError::Validation(format!("interactive prompt aborted: {err}"))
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
        labels.push("Cancel".into());
        let picked = Select::with_theme(&theme)
            .with_prompt("Select credential to store securely (0600)")
            .items(&labels)
            .default(0)
            .interact()
            .map_err(map_dialog_err)?;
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
    let picked = Select::with_theme(&theme)
        .with_prompt(format!(
            "Exactory account ({})",
            paths.api_base_url.as_str()
        ))
        .items(choices)
        .default(0)
        .interact()
        .map_err(map_dialog_err)?;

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
            let now = Confirm::with_theme(&theme)
                .with_prompt("Already confirmed your email and ready to issue the API key now?")
                .default(false)
                .interact()
                .map_err(map_dialog_err)?;
            if now {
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

pub fn pick_provider_interactive(current: Option<ProviderId>) -> CoreResult<Option<ProviderId>> {
    require_interactive_tty("provider selection")?;
    let theme = ColorfulTheme::default();
    let mut items: Vec<String> = ProviderId::ALL
        .iter()
        .map(|kind| {
            let tag = if kind.is_cli_exec() {
                "cli-exec"
            } else {
                "http api"
            };
            format!(
                "{:<12} ({tag}, default: {})",
                kind.as_str(),
                kind.default_model()
            )
        })
        .collect();
    items.push("Cancel".into());
    let default_idx = current
        .and_then(|cur| ProviderId::ALL.iter().position(|k| *k == cur))
        .unwrap_or(0);
    let picked = Select::with_theme(&theme)
        .with_prompt("Select provider")
        .items(&items)
        .default(default_idx)
        .interact()
        .map_err(map_dialog_err)?;
    Ok(ProviderId::ALL.get(picked).copied())
}

pub fn pick_model_interactive(
    kind: ProviderId,
    current: Option<&str>,
) -> CoreResult<Option<String>> {
    require_interactive_tty("model selection")?;
    let theme = ColorfulTheme::default();
    let suggestions = kind.suggested_models();
    let mut items: Vec<String> = suggestions.iter().map(|s| (*s).to_string()).collect();
    if let Some(cur) = current
        && !cur.trim().is_empty()
        && !items.iter().any(|s| s == cur)
    {
        items.insert(0, cur.to_string());
    }
    items.push("Enter custom model ID...".into());
    items.push("Cancel".into());
    let default_idx = current
        .and_then(|cur| items.iter().position(|s| s == cur))
        .unwrap_or(0);
    let picked = Select::with_theme(&theme)
        .with_prompt(format!("Select model for {}", kind.as_str()))
        .items(&items)
        .default(default_idx)
        .interact()
        .map_err(map_dialog_err)?;
    if picked == items.len() - 1 {
        return Ok(None);
    }
    if picked == items.len() - 2 {
        let entered: String = Input::with_theme(&theme)
            .with_prompt("Model ID")
            .default(current.unwrap_or(kind.default_model()).to_string())
            .interact_text()
            .map_err(map_dialog_err)?;
        let trimmed = entered.trim();
        return Ok((!trimmed.is_empty()).then(|| trimmed.to_string()));
    }
    Ok(Some(items[picked].clone()))
}

pub fn pick_thinking_interactive(current: ThinkingLevel) -> CoreResult<Option<ThinkingLevel>> {
    require_interactive_tty("thinking level selection")?;
    let theme = ColorfulTheme::default();
    let mut items: Vec<&str> = ThinkingLevel::ALL.iter().map(|l| l.as_str()).collect();
    items.push("cancel");
    let default_idx = ThinkingLevel::ALL
        .iter()
        .position(|l| *l == current)
        .unwrap_or(3);
    let picked = Select::with_theme(&theme)
        .with_prompt("Select thinking level")
        .items(&items)
        .default(default_idx)
        .interact()
        .map_err(map_dialog_err)?;
    Ok(ThinkingLevel::ALL.get(picked).copied())
}

pub fn pick_approval_interactive(current: ApprovalMode) -> CoreResult<Option<ApprovalMode>> {
    require_interactive_tty("approval mode selection")?;
    let theme = ColorfulTheme::default();
    let mut items: Vec<String> = ApprovalMode::ALL
        .iter()
        .map(|mode| format!("{:<10}  {}", mode.as_str(), mode.describe()))
        .collect();
    items.push("Cancel".into());
    let default_idx = ApprovalMode::ALL
        .iter()
        .position(|m| *m == current)
        .unwrap_or(1);
    let picked = Select::with_theme(&theme)
        .with_prompt("Select file-edit & bash approval mode")
        .items(&items)
        .default(default_idx)
        .interact()
        .map_err(map_dialog_err)?;
    Ok(ApprovalMode::ALL.get(picked).copied())
}

pub fn run_agent_config_interactive(
    paths: &CliStoragePaths,
    initial_agent: Option<&str>,
) -> CoreResult<Option<String>> {
    require_interactive_tty("agent profile configuration")?;
    let theme = ColorfulTheme::default();
    let mut config = load_app_config(&paths.config_path)?;

    let agent_name = if let Some(given) = initial_agent {
        validate_agent_name(given)?
    } else {
        let mut names = BTreeSet::new();
        for c in CANONICAL_AGENT_NAMES {
            names.insert((*c).to_string());
        }
        for k in config.agents.keys() {
            names.insert(k.clone());
        }
        let ordered: Vec<String> = names.into_iter().collect();
        let mut items: Vec<String> = ordered
            .iter()
            .map(|n| format!("{:<12}  {}", n, describe_agent_role(n)))
            .collect();
        items.push("Create custom agent profile...".into());
        items.push("Done".into());
        let picked = Select::with_theme(&theme)
            .with_prompt("Select agent profile to configure")
            .items(&items)
            .default(0)
            .interact()
            .map_err(map_dialog_err)?;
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

    let current = resolve_agent_settings(&config, Some(&agent_name), None, None, None, None);
    let Some(provider) = pick_provider_interactive(current.provider)? else {
        return Ok(None);
    };
    let Some(model) = pick_model_interactive(provider, current.model.as_deref())? else {
        return Ok(None);
    };
    let Some(thinking) = pick_thinking_interactive(current.thinking_level)? else {
        return Ok(None);
    };
    let Some(approval) = pick_approval_interactive(current.approval_mode)? else {
        return Ok(None);
    };

    config.agents.insert(
        agent_name.clone(),
        AgentProfile {
            provider: Some(provider),
            model: Some(model.clone()),
            thinking_level: Some(thinking),
            approval_mode: Some(approval),
        },
    );
    if agent_name == "default" {
        config.default_provider = Some(provider);
        config.approval_mode = approval;
    }
    let prov_entry = config
        .providers
        .entry(provider.as_str().into())
        .or_default();
    if prov_entry.default_model.is_none() {
        prov_entry.default_model = Some(model.clone());
    }
    if prov_entry.thinking_level.is_none() {
        prov_entry.thinking_level = Some(thinking);
    }
    save_app_config(&paths.config_path, &config)?;
    println!(
        "  {} Saved agent '{}' -> {} / {} (thinking: {}, approval: {}).",
        Style::new().green().bold().apply_to("ok"),
        agent_name,
        provider.as_str(),
        model,
        thinking.as_str(),
        approval.as_str()
    );
    Ok(Some(agent_name))
}

pub fn run_zenodo_setup_interactive(paths: &CliStoragePaths) -> CoreResult<()> {
    require_interactive_tty("Zenodo setup")?;
    let theme = ColorfulTheme::default();
    let mut config = load_app_config(&paths.config_path)?;

    if Confirm::with_theme(&theme)
        .with_prompt("Save or update ZENODO_SANDBOX_TOKEN (0600 vault)?")
        .default(false)
        .interact()
        .map_err(map_dialog_err)?
    {
        let tok = prompt_masked_secret("ZENODO_SANDBOX_TOKEN", false)?;
        let _ = set_vault_secret(&paths.secrets_path, "ZENODO_SANDBOX_TOKEN", &tok)?;
    }

    if Confirm::with_theme(&theme)
        .with_prompt("Save or update ZENODO_TOKEN (production, 0600 vault)?")
        .default(false)
        .interact()
        .map_err(map_dialog_err)?
    {
        let tok = prompt_masked_secret("ZENODO_TOKEN", false)?;
        let _ = set_vault_secret(&paths.secrets_path, "ZENODO_TOKEN", &tok)?;
    }

    let env_idx = Select::with_theme(&theme)
        .with_prompt("Default Zenodo environment")
        .items(["sandbox", "production"])
        .default(usize::from(
            config.zenodo.default_environment == ZenodoEnvironment::Production,
        ))
        .interact()
        .map_err(map_dialog_err)?;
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
        labels.push("Continue to default model settings".into());
        let picked = Select::with_theme(&theme)
            .with_prompt("Add or update an AI provider key")
            .items(&labels)
            .default(labels.len() - 1)
            .interact()
            .map_err(map_dialog_err)?;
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
        heading.apply_to("  [3/5] Default Model, Thinking Level & Approval Mode")
    );
    let _ = run_agent_config_interactive(paths, Some("default"))?;

    println!(
        "\n{}",
        heading.apply_to("  [4/5] Per-Agent Overrides (optional)")
    );
    while Confirm::with_theme(&theme)
        .with_prompt("Configure a specific agent profile (research, math, writer, reviewer)?")
        .default(false)
        .interact()
        .map_err(map_dialog_err)?
    {
        if run_agent_config_interactive(paths, None)?.is_none() {
            break;
        }
    }

    println!(
        "\n{}",
        heading.apply_to("  [5/5] Zenodo Credentials & Defaults")
    );
    if Confirm::with_theme(&theme)
        .with_prompt("Configure Zenodo tokens and deposit metadata now?")
        .default(false)
        .interact()
        .map_err(map_dialog_err)?
    {
        run_zenodo_setup_interactive(paths)?;
    }

    let config = load_app_config(&paths.config_path)?;
    if Confirm::with_theme(&theme)
        .with_prompt("Run live connection checks now (including detected CLI exec backends)?")
        .default(true)
        .interact()
        .map_err(map_dialog_err)?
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
