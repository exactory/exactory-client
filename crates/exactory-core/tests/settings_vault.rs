use std::collections::BTreeMap;
#[cfg(unix)]
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use exactory_core::config::{resolve_app_config_path, resolve_secrets_path};
use exactory_core::credentials::save_api_key;
use exactory_core::draft::ZenodoEnvironment;
use exactory_core::secret::SecretString;
use exactory_core::settings::{
    AgentProfile, AppConfig, ApprovalMode, ExecutionTransport, ModelRoute, ProviderId,
    ProviderSettings, ThinkingLevel, ZenodoCreator, ZenodoSettings, format_priority_label,
    format_zenodo_creator_names, load_app_config, move_agent_route, parse_priority_index,
    remove_agent_route, resolve_agent_settings, save_app_config, upsert_agent_route,
    validate_agent_name,
};
use exactory_core::vault::{
    SecretSource, list_secret_statuses, normalize_secret_key, remove_vault_secret,
    resolve_secret_with_source, set_vault_secret,
};
use tempfile::tempdir;

#[test]
fn persists_and_resolves_agent_provider_and_zenodo_settings()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempdir()?;
    let cfg_path = resolve_app_config_path(Some(&dir.path().display().to_string()), None)?;
    assert_eq!(load_app_config(&cfg_path)?, AppConfig::default());

    let mut cfg = AppConfig {
        default_provider: Some(ProviderId::OpenAi),
        default_agent: "research".into(),
        approval_mode: ApprovalMode::Ask,
        zenodo: ZenodoSettings {
            default_environment: ZenodoEnvironment::Production,
            sandbox_api_url: Some("https://sandbox.zenodo.org/api".into()),
            production_api_url: Some("https://zenodo.org/api".into()),
            default_creators: vec![ZenodoCreator {
                name: "Shiroshita, Ryosuke".into(),
                affiliation: Some("exactory.ai".into()),
                orcid: Some("0000-0000-0000-0001".into()),
            }],
            default_license: Some("cc-by-4.0".into()),
            default_community: Some("exactory".into()),
            default_upload_type: Some("publication".into()),
            default_access_right: Some("open".into()),
            default_keywords: vec!["ai-science".into()],
            contact_email: Some("dev@exactory.ai".into()),
            orcid_id: Some("0000-0000-0000-0001".into()),
        },
        ..AppConfig::default()
    };
    cfg.providers.insert(
        ProviderId::CodexCli.as_str().into(),
        ProviderSettings {
            default_model: Some("gpt-6-astra".into()),
            thinking_level: Some(ThinkingLevel::High),
            base_url: None,
            binary: Some("/usr/local/bin/codex".into()),
            api_version: None,
        },
    );
    cfg.agents.insert(
        "math".into(),
        AgentProfile {
            provider: Some(ProviderId::CodexCli),
            model: Some("gpt-6-astra".into()),
            thinking_level: Some(ThinkingLevel::Xhigh),
            approval_mode: Some(ApprovalMode::Auto),
            routes: Vec::new(),
        },
    );

    save_app_config(&cfg_path, &cfg)?;
    let loaded = load_app_config(&cfg_path)?;
    assert_eq!(loaded, cfg);
    assert_eq!(
        format_zenodo_creator_names(&loaded.zenodo),
        vec!["Shiroshita, Ryosuke".to_string()]
    );

    let resolved = resolve_agent_settings(&loaded, Some("math"), None, None, None, None);
    assert_eq!(resolved.agent_name, "math");
    assert_eq!(resolved.provider, Some(ProviderId::CodexCli));
    assert_eq!(resolved.model.as_deref(), Some("gpt-6-astra"));
    assert_eq!(resolved.thinking_level, ThinkingLevel::Xhigh);
    assert_eq!(resolved.approval_mode, ApprovalMode::Auto);
    assert_eq!(resolved.binary.as_deref(), Some("/usr/local/bin/codex"));

    let overridden = resolve_agent_settings(
        &loaded,
        Some("math"),
        Some(ProviderId::ClaudeCli),
        Some("claude-opus-5-5"),
        Some(ThinkingLevel::Max),
        Some(ApprovalMode::ReadOnly),
    );
    assert_eq!(overridden.provider, Some(ProviderId::ClaudeCli));
    assert_eq!(overridden.model.as_deref(), Some("claude-opus-5-5"));
    assert_eq!(overridden.thinking_level, ThinkingLevel::Max);
    assert_eq!(overridden.approval_mode, ApprovalMode::ReadOnly);
    Ok(())
}

#[test]
fn rejects_invalid_config_urls_and_agent_names() -> Result<(), Box<dyn std::error::Error>> {
    assert!(validate_agent_name("math-solver_1").is_ok());
    assert!(validate_agent_name("../escape").is_err());
    assert!(validate_agent_name("").is_err());

    let dir = tempdir()?;
    let cfg_path = dir.path().join("config.json");
    let mut cfg = AppConfig::default();
    cfg.zenodo.production_api_url = Some("ftp://bad.example.com".into());
    assert!(save_app_config(&cfg_path, &cfg).is_err());
    Ok(())
}

#[test]
fn parses_thinking_levels_providers_and_approval_modes() -> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(ThinkingLevel::parse_label("off")?.as_openai_effort(), None);
    assert_eq!(
        ThinkingLevel::parse_label("xhigh")?.as_codex_effort(),
        Some("xhigh")
    );
    assert_eq!(
        ThinkingLevel::parse_label("minimal")?.as_claude_effort(),
        Some("low")
    );
    assert_eq!(
        ThinkingLevel::parse_label("max")?.as_anthropic_budget_tokens(),
        Some(32_768)
    );
    assert_eq!(ProviderId::parse_label("google")?, ProviderId::Gemini);
    assert_eq!(
        ProviderId::parse_label("openai-compatible")?,
        ProviderId::Custom
    );
    assert_eq!(ApprovalMode::parse_label("ro")?, ApprovalMode::ReadOnly);
    assert_eq!(ApprovalMode::parse_label("auto")?, ApprovalMode::Auto);
    Ok(())
}

#[test]
fn stores_resolves_and_protects_vault_secrets() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempdir()?;
    let vault_path = resolve_secrets_path(Some(&dir.path().display().to_string()), None)?;
    let creds_path = dir.path().join("exactory").join("credentials.json");

    assert_eq!(normalize_secret_key("openai")?, "OPENAI_API_KEY");
    assert_eq!(
        normalize_secret_key("zenodo-sandbox")?,
        "ZENODO_SANDBOX_TOKEN"
    );
    assert_eq!(normalize_secret_key("zenodo")?, "ZENODO_TOKEN");
    assert!(normalize_secret_key("bad-key!").is_err());

    set_vault_secret(
        &vault_path,
        "GEMINI_API_KEY",
        &SecretString::new("gm_secret_value"),
    )?;
    set_vault_secret(
        &vault_path,
        "ZENODO_TOKEN",
        &SecretString::new("zn_secret_value"),
    )?;
    save_api_key(
        &creds_path,
        &SecretString::new("exk_saved_value"),
        "researcher@exactory.ai",
        "laptop",
    )?;

    #[cfg(unix)]
    {
        let mode = fs::metadata(&vault_path)?.permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    let (val, src) = resolve_secret_with_source("GEMINI_API_KEY", None, &vault_path)?;
    assert_eq!(src, SecretSource::Vault);
    assert_eq!(
        val.as_ref().map(SecretString::expose_secret),
        Some("gm_secret_value")
    );

    let (env_val, env_src) =
        resolve_secret_with_source("GEMINI_API_KEY", Some("gm_env_override"), &vault_path)?;
    assert_eq!(env_src, SecretSource::Environment);
    assert_eq!(
        env_val.as_ref().map(SecretString::expose_secret),
        Some("gm_env_override")
    );

    let env_map = BTreeMap::from([("OPENAI_API_KEY".to_string(), "sk_env_123".to_string())]);
    let statuses = list_secret_statuses(&vault_path, &creds_path, |k| env_map.get(k).cloned())?;
    let serialized = serde_json::to_string(&statuses)?;
    assert!(!serialized.contains("gm_secret_value"));
    assert!(!serialized.contains("zn_secret_value"));
    assert!(!serialized.contains("exk_saved_value"));
    assert!(!serialized.contains("sk_env_123"));

    assert!(remove_vault_secret(&vault_path, "GEMINI_API_KEY")?);
    assert!(!remove_vault_secret(&vault_path, "GEMINI_API_KEY")?);

    #[cfg(unix)]
    {
        fs::set_permissions(&vault_path, fs::Permissions::from_mode(0o644))?;
        assert!(resolve_secret_with_source("ZENODO_TOKEN", None, &vault_path).is_err());
    }
    Ok(())
}

#[test]
fn manages_prioritized_agent_routes_and_validates_transport()
-> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(format_priority_label(0), "Primary");
    assert_eq!(format_priority_label(1), "Secondary");
    assert_eq!(format_priority_label(2), "Tertiary");
    assert_eq!(format_priority_label(3), "#4");
    assert_eq!(parse_priority_index("primary")?, 0);
    assert_eq!(parse_priority_index("secondary")?, 1);
    assert_eq!(parse_priority_index("tertiary")?, 2);
    assert_eq!(parse_priority_index("2")?, 1);
    assert!(parse_priority_index("0").is_err());
    assert_eq!(
        ExecutionTransport::parse_label("harness")?,
        ExecutionTransport::HarnessExec
    );
    assert_eq!(
        ExecutionTransport::parse_label("api-key")?,
        ExecutionTransport::ApiKey
    );

    let primary = ModelRoute::new(
        ExecutionTransport::HarnessExec,
        ProviderId::CodexCli,
        "gpt-6-astra".into(),
        ThinkingLevel::Xhigh,
    )?;
    let secondary = ModelRoute::new(
        ExecutionTransport::ApiKey,
        ProviderId::OpenAi,
        "gpt-6.1-sol".into(),
        ThinkingLevel::High,
    )?;
    assert!(
        ModelRoute::new(
            ExecutionTransport::ApiKey,
            ProviderId::CodexCli,
            "gpt-6-astra".into(),
            ThinkingLevel::Medium,
        )
        .is_err()
    );

    let mut cfg = AppConfig::default();
    upsert_agent_route(&mut cfg, "research", Some(0), primary.clone())?;
    upsert_agent_route(&mut cfg, "research", None, secondary.clone())?;
    let resolved = resolve_agent_settings(&cfg, Some("research"), None, None, None, None);
    assert_eq!(resolved.routes, vec![primary.clone(), secondary.clone()]);
    assert_eq!(resolved.provider, Some(ProviderId::CodexCli));
    assert_eq!(resolved.model.as_deref(), Some("gpt-6-astra"));
    assert_eq!(resolved.thinking_level, ThinkingLevel::Xhigh);

    move_agent_route(&mut cfg, "research", 1, 0)?;
    let swapped = resolve_agent_settings(&cfg, Some("research"), None, None, None, None);
    assert_eq!(swapped.routes, vec![secondary.clone(), primary.clone()]);
    assert_eq!(swapped.provider, Some(ProviderId::OpenAi));

    let dir = tempdir()?;
    let path = dir.path().join("config.json");
    save_app_config(&path, &cfg)?;
    assert_eq!(load_app_config(&path)?, cfg);

    let removed = remove_agent_route(&mut cfg, "research", 0)?;
    assert_eq!(removed, secondary);
    let after = resolve_agent_settings(&cfg, Some("research"), None, None, None, None);
    assert_eq!(after.routes, vec![primary]);
    Ok(())
}
