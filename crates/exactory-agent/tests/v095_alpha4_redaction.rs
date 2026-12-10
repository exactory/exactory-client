use std::error::Error;

use async_trait::async_trait;
use exactory_agent::provider::{
    ChatMessage, ModelProvider, ProviderTurn, ReviewTurn, ToolSpec, redact_inline_secrets,
};
use exactory_agent::review_runner::probe_review_route_live;
use exactory_agent::{AgentError, AgentResult};
use exactory_core::review::register_review_route;
use exactory_core::store::ResearchStore;
use serde_json::json;
use tempfile::tempdir;

struct FailingSecretProvider;

#[async_trait]
impl ModelProvider for FailingSecretProvider {
    fn provider_name(&self) -> &str {
        "openai_responses"
    }

    fn model_name(&self) -> &str {
        "gpt-6-astra"
    }

    async fn generate_turn(
        &self,
        _system_prompt: &str,
        _messages: &[ChatMessage],
        _tools: &[ToolSpec],
    ) -> AgentResult<ProviderTurn> {
        Err(AgentError::Network(
            "upstream rejected sk-ab...9876 and sk-proj-****...WXYZ (raw sk-proj-SECRET1234)."
                .into(),
        ))
    }

    async fn generate_isolated_review_turn(
        &self,
        _system_prompt: &str,
        _user_packet: &str,
        _excluded_controls: &[String],
    ) -> AgentResult<ReviewTurn> {
        Err(AgentError::Network(
            "upstream rejected sk-ab...9876 and sk-proj-****...WXYZ (raw sk-proj-SECRET1234)."
                .into(),
        ))
    }
}

#[test]
fn redact_inline_secrets_scrubs_ellipsis_and_bullet_masked_tokens_without_eating_period() {
    let raw = "Keys: sk-proj-****...WXYZ, sk-ab...1234, sk-...5678, sk-proj-ab\u{2026}Z999, sk-proj-cd\u{2022}\u{2022}Q111, and sk-proj-ABCD****EFGH.";
    let scrubbed = redact_inline_secrets(raw);
    for forbidden in [
        "sk-proj-", "sk-ab", "sk-...", "WXYZ", "1234", "5678", "Z999", "Q111", "ABCD", "EFGH",
    ] {
        assert!(
            !scrubbed.contains(forbidden),
            "scrubbed output leaked '{forbidden}': {scrubbed}"
        );
    }
    assert!(
        scrubbed.ends_with("[REDACTED]."),
        "trailing sentence period should remain intact: {scrubbed}"
    );
}

#[tokio::test]
async fn probe_review_route_live_redacts_returned_error_and_store_message()
-> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    let store = ResearchStore::open(ws.path(), true)?;
    let rt = register_review_route(
        ws.path(),
        json!({
            "id": "r-openai",
            "adapter": "openai_responses_v1",
            "model": "gpt-6-astra",
            "endpoint": "https://api.openai.com/v1/responses",
            "configuration": {}
        }),
        0,
        "req-rt",
    )?;
    let rev = rt["revision"].as_u64().ok_or("missing revision")?;

    let err = probe_review_route_live(
        ws.path(),
        &FailingSecretProvider,
        "r-openai",
        "probe-err",
        rev,
        "req-p",
    )
    .await
    .err()
    .ok_or("expected probe failure")?;
    let err_text = err.to_string();
    for forbidden in ["sk-ab", "sk-proj-", "9876", "WXYZ", "SECRET1234"] {
        assert!(
            !err_text.contains(forbidden),
            "returned error leaked '{forbidden}': {err_text}"
        );
    }
    let snap = store.load_snapshot()?;
    let stored_msg =
        snap.records["review_route_probe"]["probe-err"].value["transport_error"]["message"]
            .as_str()
            .ok_or("missing transport_error.message")?;
    for forbidden in ["sk-ab", "sk-proj-", "9876", "WXYZ", "SECRET1234"] {
        assert!(
            !stored_msg.contains(forbidden),
            "stored transport_error.message leaked '{forbidden}': {stored_msg}"
        );
    }
    Ok(())
}
