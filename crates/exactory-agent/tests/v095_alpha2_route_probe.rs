use std::error::Error;

use exactory_agent::provider::{
    OpenAiProvider, ProviderKind, build_provider_for_route, redact_inline_secrets,
    resolve_provider_kind_for_route_adapter,
};
use exactory_agent::review_runner::probe_review_route_live;
use exactory_core::review::register_review_route;
use exactory_core::secret::SecretString;
use exactory_core::store::ResearchStore;
use serde_json::json;
use tempfile::tempdir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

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

    let unsupported = resolve_provider_kind_for_route_adapter("unknown_cli_v1")
        .err()
        .ok_or("expected unsupported adapter error")?;
    assert!(unsupported.to_string().contains("unsupported_adapter"));

    let claude = build_provider_for_route(
        "claude_cli_v1",
        Some("opus"),
        Some("claude://local"),
        None,
        None,
    )?;
    assert_eq!(claude.model_name(), "opus");
    assert_eq!(claude.provider_name(), "claude_cli_v1");

    let codex = build_provider_for_route(
        "codex_cli_v1",
        Some("gpt-6-astra"),
        Some("codex://local"),
        None,
        None,
    )?;
    assert_eq!(codex.model_name(), "gpt-6-astra");
    assert_eq!(codex.provider_name(), "codex_cli_v1");

    let provider_mismatch = build_provider_for_route(
        "claude_cli_v1",
        Some("opus"),
        Some("claude://local"),
        Some(ProviderKind::OpenAi),
        None,
    )
    .err()
    .ok_or("expected route provider mismatch error")?;
    assert!(
        provider_mismatch
            .to_string()
            .contains("route_provider_mismatch"),
        "{provider_mismatch}"
    );

    let model_mismatch = build_provider_for_route(
        "claude_cli_v1",
        Some("opus"),
        Some("claude://local"),
        None,
        Some("gpt-6-astra"),
    )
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
