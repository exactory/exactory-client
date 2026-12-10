#[cfg(unix)]
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use exactory_agent::probe::{ProbeStatus, ProbeTarget, inspect_quick_status, run_live_probe};
use exactory_agent::provider::{
    AnthropicProvider, ChatMessage, DEFAULT_ANTHROPIC_VERSION, ModelProvider,
    OpenAiCompatibleProvider, OpenAiProvider, ProviderKind, ToolCall, build_cli_exec_args,
    build_provider_from_settings,
};
use exactory_agent::tools::{ApprovalReply, WorkspaceToolbox};
use exactory_core::config::ApiBaseUrl;
use exactory_core::credentials::save_api_key;
use exactory_core::draft::ZenodoEnvironment;
use exactory_core::secret::SecretString;
use exactory_core::settings::{
    AppConfig, ApprovalMode, ExecutionTransport, ModelRoute, ProviderSettings, ThinkingLevel,
    resolve_agent_settings, upsert_agent_route,
};
use exactory_core::vault::{SecretSource, set_vault_secret};
use serde_json::json;
use tempfile::tempdir;
use wiremock::matchers::{body_partial_json, header, header_exists, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn sends_thinking_level_for_openai_anthropic_and_openai_compatible()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .and(body_partial_json(
            json!({ "reasoning": { "effort": "xhigh" } }),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "output": [{"type": "message", "content": [{"text": "oai ok"}]}],
            "usage": {"input_tokens": 3, "output_tokens": 2}
        })))
        .mount(&server)
        .await;

    let openai = OpenAiProvider::build(
        server.uri(),
        "gpt-6-astra".into(),
        SecretString::new("sk_oai"),
    )?
    .with_thinking_level(ThinkingLevel::Xhigh);
    let r1 = openai
        .generate_turn("sys", &[ChatMessage::User("hi".into())], &[])
        .await?;
    assert_eq!(r1.text, "oai ok");

    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(body_partial_json(json!({
            "max_tokens": 12288,
            "thinking": { "type": "enabled", "budget_tokens": 8192 }
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "content": [{"type": "text", "text": "ant ok"}],
            "usage": {"input_tokens": 4, "output_tokens": 2}
        })))
        .mount(&server)
        .await;

    let anthropic = AnthropicProvider::build(
        server.uri(),
        "claude-opus-5-5".into(),
        DEFAULT_ANTHROPIC_VERSION.into(),
        SecretString::new("sk_ant"),
    )?
    .with_thinking_level(ThinkingLevel::Medium);
    let r2 = anthropic
        .generate_turn("sys", &[ChatMessage::User("hi".into())], &[])
        .await?;
    assert_eq!(r2.text, "ant ok");

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(header("authorization", "Bearer gm_key"))
        .and(body_partial_json(json!({ "reasoning_effort": "high" })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "finish_reason": "tool_calls",
                "message": {
                    "content": "checking",
                    "tool_calls": [{
                        "id": "call_g1",
                        "type": "function",
                        "function": { "name": "list_dir", "arguments": "{\"path\":\".\"}" }
                    }]
                }
            }],
            "usage": {"prompt_tokens": 6, "completion_tokens": 3}
        })))
        .mount(&server)
        .await;

    let gemini = OpenAiCompatibleProvider::build(
        ProviderKind::Gemini,
        server.uri(),
        "gemini-2.5-pro".into(),
        Some(SecretString::new("gm_key")),
    )?
    .with_thinking_level(ThinkingLevel::High);
    let r3 = gemini
        .generate_turn("sys", &[ChatMessage::User("ls".into())], &[])
        .await?;
    assert_eq!(r3.text, "checking");
    assert_eq!(r3.tool_calls.len(), 1);
    assert_eq!(r3.tool_calls[0].name, "list_dir");
    Ok(())
}

#[test]
fn builds_cli_exec_args_for_codex_and_claude_modes() -> Result<(), Box<dyn std::error::Error>> {
    let codex_auto = build_cli_exec_args(
        ProviderKind::CodexCli,
        "gpt-6-astra",
        Some(ThinkingLevel::Xhigh),
        ApprovalMode::Auto,
        false,
    )?;
    assert!(codex_auto.contains(&"--approve-for-me".to_string()));
    assert!(codex_auto.contains(&"model_reasoning_effort=\"xhigh\"".to_string()));

    let codex_probe = build_cli_exec_args(
        ProviderKind::CodexCli,
        "gpt-6-astra",
        Some(ThinkingLevel::Low),
        ApprovalMode::Auto,
        true,
    )?;
    assert!(codex_probe.contains(&"--ephemeral".to_string()));
    assert!(codex_probe.contains(&"read-only".to_string()));
    assert!(!codex_probe.contains(&"--approve-for-me".to_string()));

    let claude_auto = build_cli_exec_args(
        ProviderKind::ClaudeCli,
        "claude-opus-5-5",
        Some(ThinkingLevel::Max),
        ApprovalMode::Auto,
        false,
    )?;
    assert!(claude_auto.contains(&"auto".to_string()));
    assert!(claude_auto.contains(&"--effort".to_string()));
    assert!(claude_auto.contains(&"max".to_string()));
    assert!(claude_auto.contains(&"default".to_string()));
    Ok(())
}

#[tokio::test]
async fn enforces_approval_modes_while_keeping_safety_gates_active()
-> Result<(), Box<dyn std::error::Error>> {
    let ws = tempdir()?;
    let write_call = ToolCall {
        id: "w1".into(),
        name: "write_file".into(),
        arguments: json!({"path": "note.txt", "content": "hello"}),
    };
    let danger_call = ToolCall {
        id: "d1".into(),
        name: "run_command".into(),
        arguments: json!({"command": "rm -rf /tmp/never-run"}),
    };

    let mut ro =
        WorkspaceToolbox::new(ws.path().to_path_buf()).with_approval_mode(ApprovalMode::ReadOnly);
    let ro_res = ro.execute_tool(&write_call).await;
    assert!(ro_res.is_error);
    assert!(!ws.path().join("note.txt").exists());

    let mut ask_headless =
        WorkspaceToolbox::new(ws.path().to_path_buf()).with_approval_mode(ApprovalMode::Ask);
    let headless_res = ask_headless.execute_tool(&write_call).await;
    assert!(headless_res.is_error);

    let prompts = Arc::new(AtomicUsize::new(0));
    let prompts_ref = Arc::clone(&prompts);
    let mut ask_promote = WorkspaceToolbox::new(ws.path().to_path_buf())
        .with_approval_mode(ApprovalMode::Ask)
        .with_approver(Arc::new(move |_| {
            prompts_ref.fetch_add(1, Ordering::SeqCst);
            ApprovalReply::AllowSessionAuto
        }));
    let first = ask_promote.execute_tool(&write_call).await;
    assert!(!first.is_error);
    assert_eq!(ask_promote.approval_mode, ApprovalMode::Auto);
    let second = ask_promote.execute_tool(&write_call).await;
    assert!(!second.is_error);
    assert_eq!(prompts.load(Ordering::SeqCst), 1);

    // Even in Auto mode, fail-closed safety gates still refuse destructive shell commands.
    let blocked = ask_promote.execute_tool(&danger_call).await;
    assert!(blocked.is_error);
    assert!(blocked.denied_by_gate);
    Ok(())
}

#[tokio::test]
async fn probes_http_services_and_fake_cli_exec_subprocess()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/models"))
        .and(header("authorization", "Bearer or_secret"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": []})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/me"))
        .and(header_exists("authorization"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"displayName": "tester"})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/deposit/depositions"))
        .and(query_param("size", "1"))
        .and(header("authorization", "Bearer zn_secret"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&server)
        .await;

    let dir = tempdir()?;
    let vault_path = dir.path().join("secrets.json");
    let creds_path = dir.path().join("credentials.json");
    set_vault_secret(
        &vault_path,
        "OPENROUTER_API_KEY",
        &SecretString::new("or_secret"),
    )?;
    set_vault_secret(
        &vault_path,
        "ZENODO_SANDBOX_TOKEN",
        &SecretString::new("zn_secret"),
    )?;
    save_api_key(
        &creds_path,
        &SecretString::new("exk_secret"),
        "t@exactory.ai",
        "test",
    )?;

    let mut cfg = AppConfig::default();
    cfg.providers.insert(
        "openrouter".into(),
        ProviderSettings {
            base_url: Some(server.uri()),
            default_model: Some("openai/gpt-6-astra".into()),
            ..Default::default()
        },
    );
    cfg.zenodo.sandbox_api_url = Some(server.uri());

    let resolved = resolve_agent_settings(
        &cfg,
        None,
        Some(ProviderKind::OpenRouter),
        None,
        Some(ThinkingLevel::Low),
        Some(ApprovalMode::Ask),
    );
    let (_prov, kind, src) = build_provider_from_settings(&resolved, &vault_path)?;
    assert_eq!(kind, ProviderKind::OpenRouter);
    assert_eq!(src, SecretSource::Vault);

    let api_url = ApiBaseUrl::parse(&server.uri())?;
    let quick = inspect_quick_status(
        ProbeTarget::Provider(ProviderKind::OpenRouter),
        &cfg,
        &creds_path,
        &vault_path,
        &api_url,
    );
    assert_eq!(quick.status, ProbeStatus::Configured);

    let or_report = run_live_probe(
        ProbeTarget::Provider(ProviderKind::OpenRouter),
        &cfg,
        None,
        &creds_path,
        &vault_path,
        &api_url,
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(or_report.status, ProbeStatus::Connected);

    let ex_report = run_live_probe(
        ProbeTarget::Exactory,
        &cfg,
        None,
        &creds_path,
        &vault_path,
        &api_url,
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(ex_report.status, ProbeStatus::Connected);
    assert!(ex_report.detail.contains("tester"));

    let zn_report = run_live_probe(
        ProbeTarget::Zenodo(ZenodoEnvironment::Sandbox),
        &cfg,
        None,
        &creds_path,
        &vault_path,
        &api_url,
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(zn_report.status, ProbeStatus::Connected);

    #[cfg(unix)]
    {
        let fake_codex = dir.path().join("fake-codex");
        fs::write(
            &fake_codex,
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo \"codex-cli 9.9.9\"; exit 0; fi\ncat >/dev/null\necho \"OK\"\n",
        )?;
        fs::set_permissions(&fake_codex, fs::Permissions::from_mode(0o755))?;
        cfg.providers.insert(
            "codex-cli".into(),
            ProviderSettings {
                binary: Some(fake_codex.display().to_string()),
                default_model: Some("gpt-6-astra".into()),
                thinking_level: Some(ThinkingLevel::High),
                ..Default::default()
            },
        );
        let cli_report = run_live_probe(
            ProbeTarget::Provider(ProviderKind::CodexCli),
            &cfg,
            None,
            &creds_path,
            &vault_path,
            &api_url,
            Duration::from_secs(5),
        )
        .await;
        assert_eq!(cli_report.status, ProbeStatus::Connected);
        assert_eq!(cli_report.cli_version.as_deref(), Some("codex-cli 9.9.9"));
        assert!(
            cli_report
                .command_preview
                .as_deref()
                .is_some_and(|s| s.contains("exec")
                    && s.contains("gpt-6-astra")
                    && s.contains("approval_policy=\"never\""))
        );

        let noisy_fail = dir.path().join("fake-codex-fail");
        fs::write(
            &noisy_fail,
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo \"codex-cli 9.9.9\"; exit 0; fi\ncat >/dev/null\necho \"WARNING: long startup banner\" >&2\necho \"ERROR: quota exceeded\" >&2\nexit 1\n",
        )?;
        fs::set_permissions(&noisy_fail, fs::Permissions::from_mode(0o755))?;
        cfg.providers.insert(
            "codex-cli".into(),
            ProviderSettings {
                binary: Some(noisy_fail.display().to_string()),
                ..Default::default()
            },
        );
        let fail_report = run_live_probe(
            ProbeTarget::Provider(ProviderKind::CodexCli),
            &cfg,
            None,
            &creds_path,
            &vault_path,
            &api_url,
            Duration::from_secs(5),
        )
        .await;
        assert_eq!(fail_report.status, ProbeStatus::Failed);
        assert!(fail_report.detail.contains("quota exceeded"));
    }
    Ok(())
}

#[tokio::test]
async fn fails_over_from_primary_route_to_secondary_route() -> Result<(), Box<dyn std::error::Error>>
{
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(ResponseTemplate::new(429).set_body_string("usage limit reached"))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_partial_json(json!({ "reasoning_effort": "medium" })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "finish_reason": "stop",
                "message": { "content": "answered by secondary" }
            }],
            "usage": { "prompt_tokens": 5, "completion_tokens": 3 }
        })))
        .mount(&server)
        .await;

    let dir = tempdir()?;
    let vault_path = dir.path().join("secrets.json");
    set_vault_secret(&vault_path, "OPENAI_API_KEY", &SecretString::new("sk_p"))?;
    set_vault_secret(
        &vault_path,
        "OPENROUTER_API_KEY",
        &SecretString::new("or_s"),
    )?;

    let mut cfg = AppConfig::default();
    cfg.providers.insert(
        "openai".into(),
        ProviderSettings {
            base_url: Some(server.uri()),
            ..Default::default()
        },
    );
    cfg.providers.insert(
        "openrouter".into(),
        ProviderSettings {
            base_url: Some(server.uri()),
            ..Default::default()
        },
    );
    upsert_agent_route(
        &mut cfg,
        "math",
        Some(0),
        ModelRoute::new(
            ExecutionTransport::ApiKey,
            ProviderKind::OpenAi,
            "gpt-6-astra".into(),
            ThinkingLevel::Xhigh,
        )?,
    )?;
    upsert_agent_route(
        &mut cfg,
        "math",
        None,
        ModelRoute::new(
            ExecutionTransport::ApiKey,
            ProviderKind::OpenRouter,
            "openai/gpt-6.1-sol".into(),
            ThinkingLevel::Medium,
        )?,
    )?;

    let resolved = resolve_agent_settings(&cfg, Some("math"), None, None, None, None);
    let (provider, kind, _) = build_provider_from_settings(&resolved, &vault_path)?;
    assert_eq!(kind, ProviderKind::OpenAi);
    let turn = provider
        .generate_turn("sys", &[ChatMessage::User("solve".into())], &[])
        .await?;
    assert_eq!(turn.text, "answered by secondary");
    Ok(())
}
