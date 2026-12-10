use std::error::Error;
use std::fs;

use assert_cmd::Command;
use exactory_core::problem::{init_problem_workspace, record_problem_statement};
use exactory_core::research::record_literature_search;
use serde_json::{Value, json};
use tempfile::tempdir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn make_exactory_cmd() -> Result<Command, Box<dyn Error>> {
    Ok(Command::cargo_bin("exactory")?)
}

#[test]
fn doctor_marks_default_provider_check_as_presence_only() -> Result<(), Box<dyn Error>> {
    let dir = tempdir()?;
    let output = make_exactory_cmd()?
        .current_dir(dir.path())
        .arg("doctor")
        .output()?;
    assert!(output.status.success());
    let report: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(report["model_providers"]["auth_checked"], json!(false));
    assert_eq!(
        report["model_providers"]["check_mode"],
        json!("presence_only")
    );
    Ok(())
}

#[tokio::test]
async fn doctor_check_auth_reports_non_secret_provider_diagnostics() -> Result<(), Box<dyn Error>> {
    let openai = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(
            ResponseTemplate::new(401)
                .set_body_string(r#"{"error":{"message":"Incorrect API key"}}"#),
        )
        .mount(&openai)
        .await;

    let anthropic = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": []})))
        .mount(&anthropic)
        .await;

    let dir = tempdir()?;
    let output = make_exactory_cmd()?
        .current_dir(dir.path())
        .env("OPENAI_API_KEY", "sk-test-secret-openai-value")
        .env("ANTHROPIC_API_KEY", "sk-ant-secret-anthropic-value")
        .env("EXACTORY_OPENAI_BASE_URL", openai.uri())
        .env("EXACTORY_ANTHROPIC_BASE_URL", anthropic.uri())
        .env("PATH", dir.path())
        .args(["doctor", "--check-auth"])
        .output()?;
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout)?;
    assert!(!stdout.contains("sk-test-secret-openai-value"));
    assert!(!stdout.contains("sk-ant-secret-anthropic-value"));
    let report: Value = serde_json::from_str(&stdout)?;
    assert_eq!(report["model_providers"]["auth_checked"], json!(true));
    assert_eq!(
        report["model_providers"]["check_mode"],
        json!("live_auth_probe")
    );
    assert_eq!(
        report["model_providers"]["auth_checks"]["openai"]["status"],
        json!("auth_error")
    );
    assert_eq!(
        report["model_providers"]["auth_checks"]["anthropic"]["status"],
        json!("ok")
    );
    assert_eq!(
        report["model_providers"]["auth_checks"]["codex_cli"]["status"],
        json!("unconfigured")
    );
    Ok(())
}

#[test]
fn research_example_and_multicall_aliases_work() -> Result<(), Box<dyn Error>> {
    let direct = make_exactory_cmd()?
        .args(["research", "example", "problem-statement"])
        .output()?;
    assert!(
        direct.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&direct.stderr)
    );
    let direct_json: Value = serde_json::from_slice(&direct.stdout)?;
    assert!(direct_json.is_object());

    let listed = make_exactory_cmd()?
        .args(["research", "example", "--list"])
        .output()?;
    assert!(listed.status.success());
    let listed_json: Value = serde_json::from_slice(&listed.stdout)?;
    let ops = listed_json["operations"]
        .as_array()
        .ok_or("expected operations array")?;
    assert!(ops.iter().any(|v| v.as_str() == Some("review-route")));
    assert!(ops.iter().any(|v| v.as_str() == Some("problem-value")));

    for args in [
        &["example", "review-route"][..],
        &["review-route", "--help"][..],
        &["review-probe", "--help"][..],
        &["review-strategy-packet", "--help"][..],
        &["review-state", "--help"][..],
        &["value-review", "--help"][..],
        &["problem-init", "--help"][..],
        &["problem-openness-export", "--help"][..],
        &["export", "--kind", "problem", "--help"][..],
        &["export", "--kind", "problem-openness", "--help"][..],
    ] {
        let out = make_exactory_cmd()?
            .env("EXACTORY_INVOKED_AS", "exactory-research")
            .args(args)
            .output()?;
        assert!(
            out.status.success(),
            "args {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    let ws = tempdir()?;
    let _ = init_problem_workspace(
        ws.path(),
        json!({
            "slug": "probe-live-test",
            "area": "math.NT",
            "field": "number theory",
            "authors": ["author-1"]
        }),
        0,
        "req-init",
    )?;
    let probe_live = make_exactory_cmd()?
        .args([
            "review",
            "--workspace",
            &ws.path().display().to_string(),
            "probe",
            "--live",
            "--request-id",
            "req-p1",
        ])
        .output()?;
    let probe_stderr = String::from_utf8_lossy(&probe_live.stderr);
    assert!(
        probe_stderr.contains("--route-id"),
        "expected --live alias to reach --route-id check, got: {probe_stderr}"
    );
    Ok(())
}

#[test]
fn openness_export_preview_renders_packet_without_assignment_or_cas_write()
-> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    let init = init_problem_workspace(
        ws.path(),
        json!({
            "slug": "preview-test",
            "area": "math.GR",
            "field": "group theory",
            "authors": ["author-1"]
        }),
        0,
        "req-init",
    )?;
    let rev = init["revision"].as_u64().ok_or("no rev")?;
    let stmt = record_problem_statement(
        ws.path(),
        json!({
            "id": "stmt-1",
            "title": "Sample Group Determinant Openness Preview Question",
            "area": "math.GR",
            "statement": "Does every finite-index normal subgroup sequence satisfy the sharp residual Fuglede-Kadison collapse property?",
            "resolution_criteria": "Prove collapse for every residual chain or construct a counterexample with strictly positive limit."
        }),
        rev,
        "req-stmt",
    )?;
    let rev2 = stmt["revision"].as_u64().ok_or("no rev2")?;
    let _ = record_literature_search(
        ws.path(),
        json!({
            "id": "s-1",
            "profile": "research",
            "purpose": "direct",
            "question": "Has collapse been settled?",
            "queries": ["Does every finite-index normal subgroup sequence satisfy the sharp residual Fuglede-Kadison collapse property?"],
            "responses": [],
            "captured_at": "2026-12-09T18:00:00Z",
            "found_work_ids": [],
            "verdict": "novel-confirmed",
            "cited_work_ids": [],
            "impact": "none",
            "gaps": [],
            "dispositions": {}
        }),
        rev2,
        "req-s1",
    )?;

    let spec_path = ws.path().join("openness-spec.json");
    fs::write(
        &spec_path,
        serde_json::to_string(&json!({
            "minimum": {
                "searches": [{
                    "formulation": "Does every finite-index normal subgroup sequence satisfy the sharp residual Fuglede-Kadison collapse property?",
                    "search_id": "s-1"
                }]
            }
        }))?,
    )?;
    let artifacts_dir = ws.path().join(".exactory").join("artifacts");
    let before_exists = artifacts_dir.exists();
    let dest_dir = ws.path().join("preview-out");

    let out = make_exactory_cmd()?
        .args([
            "problem",
            "--workspace",
            &ws.path().display().to_string(),
            "openness-export",
            "--spec",
            &spec_path.display().to_string(),
            "--destination",
            &dest_dir.display().to_string(),
            "--accept-gaps",
            "--preview",
        ])
        .output()?;
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(parsed["preview"], json!(true));
    assert!(parsed["packet"]["assignment_id"].is_null());
    assert!(parsed["packet_digest"].is_string());
    assert!(dest_dir.join("packet.json").is_file());
    assert!(dest_dir.join("forecast.json").is_file());
    assert_eq!(artifacts_dir.exists(), before_exists);

    let non_preview = make_exactory_cmd()?
        .args([
            "problem",
            "--workspace",
            &ws.path().display().to_string(),
            "openness-export",
            "--spec",
            &spec_path.display().to_string(),
            "--accept-gaps",
        ])
        .output()?;
    assert!(!non_preview.status.success());
    Ok(())
}
