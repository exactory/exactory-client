#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;
use std::path::Path;

use exactory_core::acquisition::{
    FulltextImportOptions, FulltextOrigin, import_fulltext_file_with_options,
};
use exactory_core::execution::{
    DEFAULT_STREAM_LIMIT_BYTES, ProbeOptions, RunExperimentOptions,
    preview_reconcile_experiment_run, reconcile_experiment_run,
    reconcile_experiment_run_with_publish_hook, record_cycle_plan, record_execution_admission,
    run_admitted_experiment, run_exploratory_probe, run_exploratory_probe_with_launch_hook,
    serve_colab_once,
};
use exactory_core::fs_atomic::compute_sha256_hex;
use exactory_core::gates::{GateDecision, ToolAction, evaluate_pre_tool_gate};
use exactory_core::lab::init_study_workspace;
use exactory_core::math_search::{
    LEAN_FORMAL_TARGET_FILE_NAME, STEP_VERIFIER_STANDING_SIMULATED, SearchCommandRequest,
    StepVerifyKind, execute_search_command, execute_search_command_in_verifier_dir,
    verify_attack_step_in_verifier_dir, verify_attack_step_with_simulated_lake_in_verifier_dir,
};
use exactory_core::problem::{init_problem_workspace, record_problem_statement};
use exactory_core::problem_v7::validate_auxiliary_claims_in_verifier_dir;
use exactory_core::research::{
    evaluate_research_gate, record_checkpoint, record_cycle, record_cycle_assessment,
    record_execution_result, record_local_artifact_with_options,
};
use exactory_core::review::{
    EXCLUDED_SOURCES, create_review_assignment, record_review_run, record_route_probe,
    register_review_route, set_review_budget,
};
use exactory_core::store::{
    ArtifactRef, ResearchStore, compute_canonical_digest, encode_canonical_json,
};
use serde_json::{Value, json};
use tempfile::tempdir;

type TestResult = Result<(), Box<dyn Error>>;

fn build_contract(root_slug: &str, statement: &str, policy: &str, assumptions: &[&str]) -> Value {
    json!({
        "schema_version": 1,
        "root_obligation": "obligation-000001",
        "root_attack_slug": root_slug,
        "requested_outcome": "proof",
        "proof_policy": policy,
        "original_claim": {
            "statement": statement,
            "quantifiers": ["forall n >= 1"],
            "assumption_ids": assumptions,
            "proof_policy": policy,
            "scope": {"kind": "named", "name": "r10_root"}
        },
        "assumption_ids": assumptions,
        "required_deliverables": ["proof.tex"],
        "resource_policy": {
            "max_total_moves": 32,
            "max_total_runs": 32,
            "max_workers": 2
        }
    })
}

fn build_proposal(
    method: &str,
    slug: &str,
    claim: Value,
    obligation_id: Option<&str>,
    route: Option<Value>,
) -> Value {
    let mut prop = json!({
        "schema_version": 3,
        "method": method,
        "category": "main",
        "relationship": "main",
        "role": "research",
        "slug": slug,
        "native_parent": null,
        "claim": claim,
        "task": {"kind": "proof"},
        "retreat_criteria": ["switch methods"],
        "studies": {
            "problem": exactory_core::fs_atomic::compute_sha256_hex(b"Problem statement and assumptions"),
            "novelty": exactory_core::fs_atomic::compute_sha256_hex(b"Novelty compared with prior results"),
            "strategies": [{"method": method, "digest": exactory_core::fs_atomic::compute_sha256_hex(b"Strategy and proof obligations")}]
        },
        "limits": {"max_moves": 16, "max_runs": 16, "timeout_seconds": 60, "workers": 1},
        "account": {"mode": "new", "historical_usage": "known"}
    });
    if let (Some(oid), Some(obj)) = (obligation_id, prop.as_object_mut()) {
        obj.insert("obligation_id".into(), json!(oid));
    }
    if let (Some(rt), Some(obj)) = (route, prop.as_object_mut()) {
        obj.insert("route".into(), rt);
    }
    prop
}

fn build_verified_context_evidence() -> Value {
    json!({
        "input_verified": true,
        "context_provenance": "harness_constructed_http_wire",
        "excluded_sources": EXCLUDED_SOURCES,
        "tool_calls_count": 0,
        "compaction_detected": false,
        "canary_clean": true,
        "email_leak_clean": true,
        "isolation_assurance_tier": "harness_constructed_http_wire"
    })
}

fn init_problem_with_openai_route(ws: &Path, statement: &str) -> Result<u64, Box<dyn Error>> {
    let mut rev = init_problem_workspace(
        ws,
        json!({
            "slug": "r10-ws",
            "area": "math.CO",
            "field": "combinatorics",
            "authors": ["author-1"]
        }),
        0,
        "init-1",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = record_problem_statement(
        ws,
        json!({
            "id": "stmt-1",
            "title": "Round 10 Problem",
            "area": "math.CO",
            "statement": statement,
            "resolution_criteria": "Prove the claim or construct an explicit finite counterexample.",
            "neighbours": [],
            "authoring_provenance": [
                {"model_family": "anthropic", "serving_provider": "anthropic"}
            ]
        }),
        rev,
        "stmt-1",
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
        "rt-1",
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
        "prb-1",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = set_review_budget(ws, Some(100), "round 10 test budget", rev, "bud-1")?["revision"]
        .as_u64()
        .ok_or("rev")?;
    Ok(rev)
}

fn fetch_packet(
    attack_root: &Path,
    ws: &Path,
    target: &str,
) -> Result<(Value, String), Box<dyn Error>> {
    let pkt = execute_search_command(
        attack_root,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some(target),
            spec: json!({}),
            workspace_root: Some(ws),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    let sha = pkt["packet_sha256"]
        .as_str()
        .or_else(|| pkt["checkpoint_sha256"].as_str())
        .ok_or("packet_sha256")?
        .to_string();
    Ok((pkt, sha))
}

struct AttestedReviewSpec<'a> {
    asg_id: &'a str,
    run_id: &'a str,
    review_role: &'a str,
    target_id: &'a str,
    contract_digest: &'a str,
}

fn write_receipt_step_evidence_for_outcome(
    attack_root: &Path,
    slug: &str,
    step_name: &str,
    (kind, status, outcome): (&str, &str, &str),
    (claim_statement, assumption_ids): (&str, &[&str]),
    reduction_premise: Option<(&str, &str)>,
    verifier_dir: &Path,
) -> Result<(String, Value), Box<dyn Error>> {
    let step_dir = attack_root.join(slug).join("deterministic").join(step_name);
    fs::create_dir_all(&step_dir)?;
    let (formal_target, main_lean) = if outcome == "reduction" {
        let (prem_ob_id, prem_stmt) =
            reduction_premise.unwrap_or(("obligation-000002", "∀ n : Nat, n ≥ 1 → n + 0 = n"));
        (
            json!({
                "outcome": "reduction",
                "module": "Main",
                "declaration": "verified_prop",
                "proposition": "∀ n : Nat, n ≥ 1 → n + 0 = n",
                "premise_targets": [{
                    "obligation_id": prem_ob_id,
                    "claim_statement": prem_stmt,
                    "assumption_ids": [],
                    "proposition": "∀ n : Nat, n ≥ 1 → n + 0 = n"
                }],
                "claim_statement": claim_statement,
                "assumption_ids": assumption_ids
            }),
            "theorem verified_prop : (∀ n : Nat, n ≥ 1 → n + 0 = n) → (∀ n : Nat, n ≥ 1 → n + 0 = n) := fun h => h\n",
        )
    } else {
        (
            json!({
                "outcome": outcome,
                "module": "Main",
                "declaration": "verified_prop",
                "proposition": "∀ n : Nat, n ≥ 1 → n + 0 = n",
                "claim_statement": claim_statement,
                "assumption_ids": assumption_ids
            }),
            "theorem verified_prop : ∀ n : Nat, n ≥ 1 → n + 0 = n := by\n  intro n _\n  exact Nat.add_zero n\n",
        )
    };
    if status != "pass" {
        let log_bytes = format!("{kind} step ({status})\n").into_bytes();
        fs::write(step_dir.join("inspection.log"), &log_bytes)?;
        let res = json!({
            "step": step_name,
            "kind": kind,
            "status": status,
            "exit_code": 0,
            "log_sha256": compute_sha256_hex(&log_bytes)
        });
        let res_bytes = serde_json::to_vec(&res)?;
        fs::write(step_dir.join("result.json"), &res_bytes)?;
        return Ok((compute_sha256_hex(&res_bytes), formal_target));
    }
    let verify_kind = if kind == "lean" {
        fs::write(
            step_dir.join("lakefile.toml"),
            "name = \"step_check\"\ndefaultTargets = [\"Main\"]\n\n[[lean_lib]]\nname = \"Main\"\n",
        )?;
        fs::write(step_dir.join("Main.lean"), main_lean)?;
        fs::write(
            step_dir.join("axioms-check.lean"),
            "import Main\n#print axioms verified_prop\n",
        )?;
        fs::write(
            step_dir.join(LEAN_FORMAL_TARGET_FILE_NAME),
            serde_json::to_vec(&formal_target)?,
        )?;
        StepVerifyKind::Lean
    } else {
        fs::write(
            step_dir.join("check.sh"),
            b"#!/bin/sh\necho 'certificate ok'\n",
        )?;
        StepVerifyKind::Certificate
    };
    let root_owned = attack_root.to_path_buf();
    let slug_owned = slug.to_string();
    let step_owned = step_name.to_string();
    let verifier_owned = verifier_dir.to_path_buf();
    let run_res: Result<(), String> = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        rt.block_on(verify_attack_step_in_verifier_dir(
            &root_owned,
            &slug_owned,
            &step_owned,
            verify_kind,
            Some(&verifier_owned),
        ))
        .map(|_| ())
        .map_err(|e| e.to_string())
    })
    .join()
    .map_err(|_| "verifier thread panicked".to_string())?;
    run_res.map_err(std::io::Error::other)?;
    Ok((
        compute_sha256_hex(&fs::read(step_dir.join("result.json"))?),
        formal_target,
    ))
}

fn write_receipt_step_evidence(
    attack_root: &Path,
    slug: &str,
    step_name: &str,
    kind: &str,
    status: &str,
    claim_ctx: (&str, &[&str]),
    verifier_dir: &Path,
) -> Result<(String, Value), Box<dyn Error>> {
    write_receipt_step_evidence_for_outcome(
        attack_root,
        slug,
        step_name,
        (kind, status, "proof"),
        claim_ctx,
        None,
        verifier_dir,
    )
}

fn record_attested_review(
    attack_root: &Path,
    ws: &Path,
    ws_rev: &mut u64,
    rev: &mut u64,
    params: &AttestedReviewSpec<'_>,
) -> Result<String, Box<dyn Error>> {
    let (pkt, pkt_sha) = fetch_packet(attack_root, ws, params.target_id)?;
    let store = ResearchStore::open(ws, false)?;
    let artifacts = store.build_artifact_store();
    let is_ckpt = params.target_id.starts_with("checkpoint-");
    let reviewer_id = format!("rev-{}", params.asg_id);
    let mut ctx = json!({
        "objective_id": "objective-000001",
        "contract_digest": params.contract_digest,
        "target_id": params.target_id,
        "packet_sha256": pkt_sha,
        "native_packet": pkt["packet"]
    });
    if is_ckpt {
        ctx["checkpoint_sha256"] = json!(pkt_sha);
    }
    let mut out_doc = json!({
        "decision": "approve",
        "objective_id": "objective-000001",
        "contract_digest": params.contract_digest,
        "target_id": params.target_id,
        "packet_sha256": pkt_sha,
        "reviewer_id": reviewer_id,
        "blocking_objections": []
    });
    if is_ckpt {
        out_doc["checkpoint_sha256"] = json!(pkt_sha);
        if let Some(ft) = pkt
            .pointer("/packet/result_candidate/formal_target")
            .filter(|v| !v.is_null())
            && let Some(dig) = ft.get("formal_target_digest").and_then(Value::as_str)
        {
            out_doc["formal_correspondence"] = json!({
                "approved": true,
                "formal_target_digest": dig,
                "assumption_ids": ft.get("assumption_ids").cloned().unwrap_or_else(|| json!([]))
            });
        }
    }
    if params.review_role == "result" {
        out_doc["findings"] = json!({"openness": {"outcome": "supported_open"}});
    }
    let out_bytes = encode_canonical_json(&out_doc)?.into_bytes();
    let out_ref = artifacts.put_bytes(&out_bytes, "application/json")?;
    *ws_rev = create_review_assignment(
        ws,
        json!({
            "id": params.asg_id,
            "dossier_id": "stmt-1",
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": reviewer_id,
            "author_id": "author-1",
            "context": ctx
        }),
        *ws_rev,
        &format!("asg-{}", params.asg_id),
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    *ws_rev = record_review_run(
        ws,
        json!({
            "id": params.run_id,
            "assignment_id": params.asg_id,
            "status": "completed",
            "output": out_ref,
            "usage": {},
            "context_evidence": build_verified_context_evidence()
        }),
        *ws_rev,
        &format!("run-{}", params.run_id),
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let out_sha = out_ref.sha256;
    let mut spec = json!({
        "target_id": params.target_id,
        "kind": params.review_role,
        "decision": "approve",
        "reviewer": {
            "id": reviewer_id,
            "attestation_id": format!("review-assignment:{}", params.asg_id)
        },
        "findings": {"summary": "approved"},
        "blocking_objections": []
    });
    if params.review_role == "result" {
        spec["findings"]["openness"] = json!({"outcome": "supported_open"});
    }
    let res = execute_search_command(
        attack_root,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec,
            workspace_root: Some(ws),
            expected_revision: Some(*rev),
            request_id: Some(&format!("rev-cmd-{}", params.asg_id)),
            is_check: false,
        },
    )?;
    *rev = res["revision"].as_u64().ok_or("rev")?;
    Ok(out_sha)
}

// =========================================================================
// 1. P0-1: Production-path verify_attack_step receipts (Lean + Certificate),
//    strict axioms-check.lean / axioms-check.stdout verification, and
//    mandatory integer exit_code 0 + immutable receipt for formal/cert credit.
// =========================================================================
#[tokio::test]
async fn round10_p0_1_authentic_step_verification_receipts_and_strict_cert_exit() -> TestResult {
    let td = tempdir()?;
    let verifier_td = tempdir()?;
    let verifier_dir = verifier_td.path().join("verifier");
    let ws = td.path().join("ws");
    let stmt = "For every integer n >= 1, the verified kernel theorem P_r10(n) holds without extra axioms.";
    let mut ws_rev = init_problem_with_openai_route(&ws, stmt)?;
    let attack_root = td.path().join("attack");
    seed_study_blobs(&attack_root)?;

    let run = |cmd: &'static str, target: Option<&str>, spec: Value, rev: u64, req: &str| {
        execute_search_command_in_verifier_dir(
            &attack_root,
            &SearchCommandRequest {
                command: cmd,
                target,
                spec,
                workspace_root: Some(&ws),
                expected_revision: Some(rev),
                request_id: Some(req),
                is_check: false,
            },
            Some(&verifier_dir),
        )
    };

    let contract = build_contract("n-root", stmt, "lean-kernel", &[]);
    let claim_root = contract["original_claim"].clone();
    let init_res = run("init", None, contract, 0, "init")?;
    let mut rev = init_res["revision"].as_u64().ok_or("rev")?;
    let cdig = init_res["result"]["contract_digest"]
        .as_str()
        .ok_or("cdig")?
        .to_string();
    rev = run(
        "focus",
        None,
        json!({"session_id": "antigravity:p01", "focus_request_id": "f-p01"}),
        rev,
        "foc",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    let p = run(
        "propose",
        None,
        build_proposal("analytic", "n-root", claim_root.clone(), None, None),
        rev,
        "pr-root",
    )?;
    rev = p["revision"].as_u64().ok_or("rev")?;
    let pid = p["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    let _ = record_attested_review(
        &attack_root,
        &ws,
        &mut ws_rev,
        &mut rev,
        &AttestedReviewSpec {
            asg_id: "asg-pr",
            run_id: "run-pr",
            review_role: "proposal",
            target_id: &pid,
            contract_digest: &cdig,
        },
    )?;
    let adm = run("admit", Some(&pid), json!({}), rev, "adm-root")?;
    rev = adm["revision"].as_u64().ok_or("rev")?;
    let nid = adm["result"]["node_id"].as_str().ok_or("nid")?.to_string();
    rev = run(
        "begin",
        Some(&nid),
        json!({"move": 1, "author_id": "author-1"}),
        rev,
        "beg-root",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // (a) Negative: synthetic Lean metadata with `axioms-check.log` (no `axioms-check.lean`) must fail!
    let bad_lean_dir = attack_root.join("n-root/deterministic/step-fake-lean");
    fs::create_dir_all(&bad_lean_dir)?;
    let fake_log = b"'Main.fake' depends on axioms: [propext]\n";
    fs::write(bad_lean_dir.join("inspection.log"), fake_log)?;
    fs::write(bad_lean_dir.join("axioms-check.log"), fake_log)?;
    let fake_res_bytes = serde_json::to_vec(&json!({
        "step": "step-fake-lean",
        "kind": "lean",
        "status": "pass",
        "exit_code": 0,
        "log_sha256": compute_sha256_hex(fake_log),
        "axioms_check_sha256": compute_sha256_hex(fake_log),
        "checked_declarations": ["Main.fake"],
        "axioms": ["propext"],
        "axiom_check_status": "passed_standard"
    }))?;
    fs::write(bad_lean_dir.join("result.json"), &fake_res_bytes)?;
    let fake_lean_sha = compute_sha256_hex(&fake_res_bytes);
    let fake_ft = json!({
        "module": "Main",
        "declaration": "Main.fake",
        "proposition": "∀ n : Nat, n ≥ 1 → n + 0 = n",
        "claim_statement": stmt,
        "assumption_ids": []
    });
    let ck_bad = run(
        "checkpoint",
        Some(&nid),
        json!({
            "kind": "proof",
            "standard": "lean-kernel",
            "obligation_id": "obligation-000001",
            "claim": claim_root,
            "formal_target": fake_ft,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [fake_lean_sha]
        }),
        rev,
        "ck-bad-lean",
    )?;
    rev = ck_bad["revision"].as_u64().ok_or("rev")?;
    let ck_bad_id = ck_bad["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();
    let _ = record_attested_review(
        &attack_root,
        &ws,
        &mut ws_rev,
        &mut rev,
        &AttestedReviewSpec {
            asg_id: "asg-bad-lean",
            run_id: "run-bad-lean",
            review_role: "result",
            target_id: &ck_bad_id,
            contract_digest: &cdig,
        },
    )?;
    let err_missing_lean = run(
        "accept",
        Some(&ck_bad_id),
        json!({"outcome": "proof", "classification": "analytical", "standard": "lean-kernel", "dependency_ids": []}),
        rev,
        "acc-bad-lean",
    )
    .err()
    .ok_or("synthetic axioms-check.log without axioms-check.lean must fail")?;
    assert!(
        err_missing_lean
            .to_string()
            .contains("evidence_file_missing"),
        "expected evidence_file_missing, got: {err_missing_lean}"
    );

    // (b) Negative: Lean step WITH axioms-check.lean + matching log, but WITHOUT verification-receipt.json must fail!
    let no_rcpt_dir = attack_root.join("n-root/deterministic/step-no-receipt");
    fs::create_dir_all(&no_rcpt_dir)?;
    let ax_lean = b"import Main\n#print axioms Main.r10_thm\n";
    let ax_out = b"'Main.r10_thm' depends on axioms: [propext]\n";
    fs::write(no_rcpt_dir.join("axioms-check.lean"), ax_lean)?;
    fs::write(no_rcpt_dir.join("inspection.log"), ax_out)?;
    let no_rcpt_bytes = serde_json::to_vec(&json!({
        "step": "step-no-receipt",
        "kind": "lean",
        "status": "pass",
        "exit_code": 0,
        "log_sha256": compute_sha256_hex(ax_out),
        "axioms_check_sha256": compute_sha256_hex(ax_lean),
        "checked_declarations": ["Main.r10_thm"],
        "axioms": ["propext"],
        "axiom_check_status": "passed_standard"
    }))?;
    fs::write(no_rcpt_dir.join("result.json"), &no_rcpt_bytes)?;
    let sim_ft = json!({
        "module": "Main",
        "declaration": "Main.r10_thm",
        "proposition": "∀ n : Nat, n ≥ 1 → n + 0 = n",
        "claim_statement": stmt,
        "assumption_ids": []
    });
    let ck_norcpt = run(
        "checkpoint",
        Some(&nid),
        json!({
            "kind": "proof",
            "standard": "lean-kernel",
            "obligation_id": "obligation-000001",
            "claim": claim_root,
            "formal_target": sim_ft.clone(),
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [compute_sha256_hex(&no_rcpt_bytes)]
        }),
        rev,
        "ck-norcpt",
    )?;
    rev = ck_norcpt["revision"].as_u64().ok_or("rev")?;
    let ck_norcpt_id = ck_norcpt["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();
    let _ = record_attested_review(
        &attack_root,
        &ws,
        &mut ws_rev,
        &mut rev,
        &AttestedReviewSpec {
            asg_id: "asg-norcpt",
            run_id: "run-norcpt",
            review_role: "result",
            target_id: &ck_norcpt_id,
            contract_digest: &cdig,
        },
    )?;
    let err_norcpt = run(
        "accept",
        Some(&ck_norcpt_id),
        json!({"outcome": "proof", "classification": "analytical", "standard": "lean-kernel", "dependency_ids": []}),
        rev,
        "acc-norcpt",
    )
    .err()
    .ok_or("lean step without immutable verification-receipt.json must fail")?;
    assert!(
        err_norcpt.to_string().contains("evidence_receipt_missing"),
        "expected evidence_receipt_missing, got: {err_norcpt}"
    );

    // (c) Production-path positive control: invoke real `verify_attack_step` (Certificate)
    //     AND `verify_attack_step_with_lake_program` (Lean) producing immutable receipts!
    let cert_step_dir = attack_root.join("n-root/deterministic/step-cert-prod");
    fs::create_dir_all(&cert_step_dir)?;
    fs::write(
        cert_step_dir.join("check.sh"),
        b"#!/bin/sh\necho 'certificate ok'\n",
    )?;
    let cert_res = verify_attack_step_in_verifier_dir(
        &attack_root,
        "n-root",
        "step-cert-prod",
        StepVerifyKind::Certificate,
        Some(&verifier_dir),
    )
    .await?;
    assert_eq!(cert_res["status"], json!("pass"));
    assert_eq!(cert_res["exit_code"], json!(0));
    assert!(cert_step_dir.join("verification-receipt.json").is_file());

    let lean_step_dir = attack_root.join("n-root/deterministic/step-lean-prod");
    fs::create_dir_all(&lean_step_dir)?;
    fs::write(
        lean_step_dir.join("lean-toolchain"),
        b"leanprover/lean4:v4.14.0\n",
    )?;
    fs::write(
        lean_step_dir.join("axioms-check.lean"),
        b"import Main\n#print axioms Main.r10_thm\n",
    )?;
    fs::write(
        lean_step_dir.join(LEAN_FORMAL_TARGET_FILE_NAME),
        serde_json::to_vec(&sim_ft)?,
    )?;
    let fake_lake = td.path().join("fake-lake.sh");
    fs::write(
        &fake_lake,
        b"#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then\n  echo 'Lake version 5.0.0-r10'\n  exit 0\nfi\nif [ \"$1\" = \"build\" ]; then\n  echo '[1/2] Building Main'\n  exit 0\nfi\nif [ \"$1\" = \"env\" ] && [ \"$2\" = \"lean\" ]; then\n  case \"$3\" in\n    *exactory_target_check_*.lean)\n      decl=\"$(basename \"$3\" .lean)\"\n      echo \"'$decl' depends on axioms: [propext, Quot.sound]\"\n      exit 0\n      ;;\n    axioms-check.lean)\n      echo \"'Main.r10_thm' depends on axioms: [propext, Quot.sound]\"\n      exit 0\n      ;;\n  esac\nfi\nexit 1\n",
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&fake_lake, fs::Permissions::from_mode(0o755))?;
    }
    // (c1) Direct GuardAttackFiles assertions on verification-receipt.json, axioms-check.stdout,
    //      and the verifier registry under .search/verified-steps/.
    for protected_rel in [
        "n-root/deterministic/step-lean-prod/verification-receipt.json",
        "n-root/deterministic/step-lean-prod/axioms-check.stdout",
        ".search/verified-steps/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.json",
    ] {
        let protected_abs = attack_root.join(protected_rel);
        let dec = evaluate_pre_tool_gate(
            &attack_root,
            &ToolAction::WriteFile {
                path: protected_abs,
            },
        );
        assert!(
            matches!(dec, GateDecision::Deny { .. }),
            "GuardAttackFiles must block direct writes to '{protected_rel}', got: {dec:?}"
        );
    }

    // (c2) Simulated Lake verifier stamps verifier_standing=simulated_non_production and is refused
    //      for production lean-kernel acceptance!
    let lean_sim_res = verify_attack_step_with_simulated_lake_in_verifier_dir(
        &attack_root,
        "n-root",
        "step-lean-prod",
        StepVerifyKind::Lean,
        &fake_lake.to_string_lossy(),
        Some(&verifier_dir),
    )
    .await?;
    assert_eq!(lean_sim_res["status"], json!("pass"));
    assert_eq!(lean_sim_res["axiom_check_status"], json!("passed_standard"));
    assert_eq!(
        lean_sim_res["verifier_standing"],
        json!(STEP_VERIFIER_STANDING_SIMULATED)
    );
    assert_eq!(
        lean_sim_res["verification_receipt"]["toolchain"]["lean_toolchain"],
        json!("leanprover/lean4:v4.14.0")
    );
    assert!(lean_step_dir.join("verification-receipt.json").is_file());
    assert!(lean_step_dir.join("axioms-check.stdout").is_file());

    let lean_sim_result_sha = compute_sha256_hex(&fs::read(lean_step_dir.join("result.json"))?);
    let ck_sim = run(
        "checkpoint",
        Some(&nid),
        json!({
            "kind": "proof",
            "standard": "lean-kernel",
            "obligation_id": "obligation-000001",
            "claim": claim_root.clone(),
            "formal_target": sim_ft,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [lean_sim_result_sha]
        }),
        rev,
        "ck-sim",
    )?;
    rev = ck_sim["revision"].as_u64().ok_or("rev")?;
    let ck_sim_id = ck_sim["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();
    let _ = record_attested_review(
        &attack_root,
        &ws,
        &mut ws_rev,
        &mut rev,
        &AttestedReviewSpec {
            asg_id: "asg-sim",
            run_id: "run-sim",
            review_role: "result",
            target_id: &ck_sim_id,
            contract_digest: &cdig,
        },
    )?;
    let sim_acc_err = run(
        "accept",
        Some(&ck_sim_id),
        json!({"outcome": "proof", "classification": "analytical", "standard": "lean-kernel", "dependency_ids": []}),
        rev,
        "acc-sim",
    )
    .err()
    .ok_or("simulated Lake verifier must be refused for production lean-kernel acceptance")?;
    assert!(
        sim_acc_err
            .to_string()
            .contains("evidence_verifier_non_production"),
        "expected evidence_verifier_non_production, got: {sim_acc_err}"
    );

    // (c3) Registered production-standing Lean evidence succeeds through accept + delivery + formally_checked,
    //      and independent post-receipt mutations of axioms-check.stdout and axioms-check.lean both fail!
    let prod_step_dir = attack_root
        .join("n-root")
        .join("deterministic")
        .join("step-lean-registered");
    let (lean_prod_sha, lean_prod_ft) = write_receipt_step_evidence(
        &attack_root,
        "n-root",
        "step-lean-registered",
        "lean",
        "pass",
        (stmt, &[]),
        &verifier_dir,
    )?;
    let ck_prod = run(
        "checkpoint",
        Some(&nid),
        json!({
            "kind": "proof",
            "standard": "lean-kernel",
            "obligation_id": "obligation-000001",
            "claim": claim_root,
            "formal_target": lean_prod_ft,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [lean_prod_sha]
        }),
        rev,
        "ck-prod",
    )?;
    rev = ck_prod["revision"].as_u64().ok_or("rev")?;
    let ck_prod_id = ck_prod["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();
    let _ = record_attested_review(
        &attack_root,
        &ws,
        &mut ws_rev,
        &mut rev,
        &AttestedReviewSpec {
            asg_id: "asg-prod",
            run_id: "run-prod",
            review_role: "result",
            target_id: &ck_prod_id,
            contract_digest: &cdig,
        },
    )?;
    let acc_prod = run(
        "accept",
        Some(&ck_prod_id),
        json!({"outcome": "proof", "classification": "analytical", "standard": "lean-kernel", "dependency_ids": []}),
        rev,
        "acc-prod",
    )?;
    rev = acc_prod["revision"].as_u64().ok_or("rev")?;
    let acc_prod_id = acc_prod["result"]["acceptance_id"]
        .as_str()
        .ok_or("aid")?
        .to_string();

    let delivered = run(
        "deliver-attempt",
        None,
        json!({"workspace": ws.to_string_lossy()}),
        rev,
        "del-prod",
    )?;
    let prod_rev = delivered["revision"].as_u64().ok_or("rev")?;
    let store = ResearchStore::open(&ws, false)?;
    let snap = store.load_snapshot()?;
    let artifacts = store.build_artifact_store();
    let aux_formal = json!([{
        "id": "aux-prod-lean",
        "statement": stmt,
        "strength_class": "strong_local",
        "weakest_sufficient": {"statement": stmt, "surplus_justification": null},
        "support_ref": {"kind": "result", "id": acc_prod_id},
        "verification_standing": "formally_checked",
        "falsification_audit": null
    }]);
    validate_auxiliary_claims_in_verifier_dir(&aux_formal, &snap, &artifacts, Some(&verifier_dir))?;

    // (d1) Independent post-receipt mutation of axioms-check.stdout must break live delivery!
    let axioms_stdout_path = prod_step_dir.join("axioms-check.stdout");
    let orig_stdout = fs::read(&axioms_stdout_path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&axioms_stdout_path, fs::Permissions::from_mode(0o644))?;
    }
    fs::write(
        &axioms_stdout_path,
        b"'Main.theorem_r10' depends on axioms: [sorryAx]\n",
    )?;
    let del_stdout_err = run(
        "deliver-attempt",
        None,
        json!({"workspace": ws.to_string_lossy()}),
        prod_rev,
        "del-prod-tampered-stdout",
    )
    .err()
    .ok_or("tampered axioms-check.stdout must fail live delivery")?;
    assert!(
        del_stdout_err
            .to_string()
            .contains("evidence_axioms_output_hash_mismatch"),
        "expected evidence_axioms_output_hash_mismatch, got: {del_stdout_err}"
    );
    fs::write(&axioms_stdout_path, orig_stdout)?;

    // (d2) Independent post-receipt mutation of axioms-check.lean must break live delivery!
    fs::write(
        prod_step_dir.join("axioms-check.lean"),
        b"import Main\n#print axioms Main.tampered\n",
    )?;
    let del_err = run(
        "deliver-attempt",
        None,
        json!({"workspace": ws.to_string_lossy()}),
        prod_rev,
        "del-prod-tampered",
    )
    .err()
    .ok_or("tampered axioms-check.lean must fail live delivery")?;
    assert!(
        del_err
            .to_string()
            .contains("evidence_axioms_hash_mismatch"),
        "expected evidence_axioms_hash_mismatch, got: {del_err}"
    );
    Ok(())
}

// =========================================================================
// 2. P0-2: Dependency assumption-context containment across direct deps,
//    transitive chains, reduction routes, and parent problem_v7 credit.
// =========================================================================
#[test]
fn round10_p0_2_dependency_assumption_context_containment_and_parent_credit() -> TestResult {
    let td = tempdir()?;
    let verifier_td = tempdir()?;
    let verifier_dir = verifier_td.path().join("verifier");
    let ws = td.path().join("ws");
    let stmt =
        "For every integer n >= 1, unconditional theorem U_r10(n) holds without extra hypotheses.";
    let mut ws_rev = init_problem_with_openai_route(&ws, stmt)?;
    let attack_root = td.path().join("attack");
    seed_study_blobs(&attack_root)?;
    let run = |cmd: &'static str, target: Option<&str>, spec: Value, rev: u64, req: &str| {
        execute_search_command_in_verifier_dir(
            &attack_root,
            &SearchCommandRequest {
                command: cmd,
                target,
                spec,
                workspace_root: Some(&ws),
                expected_revision: Some(rev),
                request_id: Some(req),
                is_check: false,
            },
            Some(&verifier_dir),
        )
    };

    let contract = build_contract("n-root", stmt, "lean-kernel", &[]);
    let claim_root = contract["original_claim"].clone();
    let claim_cond = json!({
        "statement": "For every integer n >= 1, conditional lemma C_r10(n) holds under RH.",
        "quantifiers": ["forall n >= 1"],
        "assumption_ids": ["RH"],
        "proof_policy": "lean-kernel",
        "scope": {"kind": "named", "name": "cond_rh"}
    });
    let init_res = run("init", None, contract, 0, "init")?;
    let mut rev = init_res["revision"].as_u64().ok_or("rev")?;
    let cdig = init_res["result"]["contract_digest"]
        .as_str()
        .ok_or("cdig")?
        .to_string();
    rev = run(
        "focus",
        None,
        json!({"session_id": "antigravity:p02", "focus_request_id": "f-p02"}),
        rev,
        "foc",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Propose & accept conditional lemma C_r10(n) carrying assumption_ids: ["RH"].
    let p_cond = run(
        "propose",
        None,
        build_proposal("analytic", "n-cond", claim_cond.clone(), None, None),
        rev,
        "pr-c",
    )?;
    rev = p_cond["revision"].as_u64().ok_or("rev")?;
    let pid_c = p_cond["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    let ob_cond = p_cond["result"]["obligation_id"]
        .as_str()
        .ok_or("oid")?
        .to_string();
    let _ = record_attested_review(
        &attack_root,
        &ws,
        &mut ws_rev,
        &mut rev,
        &AttestedReviewSpec {
            asg_id: "asg-prc",
            run_id: "run-prc",
            review_role: "proposal",
            target_id: &pid_c,
            contract_digest: &cdig,
        },
    )?;
    let adm_c = run("admit", Some(&pid_c), json!({}), rev, "adm-c")?;
    rev = adm_c["revision"].as_u64().ok_or("rev")?;
    let nid_c = adm_c["result"]["node_id"]
        .as_str()
        .ok_or("nid")?
        .to_string();
    rev = run(
        "begin",
        Some(&nid_c),
        json!({"move": 1, "author_id": "author-1"}),
        rev,
        "beg-c",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let cond_stmt = "For every integer n >= 1, conditional lemma C_r10(n) holds under RH.";
    let (ev_c, ft_c) = write_receipt_step_evidence(
        &attack_root,
        "n-cond",
        "step-lean",
        "lean",
        "pass",
        (cond_stmt, &["RH"]),
        &verifier_dir,
    )?;
    let ck_c = run(
        "checkpoint",
        Some(&nid_c),
        json!({
            "kind": "proof",
            "standard": "lean-kernel",
            "obligation_id": ob_cond,
            "claim": claim_cond,
            "formal_target": ft_c,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [ev_c]
        }),
        rev,
        "ck-c",
    )?;
    rev = ck_c["revision"].as_u64().ok_or("rev")?;
    let ck_c_id = ck_c["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();
    let _ = record_attested_review(
        &attack_root,
        &ws,
        &mut ws_rev,
        &mut rev,
        &AttestedReviewSpec {
            asg_id: "asg-ckc",
            run_id: "run-ckc",
            review_role: "result",
            target_id: &ck_c_id,
            contract_digest: &cdig,
        },
    )?;
    let acc_c = run(
        "accept",
        Some(&ck_c_id),
        json!({"outcome": "proof", "classification": "analytical", "standard": "lean-kernel", "dependency_ids": []}),
        rev,
        "acc-c",
    )?;
    rev = acc_c["revision"].as_u64().ok_or("rev")?;
    let acc_c_id = acc_c["result"]["acceptance_id"]
        .as_str()
        .ok_or("aid")?
        .to_string();
    rev = run(
        "retreat",
        Some(&nid_c),
        json!({"criterion_id":"switch methods","reason": "done cond"}),
        rev,
        "ret-c",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // (a) Reduction route from conditional premise (`["RH"]`) to unconditional root (`[]`) must be rejected!
    let route_err = run(
        "propose",
        None,
        build_proposal(
            "analytic",
            "n-route-leak",
            claim_root.clone(),
            Some("obligation-000001"),
            Some(json!({"conclusion": "obligation-000001", "premises": [ob_cond]})),
        ),
        rev,
        "pr-route-leak",
    )
    .err()
    .ok_or("reduction route from conditional premise to unconditional conclusion must fail")?;
    assert!(
        route_err.to_string().contains("dependency_assumption_leak"),
        "expected dependency_assumption_leak, got: {route_err}"
    );

    // (b) Direct dependency from unconditional root checkpoint on conditional acceptance `acc_c_id` must fail!
    let p_r = run(
        "propose",
        None,
        build_proposal(
            "analytic",
            "n-root",
            claim_root.clone(),
            Some("obligation-000001"),
            None,
        ),
        rev,
        "pr-r",
    )?;
    rev = p_r["revision"].as_u64().ok_or("rev")?;
    let pid_r = p_r["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    let _ = record_attested_review(
        &attack_root,
        &ws,
        &mut ws_rev,
        &mut rev,
        &AttestedReviewSpec {
            asg_id: "asg-prr",
            run_id: "run-prr",
            review_role: "proposal",
            target_id: &pid_r,
            contract_digest: &cdig,
        },
    )?;
    let adm_r = run("admit", Some(&pid_r), json!({}), rev, "adm-r")?;
    rev = adm_r["revision"].as_u64().ok_or("rev")?;
    let nid_r = adm_r["result"]["node_id"]
        .as_str()
        .ok_or("nid")?
        .to_string();
    rev = run(
        "begin",
        Some(&nid_r),
        json!({"move": 1, "author_id": "author-1"}),
        rev,
        "beg-r",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let (ev_r, ft_r) = write_receipt_step_evidence(
        &attack_root,
        "n-root",
        "step-lean",
        "lean",
        "pass",
        (stmt, &[]),
        &verifier_dir,
    )?;
    let direct_err = run(
        "checkpoint",
        Some(&nid_r),
        json!({
            "kind": "proof",
            "standard": "lean-kernel",
            "obligation_id": "obligation-000001",
            "claim": claim_root,
            "formal_target": ft_r,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [ev_r],
            "dependency_ids": [acc_c_id]
        }),
        rev,
        "ck-r-leak",
    )
    .err()
    .ok_or("unconditional checkpoint depending on conditional acceptance must fail")?;
    assert!(
        direct_err
            .to_string()
            .contains("dependency_assumption_leak"),
        "expected dependency_assumption_leak, got: {direct_err}"
    );

    // (c) Deliver attempt containing the accepted conditional lemma `acc_c_id`:
    //     parent problem_v7 must REFUSE unconditional AuxiliaryClaim credit,
    //     and ACCEPT only when AuxiliaryClaim explicitly discloses `assumption_ids: ["RH"]`!
    let _ = run(
        "deliver-attempt",
        None,
        json!({"workspace": ws.to_string_lossy()}),
        rev,
        "del-cond",
    )?;
    let store = ResearchStore::open(&ws, false)?;
    let snap = store.load_snapshot()?;
    let artifacts = store.build_artifact_store();
    let cond_stmt = "For every integer n >= 1, conditional lemma C_r10(n) holds under RH.";
    let aux_unconditional = json!([{
        "id": "aux-cond-as-uncond",
        "statement": cond_stmt,
        "strength_class": "strong_local",
        "weakest_sufficient": {"statement": cond_stmt, "surplus_justification": null},
        "support_ref": {"kind": "result", "id": acc_c_id},
        "verification_standing": "formally_checked",
        "falsification_audit": null
    }]);
    let parent_err = validate_auxiliary_claims_in_verifier_dir(
        &aux_unconditional,
        &snap,
        &artifacts,
        Some(&verifier_dir),
    )
    .err()
    .ok_or("conditional native acceptance must not grant unconditional auxiliary claim credit")?;
    assert!(
        parent_err
            .to_string()
            .contains("dependency_assumption_leak"),
        "expected dependency_assumption_leak, got: {parent_err}"
    );

    // Positive control: explicitly declaring matching `assumption_ids: ["RH"]` succeeds!
    let aux_conditional = json!([{
        "id": "aux-cond-explicit",
        "statement": cond_stmt,
        "strength_class": "strong_local",
        "weakest_sufficient": {"statement": cond_stmt, "surplus_justification": null},
        "support_ref": {"kind": "result", "id": acc_c_id},
        "verification_standing": "formally_checked",
        "falsification_audit": null,
        "assumption_ids": ["RH"]
    }]);
    validate_auxiliary_claims_in_verifier_dir(
        &aux_conditional,
        &snap,
        &artifacts,
        Some(&verifier_dir),
    )?;
    Ok(())
}

// =========================================================================
// 3. P1-1: Reduction acceptance standard upgrades (both `certificate` and
//    `lean-kernel`) propagate into route premises even with `dependency_ids: []`.
// =========================================================================
#[test]
fn round10_p1_1_reduction_acceptance_upgrade_propagates_to_premises() -> TestResult {
    for (label, red_std, weak_prem_std, strong_prem_kind, strong_prem_std) in [
        (
            "certificate_upgrade",
            "certificate",
            "reviewed",
            "certificate",
            "certificate",
        ),
        (
            "lean_upgrade",
            "lean-kernel",
            "certificate",
            "lean",
            "lean-kernel",
        ),
    ] {
        let td = tempdir()?;
        let verifier_td = tempdir()?;
        let verifier_dir = verifier_td.path().join("verifier");
        let ws = td.path().join("ws");
        let stmt = format!("For every integer n >= 1, reduction upgrade target {label}(n) holds.");
        let mut ws_rev = init_problem_with_openai_route(&ws, &stmt)?;
        let attack_root = td.path().join("attack");
        seed_study_blobs(&attack_root)?;
        let run = |cmd: &'static str, target: Option<&str>, spec: Value, rev: u64, req: &str| {
            execute_search_command_in_verifier_dir(
                &attack_root,
                &SearchCommandRequest {
                    command: cmd,
                    target,
                    spec,
                    workspace_root: Some(&ws),
                    expected_revision: Some(rev),
                    request_id: Some(req),
                    is_check: false,
                },
                Some(&verifier_dir),
            )
        };

        let contract = build_contract("n-root", &stmt, "reviewed", &[]);
        let claim_root = contract["original_claim"].clone();
        let claim_prem = json!({
            "statement": format!("Premise lemma for {label}(n) holds for all n >= 1."),
            "quantifiers": ["forall n >= 1"],
            "assumption_ids": [],
            "proof_policy": "reviewed",
            "scope": {"kind": "named", "name": "prem"}
        });
        let init_res = run("init", None, contract, 0, "init")?;
        let mut rev = init_res["revision"].as_u64().ok_or("rev")?;
        let cdig = init_res["result"]["contract_digest"]
            .as_str()
            .ok_or("cdig")?
            .to_string();
        rev = run(
            "focus",
            None,
            json!({"session_id": "antigravity:p11", "focus_request_id": "f-p11"}),
            rev,
            "foc",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;

        let p_prem = run(
            "propose",
            None,
            build_proposal("analytic", "n-prem", claim_prem.clone(), None, None),
            rev,
            "pr-p",
        )?;
        rev = p_prem["revision"].as_u64().ok_or("rev")?;
        let pid_p = p_prem["result"]["proposal_id"]
            .as_str()
            .ok_or("pid")?
            .to_string();
        let ob_p = p_prem["result"]["obligation_id"]
            .as_str()
            .ok_or("oid")?
            .to_string();

        let p_red = run(
            "propose",
            None,
            build_proposal(
                "analytic",
                "n-root",
                claim_root.clone(),
                Some("obligation-000001"),
                Some(json!({"conclusion": "obligation-000001", "premises": [ob_p]})),
            ),
            rev,
            "pr-r",
        )?;
        rev = p_red["revision"].as_u64().ok_or("rev")?;
        let pid_r = p_red["result"]["proposal_id"]
            .as_str()
            .ok_or("pid")?
            .to_string();
        let route_id = p_red["result"]["route_id"]
            .as_str()
            .ok_or("rid")?
            .to_string();

        let _ = record_attested_review(
            &attack_root,
            &ws,
            &mut ws_rev,
            &mut rev,
            &AttestedReviewSpec {
                asg_id: "asg-prp",
                run_id: "run-prp",
                review_role: "proposal",
                target_id: &pid_p,
                contract_digest: &cdig,
            },
        )?;
        let _ = record_attested_review(
            &attack_root,
            &ws,
            &mut ws_rev,
            &mut rev,
            &AttestedReviewSpec {
                asg_id: "asg-prr",
                run_id: "run-prr",
                review_role: "proposal",
                target_id: &pid_r,
                contract_digest: &cdig,
            },
        )?;
        let adm_r = run("admit", Some(&pid_r), json!({}), rev, "adm-r")?;
        rev = adm_r["revision"].as_u64().ok_or("rev")?;
        let nid_r = adm_r["result"]["node_id"]
            .as_str()
            .ok_or("nid")?
            .to_string();
        let adm_p = run("admit", Some(&pid_p), json!({}), rev, "adm-p")?;
        rev = adm_p["revision"].as_u64().ok_or("rev")?;
        let nid_p = adm_p["result"]["node_id"]
            .as_str()
            .ok_or("nid")?
            .to_string();

        // Accept reduction with upgraded standard (`certificate` or `lean-kernel`) and EMPTY explicit `dependency_ids: []`.
        rev = run(
            "begin",
            Some(&nid_r),
            json!({"move": 1, "author_id": "author-1"}),
            rev,
            "beg-r",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let prem_stmt_for_red = claim_prem["statement"].as_str().unwrap_or("");
        let (ev_red, ft_red) = write_receipt_step_evidence_for_outcome(
            &attack_root,
            "n-root",
            "step-red",
            (strong_prem_kind, "pass", "reduction"),
            (&stmt, &[]),
            Some((ob_p.as_str(), prem_stmt_for_red)),
            &verifier_dir,
        )?;
        let mut ck_r_spec = json!({
            "kind": "reduction",
            "standard": red_std,
            "obligation_id": "obligation-000001",
            "route_id": route_id,
            "claim": claim_root,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [ev_red],
            "dependency_ids": []
        });
        if red_std == "lean-kernel" {
            ck_r_spec["formal_target"] = ft_red;
        }
        let ck_r = run("checkpoint", Some(&nid_r), ck_r_spec, rev, "ck-r")?;
        rev = ck_r["revision"].as_u64().ok_or("rev")?;
        let ck_r_id = ck_r["result"]["checkpoint_id"]
            .as_str()
            .ok_or("cid")?
            .to_string();
        let _ = record_attested_review(
            &attack_root,
            &ws,
            &mut ws_rev,
            &mut rev,
            &AttestedReviewSpec {
                asg_id: "asg-ckr",
                run_id: "run-ckr",
                review_role: "result",
                target_id: &ck_r_id,
                contract_digest: &cdig,
            },
        )?;
        let acc_r = run(
            "accept",
            Some(&ck_r_id),
            json!({
                "outcome": "reduction",
                "route_id": route_id,
                "classification": "analytical",
                "standard": red_std,
                "dependency_ids": []
            }),
            rev,
            "acc-r",
        )?;
        rev = acc_r["revision"].as_u64().ok_or("rev")?;
        let acc_r_id = acc_r["result"]["acceptance_id"]
            .as_str()
            .ok_or("aid")?
            .to_string();
        rev = run(
            "retreat",
            Some(&nid_r),
            json!({"criterion_id":"switch methods","reason": "sub"}),
            rev,
            "ret-r",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;

        // Accept premise ONLY at weaker standard (`reviewed` or `certificate`).
        rev = run(
            "begin",
            Some(&nid_p),
            json!({"move": 1, "author_id": "author-1"}),
            rev,
            "beg-p",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let weak_status = if weak_prem_std == "reviewed" {
            "evidence"
        } else {
            "pass"
        };
        let prem_stmt = claim_prem["statement"].as_str().unwrap_or("").to_string();
        let (ev_p_weak, _) = write_receipt_step_evidence(
            &attack_root,
            "n-prem",
            "step-weak",
            "certificate",
            weak_status,
            (&prem_stmt, &[]),
            &verifier_dir,
        )?;
        let ck_p_weak = run(
            "checkpoint",
            Some(&nid_p),
            json!({
                "kind": "proof",
                "standard": weak_prem_std,
                "obligation_id": ob_p,
                "claim": claim_prem,
                "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
                "evidence_digests": [ev_p_weak],
                "dependency_ids": []
            }),
            rev,
            "ck-pw",
        )?;
        rev = ck_p_weak["revision"].as_u64().ok_or("rev")?;
        let ck_pw_id = ck_p_weak["result"]["checkpoint_id"]
            .as_str()
            .ok_or("cid")?
            .to_string();
        let _ = record_attested_review(
            &attack_root,
            &ws,
            &mut ws_rev,
            &mut rev,
            &AttestedReviewSpec {
                asg_id: "asg-ckpw",
                run_id: "run-ckpw",
                review_role: "result",
                target_id: &ck_pw_id,
                contract_digest: &cdig,
            },
        )?;
        let acc_pw = run(
            "accept",
            Some(&ck_pw_id),
            json!({
                "outcome": "proof",
                "classification": "analytical",
                "standard": weak_prem_std,
                "dependency_ids": []
            }),
            rev,
            "acc-pw",
        )?;
        rev = acc_pw["revision"].as_u64().ok_or("rev")?;
        let acc_pw_id = acc_pw["result"]["acceptance_id"]
            .as_str()
            .ok_or("aid")?
            .to_string();

        // Under upgraded reduction standard:
        // - For `certificate_upgrade` (analytical reviewed premise with evidence-only step): `audit`,
        //   `deliver-attempt`, and `complete` all enforce inherited `certificate` policy and reject!
        // - For `lean_upgrade` (`certificate` premise): witness solver rejects `lean-kernel` directly,
        //   so `deliver-attempt` marks `root_resolution_eligible == false` and `complete` rejects!
        let audit_weak = execute_search_command_in_verifier_dir(
            &attack_root,
            &SearchCommandRequest {
                command: "audit",
                target: None,
                spec: json!({}),
                workspace_root: Some(&ws),
                expected_revision: None,
                request_id: None,
                is_check: false,
            },
            Some(&verifier_dir),
        )?;
        let del_weak = run(
            "deliver-attempt",
            None,
            json!({"workspace": ws.to_string_lossy()}),
            rev,
            "del-weak",
        );
        if red_std == "certificate" {
            assert_eq!(
                audit_weak["ok"],
                json!(false),
                "{label}: audit must flag inherited certificate violation on premise"
            );
            let err = del_weak
                .err()
                .ok_or("deliver-attempt must reject inherited certificate violation")?;
            assert!(
                err.to_string().contains("evidence_policy_mismatch"),
                "{label}: expected evidence_policy_mismatch, got: {err}"
            );
        } else {
            let del_ok = del_weak?;
            rev = del_ok["revision"].as_u64().ok_or("rev")?;
            ws_rev = ResearchStore::open(&ws, false)?.load_snapshot()?.revision;
            assert_eq!(
                del_ok["result"]["summary"]["state"]["root_resolution_eligible"],
                json!(false),
                "{label}: weaker premise must not satisfy upgraded lean-kernel reduction standard"
            );
        }
        let _ = record_attested_review(
            &attack_root,
            &ws,
            &mut ws_rev,
            &mut rev,
            &AttestedReviewSpec {
                asg_id: "asg-obj",
                run_id: "run-obj",
                review_role: "result",
                target_id: "objective-000001",
                contract_digest: &cdig,
            },
        )?;
        assert!(
            run(
                "complete",
                None,
                json!({"outcome": "proof", "acceptance_ids": [acc_r_id, acc_pw_id], "deliverables": ["proof.tex"]}),
                rev,
                "comp-weak",
            )
            .is_err(),
            "{label}: complete must reject weaker premise under upgraded reduction standard"
        );

        // Positive control: upgrade premise to matching strict standard -> complete succeeds!
        let (ev_p_strong, ft_p_strong) = write_receipt_step_evidence(
            &attack_root,
            "n-prem",
            "step-strong",
            strong_prem_kind,
            "pass",
            (&prem_stmt, &[]),
            &verifier_dir,
        )?;
        let mut ck_ps_spec = json!({
            "kind": "proof",
            "standard": strong_prem_std,
            "obligation_id": ob_p,
            "claim": claim_prem,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [ev_p_strong],
            "dependency_ids": []
        });
        if strong_prem_std == "lean-kernel" {
            ck_ps_spec["formal_target"] = ft_p_strong;
        }
        let ck_ps = run("checkpoint", Some(&nid_p), ck_ps_spec, rev, "ck-ps")?;
        rev = ck_ps["revision"].as_u64().ok_or("rev")?;
        let ck_ps_id = ck_ps["result"]["checkpoint_id"]
            .as_str()
            .ok_or("cid")?
            .to_string();
        let _ = record_attested_review(
            &attack_root,
            &ws,
            &mut ws_rev,
            &mut rev,
            &AttestedReviewSpec {
                asg_id: "asg-ckps",
                run_id: "run-ckps",
                review_role: "result",
                target_id: &ck_ps_id,
                contract_digest: &cdig,
            },
        )?;
        let acc_ps = run(
            "accept",
            Some(&ck_ps_id),
            json!({
                "outcome": "proof",
                "classification": "analytical",
                "standard": strong_prem_std,
                "dependency_ids": []
            }),
            rev,
            "acc-ps",
        )?;
        rev = acc_ps["revision"].as_u64().ok_or("rev")?;
        let acc_ps_id = acc_ps["result"]["acceptance_id"]
            .as_str()
            .ok_or("aid")?
            .to_string();
        let _ = record_attested_review(
            &attack_root,
            &ws,
            &mut ws_rev,
            &mut rev,
            &AttestedReviewSpec {
                asg_id: "asg-obj2",
                run_id: "run-obj2",
                review_role: "result",
                target_id: "objective-000001",
                contract_digest: &cdig,
            },
        )?;
        let comp_ok = run(
            "complete",
            None,
            json!({"outcome": "proof", "acceptance_ids": [acc_r_id, acc_ps_id], "deliverables": ["proof.tex"]}),
            rev,
            "comp-ok",
        )?;
        assert_eq!(comp_ok["result"]["proof_status"], json!("proved"));
    }
    Ok(())
}

// =========================================================================
// 4. P1-2: Structured evidence references resolve through domain validators
//    and enforce consistency with top-level execution_ids.
// =========================================================================
#[test]
fn round10_p1_2_structured_evidence_domain_validation_and_consistency() -> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws");
    let _ = init_study_workspace(&ws, "r10-p12", None)?;
    let store = ResearchStore::open(&ws, false)?;
    let mut rev = store.load_snapshot()?.revision;

    rev = record_cycle(
        &ws,
        json!({"id": "cyc-1", "hypothesis": "H1"}),
        rev,
        "cyc-1",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let ok_out_ref = store
        .build_artifact_store()
        .put_bytes(b"{\"metric\":0.95}\n", "application/json")?;
    rev = record_execution_result(
        &ws,
        json!({
            "id": "exec-ok",
            "cycle_id": "cyc-1",
            "status": "completed",
            "exit_code": 0,
            "ok": true,
            "origin": {"kind": "imported"},
            "outputs": {"metrics": ok_out_ref}
        }),
        rev,
        "exec-ok",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = record_execution_result(
        &ws,
        json!({"id": "exec-fail", "cycle_id": "cyc-1", "status": "failed", "exit_code": 1, "ok": false, "origin": {"kind": "imported"}}),
        rev,
        "exec-fail",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Seed an unverified historical recovery execution, a reading, a valid local_artifact, and a sealed probe_artifact.
    let valid_file = td.path().join("valid-artifact.txt");
    fs::write(&valid_file, b"verified artifact data\n")?;
    rev = record_local_artifact_with_options(
        &ws,
        "art-ok",
        &valid_file,
        "text/plain",
        rev,
        "art-ok",
        false,
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = store.mutate("test.seed_p12", json!({}), rev, "seed-p12", |tx| {
        tx.put_record(
            "execution",
            "exec-unverified-rec",
            json!({
                "id": "exec-unverified-rec",
                "cycle_id": "cyc-1",
                "admission_id": "adm-u",
                "status": "completed",
                "exit_code": 0,
                "evidence_standing": "unverified_historical_recovery",
                "authenticated_completion": false
            }),
        )?;
        tx.put_record(
            "reading",
            "read-ok",
            json!({"id": "read-ok", "version_id": "v1", "summary": "verified reading"}),
        )?;
        tx.put_record(
            "probe_artifact",
            "probe-sealed",
            json!({"id": "probe-sealed", "sealed": true, "artifacts": []}),
        )?;
        Ok(json!({}))
    })?["revision"]
        .as_u64()
        .ok_or("rev")?;

    let bad_assessments = [
        (
            "missing_execution_id",
            json!({"id": "asmt-b0", "cycle_id": "cyc-1", "disposition": "supported", "result": {"statement": "S", "evidence": [{"execution_id": "exec-missing"}]}}),
        ),
        (
            "failed_execution_id",
            json!({"id": "asmt-b1", "cycle_id": "cyc-1", "disposition": "supported", "result": {"statement": "S", "evidence": [{"execution_id": "exec-fail"}]}}),
        ),
        (
            "unverified_recovery_execution_id",
            json!({"id": "asmt-b2", "cycle_id": "cyc-1", "disposition": "supported", "result": {"statement": "S", "evidence": [{"execution_id": "exec-unverified-rec"}]}}),
        ),
        (
            "missing_reading_id",
            json!({"id": "asmt-b3", "cycle_id": "cyc-1", "disposition": "supported", "result": {"statement": "S", "evidence": [{"reading_id": "read-missing"}]}}),
        ),
        (
            "missing_artifact_id",
            json!({"id": "asmt-b4", "cycle_id": "cyc-1", "disposition": "supported", "result": {"statement": "S", "evidence": [{"artifact_id": "art-missing"}]}}),
        ),
        (
            "sealed_probe_artifact_id",
            json!({"id": "asmt-b5", "cycle_id": "cyc-1", "disposition": "supported", "result": {"statement": "S", "evidence": [{"artifact_id": "probe-sealed"}]}}),
        ),
        (
            "undeclared_execution_in_evidence",
            json!({"id": "asmt-b6", "cycle_id": "cyc-1", "disposition": "supported", "execution_ids": ["exec-ok"], "result": {"statement": "S", "evidence": [{"execution_id": "exec-other-undeclared"}]}}),
        ),
        (
            "ok_true_with_invalid_nested_execution",
            json!({"id": "asmt-b7", "cycle_id": "cyc-1", "disposition": "supported", "result": {"ok": true, "statement": "S", "evidence": [{"execution_id": "exec-unverified-rec"}]}}),
        ),
    ];

    for (idx, (label, payload)) in bad_assessments.iter().enumerate() {
        let aid = payload["id"].as_str().ok_or("aid")?;
        rev = record_cycle_assessment(&ws, payload.clone(), rev, &format!("ba-{idx}"))?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let err = record_checkpoint(
            &ws,
            json!({"id": format!("cp-b-{idx}"), "cycle_id": "cyc-1", "status": "valid", "assessment_id": aid}),
            rev,
            &format!("bcp-{idx}"),
        )
        .err()
        .ok_or_else(|| format!("bad structured evidence '{label}' must be rejected"))?;
        assert!(
            err.to_string()
                .contains("checkpoint_assessment_not_positive"),
            "unexpected error for '{label}': {err}"
        );
    }
    assert_eq!(
        evaluate_research_gate(&ws, "verification")?["ready"],
        json!(false)
    );

    // Positive control: resolved execution_id + reading_id + local_artifact passes and unlocks verification gate!
    rev = record_cycle_assessment(
        &ws,
        json!({
            "id": "asmt-good",
            "cycle_id": "cyc-1",
            "disposition": "supported",
            "execution_ids": ["exec-ok"],
            "result": {
                "statement": "Verified measurement backed by resolved store records.",
                "evidence": [
                    {
                        "kind": "result",
                        "execution_id": "exec-ok",
                        "output_id": "metrics",
                        "artifact": ok_out_ref,
                        "locator": {"kind": "json", "pointer": "/metric", "value": 0.95}
                    },
                    {"kind": "source", "reading_id": "read-ok", "version_id": "v1"},
                    {"kind": "artifact", "artifact_id": "art-ok"}
                ]
            }
        }),
        rev,
        "good-a",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let _ = record_checkpoint(
        &ws,
        json!({"id": "cp-good", "cycle_id": "cyc-1", "status": "valid", "assessment_id": "asmt-good"}),
        rev,
        "good-cp",
    )?;
    assert_eq!(
        evaluate_research_gate(&ws, "verification")?["ready"],
        json!(true)
    );
    Ok(())
}

// =========================================================================
// 5. P1-3: Live native auxiliary standing revalidates the assignment's
//    blind-packet CAS artifact, canonical native_packet, subject_envelope,
//    and attestation_output_digest.
// =========================================================================
#[test]
fn round10_p1_3_live_native_blind_packet_and_subject_envelope_revalidation() -> TestResult {
    let td = tempdir()?;
    let verifier_td = tempdir()?;
    let verifier_dir = verifier_td.path().join("verifier");
    let ws = td.path().join("ws");
    let stmt = "For every integer n >= 1, live blind-packet property B_r10(n) holds uniformly.";
    let mut ws_rev = init_problem_with_openai_route(&ws, stmt)?;
    let attack_root = td.path().join("attack");
    seed_study_blobs(&attack_root)?;
    let run = |cmd: &'static str, target: Option<&str>, spec: Value, rev: u64, req: &str| {
        execute_search_command_in_verifier_dir(
            &attack_root,
            &SearchCommandRequest {
                command: cmd,
                target,
                spec,
                workspace_root: Some(&ws),
                expected_revision: Some(rev),
                request_id: Some(req),
                is_check: false,
            },
            Some(&verifier_dir),
        )
    };

    let contract = build_contract("n-root", stmt, "lean-kernel", &[]);
    let claim_root = contract["original_claim"].clone();
    let init_res = run("init", None, contract, 0, "init")?;
    let mut rev = init_res["revision"].as_u64().ok_or("rev")?;
    let cdig = init_res["result"]["contract_digest"]
        .as_str()
        .ok_or("cdig")?
        .to_string();
    rev = run(
        "focus",
        None,
        json!({"session_id": "antigravity:p13", "focus_request_id": "f-p13"}),
        rev,
        "foc",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    let p = run(
        "propose",
        None,
        build_proposal("analytic", "n-root", claim_root.clone(), None, None),
        rev,
        "pr",
    )?;
    rev = p["revision"].as_u64().ok_or("rev")?;
    let pid = p["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    let _ = record_attested_review(
        &attack_root,
        &ws,
        &mut ws_rev,
        &mut rev,
        &AttestedReviewSpec {
            asg_id: "asg-p",
            run_id: "run-p",
            review_role: "proposal",
            target_id: &pid,
            contract_digest: &cdig,
        },
    )?;
    let adm = run("admit", Some(&pid), json!({}), rev, "adm")?;
    rev = adm["revision"].as_u64().ok_or("rev")?;
    let nid = adm["result"]["node_id"].as_str().ok_or("nid")?.to_string();
    rev = run(
        "begin",
        Some(&nid),
        json!({"move": 1, "author_id": "author-1"}),
        rev,
        "beg",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let (ev, ft) = write_receipt_step_evidence(
        &attack_root,
        "n-root",
        "step-lean",
        "lean",
        "pass",
        (stmt, &[]),
        &verifier_dir,
    )?;
    let ck = run(
        "checkpoint",
        Some(&nid),
        json!({
            "kind": "proof",
            "standard": "lean-kernel",
            "obligation_id": "obligation-000001",
            "claim": claim_root,
            "formal_target": ft,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [ev]
        }),
        rev,
        "ck",
    )?;
    rev = ck["revision"].as_u64().ok_or("rev")?;
    let ck_id = ck["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();
    let out_sha = record_attested_review(
        &attack_root,
        &ws,
        &mut ws_rev,
        &mut rev,
        &AttestedReviewSpec {
            asg_id: "asg-ck",
            run_id: "run-ck",
            review_role: "result",
            target_id: &ck_id,
            contract_digest: &cdig,
        },
    )?;
    let acc = run(
        "accept",
        Some(&ck_id),
        json!({"outcome": "proof", "classification": "analytical", "standard": "lean-kernel", "dependency_ids": []}),
        rev,
        "acc",
    )?;
    rev = acc["revision"].as_u64().ok_or("rev")?;
    let acc_id = acc["result"]["acceptance_id"]
        .as_str()
        .ok_or("aid")?
        .to_string();
    let delivered = run(
        "deliver-attempt",
        None,
        json!({"workspace": ws.to_string_lossy()}),
        rev,
        "del",
    )?;
    let native_dig = delivered["result"]["native_attempt_digest"]
        .as_str()
        .ok_or("dig")?
        .to_string();
    assert_eq!(
        delivered["result"]["summary"]["acceptances"][0]["attestation_output_digest"],
        json!(out_sha)
    );

    let store = ResearchStore::open(&ws, false)?;
    let snap_clean = store.load_snapshot()?;
    let artifacts = store.build_artifact_store();
    let aux = json!([{
        "id": "aux-p13",
        "statement": stmt,
        "strength_class": "strong_local",
        "weakest_sufficient": {"statement": stmt, "surplus_justification": null},
        "support_ref": {"kind": "result", "id": acc_id},
        "verification_standing": "formally_checked",
        "falsification_audit": null
    }]);
    validate_auxiliary_claims_in_verifier_dir(&aux, &snap_clean, &artifacts, Some(&verifier_dir))?;

    // (a) Replacing assignment.packet with a valid CAS artifact carrying a mutated subject_envelope.contract_digest must fail!
    let asg_rec = snap_clean
        .get_record("review_assignment", "asg-ck")
        .ok_or("asg-ck")?;
    let pkt_ref: ArtifactRef = serde_json::from_value(asg_rec["packet"].clone())?;
    let orig_pkt_json: Value = serde_json::from_slice(&artifacts.read_verified(&pkt_ref)?)?;
    let mut pkt_json = orig_pkt_json.clone();
    pkt_json["review_subject"]["subject_envelope"]["contract_digest"] = json!("b".repeat(64));
    let forged_pkt_ref = artifacts.put_bytes(
        encode_canonical_json(&pkt_json)?.as_bytes(),
        "application/json",
    )?;
    let mut snap_bad_env = snap_clean.clone();
    if let Some(rec) = snap_bad_env
        .records
        .get_mut("review_assignment")
        .and_then(|m| m.get_mut("asg-ck"))
    {
        rec.value["packet"] = serde_json::to_value(&forged_pkt_ref)?;
    }
    let err_env = validate_auxiliary_claims_in_verifier_dir(
        &aux,
        &snap_bad_env,
        &artifacts,
        Some(&verifier_dir),
    )
    .err()
    .ok_or("altered blind-packet subject_envelope must invalidate standing")?;
    assert!(
        err_env
            .to_string()
            .contains("native_review_attestation_invalid"),
        "expected native_review_attestation_invalid, got: {err_env}"
    );

    // (a2) Replacing assignment.packet with a valid CAS artifact mutating ONLY subject_envelope.packet_sha256
    // (while keeping checkpoint_sha256 intact) must also fail!
    let mut pkt_bad_pkt_sha = orig_pkt_json;
    pkt_bad_pkt_sha["review_subject"]["subject_envelope"]["packet_sha256"] = json!("d".repeat(64));
    let forged_pkt_sha_ref = artifacts.put_bytes(
        encode_canonical_json(&pkt_bad_pkt_sha)?.as_bytes(),
        "application/json",
    )?;
    let mut snap_bad_pkt_sha = snap_clean.clone();
    if let Some(rec) = snap_bad_pkt_sha
        .records
        .get_mut("review_assignment")
        .and_then(|m| m.get_mut("asg-ck"))
    {
        rec.value["packet"] = serde_json::to_value(&forged_pkt_sha_ref)?;
    }
    let err_pkt_sha = validate_auxiliary_claims_in_verifier_dir(
        &aux,
        &snap_bad_pkt_sha,
        &artifacts,
        Some(&verifier_dir),
    )
    .err()
    .ok_or("packet_sha256-only mutation in subject_envelope must invalidate standing")?;
    assert!(
        err_pkt_sha
            .to_string()
            .contains("native_review_attestation_invalid"),
        "expected native_review_attestation_invalid, got: {err_pkt_sha}"
    );

    // (b) Tampering attestation_output_digest on delivered acceptance must fail!
    let mut snap_bad_out = snap_clean.clone();
    if let Some(rec) = snap_bad_out
        .records
        .get_mut("native_attempt")
        .and_then(|m| m.get_mut(&native_dig))
    {
        rec.value["acceptances"][0]["attestation_output_digest"] = json!("c".repeat(64));
    }
    let err_out = validate_auxiliary_claims_in_verifier_dir(
        &aux,
        &snap_bad_out,
        &artifacts,
        Some(&verifier_dir),
    )
    .err()
    .ok_or("mismatched attestation_output_digest must fail")?;
    assert!(
        err_out
            .to_string()
            .contains("native_review_output_mismatch"),
        "expected native_review_output_mismatch, got: {err_out}"
    );

    // (c) Corrupting original blind-packet CAS bytes on disk must fail live validation!
    let pkt_disk = ws.join(&pkt_ref.path);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&pkt_disk, fs::Permissions::from_mode(0o644))?;
    }
    fs::write(&pkt_disk, b"corrupted packet bytes")?;
    let err_corrupt = validate_auxiliary_claims_in_verifier_dir(
        &aux,
        &snap_clean,
        &artifacts,
        Some(&verifier_dir),
    )
    .err()
    .ok_or("corrupted blind-packet CAS blob must invalidate standing")?;
    assert!(
        err_corrupt
            .to_string()
            .contains("native_review_attestation_invalid"),
        "expected native_review_attestation_invalid, got: {err_corrupt}"
    );
    Ok(())
}

// =========================================================================
// 6. P1-4, P1-5, P1-9: Combined unsealed-terminal + spawned classification,
//    staged temp-leaf swap detection across publication, and newly introduced
//    unsealed outputs detected during recovery.
// =========================================================================
#[tokio::test]
async fn round10_p1_4_p1_5_p1_9_recovery_classification_leaf_swap_and_new_unsealed_outputs()
-> TestResult {
    // --- P1-4: Unsealed terminal.json + stdout + missing launch_supervision must stay recovery_required! ---
    {
        let td = tempdir()?;
        let ws = td.path().join("ws-p14");
        let _ = init_study_workspace(&ws, "r10-p14", None)?;
        let store = ResearchStore::open(&ws, false)?;
        let rev = store.load_snapshot()?.revision;
        let run_dir = ws.join("research/runs/run-p14");
        fs::create_dir_all(&run_dir)?;
        fs::write(run_dir.join("stdout"), b"partial output\n")?;
        fs::write(
            run_dir.join("terminal.json"),
            b"{\"status\":\"completed\"}\n",
        )?;
        let p14_bind_base = json!({
            "admission_id": "adm-p14",
            "cycle_id": "cyc-1",
            "script": "experiment/code/p14.py",
            "backend": "local",
            "layout_version": 2
        });
        let p14_bind_dig = compute_canonical_digest(&p14_bind_base)?;
        let mut p14_bind_rec = p14_bind_base;
        p14_bind_rec["id"] = json!("adm-p14");
        p14_bind_rec["binding_digest"] = json!(p14_bind_dig);
        let rev = store.mutate("test.seed_p14", json!({}), rev, "seed-p14", |tx| {
            tx.put_record(
                "execution_admission",
                "adm-p14",
                json!({
                    "id": "adm-p14",
                    "admission_id": "adm-p14",
                    "cycle_id": "cyc-1",
                    "script": "experiment/code/p14.py",
                    "backend": "local",
                    "binding_digest": p14_bind_dig
                }),
            )?;
            let p14_inv = "a".repeat(64);
            tx.put_record("execution_binding", "adm-p14", p14_bind_rec)?;
            tx.put_record(
                "execution_request_claim",
                "req-p14",
                json!({
                    "id": "req-p14",
                    "request_id": "req-p14",
                    "admission_id": "adm-p14",
                    "generation_id": "gen-p14",
                    "invocation_digest": p14_inv,
                    "status": "active"
                }),
            )?;
            tx.put_record(
                "execution_prelaunch",
                "adm-p14",
                json!({
                    "id": "adm-p14",
                    "admission_id": "adm-p14",
                    "cycle_id": "cyc-1",
                    "binding_digest": p14_bind_dig,
                    "run_id": "run-p14",
                    "generation_id": "gen-p14",
                    "request_id": "req-p14",
                    "invocation_digest": p14_inv,
                    "status": "claimed",
                    "protocol_version": 2
                }),
            )?;
            Ok(json!({}))
        })?["revision"]
            .as_u64()
            .ok_or("rev")?;

        let prev = preview_reconcile_experiment_run(
            &ws,
            json!({"admission_id": "adm-p14"}),
            rev,
            "__check-p14",
        )?;
        assert_eq!(prev["preview"]["status"], json!("recovery_required"));
        assert_eq!(prev["preview"]["interrupted_stage"], json!("spawned"));
        assert_eq!(prev["preview"]["ownership_established"], json!(false));

        let rec = reconcile_experiment_run(
            &ws,
            json!({"admission_id": "adm-p14", "reason": "check combined state"}),
            rev,
            "rec-p14",
        )?;
        assert_eq!(rec["result"]["status"], json!("recovery_required"));
        assert_eq!(rec["result"]["interrupted_stage"], json!("spawned"));
        let rev2 = rec["revision"].as_u64().ok_or("rev")?;
        let confirm_err = reconcile_experiment_run(
            &ws,
            json!({
                "admission_id": "adm-p14",
                "confirm_terminated": true,
                "termination_evidence": "operator claims stopped"
            }),
            rev2,
            "rec-p14-confirm",
        )
        .err()
        .ok_or("unestablished ownership must refuse confirm_terminated")?;
        assert!(
            confirm_err
                .to_string()
                .contains("execution_ownership_unestablished"),
            "expected execution_ownership_unestablished, got: {confirm_err}"
        );
    }

    // --- P1-5 & P1-9: Real completed v2 run with optional output absent ---
    {
        let td = tempdir()?;
        let ws = td.path().join("ws-p15-p19");
        let _ = init_study_workspace(&ws, "r10-p15", None)?;
        fs::create_dir_all(ws.join("experiment/code"))?;
        fs::write(
            ws.join("experiment/code/exp.py"),
            b"import json\nprint(json.dumps({'metric': 7.5}))\n",
        )?;
        let store = ResearchStore::open(&ws, false)?;
        let mut rev = store.load_snapshot()?.revision;
        rev = record_cycle(&ws, json!({"id": "cyc-1", "hypothesis": "H"}), rev, "cyc")?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = record_execution_admission(
            &ws,
            json!({
                "id": "adm-1",
                "cycle_id": "cyc-1",
                "command": {"argv": ["python3", "code/exp.py"], "seed": 11}
            }),
            rev,
            "adm",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = exactory_core::execution::bind_experiment_run_request(
            &ws,
            &exactory_core::execution::RunBindingRequest {
                admission_id: "adm-1".into(),
                cycle_id: Some("cyc-1".into()),
                script: "code/exp.py".into(),
                interpreter: Some("python3".into()),
                backend: "local".into(),
                timeout_seconds: 30.0,
                seed: Some(11),
                inputs: vec![],
                declared_outputs: None,
                outputs: Some(vec![exactory_core::execution::RunOutputEntry::Spec(
                    exactory_core::execution::DeclaredOutputSpec {
                        id: Some("opt".into()),
                        requirement_id: None,
                        path: "opt.txt".into(),
                        media_type: Some("text/plain".into()),
                        optional: true,
                    },
                )]),
                metric_output: None,
                args: None,
                usage_unit: None,
            },
            rev,
            "bind",
            false,
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;

        let summary = run_admitted_experiment(
            &ws,
            &RunExperimentOptions {
                script: "code/exp.py".into(),
                backend: "local".into(),
                timeout_seconds: 30.0,
                seed: Some(11),
                admission_id: "adm-1".into(),
                expected_revision: Some(rev),
                request_id: "run-1".into(),
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            },
        )
        .await?;
        assert_eq!(summary["metric"], json!(7.5));

        // Seed a clean pre-finalization terminal_sealed workspace (missing summary.json and execution_observation).
        let snap = store.load_snapshot()?;
        let src_adm = snap
            .get_record("execution_admission", "adm-1")
            .cloned()
            .ok_or("adm")?;
        let src_bind = snap
            .get_record("execution_binding", "adm-1")
            .cloned()
            .ok_or("bind")?;
        let pre = snap
            .get_record("execution_prelaunch", "adm-1")
            .cloned()
            .ok_or("pre")?;
        let run_id = pre["run_id"].as_str().ok_or("run_id")?.to_string();
        let src_run_dir = ws.join("research/runs").join(&run_id);
        let mut sealed_pre = pre.clone();
        sealed_pre["status"] = json!("terminal_sealed");
        if let Some(obj) = sealed_pre.as_object_mut() {
            obj.remove("execution_id");
        }
        let src_arts = store.build_artifact_store();
        let receipt_ref: ArtifactRef =
            serde_json::from_value(sealed_pre["terminal_receipt"].clone())?;
        let receipt_bytes = src_arts.read_verified(&receipt_ref)?;
        let log_ref: ArtifactRef = serde_json::from_value(summary["log_artifact"].clone())?;
        let log_bytes = src_arts.read_verified(&log_ref)?;

        let ws_rec = td.path().join("ws-rec-p15-p19");
        let _ = init_study_workspace(&ws_rec, "r10-rec-p15-p19", None)?;
        let store_rec = ResearchStore::open(&ws_rec, false)?;
        let arts_rec = store_rec.build_artifact_store();
        let _ = arts_rec.put_bytes(&receipt_bytes, &receipt_ref.media_type)?;
        let _ = arts_rec.put_bytes(&log_bytes, &log_ref.media_type)?;
        let run_dir = ws_rec.join("research/runs").join(&run_id);
        fs::create_dir_all(run_dir.join("work"))?;
        for fname in [
            "config.json",
            "stdout",
            "stderr",
            "spawn.json",
            "terminal.json",
        ] {
            if src_run_dir.join(fname).is_file() {
                fs::copy(src_run_dir.join(fname), run_dir.join(fname))?;
            }
        }
        let src_req_id = sealed_pre["request_id"]
            .as_str()
            .ok_or("req_id")?
            .to_string();
        let mut src_req_claim = snap
            .get_record("execution_request_claim", &src_req_id)
            .ok_or("req_claim")?
            .clone();
        src_req_claim["status"] = json!("active");
        let _ =
            store_rec.mutate_serialized("execution.prelaunch", json!({}), "pl-s", |tx, _| {
                tx.put_record("execution_admission", "adm-1", src_adm.clone())?;
                tx.put_record("execution_binding", "adm-1", src_bind.clone())?;
                tx.put_record(
                    "execution_request_claim",
                    &src_req_id,
                    src_req_claim.clone(),
                )?;
                tx.put_record("execution_prelaunch", "adm-1", sealed_pre.clone())?;
                Ok(json!({}))
            })?;
        let rev_sealed =
            store_rec.mutate_serialized("test.seed_p15_p19", json!({}), "s", |tx, _| {
                tx.put_record("execution_prelaunch", "adm-1", sealed_pre.clone())?;
                Ok(json!({}))
            })?["revision"]
                .as_u64()
                .ok_or("rev")?;
        let sum_path = run_dir.join("summary.json");
        let ws = ws_rec;

        // P1-9: Introducing previously absent optional output `work/opt.txt` on disk must fail recovery!
        let opt_disk = run_dir.join("work/opt.txt");
        fs::write(&opt_disk, b"injected late output\n")?;
        let p19_err = preview_reconcile_experiment_run(
            &ws,
            json!({"admission_id": "adm-1"}),
            rev_sealed,
            "__check-p19",
        )
        .err()
        .ok_or("newly introduced unsealed optional output must fail recovery")?;
        assert!(
            p19_err
                .to_string()
                .contains("newly introduced unsealed output"),
            "expected newly introduced unsealed output error, got: {p19_err}"
        );
        fs::remove_file(&opt_disk)?;

        // P1-9 sibling: introducing previously absent `work/results/exp.json` must also fail recovery!
        fs::create_dir_all(run_dir.join("work/results"))?;
        let fallback_disk = run_dir.join("work/results/exp.json");
        fs::write(&fallback_disk, b"{\"metric\": 999}\n")?;
        let p19_fb_err = preview_reconcile_experiment_run(
            &ws,
            json!({"admission_id": "adm-1"}),
            rev_sealed,
            "__check-p19-fb",
        )
        .err()
        .ok_or("newly introduced unsealed fallback metric file must fail recovery")?;
        assert!(
            p19_fb_err
                .to_string()
                .contains("newly introduced unsealed output"),
            "expected newly introduced unsealed output error, got: {p19_fb_err}"
        );
        fs::remove_file(&fallback_disk)?;

        // P1-5 (Unix): Replacing the staged `.summary.json.*.recover.tmp` leaf inside the ORIGINAL
        // run directory before publication must abort with `unsafe_run_directory` and NEVER publish `summary.json`!
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let run_dir_hook = run_dir.clone();
            let hook = move |file_name: &str| -> exactory_core::error::CoreResult<()> {
                if file_name == "summary.json" {
                    let prefix = ".summary.json.";
                    for entry in fs::read_dir(&run_dir_hook)
                        .map_err(|e| exactory_core::error::CoreError::format_io(&run_dir_hook, e))?
                    {
                        let entry = entry.map_err(|e| {
                            exactory_core::error::CoreError::format_io(&run_dir_hook, e)
                        })?;
                        let name = entry.file_name().to_string_lossy().to_string();
                        if name.starts_with(prefix) && name.ends_with(".recover.tmp") {
                            let tmp_path = entry.path();
                            fs::remove_file(&tmp_path).map_err(|e| {
                                exactory_core::error::CoreError::format_io(&tmp_path, e)
                            })?;
                            fs::write(&tmp_path, b"{\"tampered\":true}\n").map_err(|e| {
                                exactory_core::error::CoreError::format_io(&tmp_path, e)
                            })?;
                            fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o400))
                                .map_err(|e| {
                                    exactory_core::error::CoreError::format_io(&tmp_path, e)
                                })?;
                        }
                    }
                }
                Ok(())
            };
            let leaf_err = reconcile_experiment_run_with_publish_hook(
                &ws,
                json!({"admission_id": "adm-1", "reason": "leaf swap race"}),
                rev_sealed,
                "rec-leaf-swap",
                Some(&hook),
            )
            .err()
            .ok_or("staged leaf replacement must abort publication")?;
            assert!(
                leaf_err.to_string().contains("unsafe_run_directory"),
                "expected unsafe_run_directory, got: {leaf_err}"
            );
            assert!(
                !sum_path.exists(),
                "summary.json must never be created after staged leaf swap"
            );
        }

        // Positive control: clean reconciliation without tampering reconstructs summary.json cleanly!
        let rec_ok = reconcile_experiment_run(
            &ws,
            json!({"admission_id": "adm-1", "reason": "clean recover"}),
            rev_sealed,
            "rec-clean-ok",
        )?;
        assert_eq!(rec_ok["result"]["status"], json!("recovered_terminal"));
        assert!(sum_path.is_file());
    }
    Ok(())
}

// =========================================================================
// 7. P1-6, P1-7, P1-8, P2-3, P2-4: Guarded sealed-file reads across all
//    ordinary ingestion paths, admission-membership plan freezing, Colab
//    worker job_sha256 & pre-STARTED workspace reservation, probe input
//    forwarding + read_outputs verification, and historical non-local replay.
// =========================================================================
#[tokio::test]
async fn round10_p1_6_p1_7_p1_8_p2_3_p2_4_sealed_reads_membership_colab_probe_and_replay()
-> TestResult {
    // --- P1-6, P1-7, P2-3: Sealed artifact guards, membership-only plan freeze, probe inputs + read_outputs ---
    {
        let td = tempdir()?;
        let ws = td.path().join("ws-p16");
        let _ = init_study_workspace(&ws, "r10-p16", None)?;
        let store = ResearchStore::open(&ws, false)?;
        let artifacts = store.build_artifact_store();
        let sealed_ref = artifacts.put_sealed(b"top secret sealed probe bytes\n", "text/plain")?;
        let sealed_abs = ws.join(&sealed_ref.path);
        let rev = store.load_snapshot()?.revision;

        // P1-6: record_local_artifact_with_options (BOTH check_only=true and false), ArtifactStore::put_file,
        // and import_fulltext_file_with_options (BOTH check_only=true and false) must reject sealed files!
        for is_check in [true, false] {
            let err_art = record_local_artifact_with_options(
                &ws,
                "art-sealed",
                &sealed_abs,
                "text/plain",
                rev,
                "req-art-sealed",
                is_check,
            )
            .err()
            .ok_or("record_local_artifact must reject sealed file")?;
            assert!(
                err_art.to_string().contains("artifact_sealed"),
                "expected artifact_sealed for record_local_artifact (check={is_check}), got: {err_art}"
            );

            let err_ft = import_fulltext_file_with_options(
                &ws,
                "arxiv:2401.00001v1",
                &sealed_abs,
                &FulltextOrigin {
                    saved_by: "test".into(),
                    obtained_from: "local".into(),
                    obtained_at: "2026-12-16T00:00:00Z".into(),
                    statement: "test".into(),
                },
                "req-ft-sealed",
                rev,
                FulltextImportOptions {
                    check_only: is_check,
                    ..FulltextImportOptions::default()
                },
            )
            .err()
            .ok_or("import_fulltext must reject sealed file")?;
            assert!(
                err_ft.to_string().contains("artifact_sealed"),
                "expected artifact_sealed for import_fulltext (check={is_check}), got: {err_ft}"
            );
        }
        let err_put = artifacts
            .put_file(&sealed_abs, "text/plain")
            .err()
            .ok_or("ArtifactStore::put_file must reject sealed file")?;
        assert!(
            err_put.to_string().contains("artifact_sealed"),
            "expected artifact_sealed for put_file, got: {err_put}"
        );

        // P2-3: Probe forwards staged inputs in documented order and validates + hashes read_outputs!
        let script_path = td.path().join("probe_script.py");
        let in0_path = td.path().join("a.txt");
        let in1_path = td.path().join("b.txt");
        fs::write(&in0_path, b"alpha")?;
        fs::write(&in1_path, b"beta")?;
        fs::write(
            &script_path,
            b"import json, sys\nargs = sys.argv[1:]\ndata = [open(p).read() for p in args]\nwith open('out.json', 'w') as f:\n    json.dump({'args': args, 'data': data}, f)\nprint('ARGS=' + ','.join(args))\n",
        )?;

        // Invalid read_output path format -> refused before launch!
        let err_ro_fmt = run_exploratory_probe(
            &ws,
            &ProbeOptions {
                id: "prb-bad-fmt".into(),
                question: "Check read_outputs format".into(),
                script: script_path.clone(),
                inputs: vec![in0_path.clone(), in1_path.clone()],
                output_dir: ".".into(),
                timeout_seconds: 15.0,
                observation: String::new(),
                cycle_id: Some("cyc-open".into()),
                program_path: Some("code/probe_script.py".into()),
                read_outputs: vec!["out.json".into()],
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            },
        )
        .await
        .err()
        .ok_or("read_output without work/ prefix must fail")?;
        assert!(
            err_ro_fmt.to_string().contains("probe_read_output_invalid"),
            "expected probe_read_output_invalid, got: {err_ro_fmt}"
        );

        // Unproduced read_output path -> fails closed with probe_read_output_missing!
        let err_ro_miss = run_exploratory_probe(
            &ws,
            &ProbeOptions {
                id: "prb-missing-ro".into(),
                question: "Check missing read_output".into(),
                script: script_path.clone(),
                inputs: vec![in0_path.clone(), in1_path.clone()],
                output_dir: ".".into(),
                timeout_seconds: 15.0,
                observation: String::new(),
                cycle_id: Some("cyc-open".into()),
                program_path: Some("code/probe_script.py".into()),
                read_outputs: vec!["work/never_created.json".into()],
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            },
        )
        .await
        .err()
        .ok_or("missing declared read_output must fail closed")?;
        assert!(
            err_ro_miss
                .to_string()
                .contains("probe_read_output_missing"),
            "expected probe_read_output_missing, got: {err_ro_miss}"
        );

        // Positive control: staged inputs forwarded in order + read_outputs verified & hashed!
        let prb_ok = run_exploratory_probe(
            &ws,
            &ProbeOptions {
                id: "prb-ok".into(),
                question: "Check inputs and disclosures".into(),
                script: script_path.clone(),
                inputs: vec![in0_path.clone(), in1_path.clone()],
                output_dir: ".".into(),
                timeout_seconds: 15.0,
                observation: String::new(),
                cycle_id: Some("cyc-open".into()),
                program_path: Some("code/probe_script.py".into()),
                read_outputs: vec!["work/out.json".into(), "stdout".into()],
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            },
        )
        .await?;
        let prb_res = &prb_ok["result"];
        assert_eq!(prb_res["outputs_unread"], json!(false));
        let stdout_ref: ArtifactRef = serde_json::from_value(prb_res["stdout"].clone())?;
        let stdout_txt = String::from_utf8(artifacts.read_verified(&stdout_ref)?)?;
        assert!(
            stdout_txt.contains("ARGS=inputs/0/a.txt,inputs/1/b.txt"),
            "expected forwarded staged input args in stdout, got: {stdout_txt}"
        );
        let out_entry = prb_res["outputs"]
            .as_array()
            .and_then(|arr| arr.iter().find(|e| e["path"] == json!("out.json")))
            .ok_or("out.json captured output")?;
        let out_sha = out_entry["artifact"]["sha256"].as_str().ok_or("out sha")?;
        assert_eq!(
            prb_res["read_outputs"],
            json!([
                {"path": "work/out.json", "sha256": out_sha},
                {"path": "stdout", "sha256": stdout_ref.sha256}
            ])
        );

        // P1-7: Admission-membership-only cycle_plan (plan id != cycle_id, no cycle_id field)
        // MUST freeze preplan probes in BOTH early check AND serialized launch transaction!
        let mut rev_m = store.load_snapshot()?.revision;
        rev_m = record_cycle(
            &ws,
            json!({"id": "cyc-mem", "hypothesis": "H-mem"}),
            rev_m,
            "cyc-mem",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev_m = record_execution_admission(
            &ws,
            json!({"id": "adm-mem", "cycle_id": "cyc-mem", "command": {"argv": ["python3", "code/exp.py"]}}),
            rev_m,
            "adm-mem",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;

        // Concurrent serialized-launch test: commit membership-only cycle_plan inside `on_staged_before_launch`!
        let ws_hook = ws.clone();
        let err_conc = run_exploratory_probe_with_launch_hook(
            &ws,
            &ProbeOptions {
                id: "prb-mem-conc".into(),
                question: "Check concurrent membership plan freeze".into(),
                script: script_path.clone(),
                inputs: vec![in0_path.clone()],
                output_dir: ".".into(),
                timeout_seconds: 15.0,
                observation: String::new(),
                cycle_id: Some("cyc-mem".into()),
                program_path: Some("code/probe_script.py".into()),
                read_outputs: vec![],
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            },
            Some(move || {
                let _ = record_cycle_plan(
                    &ws_hook,
                    json!({"id": "plan-membership-only", "admissions": ["adm-mem"]}),
                    rev_m,
                    "plan-mem-only",
                )?;
                Ok(())
            }),
        )
        .await
        .err()
        .ok_or("concurrent membership-only cycle_plan must freeze probe launch")?;
        assert!(
            err_conc.to_string().contains("preplan_cycle_frozen"),
            "expected preplan_cycle_frozen, got: {err_conc}"
        );

        // Early snapshot check after membership-only plan is committed also fails immediately!
        let err_early = run_exploratory_probe(
            &ws,
            &ProbeOptions {
                id: "prb-mem-early".into(),
                question: "Check early membership plan freeze".into(),
                script: script_path,
                inputs: vec![in0_path],
                output_dir: ".".into(),
                timeout_seconds: 15.0,
                observation: String::new(),
                cycle_id: Some("cyc-mem".into()),
                program_path: Some("code/probe_script.py".into()),
                read_outputs: vec![],
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            },
        )
        .await
        .err()
        .ok_or("committed membership-only cycle_plan must freeze early probe check")?;
        assert!(
            err_early.to_string().contains("preplan_cycle_frozen"),
            "expected preplan_cycle_frozen, got: {err_early}"
        );
    }

    // --- P1-8: Colab stale worker job_sha256, empty admission_id, and pre-STARTED workspace reservation ---
    {
        let td = tempdir()?;
        let sync_root = td.path().join("colab-sync");
        let job_dir = sync_root.join("jobs/job-r10");
        fs::create_dir_all(&job_dir)?;
        let script_bytes = b"print('hello colab')\n";
        fs::write(job_dir.join("run.py"), script_bytes)?;
        let config = json!({
            "script": "run.py",
            "interpreter": "python3",
            "timeout_seconds": 30.0,
            "files": [{"path": "run.py", "sha256": compute_sha256_hex(script_bytes)}]
        });
        let config_sha = compute_canonical_digest(&config)?;
        let job_doc = json!({
            "schema_version": 2,
            "job_id": "job-r10",
            "admission_id": "adm-r10",
            "config_sha256": config_sha,
            "config": config
        });
        let job_sha = compute_canonical_digest(&job_doc)?;
        fs::write(job_dir.join("job.json"), encode_canonical_json(&job_doc)?)?;
        fs::write(job_dir.join("READY"), format!("{job_sha}\n"))?;

        // (a) Stale PROCESSED worker with mismatched job_sha256 must NOT execute even with matching GO!
        let stale_worker = json!({
            "worker_nonce": "nonce_stale_1234",
            "runtime": {"kind": "test"},
            "job_sha256": "0".repeat(64)
        });
        fs::write(
            job_dir.join("PROCESSED"),
            encode_canonical_json(&stale_worker)?,
        )?;
        fs::write(
            job_dir.join("GO-nonce_stale_1234"),
            encode_canonical_json(&json!({
                "admission_id": "adm-r10",
                "job_sha256": job_sha,
                "worker": stale_worker
            }))?,
        )?;
        let scan_stale = serve_colab_once(&sync_root, DEFAULT_STREAM_LIMIT_BYTES).await?;
        assert!(scan_stale.executed.is_none());
        assert!(!job_dir.join("STARTED-nonce_stale_1234").exists());

        // (a2) Empty admission_id in job.json must NOT execute even with matching GO and worker!
        let empty_adm_dir = sync_root.join("jobs/job-empty-adm");
        fs::create_dir_all(&empty_adm_dir)?;
        fs::write(empty_adm_dir.join("run.py"), script_bytes)?;
        let empty_adm_doc = json!({
            "schema_version": 2,
            "job_id": "job-empty-adm",
            "admission_id": "   ",
            "config_sha256": config_sha,
            "config": config
        });
        let empty_adm_sha = compute_canonical_digest(&empty_adm_doc)?;
        fs::write(
            empty_adm_dir.join("job.json"),
            encode_canonical_json(&empty_adm_doc)?,
        )?;
        fs::write(empty_adm_dir.join("READY"), format!("{empty_adm_sha}\n"))?;
        let empty_adm_worker = json!({
            "worker_nonce": "nonce_empty_adm_1",
            "runtime": {"kind": "test"},
            "job_sha256": empty_adm_sha
        });
        fs::write(
            empty_adm_dir.join("PROCESSED"),
            encode_canonical_json(&empty_adm_worker)?,
        )?;
        fs::write(
            empty_adm_dir.join("GO-nonce_empty_adm_1"),
            encode_canonical_json(&json!({
                "admission_id": "",
                "job_sha256": empty_adm_sha,
                "worker": empty_adm_worker
            }))?,
        )?;
        let scan_empty = serve_colab_once(&sync_root, DEFAULT_STREAM_LIMIT_BYTES).await?;
        assert!(scan_empty.executed.is_none());
        assert!(!empty_adm_dir.join("STARTED-nonce_empty_adm_1").exists());
        fs::remove_dir_all(&empty_adm_dir)?;

        // (b) Pre-existing `_work/{job_id}/{nonce}` without STARTED must be isolated as an
        //     `orphaned_reservation` in skipped_errors BEFORE creating `STARTED-{nonce}`!
        let valid_worker = json!({
            "worker_nonce": "nonce_valid_5678",
            "runtime": {"kind": "test"},
            "job_sha256": job_sha
        });
        fs::write(
            job_dir.join("PROCESSED"),
            encode_canonical_json(&valid_worker)?,
        )?;
        fs::write(
            job_dir.join("GO-nonce_valid_5678"),
            encode_canonical_json(&json!({
                "admission_id": "adm-r10",
                "job_sha256": job_sha,
                "worker": valid_worker
            }))?,
        )?;
        fs::create_dir_all(sync_root.join("_work/job-r10/nonce_valid_5678"))?;
        let scan_orphan = serve_colab_once(&sync_root, DEFAULT_STREAM_LIMIT_BYTES).await?;
        assert!(scan_orphan.executed.is_none());
        assert!(
            scan_orphan.skipped_errors.iter().any(|e| {
                e["job_id"] == json!("job-r10")
                    && e["classification"] == json!("orphaned_reservation")
                    && e["error"]
                        .as_str()
                        .is_some_and(|m| m.contains("colab_workspace_orphaned_reservation"))
            }),
            "expected orphaned_reservation skipped_error, got: {:?}",
            scan_orphan.skipped_errors
        );
        assert!(
            !job_dir.join("STARTED-nonce_valid_5678").exists(),
            "STARTED must never be written when exclusive workspace reservation fails"
        );

        // Positive control: removing the colliding dir lets the job execute cleanly!
        fs::remove_dir_all(sync_root.join("_work/job-r10/nonce_valid_5678"))?;
        let scan_ok = serve_colab_once(&sync_root, DEFAULT_STREAM_LIMIT_BYTES).await?;
        assert_eq!(scan_ok.executed.as_deref(), Some("job-r10"));
        assert!(sync_root.join("results/job-r10/DONE").is_file());
    }

    // --- P2-4: Historical non-local (`colab`) committed receipt replays cleanly, while new non-local launch fails! ---
    {
        let td = tempdir()?;
        let ws = td.path().join("ws-p24");
        let _ = init_study_workspace(&ws, "r10-p24", None)?;
        let store = ResearchStore::open(&ws, false)?;
        let rev = store.load_snapshot()?.revision;
        let binding_core = json!({
            "admission_id": "adm-colab-hist",
            "cycle_id": "cyc-1",
            "script": "code/remote.py",
            "interpreter": "python3",
            "backend": "colab",
            "timeout_seconds": 60.0,
            "seed": 3,
            "inputs": [],
            "declared_outputs": [],
            "outputs": [],
            "metric_output": null,
            "args": [],
            "layout_version": 2,
            "program_sha256": "b".repeat(64)
        });
        let binding_dig = compute_canonical_digest(&binding_core)?;
        let mut binding_val = binding_core;
        binding_val["id"] = json!("adm-colab-hist");
        binding_val["binding_digest"] = json!(binding_dig);
        let inv_id = json!({
            "admission_id": "adm-colab-hist",
            "binding_digest": binding_dig,
            "script": "code/remote.py",
            "backend": "colab",
            "timeout_seconds": 60.0,
            "seed": 3,
            "stream_limit_bytes": DEFAULT_STREAM_LIMIT_BYTES,
            "args": []
        });
        let inv_dig = compute_canonical_digest(&inv_id)?;
        let expected_summary = json!({
            "admission_id": "adm-colab-hist",
            "cycle_id": "cyc-1",
            "ok": true,
            "metric": 12.34,
            "backend": "colab"
        });
        let _ = store.mutate("test.seed_p24", json!({}), rev, "seed-p24", |tx| {
            tx.put_record("execution_binding", "adm-colab-hist", binding_val)?;
            tx.put_record(
                "execution_observation",
                "adm-colab-hist",
                json!({
                    "admission_id": "adm-colab-hist",
                    "request_id": "req-colab-hist",
                    "invocation_digest": inv_dig,
                    "summary": expected_summary
                }),
            )?;
            Ok(json!({}))
        })?;

        // Replaying the historical committed non-local receipt must succeed!
        let replayed = run_admitted_experiment(
            &ws,
            &RunExperimentOptions {
                script: "code/remote.py".into(),
                backend: "colab".into(),
                timeout_seconds: 60.0,
                seed: Some(3),
                admission_id: "adm-colab-hist".into(),
                expected_revision: None,
                request_id: "req-colab-hist".into(),
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            },
        )
        .await?;
        assert_eq!(replayed["metric"], json!(12.34));
        assert_eq!(replayed["backend"], json!("colab"));

        // Launching a NEW non-local request must fail closed with `unsupported_local_backend`!
        let err_new = run_admitted_experiment(
            &ws,
            &RunExperimentOptions {
                script: "code/remote.py".into(),
                backend: "colab".into(),
                timeout_seconds: 60.0,
                seed: Some(3),
                admission_id: "adm-colab-hist".into(),
                expected_revision: None,
                request_id: "req-colab-new".into(),
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            },
        )
        .await
        .err()
        .ok_or("new non-local backend launch must fail")?;
        assert!(
            err_new.to_string().contains("unsupported_local_backend"),
            "expected unsupported_local_backend, got: {err_new}"
        );
    }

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
