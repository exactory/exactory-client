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
            "problem": exactory_core::fs_atomic::compute_sha256_hex(b"Problem statement and assumptions"),
            "novelty": exactory_core::fs_atomic::compute_sha256_hex(b"Novelty compared with prior results"),
            "strategies": [{"method": method, "digest": exactory_core::fs_atomic::compute_sha256_hex(b"Strategy and proof obligations")}]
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
    seed_study_blobs(&attack_root)?;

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
    seed_study_blobs(&attack_root)?;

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
    seed_study_blobs(&attack_root)?;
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

    let valid_openness = json!({
        "outcome": "supported_open",
        "searched_at": "2026-12-18",
        "evidence": [search_digest, reading_digest],
        "minimum": valid_minimum
    });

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
                "findings": {"openness": valid_openness}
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
    let bad_min_openness = json!({
        "outcome": "supported_open",
        "searched_at": "2026-12-18",
        "evidence": ["f".repeat(64), reading_digest],
        "minimum": bad_min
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
            "findings": {"openness": bad_min_openness}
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
                "findings": {"openness": bad_min_openness}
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
    let bad_settling_openness = json!({
        "outcome": "supported_open",
        "searched_at": "2026-12-18",
        "evidence": [search_digest, reading_digest],
        "minimum": bad_settling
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
            "findings": {"openness": bad_settling_openness}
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
                    "findings": {"openness": bad_settling_openness}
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
    let bad_solved_openness = json!({
        "outcome": "already_solved",
        "searched_at": "2026-12-18",
        "evidence": [search_digest, reading_digest],
        "minimum": valid_minimum
    });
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
            "findings": {"openness": bad_solved_openness}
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
                "findings": {"openness": bad_solved_openness}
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
            "findings": {"openness": valid_openness}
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
                "findings": {"openness": valid_openness}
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
                    "findings": {"openness": valid_openness}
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
                "findings": {"openness": valid_openness}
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
                "findings": {"openness": valid_openness}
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
    seed_study_blobs(&attack_root)?;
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
    seed_study_blobs(&legacy_attack)?;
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
    for event in leg_tree["events"].as_array_mut().ok_or("legacy events")? {
        event["payload"]["policy_version"] = json!(2);
        event["payload"]
            .as_object_mut()
            .ok_or("legacy payload")?
            .remove("admission");
    }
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
    seed_study_blobs(&attack_root)?;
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
    let fake_nested_openness = json!({
        "outcome": "supported_open",
        "searched_at": "2026-12-18",
        "evidence": ["e".repeat(64), reading_digest],
        "minimum": fake_nested_min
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
            "findings": {"openness": fake_nested_openness}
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
                "findings": {"openness": fake_nested_openness}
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

    // Accept and complete cleanly with verified OpennessMinimum (checking openness_minimum_standing).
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
        status_good["review_standings"]["closure_review_standing"]["openness_minimum_standing"],
        json!("store_validated_current")
    );
    // Copying this untouched 0.95.2 completed tree to a standalone dir without any ancestor store
    // MUST report `store_validated_at_admission_store_unavailable`.
    let detached_td = tempdir()?;
    let detached_attack = detached_td.path().join("detached-attack");
    fs::create_dir_all(detached_attack.join(".search"))?;
    fs::copy(
        attack_root.join(".search/tree.json"),
        detached_attack.join(".search/tree.json"),
    )?;
    let status_detached = execute_search_command(
        &detached_attack,
        &SearchCommandRequest {
            command: "status",
            target: None,
            spec: json!({}),
            workspace_root: Some(detached_td.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    assert_eq!(
        status_detached["review_standings"]["closure_review_standing"]["openness_minimum_standing"],
        json!("store_validated_at_admission_store_unavailable")
    );

    // Now defer the bound source in the ancestor store AFTER completion and verify live status + audit catch staleness!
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
    let status_after_defer = execute_search_command(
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
        status_after_defer["review_standings"]["closure_review_standing"]["openness_minimum_standing"],
        json!("stale_against_live_store")
    );
    let _ = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "render",
            target: None,
            spec: json!({}),
            workspace_root: Some(&nested_ws),
            expected_revision: Some(rev),
            request_id: Some("req-r2-render-stale"),
            is_check: false,
        },
    )?;
    let rendered_summary = fs::read_to_string(nested_ws.join("final/math/SUMMARY.md"))?;
    assert!(
        rendered_summary.contains("stale_against_live_store"),
        "rendered SUMMARY.md must surface stale_against_live_store: {rendered_summary}"
    );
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
                expected_revision: Some(rev + 1),
                request_id: Some("req-r2-acc-stale"),
                is_check: false,
            },
        )
        .is_err(),
        "accept must fail closed after post-review source deferral invalidates bound openness.minimum"
    );
    Ok(())
}

#[test]
fn round3_openness_standing_conflicts_dates_open_audit_route_proposal_and_delivery() -> TestResult {
    // 1. P1-1: Historical pre-0.95.2 closure with unvalidated findings.openness.minimum MUST report
    // `unvalidated_historical_minimum` (never `store_validated_current`), and external spoofing of
    // `openness_minimum_standing` MUST be rejected.
    let hist_td = tempdir()?;
    let hist_attack = hist_td.path().join("hist-attack");
    seed_study_blobs(&hist_attack)?;
    let hist_search = hist_attack.join(".search");
    fs::create_dir_all(&hist_search)?;
    let hist_contract = build_contract("main");
    let hist_init = execute_search_command(
        &hist_attack,
        &SearchCommandRequest {
            command: "init",
            target: None,
            spec: hist_contract.clone(),
            workspace_root: Some(hist_td.path()),
            expected_revision: Some(0),
            request_id: Some("req-h-init"),
            is_check: false,
        },
    )?;
    let mut hist_rev = hist_init["revision"].as_u64().ok_or("rev")?;
    let hist_cd = hist_init["result"]["contract_digest"]
        .as_str()
        .ok_or("cd")?
        .to_string();
    hist_rev = execute_search_command(
        &hist_attack,
        &SearchCommandRequest {
            command: "focus",
            target: None,
            spec: json!({"session_id": "antigravity:hist", "focus_request_id": "foc-h"}),
            workspace_root: Some(hist_td.path()),
            expected_revision: Some(hist_rev),
            request_id: Some("req-h-foc"),
            is_check: false,
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let hist_prop = execute_search_command(
        &hist_attack,
        &SearchCommandRequest {
            command: "propose",
            target: None,
            spec: build_proposal("analytic", "main"),
            workspace_root: Some(hist_td.path()),
            expected_revision: Some(hist_rev),
            request_id: Some("req-h-prop"),
            is_check: false,
        },
    )?;
    hist_rev = hist_prop["revision"].as_u64().ok_or("rev")?;
    let hist_prop_id = hist_prop["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    // Spoofing reserved `openness_minimum_standing` in external spec must be rejected.
    let spoof_err = execute_search_command(
        &hist_attack,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: json!({
                "target_id": hist_prop_id,
                "kind": "proposal",
                "decision": "approve",
                "blocking_objections": [],
                "openness_minimum_standing": "store_validated_at_admission",
                "reviewer": {"id": "local-rev", "attestation_id": "local-unattested:1"},
                "findings": {"statement": "ok"}
            }),
            workspace_root: None,
            expected_revision: Some(hist_rev),
            request_id: Some("req-h-spoof"),
            is_check: false,
        },
    )
    .err()
    .ok_or("spoofing openness_minimum_standing must fail")?;
    assert!(
        spoof_err.to_string().contains("reserved"),
        "expected reserved field rejection, got: {spoof_err}"
    );
    hist_rev = execute_search_command(
        &hist_attack,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: json!({
                "target_id": hist_prop_id,
                "kind": "proposal",
                "decision": "approve",
                "blocking_objections": [],
                "reviewer": {"id": "local-rev", "attestation_id": "local-unattested:1"},
                "findings": {"statement": "ok"}
            }),
            workspace_root: None,
            expected_revision: Some(hist_rev),
            request_id: Some("req-h-rv-prop"),
            is_check: false,
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let hist_adm = execute_search_command(
        &hist_attack,
        &SearchCommandRequest {
            command: "admit",
            target: Some(&hist_prop_id),
            spec: json!({}),
            workspace_root: None,
            expected_revision: Some(hist_rev),
            request_id: Some("req-h-adm"),
            is_check: false,
        },
    )?;
    hist_rev = hist_adm["revision"].as_u64().ok_or("rev")?;
    let hist_nid = hist_adm["result"]["node_id"]
        .as_str()
        .ok_or("nid")?
        .to_string();
    let hist_step = write_reviewed_step_evidence(&hist_attack, "main", "step-1")?;
    let hist_ckpt = execute_search_command(
        &hist_attack,
        &SearchCommandRequest {
            command: "checkpoint",
            target: Some(&hist_nid),
            spec: json!({
                "kind": "proof",
                "origin": {"kind": "external_result"},
                "obligation_id": "obligation-000001",
                "evidence_digests": [hist_step],
                "intended_outcome": "proof",
                "classification": "analytical",
                "standard": "reviewed",
                "claim": hist_contract["original_claim"]
            }),
            workspace_root: None,
            expected_revision: Some(hist_rev),
            request_id: Some("req-h-ckpt"),
            is_check: false,
        },
    )?;
    hist_rev = hist_ckpt["revision"].as_u64().ok_or("rev")?;
    let hist_ckpt_id = hist_ckpt["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();
    hist_rev = execute_search_command(
        &hist_attack,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: json!({
                "target_id": hist_ckpt_id,
                "kind": "result",
                "decision": "approve",
                "blocking_objections": [],
                "reviewer": {"id": "local-rev", "attestation_id": "local-unattested:2"},
                "findings": {"openness": {"outcome": "supported_open"}}
            }),
            workspace_root: None,
            expected_revision: Some(hist_rev),
            request_id: Some("req-h-rv-ckpt"),
            is_check: false,
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let hist_acc = execute_search_command(
        &hist_attack,
        &SearchCommandRequest {
            command: "accept",
            target: Some(&hist_ckpt_id),
            spec: json!({
                "outcome": "proof",
                "classification": "analytical",
                "standard": "reviewed",
                "dependency_ids": []
            }),
            workspace_root: None,
            expected_revision: Some(hist_rev),
            request_id: Some("req-h-acc"),
            is_check: false,
        },
    )?;
    hist_rev = hist_acc["revision"].as_u64().ok_or("rev")?;
    let hist_acc_id = hist_acc["result"]["acceptance_id"]
        .as_str()
        .ok_or("aid")?
        .to_string();
    hist_rev = execute_search_command(
        &hist_attack,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: json!({
                "target_id": "objective-000001",
                "kind": "result",
                "decision": "approve",
                "blocking_objections": [],
                "reviewer": {"id": "local-rev", "attestation_id": "local-unattested:3"},
                "findings": {"openness": {"outcome": "supported_open"}}
            }),
            workspace_root: None,
            expected_revision: Some(hist_rev),
            request_id: Some("req-h-rv-cls"),
            is_check: false,
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let _ = execute_search_command(
        &hist_attack,
        &SearchCommandRequest {
            command: "complete",
            target: None,
            spec: json!({
                "outcome": "proof",
                "acceptance_ids": [hist_acc_id],
                "deliverables": ["proof.tex"]
            }),
            workspace_root: None,
            expected_revision: Some(hist_rev),
            request_id: Some("req-h-comp"),
            is_check: false,
        },
    )?;
    let status_omitted = execute_search_command(
        &hist_attack,
        &SearchCommandRequest {
            command: "status",
            target: None,
            spec: json!({}),
            workspace_root: Some(hist_td.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    assert_eq!(
        status_omitted["review_standings"]["closure_review_standing"]["openness_minimum_standing"],
        json!("omitted")
    );
    // Inject a pre-0.95.2 unvalidated findings.openness.minimum (no admission receipt) into the committed closure review event.
    let hist_tree_path = hist_search.join("tree.json");
    let mut hist_doc: Value = serde_json::from_str(&fs::read_to_string(&hist_tree_path)?)?;
    if let Some(evs) = hist_doc["events"].as_array_mut() {
        let legacy_min = json!({
            "schema_version": 1,
            "statement": CLAIM_STATEMENT
        });
        let mut replayed_cls_review = Value::Null;
        for ev in evs.iter_mut() {
            if ev["request_id"].as_str() == Some("req-h-rv-cls") {
                ev["payload"]["spec"]["findings"]["openness"]["minimum"] = legacy_min.clone();
                let new_dig =
                    exactory_core::store::compute_canonical_digest(&ev["payload"]["spec"])?;
                ev["payload"]["spec_digest"] = json!(new_dig);
                let mut rv = ev["payload"]["spec"].clone();
                if let Some(m) = rv.as_object_mut() {
                    m.insert("id".into(), ev["payload"]["result"]["review_id"].clone());
                    m.insert(
                        "standing".into(),
                        ev["payload"]["admission"]["standing"].clone(),
                    );
                    m.insert(
                        "reviewed_packet_sha256".into(),
                        ev["payload"]["admission"]["reviewed_packet_sha256"].clone(),
                    );
                }
                replayed_cls_review = rv;
            } else if ev["request_id"].as_str() == Some("req-h-comp") {
                let cls_val = json!({
                    "schema_version": 2,
                    "acceptance_ids": [hist_acc_id],
                    "support_graph": {
                        "outcome": "proof",
                        "acceptance_ids": [hist_acc_id],
                        "acceptance_policies": { hist_acc_id.clone(): "reviewed" },
                        "route_ids": [],
                        "route_authorizations": []
                    },
                    "deliverables": ["proof.tex"],
                    "openness": replayed_cls_review["findings"]["openness"],
                    "review": replayed_cls_review,
                    "closure_review_id": replayed_cls_review["id"]
                });
                let new_cls_digest = exactory_core::store::compute_canonical_digest(&cls_val)?;
                ev["payload"]["result"]["closure_digest"] = json!(new_cls_digest);
            }
        }
    }
    fs::remove_file(&hist_tree_path)?;
    fs::write(&hist_tree_path, serde_json::to_string_pretty(&hist_doc)?)?;
    let status_hist_unval = execute_search_command(
        &hist_attack,
        &SearchCommandRequest {
            command: "status",
            target: None,
            spec: json!({}),
            workspace_root: Some(hist_td.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    assert_eq!(
        status_hist_unval["review_standings"]["closure_review_standing"]["openness_minimum_standing"],
        json!("unvalidated_historical_minimum"),
        "historical unvalidated minimum without admission receipt must never report store_validated_current"
    );

    // 2. Build a full workspace store for P1-2 (workspace_conflict), P1-3 & P2-5 (evidence/date validation),
    // P1-4 (open-objective audit + route/proposal dependency revalidation), and delivery staleness checks.
    let ws = tempdir()?;
    let other_ws = tempdir()?;
    let mut ws_rev = init_workspace_with_verified_route(ws.path())?;
    let _ = init_workspace_with_verified_route(other_ws.path())?;
    let paper_file = ws.path().join("work/paper-r3.txt");
    fs::create_dir_all(ws.path().join("work"))?;
    fs::write(
        &paper_file,
        "Theorem 1: Prior work leaves Q(n) >= 2 open for all n >= 2.\n",
    )?;
    let imp = import_fulltext_file(
        ws.path(),
        "arxiv:2601.00003v1",
        &paper_file,
        &FulltextOrigin {
            saved_by: "tester".to_string(),
            obtained_from: "https://arxiv.org/abs/2601.00003v1".to_string(),
            obtained_at: "2026-12-18T00:00:00Z".to_string(),
            statement: "prior art text r3".to_string(),
        },
        "imp-r3",
        ws_rev,
    )?;
    ws_rev = imp["revision"].as_u64().ok_or("rev")?;
    let source_id = imp["result"]["id"].as_str().ok_or("sid")?.to_string();
    let text_art = imp["result"]["text"].clone();
    let seven_notes = json!({
        "problem": {"status": "present", "text": "Spectral price lower bound."},
        "claims": {"status": "present", "text": "Q(n) >= 2 remains open."},
        "assumptions": {"status": "present", "text": "Standard real planar tensor."},
        "methods": {"status": "present", "text": "Spectral comparison."},
        "evidence": {"status": "present", "text": "Theorem 1."},
        "limitations": {"status": "present", "text": "Open for all n >= 2."},
        "relevance": {"status": "present", "text": "Direct prior work."}
    });
    let rd = record_reading(
        ws.path(),
        json!({
            "id": "read-r3",
            "version_id": "arxiv:2601.00003v1",
            "source_id": source_id,
            "depth": "fulltext",
            "note": "Read fulltext confirming Q(n) >= 2 remains open.",
            "notes": seven_notes,
            "inspections": [{
                "kind": "fulltext",
                "link": {
                    "version_id": "arxiv:2601.00003v1",
                    "source_id": source_id,
                    "artifact": text_art
                },
                "excerpt": "Prior work leaves Q(n) >= 2 open"
            }]
        }),
        ws_rev,
        "rd-r3",
    )?;
    ws_rev = rd["revision"].as_u64().ok_or("rev")?;
    let search_rec = record_literature_search(
        ws.path(),
        json!({
            "id": "search-r3",
            "profile": "research",
            "purpose": "direct",
            "question": CLAIM_STATEMENT,
            "queries": [CLAIM_STATEMENT],
            "responses": [],
            "captured_at": "2026-12-18T00:00:00Z",
            "coverage": [{"query": CLAIM_STATEMENT, "kind": "complete", "inspected_count": 1}],
            "found_work_ids": ["arxiv:2601.00003v1"],
            "verdict": "novel-confirmed",
            "cited_work_ids": ["arxiv:2601.00003v1"],
            "impact": "Confirms claim remains open.",
            "dispositions": {"arxiv:2601.00003v1": "relevant"},
            "gaps": []
        }),
        ws_rev,
        "srch-r3",
    )?;
    ws_rev = search_rec["revision"].as_u64().ok_or("rev")?;
    let snap = ResearchStore::open(ws.path(), false)?.load_snapshot()?;
    let search_digest = snap.records["literature_search"]["search-r3"]
        .digest
        .clone();
    let reading_digest = snap.records["reading"]["read-r3"].digest.clone();
    let valid_min = json!({
        "schema_version": 2,
        "statement": CLAIM_STATEMENT,
        "neighbours": [],
        "searches": [{"formulation": CLAIM_STATEMENT, "search_digest": search_digest}],
        "reading_digests": [reading_digest],
        "settling_work_id": null
    });
    let valid_openness = json!({
        "outcome": "supported_open",
        "searched_at": "2026-12-18",
        "evidence": [search_digest, reading_digest],
        "minimum": valid_min
    });

    let attack_root = ws.path().join("attack-r3");
    seed_study_blobs(&attack_root)?;
    let init = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "init",
            target: None,
            spec: build_contract("main"),
            workspace_root: Some(ws.path()),
            expected_revision: Some(0),
            request_id: Some("req-r3-init"),
            is_check: false,
        },
    )?;
    let mut rev = init["revision"].as_u64().ok_or("rev")?;
    let contract_digest = init["result"]["contract_digest"]
        .as_str()
        .ok_or("cd")?
        .to_string();
    assert!(!hist_cd.is_empty());
    rev = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "focus",
            target: None,
            spec: json!({"session_id": "antigravity:r3", "focus_request_id": "foc-r3"}),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-r3-foc"),
            is_check: false,
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // P1-2: Conflicting --workspace-root vs spec.workspace MUST fail closed with workspace_conflict.
    let conflict_abs_err = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "audit",
            target: None,
            spec: json!({"workspace": other_ws.path().display().to_string()}),
            workspace_root: Some(ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )
    .err()
    .ok_or("conflicting absolute spec.workspace and workspace_root must fail")?;
    assert!(
        conflict_abs_err.to_string().contains("workspace_conflict"),
        "expected workspace_conflict, got: {conflict_abs_err}"
    );
    let conflict_rel_err = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "status",
            target: None,
            spec: json!({"workspace": "subdir"}),
            workspace_root: Some(ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )
    .err()
    .ok_or("conflicting relative spec.workspace and workspace_root must fail")?;
    assert!(
        conflict_rel_err.to_string().contains("workspace_conflict"),
        "expected workspace_conflict on relative subdir, got: {conflict_rel_err}"
    );

    // Propose an auxiliary lemma + main proposal with route -> obligation-000001.
    let mut aux_prop_spec = build_proposal("analytic", "aux");
    aux_prop_spec["claim"] = json!({
        "statement": "Auxiliary lemma P holds for all n >= 2.",
        "quantifiers": ["forall n >= 2"],
        "assumption_ids": ["A1"],
        "proof_policy": "reviewed",
        "scope": {"kind": "named", "name": "aux_lemma"}
    });
    let aux_prop = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "propose",
            target: None,
            spec: aux_prop_spec,
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-r3-aux-prop"),
            is_check: false,
        },
    )?;
    rev = aux_prop["revision"].as_u64().ok_or("rev")?;
    let aux_prop_id = aux_prop["result"]["proposal_id"]
        .as_str()
        .ok_or("aux_pid")?
        .to_string();
    let mut main_prop_spec = build_proposal("analytic", "main");
    main_prop_spec["route"] = json!({
        "conclusion": "obligation-000001",
        "premises": ["obligation-000002"]
    });
    let main_prop = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "propose",
            target: None,
            spec: main_prop_spec,
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-r3-main-prop"),
            is_check: false,
        },
    )?;
    rev = main_prop["revision"].as_u64().ok_or("rev")?;
    let main_prop_id = main_prop["result"]["proposal_id"]
        .as_str()
        .ok_or("main_pid")?
        .to_string();
    let route_id = "route-000001";
    let main_prop_pkt = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some(&main_prop_id),
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    let main_prop_sha = main_prop_pkt["packet_sha256"]
        .as_str()
        .ok_or("mpsha")?
        .to_string();

    // P1-3 & P2-5: Missing evidence OR missing/malformed/impossible searched_at MUST fail closed.
    let no_ev_art = write_isolated_review_artifact(
        ws.path(),
        "work/reviews/no-ev.json",
        &json!({
            "decision": "approve",
            "target_id": main_prop_id,
            "packet_sha256": main_prop_sha,
            "reviewer_id": "sub-noev",
            "subagent_id": "conv-noev",
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open", "searched_at": "2026-12-18", "minimum": valid_min}}
        }),
    )?;
    let no_ev_err = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: json!({
                "target_id": main_prop_id,
                "kind": "proposal",
                "decision": "approve",
                "blocking_objections": [],
                "reviewer": {
                    "id": "sub-noev",
                    "attestation_id": "isolated-same-family:noev",
                    "isolated_subagent": {
                        "host": "antigravity",
                        "model_family": "google",
                        "subagent_id": "conv-noev",
                        "blind_packet_sha256": main_prop_sha,
                        "artifact_path": "work/reviews/no-ev.json",
                        "artifact_sha256": no_ev_art,
                        "author_context_excluded": true
                    }
                },
                "findings": {"openness": {"outcome": "supported_open", "searched_at": "2026-12-18", "minimum": valid_min}}
            }),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-r3-noev"),
            is_check: false,
        },
    )
    .err()
    .ok_or("missing evidence with minimum must fail")?;
    assert!(
        no_ev_err.to_string().contains("openness_evidence_mismatch"),
        "expected openness_evidence_mismatch, got: {no_ev_err}"
    );

    for (idx, bad_date) in [
        "not-a-date",
        "2026-02-30",
        "9999-99-99",
        "2026-12-18T00:00:00Z",
    ]
    .iter()
    .enumerate()
    {
        let art_rel = format!("work/reviews/bad-date-{idx}.json");
        let bad_openness = json!({
            "outcome": "supported_open",
            "searched_at": bad_date,
            "evidence": [search_digest, reading_digest],
            "minimum": valid_min
        });
        let art_sha = write_isolated_review_artifact(
            ws.path(),
            &art_rel,
            &json!({
                "decision": "approve",
                "target_id": main_prop_id,
                "packet_sha256": main_prop_sha,
                "reviewer_id": format!("sub-bd-{idx}"),
                "subagent_id": format!("conv-bd-{idx}"),
                "blocking_objections": [],
                "findings": {"openness": bad_openness}
            }),
        )?;
        let date_err = execute_search_command(
            &attack_root,
            &SearchCommandRequest {
                command: "review",
                target: None,
                spec: json!({
                    "target_id": main_prop_id,
                    "kind": "proposal",
                    "decision": "approve",
                    "blocking_objections": [],
                    "reviewer": {
                        "id": format!("sub-bd-{idx}"),
                        "attestation_id": format!("isolated-same-family:bd-{idx}"),
                        "isolated_subagent": {
                            "host": "antigravity",
                            "model_family": "google",
                            "subagent_id": format!("conv-bd-{idx}"),
                            "blind_packet_sha256": main_prop_sha,
                            "artifact_path": art_rel,
                            "artifact_sha256": art_sha,
                            "author_context_excluded": true
                        }
                    },
                    "findings": {"openness": bad_openness}
                }),
                workspace_root: Some(ws.path()),
                expected_revision: Some(rev),
                request_id: Some(&format!("req-r3-bd-{idx}")),
                is_check: false,
            },
        )
        .err()
        .ok_or("invalid calendar searched_at must fail")?;
        assert!(
            date_err.to_string().contains("openness_search_date"),
            "expected openness_search_date for '{bad_date}', got: {date_err}"
        );
    }

    // Approve aux proposal (outcome-only), approve main proposal (carrying valid_openness with minimum),
    // approve route-000001 (carrying valid_openness with minimum), admit aux, accept aux checkpoint (outcome-only),
    // then test open-objective audit + complete blocking after source deferral!
    let aux_prop_pkt = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some(&aux_prop_id),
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
            asg_id: "asg-r3-aux-prop",
            run_id: "run-r3-aux-prop",
            target_id: &aux_prop_id,
            review_role: "proposal",
            packet: &aux_prop_pkt,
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
                "target_id": aux_prop_id,
                "kind": "proposal",
                "decision": "approve",
                "blocking_objections": [],
                "reviewer": {"id": "rev-asg-r3-aux-prop", "attestation_id": "review-assignment:asg-r3-aux-prop"},
                "findings": {"statement": "ok"}
            }),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-r3-rv-aux-prop"),
            is_check: false,
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let aux_adm = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "admit",
            target: Some(&aux_prop_id),
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-r3-adm-aux"),
            is_check: false,
        },
    )?;
    rev = aux_adm["revision"].as_u64().ok_or("rev")?;
    let aux_nid = aux_adm["result"]["node_id"]
        .as_str()
        .ok_or("aux_nid")?
        .to_string();

    // Approve route-000001 with valid_openness (verified-assignment) so route establishment carries minimum.
    let route_pkt = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some(route_id),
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
            asg_id: "asg-r3-route",
            run_id: "run-r3-route",
            target_id: route_id,
            review_role: "result",
            packet: &route_pkt,
            contract_digest: &contract_digest,
            output: json!({
                "decision": "approve",
                "findings": {"openness": valid_openness}
            }),
        },
    )?;
    // Round 4 P1: On verified-assignment route review whose referee attested outcome + minimum,
    // stripping `outcome`, passing `outcome: null`, passing non-string `outcome`, or omitting both
    // `outcome` and `minimum` MUST all fail closed.
    for (idx, bad_openness) in [
        json!({
            "searched_at": "2026-12-18",
            "evidence": [search_digest, reading_digest],
            "minimum": valid_min
        }),
        json!({
            "outcome": null,
            "searched_at": "2026-12-18",
            "evidence": [search_digest, reading_digest],
            "minimum": valid_min
        }),
        json!({
            "outcome": 42,
            "searched_at": "2026-12-18",
            "evidence": [search_digest, reading_digest],
            "minimum": valid_min
        }),
        json!({}),
    ]
    .iter()
    .enumerate()
    {
        let strip_ext_err = execute_search_command(
            &attack_root,
            &SearchCommandRequest {
                command: "review",
                target: None,
                spec: json!({
                    "target_id": route_id,
                    "kind": "result",
                    "decision": "approve",
                    "blocking_objections": [],
                    "reviewer": {"id": "rev-asg-r3-route", "attestation_id": "review-assignment:asg-r3-route"},
                    "findings": {"openness": bad_openness}
                }),
                workspace_root: Some(ws.path()),
                expected_revision: Some(rev),
                request_id: Some(&format!("req-r4-ext-strip-{idx}")),
                is_check: false,
            },
        )
        .err()
        .ok_or("stripping or corrupting attested outcome on verified-assignment route review must fail")?;
        assert!(
            strip_ext_err
                .to_string()
                .contains("openness_outcome_invalid")
                || strip_ext_err.to_string().contains("findings_mismatch")
                || strip_ext_err.to_string().contains("openness_invalid")
                || strip_ext_err.to_string().contains("openness_mismatch"),
            "unexpected error for verified-assignment stripped/invalid outcome case {idx}: {strip_ext_err}"
        );
    }
    rev = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: json!({
                "target_id": route_id,
                "kind": "result",
                "decision": "approve",
                "blocking_objections": [],
                "reviewer": {"id": "rev-asg-r3-route", "attestation_id": "review-assignment:asg-r3-route"},
                "findings": {"openness": valid_openness}
            }),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-r3-rv-route"),
            is_check: false,
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    // Checkpoint and accept aux (obligation-000002), without closing objective-000001 yet.
    let aux_step = write_reviewed_step_evidence(&attack_root, "aux", "step-aux")?;
    let aux_ckpt = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "checkpoint",
            target: Some(&aux_nid),
            spec: json!({
                "kind": "proof",
                "origin": {"kind": "external_result"},
                "obligation_id": "obligation-000002",
                "evidence_digests": [aux_step],
                "intended_outcome": "proof",
                "classification": "analytical",
                "standard": "reviewed",
                "claim": {
                    "statement": "Auxiliary lemma P holds for all n >= 2.",
                    "quantifiers": ["forall n >= 2"],
                    "assumption_ids": ["A1"],
                    "proof_policy": "reviewed",
                    "scope": {"kind": "named", "name": "aux_lemma"}
                }
            }),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-r3-aux-ckpt"),
            is_check: false,
        },
    )?;
    rev = aux_ckpt["revision"].as_u64().ok_or("rev")?;
    let aux_ckpt_id = aux_ckpt["result"]["checkpoint_id"]
        .as_str()
        .ok_or("aux_cid")?
        .to_string();
    let aux_ckpt_pkt = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some(&aux_ckpt_id),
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
            asg_id: "asg-r3-aux-ckpt",
            run_id: "run-r3-aux-ckpt",
            target_id: &aux_ckpt_id,
            review_role: "result",
            packet: &aux_ckpt_pkt,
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
                "target_id": aux_ckpt_id,
                "kind": "result",
                "decision": "approve",
                "blocking_objections": [],
                "reviewer": {"id": "rev-asg-r3-aux-ckpt", "attestation_id": "review-assignment:asg-r3-aux-ckpt"},
                "findings": {"openness": {"outcome": "supported_open"}}
            }),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-r3-rv-aux-ckpt"),
            is_check: false,
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let aux_acc = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "accept",
            target: Some(&aux_ckpt_id),
            spec: json!({
                "outcome": "proof",
                "classification": "analytical",
                "standard": "reviewed",
                "dependency_ids": []
            }),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-r3-acc-aux"),
            is_check: false,
        },
    )?;
    rev = aux_acc["revision"].as_u64().ok_or("rev")?;
    let aux_acc_id = aux_acc["result"]["acceptance_id"]
        .as_str()
        .ok_or("aux_aid")?
        .to_string();
    // Record approving closure review (outcome-only!) BEFORE deferring source so ONLY route-000001 has minimum.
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
            asg_id: "asg-r3-cls",
            run_id: "run-r3-cls",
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
                "reviewer": {"id": "rev-asg-r3-cls", "attestation_id": "review-assignment:asg-r3-cls"},
                "findings": {"openness": {"outcome": "supported_open"}}
            }),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-r3-rv-cls"),
            is_check: false,
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Verify open-objective audit is clean BEFORE deferral.
    let audit_before = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "audit",
            target: None,
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    assert_eq!(audit_before["ok"], json!(true), "{audit_before}");

    // Clone attack_root before deferring so we can also test complete-before-defer -> deliver-closure-after-defer.
    let copy_for_delivery = ws.path().join("attack-r3-delivery");
    fs::create_dir_all(&copy_for_delivery)?;
    fs::create_dir_all(copy_for_delivery.join(".search"))?;
    fs::create_dir_all(copy_for_delivery.join("aux/steps/step-aux"))?;
    fs::copy(
        attack_root.join(".search/tree.json"),
        copy_for_delivery.join(".search/tree.json"),
    )?;
    let _ = write_reviewed_step_evidence(&copy_for_delivery, "aux", "step-aux")?;
    let comp_before_defer = execute_search_command(
        &copy_for_delivery,
        &SearchCommandRequest {
            command: "complete",
            target: None,
            spec: json!({
                "outcome": "proof",
                "acceptance_ids": [aux_acc_id],
                "deliverables": ["proof.tex"]
            }),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-r3-comp-ok"),
            is_check: false,
        },
    )?;
    let comp_rev = comp_before_defer["revision"].as_u64().ok_or("crev")?;

    // Now defer arxiv:2601.00003v1 in ws!
    let store_defer = ResearchStore::open(ws.path(), false)?;
    let arts = store_defer.build_artifact_store();
    let auth_ref = arts.put_bytes(b"owner deferral", "text/plain")?;
    let ev_ref = arts.put_bytes(b"mirror unavailable", "text/plain")?;
    let _ = defer_source(
        ws.path(),
        json!({
            "id": "defer-r3",
            "profile": "research",
            "version_id": "arxiv:2601.00003v1",
            "reason": "paywall_or_recheck",
            "authorization": auth_ref,
            "acquisition_evidence": [ev_ref],
            "dependent_claims": ["c1"],
            "continuing_work": ["c2"]
        }),
        ws_rev,
        "req-defer-r3",
    )?;

    // P1-4a: Open objective (NO closure!) MUST fail `audit` with `openness_minimum_stale` because route-000001's review is stale!
    let audit_open_after = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "audit",
            target: None,
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    assert_eq!(audit_open_after["ok"], json!(false), "{audit_open_after}");
    assert!(
        audit_open_after["findings"]
            .as_array()
            .is_some_and(|arr| arr
                .iter()
                .any(|f| f["code"].as_str() == Some("openness_minimum_stale"))),
        "open-objective audit must flag stale contributing route review: {audit_open_after}"
    );

    // P1-4b: `complete` MUST fail closed via revalidate_review_dependency on stale route-000001 review!
    let comp_stale_err = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "complete",
            target: None,
            spec: json!({
                "outcome": "proof",
                "acceptance_ids": [aux_acc_id],
                "deliverables": ["proof.tex"]
            }),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-r3-comp-stale"),
            is_check: false,
        },
    )
    .err()
    .ok_or("complete must reject stale contributing route openness.minimum")?;
    assert!(
        comp_stale_err.to_string().contains("reading_deferred"),
        "expected reading_deferred blocking complete via route dependency, got: {comp_stale_err}"
    );

    // Sibling §13: `deliver-closure` on the previously completed copy MUST ALSO fail closed against the deferred destination store!
    let deliver_stale_err = execute_search_command(
        &copy_for_delivery,
        &SearchCommandRequest {
            command: "deliver-closure",
            target: None,
            spec: json!({"workspace": ws.path().display().to_string()}),
            workspace_root: Some(ws.path()),
            expected_revision: Some(comp_rev),
            request_id: Some("req-r3-deliver-stale"),
            is_check: false,
        },
    )
    .err()
    .ok_or(
        "deliver-closure must reject stale contributing openness.minimum in destination store",
    )?;
    assert!(
        deliver_stale_err.to_string().contains("reading_deferred"),
        "expected reading_deferred on deliver-closure, got: {deliver_stale_err}"
    );

    // P1-4c: Proposal-review dependency revalidation at `complete` MUST also reject a stale proposal openness.minimum!
    let prop_ws = tempdir()?;
    let mut prop_ws_rev = init_workspace_with_verified_route(prop_ws.path())?;
    let p_paper = prop_ws.path().join("work/paper-p.txt");
    fs::create_dir_all(prop_ws.path().join("work"))?;
    fs::write(&p_paper, "Theorem 1: Q(n) >= 2 remains open.\n")?;
    let p_imp = import_fulltext_file(
        prop_ws.path(),
        "arxiv:2601.00004v1",
        &p_paper,
        &FulltextOrigin {
            saved_by: "tester".to_string(),
            obtained_from: "https://arxiv.org/abs/2601.00004v1".to_string(),
            obtained_at: "2026-12-18T00:00:00Z".to_string(),
            statement: "prior art text p".to_string(),
        },
        "imp-p",
        prop_ws_rev,
    )?;
    prop_ws_rev = p_imp["revision"].as_u64().ok_or("rev")?;
    let p_sid = p_imp["result"]["id"].as_str().ok_or("sid")?.to_string();
    let p_art = p_imp["result"]["text"].clone();
    let p_rd = record_reading(
        prop_ws.path(),
        json!({
            "id": "read-p",
            "version_id": "arxiv:2601.00004v1",
            "source_id": p_sid,
            "depth": "fulltext",
            "note": "Read fulltext confirming Q(n) >= 2 remains open.",
            "notes": seven_notes,
            "inspections": [{
                "kind": "fulltext",
                "link": {
                    "version_id": "arxiv:2601.00004v1",
                    "source_id": p_sid,
                    "artifact": p_art
                },
                "excerpt": "Q(n) >= 2 remains open"
            }]
        }),
        prop_ws_rev,
        "rd-p",
    )?;
    prop_ws_rev = p_rd["revision"].as_u64().ok_or("rev")?;
    let p_srch = record_literature_search(
        prop_ws.path(),
        json!({
            "id": "search-p",
            "profile": "research",
            "purpose": "direct",
            "question": CLAIM_STATEMENT,
            "queries": [CLAIM_STATEMENT],
            "responses": [],
            "captured_at": "2026-12-18T00:00:00Z",
            "coverage": [{"query": CLAIM_STATEMENT, "kind": "complete", "inspected_count": 1}],
            "found_work_ids": ["arxiv:2601.00004v1"],
            "verdict": "novel-confirmed",
            "cited_work_ids": ["arxiv:2601.00004v1"],
            "impact": "Confirms open.",
            "dispositions": {"arxiv:2601.00004v1": "relevant"},
            "gaps": []
        }),
        prop_ws_rev,
        "srch-p",
    )?;
    prop_ws_rev = p_srch["revision"].as_u64().ok_or("rev")?;
    let p_snap = ResearchStore::open(prop_ws.path(), false)?.load_snapshot()?;
    let p_sdig = p_snap.records["literature_search"]["search-p"]
        .digest
        .clone();
    let p_rdig = p_snap.records["reading"]["read-p"].digest.clone();
    let p_openness = json!({
        "outcome": "supported_open",
        "searched_at": "2026-12-18",
        "evidence": [p_sdig, p_rdig],
        "minimum": {
            "schema_version": 2,
            "statement": CLAIM_STATEMENT,
            "neighbours": [],
            "searches": [{"formulation": CLAIM_STATEMENT, "search_digest": p_sdig}],
            "reading_digests": [p_rdig],
            "settling_work_id": null
        }
    });
    let p_atk = prop_ws.path().join("attack-p");
    seed_study_blobs(&p_atk)?;
    let p_init = execute_search_command(
        &p_atk,
        &SearchCommandRequest {
            command: "init",
            target: None,
            spec: build_contract("main"),
            workspace_root: Some(prop_ws.path()),
            expected_revision: Some(0),
            request_id: Some("req-p-init"),
            is_check: false,
        },
    )?;
    let mut p_rev = p_init["revision"].as_u64().ok_or("rev")?;
    let p_cd = p_init["result"]["contract_digest"]
        .as_str()
        .ok_or("cd")?
        .to_string();
    p_rev = execute_search_command(
        &p_atk,
        &SearchCommandRequest {
            command: "focus",
            target: None,
            spec: json!({"session_id": "antigravity:p", "focus_request_id": "foc-p"}),
            workspace_root: Some(prop_ws.path()),
            expected_revision: Some(p_rev),
            request_id: Some("req-p-foc"),
            is_check: false,
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let p_prop = execute_search_command(
        &p_atk,
        &SearchCommandRequest {
            command: "propose",
            target: None,
            spec: build_proposal("analytic", "main"),
            workspace_root: Some(prop_ws.path()),
            expected_revision: Some(p_rev),
            request_id: Some("req-p-prop"),
            is_check: false,
        },
    )?;
    p_rev = p_prop["revision"].as_u64().ok_or("rev")?;
    let p_prop_id = p_prop["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    let p_prop_pkt = execute_search_command(
        &p_atk,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some(&p_prop_id),
            spec: json!({}),
            workspace_root: Some(prop_ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    let p_prop_sha = p_prop_pkt["packet_sha256"]
        .as_str()
        .ok_or("psha")?
        .to_string();
    let p_prop_art = write_isolated_review_artifact(
        prop_ws.path(),
        "work/reviews/prop-min.json",
        &json!({
            "decision": "approve",
            "target_id": p_prop_id,
            "objective_id": "objective-000001",
            "contract_digest": p_cd,
            "packet_sha256": p_prop_sha,
            "reviewer_id": "sub-pmin",
            "subagent_id": "conv-pmin",
            "blocking_objections": [],
            "findings": {"openness": p_openness}
        }),
    )?;
    // Round 4 P1: On isolated proposal review whose referee artifact attested outcome + minimum,
    // stripping `outcome`, passing `outcome: null`, passing non-string `outcome`, or omitting both
    // `outcome` and `minimum` MUST all fail closed.
    for (idx, bad_openness) in [
        json!({
            "searched_at": "2026-12-18",
            "evidence": [p_sdig, p_rdig],
            "minimum": p_openness["minimum"]
        }),
        json!({
            "outcome": null,
            "searched_at": "2026-12-18",
            "evidence": [p_sdig, p_rdig],
            "minimum": p_openness["minimum"]
        }),
        json!({
            "outcome": true,
            "searched_at": "2026-12-18",
            "evidence": [p_sdig, p_rdig],
            "minimum": p_openness["minimum"]
        }),
        json!({}),
    ]
    .iter()
    .enumerate()
    {
        let strip_iso_err = execute_search_command(
            &p_atk,
            &SearchCommandRequest {
                command: "review",
                target: None,
                spec: json!({
                    "target_id": p_prop_id,
                    "kind": "proposal",
                    "decision": "approve",
                    "blocking_objections": [],
                    "reviewer": {
                        "id": "sub-pmin",
                        "attestation_id": format!("isolated-same-family:pmin-strip-{idx}"),
                        "isolated_subagent": {
                            "host": "antigravity",
                            "model_family": "google",
                            "subagent_id": "conv-pmin",
                            "blind_packet_sha256": p_prop_sha,
                            "artifact_path": "work/reviews/prop-min.json",
                            "artifact_sha256": p_prop_art,
                            "author_context_excluded": true
                        }
                    },
                    "findings": {"openness": bad_openness}
                }),
                workspace_root: Some(prop_ws.path()),
                expected_revision: Some(p_rev),
                request_id: Some(&format!("req-r4-iso-strip-{idx}")),
                is_check: false,
            },
        )
        .err()
        .ok_or("stripping or corrupting attested outcome on isolated proposal review must fail")?;
        assert!(
            strip_iso_err
                .to_string()
                .contains("openness_outcome_invalid")
                || strip_iso_err.to_string().contains("findings_mismatch")
                || strip_iso_err.to_string().contains("openness_invalid")
                || strip_iso_err.to_string().contains("openness_mismatch"),
            "unexpected error for isolated stripped/invalid outcome case {idx}: {strip_iso_err}"
        );
    }
    p_rev = execute_search_command(
        &p_atk,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: json!({
                "target_id": p_prop_id,
                "kind": "proposal",
                "decision": "approve",
                "blocking_objections": [],
                "reviewer": {
                    "id": "sub-pmin",
                    "attestation_id": "isolated-same-family:pmin",
                    "isolated_subagent": {
                        "host": "antigravity",
                        "model_family": "google",
                        "subagent_id": "conv-pmin",
                        "blind_packet_sha256": p_prop_sha,
                        "artifact_path": "work/reviews/prop-min.json",
                        "artifact_sha256": p_prop_art,
                        "author_context_excluded": true
                    }
                },
                "findings": {"openness": p_openness}
            }),
            workspace_root: Some(prop_ws.path()),
            expected_revision: Some(p_rev),
            request_id: Some("req-p-rv-prop"),
            is_check: false,
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let p_adm = execute_search_command(
        &p_atk,
        &SearchCommandRequest {
            command: "admit",
            target: Some(&p_prop_id),
            spec: json!({}),
            workspace_root: Some(prop_ws.path()),
            expected_revision: Some(p_rev),
            request_id: Some("req-p-adm"),
            is_check: false,
        },
    )?;
    p_rev = p_adm["revision"].as_u64().ok_or("rev")?;
    let p_nid = p_adm["result"]["node_id"]
        .as_str()
        .ok_or("nid")?
        .to_string();
    let p_step = write_reviewed_step_evidence(&p_atk, "main", "step-1")?;
    let p_ckpt = execute_search_command(
        &p_atk,
        &SearchCommandRequest {
            command: "checkpoint",
            target: Some(&p_nid),
            spec: json!({
                "kind": "proof",
                "origin": {"kind": "external_result"},
                "obligation_id": "obligation-000001",
                "evidence_digests": [p_step],
                "intended_outcome": "proof",
                "classification": "analytical",
                "standard": "reviewed",
                "claim": build_contract("main")["original_claim"]
            }),
            workspace_root: Some(prop_ws.path()),
            expected_revision: Some(p_rev),
            request_id: Some("req-p-ckpt"),
            is_check: false,
        },
    )?;
    p_rev = p_ckpt["revision"].as_u64().ok_or("rev")?;
    let p_cid = p_ckpt["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();
    let p_cpkt = execute_search_command(
        &p_atk,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some(&p_cid),
            spec: json!({}),
            workspace_root: Some(prop_ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    let p_csha = p_cpkt["packet_sha256"].as_str().ok_or("csha")?.to_string();
    let p_cart = write_isolated_review_artifact(
        prop_ws.path(),
        "work/reviews/p-ckpt.json",
        &json!({
            "decision": "approve",
            "target_id": p_cid,
            "objective_id": "objective-000001",
            "contract_digest": p_cd,
            "packet_sha256": p_csha,
            "reviewer_id": "sub-pckpt",
            "subagent_id": "conv-pckpt",
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
    )?;
    p_rev = execute_search_command(
        &p_atk,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: json!({
                "target_id": p_cid,
                "kind": "result",
                "decision": "approve",
                "blocking_objections": [],
                "reviewer": {
                    "id": "sub-pckpt",
                    "attestation_id": "isolated-same-family:pckpt",
                    "isolated_subagent": {
                        "host": "antigravity",
                        "model_family": "google",
                        "subagent_id": "conv-pckpt",
                        "blind_packet_sha256": p_csha,
                        "artifact_path": "work/reviews/p-ckpt.json",
                        "artifact_sha256": p_cart,
                        "author_context_excluded": true
                    }
                },
                "findings": {"openness": {"outcome": "supported_open"}}
            }),
            workspace_root: Some(prop_ws.path()),
            expected_revision: Some(p_rev),
            request_id: Some("req-p-rv-ckpt"),
            is_check: false,
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let p_acc = execute_search_command(
        &p_atk,
        &SearchCommandRequest {
            command: "accept",
            target: Some(&p_cid),
            spec: json!({
                "outcome": "proof",
                "classification": "analytical",
                "standard": "reviewed",
                "dependency_ids": []
            }),
            workspace_root: Some(prop_ws.path()),
            expected_revision: Some(p_rev),
            request_id: Some("req-p-acc"),
            is_check: false,
        },
    )?;
    p_rev = p_acc["revision"].as_u64().ok_or("rev")?;
    let p_aid = p_acc["result"]["acceptance_id"]
        .as_str()
        .ok_or("aid")?
        .to_string();
    let p_clspkt = execute_search_command(
        &p_atk,
        &SearchCommandRequest {
            command: "review-packet",
            target: None,
            spec: json!({}),
            workspace_root: Some(prop_ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    let p_clssha = p_clspkt["packet_sha256"]
        .as_str()
        .ok_or("clssha")?
        .to_string();
    let p_clsart = write_isolated_review_artifact(
        prop_ws.path(),
        "work/reviews/p-cls.json",
        &json!({
            "decision": "approve",
            "target_id": "objective-000001",
            "objective_id": "objective-000001",
            "contract_digest": p_cd,
            "packet_sha256": p_clssha,
            "reviewer_id": "sub-pcls",
            "subagent_id": "conv-pcls",
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
    )?;
    p_rev = execute_search_command(
        &p_atk,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: json!({
                "target_id": "objective-000001",
                "kind": "result",
                "decision": "approve",
                "blocking_objections": [],
                "reviewer": {
                    "id": "sub-pcls",
                    "attestation_id": "isolated-same-family:pcls",
                    "isolated_subagent": {
                        "host": "antigravity",
                        "model_family": "google",
                        "subagent_id": "conv-pcls",
                        "blind_packet_sha256": p_clssha,
                        "artifact_path": "work/reviews/p-cls.json",
                        "artifact_sha256": p_clsart,
                        "author_context_excluded": true
                    }
                },
                "findings": {"openness": {"outcome": "supported_open"}}
            }),
            workspace_root: Some(prop_ws.path()),
            expected_revision: Some(p_rev),
            request_id: Some("req-p-rv-cls"),
            is_check: false,
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    // Defer arxiv:2601.00004v1 so ONLY the contributing proposal review's openness.minimum becomes stale.
    let p_store = ResearchStore::open(prop_ws.path(), false)?;
    let p_arts = p_store.build_artifact_store();
    let p_auth = p_arts.put_bytes(b"owner deferral", "text/plain")?;
    let p_ev = p_arts.put_bytes(b"mirror unavailable", "text/plain")?;
    let _ = defer_source(
        prop_ws.path(),
        json!({
            "id": "defer-p",
            "profile": "research",
            "version_id": "arxiv:2601.00004v1",
            "reason": "paywall_or_recheck",
            "authorization": p_auth,
            "acquisition_evidence": [p_ev],
            "dependent_claims": ["c1"],
            "continuing_work": ["c2"]
        }),
        prop_ws_rev,
        "req-defer-p",
    )?;
    let p_comp_err = execute_search_command(
        &p_atk,
        &SearchCommandRequest {
            command: "complete",
            target: None,
            spec: json!({
                "outcome": "proof",
                "acceptance_ids": [p_aid],
                "deliverables": ["proof.tex"]
            }),
            workspace_root: Some(prop_ws.path()),
            expected_revision: Some(p_rev),
            request_id: Some("req-p-comp-stale"),
            is_check: false,
        },
    )
    .err()
    .ok_or("complete must reject stale contributing proposal openness.minimum")?;
    assert!(
        p_comp_err.to_string().contains("reading_deferred"),
        "expected reading_deferred via proposal dependency, got: {p_comp_err}"
    );
    // Pure historical replay of a pre-0.95.2 proposal review carrying a legacy `minimum` without `outcome` must remain lossless.
    let hist_tree_doc_no_out = fs::read_to_string(&hist_tree_path)?;
    let mut hist_no_out: Value = serde_json::from_str(&hist_tree_doc_no_out)?;
    if let Some(evs) = hist_no_out["events"].as_array_mut() {
        for ev in evs.iter_mut() {
            if ev["request_id"].as_str() == Some("req-h-rv-prop") {
                ev["payload"]["spec"]["findings"]["openness"] = json!({
                    "minimum": {"schema_version": 1, "statement": CLAIM_STATEMENT}
                });
                let new_dig =
                    exactory_core::store::compute_canonical_digest(&ev["payload"]["spec"])?;
                ev["payload"]["spec_digest"] = json!(new_dig);
            }
        }
    }
    fs::remove_file(&hist_tree_path)?;
    fs::write(&hist_tree_path, serde_json::to_string_pretty(&hist_no_out)?)?;
    let status_hist_no_out = execute_search_command(
        &hist_attack,
        &SearchCommandRequest {
            command: "status",
            target: None,
            spec: json!({}),
            workspace_root: Some(hist_td.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    assert_eq!(
        status_hist_no_out["review_standings"]["closure_review_standing"]["openness_minimum_standing"],
        json!("unvalidated_historical_minimum")
    );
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
