use exactory_agent::provider::{ModelProvider, OpenAiProvider};
use exactory_agent::review_runner::{probe_review_route_live, run_review_assignment_live};
use exactory_core::review::{
    assess_assignment_state, assess_route_state, create_review_assignment, register_review_route,
};
use exactory_core::secret::SecretString;
use exactory_core::store::ResearchStore;
use serde_json::{Value, json};
use tempfile::tempdir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

struct EchoControlsResponder;

impl Respond for EchoControlsResponder {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let body: Value = serde_json::from_slice(&request.body).unwrap_or(Value::Null);
        let tools_empty = body
            .get("tools")
            .is_none_or(|t| t.as_array().is_some_and(Vec::is_empty));
        if !tools_empty {
            return ResponseTemplate::new(400).set_body_string("tools must be empty");
        }
        let text = body.to_string();
        if text.contains("allowed_control") {
            let mut found = Vec::new();
            for marker in ["allow-", "evid-"] {
                if let Some(pos) = text.find(marker) {
                    let slice = &text[pos..];
                    let token: String = slice
                        .chars()
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
                        .collect();
                    found.push(token);
                }
            }
            return ResponseTemplate::new(200).set_body_json(json!({
                "id": "resp_probe",
                "status": "completed",
                "output": [{"type": "message", "content": [{"type": "output_text", "text": found.join(" ")}]}],
                "usage": {"input_tokens": 12, "output_tokens": 6}
            }));
        }
        ResponseTemplate::new(200).set_body_json(json!({
            "id": "resp_review",
            "status": "completed",
            "output": [{"type": "message", "content": [{"type": "output_text", "text": "{\"status\":\"sufficient\"}"}]}],
            "usage": {"input_tokens": 30, "output_tokens": 10}
        }))
    }
}

#[tokio::test]
async fn probes_route_and_executes_blind_review_with_zero_tools()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(EchoControlsResponder)
        .mount(&server)
        .await;

    let provider = OpenAiProvider::build(
        server.uri(),
        "gpt-6-astra".to_string(),
        SecretString::new("sk_test_only"),
    )?;
    let ws = tempdir()?;
    let store = ResearchStore::open(ws.path(), true)?;
    let rt = register_review_route(
        ws.path(),
        json!({
            "id": "rt-live",
            "adapter": "openai_responses_v1",
            "model": provider.model_name(),
            "endpoint": format!("{}/v1/responses", server.uri()),
            "configuration": {}
        }),
        0,
        "req-rt",
    )?;
    let rev = rt["revision"].as_u64().ok_or("no rev")?;

    let pr =
        probe_review_route_live(ws.path(), &provider, "rt-live", "p-live", rev, "req-pr").await?;
    let rev = pr["revision"].as_u64().ok_or("no rev")?;
    assert_eq!(
        assess_route_state(&store.load_snapshot()?, "rt-live")?["context_status"],
        "verified_for_route"
    );

    let asg = create_review_assignment(
        ws.path(),
        json!({
            "id": "asg-live",
            "route_id": "rt-live",
            "dossier_id": "d-live",
            "role": "manuscript",
            "reviewer_id": "rev-1",
            "author_id": "auth-1",
            "context": {"note": "blind submission"}
        }),
        rev,
        "req-asg",
    )?;
    let rev = asg["revision"].as_u64().ok_or("no rev")?;

    let _run =
        run_review_assignment_live(ws.path(), &provider, "asg-live", "inv-live", rev, "req-run")
            .await?;
    assert_eq!(
        assess_assignment_state(&store.load_snapshot()?, "asg-live")?["ready"],
        true
    );
    Ok(())
}

#[tokio::test]
async fn persists_failed_probe_record_on_provider_over_limit_error()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(ResponseTemplate::new(413).set_body_string("maximum context length exceeded"))
        .mount(&server)
        .await;

    let provider = OpenAiProvider::build(
        server.uri(),
        "gpt-6-astra".to_string(),
        SecretString::new("sk_test_only"),
    )?;
    let ws = tempdir()?;
    let store = ResearchStore::open(ws.path(), true)?;
    let rt = register_review_route(
        ws.path(),
        json!({
            "id": "rt-fail",
            "adapter": "openai_responses_v1",
            "model": provider.model_name(),
            "endpoint": format!("{}/v1/responses", server.uri()),
            "configuration": {}
        }),
        0,
        "req-rt-fail",
    )?;
    let rev = rt["revision"].as_u64().ok_or("no rev")?;

    let err = probe_review_route_live(ws.path(), &provider, "rt-fail", "p-fail", rev, "req-p-fail")
        .await
        .err()
        .ok_or("expected provider error")?;
    assert!(err.to_string().contains("413"));

    let snap = store.load_snapshot()?;
    let probe = snap
        .get_record("review_route_probe", "p-fail")
        .ok_or("expected persisted failed probe record")?;
    assert_eq!(probe["status"], "failed");
    assert_eq!(probe["capacity_credit"], 0);
    assert_eq!(probe["send_count"], 1);
    assert_eq!(probe["transport_error"]["kind"], "input_over_limit");
    Ok(())
}
