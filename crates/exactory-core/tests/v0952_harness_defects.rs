#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;
use std::path::Path;

use exactory_core::acquisition::{FulltextOrigin, import_fulltext_file};
use exactory_core::fs_atomic::compute_sha256_hex;
use exactory_core::math_search::{
    SearchCommandRequest, add_journal_move, compute_attack_budget, compute_attack_status,
    execute_search_command, format_search_command_help, init_attack, plan_attack, rank_attack,
};
use exactory_core::problem::{init_problem_workspace, record_problem_statement};
use exactory_core::research::{defer_source, record_literature_search, record_reading};
use exactory_core::review::{
    EXCLUDED_SOURCES, create_review_assignment, record_review_run, record_route_probe,
    register_review_route, set_review_budget,
};
use exactory_core::store::{ResearchStore, encode_canonical_json};
use serde_json::{Value, json};
use tempfile::tempdir;

type TestResult = Result<(), Box<dyn Error>>;

const CLAIM_STATEMENT: &str =
    "For all integers n >= 2, the sign-preserving spectral price Q(n) satisfies Q(n) >= 2.";

fn build_contract(root_slug: &str) -> Value {
    json!({
        "schema_version": 1,
        "original_claim": {
            "statement": CLAIM_STATEMENT,
            "quantifiers": ["forall n >= 2"],
            "assumption_ids": ["A1"],
            "proof_policy": "reviewed",
            "scope": {"kind": "named", "name": "v0952_test_objective"}
        },
        "assumption_ids": ["A1"],
        "root_obligation": "obligation-000001",
        "root_attack_slug": root_slug,
        "requested_outcome": "proof",
        "proof_policy": "reviewed",
        "required_deliverables": ["proof.tex"],
        "resource_policy": {"max_total_moves": 24, "max_total_runs": 24, "max_workers": 1}
    })
}

fn build_proposal(method: &str, slug: &str) -> Value {
    json!({
        "schema_version": 3,
        "method": method,
        "category": "main",
        "relationship": "main",
        "role": "research",
        "slug": slug,
        "claim": build_contract(slug)["original_claim"].clone(),
        "task": {"kind": "proof"},
        "studies": {
            "problem": "a".repeat(64),
            "novelty": "b".repeat(64),
            "strategies": [{"method": method, "digest": "c".repeat(64)}]
        },
        "limits": {"max_moves": 12, "max_runs": 10, "timeout_seconds": 120, "workers": 1},
        "account": {"mode": "new", "historical_usage": "known"}
    })
}

fn build_verified_context_evidence() -> Value {
    json!({
        "input_verified": true,
        "isolation_assurance_tier": "harness_constructed_http_wire",
        "serialized_request_sha256": "1".repeat(64),
        "canary_clean": true,
        "email_leak_clean": true,
        "details": {"wire": "ok"}
    })
}

fn init_workspace_with_verified_route(ws: &Path) -> Result<u64, Box<dyn Error>> {
    let _ = ResearchStore::open(ws, true)?;
    let mut rev = init_problem_workspace(
        ws,
        json!({
            "slug": "prob-v0952",
            "area": "math.CO",
            "field": "combinatorics",
            "authors": ["author-1"]
        }),
        0,
        "p-init",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = record_problem_statement(
        ws,
        json!({
            "id": "stmt-1",
            "title": "v0952 test problem",
            "area": "math.CO",
            "statement": CLAIM_STATEMENT,
            "resolution_criteria": "Prove Q(n) >= 2 for every integer n >= 2 or construct an explicit finite counterexample violating it.",
            "neighbours": [],
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        rev,
        "p-stmt",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = register_review_route(
        ws,
        json!({
            "id": "route-openai",
            "adapter": "openai_responses_v1",
            "model": "gpt-6-astra",
            "endpoint": "https://api.openai.com/v1/responses",
            "configuration": {}
        }),
        rev,
        "p-route",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = record_route_probe(
        ws,
        json!({
            "id": "probe-openai",
            "route_id": "route-openai",
            "status": "completed",
            "allowed_control": "allow-1",
            "evidence_control": "evid-1",
            "observed_text": "allow-1 evid-1",
            "excluded_sources_checked": EXCLUDED_SOURCES,
            "excluded_controls": [],
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        rev,
        "p-probe",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = set_review_budget(ws, Some(64), "v0952 budget", rev, "p-budget")?["revision"]
        .as_u64()
        .ok_or("rev")?;
    Ok(rev)
}

struct WorkspaceAttestationInput<'a> {
    asg_id: &'a str,
    run_id: &'a str,
    target_id: &'a str,
    review_role: &'a str,
    packet: &'a Value,
    contract_digest: &'a str,
    output: Value,
}

fn attest_workspace_review(
    ws: &Path,
    ws_rev: &mut u64,
    input: WorkspaceAttestationInput<'_>,
) -> Result<(), Box<dyn Error>> {
    let WorkspaceAttestationInput {
        asg_id,
        run_id,
        target_id,
        review_role,
        packet,
        contract_digest,
        output,
    } = input;
    let store = ResearchStore::open(ws, false)?;
    let artifacts = store.build_artifact_store();
    let packet_sha = packet["packet_sha256"].as_str().ok_or("packet_sha256")?;
    let is_ckpt = target_id.starts_with("checkpoint-");
    let role = if review_role == "proposal" {
        "native_math"
    } else {
        "result"
    };
    let mut ctx = json!({
        "objective_id": "objective-000001",
        "contract_digest": contract_digest,
        "target_id": target_id,
        "packet_sha256": packet_sha,
        "native_packet": packet["packet"]
    });
    if is_ckpt {
        ctx["checkpoint_sha256"] = json!(packet_sha);
    }
    let mut out_doc = output;
    if let Some(obj) = out_doc.as_object_mut() {
        obj.entry("objective_id".to_string())
            .or_insert_with(|| json!("objective-000001"));
        obj.entry("contract_digest".to_string())
            .or_insert_with(|| json!(contract_digest));
        obj.entry("target_id".to_string())
            .or_insert_with(|| json!(target_id));
        obj.entry("packet_sha256".to_string())
            .or_insert_with(|| json!(packet_sha));
        obj.entry("reviewer_id".to_string())
            .or_insert_with(|| json!(format!("rev-{asg_id}")));
        obj.entry("blocking_objections".to_string())
            .or_insert_with(|| json!([]));
        if is_ckpt {
            obj.entry("checkpoint_sha256".to_string())
                .or_insert_with(|| json!(packet_sha));
        }
    }
    let out_bytes = encode_canonical_json(&out_doc)?.into_bytes();
    let out_ref = artifacts.put_bytes(&out_bytes, "application/json")?;
    *ws_rev = create_review_assignment(
        ws,
        json!({
            "id": asg_id,
            "dossier_id": "stmt-1",
            "role": role,
            "route_id": "route-openai",
            "reviewer_id": format!("rev-{asg_id}"),
            "author_id": "author-1",
            "context": ctx
        }),
        *ws_rev,
        &format!("asg-{asg_id}"),
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    *ws_rev = record_review_run(
        ws,
        json!({
            "id": run_id,
            "assignment_id": asg_id,
            "status": "completed",
            "output": out_ref,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        *ws_rev,
        &format!("run-{run_id}"),
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    Ok(())
}

fn write_isolated_review_artifact(
    ws: &Path,
    rel_path: &str,
    payload: &Value,
) -> Result<String, Box<dyn Error>> {
    let full = ws.join(rel_path);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent)?;
    }
    let bytes = serde_json::to_vec(payload)?;
    fs::write(&full, &bytes)?;
    Ok(compute_sha256_hex(&bytes))
}

fn write_reviewed_step_evidence(
    attack_root: &Path,
    slug: &str,
    step_name: &str,
) -> Result<String, Box<dyn Error>> {
    let step_dir = attack_root.join(slug).join("deterministic").join(step_name);
    fs::create_dir_all(&step_dir)?;
    let log_bytes = b"verified analytical check\n";
    fs::write(step_dir.join("inspection.log"), log_bytes)?;
    let res_bytes = serde_json::to_vec(&json!({
        "step": step_name,
        "kind": "certificate",
        "status": "pass",
        "exit_code": 0,
        "log_sha256": compute_sha256_hex(log_bytes)
    }))?;
    fs::write(step_dir.join("result.json"), &res_bytes)?;
    Ok(compute_sha256_hex(&res_bytes))
}

#[test]
fn default_closure_review_packet_normalizes_target_id_and_roundtrips_isolated_closure() -> TestResult
{
    let ws = tempdir()?;
    let attack_root = ws.path().join("attack");

    let init = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "init",
            target: None,
            spec: build_contract("main"),
            workspace_root: Some(ws.path()),
            expected_revision: Some(0),
            request_id: Some("req-init"),
            is_check: false,
        },
    )?;
    let mut rev = init["revision"].as_u64().ok_or("rev")?;
    let contract_digest = init["result"]["contract_digest"]
        .as_str()
        .ok_or("contract_digest")?
        .to_string();
    rev = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "focus",
            target: None,
            spec: json!({"session_id": "antigravity:conv-main", "focus_request_id": "foc-1"}),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-foc"),
            is_check: false,
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    let prop = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "propose",
            target: None,
            spec: build_proposal("spectral", "main"),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-prop"),
            is_check: false,
        },
    )?;
    rev = prop["revision"].as_u64().ok_or("rev")?;
    let prop_id = prop["result"]["proposal_id"]
        .as_str()
        .ok_or("prop_id")?
        .to_string();

    let prop_pkt = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some(&prop_id),
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    let prop_sha = prop_pkt["packet_sha256"]
        .as_str()
        .ok_or("prop_sha")?
        .to_string();
    let prop_art_sha = write_isolated_review_artifact(
        ws.path(),
        "work/reviews/prop.json",
        &json!({
            "decision": "approve",
            "target_id": prop_id,
            "packet_sha256": prop_sha,
            "reviewer_id": "sub-prop-1",
            "subagent_id": "conv-prop-1",
            "blocking_objections": []
        }),
    )?;
    rev = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: json!({
                "target_id": prop_id,
                "kind": "proposal",
                "decision": "approve",
                "blocking_objections": [],
                "reviewer": {
                    "id": "sub-prop-1",
                    "attestation_id": "isolated-same-family:prop-1",
                    "isolated_subagent": {
                        "host": "antigravity",
                        "model_family": "google",
                        "subagent_id": "conv-prop-1",
                        "blind_packet_sha256": prop_sha,
                        "artifact_path": "work/reviews/prop.json",
                        "artifact_sha256": prop_art_sha,
                        "author_context_excluded": true
                    }
                },
                "findings": {"statement": "ok"}
            }),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-rv-prop"),
            is_check: false,
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    let adm = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "admit",
            target: Some(&prop_id),
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-admit"),
            is_check: false,
        },
    )?;
    rev = adm["revision"].as_u64().ok_or("rev")?;
    let node_id = adm["result"]["node_id"]
        .as_str()
        .ok_or("node_id")?
        .to_string();

    let step_sha = write_reviewed_step_evidence(&attack_root, "main", "step-1")?;
    let ckpt = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "checkpoint",
            target: Some(&node_id),
            spec: json!({
                "kind": "proof",
                "origin": {"kind": "external_result"},
                "obligation_id": "obligation-000001",
                "evidence_digests": [step_sha],
                "intended_outcome": "proof",
                "classification": "analytical",
                "standard": "reviewed",
                "claim": build_contract("main")["original_claim"]
            }),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-ckpt"),
            is_check: false,
        },
    )?;
    rev = ckpt["revision"].as_u64().ok_or("rev")?;
    let ckpt_id = ckpt["result"]["checkpoint_id"]
        .as_str()
        .ok_or("ckpt_id")?
        .to_string();

    let ckpt_pkt = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some(&ckpt_id),
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    let ckpt_sha = ckpt_pkt["packet_sha256"]
        .as_str()
        .ok_or("ckpt_sha")?
        .to_string();
    let ckpt_art_sha = write_isolated_review_artifact(
        ws.path(),
        "work/reviews/ckpt.json",
        &json!({
            "decision": "approve",
            "target_id": ckpt_id,
            "objective_id": "objective-000001",
            "contract_digest": contract_digest,
            "packet_sha256": ckpt_sha,
            "reviewer_id": "sub-ckpt-1",
            "subagent_id": "conv-ckpt-1",
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
    )?;
    rev = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: json!({
                "target_id": ckpt_id,
                "kind": "result",
                "decision": "approve",
                "blocking_objections": [],
                "reviewer": {
                    "id": "sub-ckpt-1",
                    "attestation_id": "isolated-same-family:ckpt-1",
                    "isolated_subagent": {
                        "host": "antigravity",
                        "model_family": "google",
                        "subagent_id": "conv-ckpt-1",
                        "blind_packet_sha256": ckpt_sha,
                        "artifact_path": "work/reviews/ckpt.json",
                        "artifact_sha256": ckpt_art_sha,
                        "author_context_excluded": true
                    }
                },
                "findings": {"openness": {"outcome": "supported_open"}}
            }),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-rv-ckpt"),
            is_check: false,
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    let acc = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "accept",
            target: Some(&ckpt_id),
            spec: json!({
                "outcome": "proof",
                "classification": "analytical",
                "standard": "reviewed",
                "dependency_ids": []
            }),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-acc"),
            is_check: false,
        },
    )?;
    rev = acc["revision"].as_u64().ok_or("rev")?;
    let acc_id = acc["result"]["acceptance_id"]
        .as_str()
        .ok_or("acc_id")?
        .to_string();

    // Default closure review-packet (target: None) must emit objective_id in target_id and subject_envelope.target_id.
    let cls_pkt = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review-packet",
            target: None,
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    assert_eq!(
        cls_pkt["target_id"],
        json!("objective-000001"),
        "default closure review-packet must normalize target_id to objective_id"
    );
    assert_eq!(
        cls_pkt["subject_envelope"]["target_id"],
        json!("objective-000001"),
        "default closure subject_envelope.target_id must equal objective_id"
    );
    let cls_target = cls_pkt["subject_envelope"]["target_id"]
        .as_str()
        .ok_or("cls target_id")?
        .to_string();
    let cls_sha = cls_pkt["packet_sha256"]
        .as_str()
        .ok_or("cls_sha")?
        .to_string();
    let cls_art_sha = write_isolated_review_artifact(
        ws.path(),
        "work/reviews/cls.json",
        &json!({
            "decision": "approve",
            "target_id": cls_target,
            "objective_id": "objective-000001",
            "contract_digest": contract_digest,
            "packet_sha256": cls_sha,
            "reviewer_id": "sub-cls-1",
            "subagent_id": "conv-cls-1",
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
    )?;
    rev = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: json!({
                "target_id": cls_target,
                "kind": "result",
                "decision": "approve",
                "blocking_objections": [],
                "reviewer": {
                    "id": "sub-cls-1",
                    "attestation_id": "isolated-same-family:cls-1",
                    "isolated_subagent": {
                        "host": "antigravity",
                        "model_family": "google",
                        "subagent_id": "conv-cls-1",
                        "blind_packet_sha256": cls_sha,
                        "artifact_path": "work/reviews/cls.json",
                        "artifact_sha256": cls_art_sha,
                        "author_context_excluded": true
                    }
                },
                "findings": {"openness": {"outcome": "supported_open"}}
            }),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-rv-cls"),
            is_check: false,
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    let comp = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "complete",
            target: None,
            spec: json!({
                "outcome": "proof",
                "acceptance_ids": [acc_id],
                "deliverables": ["proof.tex"]
            }),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-comp"),
            is_check: false,
        },
    )?;
    rev = comp["revision"].as_u64().ok_or("rev")?;
    assert_eq!(comp["result"]["proof_status"], json!("proved"));

    // Render and inspect SEARCH_TREE.md, SUMMARY.md, and status for distinct standing tags.
    let _ = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "render",
            target: None,
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-render"),
            is_check: false,
        },
    )?;
    let tree_md = fs::read_to_string(attack_root.join("SEARCH_TREE.md"))?;
    let summary_md = fs::read_to_string(ws.path().join("final/math/SUMMARY.md"))?;
    assert_eq!(tree_md, summary_md);
    assert!(
        tree_md.contains("## Review Standing"),
        "SEARCH_TREE.md must include a Review Standing section:\n{tree_md}"
    );
    assert!(
        tree_md.contains("isolated_same_family_review"),
        "SEARCH_TREE.md must tag isolated_same_family_review:\n{tree_md}"
    );
    assert!(
        tree_md.contains("single_family_degraded"),
        "SEARCH_TREE.md must tag single_family_degraded:\n{tree_md}"
    );
    assert!(
        tree_md.contains("antigravity") && tree_md.contains("conv-cls-1"),
        "SEARCH_TREE.md must surface isolated subagent provenance:\n{tree_md}"
    );

    let status = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "status",
            target: None,
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    assert_eq!(
        status["review_standings"]["counts"]["isolated_same_family_review"],
        json!(3),
        "status must count isolated_same_family_review accurately: {status}"
    );
    assert_eq!(
        status["review_standings"]["counts"]["verified_assignment"],
        json!(0)
    );
    assert_eq!(
        status["review_standings"]["closure_review_standing"]["standing"],
        json!("isolated_same_family_review")
    );
    assert_eq!(
        status["review_standings"]["closure_review_standing"]["independence_standing"],
        json!("single_family_degraded")
    );
    assert_eq!(
        status["review_standings"]["supporting_reviews_standing"]["isolated_same_family_review"],
        json!(2)
    );
    Ok(())
}

#[test]
fn standing_display_derives_verified_assignment_provenance_and_separates_closure_from_support()
-> TestResult {
    let ws = tempdir()?;
    let mut ws_rev = init_workspace_with_verified_route(ws.path())?;
    let attack_root = ws.path().join("attack");

    let init = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "init",
            target: None,
            spec: build_contract("main"),
            workspace_root: Some(ws.path()),
            expected_revision: Some(0),
            request_id: Some("req-init"),
            is_check: false,
        },
    )?;
    let mut rev = init["revision"].as_u64().ok_or("rev")?;
    let contract_digest = init["result"]["contract_digest"]
        .as_str()
        .ok_or("contract_digest")?
        .to_string();
    rev = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "focus",
            target: None,
            spec: json!({"session_id": "antigravity:conv-main", "focus_request_id": "foc-1"}),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-foc"),
            is_check: false,
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Proposal reviewed by isolated same-family subagent.
    let prop = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "propose",
            target: None,
            spec: build_proposal("analytic", "main"),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-prop"),
            is_check: false,
        },
    )?;
    rev = prop["revision"].as_u64().ok_or("rev")?;
    let prop_id = prop["result"]["proposal_id"]
        .as_str()
        .ok_or("prop_id")?
        .to_string();
    let prop_pkt = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some(&prop_id),
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    let prop_sha = prop_pkt["packet_sha256"]
        .as_str()
        .ok_or("prop_sha")?
        .to_string();
    let prop_art_sha = write_isolated_review_artifact(
        ws.path(),
        "work/reviews/prop-iso.json",
        &json!({
            "decision": "approve",
            "target_id": prop_id,
            "packet_sha256": prop_sha,
            "reviewer_id": "sub-p1",
            "subagent_id": "conv-p1",
            "blocking_objections": []
        }),
    )?;
    rev = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: json!({
                "target_id": prop_id,
                "kind": "proposal",
                "decision": "approve",
                "blocking_objections": [],
                "reviewer": {
                    "id": "sub-p1",
                    "attestation_id": "isolated-same-family:p1",
                    "isolated_subagent": {
                        "host": "antigravity",
                        "model_family": "google",
                        "subagent_id": "conv-p1",
                        "blind_packet_sha256": prop_sha,
                        "artifact_path": "work/reviews/prop-iso.json",
                        "artifact_sha256": prop_art_sha,
                        "author_context_excluded": true
                    }
                },
                "findings": {"statement": "ok"}
            }),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-rv-p1"),
            is_check: false,
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let adm = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "admit",
            target: Some(&prop_id),
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-admit"),
            is_check: false,
        },
    )?;
    rev = adm["revision"].as_u64().ok_or("rev")?;
    let node_id = adm["result"]["node_id"]
        .as_str()
        .ok_or("node_id")?
        .to_string();

    // Checkpoint reviewed by isolated same-family subagent.
    let step_sha = write_reviewed_step_evidence(&attack_root, "main", "step-1")?;
    let ckpt = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "checkpoint",
            target: Some(&node_id),
            spec: json!({
                "kind": "proof",
                "origin": {"kind": "external_result"},
                "obligation_id": "obligation-000001",
                "evidence_digests": [step_sha],
                "intended_outcome": "proof",
                "classification": "analytical",
                "standard": "reviewed",
                "claim": build_contract("main")["original_claim"]
            }),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-ckpt"),
            is_check: false,
        },
    )?;
    rev = ckpt["revision"].as_u64().ok_or("rev")?;
    let ckpt_id = ckpt["result"]["checkpoint_id"]
        .as_str()
        .ok_or("ckpt_id")?
        .to_string();
    let ckpt_pkt = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some(&ckpt_id),
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    let ckpt_sha = ckpt_pkt["packet_sha256"]
        .as_str()
        .ok_or("ckpt_sha")?
        .to_string();
    let ckpt_art_sha = write_isolated_review_artifact(
        ws.path(),
        "work/reviews/ckpt-iso.json",
        &json!({
            "decision": "approve",
            "target_id": ckpt_id,
            "objective_id": "objective-000001",
            "contract_digest": contract_digest,
            "packet_sha256": ckpt_sha,
            "reviewer_id": "sub-c1",
            "subagent_id": "conv-c1",
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
    )?;
    rev = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: json!({
                "target_id": ckpt_id,
                "kind": "result",
                "decision": "approve",
                "blocking_objections": [],
                "reviewer": {
                    "id": "sub-c1",
                    "attestation_id": "isolated-same-family:c1",
                    "isolated_subagent": {
                        "host": "antigravity",
                        "model_family": "google",
                        "subagent_id": "conv-c1",
                        "blind_packet_sha256": ckpt_sha,
                        "artifact_path": "work/reviews/ckpt-iso.json",
                        "artifact_sha256": ckpt_art_sha,
                        "author_context_excluded": true
                    }
                },
                "findings": {"openness": {"outcome": "supported_open"}}
            }),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-rv-c1"),
            is_check: false,
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let acc = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "accept",
            target: Some(&ckpt_id),
            spec: json!({
                "outcome": "proof",
                "classification": "analytical",
                "standard": "reviewed",
                "dependency_ids": []
            }),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-acc"),
            is_check: false,
        },
    )?;
    rev = acc["revision"].as_u64().ok_or("rev")?;
    let acc_id = acc["result"]["acceptance_id"]
        .as_str()
        .ok_or("acc_id")?
        .to_string();

    // Closure reviewed by workspace-attested external route (no explicit `standing` field stored on review).
    let cls_pkt = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review-packet",
            target: None,
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    attest_workspace_review(
        ws.path(),
        &mut ws_rev,
        WorkspaceAttestationInput {
            asg_id: "asg-cls-ext",
            run_id: "run-cls-ext",
            target_id: "objective-000001",
            review_role: "result",
            packet: &cls_pkt,
            contract_digest: &contract_digest,
            output: json!({
                "decision": "approve",
                "findings": {"openness": {"outcome": "supported_open"}}
            }),
        },
    )?;
    rev = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: json!({
                "target_id": "objective-000001",
                "kind": "result",
                "decision": "approve",
                "blocking_objections": [],
                "reviewer": {
                    "id": "rev-asg-cls-ext",
                    "attestation_id": "review-assignment:asg-cls-ext"
                },
                "findings": {"openness": {"outcome": "supported_open"}}
            }),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-rv-cls-ext"),
            is_check: false,
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "complete",
            target: None,
            spec: json!({
                "outcome": "proof",
                "acceptance_ids": [acc_id],
                "deliverables": ["proof.tex"]
            }),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-comp"),
            is_check: false,
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    let status = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "status",
            target: None,
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    // Verified assignment has no explicit `standing` field, yet derived provenance MUST count it as verified_assignment.
    assert_eq!(
        status["review_standings"]["counts"]["verified_assignment"],
        json!(1),
        "verified_assignment must be derived from persisted provenance: {status}"
    );
    assert_eq!(
        status["review_standings"]["counts"]["isolated_same_family_review"],
        json!(2)
    );
    // Closure review standing (verified_assignment / cross_family_attested) MUST stay separate from
    // supporting reviews standing (isolated_same_family_review).
    assert_eq!(
        status["review_standings"]["closure_review_standing"]["standing"],
        json!("verified_assignment")
    );
    assert_eq!(
        status["review_standings"]["closure_review_standing"]["isolation_assurance_tier"],
        json!("harness_constructed_http_wire")
    );
    assert_eq!(
        status["review_standings"]["closure_review_standing"]["independence_standing"],
        json!("single_family_degraded")
    );
    assert_eq!(
        status["review_standings"]["supporting_reviews_standing"]["isolated_same_family_review"],
        json!(2)
    );
    assert_eq!(
        status["review_standings"]["supporting_reviews_standing"]["verified_assignment"],
        json!(0)
    );

    let _ = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "render",
            target: None,
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-render"),
            is_check: false,
        },
    )?;
    let tree_md = fs::read_to_string(attack_root.join("SEARCH_TREE.md"))?;
    assert!(
        tree_md.contains("verified_assignment")
            && tree_md.contains("harness_constructed_http_wire"),
        "SEARCH_TREE.md must show verified_assignment and isolation tier:\n{tree_md}"
    );
    assert!(
        tree_md.contains("Closure review standing")
            && tree_md.contains("Supporting reviews standing"),
        "SEARCH_TREE.md must label closure review standing separately from supporting reviews:\n{tree_md}"
    );
    let guard_status = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "guard-status",
            target: None,
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    assert!(
        guard_status.get("review_standings").is_none(),
        "guard-status must stay minimal without review_standings: {guard_status}"
    );
    Ok(())
}

#[test]
fn openness_minimum_is_validated_and_bound_to_referee_output_on_isolated_and_attested_reviews()
-> TestResult {
    let ws = tempdir()?;
    let mut ws_rev = init_workspace_with_verified_route(ws.path())?;

    // Record one clean fulltext capture, reading, and literature search in the common store.
    let paper_file = ws.path().join("work/paper.txt");
    fs::create_dir_all(ws.path().join("work"))?;
    fs::write(
        &paper_file,
        "Theorem 1: Prior work leaves Q(n) >= 2 open for all n >= 2.\n",
    )?;
    let imp = import_fulltext_file(
        ws.path(),
        "arxiv:2601.00001v1",
        &paper_file,
        &FulltextOrigin {
            saved_by: "tester".to_string(),
            obtained_from: "https://arxiv.org/abs/2601.00001v1".to_string(),
            obtained_at: "2026-12-18T00:00:00Z".to_string(),
            statement: "prior art text".to_string(),
        },
        "imp-1",
        ws_rev,
    )?;
    ws_rev = imp["revision"].as_u64().ok_or("rev")?;
    let source_id = imp["result"]["id"].as_str().ok_or("source_id")?.to_string();
    let text_artifact = imp["result"]["text"].clone();
    let seven_notes = json!({
        "problem": {"status": "present", "text": "Spectral price lower bound for n >= 2."},
        "claims": {"status": "present", "text": "Prior work leaves Q(n) >= 2 open."},
        "assumptions": {"status": "present", "text": "Standard real planar tensor setting."},
        "methods": {"status": "present", "text": "Spectral comparison."},
        "evidence": {"status": "present", "text": "Theorem 1 in fulltext."},
        "limitations": {"status": "present", "text": "Does not settle n >= 2."},
        "relevance": {"status": "present", "text": "Direct prior work on Q(n)."}
    });
    let rd = record_reading(
        ws.path(),
        json!({
            "id": "read-1",
            "version_id": "arxiv:2601.00001v1",
            "source_id": source_id,
            "depth": "fulltext",
            "note": "Read fulltext confirming Q(n) >= 2 remains open.",
            "notes": seven_notes,
            "inspections": [{
                "kind": "fulltext",
                "link": {
                    "version_id": "arxiv:2601.00001v1",
                    "source_id": source_id,
                    "artifact": text_artifact
                },
                "excerpt": "Prior work leaves Q(n) >= 2 open"
            }]
        }),
        ws_rev,
        "rd-1",
    )?;
    ws_rev = rd["revision"].as_u64().ok_or("rev")?;
    let search_rec = record_literature_search(
        ws.path(),
        json!({
            "id": "search-1",
            "profile": "research",
            "purpose": "direct",
            "question": CLAIM_STATEMENT,
            "queries": [CLAIM_STATEMENT],
            "responses": [],
            "captured_at": "2026-12-18T00:00:00Z",
            "coverage": [{"query": CLAIM_STATEMENT, "kind": "complete", "inspected_count": 1}],
            "found_work_ids": ["arxiv:2601.00001v1"],
            "verdict": "novel-confirmed",
            "cited_work_ids": ["arxiv:2601.00001v1"],
            "impact": "Confirms claim remains open.",
            "dispositions": {"arxiv:2601.00001v1": "relevant"},
            "gaps": []
        }),
        ws_rev,
        "srch-1",
    )?;
    ws_rev = search_rec["revision"].as_u64().ok_or("rev")?;

    let snap = ResearchStore::open(ws.path(), false)?.load_snapshot()?;
    let search_digest = snap.records["literature_search"]["search-1"].digest.clone();
    let reading_digest = snap.records["reading"]["read-1"].digest.clone();
    let valid_minimum = json!({
        "schema_version": 2,
        "statement": CLAIM_STATEMENT,
        "neighbours": [],
        "searches": [{"formulation": CLAIM_STATEMENT, "search_digest": search_digest}],
        "reading_digests": [reading_digest],
        "settling_work_id": null
    });

    let attack_root = ws.path().join("attack");
    let init = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "init",
            target: None,
            spec: build_contract("main"),
            workspace_root: Some(ws.path()),
            expected_revision: Some(0),
            request_id: Some("req-init"),
            is_check: false,
        },
    )?;
    let mut rev = init["revision"].as_u64().ok_or("rev")?;
    let contract_digest = init["result"]["contract_digest"]
        .as_str()
        .ok_or("contract_digest")?
        .to_string();
    rev = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "focus",
            target: None,
            spec: json!({"session_id": "antigravity:conv-main", "focus_request_id": "foc-1"}),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-foc"),
            is_check: false,
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    let prop = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "propose",
            target: None,
            spec: build_proposal("analytic", "main"),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-prop"),
            is_check: false,
        },
    )?;
    rev = prop["revision"].as_u64().ok_or("rev")?;
    let prop_id = prop["result"]["proposal_id"]
        .as_str()
        .ok_or("prop_id")?
        .to_string();
    let prop_pkt = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some(&prop_id),
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    attest_workspace_review(
        ws.path(),
        &mut ws_rev,
        WorkspaceAttestationInput {
            asg_id: "asg-prop",
            run_id: "run-prop",
            target_id: &prop_id,
            review_role: "proposal",
            packet: &prop_pkt,
            contract_digest: &contract_digest,
            output: json!({"decision": "approve"}),
        },
    )?;
    rev = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: json!({
                "target_id": prop_id,
                "kind": "proposal",
                "decision": "approve",
                "blocking_objections": [],
                "reviewer": {"id": "rev-asg-prop", "attestation_id": "review-assignment:asg-prop"},
                "findings": {"statement": "ok"}
            }),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-rv-prop"),
            is_check: false,
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let adm = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "admit",
            target: Some(&prop_id),
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-admit"),
            is_check: false,
        },
    )?;
    rev = adm["revision"].as_u64().ok_or("rev")?;
    let node_id = adm["result"]["node_id"]
        .as_str()
        .ok_or("node_id")?
        .to_string();

    let step_sha = write_reviewed_step_evidence(&attack_root, "main", "step-1")?;
    let ckpt = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "checkpoint",
            target: Some(&node_id),
            spec: json!({
                "kind": "proof",
                "origin": {"kind": "external_result"},
                "obligation_id": "obligation-000001",
                "evidence_digests": [step_sha],
                "intended_outcome": "proof",
                "classification": "analytical",
                "standard": "reviewed",
                "claim": build_contract("main")["original_claim"]
            }),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-ckpt"),
            is_check: false,
        },
    )?;
    rev = ckpt["revision"].as_u64().ok_or("rev")?;
    let ckpt_id = ckpt["result"]["checkpoint_id"]
        .as_str()
        .ok_or("ckpt_id")?
        .to_string();
    let ckpt_pkt = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some(&ckpt_id),
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    let ckpt_sha = ckpt_pkt["packet_sha256"]
        .as_str()
        .ok_or("ckpt_sha")?
        .to_string();

    // 1. Submitting a forged `findings.openness.minimum` absent from isolated referee artifact MUST fail.
    let no_min_sha = write_isolated_review_artifact(
        ws.path(),
        "work/reviews/iso-no-min.json",
        &json!({
            "decision": "approve",
            "target_id": ckpt_id,
            "objective_id": "objective-000001",
            "contract_digest": contract_digest,
            "packet_sha256": ckpt_sha,
            "reviewer_id": "sub-o1",
            "subagent_id": "conv-o1",
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
    )?;
    let forged_min_err = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: json!({
                "target_id": ckpt_id,
                "kind": "result",
                "decision": "approve",
                "blocking_objections": [],
                "reviewer": {
                    "id": "sub-o1",
                    "attestation_id": "isolated-same-family:o1",
                    "isolated_subagent": {
                        "host": "antigravity",
                        "model_family": "google",
                        "subagent_id": "conv-o1",
                        "blind_packet_sha256": ckpt_sha,
                        "artifact_path": "work/reviews/iso-no-min.json",
                        "artifact_sha256": no_min_sha,
                        "author_context_excluded": true
                    }
                },
                "findings": {"openness": {"outcome": "supported_open", "minimum": valid_minimum}}
            }),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-forged-min"),
            is_check: false,
        },
    )
    .err()
    .ok_or("forged openness.minimum absent from referee artifact must fail")?;
    assert!(
        forged_min_err.to_string().contains("openness"),
        "expected openness mismatch error, got: {forged_min_err}"
    );

    // 2. Submitting an openness.minimum with an unbound/nonexistent search digest MUST fail against store.
    let bad_min = json!({
        "schema_version": 2,
        "statement": CLAIM_STATEMENT,
        "neighbours": [],
        "searches": [{"formulation": CLAIM_STATEMENT, "search_digest": "f".repeat(64)}],
        "reading_digests": [reading_digest],
        "settling_work_id": null
    });
    let bad_min_sha = write_isolated_review_artifact(
        ws.path(),
        "work/reviews/iso-bad-min.json",
        &json!({
            "decision": "approve",
            "target_id": ckpt_id,
            "objective_id": "objective-000001",
            "contract_digest": contract_digest,
            "packet_sha256": ckpt_sha,
            "reviewer_id": "sub-o2",
            "subagent_id": "conv-o2",
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open", "minimum": bad_min}}
        }),
    )?;
    let bad_store_err = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: json!({
                "target_id": ckpt_id,
                "kind": "result",
                "decision": "approve",
                "blocking_objections": [],
                "reviewer": {
                    "id": "sub-o2",
                    "attestation_id": "isolated-same-family:o2",
                    "isolated_subagent": {
                        "host": "antigravity",
                        "model_family": "google",
                        "subagent_id": "conv-o2",
                        "blind_packet_sha256": ckpt_sha,
                        "artifact_path": "work/reviews/iso-bad-min.json",
                        "artifact_sha256": bad_min_sha,
                        "author_context_excluded": true
                    }
                },
                "findings": {"openness": {"outcome": "supported_open", "minimum": bad_min}}
            }),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-bad-min"),
            is_check: false,
        },
    )
    .err()
    .ok_or("unbound search_digest in openness.minimum must fail")?;
    assert!(
        bad_store_err.to_string().contains("openness_"),
        "expected openness_* error, got: {bad_store_err}"
    );

    // 3. Submitting contradictory settling_work_id on supported_open MUST fail even if echoed by referee.
    let bad_settling = json!({
        "schema_version": 2,
        "statement": CLAIM_STATEMENT,
        "neighbours": [],
        "searches": [{"formulation": CLAIM_STATEMENT, "search_digest": search_digest}],
        "reading_digests": [reading_digest],
        "settling_work_id": "arxiv:2601.00001"
    });
    let bad_set_sha = write_isolated_review_artifact(
        ws.path(),
        "work/reviews/iso-bad-settling.json",
        &json!({
            "decision": "approve",
            "target_id": ckpt_id,
            "objective_id": "objective-000001",
            "contract_digest": contract_digest,
            "packet_sha256": ckpt_sha,
            "reviewer_id": "sub-o3",
            "subagent_id": "conv-o3",
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open", "minimum": bad_settling}}
        }),
    )?;
    assert!(
        execute_search_command(
            &attack_root,
            &SearchCommandRequest {
                command: "review",
                target: None,
                spec: json!({
                    "target_id": ckpt_id,
                    "kind": "result",
                    "decision": "approve",
                    "blocking_objections": [],
                    "reviewer": {
                        "id": "sub-o3",
                        "attestation_id": "isolated-same-family:o3",
                        "isolated_subagent": {
                            "host": "antigravity",
                            "model_family": "google",
                            "subagent_id": "conv-o3",
                            "blind_packet_sha256": ckpt_sha,
                            "artifact_path": "work/reviews/iso-bad-settling.json",
                            "artifact_sha256": bad_set_sha,
                            "author_context_excluded": true
                        }
                    },
                    "findings": {"openness": {"outcome": "supported_open", "minimum": bad_settling}}
                }),
                workspace_root: Some(ws.path()),
                expected_revision: Some(rev),
                request_id: Some("req-bad-settling"),
                is_check: false,
            },
        )
        .is_err(),
        "supported_open with non-null settling_work_id must fail"
    );

    // 3b. Submitting outcome 'already_solved' with null settling_work_id MUST also fail.
    let bad_solved_sha = write_isolated_review_artifact(
        ws.path(),
        "work/reviews/iso-bad-solved.json",
        &json!({
            "decision": "reject",
            "target_id": ckpt_id,
            "objective_id": "objective-000001",
            "contract_digest": contract_digest,
            "packet_sha256": ckpt_sha,
            "reviewer_id": "sub-o3b",
            "subagent_id": "conv-o3b",
            "blocking_objections": ["already solved"],
            "findings": {"openness": {"outcome": "already_solved", "minimum": valid_minimum}}
        }),
    )?;
    let bad_solved_err = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: json!({
                "target_id": ckpt_id,
                "kind": "result",
                "decision": "reject",
                "blocking_objections": ["already solved"],
                "reviewer": {
                    "id": "sub-o3b",
                    "attestation_id": "isolated-same-family:o3b",
                    "isolated_subagent": {
                        "host": "antigravity",
                        "model_family": "google",
                        "subagent_id": "conv-o3b",
                        "blind_packet_sha256": ckpt_sha,
                        "artifact_path": "work/reviews/iso-bad-solved.json",
                        "artifact_sha256": bad_solved_sha,
                        "author_context_excluded": true
                    }
                },
                "findings": {"openness": {"outcome": "already_solved", "minimum": valid_minimum}}
            }),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-bad-solved"),
            is_check: false,
        },
    )
    .err()
    .ok_or("already_solved without settling_work_id must fail")?;
    assert!(
        bad_solved_err
            .to_string()
            .contains("openness_settling_missing"),
        "expected openness_settling_missing, got: {bad_solved_err}"
    );

    // 4. Valid, store-bound, referee-attested openness.minimum succeeds on BOTH isolated and verified-assignment reviews!
    let valid_sha = write_isolated_review_artifact(
        ws.path(),
        "work/reviews/iso-valid-min.json",
        &json!({
            "decision": "approve",
            "target_id": ckpt_id,
            "objective_id": "objective-000001",
            "contract_digest": contract_digest,
            "packet_sha256": ckpt_sha,
            "reviewer_id": "sub-o4",
            "subagent_id": "conv-o4",
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open", "minimum": valid_minimum}}
        }),
    )?;
    rev = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: json!({
                "target_id": ckpt_id,
                "kind": "result",
                "decision": "approve",
                "blocking_objections": [],
                "reviewer": {
                    "id": "sub-o4",
                    "attestation_id": "isolated-same-family:o4",
                    "isolated_subagent": {
                        "host": "antigravity",
                        "model_family": "google",
                        "subagent_id": "conv-o4",
                        "blind_packet_sha256": ckpt_sha,
                        "artifact_path": "work/reviews/iso-valid-min.json",
                        "artifact_sha256": valid_sha,
                        "author_context_excluded": true
                    }
                },
                "findings": {"openness": {"outcome": "supported_open", "minimum": valid_minimum}}
            }),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-valid-iso-min"),
            is_check: false,
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Verified-assignment path must also enforce exact minimum binding (rejecting unattested minimum and accepting attested minimum).
    attest_workspace_review(
        ws.path(),
        &mut ws_rev,
        WorkspaceAttestationInput {
            asg_id: "asg-ckpt-nmin",
            run_id: "run-ckpt-nmin",
            target_id: &ckpt_id,
            review_role: "result",
            packet: &ckpt_pkt,
            contract_digest: &contract_digest,
            output: json!({"decision": "approve", "findings": {"openness": {"outcome": "supported_open"}}}),
        },
    )?;
    assert!(
        execute_search_command(
            &attack_root,
            &SearchCommandRequest {
                command: "review",
                target: None,
                spec: json!({
                    "target_id": ckpt_id,
                    "kind": "result",
                    "decision": "approve",
                    "blocking_objections": [],
                    "reviewer": {"id": "rev-asg-ckpt-nmin", "attestation_id": "review-assignment:asg-ckpt-nmin"},
                    "findings": {"openness": {"outcome": "supported_open", "minimum": valid_minimum}}
                }),
                workspace_root: Some(ws.path()),
                expected_revision: Some(rev),
                request_id: Some("req-ext-forged-min"),
                is_check: false,
            },
        )
        .is_err(),
        "verified assignment must reject submitted openness.minimum absent from attested output"
    );

    attest_workspace_review(
        ws.path(),
        &mut ws_rev,
        WorkspaceAttestationInput {
            asg_id: "asg-ckpt-vmin",
            run_id: "run-ckpt-vmin",
            target_id: &ckpt_id,
            review_role: "result",
            packet: &ckpt_pkt,
            contract_digest: &contract_digest,
            output: json!({
                "decision": "approve",
                "findings": {"openness": {"outcome": "supported_open", "minimum": valid_minimum}}
            }),
        },
    )?;
    let ok_ext = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: json!({
                "target_id": ckpt_id,
                "kind": "result",
                "decision": "approve",
                "blocking_objections": [],
                "reviewer": {"id": "rev-asg-ckpt-vmin", "attestation_id": "review-assignment:asg-ckpt-vmin"},
                "findings": {"openness": {"outcome": "supported_open", "minimum": valid_minimum}}
            }),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-ext-valid-min"),
            is_check: false,
        },
    )?;
    assert!(ok_ext["result"]["review_id"].as_str().is_some());
    assert_eq!(
        ok_ext["result"]["independence_standing"],
        json!("single_family_degraded")
    );
    Ok(())
}

#[test]
fn search_help_documents_isolated_same_family_and_pivot_literature_check() -> TestResult {
    let review_help = format_search_command_help(Some("review"))?;
    let review_text = serde_json::to_string(&review_help)?;
    assert!(
        review_text.contains("isolated-same-family:")
            && review_text.contains("isolated_subagent")
            && review_text.contains("codex|claude|antigravity")
            && review_text.contains("SEARCH.md#isolated-same-family-subagent-reviews"),
        "search help review must document isolated-same-family:<id>, host enum, and artifact contract: {review_help}"
    );
    let pkt_help = format_search_command_help(Some("review-packet"))?;
    let pkt_text = serde_json::to_string(&pkt_help)?;
    assert!(
        pkt_text.contains("objective_id") || pkt_text.contains("closure"),
        "search help review-packet must document default closure target normalization: {pkt_help}"
    );
    let replan_help = format_search_command_help(Some("replan"))?;
    let replan_text = serde_json::to_string(&replan_help)?;
    assert!(
        replan_text.contains("literature_pivot_check"),
        "search help replan must document optional literature_pivot_check: {replan_help}"
    );
    Ok(())
}

#[test]
fn replan_pivot_literature_check_enforces_bounds_preserves_legacy_and_bounds_context() -> TestResult
{
    let ws = tempdir()?;
    let attack_root = ws.path().join("attack");
    let init = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "init",
            target: None,
            spec: build_contract("main"),
            workspace_root: Some(ws.path()),
            expected_revision: Some(0),
            request_id: Some("req-init"),
            is_check: false,
        },
    )?;
    let mut rev = init["revision"].as_u64().ok_or("rev")?;

    // 1. Omitted literature_pivot_check preserves exact historical replan output keys.
    let plain = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "replan",
            target: None,
            spec: json!({"made_progress": true}),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-replan-plain"),
            is_check: false,
        },
    )?;
    rev = plain["revision"].as_u64().ok_or("rev")?;
    let plain_keys: Vec<&String> = plain["result"]
        .as_object()
        .ok_or("plain result obj")?
        .keys()
        .collect();
    assert_eq!(plain_keys, vec!["execution_status", "nonprogress_replans"]);

    // 2. Skipped non-pivot check succeeds and rejects non-empty queries/summary/trigger.
    assert!(
        execute_search_command(
            &attack_root,
            &SearchCommandRequest {
                command: "replan",
                target: None,
                spec: json!({
                    "made_progress": true,
                    "literature_pivot_check": {
                        "status": "skipped",
                        "reason": "same_regime",
                        "external_queries": ["should fail"]
                    }
                }),
                workspace_root: Some(ws.path()),
                expected_revision: Some(rev),
                request_id: Some("req-replan-skip-bad"),
                is_check: false,
            },
        )
        .is_err(),
        "skipped check with non-empty queries must fail"
    );

    let skipped = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "replan",
            target: None,
            spec: json!({
                "made_progress": true,
                "literature_pivot_check": {
                    "status": "skipped",
                    "reason": "same_regime"
                }
            }),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-replan-skip-ok"),
            is_check: false,
        },
    )?;
    rev = skipped["revision"].as_u64().ok_or("rev")?;
    assert_eq!(
        skipped["result"]["literature_pivot_check"]["status"],
        json!("skipped")
    );

    // 3. Budget violations on executed check MUST fail closed.
    let bad_executed_cases = [
        // > 4 external queries
        json!({
            "status": "executed",
            "trigger": "new_subfield",
            "external_queries": ["q1", "q2", "q3", "q4", "q5"],
            "local_extracts": [],
            "citations": ["arxiv:2611.38525"],
            "summary": "Brief finding."
        }),
        // > 2 local extracts
        json!({
            "status": "executed",
            "trigger": "new_obstruction",
            "external_queries": [],
            "local_extracts": ["a.pdf#s1", "b.pdf#s2", "c.pdf#s3"],
            "citations": ["arxiv:2611.38525"],
            "summary": "Brief finding."
        }),
        // 0 queries AND 0 local extracts
        json!({
            "status": "executed",
            "trigger": "post_stall_replan",
            "external_queries": [],
            "local_extracts": [],
            "citations": [],
            "summary": "No check ran."
        }),
        // > 400 words summary
        json!({
            "status": "executed",
            "trigger": "new_subfield",
            "external_queries": ["q1"],
            "local_extracts": [],
            "citations": ["arxiv:2611.38525"],
            "summary": vec!["word"; 401].join(" ")
        }),
        // per-string query > 256 bytes
        json!({
            "status": "executed",
            "trigger": "new_subfield",
            "external_queries": ["q".repeat(257)],
            "local_extracts": [],
            "citations": ["arxiv:2611.38525"],
            "summary": "Brief finding."
        }),
        // escaping note_path
        json!({
            "status": "executed",
            "trigger": "new_subfield",
            "external_queries": ["q1"],
            "local_extracts": [],
            "citations": ["arxiv:2611.38525"],
            "summary": "Brief finding.",
            "note_path": "../escape.md"
        }),
        // unknown field
        json!({
            "status": "executed",
            "trigger": "new_subfield",
            "external_queries": ["q1"],
            "local_extracts": [],
            "citations": ["arxiv:2611.38525"],
            "summary": "Brief finding.",
            "extra_blob": "nope"
        }),
    ];
    for (idx, bad_check) in bad_executed_cases.iter().enumerate() {
        assert!(
            execute_search_command(
                &attack_root,
                &SearchCommandRequest {
                    command: "replan",
                    target: None,
                    spec: json!({"made_progress": true, "literature_pivot_check": bad_check}),
                    workspace_root: Some(ws.path()),
                    expected_revision: Some(rev),
                    request_id: Some(&format!("req-replan-bad-{idx}")),
                    is_check: false,
                },
            )
            .is_err(),
            "invalid executed pivot check case {idx} must be rejected"
        );
    }

    // 4. Valid executed pivot check succeeds, replays idempotently, and bounds strategy-context to latest 5 checks.
    for idx in 1..=6 {
        let spec = json!({
            "made_progress": true,
            "literature_pivot_check": {
                "status": "executed",
                "trigger": "new_subfield",
                "external_queries": [format!("CNF o XOR quadric avoidance phase {idx}"), "stabilizer rank lower bound"],
                "local_extracts": ["arxiv:2611.38525#sec-3"],
                "citations": ["arxiv:2611.38525"],
                "summary": format!("Phase {idx}: known barrier prunes quadratic ansatz; direct theorem applies."),
                "note_path": format!("work/pivot-phase-{idx}.md")
            }
        });
        let resp = execute_search_command(
            &attack_root,
            &SearchCommandRequest {
                command: "replan",
                target: None,
                spec: spec.clone(),
                workspace_root: Some(ws.path()),
                expected_revision: Some(rev),
                request_id: Some(&format!("req-replan-exec-{idx}")),
                is_check: false,
            },
        )?;
        rev = resp["revision"].as_u64().ok_or("rev")?;
        // Idempotent retry returns the same result without mutating revision.
        let retry = execute_search_command(
            &attack_root,
            &SearchCommandRequest {
                command: "replan",
                target: None,
                spec,
                workspace_root: Some(ws.path()),
                expected_revision: Some(rev - 1),
                request_id: Some(&format!("req-replan-exec-{idx}")),
                is_check: false,
            },
        )?;
        assert_eq!(retry["revision"], json!(rev));
    }

    let ctx = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "strategy-context",
            target: None,
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    // Total recorded checks: 1 skipped + 6 executed = 7, projected context bounded to latest 5.
    assert_eq!(ctx["pivot_literature_checks_total"], json!(7));
    assert_eq!(
        ctx["pivot_literature_checks"].as_array().map(Vec::len),
        Some(5),
        "strategy-context must bound projected pivot literature checks to 5: {ctx}"
    );
    let _ = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "render",
            target: None,
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-render"),
            is_check: false,
        },
    )?;
    let tree_md = fs::read_to_string(attack_root.join("SEARCH_TREE.md"))?;
    assert!(
        tree_md.contains("## Pivot Literature Checks"),
        "SEARCH_TREE.md must render recorded pivot literature checks:\n{tree_md}"
    );
    Ok(())
}

#[test]
fn journal_add_supports_optional_pivot_literature_check_while_preserving_legacy_14_key_moves()
-> TestResult {
    let tmp = tempdir()?;
    let root = tmp.path().join("attack");
    init_attack(&root, "phase-pivot", None)?;
    let dir = root.join("phase-pivot");
    fs::write(
        dir.join("problem.json"),
        serde_json::to_vec(&json!({
            "claim": CLAIM_STATEMENT,
            "quadruple": {
                "statement": CLAIM_STATEMENT,
                "stage": "attack",
                "direction": "true",
                "mode": "existence"
            },
            "shape": {"size": "finite"},
            "known": []
        }))?,
    )?;
    fs::write(
        dir.join("preconditions.json"),
        serde_json::to_vec(&json!({
            "strategies": [
                {"name": "alpha-yes", "verdict": "yes", "entries": ["e1"]},
                {"name": "beta-yes", "verdict": "yes", "entries": ["e2"]}
            ]
        }))?,
    )?;
    let _ = plan_attack(&root, "phase-pivot")?;
    fs::write(
        dir.join("ranking.json"),
        serde_json::to_vec(&json!({
            "order": [
                {"strategy": "alpha-yes", "cites": ["shape.size"]},
                {"strategy": "beta-yes", "cites": ["shape.size"]}
            ]
        }))?,
    )?;
    let _ = rank_attack(&root, "phase-pivot")?;
    fs::write(dir.join("study/alpha-yes.md"), "alpha study")?;
    fs::write(dir.join("study/beta-yes.md"), "beta study")?;

    // Move 1: exact legacy 14-key move continues to validate unchanged.
    let m1 = add_journal_move(
        &root,
        "phase-pivot",
        json!({
            "move": 1,
            "pass": 1,
            "walk": "alpha-yes",
            "step_cites": [],
            "costs_paid": [],
            "strategy": "alpha-yes",
            "entry": "e1",
            "trigger_features": ["shape.size"],
            "action": "initial estimate",
            "steps": [],
            "output": "baseline obstruction",
            "failure_signal_fired": false,
            "problem_changed": false,
            "closes": false
        }),
    )?;
    assert!(m1.get("literature_pivot_check").is_none());

    // Unknown 15th key must still be rejected.
    assert!(
        add_journal_move(
            &root,
            "phase-pivot",
            json!({
                "move": 2,
                "pass": 1,
                "walk": "alpha-yes",
                "step_cites": [],
                "costs_paid": [],
                "strategy": "alpha-yes",
                "entry": "e1",
                "trigger_features": ["shape.size"],
                "action": "invalid key test",
                "steps": [],
                "output": "none",
                "failure_signal_fired": false,
                "problem_changed": false,
                "closes": false,
                "unexpected_extra": true
            }),
        )
        .is_err(),
        "unknown extra journal move keys must remain rejected"
    );

    // Move 2: routine continuation with skipped pivot check succeeds.
    let m2 = add_journal_move(
        &root,
        "phase-pivot",
        json!({
            "move": 2,
            "pass": 1,
            "walk": "alpha-yes",
            "step_cites": [],
            "costs_paid": [],
            "strategy": "alpha-yes",
            "entry": "e1",
            "trigger_features": ["shape.size"],
            "action": "continue same regime",
            "steps": [],
            "output": "sharper bound",
            "failure_signal_fired": false,
            "problem_changed": false,
            "closes": false,
            "literature_pivot_check": {
                "status": "skipped",
                "reason": "same_regime"
            }
        }),
    )?;
    assert_eq!(m2["literature_pivot_check"]["status"], json!("skipped"));

    // Move 3: strategy pivot with oversized literature_pivot_check must fail.
    assert!(
        add_journal_move(
            &root,
            "phase-pivot",
            json!({
                "move": 3,
                "pass": 1,
                "walk": "alpha-yes+beta-yes",
                "step_cites": ["shape.size"],
                "costs_paid": [],
                "strategy": "beta-yes",
                "entry": "e2",
                "trigger_features": ["shape.size"],
                "action": "pivot with too many queries",
                "steps": [],
                "output": "none",
                "failure_signal_fired": false,
                "problem_changed": false,
                "closes": false,
                "literature_pivot_check": {
                    "status": "executed",
                    "trigger": "new_subfield",
                    "external_queries": ["q1", "q2", "q3", "q4", "q5"],
                    "local_extracts": [],
                    "citations": [],
                    "summary": "Too many queries."
                }
            }),
        )
        .is_err(),
        "invalid literature_pivot_check on journal move must fail"
    );

    // Move 3: valid executed pivot literature check succeeds and preserves mixed-journal reads.
    let m3 = add_journal_move(
        &root,
        "phase-pivot",
        json!({
            "move": 3,
            "pass": 1,
            "walk": "alpha-yes+beta-yes",
            "step_cites": ["shape.size"],
            "costs_paid": [],
            "strategy": "beta-yes",
            "entry": "e2",
            "trigger_features": ["shape.size"],
            "action": "pivot into stabilizer rank",
            "steps": [],
            "output": "applied barrier theorem",
            "failure_signal_fired": false,
            "problem_changed": false,
            "closes": false,
            "literature_pivot_check": {
                "status": "executed",
                "trigger": "new_subfield",
                "external_queries": ["stabilizer rank Walsh-Hadamard tensor"],
                "local_extracts": ["Adelic-comparison.pdf#sec-B"],
                "citations": ["arxiv:2611.38525"],
                "summary": "Section B gives the exact rank barrier for parity decompositions."
            }
        }),
    )?;
    assert_eq!(m3["literature_pivot_check"]["status"], json!("executed"));

    let budget = compute_attack_budget(&root, "phase-pivot")?;
    assert_eq!(budget["moves_used"], json!(3));
    let status = compute_attack_status(&root, "phase-pivot")?;
    assert_eq!(status["budget"]["moves_used"], json!(3));
    Ok(())
}

#[test]
fn round2_openness_fixes_cover_route_statements_nested_stores_live_recheck_and_legacy_replay()
-> TestResult {
    // 1. Pre-0.95.2 policy_version=2 tree.json carrying a legacy incomplete schema-1 minimum
    //    MUST still replay cleanly on status, next, and render (P1-2).
    let legacy_ws = tempdir()?;
    let legacy_attack = legacy_ws.path().join("attack");
    let leg_init = execute_search_command(
        &legacy_attack,
        &SearchCommandRequest {
            command: "init",
            target: None,
            spec: build_contract("main"),
            workspace_root: Some(legacy_ws.path()),
            expected_revision: Some(0),
            request_id: Some("req-leg-init"),
            is_check: false,
        },
    )?;
    let leg_rev = leg_init["revision"].as_u64().ok_or("rev")?;
    let leg_prop = execute_search_command(
        &legacy_attack,
        &SearchCommandRequest {
            command: "propose",
            target: None,
            spec: build_proposal("spectral", "main"),
            workspace_root: Some(legacy_ws.path()),
            expected_revision: Some(leg_rev),
            request_id: Some("req-leg-prop"),
            is_check: false,
        },
    )?;
    let leg_prop_id = leg_prop["result"]["proposal_id"]
        .as_str()
        .ok_or("prop_id")?
        .to_string();
    let leg_pkt = execute_search_command(
        &legacy_attack,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some(&leg_prop_id),
            spec: json!({}),
            workspace_root: Some(legacy_ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    let leg_pkt_sha = leg_pkt["packet_sha256"]
        .as_str()
        .ok_or("pkt_sha")?
        .to_string();
    // Simulate a pre-0.95.2 policy-v2 review event with an incomplete schema-1 minimum.
    let leg_tree_path = legacy_attack.join(".search/tree.json");
    let mut leg_tree: Value = serde_json::from_slice(&fs::read(&leg_tree_path)?)?;
    let legacy_spec = json!({
        "target_id": leg_prop_id,
        "kind": "proposal",
        "decision": "approve",
        "blocking_objections": [],
        "reviewer": {"id": "legacy-rev", "attestation_id": "local-test"},
        "findings": {
            "openness": {
                "outcome": "supported_open",
                "minimum": {"schema_version": 1, "statement": CLAIM_STATEMENT, "neighbours": [], "searches": []}
            }
        }
    });
    let leg_spec_digest = exactory_core::store::compute_canonical_digest(&legacy_spec)?;
    leg_tree["events"]
        .as_array_mut()
        .ok_or("events")?
        .push(json!({
            "sequence": 3,
            "request_id": "req-leg-rv",
            "kind": "review",
            "payload": {
                "command": "review",
                "target": null,
                "spec": legacy_spec,
                "spec_digest": leg_spec_digest,
                "policy_version": 2,
                "admission": {
                    "standing": "local_unattested_review",
                    "reviewed_packet_sha256": leg_pkt_sha
                },
                "result": {
                    "review_id": "review-000001",
                    "standing": "local_unattested_review"
                }
            }
        }));
    fs::remove_file(&leg_tree_path)?;
    fs::write(&leg_tree_path, serde_json::to_vec(&leg_tree)?)?;
    let leg_status = execute_search_command(
        &legacy_attack,
        &SearchCommandRequest {
            command: "status",
            target: None,
            spec: json!({}),
            workspace_root: Some(legacy_ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    assert_eq!(leg_status["revision"], json!(3));

    // 2. Submitting openness.minimum in a workspace with NO store MUST fail with openness_store_missing.
    let no_store_ws = tempdir()?;
    let no_store_attack = no_store_ws.path().join("attack");
    let ns_init = execute_search_command(
        &no_store_attack,
        &SearchCommandRequest {
            command: "init",
            target: None,
            spec: build_contract("main"),
            workspace_root: Some(no_store_ws.path()),
            expected_revision: Some(0),
            request_id: Some("req-ns-init"),
            is_check: false,
        },
    )?;
    let ns_rev = ns_init["revision"].as_u64().ok_or("rev")?;
    let ns_pkt = execute_search_command(
        &no_store_attack,
        &SearchCommandRequest {
            command: "review-packet",
            target: None,
            spec: json!({}),
            workspace_root: Some(no_store_ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    let ns_sha = ns_pkt["packet_sha256"].as_str().ok_or("sha")?.to_string();
    let ns_min = json!({
        "schema_version": 2,
        "statement": CLAIM_STATEMENT,
        "neighbours": [],
        "searches": [{"formulation": CLAIM_STATEMENT, "search_digest": "a".repeat(64)}],
        "reading_digests": [],
        "settling_work_id": null
    });
    let ns_art_sha = write_isolated_review_artifact(
        no_store_ws.path(),
        "work/reviews/ns.json",
        &json!({
            "decision": "approve",
            "target_id": "objective-000001",
            "packet_sha256": ns_sha,
            "reviewer_id": "sub-ns",
            "subagent_id": "conv-ns",
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open", "minimum": ns_min}}
        }),
    )?;
    let no_store_err = execute_search_command(
        &no_store_attack,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: json!({
                "target_id": "objective-000001",
                "kind": "result",
                "decision": "approve",
                "blocking_objections": [],
                "reviewer": {
                    "id": "sub-ns",
                    "attestation_id": "isolated-same-family:ns-1",
                    "isolated_subagent": {
                        "host": "antigravity",
                        "model_family": "google",
                        "subagent_id": "conv-ns",
                        "blind_packet_sha256": ns_sha,
                        "artifact_path": "work/reviews/ns.json",
                        "artifact_sha256": ns_art_sha,
                        "author_context_excluded": true
                    }
                },
                "findings": {"openness": {"outcome": "supported_open", "minimum": ns_min}}
            }),
            workspace_root: Some(no_store_ws.path()),
            expected_revision: Some(ns_rev),
            request_id: Some("req-ns-rv"),
            is_check: false,
        },
    )
    .err()
    .ok_or("minimum without workspace store must fail")?;
    assert!(
        no_store_err.to_string().contains("openness_store_missing"),
        "expected openness_store_missing, got: {no_store_err}"
    );

    // 3. Nested workspace (store at ws/, attack at ws/nested/deep/attack), route statement binding (P1-4),
    //    ancestor store lookup for isolated reviews (P1-5), bidirectional finding binding + date/evidence
    //    checks + live use-time recheck at accept/complete/audit after post-review source deferral (P1-3).
    let ws = tempdir()?;
    let mut ws_rev = init_workspace_with_verified_route(ws.path())?;
    let paper_file = ws.path().join("work/paper.txt");
    fs::create_dir_all(ws.path().join("work"))?;
    fs::write(
        &paper_file,
        "Theorem 1: Prior work leaves Q(n) >= 2 open for all n >= 2.\n",
    )?;
    let imp = import_fulltext_file(
        ws.path(),
        "arxiv:2601.00002v1",
        &paper_file,
        &FulltextOrigin {
            saved_by: "tester".to_string(),
            obtained_from: "https://arxiv.org/abs/2601.00002v1".to_string(),
            obtained_at: "2026-12-18T00:00:00Z".to_string(),
            statement: "prior art text".to_string(),
        },
        "imp-r2",
        ws_rev,
    )?;
    ws_rev = imp["revision"].as_u64().ok_or("rev")?;
    let source_id = imp["result"]["id"].as_str().ok_or("sid")?.to_string();
    let text_artifact = imp["result"]["text"].clone();
    let seven_notes = json!({
        "problem": {"status": "present", "text": "Spectral price lower bound."},
        "claims": {"status": "present", "text": "Leaves Q(n) >= 2 open."},
        "assumptions": {"status": "present", "text": "Real planar tensors."},
        "methods": {"status": "present", "text": "Spectral comparison."},
        "evidence": {"status": "present", "text": "Theorem 1."},
        "limitations": {"status": "present", "text": "Does not settle n >= 2."},
        "relevance": {"status": "present", "text": "Direct prior work."}
    });
    ws_rev = record_reading(
        ws.path(),
        json!({
            "id": "read-r2",
            "version_id": "arxiv:2601.00002v1",
            "source_id": source_id,
            "depth": "fulltext",
            "note": "Read fulltext confirming Q(n) >= 2 remains open.",
            "notes": seven_notes,
            "inspections": [{
                "kind": "fulltext",
                "link": {
                    "version_id": "arxiv:2601.00002v1",
                    "source_id": source_id,
                    "artifact": text_artifact
                },
                "excerpt": "Prior work leaves Q(n) >= 2 open"
            }]
        }),
        ws_rev,
        "rd-r2",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    ws_rev = record_literature_search(
        ws.path(),
        json!({
            "id": "search-r2",
            "profile": "research",
            "purpose": "direct",
            "question": CLAIM_STATEMENT,
            "queries": [CLAIM_STATEMENT],
            "responses": [],
            "captured_at": "2026-12-18T00:00:00Z",
            "coverage": [{"query": CLAIM_STATEMENT, "kind": "complete", "inspected_count": 1}],
            "found_work_ids": ["arxiv:2601.00002v1"],
            "verdict": "novel-confirmed",
            "cited_work_ids": ["arxiv:2601.00002v1"],
            "impact": "Confirms open.",
            "dispositions": {"arxiv:2601.00002v1": "relevant"},
            "gaps": []
        }),
        ws_rev,
        "srch-r2",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    let snap = ResearchStore::open(ws.path(), false)?.load_snapshot()?;
    let search_digest = snap.records["literature_search"]["search-r2"]
        .digest
        .clone();
    let reading_digest = snap.records["reading"]["read-r2"].digest.clone();
    let valid_min = json!({
        "schema_version": 2,
        "statement": CLAIM_STATEMENT,
        "neighbours": [],
        "searches": [{"formulation": CLAIM_STATEMENT, "search_digest": search_digest}],
        "reading_digests": [reading_digest],
        "settling_work_id": null
    });

    let nested_ws = ws.path().join("nested/deep");
    let attack_root = nested_ws.join("attack");
    fs::create_dir_all(&nested_ws)?;
    let init = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "init",
            target: None,
            spec: build_contract("main"),
            workspace_root: Some(&nested_ws),
            expected_revision: Some(0),
            request_id: Some("req-r2-init"),
            is_check: false,
        },
    )?;
    let mut rev = init["revision"].as_u64().ok_or("rev")?;
    let contract_digest = init["result"]["contract_digest"]
        .as_str()
        .ok_or("cd")?
        .to_string();
    rev = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "focus",
            target: None,
            spec: json!({"session_id": "antigravity:conv-r2", "focus_request_id": "foc-r2"}),
            workspace_root: Some(&nested_ws),
            expected_revision: Some(rev),
            request_id: Some("req-r2-foc"),
            is_check: false,
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Propose an auxiliary lemma to allocate obligation-000002, then propose main with a route
    // whose conclusion is "obligation-000001".
    let mut aux_prop_spec = build_proposal("analytic", "aux");
    aux_prop_spec["claim"] = json!({
        "statement": "Auxiliary lemma P holds for all n >= 2.",
        "quantifiers": ["forall n >= 2"],
        "assumption_ids": ["A1"],
        "proof_policy": "reviewed",
        "scope": {"kind": "named", "name": "aux_lemma"}
    });
    rev = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "propose",
            target: None,
            spec: aux_prop_spec,
            workspace_root: Some(&nested_ws),
            expected_revision: Some(rev),
            request_id: Some("req-r2-aux-prop"),
            is_check: false,
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let mut prop_spec = build_proposal("analytic", "main");
    prop_spec["route"] = json!({
        "conclusion": "obligation-000001",
        "premises": ["obligation-000002"]
    });
    let prop = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "propose",
            target: None,
            spec: prop_spec,
            workspace_root: Some(&nested_ws),
            expected_revision: Some(rev),
            request_id: Some("req-r2-prop"),
            is_check: false,
        },
    )?;
    rev = prop["revision"].as_u64().ok_or("rev")?;
    let prop_id = prop["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    let route_id = "route-000001";

    // P1-4: Route review with mismatched statement in openness.minimum MUST fail with openness_statement_mismatch.
    let route_pkt = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some(route_id),
            spec: json!({}),
            workspace_root: Some(&nested_ws),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    let route_sha = route_pkt["packet_sha256"]
        .as_str()
        .ok_or("rsha")?
        .to_string();
    let wrong_stmt_min = json!({
        "schema_version": 2,
        "statement": "Unrelated statement that does not match obligation-000001.",
        "neighbours": [],
        "searches": [{"formulation": "Unrelated statement that does not match obligation-000001.", "search_digest": search_digest}],
        "reading_digests": [reading_digest],
        "settling_work_id": null
    });
    let route_art_sha = write_isolated_review_artifact(
        &nested_ws,
        "work/reviews/route-bad.json",
        &json!({
            "decision": "approve",
            "target_id": route_id,
            "packet_sha256": route_sha,
            "reviewer_id": "sub-rt",
            "subagent_id": "conv-rt",
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open", "minimum": wrong_stmt_min}}
        }),
    )?;
    let route_err = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: json!({
                "target_id": route_id,
                "kind": "result",
                "decision": "approve",
                "blocking_objections": [],
                "reviewer": {
                    "id": "sub-rt",
                    "attestation_id": "isolated-same-family:rt-1",
                    "isolated_subagent": {
                        "host": "antigravity",
                        "model_family": "google",
                        "subagent_id": "conv-rt",
                        "blind_packet_sha256": route_sha,
                        "artifact_path": "work/reviews/route-bad.json",
                        "artifact_sha256": route_art_sha,
                        "author_context_excluded": true
                    }
                },
                "findings": {"openness": {"outcome": "supported_open", "minimum": wrong_stmt_min}}
            }),
            workspace_root: Some(&nested_ws),
            expected_revision: Some(rev),
            request_id: Some("req-r2-rt-bad"),
            is_check: false,
        },
    )
    .err()
    .ok_or("route review with unrelated statement minimum must fail")?;
    assert!(
        route_err
            .to_string()
            .contains("openness_statement_mismatch"),
        "expected openness_statement_mismatch on route review, got: {route_err}"
    );

    // P1-5: Nested isolated review with fake search_digest MUST still resolve ancestor store at ws/ and reject.
    let fake_nested_min = json!({
        "schema_version": 2,
        "statement": CLAIM_STATEMENT,
        "neighbours": [],
        "searches": [{"formulation": CLAIM_STATEMENT, "search_digest": "e".repeat(64)}],
        "reading_digests": [reading_digest],
        "settling_work_id": null
    });
    let fake_rt_sha = write_isolated_review_artifact(
        &nested_ws,
        "work/reviews/route-fake.json",
        &json!({
            "decision": "approve",
            "target_id": route_id,
            "packet_sha256": route_sha,
            "reviewer_id": "sub-rt2",
            "subagent_id": "conv-rt2",
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open", "minimum": fake_nested_min}}
        }),
    )?;
    let nested_err = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: json!({
                "target_id": route_id,
                "kind": "result",
                "decision": "approve",
                "blocking_objections": [],
                "reviewer": {
                    "id": "sub-rt2",
                    "attestation_id": "isolated-same-family:rt-2",
                    "isolated_subagent": {
                        "host": "antigravity",
                        "model_family": "google",
                        "subagent_id": "conv-rt2",
                        "blind_packet_sha256": route_sha,
                        "artifact_path": "work/reviews/route-fake.json",
                        "artifact_sha256": fake_rt_sha,
                        "author_context_excluded": true
                    }
                },
                "findings": {"openness": {"outcome": "supported_open", "minimum": fake_nested_min}}
            }),
            workspace_root: Some(&nested_ws),
            expected_revision: Some(rev),
            request_id: Some("req-r2-rt-fake"),
            is_check: false,
        },
    )
    .err()
    .ok_or("nested isolated review must validate against ancestor store")?;
    assert!(
        nested_err.to_string().contains("openness_search_missing"),
        "expected openness_search_missing from ancestor store, got: {nested_err}"
    );

    // P1-3: Early searched_at date, missing evidence digest, and bidirectional stripping of referee minimum MUST fail.
    let prop_pkt = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some(&prop_id),
            spec: json!({}),
            workspace_root: Some(&nested_ws),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    let prop_sha = prop_pkt["packet_sha256"]
        .as_str()
        .ok_or("psha")?
        .to_string();
    let prop_art_sha = write_isolated_review_artifact(
        &nested_ws,
        "work/reviews/prop-r2.json",
        &json!({
            "decision": "approve",
            "target_id": prop_id,
            "packet_sha256": prop_sha,
            "reviewer_id": "sub-p-r2",
            "subagent_id": "conv-p-r2",
            "blocking_objections": []
        }),
    )?;
    rev = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: json!({
                "target_id": prop_id,
                "kind": "proposal",
                "decision": "approve",
                "blocking_objections": [],
                "reviewer": {
                    "id": "sub-p-r2",
                    "attestation_id": "isolated-same-family:p-r2",
                    "isolated_subagent": {
                        "host": "antigravity",
                        "model_family": "google",
                        "subagent_id": "conv-p-r2",
                        "blind_packet_sha256": prop_sha,
                        "artifact_path": "work/reviews/prop-r2.json",
                        "artifact_sha256": prop_art_sha,
                        "author_context_excluded": true
                    }
                },
                "findings": {"statement": "ok"}
            }),
            workspace_root: Some(&nested_ws),
            expected_revision: Some(rev),
            request_id: Some("req-r2-rv-prop"),
            is_check: false,
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let adm = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "admit",
            target: Some(&prop_id),
            spec: json!({}),
            workspace_root: Some(&nested_ws),
            expected_revision: Some(rev),
            request_id: Some("req-r2-admit"),
            is_check: false,
        },
    )?;
    rev = adm["revision"].as_u64().ok_or("rev")?;
    let node_id = adm["result"]["node_id"].as_str().ok_or("nid")?.to_string();
    let step_sha = write_reviewed_step_evidence(&attack_root, "main", "step-1")?;
    let ckpt = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "checkpoint",
            target: Some(&node_id),
            spec: json!({
                "kind": "proof",
                "origin": {"kind": "external_result"},
                "obligation_id": "obligation-000001",
                "evidence_digests": [step_sha],
                "intended_outcome": "proof",
                "classification": "analytical",
                "standard": "reviewed",
                "claim": build_contract("main")["original_claim"]
            }),
            workspace_root: Some(&nested_ws),
            expected_revision: Some(rev),
            request_id: Some("req-r2-ckpt"),
            is_check: false,
        },
    )?;
    rev = ckpt["revision"].as_u64().ok_or("rev")?;
    let ckpt_id = ckpt["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();
    let ckpt_pkt = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some(&ckpt_id),
            spec: json!({}),
            workspace_root: Some(&nested_ws),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    let ckpt_sha = ckpt_pkt["packet_sha256"]
        .as_str()
        .ok_or("csha")?
        .to_string();

    // Early searched_at date (2026-12-01 < captured_at 2026-12-18) MUST fail with openness_search_date.
    let early_art_sha = write_isolated_review_artifact(
        &nested_ws,
        "work/reviews/ckpt-early.json",
        &json!({
            "decision": "approve",
            "target_id": ckpt_id,
            "objective_id": "objective-000001",
            "contract_digest": contract_digest,
            "packet_sha256": ckpt_sha,
            "reviewer_id": "sub-early",
            "subagent_id": "conv-early",
            "blocking_objections": [],
            "findings": {
                "openness": {
                    "outcome": "supported_open",
                    "searched_at": "2026-12-01",
                    "evidence": [search_digest, reading_digest],
                    "minimum": valid_min
                }
            }
        }),
    )?;
    let early_err = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: json!({
                "target_id": ckpt_id,
                "kind": "result",
                "decision": "approve",
                "blocking_objections": [],
                "reviewer": {
                    "id": "sub-early",
                    "attestation_id": "isolated-same-family:early-1",
                    "isolated_subagent": {
                        "host": "antigravity",
                        "model_family": "google",
                        "subagent_id": "conv-early",
                        "blind_packet_sha256": ckpt_sha,
                        "artifact_path": "work/reviews/ckpt-early.json",
                        "artifact_sha256": early_art_sha,
                        "author_context_excluded": true
                    }
                },
                "findings": {
                    "openness": {
                        "outcome": "supported_open",
                        "searched_at": "2026-12-01",
                        "evidence": [search_digest, reading_digest],
                        "minimum": valid_min
                    }
                }
            }),
            workspace_root: Some(&nested_ws),
            expected_revision: Some(rev),
            request_id: Some("req-r2-early"),
            is_check: false,
        },
    )
    .err()
    .ok_or("early searched_at must fail")?;
    assert!(
        early_err.to_string().contains("openness_search_date"),
        "expected openness_search_date, got: {early_err}"
    );

    // Stripping referee-attested minimum on submission MUST fail bidirectionally.
    let strip_err = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: json!({
                "target_id": ckpt_id,
                "kind": "result",
                "decision": "approve",
                "blocking_objections": [],
                "reviewer": {
                    "id": "sub-early",
                    "attestation_id": "isolated-same-family:strip-1",
                    "isolated_subagent": {
                        "host": "antigravity",
                        "model_family": "google",
                        "subagent_id": "conv-early",
                        "blind_packet_sha256": ckpt_sha,
                        "artifact_path": "work/reviews/ckpt-early.json",
                        "artifact_sha256": early_art_sha,
                        "author_context_excluded": true
                    }
                },
                "findings": {"openness": {"outcome": "supported_open"}}
            }),
            workspace_root: Some(&nested_ws),
            expected_revision: Some(rev),
            request_id: Some("req-r2-strip"),
            is_check: false,
        },
    )
    .err()
    .ok_or("stripping referee minimum must fail")?;
    assert!(
        strip_err.to_string().contains("openness_mismatch"),
        "expected openness_mismatch when stripping referee minimum, got: {strip_err}"
    );

    // Record valid checkpoint review with full bound finding (minimum + evidence + searched_at).
    let good_openness = json!({
        "outcome": "supported_open",
        "searched_at": "2026-12-18",
        "evidence": [search_digest, reading_digest],
        "minimum": valid_min
    });
    let good_art_sha = write_isolated_review_artifact(
        &nested_ws,
        "work/reviews/ckpt-good.json",
        &json!({
            "decision": "approve",
            "target_id": ckpt_id,
            "objective_id": "objective-000001",
            "contract_digest": contract_digest,
            "packet_sha256": ckpt_sha,
            "reviewer_id": "sub-good",
            "subagent_id": "conv-good",
            "blocking_objections": [],
            "findings": {"openness": good_openness}
        }),
    )?;
    rev = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: json!({
                "target_id": ckpt_id,
                "kind": "result",
                "decision": "approve",
                "blocking_objections": [],
                "reviewer": {
                    "id": "sub-good",
                    "attestation_id": "isolated-same-family:good-1",
                    "isolated_subagent": {
                        "host": "antigravity",
                        "model_family": "google",
                        "subagent_id": "conv-good",
                        "blind_packet_sha256": ckpt_sha,
                        "artifact_path": "work/reviews/ckpt-good.json",
                        "artifact_sha256": good_art_sha,
                        "author_context_excluded": true
                    }
                },
                "findings": {"openness": good_openness}
            }),
            workspace_root: Some(&nested_ws),
            expected_revision: Some(rev),
            request_id: Some("req-r2-good"),
            is_check: false,
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Accept and complete cleanly with verified OpennessMinimum (checking openness_minimum_verified == true).
    let acc = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "accept",
            target: Some(&ckpt_id),
            spec: json!({
                "outcome": "proof",
                "classification": "analytical",
                "standard": "reviewed",
                "dependency_ids": []
            }),
            workspace_root: Some(&nested_ws),
            expected_revision: Some(rev),
            request_id: Some("req-r2-acc"),
            is_check: false,
        },
    )?;
    rev = acc["revision"].as_u64().ok_or("rev")?;
    let acc_id = acc["result"]["acceptance_id"]
        .as_str()
        .ok_or("aid")?
        .to_string();

    let cls_pkt = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review-packet",
            target: None,
            spec: json!({}),
            workspace_root: Some(&nested_ws),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    let cls_sha = cls_pkt["packet_sha256"]
        .as_str()
        .ok_or("clssha")?
        .to_string();
    let cls_art_sha = write_isolated_review_artifact(
        &nested_ws,
        "work/reviews/cls-good.json",
        &json!({
            "decision": "approve",
            "target_id": "objective-000001",
            "objective_id": "objective-000001",
            "contract_digest": contract_digest,
            "packet_sha256": cls_sha,
            "reviewer_id": "sub-cls-good",
            "subagent_id": "conv-cls-good",
            "blocking_objections": [],
            "findings": {"openness": good_openness}
        }),
    )?;
    rev = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: json!({
                "target_id": "objective-000001",
                "kind": "result",
                "decision": "approve",
                "blocking_objections": [],
                "reviewer": {
                    "id": "sub-cls-good",
                    "attestation_id": "isolated-same-family:cls-good-1",
                    "isolated_subagent": {
                        "host": "antigravity",
                        "model_family": "google",
                        "subagent_id": "conv-cls-good",
                        "blind_packet_sha256": cls_sha,
                        "artifact_path": "work/reviews/cls-good.json",
                        "artifact_sha256": cls_art_sha,
                        "author_context_excluded": true
                    }
                },
                "findings": {"openness": good_openness}
            }),
            workspace_root: Some(&nested_ws),
            expected_revision: Some(rev),
            request_id: Some("req-r2-cls-rv"),
            is_check: false,
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "complete",
            target: None,
            spec: json!({
                "outcome": "proof",
                "acceptance_ids": [acc_id],
                "deliverables": ["proof.tex"]
            }),
            workspace_root: Some(&nested_ws),
            expected_revision: Some(rev),
            request_id: Some("req-r2-comp"),
            is_check: false,
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let status_good = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "status",
            target: None,
            spec: json!({}),
            workspace_root: Some(&nested_ws),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    assert_eq!(
        status_good["review_standings"]["closure_review_standing"]["openness_minimum_verified"],
        json!(true)
    );

    // Now defer the bound source in the ancestor store AFTER completion and verify live audit catches openness_minimum_stale!
    let store_for_defer = ResearchStore::open(ws.path(), false)?;
    let defer_arts = store_for_defer.build_artifact_store();
    let auth_ref = defer_arts.put_bytes(b"owner authorized deferral", "text/plain")?;
    let ev_ref = defer_arts.put_bytes(b"mirror unavailable", "text/plain")?;
    let _ = defer_source(
        ws.path(),
        json!({
            "id": "defer-r2",
            "profile": "research",
            "version_id": "arxiv:2601.00002v1",
            "reason": "paywall_or_recheck",
            "authorization": auth_ref,
            "acquisition_evidence": [ev_ref],
            "dependent_claims": ["c1"],
            "continuing_work": ["c2"]
        }),
        ws_rev,
        "req-defer-r2",
    )?;
    let audit_after_defer = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "audit",
            target: None,
            spec: json!({}),
            workspace_root: Some(&nested_ws),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    let audit_findings = audit_after_defer["findings"]
        .as_array()
        .ok_or("audit findings")?;
    assert!(
        audit_findings
            .iter()
            .any(|f| f["code"].as_str() == Some("openness_minimum_stale")),
        "audit must flag openness_minimum_stale after post-review source deferral: {audit_after_defer}"
    );
    // And attempting a fresh accept on the checkpoint after deferral MUST fail closed at use time!
    assert!(
        execute_search_command(
            &attack_root,
            &SearchCommandRequest {
                command: "accept",
                target: Some(&ckpt_id),
                spec: json!({
                    "outcome": "proof",
                    "classification": "analytical",
                    "standard": "reviewed",
                    "dependency_ids": []
                }),
                workspace_root: Some(&nested_ws),
                expected_revision: Some(rev),
                request_id: Some("req-r2-acc-stale"),
                is_check: false,
            },
        )
        .is_err(),
        "accept must fail closed after post-review source deferral invalidates bound openness.minimum"
    );
    Ok(())
}
