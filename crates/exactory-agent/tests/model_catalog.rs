use std::time::Duration;

use exactory_agent::probe::{
    DEFAULT_MODEL_LIST_TIMEOUT, ModelCatalog, ModelCatalogSource, fetch_provider_models,
};
use exactory_agent::provider::{ProviderKind, build_cli_exec_args};
use exactory_agent::wizard::compose_model_picker_items;
use exactory_core::secret::SecretString;
use exactory_core::settings::{AppConfig, ApprovalMode, ProviderId, ProviderSettings};
use exactory_core::vault::set_vault_secret;
use serde_json::json;
use tempfile::tempdir;
use wiremock::matchers::{header, header_exists, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn make_config_with_base_url(kind: ProviderId, base_url: String) -> AppConfig {
    let mut config = AppConfig::default();
    config.providers.insert(
        kind.as_str().to_string(),
        ProviderSettings {
            base_url: Some(base_url),
            ..ProviderSettings::default()
        },
    );
    config
}

#[test]
fn defaults_and_fallbacks_exclude_retired_generations() {
    assert_eq!(ProviderId::OpenAi.default_model(), "gpt-6.2-astra");
    assert_eq!(ProviderId::Anthropic.default_model(), "claude-fable-5-2");
    assert_eq!(ProviderId::Gemini.default_model(), "gemini-4-carbon");
    assert_eq!(
        ProviderId::OpenRouter.default_model(),
        "openai/gpt-6.2-astra"
    );
    assert_eq!(ProviderId::Custom.default_model(), "default");
    assert_eq!(ProviderId::CodexCli.default_model(), "default");
    assert_eq!(ProviderId::ClaudeCli.default_model(), "default");
    assert_eq!(
        ProviderId::ClaudeCli.suggested_models(),
        &["default", "best", "fable", "opus", "sonnet", "haiku"]
    );
    assert_eq!(ProviderId::CodexCli.suggested_models(), &["default"]);
    assert_eq!(ProviderId::Custom.suggested_models(), &["default"]);

    let retired = [
        "o3",
        "gpt-4.1",
        "gpt-6-astra",
        "gpt-6.1-sol",
        "openai/gpt-6-astra",
        "claude-sonnet-4-5",
        "claude-opus-4-1",
        "claude-haiku-4-5",
        "gemini-2.5-pro",
        "gemini-2.5-flash",
        "google/gemini-2.5-pro",
        "llama3.3",
        "qwen2.5:32b",
    ];
    for kind in ProviderId::ALL {
        for candidate in kind.suggested_models() {
            assert!(
                !retired.contains(candidate),
                "provider {} still embeds retired model {candidate}",
                kind.as_str()
            );
        }
    }
}

#[tokio::test]
async fn fetches_openai_models_sorted_newest_first_and_filters_utilities()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(header_exists("authorization"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object": "list",
            "data": [
                {"id": "text-embedding-3-large", "created": 500},
                {"id": "whisper-1", "created": 450},
                {"id": "gpt-image-1", "created": 420},
                {"id": "gpt-6.1-sol", "created": 100},
                {"id": "gpt-6.2-astra", "created": 300},
                {"id": "gpt-6.2-sol", "created": 200},
                {"id": "gpt-6.2-astra", "created": 300},
                {"id": "gpt-6-audio-preview", "created": 350},
                {"id": "   ", "created": 999}
            ]
        })))
        .mount(&server)
        .await;

    let dir = tempdir()?;
    let vault_path = dir.path().join("secrets.json");
    set_vault_secret(
        &vault_path,
        "OPENAI_API_KEY",
        &SecretString::new("sk-test-openai-live"),
    )?;
    let config = make_config_with_base_url(ProviderId::OpenAi, server.uri());

    let catalog = fetch_provider_models(
        &config,
        None,
        ProviderId::OpenAi,
        &vault_path,
        DEFAULT_MODEL_LIST_TIMEOUT,
    )
    .await;
    assert_eq!(catalog.source, ModelCatalogSource::Live);
    assert_eq!(
        catalog.models,
        vec!["gpt-6.2-astra", "gpt-6.2-sol", "gpt-6.1-sol"]
    );
    Ok(())
}

#[tokio::test]
async fn fetches_anthropic_models_with_headers_and_preserves_order()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(query_param("limit", "100"))
        .and(header_exists("x-api-key"))
        .and(header_exists("anthropic-version"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [
                {"id": "claude-fable-5-2", "created_at": "2026-11-01T00:00:00Z"},
                {"id": "claude-opus-5-5", "created_at": "2026-10-21T00:00:00Z"},
                {"id": "claude-sonnet-5-5", "created_at": "2026-10-21T00:00:00Z"}
            ],
            "has_more": false
        })))
        .mount(&server)
        .await;

    let dir = tempdir()?;
    let vault_path = dir.path().join("secrets.json");
    set_vault_secret(
        &vault_path,
        "ANTHROPIC_API_KEY",
        &SecretString::new("sk-ant-test-live"),
    )?;
    let config = make_config_with_base_url(ProviderId::Anthropic, server.uri());

    let catalog = fetch_provider_models(
        &config,
        None,
        ProviderId::Anthropic,
        &vault_path,
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(catalog.source, ModelCatalogSource::Live);
    assert_eq!(
        catalog.models,
        vec!["claude-fable-5-2", "claude-opus-5-5", "claude-sonnet-5-5"]
    );
    Ok(())
}

#[tokio::test]
async fn fetches_gemini_models_strips_prefix_filters_utilities_and_orders_desc()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/models"))
        .and(header_exists("authorization"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object": "list",
            "data": [
                {"id": "models/gemini-3.8-flash", "created": 0},
                {"id": "models/gemini-embedding-2", "created": 0},
                {"id": "models/lyria-3.5", "created": 0},
                {"id": "models/gemini-4-carbon", "created": 0},
                {"id": "models/gemini-10-pro", "created": 0},
                {"id": "models/gemini-4-neon", "created": 0}
            ]
        })))
        .mount(&server)
        .await;

    let dir = tempdir()?;
    let vault_path = dir.path().join("secrets.json");
    set_vault_secret(
        &vault_path,
        "GEMINI_API_KEY",
        &SecretString::new("AIzaTestGeminiKey123"),
    )?;
    let config = make_config_with_base_url(ProviderId::Gemini, server.uri());

    let catalog = fetch_provider_models(
        &config,
        None,
        ProviderId::Gemini,
        &vault_path,
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(catalog.source, ModelCatalogSource::Live);
    assert_eq!(
        catalog.models,
        vec![
            "gemini-10-pro",
            "gemini-4-carbon",
            "gemini-4-neon",
            "gemini-3.8-flash"
        ]
    );
    Ok(())
}

#[tokio::test]
async fn fetches_custom_loopback_models_without_key_or_filtering()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [
                {"id": "local-research-model"},
                {"id": "whisper-custom"}
            ]
        })))
        .mount(&server)
        .await;

    let dir = tempdir()?;
    let vault_path = dir.path().join("secrets.json");
    let config = make_config_with_base_url(ProviderId::Custom, server.uri());

    let catalog = fetch_provider_models(
        &config,
        None,
        ProviderId::Custom,
        &vault_path,
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(catalog.source, ModelCatalogSource::Live);
    assert_eq!(
        catalog.models,
        vec!["local-research-model", "whisper-custom"]
    );
    Ok(())
}

#[tokio::test]
async fn falls_back_with_redacted_reason_on_http_auth_rejection()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(
            ResponseTemplate::new(401)
                .set_body_string("invalid key sk-secret-should-not-leak-987654321"),
        )
        .mount(&server)
        .await;

    let dir = tempdir()?;
    let vault_path = dir.path().join("secrets.json");
    set_vault_secret(
        &vault_path,
        "OPENAI_API_KEY",
        &SecretString::new("sk-secret-should-not-leak-987654321"),
    )?;
    let config = make_config_with_base_url(ProviderId::OpenAi, server.uri());

    let catalog = fetch_provider_models(
        &config,
        None,
        ProviderId::OpenAi,
        &vault_path,
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(catalog.models, vec!["gpt-6.2-astra"]);
    match catalog.source {
        ModelCatalogSource::Fallback { reason } => {
            assert!(reason.contains("401"), "expected HTTP 401 in '{reason}'");
            assert!(
                !reason.contains("sk-secret-should-not-leak-987654321"),
                "secret leaked in fallback reason: {reason}"
            );
        }
        other => return Err(format!("expected Fallback, got {other:?}").into()),
    }
    Ok(())
}

#[tokio::test]
async fn falls_back_on_empty_or_malformed_model_list() -> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/models"))
        .and(header("authorization", "Bearer or-test-empty"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": []})))
        .mount(&server)
        .await;

    let dir = tempdir()?;
    let vault_path = dir.path().join("secrets.json");
    set_vault_secret(
        &vault_path,
        "OPENROUTER_API_KEY",
        &SecretString::new("or-test-empty"),
    )?;
    let config = make_config_with_base_url(ProviderId::OpenRouter, server.uri());

    let catalog = fetch_provider_models(
        &config,
        None,
        ProviderId::OpenRouter,
        &vault_path,
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(catalog.models, vec!["openai/gpt-6.2-astra"]);
    assert!(matches!(
        catalog.source,
        ModelCatalogSource::Fallback { .. }
    ));
    Ok(())
}

#[tokio::test]
async fn retains_unfiltered_ids_when_utility_filter_removes_every_entry()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{"id": "text-embedding-3-large", "created": 100}]
        })))
        .mount(&server)
        .await;

    let dir = tempdir()?;
    let vault_path = dir.path().join("secrets.json");
    set_vault_secret(
        &vault_path,
        "OPENAI_API_KEY",
        &SecretString::new("sk-test-embed-only"),
    )?;
    let config = make_config_with_base_url(ProviderId::OpenAi, server.uri());

    let catalog = fetch_provider_models(
        &config,
        None,
        ProviderId::OpenAi,
        &vault_path,
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(catalog.source, ModelCatalogSource::Live);
    assert_eq!(catalog.models, vec!["text-embedding-3-large"]);
    Ok(())
}

#[tokio::test]
async fn returns_cli_defaults_for_harness_exec_providers() -> Result<(), Box<dyn std::error::Error>>
{
    let dir = tempdir()?;
    let vault_path = dir.path().join("secrets.json");
    let config = AppConfig::default();

    let codex = fetch_provider_models(
        &config,
        None,
        ProviderId::CodexCli,
        &vault_path,
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(codex.source, ModelCatalogSource::CliDefaults);
    assert_eq!(codex.models, vec!["default"]);

    let claude = fetch_provider_models(
        &config,
        None,
        ProviderId::ClaudeCli,
        &vault_path,
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(claude.source, ModelCatalogSource::CliDefaults);
    assert_eq!(
        claude.models,
        vec!["default", "best", "fable", "opus", "sonnet", "haiku"]
    );
    Ok(())
}

#[tokio::test]
async fn filters_openrouter_batch_variants_and_keeps_live_models()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/models"))
        .and(header("authorization", "Bearer or-test-live"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [
                {"id": "google/gemini-4-neon", "created": 400},
                {"id": "google/gemini-4-neon:batch", "created": 400},
                {"id": "openai/gpt-6.2-astra", "created": 300},
                {"id": "anthropic/claude-fable-5.2", "created": 200}
            ]
        })))
        .mount(&server)
        .await;

    let dir = tempdir()?;
    let vault_path = dir.path().join("secrets.json");
    set_vault_secret(
        &vault_path,
        "OPENROUTER_API_KEY",
        &SecretString::new("or-test-live"),
    )?;
    let config = make_config_with_base_url(ProviderId::OpenRouter, server.uri());

    let catalog = fetch_provider_models(
        &config,
        None,
        ProviderId::OpenRouter,
        &vault_path,
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(catalog.source, ModelCatalogSource::Live);
    assert_eq!(
        catalog.models,
        vec![
            "google/gemini-4-neon",
            "openai/gpt-6.2-astra",
            "anthropic/claude-fable-5.2"
        ]
    );
    Ok(())
}

#[tokio::test]
async fn live_http_probe_succeeds_when_models_body_exceeds_probe_prefix_cap()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    let oversized_body = format!("{{\"data\":[],\"pad\":\"{}\"}}", "x".repeat(300 * 1024));
    Mock::given(method("GET"))
        .and(path("/models"))
        .and(header("authorization", "Bearer or-test-large"))
        .respond_with(ResponseTemplate::new(200).set_body_string(oversized_body))
        .mount(&server)
        .await;

    let dir = tempdir()?;
    let vault_path = dir.path().join("secrets.json");
    let creds_path = dir.path().join("credentials.json");
    set_vault_secret(
        &vault_path,
        "OPENROUTER_API_KEY",
        &SecretString::new("or-test-large"),
    )?;
    let config = make_config_with_base_url(ProviderId::OpenRouter, server.uri());
    let api_url = exactory_core::config::ApiBaseUrl::parse("https://www.exactory.ai")?;

    let report = exactory_agent::probe::run_live_probe(
        exactory_agent::probe::ProbeTarget::Provider(ProviderId::OpenRouter),
        &config,
        None,
        &creds_path,
        &vault_path,
        &api_url,
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(report.status, exactory_agent::probe::ProbeStatus::Connected);
    Ok(())
}

#[test]
fn omits_model_flag_when_cli_exec_uses_default() -> Result<(), Box<dyn std::error::Error>> {
    let codex_default = build_cli_exec_args(
        ProviderKind::CodexCli,
        "default",
        None,
        ApprovalMode::ReadOnly,
        false,
    )?;
    assert!(!codex_default.contains(&"--model".to_string()));

    let codex_explicit = build_cli_exec_args(
        ProviderKind::CodexCli,
        "gpt-6.2-astra",
        None,
        ApprovalMode::ReadOnly,
        false,
    )?;
    assert!(
        codex_explicit
            .windows(2)
            .any(|w| w == ["--model", "gpt-6.2-astra"])
    );

    let claude_default = build_cli_exec_args(
        ProviderKind::ClaudeCli,
        "default",
        None,
        ApprovalMode::ReadOnly,
        false,
    )?;
    assert!(!claude_default.contains(&"--model".to_string()));

    let claude_alias = build_cli_exec_args(
        ProviderKind::ClaudeCli,
        "fable",
        None,
        ApprovalMode::ReadOnly,
        false,
    )?;
    assert!(claude_alias.windows(2).any(|w| w == ["--model", "fable"]));
    Ok(())
}

#[test]
fn prepends_active_custom_model_only_when_absent_from_catalog() {
    let catalog = ModelCatalog {
        models: vec!["gpt-6.2-astra".into(), "gpt-6.2-sol".into()],
        source: ModelCatalogSource::Live,
    };
    assert_eq!(
        compose_model_picker_items(&catalog, Some("custom-fine-tune")),
        vec!["custom-fine-tune", "gpt-6.2-astra", "gpt-6.2-sol"]
    );
    assert_eq!(
        compose_model_picker_items(&catalog, Some("gpt-6.2-sol")),
        vec!["gpt-6.2-astra", "gpt-6.2-sol"]
    );
}
