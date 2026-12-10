use std::io::{IsTerminal, Read};
use std::time::Duration;

use exactory_agent::probe::{ProbeStatus, ProbeTarget, inspect_quick_status, run_live_probe};
use exactory_agent::ui::{
    format_logo, prompt_update_confirmation, render_agent_routes_table, render_agents_table,
    render_probe_table, render_secrets_table, render_zenodo_summary,
};
use exactory_agent::wizard::{
    CliStoragePaths, prompt_masked_secret, remove_named_secret, run_agent_config_interactive,
    run_exactory_auth_menu, run_exactory_code_exchange, run_exactory_code_request,
    run_exactory_password_login, run_exactory_password_signup, run_secret_set_interactive,
    run_setup_wizard, run_zenodo_setup_interactive, store_named_secret,
};
use exactory_core::config::ApiBaseUrl;
use exactory_core::draft::ZenodoEnvironment;
use exactory_core::error::{CoreError, CoreResult, EXIT_CODE_ERROR, EXIT_CODE_OK};
use exactory_core::secret::SecretString;
use exactory_core::settings::{
    ApprovalMode, ExecutionTransport, ModelRoute, ProviderId, ThinkingLevel, UpdateMode,
    ZenodoCreator, effective_agent_routes, format_priority_label, load_app_config,
    move_agent_route, parse_priority_index, remove_agent_route, resolve_agent_settings,
    save_app_config, upsert_agent_route, validate_agent_name,
};
use exactory_core::update::{
    FOREGROUND_LOCK_POLL_MS, FOREGROUND_LOCK_WAIT_MS, ForegroundUpdateRequest,
    PLUGIN_ARCHIVE_TIMEOUT_SECS, PLUGIN_CHECKSUM_TIMEOUT_SECS, UPDATE_MODE_ENV_NAME,
    UpdateEndpoints, UpdateRuntimeOptions, execute_foreground_update, format_shadow_notice,
    is_process_auto_update_eligible, parse_strict_update_mode, resolve_current_unix,
    resolve_effective_update_mode, run_background_update,
};
use exactory_core::vault::{SecretSource, list_secret_statuses, resolve_secret_with_source};
use exactory_core::{CLI_VERSION_STR, PRIVACY_URL, TERMS_URL};
use serde_json::{Value, json};
use tracing::debug;
use zeroize::Zeroize;

use crate::cli::{
    AgentConfigCommand, AgentRouteCommand, ConfigCommand, KeysCommand, ProviderConfigCommand,
    ZenodoCommand, ZenodoEnvArg, ZenodoSetArgs, ZenodoTokenCommand,
};
use crate::dispatch::RuntimeContext;
use crate::{write_stdout, write_stdout_line};

const MAX_STDIN_SECRET_BYTES: u64 = 16 * 1024;

fn print_json(value: &Value) -> CoreResult<()> {
    let rendered = serde_json::to_string_pretty(value)
        .map_err(|e| CoreError::Json(format!("failed to format JSON output: {e}")))?;
    write_stdout_line(&rendered)
}

pub fn read_secret_from_stdin(label: &str) -> CoreResult<SecretString> {
    let mut raw = Vec::new();
    std::io::stdin()
        .take(MAX_STDIN_SECRET_BYTES.saturating_add(1))
        .read_to_end(&mut raw)
        .map_err(|e| CoreError::Validation(format!("failed reading {label} from stdin: {e}")))?;
    if raw.len() as u64 > MAX_STDIN_SECRET_BYTES {
        raw.zeroize();
        return Err(CoreError::Usage(format!(
            "{label} exceeds {MAX_STDIN_SECRET_BYTES}-byte limit"
        )));
    }
    let mut text = String::from_utf8(raw)
        .map_err(|_| CoreError::Usage(format!("{label} from stdin must be valid UTF-8")))?;
    let trimmed = text.lines().next().unwrap_or("").trim().to_string();
    text.zeroize();
    if trimmed.is_empty() {
        return Err(CoreError::Usage(format!(
            "{label} from stdin must not be empty"
        )));
    }
    Ok(SecretString::new(trimmed))
}

pub async fn dispatch_setup(paths: &CliStoragePaths) -> CoreResult<i32> {
    write_stdout(&format!("\n{}", format_logo()))?;
    run_setup_wizard(paths).await?;
    Ok(EXIT_CODE_OK)
}

pub async fn dispatch_connect(
    paths: &CliStoragePaths,
    target: Option<String>,
    all: bool,
    quick: bool,
    agent: Option<String>,
    timeout_secs: u64,
    as_json: bool,
) -> CoreResult<i32> {
    let config = load_app_config(&paths.config_path)?;
    let timeout = Duration::from_secs(timeout_secs.clamp(1, 300));
    let mut exit_code = EXIT_CODE_OK;

    let reports = if let Some(ref raw_target) = target {
        if raw_target.eq_ignore_ascii_case("all") {
            probe_all_targets(paths, &config, agent.as_deref(), quick, timeout, as_json).await
        } else if raw_target.eq_ignore_ascii_case("zenodo") {
            let mut out = Vec::new();
            for env in [ZenodoEnvironment::Sandbox, ZenodoEnvironment::Production] {
                let t = ProbeTarget::Zenodo(env);
                if quick {
                    out.push(inspect_quick_status(
                        t,
                        &config,
                        &paths.credentials_path,
                        &paths.secrets_path,
                        &paths.api_base_url,
                    ));
                } else {
                    if !as_json {
                        eprintln!("probing {}...", t.as_str());
                    }
                    out.push(
                        run_live_probe(
                            t,
                            &config,
                            agent.as_deref(),
                            &paths.credentials_path,
                            &paths.secrets_path,
                            &paths.api_base_url,
                            timeout,
                        )
                        .await,
                    );
                }
            }
            out
        } else {
            let parsed = ProbeTarget::parse_label(raw_target)
                .map_err(|e| CoreError::Usage(e.to_string()))?;
            let report = if quick {
                inspect_quick_status(
                    parsed,
                    &config,
                    &paths.credentials_path,
                    &paths.secrets_path,
                    &paths.api_base_url,
                )
            } else {
                if !as_json {
                    eprintln!("probing {}...", parsed.as_str());
                }
                let res = run_live_probe(
                    parsed,
                    &config,
                    agent.as_deref(),
                    &paths.credentials_path,
                    &paths.secrets_path,
                    &paths.api_base_url,
                    timeout,
                )
                .await;
                if res.status != ProbeStatus::Connected {
                    exit_code = EXIT_CODE_ERROR;
                }
                res
            };
            vec![report]
        }
    } else if all {
        probe_all_targets(paths, &config, agent.as_deref(), quick, timeout, as_json).await
    } else {
        ProbeTarget::all_targets()
            .into_iter()
            .map(|t| {
                inspect_quick_status(
                    t,
                    &config,
                    &paths.credentials_path,
                    &paths.secrets_path,
                    &paths.api_base_url,
                )
            })
            .collect()
    };

    if as_json {
        let val = serde_json::to_value(&reports).map_err(|e| CoreError::Json(e.to_string()))?;
        print_json(&val)?;
    } else {
        write_stdout_line(&format!("\n{}", render_probe_table(&reports)))?;
        if target.is_none() && !all {
            write_stdout_line(
                "Run `exactory connect <target>` (e.g. `exactory connect codex-cli`) or `exactory connect --all` for live checks.",
            )?;
        }
    }
    Ok(exit_code)
}

async fn probe_all_targets(
    paths: &CliStoragePaths,
    config: &exactory_core::settings::AppConfig,
    agent: Option<&str>,
    quick: bool,
    timeout: Duration,
    as_json: bool,
) -> Vec<exactory_agent::probe::ConnectionProbeReport> {
    let mut out = Vec::new();
    for target in ProbeTarget::all_targets() {
        let snap = inspect_quick_status(
            target,
            config,
            &paths.credentials_path,
            &paths.secrets_path,
            &paths.api_base_url,
        );
        if !quick && snap.status == ProbeStatus::Configured {
            if !as_json {
                eprintln!("probing {}...", target.as_str());
            }
            out.push(
                run_live_probe(
                    target,
                    config,
                    agent,
                    &paths.credentials_path,
                    &paths.secrets_path,
                    &paths.api_base_url,
                    timeout,
                )
                .await,
            );
        } else {
            out.push(snap);
        }
    }
    out
}

pub async fn dispatch_config(paths: &CliStoragePaths, action: ConfigCommand) -> CoreResult<i32> {
    match action {
        ConfigCommand::Show => {
            let config = load_app_config(&paths.config_path)?;
            let val = serde_json::to_value(&config).map_err(|e| CoreError::Json(e.to_string()))?;
            print_json(&val)?;
        }
        ConfigCommand::Path => {
            print_json(&json!({
                "config": paths.config_path.display().to_string(),
                "secrets": paths.secrets_path.display().to_string(),
                "credentials": paths.credentials_path.display().to_string(),
            }))?;
        }
        ConfigCommand::SetDefault {
            provider,
            agent,
            approval,
            update_mode,
            api_url,
        } => {
            let mut config = load_app_config(&paths.config_path)?;
            if let Some(raw_provider) = provider {
                config.default_provider = Some(ProviderId::parse_label(&raw_provider)?);
            }
            if let Some(raw_agent) = agent {
                config.default_agent = validate_agent_name(&raw_agent)?;
            }
            if let Some(raw_approval) = approval {
                config.approval_mode = ApprovalMode::parse_label(&raw_approval)?;
            }
            if let Some(raw_update_mode) = update_mode {
                let env_update_mode = std::env::var(UPDATE_MODE_ENV_NAME).ok();
                let _ = parse_strict_update_mode(config.update_mode, env_update_mode.as_deref())?;
                config.update_mode = UpdateMode::parse_label(&raw_update_mode)?;
            }
            if let Some(raw_url) = api_url {
                let parsed = ApiBaseUrl::parse(raw_url.trim())?;
                config.api_base_url = Some(parsed.as_str().to_string());
            }
            save_app_config(&paths.config_path, &config)?;
            let val = serde_json::to_value(&config).map_err(|e| CoreError::Json(e.to_string()))?;
            print_json(&val)?;
        }
        ConfigCommand::Provider { action: sub } => match sub {
            ProviderConfigCommand::Set {
                provider,
                model,
                thinking,
                base_url,
                binary,
                api_version,
            } => {
                let kind = ProviderId::parse_label(&provider)?;
                let mut config = load_app_config(&paths.config_path)?;
                let entry = config.providers.entry(kind.as_str().into()).or_default();
                if let Some(m) = model {
                    entry.default_model = non_empty_trimmed(&m);
                }
                if let Some(t) = thinking {
                    entry.thinking_level = Some(ThinkingLevel::parse_label(&t)?);
                }
                if let Some(u) = base_url {
                    let parsed = ApiBaseUrl::parse(u.trim())?;
                    entry.base_url = Some(parsed.as_str().to_string());
                }
                if let Some(b) = binary {
                    entry.binary = non_empty_trimmed(&b);
                }
                if let Some(v) = api_version {
                    entry.api_version = non_empty_trimmed(&v);
                }
                let updated = entry.clone();
                save_app_config(&paths.config_path, &config)?;
                print_json(&json!({
                    "provider": kind.as_str(),
                    "settings": updated,
                }))?;
            }
        },
        ConfigCommand::Agent { action: sub } => match sub {
            AgentConfigCommand::List { json: as_json } => {
                let config = load_app_config(&paths.config_path)?;
                if as_json {
                    let val = serde_json::to_value(&config.agents)
                        .map_err(|e| CoreError::Json(e.to_string()))?;
                    print_json(&json!({
                        "default_agent": config.default_agent,
                        "agents": val,
                    }))?;
                } else {
                    write_stdout_line(&format!(
                        "\n{}",
                        render_agents_table(&config, &config.default_agent)
                    ))?;
                }
            }
            AgentConfigCommand::Show { name } => {
                let clean = validate_agent_name(&name)?;
                let config = load_app_config(&paths.config_path)?;
                let resolved =
                    resolve_agent_settings(&config, Some(&clean), None, None, None, None);
                let val =
                    serde_json::to_value(&resolved).map_err(|e| CoreError::Json(e.to_string()))?;
                print_json(&val)?;
            }
            AgentConfigCommand::Set {
                name,
                transport,
                provider,
                model,
                thinking,
                approval,
            } => {
                let clean = validate_agent_name(&name)?;
                let has_flags = transport.is_some()
                    || provider.is_some()
                    || model.is_some()
                    || thinking.is_some()
                    || approval.is_some();
                if !has_flags {
                    let _ = run_agent_config_interactive(paths, Some(&clean)).await?;
                    return Ok(EXIT_CODE_OK);
                }
                let mut config = load_app_config(&paths.config_path)?;
                let parsed_transport = transport
                    .as_deref()
                    .map(ExecutionTransport::parse_label)
                    .transpose()?;
                let parsed_provider = provider
                    .as_deref()
                    .map(ProviderId::parse_label)
                    .transpose()?;
                let parsed_thinking = thinking
                    .as_deref()
                    .map(ThinkingLevel::parse_label)
                    .transpose()?;
                if let (Some(t), Some(p)) = (parsed_transport, parsed_provider)
                    && p.transport() != t
                {
                    return Err(CoreError::Usage(format!(
                        "provider '{}' uses transport '{}', not '{}'",
                        p.as_str(),
                        p.transport().as_str(),
                        t.as_str()
                    )));
                }
                if let Some(a) = approval {
                    config
                        .agents
                        .entry(clean.clone())
                        .or_default()
                        .approval_mode = Some(ApprovalMode::parse_label(&a)?);
                }
                let current = resolve_agent_settings(&config, Some(&clean), None, None, None, None);
                if parsed_provider.is_some() || model.is_some() || parsed_thinking.is_some() {
                    if let Some(active_provider) = parsed_provider.or(current.provider) {
                        let chosen_transport =
                            parsed_transport.unwrap_or_else(|| active_provider.transport());
                        let chosen_model = model
                            .as_deref()
                            .and_then(non_empty_trimmed)
                            .or(current.model)
                            .unwrap_or_else(|| active_provider.default_model().to_string());
                        let chosen_thinking = parsed_thinking.unwrap_or(current.thinking_level);
                        let primary = ModelRoute::new(
                            chosen_transport,
                            active_provider,
                            chosen_model,
                            chosen_thinking,
                        )?;
                        let _ = upsert_agent_route(&mut config, &clean, Some(0), primary)?;
                    } else {
                        let entry = config.agents.entry(clean.clone()).or_default();
                        if let Some(m) = model {
                            entry.model = non_empty_trimmed(&m);
                        }
                        if let Some(t) = parsed_thinking {
                            entry.thinking_level = Some(t);
                        }
                    }
                }
                save_app_config(&paths.config_path, &config)?;
                let resolved =
                    resolve_agent_settings(&config, Some(&clean), None, None, None, None);
                let val =
                    serde_json::to_value(&resolved).map_err(|e| CoreError::Json(e.to_string()))?;
                print_json(&val)?;
            }
            AgentConfigCommand::Route { action: route_cmd } => {
                dispatch_agent_route(paths, route_cmd)?;
            }
            AgentConfigCommand::Remove { name } => {
                let clean = validate_agent_name(&name)?;
                let mut config = load_app_config(&paths.config_path)?;
                let removed = config.agents.remove(&clean).is_some();
                if removed {
                    save_app_config(&paths.config_path, &config)?;
                }
                print_json(&json!({ "agent": clean, "removed": removed }))?;
            }
        },
    }
    Ok(EXIT_CODE_OK)
}

pub fn dispatch_keys(paths: &CliStoragePaths, action: KeysCommand) -> CoreResult<i32> {
    match action {
        KeysCommand::List { json: as_json } => {
            let statuses =
                list_secret_statuses(&paths.secrets_path, &paths.credentials_path, |k| {
                    std::env::var(k).ok()
                })?;
            if as_json {
                let val =
                    serde_json::to_value(&statuses).map_err(|e| CoreError::Json(e.to_string()))?;
                print_json(&val)?;
            } else {
                write_stdout_line(&format!(
                    "\n{}",
                    render_secrets_table(&statuses, &paths.secrets_path, &paths.credentials_path)
                ))?;
            }
        }
        KeysCommand::Set { key, stdin } => {
            if stdin {
                let Some(raw_key) = key else {
                    return Err(CoreError::Usage(
                        "pass the secret key name when using --stdin (e.g. `exactory keys set openai --stdin`)"
                            .into(),
                    ));
                };
                let secret = read_secret_from_stdin(&raw_key)?;
                let saved = store_named_secret(paths, &raw_key, &secret, None, None)?;
                print_json(&json!({ "key": saved, "stored": true }))?;
            } else if let Some(saved) = run_secret_set_interactive(paths, key.as_deref())? {
                print_json(&json!({ "key": saved, "stored": true }))?;
            }
        }
        KeysCommand::Remove { key } => {
            let (normalized, removed) = remove_named_secret(paths, &key)?;
            print_json(&json!({ "key": normalized, "removed": removed }))?;
        }
    }
    Ok(EXIT_CODE_OK)
}

pub async fn dispatch_zenodo(paths: &CliStoragePaths, action: ZenodoCommand) -> CoreResult<i32> {
    match action {
        ZenodoCommand::Show { json: as_json } => {
            let config = load_app_config(&paths.config_path)?;
            let sbx_env = std::env::var("ZENODO_SANDBOX_TOKEN").ok();
            let prod_env = std::env::var("ZENODO_TOKEN").ok();
            let sbx_src = resolve_secret_with_source(
                "ZENODO_SANDBOX_TOKEN",
                sbx_env.as_deref(),
                &paths.secrets_path,
            )?
            .1;
            let prod_src = resolve_secret_with_source(
                "ZENODO_TOKEN",
                prod_env.as_deref(),
                &paths.secrets_path,
            )?
            .1;
            if as_json {
                print_json(&json!({
                    "settings": config.zenodo,
                    "tokens": {
                        "sandbox": { "set": sbx_src != SecretSource::None, "source": sbx_src },
                        "production": { "set": prod_src != SecretSource::None, "source": prod_src },
                    }
                }))?;
            } else {
                write_stdout_line(&format!(
                    "\n{}",
                    render_zenodo_summary(&config.zenodo, sbx_src, prod_src)
                ))?;
            }
        }
        ZenodoCommand::Setup => {
            run_zenodo_setup_interactive(paths)?;
        }
        ZenodoCommand::Set(args) => apply_zenodo_set(paths, *args)?,
        ZenodoCommand::Token { action: sub } => match sub {
            ZenodoTokenCommand::Set { env, stdin } => {
                let key_name = match env {
                    ZenodoEnvArg::Sandbox => "ZENODO_SANDBOX_TOKEN",
                    ZenodoEnvArg::Production => "ZENODO_TOKEN",
                };
                let secret = if stdin {
                    read_secret_from_stdin(key_name)?
                } else {
                    prompt_masked_secret(key_name, false)?
                };
                let saved = store_named_secret(paths, key_name, &secret, None, None)?;
                print_json(&json!({ "key": saved, "stored": true }))?;
            }
            ZenodoTokenCommand::Remove { env } => {
                let key_name = match env {
                    ZenodoEnvArg::Sandbox => "ZENODO_SANDBOX_TOKEN",
                    ZenodoEnvArg::Production => "ZENODO_TOKEN",
                };
                let (normalized, removed) = remove_named_secret(paths, key_name)?;
                print_json(&json!({ "key": normalized, "removed": removed }))?;
            }
        },
        ZenodoCommand::Verify { env, timeout, json } => {
            let target = match env.as_deref().unwrap_or("all") {
                "sandbox" => "zenodo-sandbox",
                "production" | "prod" => "zenodo-production",
                "all" => "zenodo",
                other => {
                    return Err(CoreError::Usage(format!(
                        "invalid Zenodo environment '{other}'; choose sandbox, production, or all"
                    )));
                }
            };
            return dispatch_connect(
                paths,
                Some(target.into()),
                false,
                false,
                None,
                timeout,
                json,
            )
            .await;
        }
    }
    Ok(EXIT_CODE_OK)
}

fn apply_zenodo_set(paths: &CliStoragePaths, args: ZenodoSetArgs) -> CoreResult<()> {
    let mut config = load_app_config(&paths.config_path)?;
    if let Some(env) = args.default_env {
        config.zenodo.default_environment = match env {
            ZenodoEnvArg::Sandbox => ZenodoEnvironment::Sandbox,
            ZenodoEnvArg::Production => ZenodoEnvironment::Production,
        };
    }
    if let Some(u) = args.sandbox_url {
        let parsed = ApiBaseUrl::parse(u.trim())?;
        config.zenodo.sandbox_api_url = Some(parsed.as_str().to_string());
    }
    if let Some(u) = args.production_url {
        let parsed = ApiBaseUrl::parse(u.trim())?;
        config.zenodo.production_api_url = Some(parsed.as_str().to_string());
    }
    if let Some(name) = args.creator_name {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            config.zenodo.default_creators.clear();
        } else {
            config.zenodo.default_creators = vec![ZenodoCreator {
                name: trimmed.to_string(),
                affiliation: args.creator_affiliation.and_then(|s| non_empty_trimmed(&s)),
                orcid: args.creator_orcid.and_then(|s| non_empty_trimmed(&s)),
            }];
        }
    }
    if let Some(lic) = args.license {
        config.zenodo.default_license = non_empty_trimmed(&lic);
    }
    if let Some(comm) = args.community {
        config.zenodo.default_community = non_empty_trimmed(&comm);
    }
    if let Some(ut) = args.upload_type {
        config.zenodo.default_upload_type = non_empty_trimmed(&ut);
    }
    if let Some(ar) = args.access_right {
        config.zenodo.default_access_right = non_empty_trimmed(&ar);
    }
    if let Some(kw) = args.keywords {
        config.zenodo.default_keywords = kw
            .into_iter()
            .flat_map(|item| {
                item.split(',')
                    .map(|part| part.trim().to_string())
                    .collect::<Vec<_>>()
            })
            .filter(|s| !s.is_empty())
            .collect();
    }
    if let Some(email) = args.contact_email {
        config.zenodo.contact_email = non_empty_trimmed(&email);
    }
    if let Some(orcid) = args.orcid {
        config.zenodo.orcid_id = non_empty_trimmed(&orcid);
    }
    save_app_config(&paths.config_path, &config)?;
    let val = serde_json::to_value(&config.zenodo).map_err(|e| CoreError::Json(e.to_string()))?;
    print_json(&val)
}

pub async fn dispatch_signup(
    paths: &CliStoragePaths,
    email: String,
    password_stdin: bool,
) -> CoreResult<i32> {
    let password = if password_stdin {
        read_secret_from_stdin("password")?
    } else {
        eprintln!("By registering, you agree to {TERMS_URL} and {PRIVACY_URL}.");
        prompt_masked_secret("Password (12 to 72 characters)", true)?
    };
    run_exactory_password_signup(paths, &email, &password).await?;
    eprintln!(
        "Check {email} to confirm your account, then run `exactory login --email {email} --password` to issue and save an API key."
    );
    print_json(&json!({ "email": email, "status": "confirmation_sent" }))?;
    Ok(EXIT_CODE_OK)
}

pub async fn dispatch_login(
    paths: &CliStoragePaths,
    email: Option<String>,
    code: Option<String>,
    password: bool,
    password_stdin: bool,
    label: Option<String>,
) -> CoreResult<i32> {
    let Some(email_str) = email else {
        if code.is_some() || password || password_stdin {
            return Err(CoreError::Usage(
                "--email is required when passing --code, --password, or --password-stdin".into(),
            ));
        }
        run_exactory_auth_menu(paths).await?;
        return Ok(EXIT_CODE_OK);
    };

    if password || password_stdin {
        let secret = if password_stdin {
            read_secret_from_stdin("password")?
        } else {
            prompt_masked_secret("Password", false)?
        };
        let (saved_label, saved_path) =
            run_exactory_password_login(paths, &email_str, &secret, label.as_deref()).await?;
        print_json(&json!({
            "email": email_str,
            "label": saved_label,
            "saved_to": saved_path.display().to_string(),
        }))?;
        return Ok(EXIT_CODE_OK);
    }

    if let Some(code_str) = code {
        let (saved_label, saved_path) =
            run_exactory_code_exchange(paths, &email_str, &code_str, label.as_deref()).await?;
        print_json(&json!({
            "email": email_str,
            "label": saved_label,
            "saved_to": saved_path.display().to_string(),
        }))?;
    } else {
        run_exactory_code_request(paths, &email_str).await?;
        eprintln!(
            "Check {email_str} for your one-time code, then run `exactory login --email {email_str} --code <code>`."
        );
        eprintln!("By using the code, you agree to {TERMS_URL} and {PRIVACY_URL}.");
        print_json(&json!({ "email": email_str, "status": "code_sent" }))?;
    }
    Ok(EXIT_CODE_OK)
}

fn dispatch_agent_route(paths: &CliStoragePaths, action: AgentRouteCommand) -> CoreResult<()> {
    match action {
        AgentRouteCommand::List {
            agent,
            json: as_json,
        } => {
            let clean = validate_agent_name(&agent)?;
            let config = load_app_config(&paths.config_path)?;
            if as_json {
                let items: Vec<Value> = effective_agent_routes(&config, &clean)
                    .into_iter()
                    .enumerate()
                    .map(|(idx, route)| {
                        json!({
                            "priority": idx + 1,
                            "label": format_priority_label(idx),
                            "transport": route.transport,
                            "provider": route.provider,
                            "model": route.model,
                            "thinking_level": route.thinking_level,
                        })
                    })
                    .collect();
                print_json(&json!({ "agent": clean, "routes": items }))?;
            } else {
                write_stdout_line(&format!(
                    "\n{}",
                    render_agent_routes_table(&config, &clean, &paths.secrets_path)
                ))?;
            }
        }
        AgentRouteCommand::Set {
            agent,
            priority,
            transport,
            provider,
            model,
            thinking,
        } => {
            let idx = parse_priority_index(&priority)?;
            let route = ModelRoute::new(
                ExecutionTransport::parse_label(&transport)?,
                ProviderId::parse_label(&provider)?,
                model,
                ThinkingLevel::parse_label(&thinking)?,
            )?;
            let mut config = load_app_config(&paths.config_path)?;
            let placed = upsert_agent_route(&mut config, &agent, Some(idx), route)?;
            save_app_config(&paths.config_path, &config)?;
            let clean = validate_agent_name(&agent)?;
            print_json(&json!({
                "agent": clean,
                "priority": placed + 1,
                "label": format_priority_label(placed),
                "routes": effective_agent_routes(&config, &clean),
            }))?;
        }
        AgentRouteCommand::Add {
            agent,
            transport,
            provider,
            model,
            thinking,
        } => {
            let route = ModelRoute::new(
                ExecutionTransport::parse_label(&transport)?,
                ProviderId::parse_label(&provider)?,
                model,
                ThinkingLevel::parse_label(&thinking)?,
            )?;
            let mut config = load_app_config(&paths.config_path)?;
            let placed = upsert_agent_route(&mut config, &agent, None, route)?;
            save_app_config(&paths.config_path, &config)?;
            let clean = validate_agent_name(&agent)?;
            print_json(&json!({
                "agent": clean,
                "priority": placed + 1,
                "label": format_priority_label(placed),
                "routes": effective_agent_routes(&config, &clean),
            }))?;
        }
        AgentRouteCommand::Move { agent, from, to } => {
            let from_idx = parse_priority_index(&from)?;
            let to_idx = parse_priority_index(&to)?;
            let mut config = load_app_config(&paths.config_path)?;
            move_agent_route(&mut config, &agent, from_idx, to_idx)?;
            save_app_config(&paths.config_path, &config)?;
            let clean = validate_agent_name(&agent)?;
            print_json(&json!({
                "agent": clean,
                "routes": effective_agent_routes(&config, &clean),
            }))?;
        }
        AgentRouteCommand::Remove { agent, priority } => {
            let idx = parse_priority_index(&priority)?;
            let mut config = load_app_config(&paths.config_path)?;
            let removed = remove_agent_route(&mut config, &agent, idx)?;
            save_app_config(&paths.config_path, &config)?;
            let clean = validate_agent_name(&agent)?;
            print_json(&json!({
                "agent": clean,
                "removed": removed,
                "routes": effective_agent_routes(&config, &clean),
            }))?;
        }
    }
    Ok(())
}

pub struct UpdateCommandArgs {
    pub check_only: bool,
    pub version: Option<String>,
    pub plugin_bin: bool,
    pub assume_yes: bool,
    pub as_json: bool,
    pub background: bool,
}

pub async fn dispatch_update(ctx: &RuntimeContext, args: UpdateCommandArgs) -> CoreResult<i32> {
    let config_mode = load_app_config(&ctx.config_path)
        .map(|c| c.update_mode)
        .unwrap_or_default();
    let env_update_mode = std::env::var(UPDATE_MODE_ENV_NAME).ok();
    let path_env = std::env::var_os("PATH");
    let endpoints = UpdateEndpoints::production();

    if args.background {
        let (Some(state_dir), Some(current_exe)) =
            (ctx.state_dir.as_deref(), ctx.current_exe.as_deref())
        else {
            return Ok(EXIT_CODE_OK);
        };
        let (effective_mode, _) =
            resolve_effective_update_mode(config_mode, env_update_mode.as_deref());
        let eligible = is_process_auto_update_eligible(
            cfg!(debug_assertions),
            env_update_mode.as_deref(),
            effective_mode,
        );
        let opts = UpdateRuntimeOptions {
            state_dir,
            current_version: CLI_VERSION_STR,
            current_exe,
            plugin_root: None,
            path_env: path_env.as_deref(),
            effective_mode,
            endpoints: &endpoints,
            now_unix: resolve_current_unix(),
        };
        if let Err(err) = run_background_update(&opts, eligible, false).await {
            debug!(error = %err, "detached background update exited with error");
        }
        return Ok(EXIT_CODE_OK);
    }

    let effective_mode = parse_strict_update_mode(config_mode, env_update_mode.as_deref())?;
    let state_dir = ctx
        .state_dir
        .as_deref()
        .ok_or_else(|| CoreError::Validation("cannot resolve state directory for update".into()))?;
    let current_exe = ctx.current_exe.as_deref().ok_or_else(|| {
        CoreError::Validation("cannot resolve current executable path for update".into())
    })?;
    let opts = UpdateRuntimeOptions {
        state_dir,
        current_version: CLI_VERSION_STR,
        current_exe,
        plugin_root: ctx.plugin_root.as_deref(),
        path_env: path_env.as_deref(),
        effective_mode,
        endpoints: &endpoints,
        now_unix: resolve_current_unix(),
    };
    let is_interactive =
        !args.as_json && std::io::stdin().is_terminal() && std::io::stderr().is_terminal();
    let req = ForegroundUpdateRequest {
        check_only: args.check_only,
        plugin_bin: args.plugin_bin,
        explicit_version: args.version.as_deref(),
        assume_yes: args.assume_yes,
        is_interactive,
        checksum_timeout: Duration::from_secs(PLUGIN_CHECKSUM_TIMEOUT_SECS),
        archive_timeout: Duration::from_secs(PLUGIN_ARCHIVE_TIMEOUT_SECS),
        lock_wait: Duration::from_millis(FOREGROUND_LOCK_WAIT_MS),
        lock_poll: Duration::from_millis(FOREGROUND_LOCK_POLL_MS),
    };
    let report = execute_foreground_update(&opts, &req, |current, target, is_plugin_bin| {
        let prompt = if is_plugin_bin {
            format!("Install exactory v{target} to plugin bin (running v{current})?")
        } else {
            format!("Update exactory from v{current} to v{target}?")
        };
        prompt_update_confirmation(&prompt, true)
    })
    .await?;

    if args.as_json {
        let val = serde_json::to_value(&report)
            .map_err(|e| CoreError::Json(format!("failed encoding update report: {e}")))?;
        print_json(&val)?;
    } else {
        write_stdout_line(&report.message)?;
        if let Some(shadow) = format_shadow_notice(&report.shadow_paths) {
            eprintln!("{shadow}");
        }
    }
    Ok(EXIT_CODE_OK)
}

fn non_empty_trimmed(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}
