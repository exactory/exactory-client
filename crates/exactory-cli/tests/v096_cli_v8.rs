use std::error::Error;
use std::fs;
use std::path::Path;

use assert_cmd::Command;
use serde_json::{Value, json};
use tempfile::tempdir;

type TestResult = Result<(), Box<dyn Error>>;

const REQUIRED_PROJECTION_TOP_KEYS: &[&str] = &[
    "schema_version",
    "review_protocol",
    "workspace_slug",
    "source_revision",
    "subject",
    "digests",
    "admission_standing",
    "openness_standing",
    "correction_standing",
    "formulation_judgment",
    "unresolved_objections",
    "review_independence",
    "publication",
    "terminal_report",
];

fn write_json(path: &Path, val: &Value) -> TestResult {
    fs::write(path, serde_json::to_string_pretty(val)?)?;
    Ok(())
}

#[test]
fn cli_v8_lineage_claim_correction_admission_and_iacr_guard() -> TestResult {
    let dir = tempdir()?;
    let ws = dir.path();
    let payload_dir = tempdir()?;

    let init_file = payload_dir.path().join("init.json");
    write_json(
        &init_file,
        &json!({
            "slug": "cli-v8-ws",
            "area": "math.CO",
            "field": "Sharp extremal constants",
            "authors": ["synthetic-author"]
        }),
    )?;
    Command::cargo_bin("exactory")?
        .args(["problem", "init", "--dir"])
        .arg(ws)
        .args(["--file"])
        .arg(&init_file)
        .args(["--expected-revision", "0", "--request-id", "init"])
        .assert()
        .success();

    // Lineage --check then record.
    let lin_file = payload_dir.path().join("lin.json");
    write_json(
        &lin_file,
        &json!({
            "id": "lin-1",
            "origin_standing": "established_ground",
            "current_standing": "established_ground",
            "origin_order": "motivation_precedes_formulation",
            "parents": [],
            "transition_kind": "initial",
            "self_generated_ancestry": true
        }),
    )?;
    Command::cargo_bin("exactory")?
        .args(["problem", "--workspace"])
        .arg(ws)
        .args(["lineage", "--file"])
        .arg(&lin_file)
        .arg("--check")
        .assert()
        .success();
    Command::cargo_bin("exactory")?
        .args(["problem", "--workspace"])
        .arg(ws)
        .args(["lineage", "--file"])
        .arg(&lin_file)
        .args(["--expected-revision", "1", "--request-id", "lin-1"])
        .assert()
        .success();

    // Read-only admission via both --workspace and --dir matches frozen schema exactly.
    let store_before = fs::read(ws.join(".exactory/store-v2.json"))?;
    let out_ws = Command::cargo_bin("exactory")?
        .args(["problem", "admission", "--workspace"])
        .arg(ws)
        .output()?;
    assert!(
        out_ws.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out_ws.stderr)
    );
    let proj: Value = serde_json::from_slice(&out_ws.stdout)?;
    assert_eq!(
        proj["schema_version"],
        json!("exactory-problem-admission-projection-v1")
    );
    assert_eq!(proj["review_protocol"], json!("exactory-problem-review-v8"));
    assert_eq!(proj["workspace_slug"], json!("cli-v8-ws"));
    assert_eq!(proj["source_revision"], json!(2));
    assert_eq!(proj["subject"]["lineage_id"], json!("lin-1"));
    assert_eq!(proj["admission_standing"], json!("pending"));
    assert_eq!(proj["correction_standing"]["status"], json!("clean"));
    assert_eq!(
        proj["publication"]["eligible_for_external_release"],
        json!(false)
    );
    let proj_obj = proj.as_object().ok_or("projection object")?;
    assert_eq!(proj_obj.len(), REQUIRED_PROJECTION_TOP_KEYS.len());
    for key in REQUIRED_PROJECTION_TOP_KEYS {
        assert!(proj_obj.contains_key(*key), "missing top-level key '{key}'");
    }

    let out_dir = Command::cargo_bin("exactory")?
        .args(["problem", "admission", "--dir"])
        .arg(ws)
        .output()?;
    assert!(out_dir.status.success());
    let proj_dir: Value = serde_json::from_slice(&out_dir.stdout)?;
    assert_eq!(proj_dir, proj);
    assert_eq!(fs::read(ws.join(".exactory/store-v2.json"))?, store_before);

    // Live query on metadata-only iacr is refused.
    let iacr_out = Command::cargo_bin("exactory")?
        .args(["research", "query", "--workspace"])
        .arg(ws)
        .args(["--provider", "iacr", "--q", "lattice"])
        .output()?;
    assert!(!iacr_out.status.success());

    // Statement + claim-correction --check and record.
    let stmt_file = payload_dir.path().join("stmt.json");
    write_json(
        &stmt_file,
        &json!({
            "id": "stmt-1",
            "title": "An extremal sequence bound",
            "area": "math.CO",
            "statement": "For every integer n >= 1, determine the exact maximum value of B(n) over admissible sequences.",
            "resolution_criteria": "Provide a complete proof establishing the exact maximum value of B(n) for every integer n >= 1, or exhibit a counterexample.",
            "lineage_id": "lin-1"
        }),
    )?;
    Command::cargo_bin("exactory")?
        .args(["problem", "--workspace"])
        .arg(ws)
        .args(["statement", "--file"])
        .arg(&stmt_file)
        .args(["--expected-revision", "2", "--request-id", "stmt-1"])
        .assert()
        .success();
    let art_file = payload_dir.path().join("note.txt");
    fs::write(&art_file, "Correction evidence fixture.")?;
    let art_out = Command::cargo_bin("exactory")?
        .args(["research", "artifact", "--workspace"])
        .arg(ws)
        .args(["--id", "corr-art", "--file"])
        .arg(&art_file)
        .args([
            "--media-type",
            "text/plain",
            "--expected-revision",
            "3",
            "--request-id",
            "art-1",
        ])
        .output()?;
    assert!(
        art_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&art_out.stderr)
    );
    let art_val: Value = serde_json::from_slice(&art_out.stdout)?;
    let cc_file = payload_dir.path().join("cc.json");
    write_json(
        &cc_file,
        &json!({
            "id": "cc-1",
            "statement_id": "stmt-1",
            "effect": "factual_correction",
            "fact": "Corrected boundary description.",
            "date": "2026-12-23",
            "source": art_val["result"]["artifact"],
            "confirmed": false
        }),
    )?;
    Command::cargo_bin("exactory")?
        .args(["problem", "--workspace"])
        .arg(ws)
        .args(["claim-correction", "--file"])
        .arg(&cc_file)
        .arg("--check")
        .assert()
        .success();
    Command::cargo_bin("exactory")?
        .args(["problem", "--workspace"])
        .arg(ws)
        .args(["claim-correction", "--file"])
        .arg(&cc_file)
        .args(["--expected-revision", "4", "--request-id", "cc-1"])
        .assert()
        .success();
    let after_cc = Command::cargo_bin("exactory")?
        .args(["problem", "admission", "--workspace"])
        .arg(ws)
        .output()?;
    assert!(after_cc.status.success());
    let proj_cc: Value = serde_json::from_slice(&after_cc.stdout)?;
    assert_eq!(
        proj_cc["correction_standing"]["status"],
        json!("reassessment_required")
    );
    assert_eq!(
        proj_cc["admission_standing"],
        json!("suspended_factual_correction")
    );
    Ok(())
}

#[test]
fn cli_v8_admission_rejects_pre_v8_and_validates_examples() -> TestResult {
    let v7_dir = tempdir()?;
    let payload_dir = tempdir()?;
    let v7_init = payload_dir.path().join("v7-init.json");
    write_json(
        &v7_init,
        &json!({
            "slug": "cli-v7-ws",
            "area": "math.CO",
            "field": "Sharp extremal constants",
            "authors": ["synthetic-author"],
            "review_protocol": "exactory-problem-review-v7"
        }),
    )?;
    Command::cargo_bin("exactory")?
        .args(["problem", "init", "--dir"])
        .arg(v7_dir.path())
        .args(["--file"])
        .arg(&v7_init)
        .args(["--expected-revision", "0", "--request-id", "init-v7"])
        .assert()
        .success();
    let adm_v7 = Command::cargo_bin("exactory")?
        .args(["problem", "admission", "--workspace"])
        .arg(v7_dir.path())
        .output()?;
    assert!(!adm_v7.status.success());
    let stderr = String::from_utf8_lossy(&adm_v7.stderr);
    assert!(
        stderr.contains("problem_admission_v8_required"),
        "expected problem_admission_v8_required, got: {stderr}"
    );

    // Seed a v8 workspace matching the exact IDs in docs/research-cli-examples.json and run --check.
    let v8_dir = tempdir()?;
    let v8_init = payload_dir.path().join("v8-init.json");
    write_json(
        &v8_init,
        &json!({
            "slug": "cli-v8-examples",
            "area": "math.CO",
            "field": "Sharp extremal constants",
            "authors": ["synthetic-author"]
        }),
    )?;
    Command::cargo_bin("exactory")?
        .args(["problem", "init", "--dir"])
        .arg(v8_dir.path())
        .args(["--file"])
        .arg(&v8_init)
        .args(["--expected-revision", "0", "--request-id", "init-v8"])
        .assert()
        .success();

    let lin_out = Command::cargo_bin("exactory")?
        .args(["research", "example", "problem-lineage-v8"])
        .output()?;
    assert!(lin_out.status.success());
    let lin_file = payload_dir.path().join("ex-lin.json");
    fs::write(&lin_file, &lin_out.stdout)?;
    Command::cargo_bin("exactory")?
        .args(["problem", "lineage", "--workspace"])
        .arg(v8_dir.path())
        .args(["--file"])
        .arg(&lin_file)
        .arg("--check")
        .assert()
        .success();
    Command::cargo_bin("exactory")?
        .args(["problem", "lineage", "--workspace"])
        .arg(v8_dir.path())
        .args(["--file"])
        .arg(&lin_file)
        .args(["--expected-revision", "1", "--request-id", "ex-lin"])
        .assert()
        .success();

    let paper_file = payload_dir.path().join("paper.txt");
    fs::write(
        &paper_file,
        "Proposition 1.2: B(n) = n^2 for balanced sequences.",
    )?;
    let art_out = Command::cargo_bin("exactory")?
        .args(["research", "artifact", "--workspace"])
        .arg(v8_dir.path())
        .args(["--id", "paper-art", "--file"])
        .arg(&paper_file)
        .args([
            "--media-type",
            "text/plain",
            "--expected-revision",
            "2",
            "--request-id",
            "paper-art",
        ])
        .output()?;
    assert!(
        art_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&art_out.stderr)
    );
    let art_val: Value = serde_json::from_slice(&art_out.stdout)?;
    let text_art = &art_val["result"]["artifact"];

    let store = exactory_core::store::ResearchStore::open(v8_dir.path(), false)?;
    let _ = store.mutate("test.seed_reading", json!({}), 3, "reading-1", |tx| {
        tx.put_record(
            "reading",
            "full-reading-1",
            json!({
                "id": "full-reading-1",
                "version_id": "arxiv:2501.00001v1",
                "depth": "fulltext",
                "title": "Extremal sequence bounds"
            }),
        )?;
        Ok(json!({}))
    })?;

    let stmt_file = payload_dir.path().join("stmt.json");
    write_json(
        &stmt_file,
        &json!({
            "id": "statement-1",
            "title": "Exact quadratic sequence bound",
            "area": "math.CO",
            "statement": "For every admissible sequence of length n, does B(n) <= n^2 hold?",
            "resolution_criteria": "Provide a complete proof of B(n) <= n^2 for all admissible sequences of length n, or exhibit a counterexample.",
            "neighbours": ["For every admissible sequence of length $n$, does $B(n) \\leq 2n^2$ hold?"],
            "lineage_id": "lineage-1"
        }),
    )?;
    Command::cargo_bin("exactory")?
        .args(["problem", "statement", "--workspace"])
        .arg(v8_dir.path())
        .args(["--file"])
        .arg(&stmt_file)
        .args(["--expected-revision", "4", "--request-id", "stmt-1"])
        .assert()
        .success();

    let val_out = Command::cargo_bin("exactory")?
        .args(["research", "example", "problem-value-v8"])
        .output()?;
    assert!(val_out.status.success());
    let val_file = payload_dir.path().join("ex-val.json");
    fs::write(&val_file, &val_out.stdout)?;
    let val_check = Command::cargo_bin("exactory")?
        .args(["problem", "value", "--workspace"])
        .arg(v8_dir.path())
        .args(["--file"])
        .arg(&val_file)
        .arg("--check")
        .output()?;
    assert!(
        val_check.status.success(),
        "problem-value-v8 --check failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&val_check.stdout),
        String::from_utf8_lossy(&val_check.stderr)
    );

    let cc_out = Command::cargo_bin("exactory")?
        .args(["research", "example", "problem-claim-correction-v8"])
        .output()?;
    assert!(cc_out.status.success());
    let mut cc_val: Value = serde_json::from_slice(&cc_out.stdout)?;
    cc_val["source"] = text_art.clone();
    let cc_file = payload_dir.path().join("ex-cc.json");
    write_json(&cc_file, &cc_val)?;
    let cc_check = Command::cargo_bin("exactory")?
        .args(["problem", "claim-correction", "--workspace"])
        .arg(v8_dir.path())
        .args(["--file"])
        .arg(&cc_file)
        .arg("--check")
        .output()?;
    assert!(
        cc_check.status.success(),
        "problem-claim-correction-v8 --check failed: {}",
        String::from_utf8_lossy(&cc_check.stderr)
    );
    Ok(())
}

#[test]
fn v8_cli_examples_have_non_null_dossier_ids_and_load_via_cli() -> TestResult {
    for key in [
        "problem-lineage-v8",
        "problem-value-v8",
        "value-review-v8-bar",
        "value-review-v8-slate",
        "value-review-v8-result",
        "problem-claim-correction-v8",
        "problem-report-closed-v8",
    ] {
        let out = Command::cargo_bin("exactory")?
            .args(["research", "example", key])
            .output()?;
        assert!(
            out.status.success(),
            "example '{key}' failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let val: Value = serde_json::from_slice(&out.stdout)?;
        if key.starts_with("value-review-v8-") {
            assert!(
                val.get("dossier_id")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty()),
                "example '{key}' must have non-null non-empty dossier_id"
            );
        }
    }
    Ok(())
}
