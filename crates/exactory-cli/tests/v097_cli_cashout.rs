use std::error::Error;
use std::fs;

use assert_cmd::Command;
use exactory_core::lean_cashout::parse_lean_cashout_bundle_str;
use serde_json::{Value, json};
use tempfile::tempdir;

type TestResult = Result<(), Box<dyn Error>>;

#[test]
fn cli_v097_math_and_problem_cashout_exact_invocations() -> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws");
    fs::create_dir_all(&ws)?;

    // 1. Initialize native attack without units/ or .search/.
    Command::cargo_bin("exactory")?
        .args([
            "math",
            "--workspace-root",
            ws.to_str().ok_or("non-utf8 ws")?,
            "--attack-root",
            "attack",
            "init",
            "root",
        ])
        .assert()
        .success();

    // 2. --check refused on verify lean-declaration, matching verify lean.
    Command::cargo_bin("exactory")?
        .args([
            "math",
            "--workspace-root",
            ws.to_str().ok_or("non-utf8 ws")?,
            "--attack-root",
            "attack",
            "verify",
            "lean-declaration",
            "root",
            "step-1",
            "--module",
            "Main",
            "--declaration",
            "thm",
            "--check",
        ])
        .assert()
        .failure();

    // 3. Exact math cashout-export argv invoked by Deliverable E.
    let math_out = Command::cargo_bin("exactory")?
        .args([
            "math",
            "--workspace-root",
            ws.to_str().ok_or("non-utf8 ws")?,
            "--attack-root",
            "attack",
            "cashout-export",
            "--slug",
            "root",
            "--json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let math_str = String::from_utf8(math_out)?;
    let math_bundle = parse_lean_cashout_bundle_str(math_str.trim())?;
    assert!(math_bundle.entries.is_empty());

    // 4. Problem workspace init + cashout --check + cashout + lean-first-audit --check + audit.
    let pws = td.path().join("pws");
    fs::create_dir_all(&pws)?;
    let init_file = td.path().join("init.json");
    fs::write(
        &init_file,
        serde_json::to_vec(&json!({
            "slug": "cli-cashout-ws",
            "area": "math.NT",
            "field": "CLI cashout smoke test",
            "authors": ["author-1"]
        }))?,
    )?;
    Command::cargo_bin("exactory")?
        .args([
            "problem",
            "init",
            "--dir",
            pws.to_str().ok_or("non-utf8 pws")?,
            "--file",
            init_file.to_str().ok_or("non-utf8 init")?,
            "--request-id",
            "init-1",
        ])
        .assert()
        .success();

    let cashout_file = td.path().join("cashout.json");
    fs::write(
        &cashout_file,
        serde_json::to_vec(&json!({
            "id": "pc-cli-1",
            "entries": [{
                "entry_id": "e-cli-1",
                "unit_kind": "lemma",
                "statement_summary": "∀ n : ℕ, n + 0 = n (pending)"
            }]
        }))?,
    )?;
    Command::cargo_bin("exactory")?
        .args([
            "problem",
            "--workspace",
            pws.to_str().ok_or("non-utf8 pws")?,
            "cashout",
            "--file",
            cashout_file.to_str().ok_or("non-utf8 cashout")?,
            "--check",
        ])
        .assert()
        .success();
    let rec_out = Command::cargo_bin("exactory")?
        .args([
            "problem",
            "--workspace",
            pws.to_str().ok_or("non-utf8 pws")?,
            "cashout",
            "--file",
            cashout_file.to_str().ok_or("non-utf8 cashout")?,
            "--request-id",
            "pc-cli-1",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let rec_val: Value = serde_json::from_slice(&rec_out)?;
    assert_eq!(rec_val["result"]["id"], "pc-cli-1");

    // 5. Reject author-supplied verification_standing on CLI problem cashout.
    let bad_file = td.path().join("cashout-bad.json");
    fs::write(
        &bad_file,
        serde_json::to_vec(&json!({
            "id": "pc-bad",
            "entries": [{
                "entry_id": "e-bad",
                "unit_kind": "lemma",
                "statement_summary": "Forged",
                "verification_standing": "lean_kernel_verified"
            }]
        }))?,
    )?;
    Command::cargo_bin("exactory")?
        .args([
            "problem",
            "--workspace",
            pws.to_str().ok_or("non-utf8 pws")?,
            "cashout",
            "--file",
            bad_file.to_str().ok_or("non-utf8 bad")?,
            "--check",
        ])
        .assert()
        .failure();

    // 6. Exact problem cashout-export argv invoked by Deliverable E.
    let prob_out = Command::cargo_bin("exactory")?
        .args([
            "problem",
            "cashout-export",
            "--dir",
            pws.to_str().ok_or("non-utf8 pws")?,
            "--json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let prob_str = String::from_utf8(prob_out)?;
    let prob_bundle = parse_lean_cashout_bundle_str(prob_str.trim())?;
    assert_eq!(prob_bundle.entries.len(), 1);
    assert!(prob_str.contains("∀ n : ℕ, n + 0 = n (pending)"));

    // 7. Reject --verifier-dir flag on both read-only export commands.
    Command::cargo_bin("exactory")?
        .args([
            "math",
            "--workspace-root",
            ws.to_str().ok_or("non-utf8 ws")?,
            "cashout-export",
            "--slug",
            "root",
            "--verifier-dir",
            "/tmp",
        ])
        .assert()
        .failure();
    Command::cargo_bin("exactory")?
        .args([
            "problem",
            "cashout-export",
            "--dir",
            pws.to_str().ok_or("non-utf8 pws")?,
            "--verifier-dir",
            "/tmp",
        ])
        .assert()
        .failure();
    Ok(())
}
