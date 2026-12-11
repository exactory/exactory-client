use std::error::Error;
use std::path::PathBuf;

use assert_cmd::cargo::cargo_bin_cmd;
use exactory_core::math_preflight::{MATH_PREFLIGHT_PROTOCOL, build_expected_math_renderer};
use exactory_core::review::REVIEW_ADAPTERS;
use serde_json::{Value, json};
use tempfile::TempDir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

type TestResult = Result<(), Box<dyn Error>>;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .to_path_buf()
}

#[test]
fn research_query_list_providers_and_check_mode_for_arxiv() -> TestResult {
    let out = cargo_bin_cmd!("exactory")
        .args(["research", "query", "--list-providers"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let providers: Value = serde_json::from_slice(&out)?;
    let arr = providers.as_array().ok_or("expected JSON array")?;
    for enabled in ["arxiv", "crossref", "hexagon", "openalex"] {
        assert!(
            arr.iter()
                .any(|p| p["source_id"] == json!(enabled) && p["allows_live_query"] == json!(true)),
            "expected {enabled} enabled in {arr:?}"
        );
    }

    let ws = TempDir::new()?;
    let check_out = cargo_bin_cmd!("exactory")
        .args([
            "research",
            "--workspace",
            ws.path().to_str().ok_or("utf8 path")?,
            "query",
            "--provider",
            "arxiv",
            "--query",
            "pd-tiling",
            "--limit",
            "5",
            "--check",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let parsed: Value = serde_json::from_slice(&check_out)?;
    assert_eq!(parsed["valid"], json!(true));
    assert_eq!(parsed["check_only"], json!(true));
    assert_eq!(parsed["endpoint"], json!("atom"));
    assert!(!ws.path().join(".exactory/store-v2.json").exists());
    Ok(())
}

#[test]
fn problem_openness_file_check_openness_export_preview_and_citation_metadata_cli() -> TestResult {
    let ws = TempDir::new()?;
    let ws_str = ws.path().to_str().ok_or("utf8 path")?;
    let init_file = ws.path().join("init.json");
    std::fs::write(
        &init_file,
        serde_json::to_vec(&json!({
            "slug": "cli-alpha11",
            "area": "math.CO",
            "field": "Combinatorics",
            "authors": ["Tester"]
        }))?,
    )?;
    cargo_bin_cmd!("exactory")
        .args([
            "problem",
            "--workspace",
            ws_str,
            "init",
            "--file",
            init_file.to_str().ok_or("utf8")?,
            "--request-id",
            "req-init",
        ])
        .assert()
        .success();

    let stmt_file = ws.path().join("stmt.json");
    std::fs::write(
        &stmt_file,
        serde_json::to_vec(&json!({
            "id": "statement-1",
            "title": "Sample linear bound question",
            "area": "math.CO",
            "statement": "Does $f(n) \\le n$ hold for all positive integers $n \\ge 1$ under the stated hypothesis?",
            "resolution_criteria": "Provide either a complete proof for all positive integers n >= 1 or an explicit finite counterexample."
        }))?,
    )?;
    cargo_bin_cmd!("exactory")
        .args([
            "problem",
            "--workspace",
            ws_str,
            "statement",
            "--file",
            stmt_file.to_str().ok_or("utf8")?,
            "--request-id",
            "req-stmt",
        ])
        .assert()
        .success();

    let preview_out = cargo_bin_cmd!("exactory")
        .args([
            "problem",
            "--workspace",
            ws_str,
            "openness-export",
            "--preview",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let preview: Value = serde_json::from_slice(&preview_out)?;
    assert_eq!(preview["preview"], json!(true));
    assert_eq!(
        preview["packet"]["scientific_context"]["openness_minimum"]["schema_version"],
        json!(3)
    );

    let openness_file = ws.path().join("openness.json");
    std::fs::write(
        &openness_file,
        serde_json::to_vec(&json!({"assignment_id": "missing-assignment"}))?,
    )?;
    let openness_err = String::from_utf8(
        cargo_bin_cmd!("exactory")
            .args([
                "problem",
                "--workspace",
                ws_str,
                "openness",
                "--file",
                openness_file.to_str().ok_or("utf8")?,
                "--check",
            ])
            .assert()
            .failure()
            .get_output()
            .stderr
            .clone(),
    )?;
    assert!(
        !openness_err.contains("unexpected argument"),
        "expected --file and --check to be accepted on problem openness, got: {openness_err}"
    );

    let title = "Clean Title";
    let text_file = ws.path().join("src.txt");
    std::fs::write(&text_file, title)?;
    let imp_out = cargo_bin_cmd!("exactory")
        .args([
            "research",
            "--workspace",
            ws_str,
            "import-fulltext",
            "--identifier",
            "crossref:10.1000/test",
            "--file",
            text_file.to_str().ok_or("utf8")?,
            "--saved-by",
            "tester",
            "--obtained-from",
            "https://example.org/src.txt",
            "--obtained-at",
            "2026-12-11T00:00:00Z",
            "--statement",
            "Saved text.",
            "--request-id",
            "req-imp",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let imp_json: Value = serde_json::from_slice(&imp_out)?;
    let cm_file = ws.path().join("cm.json");
    std::fs::write(
        &cm_file,
        serde_json::to_vec(&json!({
            "id": "cm-1",
            "work_id": "crossref:10.1000/test",
            "title": title,
            "authors": ["Ada Lovelace"],
            "source_id": imp_json["result"]["id"],
            "title_byte_start": 0,
            "title_byte_end": title.len()
        }))?,
    )?;
    let cm_out = cargo_bin_cmd!("exactory")
        .args([
            "problem",
            "--workspace",
            ws_str,
            "citation-metadata",
            "--file",
            cm_file.to_str().ok_or("utf8")?,
            "--check",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let cm_json: Value = serde_json::from_slice(&cm_out)?;
    assert_eq!(cm_json["valid"], json!(true));
    assert_eq!(cm_json["check_only"], json!(true));
    Ok(())
}

#[tokio::test]
async fn post_problem_rejects_non_arxiv_zenodo_paper_and_supports_preflight_only() -> TestResult {
    let dir = TempDir::new()?;
    let citations = dir.path().join("citations.json");
    std::fs::write(
        &citations,
        serde_json::to_vec(&json!([{
            "citation": "Ada Lovelace, Sample Paper on Admissible Sequences (2024).",
            "locator": "arXiv:2401.12345v1"
        }]))?,
    )?;
    let receipt = dir.path().join("receipt.json");

    let bad_err = String::from_utf8(
        cargo_bin_cmd!("exactory")
            .env("EXACTORY_API_KEY", "test-key")
            .env("EXACTORY_API_URL", "http://127.0.0.1:9")
            .args([
                "post-problem",
                "--title",
                "Sample Problem Title",
                "--area",
                "math.CO",
                "--statement",
                "Does the uniform bound $f(n) \\le n$ hold for every positive integer $n \\ge 1$ across all admissible inputs?",
                "--motivation",
                "This problem establishes the sharp linear constant for the admissible sequence family discussed in the literature.",
                "--current-state",
                "Only quadratic upper bounds are currently published; the linear bound has been verified for small $n$.",
                "--resolution-criteria",
                "Provide either a complete proof for all $n \\ge 1$ or an explicit finite counterexample violating $f(n) \\le n$.",
                "--changes-if-resolved",
                "Resolving this question determines the sharp asymptotic growth rate of the extremal sequence invariant.",
                "--citations-file",
                citations.to_str().ok_or("utf8")?,
                "--paper",
                "10.2307/2042814",
                "--receipt-file",
                receipt.to_str().ok_or("utf8")?,
            ])
            .assert()
            .failure()
            .get_output()
            .stderr
            .clone(),
    )?;
    assert!(
        bad_err.contains("arxiv") && bad_err.contains("zenodo"),
        "expected arxiv/zenodo guidance on --paper rejection, got: {bad_err}"
    );
    assert!(!receipt.exists());

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/math-problems/preflight"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "protocol": MATH_PREFLIGHT_PROTOCOL,
            "valid": true,
            "errors": [],
            "unsupported_fields": [],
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
                "statement": {"present": true, "formulas": []},
                "statementDetails": {"present": false, "formulas": []},
                "motivation": {"present": true, "formulas": []},
                "currentState": {"present": true, "formulas": []},
                "resolutionCriteria": {"present": true, "formulas": []},
                "changesIfResolved": {"present": true, "formulas": []}
            }
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/math-problems"))
        .respond_with(ResponseTemplate::new(201))
        .expect(0)
        .mount(&server)
        .await;

    let preflight_out = cargo_bin_cmd!("exactory")
        .env("EXACTORY_API_KEY", "test-key")
        .env("EXACTORY_API_URL", server.uri())
        .args([
            "post-problem",
            "--title",
            "Sample Problem Title",
            "--area",
            "math.CO",
            "--statement",
            "Does the uniform linear bound hold for every positive integer across all admissible inputs of the sequence family?",
            "--motivation",
            "This problem establishes the sharp linear constant for the admissible sequence family discussed in the literature.",
            "--current-state",
            "Only quadratic upper bounds are currently published; the linear bound has been verified for small lengths.",
            "--resolution-criteria",
            "Provide either a complete proof for all lengths or an explicit finite counterexample violating the bound.",
            "--changes-if-resolved",
            "Resolving this question determines the sharp asymptotic growth rate of the extremal sequence invariant.",
            "--citations-file",
            citations.to_str().ok_or("utf8")?,
            "--paper",
            "2401.12345v1",
            "--paper",
            "10.5281/zenodo.123456",
            "--receipt-file",
            receipt.to_str().ok_or("utf8")?,
            "--preflight-only",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let parsed: Value = serde_json::from_slice(&preflight_out)?;
    assert_eq!(parsed["preflight_only"], json!(true));
    assert!(!receipt.exists());
    Ok(())
}

#[test]
fn help_texts_math_search_help_example_alias_and_antigravity_readme_stay_synced() -> TestResult {
    let openness_help = String::from_utf8(
        cargo_bin_cmd!("exactory")
            .args(["problem", "openness-export", "--help"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )?;
    assert!(
        openness_help.contains("openness-minimum-v3"),
        "{openness_help}"
    );

    let readiness_help = String::from_utf8(
        cargo_bin_cmd!("exactory")
            .args(["problem", "readiness", "--help"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )?;
    assert!(
        readiness_help.contains('0') && readiness_help.contains('1'),
        "{readiness_help}"
    );

    let search_help = String::from_utf8(
        cargo_bin_cmd!("exactory")
            .args(["math", "search", "help", "propose"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )?;
    assert!(search_help.contains("slug"), "{search_help}");
    assert!(search_help.contains("--check"), "{search_help}");

    let a = cargo_bin_cmd!("exactory")
        .args(["research", "example", "problem-forming"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let b = cargo_bin_cmd!("exactory")
        .args(["research", "example", "forming"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    assert_eq!(a, b);

    let ag_readme = std::fs::read_to_string(repo_root().join("antigravity/README.md"))?;
    for adapter in REVIEW_ADAPTERS {
        assert!(
            ag_readme.contains(adapter),
            "antigravity/README.md missing adapter '{adapter}'"
        );
    }
    for flag in [
        "--saved-by",
        "--obtained-from",
        "--obtained-at",
        "--statement",
    ] {
        assert!(
            ag_readme.contains(flag),
            "antigravity/README.md missing import-fulltext flag '{flag}'"
        );
    }
    Ok(())
}
