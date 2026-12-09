use exactory_core::config::ApiBaseUrl;
use exactory_core::error::CoreError;
use exactory_core::market::MarketClient;
use exactory_core::secret::SecretString;
use exactory_core::validation::{
    build_api_path, encode_identifier_path, normalize_paper_identifier, parse_citations_json,
    parse_strict_json, split_math_statement, validate_evidence_url, validate_lean_source_url,
    validate_lean_theorem_name, validate_plain_text_bounds, validate_posted_github_url,
    validate_versioned_writeup,
};
use reqwest::Method;
use serde_json::json;
use tempfile::tempdir;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[test]
fn validates_identifiers_text_bounds_and_links() -> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(
        normalize_paper_identifier("2301.00001v2"),
        "10.48550/arxiv.2301.00001"
    );
    assert_eq!(
        normalize_paper_identifier("arXiv:2301.00001"),
        "arXiv:2301.00001"
    );
    assert_eq!(normalize_paper_identifier("math/0601001"), "math/0601001");
    assert_eq!(
        build_api_path(&["verifications", "a b"])?,
        "/api/v1/verifications/a%20b"
    );
    assert!(build_api_path(&["verifications", ".."]).is_err());
    assert_eq!(
        encode_identifier_path("10.5281/zenodo.123")?,
        "10.5281/zenodo.123"
    );
    assert!(encode_identifier_path("10.5281/..").is_err());

    // Emoji takes 2 UTF-16 code units.
    assert!(validate_plain_text_bounds("note", "\u{1F600}", 2, 2, true).is_ok());
    assert!(validate_plain_text_bounds("note", "bad\x07bell", 1, 20, true).is_err());

    let stmt = format!("{}\n  ---  \nDetail body", "x".repeat(60));
    let (main_stmt, details) = split_math_statement(&stmt)?;
    assert_eq!(main_stmt.len(), 60);
    assert_eq!(details.as_deref(), Some("Detail body"));
    assert!(split_math_statement(&format!("{}\n---\na\n---\nb", "x".repeat(60))).is_err());

    let citations_raw = r#"[{"citation":"Smith (2024) On Graphs","locator":"10.1000/xyz.1"}]"#;
    assert_eq!(parse_citations_json(citations_raw)?.len(), 1);
    assert!(
        parse_citations_json(r#"[{"citation":"Smith (2024)","locator":"bad","extra":1}]"#).is_err()
    );
    assert!(parse_strict_json(r#"{"a":1,"a":2}"#, 16).is_err());
    assert!(parse_strict_json("[[[[1]]]]", 3).is_err());

    let sha = "a".repeat(40);
    assert!(validate_posted_github_url("url", "https://github.com/org/repo").is_ok());
    assert!(validate_posted_github_url("url", "https://github.com/org/..").is_err());
    assert!(
        validate_lean_source_url(
            "lean",
            &format!("https://github.com/o/r/blob/{sha}/Main.lean#L1-L5")
        )
        .is_ok()
    );
    assert!(
        validate_lean_source_url(
            "lean",
            &format!("https://github.com/o/r/blob/{sha}/%2e%2e/x")
        )
        .is_err()
    );
    assert!(
        validate_evidence_url("ev", "https://github.com/o/r/actions/runs/12345/job/67").is_ok()
    );
    assert!(validate_lean_theorem_name("Algebra.rank_two_case'").is_ok());
    assert!(validate_lean_theorem_name("123bad").is_err());
    assert!(validate_versioned_writeup("2601.12345v2").is_ok());
    assert!(validate_versioned_writeup("2601.12345").is_err());
    Ok(())
}

#[tokio::test]
async fn injects_bearer_token_and_redacts_in_debug_and_errors()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    let secret_raw = "exk_secret_do_not_leak_42";
    Mock::given(method("GET"))
        .and(path("/api/v1/me"))
        .and(header("authorization", format!("Bearer {secret_raw}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": "u1"})))
        .mount(&server)
        .await;

    let tmp = tempdir()?;
    let client = MarketClient::build(
        ApiBaseUrl::parse(&server.uri())?,
        Some(SecretString::new(secret_raw)),
        tmp.path().to_path_buf(),
    )?;
    assert!(!format!("{client:?}").contains(secret_raw));

    let resp = client
        .send_request(Method::GET, "/api/v1/me", &[], None, true)
        .await?;
    assert_eq!(resp.status, 200);
    assert_eq!(resp.body["id"], "u1");

    let unauth = MarketClient::build(
        ApiBaseUrl::parse(&server.uri())?,
        None,
        tmp.path().to_path_buf(),
    )?;
    let err = unauth
        .send_request(Method::GET, "/api/v1/me", &[], None, true)
        .await;
    assert!(matches!(err, Err(CoreError::AuthMissing(_))));
    Ok(())
}

#[tokio::test]
async fn refuses_cross_origin_and_mutating_redirects() -> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    let other = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/api/v1/cross"))
        .respond_with(
            ResponseTemplate::new(302).insert_header("location", format!("{}/steal", other.uri())),
        )
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/api/v1/mutate"))
        .respond_with(ResponseTemplate::new(308).insert_header("location", "/api/v1/mutate2"))
        .mount(&server)
        .await;

    let tmp = tempdir()?;
    let client = MarketClient::build(
        ApiBaseUrl::parse(&server.uri())?,
        Some(SecretString::new("exk_top_secret")),
        tmp.path().to_path_buf(),
    )?;

    let cross_err = client
        .send_request(Method::GET, "/api/v1/cross", &[], None, true)
        .await;
    assert!(matches!(cross_err, Err(CoreError::RefusedRedirect(_))));
    assert!(
        other
            .received_requests()
            .await
            .is_some_and(|r| r.is_empty())
    );

    let post_err = client
        .send_request(Method::POST, "/api/v1/mutate", &[], Some(&json!({})), true)
        .await;
    assert!(matches!(post_err, Err(CoreError::RefusedRedirect(_))));
    Ok(())
}

#[tokio::test]
async fn maps_removed_link_409_and_echo_mismatch_and_override_guard()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/math-problems/p1/papers"))
        .respond_with(ResponseTemplate::new(409).set_body_json(json!({"error": "removed"})))
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/api/v1/math-problems"))
        .respond_with(
            ResponseTemplate::new(201)
                .set_body_json(json!({"id": "p2", "changesIfResolved": "other"})),
        )
        .mount(&server)
        .await;

    let tmp = tempdir()?;
    let client = MarketClient::build(
        ApiBaseUrl::parse(&server.uri())?,
        Some(SecretString::new("exk_key")),
        tmp.path().to_path_buf(),
    )?;

    let link_err = client
        .post_problem_link("p1", "papers", &json!({"identifier": "10.1000/a"}))
        .await;
    assert!(matches!(link_err, Err(CoreError::RemovedProblemLink(_))));
    if let Err(e) = link_err {
        assert_eq!(e.resolve_exit_code(), 3);
    }

    let (resp, echoed) = client
        .post_math_problem(&json!({"changesIfResolved": "expected value"}))
        .await?;
    assert_eq!(resp.status, 201);
    assert!(!echoed);

    // Public write guard blocks after an automatic pass marker exists.
    let pass_dir = tmp.path().join(".exactory").join("automatic-passes");
    std::fs::create_dir_all(&pass_dir)?;
    std::fs::write(pass_dir.join("pass1.json"), b"{}")?;
    let blocked = client
        .send_request(
            Method::POST,
            "/api/v1/verifications",
            &[],
            Some(&json!({})),
            true,
        )
        .await;
    assert!(matches!(blocked, Err(CoreError::GateDenied(_))));
    Ok(())
}
