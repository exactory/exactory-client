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

#[test]
fn exercises_stage2_research_lab_cohort_and_draft_package_cli()
-> Result<(), Box<dyn std::error::Error>> {
    let ws = tempdir()?;
    let root = ws.path();

    // 1. Initialize v2 research store and verify status, next, record-check, and cohort status.
    make_cli()?
        .current_dir(root)
        .args(["research", "init"])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"revision\": 0"));

    make_cli()?
        .current_dir(root)
        .args(["research", "status"])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"total_records\": 0"));

    make_cli()?
        .current_dir(root)
        .args(["research", "record-check"])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"ready\": true"));

    make_cli()?
        .current_dir(root)
        .args(["cohort", "status"])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"collections\""));

    // Gate before records reports ready=false with exit 1.
    make_cli()?
        .current_dir(root)
        .args(["research", "gate", "foundation"])
        .assert()
        .code(1)
        .stdout(predicate::str::contains("\"ready\": false"));

    // 2. Exploratory probe with sealed unread output.
    let probe_script = root.join("probe.sh");
    std::fs::write(&probe_script, "#!/bin/sh\necho probe-value\n")?;
    make_cli()?
        .current_dir(root)
        .args([
            "lab",
            "probe",
            "--id",
            "p-cli",
            "--question",
            "smoke probe",
            "--script",
            probe_script.to_str().ok_or("bad path")?,
            "--cycle-id",
            "cyc-1",
            "--program-path",
            "probe.sh",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("research/sources/sealed/"));

    // 3. Bind and run an admitted experiment.
    let exp_dir = root.join("experiment");
    std::fs::create_dir_all(&exp_dir)?;
    std::fs::write(
        exp_dir.join("eval.sh"),
        "#!/bin/sh\necho '{\"metric\": 0.875}'\n",
    )?;
    let bind_file = root.join("bind.json");
    std::fs::write(
        &bind_file,
        serde_json::to_vec(&json!({
            "admission_id": "adm-cli",
            "cycle_id": "cyc-1",
            "script": "eval.sh",
            "backend": "local",
            "timeout_seconds": 15.0,
            "seed": 11,
            "interpreter": "sh"
        }))?,
    )?;
    make_cli()?
        .current_dir(root)
        .args([
            "research",
            "bind-run",
            "--file",
            bind_file.to_str().ok_or("bad path")?,
            "--request-id",
            "cli-bind-1",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("binding_digest"));

    // --check must be refused on lab run.
    make_cli()?
        .current_dir(root)
        .args([
            "lab",
            "run",
            "eval.sh",
            "--admission",
            "adm-cli",
            "--timeout",
            "15",
            "--seed",
            "11",
            "--check",
        ])
        .assert()
        .code(1)
        .stderr(predicate::str::contains("check_unsupported"));

    make_cli()?
        .current_dir(root)
        .args([
            "lab",
            "run",
            "eval.sh",
            "--admission",
            "adm-cli",
            "--timeout",
            "15",
            "--seed",
            "11",
            "--request-id",
            "cli-run-1",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"ok\": true"))
        .stdout(predicate::str::contains("0.875"));

    // 4. Register bundle, select it, render output views, and build deterministic ZIP.
    let bundle_file = root.join("bundle.json");
    let digest = "a".repeat(64);
    std::fs::write(
        &bundle_file,
        serde_json::to_vec(&json!({
            "id": "b-cli",
            "digest": digest,
            "claims": [{"id": "c1", "statement": "verified metric 0.875"}],
            "claim_evidence": []
        }))?,
    )?;
    make_cli()?
        .current_dir(root)
        .args([
            "research",
            "bundle",
            "--file",
            bundle_file.to_str().ok_or("bad path")?,
            "--request-id",
            "cli-bundle-1",
        ])
        .assert()
        .success();

    let sel_file = root.join("select.json");
    std::fs::write(
        &sel_file,
        serde_json::to_vec(&json!({
            "id": "active",
            "bundle_id": "b-cli",
            "digest": digest
        }))?,
    )?;
    make_cli()?
        .current_dir(root)
        .args([
            "research",
            "select-bundle",
            "--file",
            sel_file.to_str().ok_or("bad path")?,
            "--request-id",
            "cli-sel-1",
        ])
        .assert()
        .success();

    make_cli()?
        .current_dir(root)
        .args(["research", "export"])
        .assert()
        .success()
        .stdout(predicate::str::contains("final/SUMMARY.md"));

    // Output-view write guard must now refuse writing into final/.
    make_cli()?
        .current_dir(root)
        .args(["gate-check", "--write", "final/SUMMARY.md"])
        .assert()
        .code(1)
        .stdout(predicate::str::contains("guard-output-views"));

    let out_zip = root.join("deposit.zip");
    // --check refused on draft package.
    make_cli()?
        .current_dir(root)
        .args([
            "draft",
            "package",
            "--output",
            out_zip.to_str().ok_or("bad path")?,
            "--check",
        ])
        .assert()
        .code(1)
        .stderr(predicate::str::contains("check_unsupported"));

    make_cli()?
        .current_dir(root)
        .args([
            "draft",
            "package",
            "--output",
            out_zip.to_str().ok_or("bad path")?,
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"mechanical_only\": true"));
    assert!(out_zip.is_file());

    // 5. colab-serve --once with empty directory writes RUNNER_ALIVE.
    let colab_dir = tempdir()?;
    make_cli()?
        .env("EXACTORY_LAB_COLAB_DIR", colab_dir.path())
        .args(["lab", "colab-serve", "--once"])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"claimed\": []"));
    assert!(colab_dir.path().join("RUNNER_ALIVE").is_file());
    Ok(())
}
