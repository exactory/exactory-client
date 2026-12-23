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
        .and(path("/api/v1/math-problems/preflight"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "protocol": "exactory-math-render-preflight-v1",
            "valid": true,
            "unsupported_fields": [],
            "errors": [],
            "renderer": {
                "tokenizer": "exactory-math-text-v1",
                "katex_version": "0.18.4",
                "options": {"throwOnError": false, "maxSize": 10, "trust": false}
            },
            "math_fields": [
                "statement",
                "statementDetails",
                "motivation",
                "currentState",
                "resolutionCriteria",
                "changesIfResolved"
            ],
            "fields": {
                "statement": {"present": true, "formulas": []},
                "statementDetails": {"present": false, "formulas": []},
                "motivation": {"present": true, "formulas": []},
                "currentState": {"present": true, "formulas": []},
                "resolutionCriteria": {"present": true, "formulas": []},
                "changesIfResolved": {"present": true, "formulas": []}
            }
        })))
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
    let receipt_path = ws.path().join("post-receipt.json");
    let mut post_cmd = make_cli()?;
    post_cmd
        .current_dir(ws.path())
        .env("EXACTORY_API_URL", server.uri())
        .env("EXACTORY_API_KEY", "exk_live")
        .args([
            "post-problem",
            "--receipt-file",
            receipt_path.to_str().ok_or("bad path")?,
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
        .stderr(predicate::str::contains("exactory--v0.94.2"));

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

#[test]
fn exercises_stage3_review_and_problem_cli_commands() -> Result<(), Box<dyn std::error::Error>> {
    let ws = tempdir()?;
    let root = ws.path();

    // Initialize open-problem workspace via `exactory problem init`.
    let init_file = root.join("problem_init.json");
    std::fs::write(
        &init_file,
        serde_json::to_vec(&json!({
            "slug": "cli-open-prob",
            "area": "math.CO",
            "field": "combinatorics",
            "authors": ["author-1"]
        }))?,
    )?;
    make_cli()?
        .current_dir(root)
        .args([
            "problem",
            "init",
            "--file",
            init_file.to_str().ok_or("bad path")?,
            "--request-id",
            "cli-pinit",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("cli-open-prob"));

    // Readiness starts at milestone "exploration" (exit 1 until post-ready).
    make_cli()?
        .current_dir(root)
        .args(["problem", "readiness"])
        .assert()
        .code(1)
        .stdout(predicate::str::contains("\"milestone\": \"exploration\""));

    // Configure review budget, register route, probe route, assess route state.
    make_cli()?
        .current_dir(root)
        .args([
            "review",
            "budget",
            "--max-calls",
            "5",
            "--reason",
            "cli smoke",
            "--request-id",
            "cli-bud",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"max_calls\": 5"));

    let route_file = root.join("route.json");
    std::fs::write(
        &route_file,
        serde_json::to_vec(&json!({
            "id": "rt-cli",
            "adapter": "openai_responses_v1",
            "model": "gpt-6-astra",
            "endpoint": "https://api.openai.com/v1/responses",
            "configuration": {}
        }))?,
    )?;
    make_cli()?
        .current_dir(root)
        .args([
            "review",
            "route",
            "--file",
            route_file.to_str().ok_or("bad path")?,
            "--request-id",
            "cli-rt",
        ])
        .assert()
        .success();

    let probe_file = root.join("probe.json");
    std::fs::write(
        &probe_file,
        serde_json::to_vec(&json!({
            "id": "pr-cli",
            "route_id": "rt-cli",
            "status": "completed",
            "allowed_control": "a1",
            "evidence_control": "e1",
            "observed_text": "a1 e1",
            "excluded_sources_checked": [
                "author_history",
                "prior_assessments",
                "startup_memory",
                "project_instructions",
                "hooks",
                "shared_cache",
                "tool_context",
                "fork_resume"
            ],
            "excluded_controls": [],
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": {
                "input_verified": true,
                "isolation_assurance_tier": "harness_constructed_http_wire",
                "details": {}
            }
        }))?,
    )?;
    make_cli()?
        .current_dir(root)
        .args([
            "review",
            "probe",
            "--file",
            probe_file.to_str().ok_or("bad path")?,
            "--request-id",
            "cli-pr",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"origin\": \"imported\""))
        .stdout(predicate::str::contains(
            "\"context_status\": \"unverified\"",
        ));

    // File-mode probe cannot verify a route; harness-observed execution seeds verified_for_route.
    let rev_before_live = exactory_core::store::ResearchStore::open(root, false)?
        .load_snapshot()?
        .revision;
    let live_probe_payload = json!({
        "id": "pr-cli-live",
        "route_id": "rt-cli",
        "status": "completed",
        "allowed_control": "a1",
        "evidence_control": "e1",
        "observed_text": "a1 e1",
        "excluded_sources_checked": [
            "author_history",
            "prior_assessments",
            "startup_memory",
            "project_instructions",
            "hooks",
            "shared_cache",
            "tool_context",
            "fork_resume"
        ],
        "excluded_controls": [],
        "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
        "context_evidence": {
            "input_verified": true,
            "isolation_assurance_tier": "harness_constructed_http_wire",
            "details": {}
        }
    });
    let live_probe = exactory_core::review::record_route_probe(
        root,
        live_probe_payload,
        rev_before_live,
        "cli-pr-live",
    )?;
    assert_eq!(
        live_probe
            .pointer("/result/context_status")
            .and_then(Value::as_str),
        Some("verified_for_route")
    );

    make_cli()?
        .current_dir(root)
        .args(["review", "route-assess", "--route-id", "rt-cli"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "\"identity_arm_masking\": \"not_established\"",
        ));

    // Create blind assignment and check series exit code (3 = handoff when unrun) and --check refusal.
    let asg_file = root.join("asg.json");
    std::fs::write(
        &asg_file,
        serde_json::to_vec(&json!({
            "id": "asg-cli",
            "route_id": "rt-cli",
            "dossier_id": "problem",
            "role": "bar",
            "reviewer_id": "rev-1",
            "author_id": "author-1",
            "context": {}
        }))?,
    )?;
    make_cli()?
        .current_dir(root)
        .args([
            "review",
            "assignment",
            "--file",
            asg_file.to_str().ok_or("bad path")?,
            "--request-id",
            "cli-asg",
        ])
        .assert()
        .success();

    make_cli()?
        .current_dir(root)
        .args(["review", "series", "--assignment-id", "asg-cli", "--check"])
        .assert()
        .code(1)
        .stderr(predicate::str::contains("check_unsupported"));

    make_cli()?
        .current_dir(root)
        .args(["review", "series", "--assignment-id", "asg-cli"])
        .assert()
        .code(3)
        .stdout(predicate::str::contains("\"state\": \"handoff\""));

    make_cli()?
        .current_dir(root)
        .args([
            "review",
            "strategy-packet",
            "--role",
            "bar",
            "--reviewer-id",
            "rev-1",
            "--check",
        ])
        .assert()
        .code(1)
        .stderr(predicate::str::contains("check_unsupported"));

    make_cli()?
        .current_dir(root)
        .args([
            "review",
            "strategy-packet",
            "--role",
            "bar",
            "--reviewer-id",
            "rev-1",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("exactory-problem-review-v8"));
    Ok(())
}

#[tokio::test]
async fn keeps_remote_problem_id_lookup_working_alongside_subcommands()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/math-problems/prob-987"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": "prob-987"})))
        .mount(&server)
        .await;
    make_cli()?
        .env("EXACTORY_API_URL", server.uri())
        .env("EXACTORY_API_KEY", "exk_live")
        .args(["problem", "prob-987"])
        .assert()
        .success()
        .stdout(predicate::str::contains("prob-987"));
    Ok(())
}

#[test]
fn exercises_stage4_math_and_math_search_cli() -> Result<(), Box<dyn std::error::Error>> {
    let ws = tempdir()?;
    let root = ws.path();

    // Native `exactory math init`, `status`, `task`, and `--check` refusal.
    make_cli()?
        .current_dir(root)
        .args(["math", "init", "toy-claim", "--check"])
        .assert()
        .code(1)
        .stderr(predicate::str::contains("check_unsupported"));

    make_cli()?
        .current_dir(root)
        .args(["math", "init", "toy-claim"])
        .assert()
        .success()
        .stdout(predicate::str::contains("toy-claim"));

    make_cli()?
        .current_dir(root)
        .args(["math", "status", "toy-claim"])
        .assert()
        .success()
        .stdout(predicate::str::contains("stage 2"));

    make_cli()?
        .current_dir(root)
        .args(["math", "task", "add", "toy-claim", "check base case"])
        .assert()
        .success()
        .stdout(predicate::str::contains("check base case"));

    // Managed `exactory math search init`, `status`, `next`, `--check` on pause vs propose, `render`.
    let managed = tempdir()?;
    let mroot = managed.path();
    let contract_file = mroot.join("contract.json");
    std::fs::write(
        &contract_file,
        serde_json::to_vec(&json!({
            "schema_version": 1,
            "original_claim": {
                "statement": "Every graph in family F satisfies inequality I.",
                "quantifiers": ["forall G in F"],
                "assumption_ids": ["A1"],
                "proof_policy": "reviewed",
                "scope": {"kind": "named", "name": "family-F"}
            },
            "assumption_ids": ["A1"],
            "root_obligation": "obligation-000001",
            "root_attack_slug": "root-run",
            "requested_outcome": "proof",
            "proof_policy": "reviewed",
            "required_deliverables": ["proof.tex"],
            "resource_policy": {"max_total_moves": 24, "max_total_runs": 24, "max_workers": 1}
        }))?,
    )?;
    make_cli()?
        .current_dir(mroot)
        .args([
            "math",
            "search",
            "init",
            "--spec",
            contract_file.to_str().ok_or("bad path")?,
            "--expected-revision",
            "0",
            "--request-id",
            "s-init",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("objective-000001"));

    // Protected path gate in `exactory gate-check` must refuse writing `.search/tree.json`.
    make_cli()?
        .current_dir(mroot)
        .args(["gate-check", "--write", "attack/.search/tree.json"])
        .assert()
        .code(1)
        .stdout(predicate::str::contains("\"deny\""));

    make_cli()?
        .current_dir(mroot)
        .args(["math", "search", "status"])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"proof_status\": \"open\""));

    make_cli()?
        .current_dir(mroot)
        .args(["math", "search", "next"])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"action\": \"replan\""));

    // Allowed dry-run `--check` on `pause`.
    let pause_file = mroot.join("pause.json");
    std::fs::write(&pause_file, r#"{"reason":"check pause"}"#)?;
    make_cli()?
        .current_dir(mroot)
        .args([
            "math",
            "search",
            "pause",
            "--spec",
            pause_file.to_str().ok_or("bad path")?,
            "--expected-revision",
            "1",
            "--request-id",
            "s-pause-chk",
            "--check",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"recorded\": false"));

    make_cli()?
        .current_dir(mroot)
        .args([
            "math",
            "search",
            "render",
            "--expected-revision",
            "1",
            "--request-id",
            "s-render",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("SEARCH_TREE.md"));
    assert!(mroot.join("attack/SEARCH_TREE.md").is_file());
    Ok(())
}
