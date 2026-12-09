use exactory_core::config::ApiBaseUrl;
use exactory_core::draft::{
    DepositOptions, ZenodoEnvironment, attach_problem_deposit, build_deposit_metadata,
    deposit_draft, init_draft_workspace, is_inside_zenodo_api,
};
use exactory_core::fs_atomic::compute_file_hashes;
use exactory_core::market::MarketClient;
use exactory_core::secret::SecretString;
use serde_json::json;
use tempfile::tempdir;
use url::Url;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[test]
fn guards_zenodo_origin_and_builds_authorship_metadata() -> Result<(), Box<dyn std::error::Error>> {
    let base = Url::parse("https://zenodo.org/api")?;
    assert!(is_inside_zenodo_api(
        &base,
        &Url::parse("https://zenodo.org/api/deposit/depositions")?
    ));
    assert!(!is_inside_zenodo_api(
        &base,
        &Url::parse("https://zenodo.org/other")?
    ));
    assert!(!is_inside_zenodo_api(
        &base,
        &Url::parse("https://evil.example/api/deposit")?
    ));

    let meta_ai = build_deposit_metadata(
        "A <Test> Title",
        "First paragraph.\n\nSecond paragraph.",
        &["Shiroshita, Ryosuke".into()],
        true,
        Some((
            "123e4567-e89b-12d3-a456-426614174000",
            "https://www.exactory.ai",
        )),
    );
    assert_eq!(meta_ai["keywords"], json!(["Written by exactory.ai"]));
    assert!(
        meta_ai["description"]
            .as_str()
            .is_some_and(|d| d.contains("written by exactory.ai"))
    );
    assert_eq!(
        meta_ai["related_identifiers"][0]["identifier"],
        "https://www.exactory.ai/math/123e4567-e89b-12d3-a456-426614174000"
    );

    let meta_assisted = build_deposit_metadata("T", "Abs", &["Doe, Jane".into()], false, None);
    assert!(meta_assisted.get("keywords").is_none());
    Ok(())
}

#[tokio::test]
async fn deposits_publishes_and_attaches_problem_via_wiremock()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    let ws = tempdir()?;
    init_draft_workspace(ws.path(), "My Paper", "math.CO", "arxiv")?;
    let pdf_path = ws.path().join("draft/paper.pdf");
    std::fs::write(&pdf_path, b"%PDF-1.4\nfake content\n")?;
    let hashes = compute_file_hashes(&pdf_path)?;
    let abs_path = ws.path().join("draft/abstract.txt");
    std::fs::write(&abs_path, "A concise abstract.")?;

    let problem_id = "123e4567-e89b-12d3-a456-426614174000";
    let zenodo_api = format!("{}/api", server.uri());

    // Production publish without --confirm-publish must fail before any network call.
    let unconfirmed = deposit_draft(
        &DepositOptions {
            workspace: ws.path().to_path_buf(),
            environment: ZenodoEnvironment::Production,
            zenodo_api_url_override: Some(zenodo_api.clone()),
            should_publish: true,
            is_new_version: false,
            is_publish_confirmed: false,
            pdf_path: Some(pdf_path.clone()),
            abstract_file: abs_path.clone(),
            sources_path: None,
            creators: vec!["Shiroshita, Ryosuke".into()],
            math_problem_id: None,
            api_base_url: server.uri(),
        },
        &SecretString::new("z_secret"),
        None,
    )
    .await;
    assert!(unconfirmed.is_err());

    Mock::given(method("GET"))
        .and(path(format!("/api/v1/math-problems/{problem_id}")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"id": problem_id, "removed": false})),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/deposit/depositions"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "id": 4242,
            "links": {
                "bucket": format!("{zenodo_api}/files/b1"),
                "html": format!("{}/deposit/4242", server.uri())
            }
        })))
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path("/api/files/b1/paper.pdf"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "checksum": format!("md5:{}", hashes.md5_hex)
        })))
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path("/api/deposit/depositions/4242"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": 4242})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/records/4242/draft"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"files": {"enabled": true}})))
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path("/api/records/4242/draft"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"files": {"default_preview": "paper.pdf"}})),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/deposit/depositions/4242/actions/publish"))
        .respond_with(ResponseTemplate::new(202).set_body_json(json!({
            "id": 4242,
            "submitted": true,
            "doi": "10.5281/zenodo.4242",
            "conceptdoi": "10.5281/zenodo.4241",
            "links": {"record_html": "https://zenodo.org/records/4242"}
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("/api/v1/math-problems/{problem_id}/papers")))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"linked": true})))
        .mount(&server)
        .await;

    let market = MarketClient::build(
        ApiBaseUrl::parse(&server.uri())?,
        Some(SecretString::new("exk_token")),
        ws.path().to_path_buf(),
    )?;

    let outcome = deposit_draft(
        &DepositOptions {
            workspace: ws.path().to_path_buf(),
            environment: ZenodoEnvironment::Production,
            zenodo_api_url_override: Some(zenodo_api),
            should_publish: true,
            is_new_version: false,
            is_publish_confirmed: true,
            pdf_path: Some(pdf_path),
            abstract_file: abs_path,
            sources_path: None,
            creators: vec!["Shiroshita, Ryosuke".into()],
            math_problem_id: Some(problem_id.into()),
            api_base_url: server.uri(),
        },
        &SecretString::new("z_secret"),
        Some(&market),
    )
    .await?;
    assert_eq!(outcome.json["doi"], "10.5281/zenodo.4242");
    assert!(ws.path().join(".exactory/deposit.json").is_file());
    assert!(ws.path().join(".exactory/problem-deposit.json").is_file());

    // Already attached -> attach_problem_deposit returns None without error.
    let reattach = attach_problem_deposit(ws.path(), &server.uri(), None, &market).await?;
    assert!(reattach.is_none());
    Ok(())
}
