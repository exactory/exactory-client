use std::error::Error;
#[cfg(unix)]
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use exactory_agent::provider::{
    OpenAiCompatibleProvider, OpenAiProvider, ProviderKind, RouteBuildRequest, ThinkingLevel,
    build_provider_for_route, redact_inline_secrets, resolve_provider_kind_for_route_adapter,
};
use exactory_agent::review_runner::{probe_review_route_live, run_review_assignment_live};
use exactory_core::assets::build_review_role_prompt;
use exactory_core::fs_atomic::compute_sha256_hex;
use exactory_core::review::{
    IsolationAssuranceTier, RetentionControl, create_review_assignment, find_review_adapter_spec,
    format_exclusion_matrix_json, register_review_route,
};
use exactory_core::secret::SecretString;
use exactory_core::store::ResearchStore;
use exactory_core::vault::set_vault_secret;
use serde_json::{Value, json};
use tempfile::tempdir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

#[test]
fn route_adapter_resolution_maps_supported_and_rejects_unknown_or_mismatched()
-> Result<(), Box<dyn Error>> {
    assert_eq!(
        resolve_provider_kind_for_route_adapter("codex_cli_v1")?,
        ProviderKind::CodexCli
    );
    assert_eq!(
        resolve_provider_kind_for_route_adapter("claude_cli_v1")?,
        ProviderKind::ClaudeCli
    );
    assert_eq!(
        resolve_provider_kind_for_route_adapter("openai_responses_v1")?,
        ProviderKind::OpenAi
    );
    assert_eq!(
        resolve_provider_kind_for_route_adapter("anthropic_messages")?,
        ProviderKind::Anthropic
    );
    assert_eq!(
        resolve_provider_kind_for_route_adapter("gemini_openai_compat")?,
        ProviderKind::Gemini
    );

    let unsupported = resolve_provider_kind_for_route_adapter("unknown_cli_v1")
        .err()
        .ok_or("expected unsupported adapter error")?;
    assert!(unsupported.to_string().contains("unsupported_adapter"));

    let claude = build_provider_for_route(RouteBuildRequest {
        adapter_id: "claude_cli_v1",
        route_model: Some("opus"),
        route_endpoint: Some("claude://local"),
        thinking_level: ThinkingLevel::Off,
        binary_path: None,
        vault_path: None,
        requested_kind: None,
        model_override: None,
    })?;
    assert_eq!(claude.model_name(), "opus");
    assert_eq!(claude.provider_name(), "claude_cli_v1");

    let codex = build_provider_for_route(RouteBuildRequest {
        adapter_id: "codex_cli_v1",
        route_model: Some("gpt-6-astra"),
        route_endpoint: Some("codex://local"),
        thinking_level: ThinkingLevel::Off,
        binary_path: None,
        vault_path: None,
        requested_kind: None,
        model_override: None,
    })?;
    assert_eq!(codex.model_name(), "gpt-6-astra");
    assert_eq!(codex.provider_name(), "codex_cli_v1");

    let provider_mismatch = build_provider_for_route(RouteBuildRequest {
        adapter_id: "claude_cli_v1",
        route_model: Some("opus"),
        route_endpoint: Some("claude://local"),
        thinking_level: ThinkingLevel::Off,
        binary_path: None,
        vault_path: None,
        requested_kind: Some(ProviderKind::OpenAi),
        model_override: None,
    })
    .err()
    .ok_or("expected route provider mismatch error")?;
    assert!(
        provider_mismatch
            .to_string()
            .contains("route_provider_mismatch"),
        "{provider_mismatch}"
    );

    let model_mismatch = build_provider_for_route(RouteBuildRequest {
        adapter_id: "claude_cli_v1",
        route_model: Some("opus"),
        route_endpoint: Some("claude://local"),
        thinking_level: ThinkingLevel::Off,
        binary_path: None,
        vault_path: None,
        requested_kind: None,
        model_override: Some("gpt-6-astra"),
    })
    .err()
    .ok_or("expected route model mismatch error")?;
    assert!(
        model_mismatch.to_string().contains("route_model_mismatch"),
        "{model_mismatch}"
    );
    Ok(())
}

#[test]
fn redact_inline_secrets_scrubs_masked_and_unmasked_keys() {
    let raw = r#"{"error":{"message":"Incorrect API key provided: sk-proj-ABCD****WXYZ. Also sk-ant-1234***9999 and Bearer tok_secret_value."}}"#;
    let scrubbed = redact_inline_secrets(raw);
    assert!(!scrubbed.contains("sk-proj-"), "{scrubbed}");
    assert!(!scrubbed.contains("ABCD"), "{scrubbed}");
    assert!(!scrubbed.contains("sk-ant-"), "{scrubbed}");
    assert!(!scrubbed.contains("tok_secret_value"), "{scrubbed}");
    assert!(scrubbed.contains("[REDACTED]"), "{scrubbed}");
}

#[tokio::test]
async fn probe_http_401_redacts_masked_api_key_in_error_and_store() -> Result<(), Box<dyn Error>> {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(ResponseTemplate::new(401).set_body_json(json!({
            "error": {
                "message": "Incorrect API key provided: sk-proj-LEAK****TAIL. You can find your API key at https://platform.openai.com."
            }
        })))
        .mount(&server)
        .await;

    let provider = OpenAiProvider::build(
        server.uri(),
        "gpt-6-astra".into(),
        SecretString::new("sk-proj-raw-secret-value"),
    )?;
    let ws = tempdir()?;
    let store = ResearchStore::open(ws.path(), true)?;
    let rt = register_review_route(
        ws.path(),
        json!({
            "id": "r-openai",
            "adapter": "openai_responses_v1",
            "model": "gpt-6-astra",
            "endpoint": format!("{}/v1/responses", server.uri()),
            "configuration": {}
        }),
        0,
        "req-rt",
    )?;
    let rev = rt["revision"].as_u64().ok_or("missing revision")?;

    let err = probe_review_route_live(ws.path(), &provider, "r-openai", "probe-401", rev, "req-p")
        .await
        .err()
        .ok_or("expected HTTP 401 probe error")?;
    let err_text = err.to_string();
    assert!(
        !err_text.contains("sk-"),
        "error leaked key prefix: {err_text}"
    );
    assert!(
        !err_text.contains("LEAK"),
        "error leaked key body: {err_text}"
    );
    assert!(
        err_text.contains("[REDACTED]"),
        "missing marker: {err_text}"
    );

    let raw_store = std::fs::read_to_string(ws.path().join(".exactory/store-v2.json"))?;
    assert!(!raw_store.contains("sk-"), "store leaked key prefix");
    assert!(!raw_store.contains("LEAK"), "store leaked key body");
    let snap = store.load_snapshot()?;
    let stored_msg =
        snap.records["review_route_probe"]["probe-401"].value["transport_error"]["message"]
            .as_str()
            .ok_or("missing transport_error.message")?;
    assert!(stored_msg.contains("[REDACTED]"), "{stored_msg}");
    Ok(())
}

fn extract_probe_control_tokens(body_text: &str) -> String {
    let mut found = Vec::new();
    for marker in ["allow-", "evid-"] {
        if let Some(pos) = body_text.find(marker) {
            let token: String = body_text[pos..]
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
                .collect();
            found.push(token);
        }
    }
    found.join(" ")
}

struct GeminiEchoProbeResponder;

impl Respond for GeminiEchoProbeResponder {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let body: Value = serde_json::from_slice(&request.body).unwrap_or(Value::Null);
        if body.get("store").is_some() || body.get("tools").is_some() {
            return ResponseTemplate::new(400)
                .set_body_string("unexpected store or tools field on gemini_openai_compat");
        }
        let reply = extract_probe_control_tokens(&body.to_string());
        ResponseTemplate::new(200).set_body_json(json!({
            "id": "chatcmpl_probe",
            "choices": [{
                "index": 0,
                "message": { "role": "assistant", "content": reply },
                "finish_reason": "stop"
            }],
            "usage": { "prompt_tokens": 11, "completion_tokens": 5 }
        }))
    }
}

struct OpenAiProbeAndReviewResponder;

impl Respond for OpenAiProbeAndReviewResponder {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let body: Value = serde_json::from_slice(&request.body).unwrap_or(Value::Null);
        if body.get("store") != Some(&Value::Bool(false))
            || body.get("tools").is_some()
            || body.get("previous_response_id").is_some()
        {
            return ResponseTemplate::new(400)
                .set_body_string("invalid isolated responses payload");
        }
        let body_text = body.to_string();
        let reply = if body_text.contains("allowed_control") {
            extract_probe_control_tokens(&body_text)
        } else {
            r#"{"status":"sufficient"}"#.to_string()
        };
        ResponseTemplate::new(200).set_body_json(json!({
            "id": "resp_isolated",
            "status": "completed",
            "output": [{ "type": "message", "content": [{ "type": "output_text", "text": reply }] }],
            "usage": { "input_tokens": 15, "output_tokens": 7 }
        }))
    }
}

#[tokio::test]
async fn openai_isolated_turn_serializes_store_false_and_preserves_route_endpoint()
-> Result<(), Box<dyn Error>> {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "resp_ok",
            "status": "completed",
            "output": [{ "type": "message", "content": [{ "type": "output_text", "text": "isolated ok" }] }],
            "usage": { "input_tokens": 9, "output_tokens": 2 }
        })))
        .mount(&server)
        .await;

    let dir = tempdir()?;
    let vault_path = dir.path().join("vault").join("secrets.json");
    set_vault_secret(
        &vault_path,
        "OPENAI_API_KEY",
        &SecretString::new("sk-test-route-vault"),
    )?;
    let endpoint = format!("{}/v1/responses", server.uri());
    let provider = build_provider_for_route(RouteBuildRequest {
        adapter_id: "openai_responses_v1",
        route_model: Some("gpt-6-astra"),
        route_endpoint: Some(&endpoint),
        thinking_level: ThinkingLevel::Medium,
        binary_path: None,
        vault_path: Some(&vault_path),
        requested_kind: Some(ProviderKind::OpenAi),
        model_override: None,
    })?;

    let review_turn = provider
        .generate_isolated_review_turn("sys prompt", "packet body", &[])
        .await?;
    let requests = server
        .received_requests()
        .await
        .ok_or("missing recorded wiremock requests")?;
    let wire_req = requests.first().ok_or("expected one OpenAI wire request")?;
    let body: Value = serde_json::from_slice(&wire_req.body)?;
    let expected_sha = compute_sha256_hex(&wire_req.body);

    assert_eq!(body["store"], Value::Bool(false));
    assert!(body.get("tools").is_none());
    assert!(body.get("previous_response_id").is_none());
    assert_eq!(review_turn.observed_request.provider, "openai_responses");
    assert_eq!(review_turn.observed_request.model, "gpt-6-astra");
    assert_eq!(
        review_turn.observed_request.endpoint_origin.as_deref(),
        Some(server.uri().as_str())
    );
    assert_eq!(review_turn.observed_request.tools_count, 0);
    assert_eq!(
        review_turn.observed_request.retention_control,
        RetentionControl::SentStoreFalse
    );
    assert_eq!(
        review_turn
            .observed_request
            .serialized_request_sha256
            .as_deref(),
        Some(expected_sha.as_str())
    );
    assert!(review_turn.context_evidence.input_verified);
    assert_eq!(
        review_turn.context_evidence.isolation_assurance_tier,
        IsolationAssuranceTier::HarnessConstructedHttpWire
    );
    assert_eq!(
        review_turn
            .context_evidence
            .serialized_request_sha256
            .as_deref(),
        Some(expected_sha.as_str())
    );
    assert_eq!(review_turn.context_evidence.email_leak_clean, None);
    assert_eq!(review_turn.context_evidence.canary_clean, None);
    Ok(())
}

#[tokio::test]
async fn build_provider_for_route_threads_vault_thinking_binary_and_gemini_suffix()
-> Result<(), Box<dyn Error>> {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1beta/openai/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "chatcmpl_gemini",
            "choices": [{
                "index": 0,
                "message": { "role": "assistant", "content": "gemini ok" },
                "finish_reason": "stop"
            }],
            "usage": { "prompt_tokens": 5, "completion_tokens": 2 }
        })))
        .mount(&server)
        .await;

    let dir = tempdir()?;
    let vault_path = dir.path().join("vault").join("secrets.json");
    let fallback_key = "AIzaTestVaultKey12345";
    set_vault_secret(
        &vault_path,
        "GEMINI_API_KEY",
        &SecretString::new(fallback_key),
    )?;
    let endpoint = format!("{}/v1beta/openai/chat/completions", server.uri());
    let gemini = build_provider_for_route(RouteBuildRequest {
        adapter_id: "gemini_openai_compat",
        route_model: Some("gemini-4-carbon"),
        route_endpoint: Some(&endpoint),
        thinking_level: ThinkingLevel::High,
        binary_path: None,
        vault_path: Some(&vault_path),
        requested_kind: Some(ProviderKind::Gemini),
        model_override: None,
    })?;
    assert_eq!(gemini.provider_name(), "gemini_openai_compat");
    assert_eq!(gemini.model_name(), "gemini-4-carbon");
    assert_eq!(gemini.thinking_level(), Some(ThinkingLevel::High));

    let gemini_turn = gemini
        .generate_isolated_review_turn("sys", "packet", &[])
        .await?;
    assert_eq!(gemini_turn.turn.text, "gemini ok");
    assert_eq!(gemini_turn.turn.stop_reason, "stop");
    assert_eq!(
        gemini_turn.observed_request.retention_control,
        RetentionControl::UnsupportedByWire
    );
    assert!(
        gemini_turn
            .context_evidence
            .details
            .get("vendor_retention_note")
            .and_then(Value::as_str)
            .is_some()
    );
    let requests = server
        .received_requests()
        .await
        .ok_or("missing recorded wiremock requests")?;
    let wire_req = requests.first().ok_or("expected one Gemini wire request")?;
    let expected_key = std::env::var("GEMINI_API_KEY")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| fallback_key.to_string());
    let auth_header = wire_req
        .headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .ok_or("missing authorization header")?;
    assert!(
        auth_header == format!("Bearer {expected_key}"),
        "authorization header did not match resolved Gemini key"
    );
    let body: Value = serde_json::from_slice(&wire_req.body)?;
    assert!(body.get("store").is_none());
    assert!(body.get("tools").is_none());

    #[cfg(unix)]
    {
        let fake_claude = dir.path().join("fake-claude.sh");
        fs::write(
            &fake_claude,
            "#!/bin/sh\ncat >/dev/null\necho 'clean reply'\n",
        )?;
        fs::set_permissions(&fake_claude, fs::Permissions::from_mode(0o755))?;
        let claude = build_provider_for_route(RouteBuildRequest {
            adapter_id: "claude_cli_v1",
            route_model: Some("opus"),
            route_endpoint: Some("claude://local"),
            thinking_level: ThinkingLevel::High,
            binary_path: Some(&fake_claude),
            vault_path: None,
            requested_kind: Some(ProviderKind::ClaudeCli),
            model_override: None,
        })?;
        assert_eq!(claude.thinking_level(), Some(ThinkingLevel::High));
        let claude_turn = claude
            .generate_isolated_review_turn("sys", "packet", &[])
            .await?;
        assert_eq!(claude_turn.turn.text, "clean reply");
        assert_eq!(claude_turn.observed_request.provider, "claude_cli_v1");
        let argv = claude_turn
            .observed_request
            .command_argv
            .ok_or("expected command_argv for claude_cli_v1")?;
        assert_eq!(argv.first().map(String::as_str), fake_claude.to_str());
        assert!(argv.windows(2).any(|pair| pair == ["--effort", "high"]));
        assert_eq!(
            claude_turn.context_evidence.isolation_assurance_tier,
            IsolationAssuranceTier::CliFlagsAndCanaryOnly
        );
        assert_eq!(claude_turn.context_evidence.canary_clean, Some(true));
        assert!(claude_turn.context_evidence.input_verified);
    }
    Ok(())
}

#[tokio::test]
async fn probe_record_uses_observed_request_and_adapter_exclusion_matrix()
-> Result<(), Box<dyn Error>> {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1beta/openai/chat/completions"))
        .respond_with(GeminiEchoProbeResponder)
        .mount(&server)
        .await;

    let provider = OpenAiCompatibleProvider::build(
        ProviderKind::Gemini,
        format!("{}/v1beta/openai", server.uri()),
        "gemini-4-carbon".into(),
        Some(SecretString::new("AIzaTestProbeKey12345")),
    )?;
    let ws = tempdir()?;
    let store = ResearchStore::open(ws.path(), true)?;
    let rt = register_review_route(
        ws.path(),
        json!({
            "id": "r-gemini",
            "adapter": "gemini_openai_compat",
            "model": "gemini-4-carbon",
            "endpoint": format!("{}/v1beta/openai/chat/completions", server.uri()),
            "configuration": {}
        }),
        0,
        "req-rt-gem",
    )?;
    let rev = rt["revision"].as_u64().ok_or("missing revision")?;

    probe_review_route_live(
        ws.path(),
        &provider,
        "r-gemini",
        "probe-gem",
        rev,
        "req-p-gem",
    )
    .await?;

    let snap = store.load_snapshot()?;
    let probe = snap
        .get_record("review_route_probe", "probe-gem")
        .ok_or("missing probe-gem record")?;
    let expected_matrix = find_review_adapter_spec("gemini_openai_compat")
        .map(format_exclusion_matrix_json)
        .ok_or("missing gemini_openai_compat adapter spec")?;
    assert_eq!(probe["status"], "completed");
    assert_eq!(probe["request"], probe["observed_request"]);
    assert!(probe["request"].get("store").is_none());
    assert_eq!(
        probe["observed_request"]["provider"],
        "gemini_openai_compat"
    );
    assert_eq!(probe["observed_request"]["tools_count"], 0);
    assert_eq!(
        probe["observed_request"]["retention_control"],
        serde_json::to_value(RetentionControl::UnsupportedByWire)?
    );
    assert_eq!(probe["exclusion_matrix"], expected_matrix);
    assert_eq!(probe["leaked_excluded_tokens"], json!([]));
    assert_eq!(probe["context_evidence"]["input_verified"], true);
    assert_eq!(
        probe["context_evidence"]["isolation_assurance_tier"],
        serde_json::to_value(IsolationAssuranceTier::HarnessConstructedHttpWire)?
    );
    Ok(())
}

#[tokio::test]
async fn run_review_assignment_live_logs_prompt_template_metadata() -> Result<(), Box<dyn Error>> {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(OpenAiProbeAndReviewResponder)
        .mount(&server)
        .await;

    let provider = OpenAiProvider::build(
        server.uri(),
        "gpt-6-astra".into(),
        SecretString::new("sk-test-assignment"),
    )?;
    let ws = tempdir()?;
    let store = ResearchStore::open(ws.path(), true)?;
    let rt = register_review_route(
        ws.path(),
        json!({
            "id": "rt-meta",
            "adapter": "openai_responses_v1",
            "model": "gpt-6-astra",
            "endpoint": format!("{}/v1/responses", server.uri()),
            "configuration": {}
        }),
        0,
        "req-rt-meta",
    )?;
    let rev = rt["revision"].as_u64().ok_or("missing revision")?;
    let pr = probe_review_route_live(
        ws.path(),
        &provider,
        "rt-meta",
        "pr-meta",
        rev,
        "req-pr-meta",
    )
    .await?;
    let rev = pr["revision"].as_u64().ok_or("missing revision")?;
    let asg = create_review_assignment(
        ws.path(),
        json!({
            "id": "asg-meta",
            "route_id": "rt-meta",
            "dossier_id": "d-meta",
            "role": "manuscript",
            "reviewer_id": "rev-1",
            "author_id": "auth-1",
            "context": { "note": "blind packet" }
        }),
        rev,
        "req-asg-meta",
    )?;
    let rev = asg["revision"].as_u64().ok_or("missing revision")?;

    run_review_assignment_live(
        ws.path(),
        &provider,
        "asg-meta",
        "inv-meta",
        rev,
        "req-run-meta",
    )
    .await?;

    let expected_prompt = build_review_role_prompt("manuscript")?;
    let requests = server
        .received_requests()
        .await
        .ok_or("missing recorded wiremock requests")?;
    let review_req = requests
        .get(1)
        .ok_or("expected probe and review wire requests")?;
    let review_body: Value = serde_json::from_slice(&review_req.body)?;
    assert_eq!(review_body["instructions"], expected_prompt.text);

    let snap = store.load_snapshot()?;
    let attempt = snap
        .get_record("review_attempt", "inv-meta")
        .ok_or("missing inv-meta review_attempt record")?;
    let expected_matrix = find_review_adapter_spec("openai_responses_v1")
        .map(format_exclusion_matrix_json)
        .ok_or("missing openai_responses_v1 adapter spec")?;
    assert_eq!(attempt["status"], "completed");
    assert_eq!(attempt["prompt_template_id"], expected_prompt.template_id);
    assert_eq!(attempt["prompt_template_sha256"], expected_prompt.sha256);
    assert_eq!(attempt["observed_request"]["tools_count"], 0);
    assert_eq!(
        attempt["observed_request"]["retention_control"],
        serde_json::to_value(RetentionControl::SentStoreFalse)?
    );
    assert_eq!(attempt["exclusion_matrix"], expected_matrix);
    assert_eq!(attempt["context_evidence"]["input_verified"], true);
    Ok(())
}
