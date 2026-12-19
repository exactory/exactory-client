#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;

use assert_cmd::cargo::cargo_bin_cmd;
use exactory_core::fs_atomic::compute_sha256_hex;
use serde_json::{Value, json};
use tempfile::tempdir;

type TestResult = Result<(), Box<dyn Error>>;

#[test]
fn cli_multiphase_replay_isolated_review_standing_and_pivot_literature_check() -> TestResult {
    let ws = tempdir()?;
    let ws_str = ws.path().to_str().ok_or("utf8 ws")?;

    // 1. CLI help exposes isolated-same-family:<id> on review and literature_pivot_check on replan.
    let help_rev = cargo_bin_cmd!("exactory")
        .args(["math", "search", "help", "review"])
        .output()?;
    assert!(help_rev.status.success());
    let help_rev_str = String::from_utf8(help_rev.stdout)?;
    assert!(
        help_rev_str.contains("isolated-same-family:"),
        "CLI search help review must document isolated-same-family:<id>: {help_rev_str}"
    );

    let help_replan = cargo_bin_cmd!("exactory")
        .args(["math", "search", "help", "replan"])
        .output()?;
    assert!(help_replan.status.success());
    let help_replan_str = String::from_utf8(help_replan.stdout)?;
    assert!(
        help_replan_str.contains("literature_pivot_check"),
        "CLI search help replan must document literature_pivot_check: {help_replan_str}"
    );

    // 2. Init controller, propose, review-packet, isolated same-family review, admit.
    let contract_path = ws.path().join("work/contract.json");
    fs::create_dir_all(ws.path().join("work/reviews"))?;
    let claim = json!({
        "statement": "For all n >= 2, spectral price Q(n) >= 2.",
        "quantifiers": ["forall n >= 2"],
        "assumption_ids": ["A1"],
        "proof_policy": "reviewed",
        "scope": {"kind": "named", "name": "cli_replay"}
    });
    fs::write(
        &contract_path,
        serde_json::to_vec(&json!({
            "schema_version": 1,
            "original_claim": claim,
            "assumption_ids": ["A1"],
            "root_obligation": "obligation-000001",
            "root_attack_slug": "main",
            "requested_outcome": "proof",
            "proof_policy": "reviewed",
            "required_deliverables": ["proof.tex"],
            "resource_policy": {"max_total_moves": 24, "max_total_runs": 10, "max_workers": 1}
        }))?,
    )?;
    let run_search = |args: &[&str]| -> Result<Value, Box<dyn Error>> {
        let mut full = vec![
            "math",
            "search",
            "--workspace-root",
            ws_str,
            "--attack-root",
            "attack",
        ];
        full.extend_from_slice(args);
        let out = cargo_bin_cmd!("exactory").args(full).output()?;
        if !out.status.success() {
            return Err(format!(
                "command {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            )
            .into());
        }
        Ok(serde_json::from_slice(&out.stdout)?)
    };

    let init = run_search(&[
        "init",
        "--spec",
        contract_path.to_str().ok_or("utf8")?,
        "--request-id",
        "req-init",
        "--json",
    ])?;
    let mut rev = init["revision"].as_u64().ok_or("rev")?;

    // Non-pivot continuation replan with skipped literature_pivot_check.
    let skip_spec = ws.path().join("work/replan-skip.json");
    fs::write(
        &skip_spec,
        serde_json::to_vec(&json!({
            "made_progress": true,
            "literature_pivot_check": {"status": "skipped", "reason": "same_regime"}
        }))?,
    )?;
    let rev_str = rev.to_string();
    let skip_out = run_search(&[
        "replan",
        "--spec",
        skip_spec.to_str().ok_or("utf8")?,
        "--expected-revision",
        &rev_str,
        "--request-id",
        "req-replan-skip",
        "--json",
    ])?;
    rev = skip_out["revision"].as_u64().ok_or("rev")?;
    assert_eq!(
        skip_out["result"]["literature_pivot_check"]["status"],
        json!("skipped")
    );

    // Phase-pivot replan with bounded executed literature_pivot_check.
    let pivot_spec = ws.path().join("work/replan-pivot.json");
    fs::write(
        &pivot_spec,
        serde_json::to_vec(&json!({
            "made_progress": true,
            "literature_pivot_check": {
                "status": "executed",
                "trigger": "new_subfield",
                "external_queries": ["CNF o XOR quadric avoidance"],
                "local_extracts": ["Adelic-comparison.pdf#sec-B"],
                "citations": ["arxiv:2611.38525"],
                "summary": "Known parity barrier rules out quadratic ansatz."
            }
        }))?,
    )?;
    let rev_str = rev.to_string();
    let pivot_out = run_search(&[
        "replan",
        "--spec",
        pivot_spec.to_str().ok_or("utf8")?,
        "--expected-revision",
        &rev_str,
        "--request-id",
        "req-replan-pivot",
        "--json",
    ])?;
    rev = pivot_out["revision"].as_u64().ok_or("rev")?;
    assert_eq!(
        pivot_out["result"]["literature_pivot_check"]["status"],
        json!("executed")
    );

    // Default closure review-packet via CLI must emit objective-000001 as target_id.
    let cls_pkt = run_search(&["review-packet", "--json"])?;
    assert_eq!(cls_pkt["target_id"], json!("objective-000001"));
    assert_eq!(
        cls_pkt["subject_envelope"]["target_id"],
        json!("objective-000001")
    );

    // Propose + isolated same-family review + render + status via CLI.
    seed_study_blobs(&ws.path().join("attack"))?;
    let prop_path = ws.path().join("work/prop.json");
    fs::write(
        &prop_path,
        serde_json::to_vec(&json!({
            "schema_version": 3,
            "method": "spectral",
            "category": "main",
            "relationship": "main",
            "role": "research",
            "slug": "main",
            "claim": claim,
            "task": {"kind": "proof"},
            "studies": {
                "problem": exactory_core::fs_atomic::compute_sha256_hex(b"Problem statement and assumptions"),
                "novelty": exactory_core::fs_atomic::compute_sha256_hex(b"Novelty compared with prior results"),
                "strategies": [{"method": "spectral", "digest": exactory_core::fs_atomic::compute_sha256_hex(b"Strategy and proof obligations")}]
            },
            "limits": {"max_moves": 12, "max_runs": 10, "timeout_seconds": 120, "workers": 1},
            "account": {"mode": "new", "historical_usage": "known"}
        }))?,
    )?;
    let rev_str = rev.to_string();
    let prop = run_search(&[
        "propose",
        "--spec",
        prop_path.to_str().ok_or("utf8")?,
        "--expected-revision",
        &rev_str,
        "--request-id",
        "req-prop",
        "--json",
    ])?;
    rev = prop["revision"].as_u64().ok_or("rev")?;
    let prop_id = prop["result"]["proposal_id"]
        .as_str()
        .ok_or("prop_id")?
        .to_string();

    let prop_pkt = run_search(&["review-packet", &prop_id, "--json"])?;
    let prop_sha = prop_pkt["packet_sha256"]
        .as_str()
        .ok_or("prop_sha")?
        .to_string();
    let art_bytes = serde_json::to_vec(&json!({
        "decision": "approve",
        "target_id": prop_id,
        "packet_sha256": prop_sha,
        "reviewer_id": "sub-cli-1",
        "subagent_id": "conv-cli-1",
        "blocking_objections": []
    }))?;
    fs::write(ws.path().join("work/reviews/prop-cli.json"), &art_bytes)?;
    let art_sha = compute_sha256_hex(&art_bytes);

    let rev_spec_path = ws.path().join("work/rev.json");
    fs::write(
        &rev_spec_path,
        serde_json::to_vec(&json!({
            "target_id": prop_id,
            "kind": "proposal",
            "decision": "approve",
            "blocking_objections": [],
            "reviewer": {
                "id": "sub-cli-1",
                "attestation_id": "isolated-same-family:cli-1",
                "isolated_subagent": {
                    "host": "antigravity",
                    "model_family": "google",
                    "subagent_id": "conv-cli-1",
                    "blind_packet_sha256": prop_sha,
                    "artifact_path": "work/reviews/prop-cli.json",
                    "artifact_sha256": art_sha,
                    "author_context_excluded": true
                }
            },
            "findings": {"statement": "ok"}
        }))?,
    )?;
    let rev_str = rev.to_string();
    let rv = run_search(&[
        "review",
        "--spec",
        rev_spec_path.to_str().ok_or("utf8")?,
        "--expected-revision",
        &rev_str,
        "--request-id",
        "req-rv",
        "--json",
    ])?;
    rev = rv["revision"].as_u64().ok_or("rev")?;
    let rev_str = rev.to_string();
    let _ = run_search(&[
        "render",
        "--expected-revision",
        &rev_str,
        "--request-id",
        "req-render",
        "--json",
    ])?;
    let status = run_search(&["status", "--json"])?;
    assert_eq!(
        status["review_standings"]["counts"]["isolated_same_family_review"],
        json!(1)
    );
    let tree_md = fs::read_to_string(ws.path().join("attack/SEARCH_TREE.md"))?;
    assert!(tree_md.contains("isolated_same_family_review"));
    assert!(tree_md.contains("## Pivot Literature Checks"));
    Ok(())
}

fn seed_study_blobs(root: &std::path::Path) -> std::io::Result<()> {
    let blobs = root.join(".search/blobs");
    std::fs::create_dir_all(&blobs)?;
    for text in [
        "Problem statement and assumptions",
        "Novelty compared with prior results",
        "Strategy and proof obligations",
    ] {
        std::fs::write(
            blobs.join(exactory_core::fs_atomic::compute_sha256_hex(
                text.as_bytes(),
            )),
            text,
        )?;
    }
    Ok(())
}
