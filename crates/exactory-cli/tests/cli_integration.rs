use assert_cmd::Command;
use predicates::prelude::*;
use serde_json::{Value, json};
use tempfile::tempdir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn make_cli() -> Result<Command, Box<dyn std::error::Error>> {
    Ok(Command::cargo_bin("exactory")?)
}

#[test]
fn rejects_invalid_exactory_api_url_before_whoami_with_exit_2()
-> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = make_cli()?;
    cmd.env("EXACTORY_API_URL", "ftp://bad.example")
        .arg("whoami")
        .assert()
        .code(2);
    Ok(())
}

#[tokio::test]
async fn completes_login_whoami_logout_without_leaking_key()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    let xdg = tempdir()?;
    let secret = "exk_cli_e2e_secret_777";

    Mock::given(method("POST"))
        .and(path("/api/v1/email-codes"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"sent": true})))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/api-keys"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"apiKey": secret})))
        .mount(&server)
        .await;

    // Step 1: request email code
    let mut c1 = make_cli()?;
    c1.env("EXACTORY_API_URL", server.uri())
        .env("XDG_CONFIG_HOME", xdg.path())
        .env_remove("EXACTORY_API_KEY")
        .args(["login", "--email", "user@example.org"])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"code_sent\""));

    // Step 2: exchange code -> saves credentials.json, never prints secret
    let mut c2 = make_cli()?;
    c2.env("EXACTORY_API_URL", server.uri())
        .env("XDG_CONFIG_HOME", xdg.path())
        .env_remove("EXACTORY_API_KEY")
        .args([
            "login",
            "--email",
            "user@example.org",
            "--code",
            "123456",
            "--label",
            "cli-test",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("saved_to"))
        .stdout(predicate::str::contains(secret).not())
        .stderr(predicate::str::contains(secret).not());

    // whoami reports file source without secret
    let mut c3 = make_cli()?;
    c3.env("EXACTORY_API_URL", server.uri())
        .env("XDG_CONFIG_HOME", xdg.path())
        .env_remove("EXACTORY_API_KEY")
        .arg("whoami")
        .assert()
        .success()
        .stdout(predicate::str::contains("\"file\""))
        .stdout(predicate::str::contains(secret).not());

    // logout deletes file
    let mut c4 = make_cli()?;
    c4.env("EXACTORY_API_URL", server.uri())
        .env("XDG_CONFIG_HOME", xdg.path())
        .env_remove("EXACTORY_API_KEY")
        .arg("logout")
        .assert()
        .success()
        .stdout(predicate::str::contains("credentials.json"));
    Ok(())
}

#[tokio::test]
async fn exercises_market_exit_codes_3_and_4_and_local_commands()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    let ws = tempdir()?;

    Mock::given(method("POST"))
        .and(path("/api/v1/math-problems/p1/papers"))
        .respond_with(ResponseTemplate::new(409).set_body_json(json!({"error": "removed"})))
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/api/v1/math-problems"))
        .respond_with(
            ResponseTemplate::new(201)
                .set_body_json(json!({"id": "p2", "changesIfResolved": "stale"})),
        )
        .mount(&server)
        .await;

    // Exit code 3 on HTTP 409 link-problem-paper
    let mut link_cmd = make_cli()?;
    link_cmd
        .current_dir(ws.path())
        .env("EXACTORY_API_URL", server.uri())
        .env("EXACTORY_API_KEY", "exk_live")
        .args(["link-problem-paper", "p1", "--identifier", "10.1000/abc"])
        .assert()
        .code(3);

    // Exit code 4 on changesIfResolved mismatch
    let citations_path = ws.path().join("citations.json");
    std::fs::write(
        &citations_path,
        r#"[{"citation":"Smith (2024) Main Reference","locator":"10.1000/abc"}]"#,
    )?;
    let mut post_cmd = make_cli()?;
    post_cmd
        .current_dir(ws.path())
        .env("EXACTORY_API_URL", server.uri())
        .env("EXACTORY_API_KEY", "exk_live")
        .args([
            "post-problem",
            "--title",
            "Open Question on Graph Thresholds",
            "--area",
            "math.CO",
            "--statement",
            &"S".repeat(60),
            "--motivation",
            &"M".repeat(110),
            "--current-state",
            &"C".repeat(110),
            "--resolution-criteria",
            &"R".repeat(60),
            "--changes-if-resolved",
            &"W".repeat(110),
            "--citations-file",
            citations_path.to_str().ok_or("bad path")?,
        ])
        .assert()
        .code(4)
        .stdout(predicate::str::contains("\"id\": \"p2\""));

    // skills list prints all 17 embedded skills
    let mut sk_cmd = make_cli()?;
    let sk_out = sk_cmd.args(["skills", "list", "--json"]).output()?;
    assert!(sk_out.status.success());
    let sk_val: Value = serde_json::from_slice(&sk_out.stdout)?;
    assert_eq!(sk_val.as_array().map(Vec::len), Some(17));

    // cohort freeze offline
    let mut coh_cmd = make_cli()?;
    coh_cmd
        .args([
            "cohort",
            "freeze",
            "--published",
            "2026-03-15",
            "--corpus",
            "arxiv",
            "--category",
            "cs.LG",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"windowStart\": \"2025-09-01\""))
        .stdout(predicate::str::contains("\"windowEnd\": \"2026-02-28\""));

    // derive check valid + invalid exit 1
    let steps_path = ws.path().join("steps.json");
    std::fs::write(
        &steps_path,
        r#"[{"label":"ok","from":"x+x","to":"2*x","vars":{"x":[1,5]}}]"#,
    )?;
    let mut drv_cmd = make_cli()?;
    drv_cmd
        .current_dir(ws.path())
        .args([
            "derive",
            "check",
            "--steps-file",
            steps_path.to_str().ok_or("bad path")?,
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"consistent\": 1"));

    // lab init + state + decide + gate-check
    let study_dir = ws.path().join("study1");
    let mut lab_init = make_cli()?;
    lab_init
        .args([
            "lab",
            "init",
            "--dir",
            study_dir.to_str().ok_or("bad path")?,
            "--slug",
            "demo",
        ])
        .assert()
        .success();

    let mut gate_deny = make_cli()?;
    gate_deny
        .current_dir(&study_dir)
        .args(["gate-check", "--command", "rm -rf /tmp/x"])
        .assert()
        .code(1)
        .stdout(predicate::str::contains("\"deny\""));

    let mut doctor = make_cli()?;
    doctor
        .current_dir(&study_dir)
        .arg("doctor")
        .assert()
        .success()
        .stdout(predicate::str::contains("constitution_sha256"));
    Ok(())
}

#[tokio::test]
async fn runs_standalone_ask_against_mock_openai_endpoint() -> Result<(), Box<dyn std::error::Error>>
{
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "resp_ask",
            "status": "completed",
            "output": [{
                "type": "message",
                "content": [{"type": "output_text", "text": "Standalone Rust CLI works."}]
            }],
            "usage": {"input_tokens": 5, "output_tokens": 4}
        })))
        .mount(&server)
        .await;

    let ws = tempdir()?;
    let mut ask = make_cli()?;
    ask.current_dir(ws.path())
        .env("OPENAI_API_KEY", "sk_mock_only")
        .env("EXACTORY_OPENAI_BASE_URL", server.uri())
        .args(["ask", "--provider", "openai", "Say hello"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Standalone Rust CLI works."));
    Ok(())
}

#[tokio::test]
async fn exercises_submit_verify_reconcile_draft_init_and_full_embedded_skill()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    let ws = tempdir()?;

    Mock::given(method("POST"))
        .and(path("/api/v1/verifications"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id": "ver_1"})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/tasks/10.48550/arxiv.2301.00001"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "verificationId": "ver_1",
            "viewerVerdictId": null
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/verifications/ver_1/verdicts"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id": "vrd_1"})))
        .mount(&server)
        .await;

    let mut sub = make_cli()?;
    sub.current_dir(ws.path())
        .env("EXACTORY_API_URL", server.uri())
        .env("EXACTORY_API_KEY", "exk_live")
        .args(["submit", "--arxiv-id", "2301.00001"])
        .assert()
        .success()
        .stdout(predicate::str::contains("ver_1"));

    let verdict_file = ws.path().join("verdict.json");
    std::fs::write(
        &verdict_file,
        r#"{"stance":"sound","prediction":{"percentile":72}}"#,
    )?;
    let mut ver = make_cli()?;
    ver.current_dir(ws.path())
        .env("EXACTORY_API_URL", server.uri())
        .env("EXACTORY_API_KEY", "exk_live")
        .args([
            "verify",
            "2301.00001v3",
            "--file",
            verdict_file.to_str().ok_or("bad path")?,
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("vrd_1"));

    let mut rec = make_cli()?;
    rec.current_dir(ws.path())
        .args(["reconcile", "intent-legacy-1"])
        .assert()
        .code(1)
        .stderr(predicate::str::contains("0.93.x"));

    let draft_dir = ws.path().join("paper-draft");
    let mut di = make_cli()?;
    di.args([
        "draft",
        "init",
        "--dir",
        draft_dir.to_str().ok_or("bad path")?,
        "--title",
        "Rust Draft Test",
        "--category",
        "cs.PL",
    ])
    .assert()
    .success()
    .stdout(predicate::str::contains("Created the draft workspace"));

    // Verify full embedded skill (> 24,000 bytes, no inline cap truncation).
    let mut show = make_cli()?;
    let show_out = show.args(["skills", "show", "verify"]).output()?;
    assert!(show_out.status.success());
    assert!(show_out.stdout.len() > 24_000);

    let mut sha = make_cli()?;
    let sha_out = sha
        .args(["skills", "constitution", "--sha256-only"])
        .output()?;
    assert!(sha_out.status.success());
    assert_eq!(String::from_utf8(sha_out.stdout)?.trim().len(), 64);
    Ok(())
}
