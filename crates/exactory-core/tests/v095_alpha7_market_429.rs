use std::error::Error;
use std::fs;

use exactory_core::config::ApiBaseUrl;
use exactory_core::market::MarketClient;
use exactory_core::math_preflight::{
    MATH_PREFLIGHT_PROTOCOL, build_expected_math_renderer, post_math_problem_with_receipt,
};
use exactory_core::secret::SecretString;
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn build_sample_payload() -> Value {
    json!({
        "title": "Sample Conjecture on Trees",
        "area": "math.CO",
        "statement": "For every tree $T$, we have $$f(T) \\ge 0.$$",
        "motivation": "Motivation text",
        "currentState": "Current state text",
        "resolutionCriteria": "Resolution criteria text",
        "changesIfResolved": "Changes if resolved text",
        "citations": [{"citation": "Smith (2024)", "locator": "10.1000/abc"}],
    })
}

fn build_valid_preflight() -> Value {
    json!({
        "protocol": MATH_PREFLIGHT_PROTOCOL,
        "valid": true,
        "unsupported_fields": [],
        "errors": [],
        "renderer": build_expected_math_renderer(),
        "math_fields": [
            "statement",
            "statementDetails",
            "motivation",
            "currentState",
            "resolutionCriteria",
            "changesIfResolved"
        ],
        "fields": {
            "statement": {
                "present": true,
                "formulas": [
                    {"tex": "T", "display": false, "start": 15, "end": 18},
                    {"tex": "f(T) \\ge 0.", "display": true, "start": 28, "end": 43}
                ]
            },
            "statementDetails": {"present": false, "formulas": []},
            "motivation": {"present": true, "formulas": []},
            "currentState": {"present": true, "formulas": []},
            "resolutionCriteria": {"present": true, "formulas": []},
            "changesIfResolved": {"present": true, "formulas": []}
        }
    })
}

async fn submit_with_create_response(
    create_response: ResponseTemplate,
) -> Result<(String, Value), Box<dyn Error>> {
    let server = MockServer::start().await;
    let temp_dir = tempfile::tempdir()?;
    let receipt_path = temp_dir.path().join("receipt.json");
    let payload = build_sample_payload();

    Mock::given(method("POST"))
        .and(path("/api/v1/math-problems/preflight"))
        .respond_with(ResponseTemplate::new(200).set_body_json(build_valid_preflight()))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/math-problems"))
        .respond_with(create_response)
        .expect(1)
        .mount(&server)
        .await;

    let client = MarketClient::build(
        ApiBaseUrl::parse(&server.uri())?,
        Some(SecretString::new("exk_test")),
        temp_dir.path().to_path_buf(),
    )?;
    let err = post_math_problem_with_receipt(&client, &payload, Some(&receipt_path))
        .await
        .err()
        .ok_or("expected math problem creation to fail")?;
    let saved_receipt: Value = serde_json::from_str(&fs::read_to_string(&receipt_path)?)?;
    Ok((err.to_string(), saved_receipt))
}

#[tokio::test]
async fn records_rate_limited_rejection_with_retry_after_header() -> Result<(), Box<dyn Error>> {
    let response = ResponseTemplate::new(429)
        .insert_header("Retry-After", "580")
        .set_body_json(json!({"error": "rate_limited"}));
    let (err_msg, saved_receipt) = submit_with_create_response(response).await?;

    assert!(
        err_msg.contains("429"),
        "expected HTTP 429 in error: {err_msg}"
    );
    assert!(
        err_msg.contains("rate_limited"),
        "expected rate_limited in error: {err_msg}"
    );
    assert!(
        err_msg.contains("580"),
        "expected retry delay 580 in error: {err_msg}"
    );
    assert_eq!(saved_receipt["creation_http_status"], 429);
    assert_eq!(saved_receipt["retry_after_seconds"], 580);
    assert_eq!(saved_receipt["submission_state"], "rejected_rate_limited");
    assert_eq!(saved_receipt.get("public_id"), Some(&Value::Null));
    Ok(())
}

#[tokio::test]
async fn records_rate_limited_rejection_with_body_retry_after() -> Result<(), Box<dyn Error>> {
    let response = ResponseTemplate::new(429)
        .set_body_json(json!({"error": "rate_limited", "retryAfterSeconds": 120}));
    let (err_msg, saved_receipt) = submit_with_create_response(response).await?;

    assert!(
        err_msg.contains("120"),
        "expected retry delay 120 in error: {err_msg}"
    );
    assert_eq!(saved_receipt["creation_http_status"], 429);
    assert_eq!(saved_receipt["retry_after_seconds"], 120);
    assert_eq!(saved_receipt["submission_state"], "rejected_rate_limited");
    Ok(())
}

#[tokio::test]
async fn keeps_outcome_unknown_for_proxy_429_without_code() -> Result<(), Box<dyn Error>> {
    let response = ResponseTemplate::new(429)
        .insert_header("Retry-After", "45")
        .set_body_string("Too Many Requests");
    let (err_msg, saved_receipt) = submit_with_create_response(response).await?;

    assert!(
        err_msg.contains("45"),
        "expected retry delay 45 in error: {err_msg}"
    );
    assert_eq!(saved_receipt["submission_state"], "outcome_unknown");
    assert_eq!(saved_receipt["creation_http_status"], 429);
    assert_eq!(saved_receipt["retry_after_seconds"], 45);
    Ok(())
}

#[tokio::test]
async fn keeps_outcome_unknown_for_internal_server_error() -> Result<(), Box<dyn Error>> {
    let response = ResponseTemplate::new(500).set_body_json(json!({"error": "internal_error"}));
    let (_err_msg, saved_receipt) = submit_with_create_response(response).await?;

    assert_eq!(saved_receipt["submission_state"], "outcome_unknown");
    Ok(())
}
