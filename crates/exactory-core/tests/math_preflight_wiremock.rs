use std::error::Error;
use std::fs;

use exactory_core::config::ApiBaseUrl;
use exactory_core::error::CoreError;
use exactory_core::market::MarketClient;
use exactory_core::math_preflight::{
    MATH_CSS_UNVERIFIED_OFFLINE, MATH_CSS_VERIFIED_OFFLINE, MATH_PREFLIGHT_PROTOCOL,
    MATH_RECEIPT_PROTOCOL, MATH_VERIFICATION_SCOPE, build_expected_math_renderer, check_math_page,
    compute_math_payload_digest, format_origin, load_math_receipt_for_verify,
    post_math_problem_with_receipt, verify_math_receipt, write_math_receipt,
};
use exactory_core::secret::SecretString;
use serde_json::{Value, json};
use wiremock::matchers::{header_exists, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn sample_payload() -> Value {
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

fn sample_preflight(valid: bool) -> Value {
    json!({
        "protocol": MATH_PREFLIGHT_PROTOCOL,
        "valid": valid,
        "unsupported_fields": [],
        "errors": if valid { json!([]) } else { json!([{"field": "statement", "message": "KaTeX parse error"}]) },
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

fn sample_html(public_id: &str, extra_head: &str, statement_extra_style: &str) -> String {
    format!(
        r#"<!doctype html><html><head>{extra_head}</head><body><article data-math-problem-id="{public_id}" data-math-renderer='{{"katex_version":"0.18.4","options":{{"maxSize":10,"throwOnError":false,"trust":false}},"tokenizer":"exactory-math-text-v1"}}'><h1>Sample Conjecture on Trees</h1><div data-math-field="statement" style="{statement_extra_style}">For every tree <span class="katex"><span class="katex-mathml"><math><semantics><annotation encoding="application/x-tex">T</annotation></semantics></math></span><span class="katex-html">T</span></span>, we have <span class="katex-display"><span class="katex"><span class="katex-mathml"><math><semantics><annotation encoding="application/x-tex">f(T) \ge 0.</annotation></semantics></math></span><span class="katex-html">f(T)</span></span></span></div><div data-math-field="motivation">Motivation text</div><div data-math-field="currentState">Current state text</div><div data-math-field="resolutionCriteria">Resolution criteria text</div><div data-math-field="changesIfResolved">Changes if resolved text</div></article></body></html>"#
    )
}

fn sample_detail(public_id: &str) -> Value {
    json!({
        "id": public_id,
        "title": "Sample Conjecture on Trees",
        "area": "math.CO",
        "status": "open",
        "removed": false,
        "statement": "For every tree $T$, we have $$f(T) \\ge 0.$$",
        "statementDetails": null,
        "motivation": "Motivation text",
        "currentState": "Current state text",
        "resolutionCriteria": "Resolution criteria text",
        "changesIfResolved": "Changes if resolved text",
        "citations": [{"citation": "Smith (2024)", "locator": "10.1000/abc"}],
    })
}

#[tokio::test]
async fn preflight_refusal_sends_no_creation_request_and_writes_no_receipt()
-> Result<(), Box<dyn Error>> {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir()?;
    let receipt_path = dir.path().join("receipt.json");

    Mock::given(method("POST"))
        .and(path("/api/v1/math-problems/preflight"))
        .respond_with(ResponseTemplate::new(200).set_body_json(sample_preflight(false)))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/math-problems"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id": "should-not-happen"})))
        .expect(0)
        .mount(&server)
        .await;

    let client = MarketClient::build(
        ApiBaseUrl::parse(&server.uri())?,
        Some(SecretString::new("exk_test")),
        dir.path().to_path_buf(),
    )?;
    let err = post_math_problem_with_receipt(&client, &sample_payload(), Some(&receipt_path))
        .await
        .err()
        .ok_or("expected preflight failure")?;
    assert!(err.to_string().contains("No creation request was sent."));
    assert!(!receipt_path.exists());
    Ok(())
}

#[tokio::test]
async fn post_and_readback_verifies_offline_and_omits_auth_on_public_html()
-> Result<(), Box<dyn Error>> {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir()?;
    let receipt_path = dir.path().join("receipt.json");
    let detail = sample_detail("prob-42");

    Mock::given(method("POST"))
        .and(path("/api/v1/math-problems/preflight"))
        .respond_with(ResponseTemplate::new(200).set_body_json(sample_preflight(true)))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/math-problems"))
        .respond_with(ResponseTemplate::new(201).set_body_json(detail.clone()))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/math-problems/prob-42"))
        .and(header_exists("authorization"))
        .respond_with(ResponseTemplate::new(200).set_body_json(detail))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/math/prob-42"))
        .respond_with(ResponseTemplate::new(200).set_body_string(sample_html("prob-42", "", "")))
        .expect(1)
        .mount(&server)
        .await;

    let client = MarketClient::build(
        ApiBaseUrl::parse(&server.uri())?,
        Some(SecretString::new("exk_secret_token")),
        dir.path().to_path_buf(),
    )?;
    let outcome =
        post_math_problem_with_receipt(&client, &sample_payload(), Some(&receipt_path)).await?;
    assert_eq!(outcome.exit_code, 0);
    assert!(outcome.error_message.is_none());
    assert!(outcome.css_warnings.is_empty());

    let requests = server
        .received_requests()
        .await
        .ok_or("missing wiremock request log")?;
    let html_req = requests
        .iter()
        .find(|r| r.url.path() == "/math/prob-42")
        .ok_or("missing /math/prob-42 request")?;
    assert!(
        !html_req.headers.contains_key("authorization"),
        "public HTML GET must never send Authorization header"
    );

    let saved: Value = serde_json::from_str(&fs::read_to_string(&receipt_path)?)?;
    assert_eq!(saved["verification"]["status"], "verified");
    assert_eq!(saved["verification"]["scope"], MATH_VERIFICATION_SCOPE);
    assert_eq!(
        saved["verification"]["css_visibility"],
        MATH_CSS_VERIFIED_OFFLINE
    );
    assert_eq!(saved["verification"]["historical_comparison"], "complete");
    Ok(())
}

#[tokio::test]
async fn linked_stylesheet_and_inline_hiding_report_warnings_alongside_hard_error()
-> Result<(), Box<dyn Error>> {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir()?;
    let receipt_path = dir.path().join("receipt-err.json");
    let payload = sample_payload();
    let origin = format_origin(&server.uri())?;
    let receipt = json!({
        "protocol": MATH_RECEIPT_PROTOCOL,
        "origin": origin,
        "payload": payload,
        "payload_sha256": compute_math_payload_digest(&payload)?,
        "preflight": sample_preflight(true),
        "renderer": build_expected_math_renderer(),
        "submission_state": "outcome_unknown",
        "public_id": null,
        "creation_response": null,
        "verification": {"status": "not_run"},
    });
    write_math_receipt(&receipt_path, &receipt)?;

    Mock::given(method("GET"))
        .and(path("/api/v1/math-problems/prob-99"))
        .respond_with(ResponseTemplate::new(200).set_body_json(sample_detail("prob-99")))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/math/prob-99"))
        .respond_with(ResponseTemplate::new(200).set_body_string(sample_html(
            "prob-99",
            r#"<link rel="stylesheet" href="/site.css">"#,
            "display: none",
        )))
        .mount(&server)
        .await;

    let client = MarketClient::build(
        ApiBaseUrl::parse(&server.uri())?,
        Some(SecretString::new("exk_test")),
        dir.path().to_path_buf(),
    )?;
    let (loaded_path, mut loaded) =
        load_math_receipt_for_verify(&receipt_path, &origin, "prob-99", true)?;
    let outcome = verify_math_receipt(&client, &loaded_path, &mut loaded).await?;
    assert!(!outcome.errors.is_empty());
    assert!(!outcome.css_warnings.is_empty());
    assert_eq!(
        outcome.verification["css_visibility"],
        MATH_CSS_UNVERIFIED_OFFLINE
    );
    assert_eq!(loaded["public_id"], "prob-99");
    assert_eq!(loaded["public_id_source"], "explicit-recovery");
    Ok(())
}

#[tokio::test]
async fn refuses_existing_receipt_path_and_allows_preflight_under_override_marker()
-> Result<(), Box<dyn Error>> {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir()?;
    let auto_dir = dir.path().join(".exactory").join("automatic-passes");
    fs::create_dir_all(&auto_dir)?;
    fs::write(auto_dir.join("marker.json"), r#"{"gate":"post"}"#)?;

    let new_receipt_path = dir.path().join("blocked-by-guard.json");
    let receipt_path = dir.path().join("existing.json");
    fs::write(&receipt_path, "{}")?;

    Mock::given(method("POST"))
        .and(path("/api/v1/math-problems/preflight"))
        .respond_with(ResponseTemplate::new(200).set_body_json(sample_preflight(true)))
        .expect(3)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/math-problems"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id": "never"})))
        .expect(0)
        .mount(&server)
        .await;

    let client = MarketClient::build(
        ApiBaseUrl::parse(&server.uri())?,
        Some(SecretString::new("exk_test")),
        dir.path().to_path_buf(),
    )?;
    // Write-free preflight succeeds even when an unresolved automatic-pass marker is present.
    let pre = client.post_math_preflight(&sample_payload()).await?;
    assert_eq!(pre.status, 200);

    // Override guard denies posting before creating any submission receipt on disk.
    let guard_err =
        post_math_problem_with_receipt(&client, &sample_payload(), Some(&new_receipt_path))
            .await
            .err()
            .ok_or("expected GateDenied under automatic-pass marker")?;
    assert!(matches!(guard_err, CoreError::GateDenied(_)));
    assert!(!new_receipt_path.exists());

    // After removing the marker, reusing an existing receipt path is refused before POST /api/v1/math-problems.
    fs::remove_file(auto_dir.join("marker.json"))?;
    let err = post_math_problem_with_receipt(&client, &sample_payload(), Some(&receipt_path))
        .await
        .err()
        .ok_or("expected existing receipt refusal")?;
    assert!(
        err.to_string()
            .contains("Cannot prepare submission receipt")
    );
    assert!(err.to_string().contains("No creation request was sent."));
    Ok(())
}

#[test]
fn detects_html5_entity_obfuscated_inline_hiding_and_deep_nesting() -> Result<(), Box<dyn Error>> {
    let receipt = json!({
        "protocol": MATH_RECEIPT_PROTOCOL,
        "renderer": build_expected_math_renderer(),
        "payload": sample_payload(),
        "preflight": sample_preflight(true),
    });
    for style in [
        "display&colon;none",
        "display&#58none",
        "display&#000000000000000000058;none",
        "display&#x3Anone",
    ] {
        let html = sample_html("prob-ent", "", style);
        let check = check_math_page(&html, "prob-ent", &receipt)?;
        assert!(
            !check.errors.is_empty(),
            "expected hidden inline style '{style}' to fail check_math_page"
        );
    }

    let open = "<span>".repeat(5_000);
    let close = "</span>".repeat(5_000);
    let deep_html = format!(
        r#"<!doctype html><html><body>{open}<article data-math-problem-id="prob-deep"></article>{close}</body></html>"#
    );
    let deep_check = check_math_page(&deep_html, "prob-deep", &receipt)?;
    assert!(!deep_check.errors.is_empty());
    Ok(())
}
