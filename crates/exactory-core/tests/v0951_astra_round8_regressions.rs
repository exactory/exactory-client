#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;
use std::path::Path;
use std::time::Instant;

use exactory_core::execution::{
    DEFAULT_STREAM_LIMIT_BYTES, ProbeOptions, RunBindingInput, RunBindingRequest,
    RunExperimentOptions, bind_experiment_run, bind_experiment_run_request,
    preview_reconcile_experiment_run, reconcile_experiment_run, record_cycle_plan,
    record_execution_admission, run_admitted_experiment, run_exploratory_probe,
    run_exploratory_probe_with_launch_hook, serve_colab_once,
};
use exactory_core::fs_atomic::{compute_sha256_hex, write_atomic_bytes};
use exactory_core::gates::{GateDecision, ToolAction, evaluate_attack_files_gate_with_plugin_root};
use exactory_core::lab::init_study_workspace;
use exactory_core::math_search::{
    LEAN_FORMAL_TARGET_FILE_NAME, SearchCommandRequest, execute_search_command,
    execute_search_command_in_verifier_dir,
};
use exactory_core::problem::{
    assess_problem_post_readiness, assess_problem_post_readiness_in_verifier_dir,
    init_problem_workspace, record_problem_attempt, record_problem_decision,
    record_problem_statement,
};
use exactory_core::problem_v7::{
    validate_auxiliary_claims, validate_auxiliary_claims_in_verifier_dir,
};
use exactory_core::research::{
    compute_next_action, record_checkpoint, record_cycle, record_cycle_assessment,
    record_execution_result,
};
use exactory_core::review::{
    EXCLUDED_SOURCES, create_review_assignment, record_review_run, record_route_probe,
    register_review_route, set_review_budget,
};
use exactory_core::store::{ResearchStore, compute_canonical_digest, encode_canonical_json};
use serde_json::{Value, json};
use tempfile::tempdir;

type TestResult = Result<(), Box<dyn Error>>;

const GOLDEN_V0950_MATH_FIXTURE: &str = include_str!("fixtures/v0950_golden_math_search.json");
const GOLDEN_V0950_EXEC_FIXTURE: &str = include_str!("fixtures/v0950_golden_execution_store.json");

fn build_contract(root_slug: &str, statement: &str, proof_policy: &str) -> Value {
    json!({
        "schema_version": 1,
        "original_claim": {
            "statement": statement,
            "quantifiers": ["forall n >= 1"],
            "assumption_ids": ["A1"],
            "proof_policy": proof_policy,
            "scope": {"kind": "named", "name": "round8_regression"}
        },
        "assumption_ids": ["A1"],
        "root_obligation": "obligation-000001",
        "root_attack_slug": root_slug,
        "requested_outcome": "proof",
        "proof_policy": proof_policy,
        "required_deliverables": ["proof.tex"],
        "resource_policy": {"max_total_moves": 64, "max_total_runs": 64, "max_workers": 2}
    })
}

fn build_proposal(
    method: &str,
    slug: &str,
    claim: Value,
    native_parent: Option<&str>,
    route: Option<Value>,
) -> Value {
    let mut prop = json!({
        "schema_version": 3,
        "method": method,
        "category": "main",
        "relationship": "main",
        "role": "research",
        "slug": slug,
        "native_parent": native_parent,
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
    if let Some(r) = route
        && let Some(obj) = prop.as_object_mut()
    {
        obj.insert("route".into(), r);
    }
    prop
}

fn write_step_evidence(
    attack_root: &Path,
    slug: &str,
    step_name: &str,
    kind: &str,
    status: &str,
    (claim_statement, assumption_ids): (&str, &[&str]),
    verifier_dir: &Path,
) -> Result<(String, Value), Box<dyn Error>> {
    let step_dir = attack_root.join(slug).join("deterministic").join(step_name);
    fs::create_dir_all(&step_dir)?;
    let proposition = if claim_statement.starts_with("∀ n : Nat, n ≥ ") {
        claim_statement
    } else {
        "∀ n : Nat, n ≥ 1 → n + 0 = n"
    };
    let formal_target = json!({
        "outcome": "proof",
        "module": "Main",
        "declaration": "verified_prop",
        "proposition": proposition,
        "claim_statement": claim_statement,
        "assumption_ids": assumption_ids
    });
    if status != "pass" {
        let log_bytes = format!("{kind} step verification ({status})\n").into_bytes();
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
        fs::write(
            step_dir.join("Main.lean"),
            format!(
                "theorem verified_prop : {proposition} := by\n  intro n _\n  exact Nat.add_zero n\n"
            ),
        )?;
        fs::write(
            step_dir.join("axioms-check.lean"),
            "import Main\n#print axioms verified_prop\n",
        )?;
        fs::write(
            step_dir.join(LEAN_FORMAL_TARGET_FILE_NAME),
            serde_json::to_vec(&formal_target)?,
        )?;
        exactory_core::math_search::StepVerifyKind::Lean
    } else {
        fs::write(
            step_dir.join("check.sh"),
            b"#!/bin/sh\necho 'certificate step verification'\n",
        )?;
        exactory_core::math_search::StepVerifyKind::Certificate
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
        rt.block_on(
            exactory_core::math_search::verify_attack_step_in_verifier_dir(
                &root_owned,
                &slug_owned,
                &step_owned,
                verify_kind,
                Some(&verifier_owned),
            ),
        )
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

struct AuthenticatedLeanStepRecord {
    canon_root: String,
    result_sha: String,
    receipt_sha: String,
    axiom_status: String,
    formal_target: Value,
    formal_semantics: Value,
    step_record: Value,
}

fn build_authenticated_lean_step_record(
    att_dir: &Path,
    objective_id: &str,
    step_name: &str,
    claim_statement: &str,
    verifier_dir: &Path,
) -> Result<AuthenticatedLeanStepRecord, Box<dyn Error>> {
    fs::create_dir_all(att_dir.join(".search"))?;
    let (res_sha, _) = write_step_evidence(
        att_dir,
        "main",
        step_name,
        "lean",
        "pass",
        (claim_statement, &[]),
        verifier_dir,
    )?;
    let canon_root = fs::canonicalize(att_dir)?.to_string_lossy().into_owned();
    let res_doc: Value = serde_json::from_slice(&fs::read(
        att_dir
            .join("main/deterministic")
            .join(step_name)
            .join("result.json"),
    )?)?;
    let receipt_sha = res_doc["receipt_sha256"]
        .as_str()
        .ok_or("receipt_sha256")?
        .to_string();
    let axiom_status = res_doc["axiom_check_status"]
        .as_str()
        .ok_or("axiom_check_status")?
        .to_string();
    let formal_target = res_doc["formal_target"].clone();
    let formal_semantics = res_doc["formal_semantics"].clone();
    let mut step_rec: Value = serde_json::from_slice(&fs::read(
        att_dir
            .join(".search/verified-steps")
            .join(format!("{receipt_sha}.json")),
    )?)?;
    if let Some(obj) = step_rec.as_object_mut() {
        obj.insert("attack_root".into(), json!(canon_root));
        obj.insert("objective_id".into(), json!(objective_id));
    }
    Ok(AuthenticatedLeanStepRecord {
        canon_root,
        result_sha: res_sha,
        receipt_sha,
        axiom_status,
        formal_target,
        formal_semantics,
        step_record: step_rec,
    })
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
            "slug": "round8-ws",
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
            "title": "Round 8 target",
            "area": "math.CO",
            "statement": statement,
            "resolution_criteria": "Prove P(n) for every positive integer n >= 1 or construct an explicit finite counterexample.",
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
    rev =
        set_review_budget(ws, Some(128), "round8 regression budget", rev, "p-budget")?["revision"]
            .as_u64()
            .ok_or("rev")?;
    Ok(rev)
}

struct WsReviewSpec<'a> {
    asg_id: &'a str,
    run_id: &'a str,
    target_id: &'a str,
    review_role: &'a str,
    packet: &'a Value,
    packet_sha: &'a str,
    contract_digest: &'a str,
    output: Value,
}

fn attest_workspace_review(
    ws: &Path,
    ws_rev: &mut u64,
    spec: &WsReviewSpec<'_>,
) -> Result<(), Box<dyn Error>> {
    let store = ResearchStore::open(ws, false)?;
    let artifacts = store.build_artifact_store();
    let is_ckpt = spec.target_id.starts_with("checkpoint-");
    let role = if spec.review_role == "proposal" {
        "native_math"
    } else {
        "result"
    };
    let mut ctx = json!({
        "objective_id": "objective-000001",
        "contract_digest": spec.contract_digest,
        "target_id": spec.target_id,
        "packet_sha256": spec.packet_sha,
        "native_packet": spec.packet["packet"]
    });
    if is_ckpt {
        ctx["checkpoint_sha256"] = json!(spec.packet_sha);
    }
    let mut out_doc = spec.output.clone();
    if let Some(obj) = out_doc.as_object_mut() {
        obj.entry("objective_id".to_string())
            .or_insert_with(|| json!("objective-000001"));
        obj.entry("contract_digest".to_string())
            .or_insert_with(|| json!(spec.contract_digest));
        obj.entry("target_id".to_string())
            .or_insert_with(|| json!(spec.target_id));
        obj.entry("packet_sha256".to_string())
            .or_insert_with(|| json!(spec.packet_sha));
        obj.entry("reviewer_id".to_string())
            .or_insert_with(|| json!(format!("rev-{}", spec.asg_id)));
        obj.entry("blocking_objections".to_string())
            .or_insert_with(|| json!([]));
        if is_ckpt {
            obj.entry("checkpoint_sha256".to_string())
                .or_insert_with(|| json!(spec.packet_sha));
        }
        if spec.review_role == "result" {
            obj.entry("findings".to_string())
                .or_insert_with(|| json!({"openness": {"outcome": "supported_open"}}));
        }
    }
    let out_bytes = encode_canonical_json(&out_doc)?.into_bytes();
    let out_ref = artifacts.put_bytes(&out_bytes, "application/json")?;
    *ws_rev = create_review_assignment(
        ws,
        json!({
            "id": spec.asg_id,
            "dossier_id": "stmt-1",
            "role": role,
            "route_id": "route-openai",
            "reviewer_id": format!("rev-{}", spec.asg_id),
            "author_id": "author-1",
            "context": ctx
        }),
        *ws_rev,
        &format!("asg-{}", spec.asg_id),
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    *ws_rev = record_review_run(
        ws,
        json!({
            "id": spec.run_id,
            "assignment_id": spec.asg_id,
            "status": "completed",
            "output": out_ref,
            "usage": {},
            "context_evidence": build_verified_context_evidence()
        }),
        *ws_rev,
        &format!("run-{}", spec.run_id),
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    Ok(())
}

// =========================================================================
// 1. P0-A: Open attempt route-mediated inherited proof policy enforced
//    identically across `complete`, `audit`, and `deliver-attempt`.
// =========================================================================
#[test]
fn round8_p0_a_open_route_inherited_certificate_policy_parity() -> TestResult {
    let td = tempdir()?;
    let verifier_td = tempdir()?;
    let verifier_dir = verifier_td.path().join("verifier");
    let ws = td.path().join("ws");
    let att = td.path().join("attack");
    seed_study_blobs(&att)?;
    let root_stmt = "For every positive integer n >= 1, property P0A(n) holds.";
    let prem_stmt = "For every positive integer n >= 1, premise Q0A(n) holds.";
    let mut ws_rev = init_problem_with_openai_route(&ws, root_stmt)?;

    let run = |cmd: &str, target: Option<&str>, spec: Value, rev: u64, req: &str| {
        execute_search_command_in_verifier_dir(
            &att,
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
    let read = |cmd: &str, target: Option<&str>| {
        execute_search_command_in_verifier_dir(
            &att,
            &SearchCommandRequest {
                command: cmd,
                target,
                spec: json!({}),
                workspace_root: Some(&ws),
                expected_revision: None,
                request_id: None,
                is_check: false,
            },
            Some(&verifier_dir),
        )
    };

    let contract = build_contract("n-root", root_stmt, "certificate");
    let mut rev = run("init", None, contract.clone(), 0, "init")?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = run(
        "focus",
        None,
        json!({"session_id": "antigravity:r8a", "focus_request_id": "f1"}),
        rev,
        "foc",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Propose & admit root node (certificate policy) with analytical reduction route from premise (reviewed policy).
    let prem_claim = json!({
        "statement": prem_stmt,
        "quantifiers": ["forall n >= 1"],
        "assumption_ids": ["A1"],
        "proof_policy": "reviewed",
        "scope": {"kind": "named", "name": "premise_q0a"}
    });
    let p_prem = run(
        "propose",
        None,
        build_proposal("analytic", "n-prem", prem_claim.clone(), None, None),
        rev,
        "p-prem",
    )?;
    rev = p_prem["revision"].as_u64().ok_or("rev")?;
    let pid_prem = p_prem["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    let oid_prem = p_prem["result"]["obligation_id"]
        .as_str()
        .ok_or("oid")?
        .to_string();
    let pkt_p_prem = read("review-packet", Some(&pid_prem))?;
    let cdig = pkt_p_prem["contract_digest"]
        .as_str()
        .ok_or("cdig")?
        .to_string();
    let sha_p_prem = pkt_p_prem["packet_sha256"]
        .as_str()
        .ok_or("sha")?
        .to_string();
    attest_workspace_review(
        &ws,
        &mut ws_rev,
        &WsReviewSpec {
            asg_id: "asg-pprem",
            run_id: "run-pprem",
            target_id: &pid_prem,
            review_role: "proposal",
            packet: &pkt_p_prem,
            packet_sha: &sha_p_prem,
            contract_digest: &cdig,
            output: json!({"decision": "approve", "rationale": "valid premise proposal"}),
        },
    )?;
    rev = run(
        "review",
        None,
        json!({
            "target_id": pid_prem,
            "kind": "proposal",
            "decision": "approve",
            "reviewer": {"id": "rev-asg-pprem", "attestation_id": "review-assignment:asg-pprem"},
            "findings": {"statement": "ok"}
        }),
        rev,
        "rv-pprem",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let adm_prem = run("admit", Some(&pid_prem), json!({}), rev, "adm-prem")?;
    rev = adm_prem["revision"].as_u64().ok_or("rev")?;
    let nid_prem = adm_prem["result"]["node_id"]
        .as_str()
        .ok_or("nid")?
        .to_string();

    // Propose & admit root node declaring an analytical reduction route from oid_prem -> obligation-000001.
    let p_root = run(
        "propose",
        None,
        build_proposal(
            "analytic",
            "n-root",
            contract["original_claim"].clone(),
            None,
            Some(json!({
                "conclusion": "obligation-000001",
                "premises": [oid_prem],
                "classification": "analytical"
            })),
        ),
        rev,
        "p-root",
    )?;
    rev = p_root["revision"].as_u64().ok_or("rev")?;
    let pid_root = p_root["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    let pkt_p_root = read("review-packet", Some(&pid_root))?;
    let sha_p_root = pkt_p_root["packet_sha256"]
        .as_str()
        .ok_or("sha")?
        .to_string();
    attest_workspace_review(
        &ws,
        &mut ws_rev,
        &WsReviewSpec {
            asg_id: "asg-proot",
            run_id: "run-proot",
            target_id: &pid_root,
            review_role: "proposal",
            packet: &pkt_p_root,
            packet_sha: &sha_p_root,
            contract_digest: &cdig,
            output: json!({"decision": "approve", "rationale": "valid analytical reduction route"}),
        },
    )?;
    rev = run(
        "review",
        None,
        json!({
            "target_id": pid_root,
            "kind": "proposal",
            "decision": "approve",
            "reviewer": {"id": "rev-asg-proot", "attestation_id": "review-assignment:asg-proot"},
            "findings": {"statement": "ok"}
        }),
        rev,
        "rv-proot",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let adm_root = run("admit", Some(&pid_root), json!({}), rev, "adm-root")?;
    rev = adm_root["revision"].as_u64().ok_or("rev")?;
    let nid_root = adm_root["result"]["node_id"]
        .as_str()
        .ok_or("nid")?
        .to_string();

    // Accept the premise with standard="reviewed" and an evidence-only step (NOT a passing certificate step!),
    // with NO explicit dependency_ids anywhere!
    rev = run(
        "begin",
        Some(&nid_prem),
        json!({"move": 1, "author_id": "author-1"}),
        rev,
        "beg-prem-1",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let (ev_weak, _) = write_step_evidence(
        &att,
        "n-prem",
        "step-weak",
        "certificate",
        "evidence",
        (prem_stmt, &[]),
        &verifier_dir,
    )?;
    let ck_weak = run(
        "checkpoint",
        Some(&nid_prem),
        json!({
            "kind": "proof",
            "obligation_id": oid_prem,
            "claim": prem_claim,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [ev_weak]
        }),
        rev,
        "ck-weak",
    )?;
    rev = ck_weak["revision"].as_u64().ok_or("rev")?;
    let ckid_weak = ck_weak["result"]["checkpoint_id"]
        .as_str()
        .ok_or("ckid")?
        .to_string();
    let pkt_weak = read("review-packet", Some(&ckid_weak))?;
    let sha_weak = pkt_weak["checkpoint_sha256"]
        .as_str()
        .ok_or("sha")?
        .to_string();
    attest_workspace_review(
        &ws,
        &mut ws_rev,
        &WsReviewSpec {
            asg_id: "asg-weak",
            run_id: "run-weak",
            target_id: &ckid_weak,
            review_role: "result",
            packet: &pkt_weak,
            packet_sha: &sha_weak,
            contract_digest: &cdig,
            output: json!({"decision": "approve", "rationale": "reviewed premise ok"}),
        },
    )?;
    rev = run(
        "review",
        None,
        json!({
            "target_id": ckid_weak,
            "kind": "result",
            "decision": "approve",
            "reviewer": {"id": "rev-asg-weak", "attestation_id": "review-assignment:asg-weak"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        rev,
        "rv-weak",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let acc_weak = run(
        "accept",
        Some(&ckid_weak),
        json!({"outcome": "proof", "classification": "analytical", "standard": "reviewed", "dependency_ids": []}),
        rev,
        "acc-weak",
    )?;
    rev = acc_weak["revision"].as_u64().ok_or("rev")?;
    let accid_weak = acc_weak["result"]["acceptance_id"]
        .as_str()
        .ok_or("accid")?
        .to_string();
    rev = run(
        "retreat",
        Some(&nid_prem),
        json!({"criterion_id":"switch methods","reason": "switch to root reduction"}),
        rev,
        "ret-prem-1",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Accept the reduction checkpoint on the root node (passing certificate step, NO explicit dependency_ids).
    rev = run(
        "begin",
        Some(&nid_root),
        json!({"move": 1, "author_id": "author-1"}),
        rev,
        "beg-root",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let (ev_red, _) = write_step_evidence(
        &att,
        "n-root",
        "step-red",
        "certificate",
        "pass",
        (root_stmt, &[]),
        &verifier_dir,
    )?;
    let ck_red = run(
        "checkpoint",
        Some(&nid_root),
        json!({
            "kind": "reduction",
            "route_id": "route-000001",
            "obligation_id": "obligation-000001",
            "claim": contract["original_claim"],
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [ev_red]
        }),
        rev,
        "ck-red",
    )?;
    rev = ck_red["revision"].as_u64().ok_or("rev")?;
    let ckid_red = ck_red["result"]["checkpoint_id"]
        .as_str()
        .ok_or("ckid")?
        .to_string();
    let pkt_red = read("review-packet", Some(&ckid_red))?;
    let sha_red = pkt_red["checkpoint_sha256"]
        .as_str()
        .ok_or("sha")?
        .to_string();
    attest_workspace_review(
        &ws,
        &mut ws_rev,
        &WsReviewSpec {
            asg_id: "asg-red",
            run_id: "run-red",
            target_id: &ckid_red,
            review_role: "result",
            packet: &pkt_red,
            packet_sha: &sha_red,
            contract_digest: &cdig,
            output: json!({"decision": "approve", "rationale": "reduction verified"}),
        },
    )?;
    rev = run(
        "review",
        None,
        json!({
            "target_id": ckid_red,
            "kind": "result",
            "decision": "approve",
            "reviewer": {"id": "rev-asg-red", "attestation_id": "review-assignment:asg-red"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        rev,
        "rv-red",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let acc_red = run(
        "accept",
        Some(&ckid_red),
        json!({"outcome": "reduction", "route_id": "route-000001", "classification": "analytical", "standard": "certificate", "dependency_ids": []}),
        rev,
        "acc-red",
    )?;
    rev = acc_red["revision"].as_u64().ok_or("rev")?;
    let accid_red = acc_red["result"]["acceptance_id"]
        .as_str()
        .ok_or("accid")?
        .to_string();

    // Open attempt (NO closure!): ALL THREE — `audit`, `deliver-attempt`, and `complete` — MUST enforce
    // the route-inherited `certificate` policy on `accid_weak` and reject identically!
    let audit_bad = read("audit", None)?;
    assert_eq!(
        audit_bad["ok"],
        json!(false),
        "open audit must fail when route-inherited certificate premise lacks certificate evidence: {audit_bad}"
    );
    let del_bad_err = run(
        "deliver-attempt",
        None,
        json!({"workspace": ws.to_string_lossy()}),
        rev,
        "del-bad",
    )
    .err()
    .ok_or("deliver-attempt must reject open attempt with route-inherited certificate violation")?;
    assert!(
        del_bad_err.to_string().contains("certificate")
            || del_bad_err.to_string().contains("policy")
            || del_bad_err.to_string().contains(&accid_weak),
        "unexpected deliver-attempt error: {del_bad_err}"
    );

    // Record objective review so `complete` reaches policy verification and rejects for the same reason.
    let pkt_obj = read("review-packet", None)?;
    let sha_obj = pkt_obj["packet_sha256"].as_str().ok_or("sha")?.to_string();
    attest_workspace_review(
        &ws,
        &mut ws_rev,
        &WsReviewSpec {
            asg_id: "asg-obj1",
            run_id: "run-obj1",
            target_id: "objective-000001",
            review_role: "result",
            packet: &pkt_obj,
            packet_sha: &sha_obj,
            contract_digest: &cdig,
            output: json!({"decision": "approve", "rationale": "closure review"}),
        },
    )?;
    rev = run(
        "review",
        None,
        json!({
            "target_id": "objective-000001",
            "kind": "result",
            "decision": "approve",
            "reviewer": {"id": "rev-asg-obj1", "attestation_id": "review-assignment:asg-obj1"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        rev,
        "rv-obj1",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let comp_bad_err = run(
        "complete",
        None,
        json!({"outcome": "proof", "acceptance_ids": [accid_red, accid_weak], "deliverables": ["proof.tex"]}),
        rev,
        "comp-bad",
    )
    .err()
    .ok_or("complete must reject route-inherited certificate violation")?;
    assert!(
        comp_bad_err.to_string().contains("certificate")
            || comp_bad_err.to_string().contains("policy"),
        "unexpected complete error: {comp_bad_err}"
    );

    // Passing control: upgrade the premise with a passing `certificate` step + acceptance.
    rev = run(
        "retreat",
        Some(&nid_root),
        json!({"criterion_id":"switch methods","reason": "upgrade premise to certificate"}),
        rev,
        "ret-root-for-prem",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let (ev_cert, _) = write_step_evidence(
        &att,
        "n-prem",
        "step-cert",
        "certificate",
        "pass",
        (prem_stmt, &[]),
        &verifier_dir,
    )?;
    let ck_cert = run(
        "checkpoint",
        Some(&nid_prem),
        json!({
            "kind": "proof",
            "standard": "certificate",
            "obligation_id": oid_prem,
            "claim": prem_claim,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-2"},
            "evidence_digests": [ev_cert]
        }),
        rev,
        "ck-cert",
    )?;
    rev = ck_cert["revision"].as_u64().ok_or("rev")?;
    let ckid_cert = ck_cert["result"]["checkpoint_id"]
        .as_str()
        .ok_or("ckid")?
        .to_string();
    let pkt_cert = read("review-packet", Some(&ckid_cert))?;
    let sha_cert = pkt_cert["checkpoint_sha256"]
        .as_str()
        .ok_or("sha")?
        .to_string();
    attest_workspace_review(
        &ws,
        &mut ws_rev,
        &WsReviewSpec {
            asg_id: "asg-cert",
            run_id: "run-cert",
            target_id: &ckid_cert,
            review_role: "result",
            packet: &pkt_cert,
            packet_sha: &sha_cert,
            contract_digest: &cdig,
            output: json!({"decision": "approve", "rationale": "certificate premise verified"}),
        },
    )?;
    rev = run(
        "review",
        None,
        json!({
            "target_id": ckid_cert,
            "kind": "result",
            "decision": "approve",
            "reviewer": {"id": "rev-asg-cert", "attestation_id": "review-assignment:asg-cert"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        rev,
        "rv-cert",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let acc_cert = run(
        "accept",
        Some(&ckid_cert),
        json!({"outcome": "proof", "classification": "analytical", "standard": "certificate", "dependency_ids": []}),
        rev,
        "acc-cert",
    )?;
    rev = acc_cert["revision"].as_u64().ok_or("rev")?;
    let accid_cert = acc_cert["result"]["acceptance_id"]
        .as_str()
        .ok_or("accid")?
        .to_string();

    // Now the open attempt witness picks the valid certificate acceptance `accid_cert`!
    let audit_ok = read("audit", None)?;
    assert_eq!(
        audit_ok["ok"],
        json!(true),
        "upgraded open attempt audit must pass: {audit_ok}"
    );
    let del_ok = run(
        "deliver-attempt",
        None,
        json!({"workspace": ws.to_string_lossy()}),
        rev,
        "del-ok",
    )?;
    rev = del_ok["revision"].as_u64().ok_or("rev")?;
    assert_eq!(
        del_ok["result"]["state"]["root_resolution_eligible"],
        json!(true)
    );
    ws_rev = ResearchStore::open(&ws, false)?.load_snapshot()?.revision;
    let pkt_obj2 = read("review-packet", None)?;
    let sha_obj2 = pkt_obj2["packet_sha256"].as_str().ok_or("sha")?.to_string();
    attest_workspace_review(
        &ws,
        &mut ws_rev,
        &WsReviewSpec {
            asg_id: "asg-obj2",
            run_id: "run-obj2",
            target_id: "objective-000001",
            review_role: "result",
            packet: &pkt_obj2,
            packet_sha: &sha_obj2,
            contract_digest: &cdig,
            output: json!({"decision": "approve", "rationale": "closure review after cert"}),
        },
    )?;
    rev = run(
        "review",
        None,
        json!({
            "target_id": "objective-000001",
            "kind": "result",
            "decision": "approve",
            "reviewer": {"id": "rev-asg-obj2", "attestation_id": "review-assignment:asg-obj2"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        rev,
        "rv-obj2",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let comp_ok = run(
        "complete",
        None,
        json!({"outcome": "proof", "acceptance_ids": [accid_red, accid_cert], "deliverables": ["proof.tex"]}),
        rev,
        "comp-ok",
    )?;
    assert_eq!(comp_ok["result"]["proof_status"], json!("proved"));
    Ok(())
}

// =========================================================================
// 2. P0-B & P1-A: Publication readiness & decision live-recompute solver
//    resolution transitions AND re-validate stored v7 auxiliary claims.
// =========================================================================
#[test]
fn round8_p0_b_p1_a_live_readiness_recomputes_solver_resolution_and_auxiliary_claims() -> TestResult
{
    let td = tempdir()?;
    let ws = td.path().join("ws");
    let stmt = "For every positive integer n >= 1, live readiness property L(n) holds.";
    let mut ws_rev = init_problem_with_openai_route(&ws, stmt)?;
    let store = ResearchStore::open(&ws, false)?;
    let attack_root = td.path().join("r8-live-attack");
    seed_study_blobs(&attack_root)?;
    let contract = json!({
        "schema_version": 1,
        "original_claim": {
            "statement": stmt,
            "quantifiers": ["forall n >= 1"],
            "assumption_ids": [],
            "proof_policy": "reviewed",
            "scope": {"kind": "named", "name": "round8_regression"}
        },
        "assumption_ids": [],
        "root_obligation": "obligation-000001",
        "root_attack_slug": "n-live",
        "requested_outcome": "proof",
        "proof_policy": "reviewed",
        "required_deliverables": ["proof.tex"],
        "resource_policy": {"max_total_moves": 64, "max_total_runs": 64, "max_workers": 2}
    });
    let run_tree =
        |command: &str, target: Option<&str>, spec: Value, rev: Option<u64>, req: &str| {
            execute_search_command(
                &attack_root,
                &SearchCommandRequest {
                    command,
                    target,
                    spec,
                    workspace_root: Some(&ws),
                    expected_revision: rev,
                    request_id: Some(req),
                    is_check: false,
                },
            )
        };
    let init_res = run_tree("init", None, contract, None, "live-init")?;
    let mut tree_rev = init_res["revision"].as_u64().ok_or("tree_rev")?;
    let cdig = init_res["result"]["contract_digest"]
        .as_str()
        .ok_or("cdig")?
        .to_string();
    let root_claim = json!({
        "statement": stmt,
        "quantifiers": ["forall n >= 1"],
        "assumption_ids": [],
        "proof_policy": "reviewed",
        "scope": {"kind": "named", "name": "round8_regression"}
    });
    let prop_res = run_tree(
        "propose",
        None,
        build_proposal("direct", "n-live", root_claim.clone(), None, None),
        Some(tree_rev),
        "live-prop",
    )?;
    tree_rev = prop_res["revision"].as_u64().ok_or("tree_rev")?;
    let pid = prop_res["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    let pkt_p = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some(&pid),
            spec: json!({}),
            workspace_root: Some(&ws),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    let pkt_p_sha = pkt_p["packet_sha256"].as_str().ok_or("pkt_p")?.to_string();
    attest_workspace_review(
        &ws,
        &mut ws_rev,
        &WsReviewSpec {
            asg_id: "asg-live-prop",
            run_id: "run-live-prop",
            target_id: &pid,
            review_role: "proposal",
            packet: &pkt_p,
            packet_sha: &pkt_p_sha,
            contract_digest: &cdig,
            output: json!({"decision": "approve"}),
        },
    )?;
    tree_rev = run_tree(
        "review",
        None,
        json!({
            "target_id": pid,
            "kind": "proposal",
            "decision": "approve",
            "reviewer": {"id": "rev-asg-live-prop", "attestation_id": "review-assignment:asg-live-prop"}
        }),
        Some(tree_rev),
        "live-rev-prop",
    )?["revision"]
        .as_u64()
        .ok_or("tree_rev")?;
    let adm_res = run_tree("admit", Some(&pid), json!({}), Some(tree_rev), "live-adm")?;
    tree_rev = adm_res["revision"].as_u64().ok_or("tree_rev")?;
    let root_nid = adm_res["result"]["node_id"]
        .as_str()
        .ok_or("nid")?
        .to_string();
    tree_rev = run_tree(
        "begin",
        Some(&root_nid),
        json!({"move": 1, "author_id": "author-1"}),
        Some(tree_rev),
        "live-beg",
    )?["revision"]
        .as_u64()
        .ok_or("tree_rev")?;

    // Transition 1: Deliver genuine UNRESOLVED native_attempt, record problem_attempt(resolved=false).
    let del_open = run_tree(
        "deliver-attempt",
        None,
        json!({"workspace": ws.to_string_lossy()}),
        Some(tree_rev),
        "live-del-open",
    )?;
    tree_rev = del_open["revision"].as_u64().ok_or("tree_rev")?;
    let dig_open = del_open["result"]["native_attempt_digest"]
        .as_str()
        .ok_or("dig_open")?
        .to_string();
    ws_rev = store.load_snapshot()?.revision;

    let _ = record_problem_attempt(
        &ws,
        json!({
            "id": "pa-1",
            "statement_id": "stmt-1",
            "kind": "solver",
            "solver": {"native_attempt_digest": dig_open, "applicability": "direct"},
            "outcomes": {"resolved": false, "footholds": [], "unresolved": [{"description": "open"}], "obstructions": []},
            "proportion": {"extension_reason": null}
        }),
        ws_rev,
        "pa-1",
    )?;
    ws_rev = store.load_snapshot()?.revision;

    let has_blocker = |readiness: &Value, code: &str| -> bool {
        readiness["obligations"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|b| b["code"].as_str() == Some(code)))
    };

    let r1 = assess_problem_post_readiness(&ws)?;
    assert!(
        !has_blocker(&r1, "problem_attempt_resolved"),
        "unresolved solver attempt must not emit problem_attempt_resolved: {r1}"
    );

    // Advance native_attempt_current to a genuinely delivered RESOLVED snapshot WITHOUT recording a new problem_attempt!
    let ev_live_dir = attack_root.join("n-live/deterministic/step-live");
    fs::create_dir_all(&ev_live_dir)?;
    let ev_log = b"reviewed step ok\n";
    fs::write(ev_live_dir.join("inspection.log"), ev_log)?;
    let ev_res_bytes = serde_json::to_vec(&json!({
        "step": "step-live",
        "kind": "certificate",
        "status": "evidence",
        "exit_code": 0,
        "log_sha256": compute_sha256_hex(ev_log)
    }))?;
    fs::write(ev_live_dir.join("result.json"), &ev_res_bytes)?;
    let ev_live_sha = compute_sha256_hex(&ev_res_bytes);
    let ck_res = run_tree(
        "checkpoint",
        Some(&root_nid),
        json!({
            "kind": "proof",
            "standard": "reviewed",
            "obligation_id": "obligation-000001",
            "claim": root_claim,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [ev_live_sha]
        }),
        Some(tree_rev),
        "live-ckpt",
    )?;
    tree_rev = ck_res["revision"].as_u64().ok_or("tree_rev")?;
    let ck_id = ck_res["result"]["checkpoint_id"]
        .as_str()
        .ok_or("ck_id")?
        .to_string();
    let pkt_c = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some(&ck_id),
            spec: json!({}),
            workspace_root: Some(&ws),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    let pkt_c_sha = pkt_c["checkpoint_sha256"]
        .as_str()
        .ok_or("pkt_c")?
        .to_string();
    attest_workspace_review(
        &ws,
        &mut ws_rev,
        &WsReviewSpec {
            asg_id: "asg-live-ckpt",
            run_id: "run-live-ckpt",
            target_id: &ck_id,
            review_role: "result",
            packet: &pkt_c,
            packet_sha: &pkt_c_sha,
            contract_digest: &cdig,
            output: json!({"decision": "approve"}),
        },
    )?;
    tree_rev = run_tree(
        "review",
        None,
        json!({
            "target_id": ck_id,
            "kind": "result",
            "decision": "approve",
            "reviewer": {"id": "rev-asg-live-ckpt", "attestation_id": "review-assignment:asg-live-ckpt"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(tree_rev),
        "live-rev-ckpt",
    )?["revision"]
        .as_u64()
        .ok_or("tree_rev")?;
    tree_rev = run_tree(
        "accept",
        Some(&ck_id),
        json!({"outcome": "proof", "classification": "analytical", "standard": "reviewed", "dependency_ids": []}),
        Some(tree_rev),
        "live-acc",
    )?["revision"]
        .as_u64()
        .ok_or("tree_rev")?;
    let del_res = run_tree(
        "deliver-attempt",
        None,
        json!({"workspace": ws.to_string_lossy()}),
        Some(tree_rev),
        "live-del-res",
    )?;
    let dig_resolved = del_res["result"]["native_attempt_digest"]
        .as_str()
        .ok_or("dig_res")?
        .to_string();
    let att_resolved = del_res["result"]["summary"].clone();
    let ptr_key = compute_canonical_digest(&json!({
        "attack_root": att_resolved["attack_root"],
        "objective_id": att_resolved["objective_id"],
    }))?;
    ws_rev = store.load_snapshot()?.revision;

    let r2 = assess_problem_post_readiness(&ws)?;
    assert!(
        has_blocker(&r2, "problem_attempt_resolved"),
        "newer resolved native_attempt must immediately block readiness without new problem_attempt: {r2}"
    );
    let next_act = compute_next_action(&ws)?;
    assert!(
        has_blocker(&next_act["readiness"], "problem_attempt_resolved")
            || next_act["next_action"]["code"].as_str() == Some("problem_attempt_resolved")
            || next_act.to_string().contains("problem_attempt_resolved"),
        "next-action must also surface live problem_attempt_resolved: {next_act}"
    );
    let dec_err = record_problem_decision(
        &ws,
        json!({"id": "dec-1", "statement_id": "stmt-1", "action": "post", "reason": "try post"}),
        ws_rev,
        "dec-1",
    )
    .err()
    .ok_or(
        "record_problem_decision(post) must fail when newer native_attempt resolves statement",
    )?;
    assert!(
        dec_err.to_string().contains("problem_attempt_resolved")
            || dec_err.to_string().contains("readiness"),
        "unexpected decision error: {dec_err}"
    );

    // Transition 2: Now record problem_attempt(resolved=true) on dig_resolved, then advance
    // native_attempt_current to an INVALIDATED v2 snapshot WITHOUT recording a new problem_attempt!
    let _ = record_problem_attempt(
        &ws,
        json!({
            "id": "pa-2",
            "statement_id": "stmt-1",
            "kind": "solver",
            "solver": {"native_attempt_digest": dig_resolved, "applicability": "direct"},
            "outcomes": {"resolved": true, "footholds": [], "unresolved": [], "obstructions": []},
            "proportion": {"extension_reason": null}
        }),
        ws_rev,
        "pa-2",
    )?;
    assert!(has_blocker(
        &assess_problem_post_readiness(&ws)?,
        "problem_attempt_resolved"
    ));

    let mut att_invalid = att_resolved.clone();
    att_invalid["state"]["proof_status"] = json!("invalidated");
    att_invalid["state"]["execution_status"] = json!("active");
    att_invalid["state"]["root_resolution_eligible"] = json!(false);
    att_invalid["state"]["root_resolution_outcome"] = Value::Null;
    att_invalid["state"]["root_witness_kind"] = Value::Null;
    att_invalid["state"]["root_witness_acceptance_ids"] = json!([]);
    att_invalid["state"]["root_witness_route_ids"] = json!([]);
    let dig_invalid = compute_canonical_digest(&att_invalid)?;
    let _ = store.mutate_serialized("test.advance_inv", json!({}), "adv-inv", |tx, _| {
        tx.put_record("native_attempt", &dig_invalid, att_invalid.clone())?;
        tx.put_record(
            "native_attempt_current",
            &ptr_key,
            json!({
                "attack_root": att_invalid["attack_root"],
                "objective_id": att_invalid["objective_id"],
                "native_attempt_digest": dig_invalid,
                "summary_policy_version": 2,
                "recorded_revision": 99
            }),
        )?;
        Ok(json!({}))
    })?;

    let r3 = assess_problem_post_readiness(&ws)?;
    assert!(
        !has_blocker(&r3, "problem_attempt_resolved"),
        "invalidated latest native_attempt must clear problem_attempt_resolved: {r3}"
    );

    // Part B (P1-A): Stored v7 formally_checked auxiliary_claims must be live-revalidated at readiness/decision!
    let verifier_td = tempdir()?;
    let verifier_dir = verifier_td.path().join("verifier");
    let aux_stmt = "∀ n : Nat, n ≥ 1 → n + 0 = n";
    let aux_step = build_authenticated_lean_step_record(
        &td.path().join("r8-aux-lean"),
        "obj-aux",
        "step-aux-lean",
        aux_stmt,
        &verifier_dir,
    )?;
    let aux_attack_root = aux_step.canon_root;
    let aux_res_sha = aux_step.result_sha;
    let aux_rcpt = aux_step.receipt_sha;
    let aux_ax = aux_step.axiom_status;
    let aux_ft = aux_step.formal_target;
    let aux_fs = aux_step.formal_semantics;
    let aux_step_rec = aux_step.step_record;
    let aux_ptr_key = compute_canonical_digest(&json!({
        "attack_root": aux_attack_root,
        "objective_id": "obj-aux",
    }))?;
    let aux_sv_key = compute_canonical_digest(&json!({
        "attack_root": aux_attack_root,
        "objective_id": "obj-aux",
        "receipt_sha256": aux_rcpt
    }))?;
    let aux_claim_obj = json!({
        "statement": aux_stmt,
        "quantifiers": ["forall n >= 1"],
        "assumption_ids": [],
        "proof_policy": "lean-kernel",
        "scope": {"kind": "named", "name": "round8_aux"}
    });
    let aux_cid = exactory_core::math_search::compute_claim_identity(&aux_claim_obj)?;
    let aux_cand = json!({
        "outcome": "proof",
        "claim_identity": aux_cid,
        "classification": "analytical",
        "standard": "lean-kernel",
        "dependency_ids": [],
        "formal_target": aux_ft.clone()
    });
    let aux_cdig = compute_canonical_digest(&aux_cand)?;
    let aux_ck_sha = compute_canonical_digest(&json!({"id": "ck-aux-lean", "cdig": aux_cdig}))?;
    let aux_acceptance = json!({
        "id": "acc-aux-lean",
        "obligation_id": "obligation-000001",
        "checkpoint_id": "ck-aux-lean",
        "status": "accepted",
        "standard": "lean-kernel",
        "classification": "analytical",
        "outcome": "proof",
        "witness_eligible": true,
        "claim": aux_claim_obj,
        "claim_identity": aux_cid,
        "checkpoint_sha256": aux_ck_sha,
        "result_candidate_digest": aux_cdig,
        "formal_target": aux_ft,
        "formal_semantics": aux_fs,
        "axiom_check_status": aux_ax,
        "isolation_assurance_tier": "observed_runtime_rollout",
        "independence_standing": "cross_family_attested",
        "dependency_ids": [],
        "verified_step_evidence": {
            "schema_version": 1,
            "entries": [{
                "step": "step-aux-lean",
                "kind": "lean",
                "status": "pass",
                "exit_code": 0,
                "result_sha256": aux_res_sha,
                "receipt_sha256": aux_rcpt,
                "axiom_check_status": aux_ax
            }]
        }
    });
    let aux_native = json!({
        "schema_version": 1,
        "summary_policy_version": 2,
        "attack_root": aux_attack_root,
        "objective_id": "obj-aux",
        "contract": {
            "root_obligation": "obligation-000001",
            "proof_policy": "lean-kernel",
            "original_claim": aux_claim_obj
        },
        "state": {
            "proof_status": "open",
            "execution_status": "active",
            "witness_mode": "strict_v2",
            "root_resolution_eligible": false,
            "root_resolution_outcome": null,
            "root_witness_kind": null,
            "root_witness_acceptance_ids": [],
            "root_witness_route_ids": []
        },
        "obligations": [{
            "id": "obligation-000001",
            "status": "accepted",
            "proof_policy": "lean-kernel",
            "claim": aux_claim_obj
        }],
        "routes": [],
        "checkpoints": [{
            "id": "checkpoint-aux-lean",
            "obligation_id": "obligation-000001",
            "kind": "proof",
            "claim": aux_claim_obj,
            "claim_identity": aux_cid,
            "checkpoint_sha256": aux_ck_sha,
            "result_candidate": aux_cand,
            "result_candidate_digest": aux_cdig
        }],
        "isolation_assurance_tier": "observed_runtime_rollout",
        "independence_standing": "cross_family_attested",
        "axiom_check_status": aux_ax,
        "acceptances": [aux_acceptance]
    });
    let mut aux_native = aux_native;
    aux_native["acceptances"][0]["checkpoint_id"] = json!("checkpoint-aux-lean");
    let aux_arts = store.build_artifact_store();
    let aux_contract_dig = compute_canonical_digest(&aux_native["contract"])?;
    let aux_pkt_obj = json!({
        "id": "checkpoint-aux-lean",
        "obligation_id": "obligation-000001",
        "kind": "proof",
        "claim": aux_native["checkpoints"][0]["claim"],
        "result_candidate": aux_native["checkpoints"][0]["result_candidate"]
    });
    let aux_ck_sha_real = compute_canonical_digest(&aux_pkt_obj)?;
    let aux_out_doc = json!({
        "decision": "approve",
        "objective_id": "obj-aux",
        "contract_digest": aux_contract_dig,
        "target_id": "checkpoint-aux-lean",
        "packet_sha256": aux_ck_sha_real,
        "checkpoint_sha256": aux_ck_sha_real,
        "reviewer_id": "rev-r8-aux",
        "blocking_objections": [],
        "findings": {"openness": {"outcome": "supported_open"}}
    });
    let aux_out_ref = aux_arts.put_bytes(
        encode_canonical_json(&aux_out_doc)?.as_bytes(),
        "application/json",
    )?;
    let mut aux_rev = store.load_snapshot()?.revision;
    aux_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-r8-aux",
            "dossier_id": "checkpoint-aux-lean",
            "role": "result",
            "route_id": "route-openai",
            "reviewer_id": "rev-r8-aux",
            "author_id": "author-1",
            "context": {
                "objective_id": "obj-aux",
                "contract_digest": aux_contract_dig,
                "target_id": "checkpoint-aux-lean",
                "packet_sha256": aux_ck_sha_real,
                "checkpoint_sha256": aux_ck_sha_real,
                "native_packet": aux_pkt_obj
            }
        }),
        aux_rev,
        "ca-r8-aux",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let _ = record_review_run(
        &ws,
        json!({
            "id": "run-r8-aux",
            "assignment_id": "asg-r8-aux",
            "route_id": "route-openai",
            "status": "completed",
            "output": aux_out_ref,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        aux_rev,
        "rr-r8-aux",
    )?;
    aux_native["checkpoints"][0]["checkpoint_sha256"] = json!(aux_ck_sha_real);
    aux_native["acceptances"][0]["checkpoint_sha256"] = json!(aux_ck_sha_real);
    aux_native["acceptances"][0]["review_assignment_id"] = json!("asg-r8-aux");
    aux_native["acceptances"][0]["acceptance_policy_version"] = json!(2);
    aux_native["acceptances"][0]["attestation_invocation_id"] = json!("run-r8-aux");
    aux_native["acceptances"][0]["attestation_output_digest"] = json!(aux_out_ref.sha256);
    let mut aux_deliv_proj = serde_json::Map::new();
    for key in [
        "id",
        "checkpoint_id",
        "obligation_id",
        "outcome",
        "classification",
        "standard",
        "status",
        "claims_openness",
        "evidence_digests",
        "dependency_ids",
        "route_id",
        "claim_identity",
        "checkpoint_sha256",
        "result_candidate_digest",
        "acceptance_policy_version",
        "formal_target",
        "formal_semantics",
        "formal_correspondence_standing",
        "formal_correspondence_attestation_digest",
        "review_id",
        "review_assignment_id",
        "attestation_invocation_id",
        "attestation_output_digest",
    ] {
        if let Some(val) = aux_native["acceptances"][0].get(key)
            && !val.is_null()
        {
            aux_deliv_proj.insert(key.to_string(), val.clone());
        }
    }
    let aux_deliv_dig = compute_canonical_digest(&Value::Object(aux_deliv_proj))?;
    let aux_link_key = compute_canonical_digest(&json!({
        "attack_root": aux_attack_root,
        "objective_id": "obj-aux",
        "acceptance_id": "acc-aux-lean"
    }))?;
    let aux_dig_1 = compute_canonical_digest(&aux_native)?;
    let aux_dig_2 = "b".repeat(64);
    let _ = store.mutate_serialized("test.seed_aux", json!({}), "seed-aux", |tx, _| {
        tx.put_record(
            "native_acceptance_review",
            &aux_link_key,
            json!({
                "attack_root": aux_attack_root,
                "objective_id": "obj-aux",
                "acceptance_id": "acc-aux-lean",
                "checkpoint_id": "checkpoint-aux-lean",
                "delivered_acceptance_digest": aux_deliv_dig,
                "review": {
                    "assignment_id": "asg-r8-aux",
                    "invocation_id": "run-r8-aux",
                    "output_digest": aux_out_ref.sha256,
                    "reviewer_id": "rev-r8-aux",
                    "checkpoint_sha256": aux_ck_sha_real,
                    "contract_digest": aux_contract_dig,
                    "strict_envelope": true,
                    "acceptance_policy_version": 2,
                    "summary_policy_version": 2
                }
            }),
        )?;
        tx.put_record(
            "native_step_verification",
            &aux_sv_key,
            aux_step_rec.clone(),
        )?;
        tx.put_record("native_attempt", &aux_dig_1, aux_native.clone())?;
        tx.put_record(
            "native_attempt_current",
            &aux_ptr_key,
            json!({
                "attack_root": aux_attack_root,
                "objective_id": "obj-aux",
                "native_attempt_digest": aux_dig_1,
                "recorded_revision": 4
            }),
        )?;
        tx.put_record(
            "problem_value",
            "val-1",
            json!({
                "id": "val-1",
                "statement_id": "stmt-1",
                "auxiliary_claims": [{
                    "id": "aux-c1",
                    "statement": aux_stmt,
                    "strength_class": "strong_local",
                    "weakest_sufficient": {
                        "statement": aux_stmt,
                        "surplus_justification": null
                    },
                    "support_ref": {"kind": "result", "id": aux_dig_1},
                    "verification_standing": "formally_checked",
                    "falsification_audit": null
                }]
            }),
        )?;
        Ok(json!({}))
    })?;

    // Initially valid -> no problem_auxiliary_claims_stale blocker!
    let r_aux_ok = assess_problem_post_readiness_in_verifier_dir(&ws, Some(&verifier_dir))?;
    assert!(
        !has_blocker(&r_aux_ok, "problem_auxiliary_claims_stale"),
        "valid auxiliary claim must not trigger stale blocker: {r_aux_ok}"
    );

    // Supersede aux_dig_1 by advancing native_attempt_current -> readiness MUST emit problem_auxiliary_claims_stale!
    let ws_rev = store.mutate_serialized("test.supersede_aux", json!({}), "sup-aux", |tx, _| {
        tx.put_record(
            "native_attempt_current",
            &aux_ptr_key,
            json!({
                "attack_root": aux_attack_root,
                "objective_id": "obj-aux",
                "native_attempt_digest": aux_dig_2,
                "recorded_revision": 5
            }),
        )?;
        Ok(json!({}))
    })?["revision"]
        .as_u64()
        .ok_or("rev")?;

    let r_aux_stale = assess_problem_post_readiness_in_verifier_dir(&ws, Some(&verifier_dir))?;
    assert!(
        has_blocker(&r_aux_stale, "problem_auxiliary_claims_stale"),
        "superseded native_attempt behind stored auxiliary_claim must block readiness: {r_aux_stale}"
    );
    let next_stale = compute_next_action(&ws)?;
    assert!(
        has_blocker(&next_stale["readiness"], "problem_auxiliary_claims_stale")
            || next_stale
                .to_string()
                .contains("problem_auxiliary_claims_stale"),
        "next-action must also surface problem_auxiliary_claims_stale: {next_stale}"
    );
    let dec_stale_err = record_problem_decision(
        &ws,
        json!({"id": "dec-2", "statement_id": "stmt-1", "action": "post", "reason": "try post stale"}),
        ws_rev,
        "dec-2",
    )
    .err()
    .ok_or("record_problem_decision(post) must reject stale auxiliary claims")?;
    assert!(
        dec_stale_err
            .to_string()
            .contains("problem_auxiliary_claims_stale")
            || dec_stale_err.to_string().contains("readiness"),
        "unexpected stale decision error: {dec_stale_err}"
    );
    Ok(())
}

// =========================================================================
// 3. P0-C: Transitive formal standing enforced at accept AND equally across
//    direct acceptance ID and whole-native-attempt citations in problem_v7.
// =========================================================================
#[test]
fn round8_p0_c_transitive_formal_standing_direct_and_attempt_parity() -> TestResult {
    let td = tempdir()?;
    let verifier_td = tempdir()?;
    let verifier_dir = verifier_td.path().join("verifier");
    let ws = td.path().join("ws");
    let stmt = "∀ n : Nat, n ≥ 1 → n + 0 = n";
    let _ws_rev = init_problem_with_openai_route(
        &ws,
        "Every bounded lattice L has a unique bottom element and finite chains.",
    )?;
    let store = ResearchStore::open(&ws, false)?;
    let artifacts = store.build_artifact_store();

    let mixed_step = build_authenticated_lean_step_record(
        &td.path().join("att-mixed"),
        "obj-mixed",
        "step-lean",
        stmt,
        &verifier_dir,
    )?;
    let mixed_root = mixed_step.canon_root.clone();
    let diamond_dir = td.path().join("att-diamond");
    let diamond_base = build_authenticated_lean_step_record(
        &diamond_dir,
        "obj-diamond",
        "step-base",
        "∀ n : Nat, n ≥ 2 → n + 0 = n",
        &verifier_dir,
    )?;
    let diamond_left = build_authenticated_lean_step_record(
        &diamond_dir,
        "obj-diamond",
        "step-left",
        "∀ n : Nat, n ≥ 3 → n + 0 = n",
        &verifier_dir,
    )?;
    let diamond_right = build_authenticated_lean_step_record(
        &diamond_dir,
        "obj-diamond",
        "step-right",
        "∀ n : Nat, n ≥ 4 → n + 0 = n",
        &verifier_dir,
    )?;
    let diamond_top = build_authenticated_lean_step_record(
        &diamond_dir,
        "obj-diamond",
        "step-top",
        stmt,
        &verifier_dir,
    )?;
    let diamond_root = diamond_top.canon_root.clone();
    let ptr_bad = compute_canonical_digest(&json!({
        "attack_root": mixed_root,
        "objective_id": "obj-mixed"
    }))?;
    let ptr_good = compute_canonical_digest(&json!({
        "attack_root": diamond_root,
        "objective_id": "obj-diamond"
    }))?;
    let ptr_xf = compute_canonical_digest(&json!({
        "attack_root": "/tmp/att-xf",
        "objective_id": "obj-xf"
    }))?;

    let mk_v2_lean_bundle = |ob_id: &str,
                             id: &str,
                             claim_stmt: &str,
                             step_name: &str,
                             deps: Vec<&str>,
                             step: &AuthenticatedLeanStepRecord|
     -> Result<(Value, Value, Value), Box<dyn Error>> {
        let claim = json!({
            "statement": claim_stmt,
            "quantifiers": ["forall n >= 1"],
            "assumption_ids": [],
            "proof_policy": "lean-kernel",
            "scope": {"kind": "named", "name": "round8_p0c"}
        });
        let cid = exactory_core::math_search::compute_claim_identity(&claim)?;
        let mut sorted_deps = deps.clone();
        sorted_deps.sort();
        let cand = json!({
            "outcome": "proof",
            "claim_identity": cid,
            "classification": "analytical",
            "standard": "lean-kernel",
            "dependency_ids": sorted_deps,
            "formal_target": step.formal_target.clone()
        });
        let cdig = compute_canonical_digest(&cand)?;
        let ck_id = format!("ck-{id}");
        let ck_sha = compute_canonical_digest(&json!({"id": ck_id, "cdig": cdig}))?;
        Ok((
            json!({"id": ob_id, "status": "accepted", "proof_policy": "lean-kernel", "claim": claim}),
            json!({
                "id": ck_id,
                "obligation_id": ob_id,
                "kind": "proof",
                "claim": claim,
                "claim_identity": cid,
                "checkpoint_sha256": ck_sha,
                "result_candidate": cand,
                "result_candidate_digest": cdig
            }),
            json!({
                "id": id,
                "obligation_id": ob_id,
                "checkpoint_id": ck_id,
                "status": "accepted",
                "standard": "lean-kernel",
                "classification": "analytical",
                "outcome": "proof",
                "witness_eligible": true,
                "claim": claim,
                "claim_identity": cid,
                "checkpoint_sha256": ck_sha,
                "result_candidate_digest": cdig,
                "formal_target": step.formal_target,
                "formal_semantics": step.formal_semantics,
                "axiom_check_status": step.axiom_status,
                "isolation_assurance_tier": "observed_runtime_rollout",
                "independence_standing": "cross_family_attested",
                "dependency_ids": deps,
                "verified_step_evidence": {
                    "schema_version": 1,
                    "entries": [{
                        "step": step_name,
                        "kind": "lean",
                        "status": "pass",
                        "exit_code": 0,
                        "result_sha256": step.result_sha,
                        "receipt_sha256": step.receipt_sha,
                        "axiom_check_status": step.axiom_status
                    }]
                }
            }),
        ))
    };
    let mk_v2_reviewed_bundle = |ob_id: &str,
                                 id: &str,
                                 claim_stmt: &str,
                                 deps: Vec<&str>,
                                 standing: &str|
     -> Result<(Value, Value, Value), Box<dyn Error>> {
        let claim = json!({
            "statement": claim_stmt,
            "quantifiers": ["forall n >= 1"],
            "assumption_ids": [],
            "proof_policy": "reviewed",
            "scope": {"kind": "named", "name": "round8_p0c"}
        });
        let cid = exactory_core::math_search::compute_claim_identity(&claim)?;
        let mut sorted_deps = deps.clone();
        sorted_deps.sort();
        let cand = json!({
            "outcome": "proof",
            "claim_identity": cid,
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": sorted_deps
        });
        let cdig = compute_canonical_digest(&cand)?;
        let ck_id = format!("ck-{id}");
        let ck_sha = compute_canonical_digest(&json!({"id": ck_id, "cdig": cdig}))?;
        Ok((
            json!({"id": ob_id, "status": "accepted", "proof_policy": "reviewed", "claim": claim}),
            json!({
                "id": ck_id,
                "obligation_id": ob_id,
                "kind": "proof",
                "claim": claim,
                "claim_identity": cid,
                "checkpoint_sha256": ck_sha,
                "result_candidate": cand,
                "result_candidate_digest": cdig
            }),
            json!({
                "id": id,
                "obligation_id": ob_id,
                "checkpoint_id": ck_id,
                "status": "accepted",
                "standard": "reviewed",
                "classification": "analytical",
                "outcome": "proof",
                "witness_eligible": true,
                "claim": claim,
                "claim_identity": cid,
                "checkpoint_sha256": ck_sha,
                "result_candidate_digest": cdig,
                "isolation_assurance_tier": "observed_runtime_rollout",
                "independence_standing": standing,
                "dependency_ids": deps
            }),
        ))
    };

    let (m_ob_root, m_ck_root, m_acc_root) = mk_v2_lean_bundle(
        "obligation-000001",
        "acc-lean",
        stmt,
        "step-lean",
        vec!["acc-reviewed"],
        &mixed_step,
    )?;
    let (m_ob_rev, m_ck_rev, m_acc_rev) = mk_v2_reviewed_bundle(
        "obligation-000002",
        "acc-reviewed",
        "Helper lemma H.",
        vec![],
        "cross_family_attested",
    )?;
    // Mixed attempt: acc-lean (lean-kernel) depends on acc-reviewed (reviewed-only)!
    let att_mixed = json!({
        "schema_version": 1,
        "summary_policy_version": 2,
        "attack_root": mixed_root,
        "objective_id": "obj-mixed",
        "contract": {
            "root_obligation": "obligation-000001",
            "proof_policy": "lean-kernel",
            "original_claim": m_ob_root["claim"]
        },
        "state": {
            "proof_status": "open",
            "execution_status": "active",
            "witness_mode": "strict_v2",
            "root_resolution_eligible": false,
            "root_resolution_outcome": null,
            "root_witness_kind": null,
            "root_witness_acceptance_ids": [],
            "root_witness_route_ids": []
        },
        "obligations": [m_ob_root, m_ob_rev],
        "routes": [],
        "checkpoints": [m_ck_rev, m_ck_root],
        "isolation_assurance_tier": "observed_runtime_rollout",
        "independence_standing": "cross_family_attested",
        "axiom_check_status": mixed_step.axiom_status,
        "acceptances": [m_acc_rev, m_acc_root]
    });

    // Full Lean dependency diamond: acc-top -> [acc-left, acc-right] -> acc-base.
    let (d_ob_top, d_ck_top, d_acc_top) = mk_v2_lean_bundle(
        "obligation-000001",
        "acc-top",
        stmt,
        "step-top",
        vec!["acc-left", "acc-right"],
        &diamond_top,
    )?;
    let (d_ob_left, d_ck_left, d_acc_left) = mk_v2_lean_bundle(
        "obligation-000002",
        "acc-left",
        "∀ n : Nat, n ≥ 3 → n + 0 = n",
        "step-left",
        vec!["acc-base"],
        &diamond_left,
    )?;
    let (d_ob_right, d_ck_right, d_acc_right) = mk_v2_lean_bundle(
        "obligation-000003",
        "acc-right",
        "∀ n : Nat, n ≥ 4 → n + 0 = n",
        "step-right",
        vec!["acc-base"],
        &diamond_right,
    )?;
    let (d_ob_base, d_ck_base, d_acc_base) = mk_v2_lean_bundle(
        "obligation-000004",
        "acc-base",
        "∀ n : Nat, n ≥ 2 → n + 0 = n",
        "step-base",
        vec![],
        &diamond_base,
    )?;
    let att_diamond = json!({
        "schema_version": 1,
        "summary_policy_version": 2,
        "attack_root": diamond_root,
        "objective_id": "obj-diamond",
        "contract": {
            "root_obligation": "obligation-000001",
            "proof_policy": "lean-kernel",
            "original_claim": d_ob_top["claim"]
        },
        "state": {
            "proof_status": "open",
            "execution_status": "active",
            "witness_mode": "strict_v2",
            "root_resolution_eligible": false,
            "root_resolution_outcome": null,
            "root_witness_kind": null,
            "root_witness_acceptance_ids": [],
            "root_witness_route_ids": []
        },
        "obligations": [d_ob_top, d_ob_left, d_ob_right, d_ob_base],
        "routes": [],
        "checkpoints": [d_ck_base, d_ck_left, d_ck_right, d_ck_top],
        "isolation_assurance_tier": "observed_runtime_rollout",
        "independence_standing": "cross_family_attested",
        "axiom_check_status": diamond_top.axiom_status,
        "acceptances": [d_acc_base, d_acc_left, d_acc_right, d_acc_top]
    });

    // Cross-family sibling check: acc-xf-top is cross_family_attested, but depends on a degraded leaf!
    let (xf_ob_top, xf_ck_top, xf_acc_top) = mk_v2_reviewed_bundle(
        "obligation-000001",
        "acc-xf-top",
        stmt,
        vec!["acc-xf-leaf"],
        "cross_family_attested",
    )?;
    let (xf_ob_leaf, xf_ck_leaf, xf_acc_leaf) = mk_v2_reviewed_bundle(
        "obligation-000002",
        "acc-xf-leaf",
        "Degraded leaf.",
        vec![],
        "single_family_degraded",
    )?;
    let att_xf = json!({
        "schema_version": 1,
        "summary_policy_version": 2,
        "attack_root": "/tmp/att-xf",
        "objective_id": "obj-xf",
        "contract": {
            "root_obligation": "obligation-000001",
            "proof_policy": "reviewed",
            "original_claim": xf_ob_top["claim"]
        },
        "state": {
            "proof_status": "open",
            "execution_status": "active",
            "witness_mode": "strict_v2",
            "root_resolution_eligible": false,
            "root_resolution_outcome": null,
            "root_witness_kind": null,
            "root_witness_acceptance_ids": [],
            "root_witness_route_ids": []
        },
        "obligations": [xf_ob_top, xf_ob_leaf],
        "routes": [],
        "checkpoints": [xf_ck_leaf, xf_ck_top],
        "isolation_assurance_tier": "observed_runtime_rollout",
        "independence_standing": "cross_family_attested",
        "acceptances": [xf_acc_leaf, xf_acc_top]
    });

    let mut att_diamond = att_diamond;
    let mut p0c_rev = store.load_snapshot()?.revision;
    let mut p0c_link_recs: Vec<(String, Value)> = Vec::new();
    {
        let ar = att_diamond["attack_root"]
            .as_str()
            .unwrap_or("")
            .to_string();
        let oid = att_diamond["objective_id"]
            .as_str()
            .unwrap_or("")
            .to_string();
        let cdig = compute_canonical_digest(&att_diamond["contract"])?;
        let n_acc = att_diamond["acceptances"].as_array().map_or(0, Vec::len);
        for i in 0..n_acc {
            let aid = att_diamond["acceptances"][i]["id"]
                .as_str()
                .unwrap_or("acc")
                .to_string();
            let cid = att_diamond["acceptances"][i]["checkpoint_id"]
                .as_str()
                .unwrap_or("ck")
                .to_string();
            let Some(ck_idx) = att_diamond["checkpoints"].as_array().and_then(|arr| {
                arr.iter()
                    .position(|c| c["id"].as_str() == Some(cid.as_str()))
            }) else {
                continue;
            };
            let new_cid = if cid.starts_with("checkpoint-") {
                cid.clone()
            } else {
                format!("checkpoint-{aid}")
            };
            att_diamond["checkpoints"][ck_idx]["id"] = json!(new_cid);
            att_diamond["acceptances"][i]["checkpoint_id"] = json!(new_cid);
            let cand = att_diamond["checkpoints"][ck_idx]["result_candidate"].clone();
            let ck_claim = att_diamond["checkpoints"][ck_idx]["claim"].clone();
            let ck_kind = att_diamond["checkpoints"][ck_idx]["kind"]
                .as_str()
                .unwrap_or("proof")
                .to_string();
            let ck_ob_id = att_diamond["checkpoints"][ck_idx]["obligation_id"]
                .as_str()
                .unwrap_or("obligation-000001")
                .to_string();
            let pkt_obj = json!({
                "id": new_cid,
                "obligation_id": ck_ob_id,
                "kind": ck_kind,
                "claim": ck_claim,
                "result_candidate": cand
            });
            let ck_sha = compute_canonical_digest(&pkt_obj)?;
            let asg_id = format!("asg-p0c-dia-{aid}");
            let run_id = format!("run-p0c-dia-{aid}");
            let rev_id = format!("rev-p0c-dia-{aid}");
            let out_doc = json!({
                "decision": "approve",
                "objective_id": oid,
                "contract_digest": cdig,
                "target_id": new_cid,
                "packet_sha256": ck_sha,
                "checkpoint_sha256": ck_sha,
                "reviewer_id": rev_id,
                "blocking_objections": [],
                "findings": {"openness": {"outcome": "supported_open"}}
            });
            let out_ref = artifacts.put_bytes(
                encode_canonical_json(&out_doc)?.as_bytes(),
                "application/json",
            )?;
            p0c_rev = create_review_assignment(
                &ws,
                json!({
                    "id": asg_id,
                    "dossier_id": new_cid,
                    "role": "result",
                    "route_id": "route-openai",
                    "reviewer_id": rev_id,
                    "author_id": "author-1",
                    "context": {
                        "objective_id": oid,
                        "contract_digest": cdig,
                        "target_id": new_cid,
                        "packet_sha256": ck_sha,
                        "checkpoint_sha256": ck_sha,
                        "native_packet": pkt_obj
                    }
                }),
                p0c_rev,
                &format!("ca-p0c-{aid}"),
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
            p0c_rev = record_review_run(
                &ws,
                json!({
                    "id": run_id,
                    "assignment_id": asg_id,
                    "route_id": "route-openai",
                    "status": "completed",
                    "output": out_ref,
                    "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                    "context_evidence": build_verified_context_evidence()
                }),
                p0c_rev,
                &format!("rr-p0c-{aid}"),
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
            att_diamond["checkpoints"][ck_idx]["checkpoint_sha256"] = json!(ck_sha);
            att_diamond["acceptances"][i]["checkpoint_sha256"] = json!(ck_sha);
            att_diamond["acceptances"][i]["review_assignment_id"] = json!(asg_id);
            att_diamond["acceptances"][i]["acceptance_policy_version"] = json!(2);
            att_diamond["acceptances"][i]["attestation_invocation_id"] = json!(run_id);
            att_diamond["acceptances"][i]["attestation_output_digest"] = json!(out_ref.sha256);
            let mut deliv_proj = serde_json::Map::new();
            for key in [
                "id",
                "checkpoint_id",
                "obligation_id",
                "outcome",
                "classification",
                "standard",
                "status",
                "claims_openness",
                "evidence_digests",
                "dependency_ids",
                "route_id",
                "claim_identity",
                "checkpoint_sha256",
                "result_candidate_digest",
                "acceptance_policy_version",
                "formal_target",
                "formal_semantics",
                "formal_correspondence_standing",
                "formal_correspondence_attestation_digest",
                "review_id",
                "review_assignment_id",
                "attestation_invocation_id",
                "attestation_output_digest",
            ] {
                if let Some(val) = att_diamond["acceptances"][i].get(key)
                    && !val.is_null()
                {
                    deliv_proj.insert(key.to_string(), val.clone());
                }
            }
            let deliv_dig = compute_canonical_digest(&Value::Object(deliv_proj))?;
            let link_key = compute_canonical_digest(&json!({
                "attack_root": ar,
                "objective_id": oid,
                "acceptance_id": aid
            }))?;
            p0c_link_recs.push((
                link_key,
                json!({
                    "attack_root": ar,
                    "objective_id": oid,
                    "acceptance_id": aid,
                    "checkpoint_id": new_cid,
                    "delivered_acceptance_digest": deliv_dig,
                    "review": {
                        "assignment_id": asg_id,
                        "invocation_id": run_id,
                        "output_digest": out_ref.sha256,
                        "reviewer_id": rev_id,
                        "checkpoint_sha256": ck_sha,
                        "contract_digest": cdig,
                        "strict_envelope": true,
                        "acceptance_policy_version": 2,
                        "summary_policy_version": 2
                    }
                }),
            ));
        }
    }
    let snap_seed_res =
        store.mutate_serialized("test.seed_p0c", json!({}), "seed-p0c", |tx, _| {
            for (ar, oid, step) in [
                (&mixed_root, "obj-mixed", &mixed_step),
                (&diamond_root, "obj-diamond", &diamond_base),
                (&diamond_root, "obj-diamond", &diamond_left),
                (&diamond_root, "obj-diamond", &diamond_right),
                (&diamond_root, "obj-diamond", &diamond_top),
            ] {
                let sv_key = compute_canonical_digest(&json!({
                    "attack_root": ar,
                    "objective_id": oid,
                    "receipt_sha256": step.receipt_sha
                }))?;
                tx.put_record(
                    "native_step_verification",
                    &sv_key,
                    step.step_record.clone(),
                )?;
            }
            for (k, v) in &p0c_link_recs {
                tx.put_record("native_acceptance_review", k, v.clone())?;
            }
            let dig_mixed = compute_canonical_digest(&att_mixed)?;
            let dig_diamond = compute_canonical_digest(&att_diamond)?;
            let dig_xf = compute_canonical_digest(&att_xf)?;
            let mixed_root_val = att_mixed["attack_root"].clone();
            let mixed_obj_val = att_mixed["objective_id"].clone();
            let diamond_root_val = att_diamond["attack_root"].clone();
            let diamond_obj_val = att_diamond["objective_id"].clone();
            let xf_root_val = att_xf["attack_root"].clone();
            let xf_obj_val = att_xf["objective_id"].clone();
            tx.put_record("native_attempt", &dig_mixed, att_mixed)?;
            tx.put_record(
                "native_attempt_current",
                &ptr_bad,
                json!({
                    "attack_root": mixed_root_val,
                    "objective_id": mixed_obj_val,
                    "native_attempt_digest": dig_mixed
                }),
            )?;
            tx.put_record("native_attempt", &dig_diamond, att_diamond)?;
            tx.put_record(
                "native_attempt_current",
                &ptr_good,
                json!({
                    "attack_root": diamond_root_val,
                    "objective_id": diamond_obj_val,
                    "native_attempt_digest": dig_diamond
                }),
            )?;
            tx.put_record("native_attempt", &dig_xf, att_xf)?;
            tx.put_record(
                "native_attempt_current",
                &ptr_xf,
                json!({
                    "attack_root": xf_root_val,
                    "objective_id": xf_obj_val,
                    "native_attempt_digest": dig_xf
                }),
            )?;
            Ok(json!({
                "dig_mixed": dig_mixed,
                "dig_diamond": dig_diamond,
                "dig_xf": dig_xf
            }))
        })?;
    let dig_mixed = snap_seed_res["result"]["dig_mixed"]
        .as_str()
        .ok_or("dig_mixed")?
        .to_string();
    let dig_diamond = snap_seed_res["result"]["dig_diamond"]
        .as_str()
        .ok_or("dig_diamond")?
        .to_string();

    let snap = store.load_snapshot()?;
    let mk_claim = |standing: &str, target_id: &str| {
        json!([{
            "id": "c-p0c",
            "statement": stmt,
            "strength_class": "strong_local",
            "weakest_sufficient": {
                "statement": stmt,
                "surplus_justification": null
            },
            "support_ref": {"kind": "result", "id": target_id},
            "verification_standing": standing,
            "falsification_audit": null
        }])
    };

    // Mixed dependency MUST FAIL for BOTH whole-attempt AND direct acceptance ID!
    assert!(
        validate_auxiliary_claims_in_verifier_dir(
            &mk_claim("formally_checked", &dig_mixed),
            &snap,
            &artifacts,
            Some(&verifier_dir),
        )
        .is_err(),
        "whole-attempt reference with reviewed-only dependency must fail formally_checked"
    );
    assert!(
        validate_auxiliary_claims_in_verifier_dir(
            &mk_claim("formally_checked", "acc-lean"),
            &snap,
            &artifacts,
            Some(&verifier_dir),
        )
        .is_err(),
        "direct acceptance reference depending on reviewed-only proof must fail formally_checked"
    );

    // Full Lean diamond MUST PASS for BOTH whole-attempt AND direct acceptance ID!
    validate_auxiliary_claims_in_verifier_dir(
        &mk_claim("formally_checked", &dig_diamond),
        &snap,
        &artifacts,
        Some(&verifier_dir),
    )?;
    validate_auxiliary_claims_in_verifier_dir(
        &mk_claim("formally_checked", "acc-top"),
        &snap,
        &artifacts,
        Some(&verifier_dir),
    )?;

    // Cross-family transitive dependency standing: degraded leaf MUST FAIL direct citation!
    assert!(
        validate_auxiliary_claims_in_verifier_dir(
            &mk_claim("cross_family_attested", "acc-xf-top"),
            &snap,
            &artifacts,
            Some(&verifier_dir),
        )
        .is_err(),
        "cross_family_attested acceptance depending on single_family_degraded leaf must fail"
    );
    Ok(())
}

// =========================================================================
// 4. P1-B & P1-C: Strict outcomes.footholds/obstructions decoding on solver
//    attempts AND strict claim_id / auxiliary_claim_id alias checks.
// =========================================================================
#[test]
fn round8_p1_b_p1_c_strict_outcomes_and_claim_id_aliases() -> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws");
    let stmt = "For every n >= 1, strict parent validation property S(n) holds.";
    let mut ws_rev = init_problem_with_openai_route(&ws, stmt)?;
    let store = ResearchStore::open(&ws, false)?;
    let artifacts = store.build_artifact_store();

    let ptr_key = compute_canonical_digest(&json!({
        "attack_root": "/tmp/att-p1b",
        "objective_id": "obj-p1b"
    }))?;
    let contract_val = build_contract("n-p1b", stmt, "reviewed");
    let contract_dig = compute_canonical_digest(&contract_val)?;
    let sub_claim = json!({
        "statement": "Sublemma Q.",
        "quantifiers": [],
        "assumption_ids": [],
        "proof_policy": "reviewed",
        "scope": {"kind": "named", "name": "sublemma_q"}
    });
    let sub_cid = exactory_core::math_search::compute_claim_identity(&sub_claim)?;
    let sub_cand = json!({
        "outcome": "proof",
        "claim_identity": sub_cid,
        "classification": "analytical",
        "standard": "reviewed",
        "dependency_ids": []
    });
    let sub_cand_dig = compute_canonical_digest(&sub_cand)?;
    let sub_native_pkt = json!({
        "id": "checkpoint-000002",
        "obligation_id": "obligation-000002",
        "kind": "proof",
        "claim": sub_claim,
        "result_candidate": sub_cand
    });
    let sub_ck_sha = compute_canonical_digest(&sub_native_pkt)?;
    let sub_out_doc = json!({
        "decision": "approve",
        "objective_id": "obj-p1b",
        "contract_digest": contract_dig,
        "target_id": "checkpoint-000002",
        "packet_sha256": sub_ck_sha,
        "checkpoint_sha256": sub_ck_sha,
        "reviewer_id": "rev-p1b-sub",
        "blocking_objections": [],
        "findings": {"openness": {"outcome": "supported_open"}}
    });
    let sub_out_ref = artifacts.put_bytes(
        encode_canonical_json(&sub_out_doc)?.as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-p1b-sub",
            "dossier_id": "checkpoint-000002",
            "role": "result",
            "route_id": "route-openai",
            "reviewer_id": "rev-p1b-sub",
            "author_id": "author-1",
            "context": {
                "objective_id": "obj-p1b",
                "contract_digest": contract_dig,
                "target_id": "checkpoint-000002",
                "packet_sha256": sub_ck_sha,
                "checkpoint_sha256": sub_ck_sha,
                "native_packet": sub_native_pkt
            }
        }),
        ws_rev,
        "ca-p1b-sub",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    ws_rev = record_review_run(
        &ws,
        json!({
            "id": "run-p1b-sub",
            "assignment_id": "asg-p1b-sub",
            "route_id": "route-openai",
            "status": "completed",
            "output": sub_out_ref,
            "context_evidence": build_verified_context_evidence(),
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"}
        }),
        ws_rev,
        "rr-p1b-sub",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let sub_acc_val = json!({
        "id": "acc-sub-ok",
        "obligation_id": "obligation-000002",
        "checkpoint_id": "checkpoint-000002",
        "status": "accepted",
        "outcome": "proof",
        "classification": "analytical",
        "standard": "reviewed",
        "witness_eligible": true,
        "dependency_ids": [],
        "claim": sub_claim,
        "claim_identity": sub_cid,
        "checkpoint_sha256": sub_ck_sha,
        "result_candidate_digest": sub_cand_dig,
        "acceptance_policy_version": 2,
        "review_assignment_id": "asg-p1b-sub",
        "attestation_invocation_id": "run-p1b-sub",
        "attestation_output_digest": sub_out_ref.sha256
    });
    let mut sub_acc_proj = serde_json::Map::new();
    for key in [
        "id",
        "checkpoint_id",
        "obligation_id",
        "outcome",
        "classification",
        "standard",
        "status",
        "dependency_ids",
        "claim_identity",
        "checkpoint_sha256",
        "result_candidate_digest",
        "acceptance_policy_version",
        "review_assignment_id",
        "attestation_invocation_id",
        "attestation_output_digest",
    ] {
        if let Some(v) = sub_acc_val.get(key) {
            sub_acc_proj.insert(key.to_string(), v.clone());
        }
    }
    let sub_deliv_dig = compute_canonical_digest(&Value::Object(sub_acc_proj))?;
    let sub_link_key = compute_canonical_digest(&json!({
        "attack_root": "/tmp/att-p1b",
        "objective_id": "obj-p1b",
        "acceptance_id": "acc-sub-ok"
    }))?;
    let att_val = json!({
        "schema_version": 1,
        "summary_policy_version": 2,
        "objective_id": "obj-p1b",
        "attack_root": "/tmp/att-p1b",
        "contract": contract_val,
        "state": {
            "proof_status": "open",
            "execution_status": "active",
            "closure_digest": null,
            "witness_mode": "strict_v2",
            "root_resolution_eligible": false,
            "root_resolution_outcome": null,
            "root_witness_kind": null,
            "root_witness_acceptance_ids": [],
            "root_witness_route_ids": []
        },
        "obligations": [
            {"id": "obligation-000001", "status": "open", "proof_policy": "reviewed", "claim": {"statement": stmt, "quantifiers": ["forall n >= 1"], "assumption_ids": ["A1"], "proof_policy": "reviewed", "scope": {"kind": "named", "name": "round8_regression"}}},
            {"id": "obligation-000002", "status": "accepted", "proof_policy": "reviewed", "claim": sub_claim}
        ],
        "routes": [],
        "checkpoints": [{
            "id": "checkpoint-000002",
            "obligation_id": "obligation-000002",
            "kind": "proof",
            "claim": sub_claim,
            "claim_identity": sub_cid,
            "checkpoint_sha256": sub_ck_sha,
            "result_candidate": sub_cand,
            "result_candidate_digest": sub_cand_dig
        }],
        "acceptances": [sub_acc_val],
        "retreats": [],
        "failed_strategies": [],
        "nodes": [],
        "totals": {"moves": 1, "runs": 1, "elapsed_seconds": null, "workers": 1, "timeout_seconds": 60, "historical_usage": "known"}
    });
    let dig = compute_canonical_digest(&att_val)?;
    let _ = ws_rev;
    let mut ws_rev = store.mutate_serialized("test.seed_p1b", json!({}), "seed-p1b", |tx, _| {
        tx.put_record(
            "native_acceptance_review",
            &sub_link_key,
            json!({
                "attack_root": "/tmp/att-p1b",
                "objective_id": "obj-p1b",
                "acceptance_id": "acc-sub-ok",
                "checkpoint_id": "checkpoint-000002",
                "delivered_acceptance_digest": sub_deliv_dig,
                "review": {
                    "assignment_id": "asg-p1b-sub",
                    "invocation_id": "run-p1b-sub",
                    "output_digest": sub_out_ref.sha256,
                    "reviewer_id": "rev-p1b-sub",
                    "checkpoint_sha256": sub_ck_sha,
                    "contract_digest": contract_dig,
                    "strict_envelope": true,
                    "acceptance_policy_version": 2,
                    "summary_policy_version": 2
                }
            }),
        )?;
        tx.put_record("native_attempt", &dig, att_val)?;
        tx.put_record(
            "native_attempt_current",
            &ptr_key,
            json!({
                "attack_root": "/tmp/att-p1b",
                "objective_id": "obj-p1b",
                "native_attempt_digest": dig,
                "summary_policy_version": 2,
                "recorded_revision": 1
            }),
        )?;
        Ok(json!({}))
    })?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // P1-B: Malformed footholds and obstructions MUST ALL be rejected with outcomes_invalid!
    let bad_outcomes = [
        (
            "footholds_not_array",
            json!({"resolved": false, "footholds": "bad", "unresolved": [], "obstructions": []}),
        ),
        (
            "foothold_not_object",
            json!({"resolved": false, "footholds": ["bad"], "unresolved": [], "obstructions": []}),
        ),
        (
            "foothold_missing_evidence",
            json!({"resolved": false, "footholds": [{"claim": "C"}], "unresolved": [], "obstructions": []}),
        ),
        (
            "foothold_missing_acceptance_id",
            json!({"resolved": false, "footholds": [{"claim": "C", "evidence": {"kind": "acceptance"}}], "unresolved": [], "obstructions": []}),
        ),
        (
            "foothold_non_string_acceptance_id",
            json!({"resolved": false, "footholds": [{"claim": "C", "evidence": {"kind": "acceptance", "acceptance_id": 123}}], "unresolved": [], "obstructions": []}),
        ),
        (
            "obstructions_not_array",
            json!({"resolved": false, "footholds": [], "unresolved": [], "obstructions": {}}),
        ),
        (
            "obstruction_empty_acceptance_id",
            json!({"resolved": false, "footholds": [], "unresolved": [], "obstructions": [{"claim": "O", "scope": "all", "evidence": {"kind": "acceptance", "acceptance_id": "  "}}]}),
        ),
    ];
    for (idx, (label, outcomes)) in bad_outcomes.iter().enumerate() {
        let err = record_problem_attempt(
            &ws,
            json!({
                "id": format!("pa-bad-{idx}"),
                "statement_id": "stmt-1",
                "kind": "solver",
                "solver": {"native_attempt_digest": dig, "applicability": "direct"},
                "outcomes": outcomes,
                "proportion": {"extension_reason": null}
            }),
            ws_rev,
            &format!("pa-bad-{idx}"),
        )
        .err()
        .ok_or_else(|| format!("malformed outcomes '{label}' must be rejected"))?;
        assert!(
            err.to_string().contains("outcomes_invalid"),
            "expected outcomes_invalid for '{label}', got: {err}"
        );
    }

    // Passing control: valid solver foothold citing eligible acceptance succeeds.
    ws_rev = record_problem_attempt(
        &ws,
        json!({
            "id": "pa-good",
            "statement_id": "stmt-1",
            "kind": "solver",
            "solver": {"native_attempt_digest": dig, "applicability": "direct"},
            "outcomes": {
                "resolved": false,
                "footholds": [{"claim": "Sublemma Q proved", "evidence": {"kind": "acceptance", "acceptance_id": "acc-sub-ok"}}],
                "unresolved": [{"description": "root still open"}],
                "obstructions": []
            },
            "proportion": {"extension_reason": null}
        }),
        ws_rev,
        "pa-good",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // P1-C: Contradictory claim_id vs auxiliary_claim_id in review output artifacts (top-level AND sibling entries).
    let proof_blob = artifacts.put_bytes(b"auxiliary proof note\n", "text/plain")?;
    let support_ref_val = json!({
        "kind": "cas_artifact",
        "sha256": proof_blob.sha256,
        "path": proof_blob.path,
        "size": proof_blob.size,
        "media_type": proof_blob.media_type
    });
    let aux_stmt = "Auxiliary claim verified by cross-family review.";
    let seed_review_for_output =
        |tag: &str, out_doc: Value, cur_rev: u64| -> Result<u64, Box<dyn Error>> {
            let out_bytes = encode_canonical_json(&out_doc)?.into_bytes();
            let out_ref = artifacts.put_bytes(&out_bytes, "application/json")?;
            let asg_id = format!("asg-p1c-{tag}");
            let run_id = format!("run-p1c-{tag}");
            let mut r = create_review_assignment(
                &ws,
                json!({
                    "id": asg_id,
                    "dossier_id": "stmt-1",
                    "role": "bar",
                    "route_id": "route-openai",
                    "reviewer_id": format!("rev-{tag}"),
                    "author_id": "author-1",
                    "context": {"target_id": "val-1", "review_role": "bar"}
                }),
                cur_rev,
                &format!("req-asg-{tag}"),
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
            r = record_review_run(
                &ws,
                json!({
                    "id": run_id,
                    "assignment_id": asg_id,
                    "status": "completed",
                    "output": out_ref,
                    "usage": {},
                    "context_evidence": build_verified_context_evidence()
                }),
                r,
                &format!("req-run-{tag}"),
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
            Ok(r)
        };

    let make_aux = |claim_id: &str| {
        json!([{
            "id": claim_id,
            "statement": aux_stmt,
            "strength_class": "directional_or_witness_local",
            "weakest_sufficient": {
                "statement": aux_stmt,
                "surplus_justification": null
            },
            "support_ref": support_ref_val,
            "verification_standing": "cross_family_attested",
            "falsification_audit": null
        }])
    };

    // (1) Passing control: agreeing claim_id == auxiliary_claim_id passes!
    ws_rev = seed_review_for_output(
        "ok",
        json!({
            "claim_id": "claim-ok",
            "auxiliary_claim_id": "claim-ok",
            "statement": aux_stmt,
            "support_ref": support_ref_val,
            "decision": "approve",
            "blocking_objections": []
        }),
        ws_rev,
    )?;
    validate_auxiliary_claims(&make_aux("claim-ok"), &store.load_snapshot()?, &artifacts)?;

    // (2) Top-level contradictory claim_id vs auxiliary_claim_id -> REJECTED!
    ws_rev = seed_review_for_output(
        "top-conflict",
        json!({
            "claim_id": "claim-top-conflict",
            "auxiliary_claim_id": "claim-other",
            "statement": aux_stmt,
            "support_ref": support_ref_val,
            "decision": "approve",
            "blocking_objections": []
        }),
        ws_rev,
    )?;
    assert!(
        validate_auxiliary_claims(
            &make_aux("claim-top-conflict"),
            &store.load_snapshot()?,
            &artifacts
        )
        .is_err(),
        "contradictory top-level claim_id vs auxiliary_claim_id must fail"
    );

    // (3) Non-string claim_id -> REJECTED!
    ws_rev = seed_review_for_output(
        "non-str",
        json!({
            "claim_id": 42,
            "auxiliary_claim_id": "claim-non-str",
            "statement": aux_stmt,
            "support_ref": support_ref_val,
            "decision": "approve",
            "blocking_objections": []
        }),
        ws_rev,
    )?;
    assert!(
        validate_auxiliary_claims(
            &make_aux("claim-non-str"),
            &store.load_snapshot()?,
            &artifacts
        )
        .is_err(),
        "non-string claim_id must fail"
    );

    // (4) Contradictory sibling entry inside claim_reviews (even though claim-sibling-conflict
    //     itself has a clean entry!) -> REJECTED before filtering!
    let _ = seed_review_for_output(
        "sibling-conflict",
        json!({
            "decision": "approve",
            "blocking_objections": [],
            "claim_reviews": [
                {
                    "claim_id": "claim-sibling-conflict",
                    "statement": aux_stmt,
                    "support_ref": support_ref_val,
                    "decision": "approve",
                    "blocking_objections": []
                },
                {
                    "claim_id": "claim-other",
                    "auxiliary_claim_id": "claim-sibling-conflict",
                    "statement": aux_stmt,
                    "support_ref": support_ref_val,
                    "decision": "reject",
                    "blocking_objections": ["contradiction"]
                }
            ]
        }),
        ws_rev,
    )?;
    assert!(
        validate_auxiliary_claims(
            &make_aux("claim-sibling-conflict"),
            &store.load_snapshot()?,
            &artifacts
        )
        .is_err(),
        "contradictory claim_id/auxiliary_claim_id on sibling review entry must fail before filtering"
    );
    Ok(())
}

// =========================================================================
// 5. P1-D: Unified evidence positivity semantics across assessment.result,
//    validity_checks, and imported execution_results.
// =========================================================================
#[test]
fn round8_p1_d_unified_evidence_positivity_semantics() -> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws");
    let _ = init_study_workspace(&ws, "r8-p1d", None)?;
    let store = ResearchStore::open(&ws, false)?;
    let mut rev = store.load_snapshot()?.revision;

    let good_out_ref = store
        .build_artifact_store()
        .put_bytes(b"{\"value\":0.925}\n", "application/json")?;
    // Passing controls (validity_checks omitted so `result` is the sole evidence).
    let good_results = [
        ("ok_true", json!({"ok": true})),
        ("finite_metric", json!({"metric": 0.925})),
        (
            "structured_statement_evidence",
            json!({
                "statement": "Treatment improves accuracy over baseline.",
                "evidence": [{
                    "kind": "result",
                    "execution_id": "er-good-2",
                    "output_id": "metrics",
                    "artifact": good_out_ref,
                    "locator": {"kind": "json", "pointer": "/value", "value": 0.925}
                }]
            }),
        ),
    ];
    for (idx, (label, res_obj)) in good_results.iter().enumerate() {
        let cid = format!("cyc-good-{idx}");
        let eid = format!("er-good-{idx}");
        let aid = format!("ass-good-{idx}");
        rev = record_cycle(
            &ws,
            json!({"id": cid, "hypothesis": "H"}),
            rev,
            &format!("cg-{idx}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let mut exec_payload = json!({
            "id": eid,
            "cycle_id": cid,
            "status": "completed",
            "exit_code": 0,
            "ok": true,
            "origin": {"kind": "imported"}
        });
        if idx == 2 {
            exec_payload["outputs"] = json!({"metrics": good_out_ref});
        }
        rev = record_execution_result(&ws, exec_payload, rev, &format!("erg-{idx}"))?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = record_cycle_assessment(
            &ws,
            json!({"id": aid, "cycle_id": cid, "disposition": "supported", "execution_ids": [eid], "result": res_obj}),
            rev,
            &format!("ag-{idx}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = record_checkpoint(
            &ws,
            json!({"id": format!("cp-good-{idx}"), "cycle_id": cid, "status": "valid", "assessment_id": aid}),
            rev,
            &format!("cpg-{idx}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let _ = label;
    }

    // Rejected negative/indeterminate `result` objects (validity_checks omitted!).
    let bad_results = [
        ("unrelated_note", json!({"note": "still checking"})),
        ("ok_null", json!({"ok": null})),
        ("status_indeterminate", json!({"status": "indeterminate"})),
        ("metric_with_ok_false", json!({"metric": 1.0, "ok": false})),
        ("ok_true_exit_nonzero", json!({"ok": true, "exit_code": 1})),
        (
            "structured_empty_evidence",
            json!({"statement": "no evidence", "evidence": []}),
        ),
    ];
    for (idx, (label, res_obj)) in bad_results.iter().enumerate() {
        let cid = format!("cyc-badres-{idx}");
        let eid = format!("er-badres-{idx}");
        let aid = format!("ass-badres-{idx}");
        rev = record_cycle(
            &ws,
            json!({"id": cid, "hypothesis": "H"}),
            rev,
            &format!("cbr-{idx}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = record_execution_result(
            &ws,
            json!({"id": eid, "cycle_id": cid, "status": "completed", "exit_code": 0, "ok": true, "origin": {"kind": "imported"}}),
            rev,
            &format!("erbr-{idx}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = record_cycle_assessment(
            &ws,
            json!({"id": aid, "cycle_id": cid, "disposition": "supported", "execution_ids": [eid], "result": res_obj}),
            rev,
            &format!("abr-{idx}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let err = record_checkpoint(
            &ws,
            json!({"id": format!("cp-br-{idx}"), "cycle_id": cid, "status": "valid", "assessment_id": aid}),
            rev,
            &format!("cpbr-{idx}"),
        )
        .err()
        .ok_or_else(|| format!("indeterminate/contradictory result '{label}' must fail"))?;
        assert!(
            err.to_string()
                .contains("checkpoint_assessment_not_positive"),
            "unexpected error for '{label}': {err}"
        );
    }

    // Rejected contradictory validity_checks (paired with valid `result: {"ok": true}`).
    let bad_vchecks = [
        (
            "passed_true_ok_false_exit_1",
            json!([{"name": "c1", "passed": true, "ok": false, "exit_code": 1}]),
        ),
        (
            "passed_true_buggy",
            json!([{"name": "c1", "passed": true, "is_buggy": true}]),
        ),
        ("unrelated_note_check", json!([{"name": "c1", "note": "x"}])),
    ];
    for (idx, (label, vc)) in bad_vchecks.iter().enumerate() {
        let cid = format!("cyc-badvc-{idx}");
        let eid = format!("er-badvc-{idx}");
        let aid = format!("ass-badvc-{idx}");
        rev = record_cycle(
            &ws,
            json!({"id": cid, "hypothesis": "H"}),
            rev,
            &format!("cbv-{idx}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = record_execution_result(
            &ws,
            json!({"id": eid, "cycle_id": cid, "status": "completed", "exit_code": 0, "ok": true, "origin": {"kind": "imported"}}),
            rev,
            &format!("erbv-{idx}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = record_cycle_assessment(
            &ws,
            json!({"id": aid, "cycle_id": cid, "disposition": "supported", "execution_ids": [eid], "result": {"ok": true}, "validity_checks": vc}),
            rev,
            &format!("abv-{idx}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let err = record_checkpoint(
            &ws,
            json!({"id": format!("cp-bv-{idx}"), "cycle_id": cid, "status": "valid", "assessment_id": aid}),
            rev,
            &format!("cpbv-{idx}"),
        )
        .err()
        .ok_or_else(|| format!("contradictory validity_check '{label}' must fail"))?;
        assert!(
            err.to_string()
                .contains("checkpoint_assessment_not_positive"),
            "unexpected error for '{label}': {err}"
        );
    }

    // Rejected contradictory imported execution_results (even with exit_code=0 & status=completed!).
    let bad_execs = [
        (
            "passed_false",
            json!({"status": "completed", "exit_code": 0, "passed": false, "origin": {"kind": "imported"}}),
        ),
        (
            "failed_true",
            json!({"status": "completed", "exit_code": 0, "failed": true, "origin": {"kind": "imported"}}),
        ),
        (
            "timed_out_true",
            json!({"status": "completed", "exit_code": 0, "timed_out": true, "origin": {"kind": "imported"}}),
        ),
        (
            "error_present",
            json!({"status": "completed", "exit_code": 0, "error": "OOM", "origin": {"kind": "imported"}}),
        ),
    ];
    for (idx, (label, mut exec_doc)) in bad_execs.into_iter().enumerate() {
        let cid = format!("cyc-badex-{idx}");
        let eid = format!("er-badex-{idx}");
        let aid = format!("ass-badex-{idx}");
        exec_doc["id"] = json!(eid);
        exec_doc["cycle_id"] = json!(cid);
        rev = record_cycle(
            &ws,
            json!({"id": cid, "hypothesis": "H"}),
            rev,
            &format!("cbe-{idx}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = record_execution_result(&ws, exec_doc, rev, &format!("erbe-{idx}"))?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = record_cycle_assessment(
            &ws,
            json!({"id": aid, "cycle_id": cid, "disposition": "supported", "execution_ids": [eid], "result": {"ok": true}}),
            rev,
            &format!("abe-{idx}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let err = record_checkpoint(
            &ws,
            json!({"id": format!("cp-be-{idx}"), "cycle_id": cid, "status": "valid", "assessment_id": aid}),
            rev,
            &format!("cpbe-{idx}"),
        )
        .err()
        .ok_or_else(|| format!("contradictory imported execution_result '{label}' must fail"))?;
        assert!(
            err.to_string()
                .contains("checkpoint_assessment_not_positive"),
            "unexpected error for '{label}': {err}"
        );
    }
    Ok(())
}

// =========================================================================
// 6. P1-E & P1-F: Incomplete v1 math delivery rejected unconditionally AND
//    genuine 0.95.0 execution store replays & reconciles cleanly.
// =========================================================================
#[tokio::test]
async fn round8_p1_e_p1_f_incomplete_v1_math_delivery_and_v0950_execution_compat() -> TestResult {
    // --- P1-E: Incomplete v1 deliver-attempt missing summary or attack_root fails replay ---
    {
        let td = tempdir()?;
        let ws = td.path().join("ws");
        let att = td.path().join("attack");
        fs::create_dir_all(&ws)?;
        fs::create_dir_all(att.join(".search"))?;
        let canon_ws = fs::canonicalize(&ws)?.display().to_string();
        let canon_att = fs::canonicalize(&att)?.display().to_string();
        let raw = GOLDEN_V0950_MATH_FIXTURE
            .replace("__ATTACK_ROOT__", &canon_att)
            .replace("__WS_ROOT__", &canon_ws);
        let fx: Value = serde_json::from_str(&raw)?;
        let mut tree_val = fx["tree_after_deliver"].clone();
        // Recompute event spec_digest and deliver-attempt summary digest after path substitution.
        if let Some(evs) = tree_val["events"].as_array_mut() {
            for ev in evs.iter_mut() {
                if let Some(spec) = ev["payload"].get("spec").cloned() {
                    ev["payload"]["spec_digest"] = json!(compute_canonical_digest(&spec)?);
                }
                if ev["payload"]["command"].as_str() == Some("deliver-attempt")
                    && let Some(sum) = ev["payload"]["result"].get("summary").cloned()
                {
                    ev["payload"]["result"]["native_attempt_digest"] =
                        json!(compute_canonical_digest(&sum)?);
                }
            }
        }

        // Control: genuine unmodified 0.95.0 tree replays cleanly!
        let tree_path = att.join(".search/tree.json");
        fs::write(&tree_path, serde_json::to_vec_pretty(&tree_val)?)?;
        let ok_status = execute_search_command(
            &att,
            &SearchCommandRequest {
                command: "status",
                target: None,
                spec: json!({}),
                workspace_root: Some(&ws),
                expected_revision: None,
                request_id: None,
                is_check: false,
            },
        )?;
        assert_eq!(ok_status["proof_status"], json!("proved"));

        // Strip `summary` AND `attack_root` from event 14 (`deliver-attempt`) -> MUST FAIL!
        let mut stripped = tree_val.clone();
        if let Some(ev_res) = stripped["events"][13]["payload"]["result"].as_object_mut() {
            ev_res.remove("summary");
            ev_res.remove("attack_root");
        }
        fs::write(&tree_path, serde_json::to_vec_pretty(&stripped)?)?;
        let err = execute_search_command(
            &att,
            &SearchCommandRequest {
                command: "status",
                target: None,
                spec: json!({}),
                workspace_root: Some(&ws),
                expected_revision: None,
                request_id: None,
                is_check: false,
            },
        )
        .err()
        .ok_or("incomplete v1 deliver-attempt missing summary & attack_root must fail replay")?;
        assert!(
            err.to_string().contains("tree_event_result_invalid"),
            "expected tree_event_result_invalid, got: {err}"
        );

        // Also strip ONLY `summary` -> MUST STILL FAIL!
        let mut stripped_sum = tree_val;
        if let Some(ev_res) = stripped_sum["events"][13]["payload"]["result"].as_object_mut() {
            ev_res.remove("summary");
        }
        fs::write(&tree_path, serde_json::to_vec_pretty(&stripped_sum)?)?;
        let err_sum = execute_search_command(
            &att,
            &SearchCommandRequest {
                command: "status",
                target: None,
                spec: json!({}),
                workspace_root: Some(&ws),
                expected_revision: None,
                request_id: None,
                is_check: false,
            },
        )
        .err()
        .ok_or("incomplete v1 deliver-attempt missing summary must fail replay")?;
        assert!(
            err_sum.to_string().contains("tree_event_result_invalid"),
            "expected tree_event_result_invalid, got: {err_sum}"
        );
    }

    // --- P1-F: Genuine 0.95.0 execution store fixture replay & recovery ---
    {
        let td = tempdir()?;
        let ws = td.path().join("ws-exec-0950");
        fs::create_dir_all(ws.join(".exactory"))?;
        let fx: Value = serde_json::from_str(GOLDEN_V0950_EXEC_FIXTURE)?;

        // Materialize store-v2.json, CAS objects, and run_dirs from golden 0.95.0 fixture.
        fs::write(
            ws.join(".exactory/store-v2.json"),
            serde_json::to_vec_pretty(&fx["store_v2"])?,
        )?;
        if let Some(cas_map) = fx["cas_objects"].as_object() {
            for (rel, content) in cas_map {
                let target = ws.join(rel);
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::write(target, content.as_str().ok_or("cas str")?)?;
            }
        }
        if let Some(runs_map) = fx["run_dirs"].as_object() {
            for (run_id, files_val) in runs_map {
                let rdir = ws.join("research/runs").join(run_id);
                if let Some(fmap) = files_val.as_object() {
                    for (rel, content) in fmap {
                        let target = rdir.join(rel);
                        if let Some(parent) = target.parent() {
                            fs::create_dir_all(parent)?;
                        }
                        fs::write(target, content.as_str().ok_or("run file str")?)?;
                    }
                }
            }
        }

        let store = ResearchStore::open(&ws, false)?;
        let verified_rev = store.verify_integrity()?;
        assert_eq!(
            verified_rev, 9,
            "genuine 0.95.0 store must pass integrity check"
        );

        // (1) Replay completed 0.95.0 admission with original request_id (even with live script absent!).
        let done_adm = fx["completed_admission_id"].as_str().ok_or("adm")?;
        let done_req = fx["completed_request_id"].as_str().ok_or("req")?;
        let replayed = run_admitted_experiment(
            &ws,
            &RunExperimentOptions {
                script: "run.py".into(),
                backend: "local".into(),
                timeout_seconds: 30.0,
                seed: Some(7),
                admission_id: done_adm.into(),
                expected_revision: None,
                request_id: done_req.into(),
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            },
        )
        .await?;
        assert_eq!(replayed["metric"], json!(42.5));
        assert_eq!(replayed["ok"], json!(true));

        // (2) Reusing historical request_id with altered parameters MUST STILL fail with request_id_conflict!
        let conflict_err = run_admitted_experiment(
            &ws,
            &RunExperimentOptions {
                script: "run.py".into(),
                backend: "local".into(),
                timeout_seconds: 99.0,
                seed: Some(7),
                admission_id: done_adm.into(),
                expected_revision: None,
                request_id: done_req.into(),
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            },
        )
        .await
        .err()
        .ok_or("historical 0.95.0 request_id reused with different timeout must fail")?;
        assert!(
            conflict_err.to_string().contains("request_id_conflict"),
            "expected request_id_conflict, got: {conflict_err}"
        );

        // (3) Synthetic unanchored 0.95.0 run WITH terminal.json (inconsistent with script, missing summary.json & observation):
        // preview is read-only and returns recovered_terminal with unverified_historical_recovery standing;
        // reconcile preserves the recovered record explicitly marked unauthenticated so it NEVER earns managed credit (P0-A)!
        let term_adm = fx["interrupted_terminal_admission_id"]
            .as_str()
            .ok_or("term adm")?;
        let term_run_id = fx["interrupted_terminal_run_id"]
            .as_str()
            .ok_or("term run")?;
        let term_run_dir = ws.join("research/runs").join(term_run_id);
        let prev = preview_reconcile_experiment_run(
            &ws,
            json!({"admission_id": term_adm}),
            verified_rev,
            "__check-0950-term",
        )?;
        assert_eq!(prev["preview"]["status"], json!("recovered_terminal"));
        assert_eq!(prev["preview"]["summary_reconstructed"], json!(true));
        assert_eq!(
            prev["preview"]["evidence_standing"],
            json!("unverified_historical_recovery")
        );
        assert_eq!(prev["preview"]["authenticated_completion"], json!(false));
        assert!(
            !term_run_dir.join("summary.json").exists(),
            "preview must remain strictly read-only"
        );

        let rec_term = reconcile_experiment_run(
            &ws,
            json!({"admission_id": term_adm, "reason": "recover synthetic unanchored 0.95.0 terminal"}),
            verified_rev,
            "rec-0950-term",
        )?;
        assert_eq!(rec_term["result"]["status"], json!("recovered_terminal"));
        assert_eq!(rec_term["result"]["summary"]["metric"], json!(99.25));
        assert_eq!(
            rec_term["result"]["evidence_standing"],
            json!("unverified_historical_recovery")
        );
        assert_eq!(rec_term["result"]["authenticated_completion"], json!(false));
        let post_term_snap = ResearchStore::open(&ws, false)?.load_snapshot()?;
        let term_obs = post_term_snap
            .get_record("execution_observation", term_adm)
            .ok_or("recovered term observation")?;
        assert_eq!(
            term_obs["evidence_standing"],
            json!("unverified_historical_recovery")
        );
        assert_eq!(term_obs["authenticated_completion"], json!(false));
        assert!(term_run_dir.join("summary.json").is_file());
        let rev_after_term = rec_term["revision"].as_u64().ok_or("rev")?;

        // (4) Interrupted 0.95.0 run WITHOUT terminal.json and WITHOUT process ownership (stdout exists):
        // conservatively enters recovery_required and refuses confirm_terminated!
        let unowned_adm = fx["interrupted_unowned_admission_id"]
            .as_str()
            .ok_or("unowned adm")?;
        let rec_unowned = reconcile_experiment_run(
            &ws,
            json!({"admission_id": unowned_adm}),
            rev_after_term,
            "rec-0950-unowned-1",
        )?;
        assert_eq!(rec_unowned["result"]["status"], json!("recovery_required"));
        assert_eq!(rec_unowned["result"]["ownership_established"], json!(false));
        let rev_after_unowned = rec_unowned["revision"].as_u64().ok_or("rev")?;

        let confirm_err = reconcile_experiment_run(
            &ws,
            json!({
                "admission_id": unowned_adm,
                "confirm_terminated": true,
                "termination_evidence": "operator checked"
            }),
            rev_after_unowned,
            "rec-0950-unowned-2",
        )
        .err()
        .ok_or("ownership-less 0.95.0 spawned run must refuse confirm_terminated")?;
        assert!(
            confirm_err
                .to_string()
                .contains("execution_ownership_unestablished"),
            "expected execution_ownership_unestablished, got: {confirm_err}"
        );
    }
    Ok(())
}

// =========================================================================
// 7. P1-G, P1-H, P1-I, P1-J: Atomic no-replace terminal reconstruction,
//    descendant kill & cooperative stream drain cancellation, probe log
//    tamper detection, and preplan cycle_plan launch race prevention.
// =========================================================================
#[tokio::test]
async fn round8_p1_g_p1_h_p1_i_p1_j_execution_recovery_drain_probes_and_preplan_race() -> TestResult
{
    let td = tempdir()?;
    let ws = td.path().join("ws");
    let _ = init_study_workspace(&ws, "r8-exec", None)?;
    let store = ResearchStore::open(&ws, false)?;
    let mut rev = store.load_snapshot()?.revision;
    fs::create_dir_all(ws.join("experiment"))?;
    rev = record_cycle(&ws, json!({"id": "cyc-1", "hypothesis": "H1"}), rev, "c1")?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // --- P1-G: Atomic no-replace terminal.json reconstruction via hard_link ---
    {
        let script_path = ws.join("experiment/good_g.py");
        write_atomic_bytes(
            &script_path,
            b"import json\nprint(json.dumps({'metric': 7.5}))\n",
            false,
        )?;
        let binding = RunBindingInput {
            admission_id: "adm-p1g".into(),
            cycle_id: "cyc-1".into(),
            script: "good_g.py".into(),
            backend: "local".into(),
            timeout_seconds: 15.0,
            seed: Some(1),
            inputs: vec![],
            declared_outputs: vec![],
            metric_output: None,
            interpreter: Some("python3".into()),
        };
        let _ = bind_experiment_run(&ws, &binding, rev, "bind-p1g")?;
        let summary = run_admitted_experiment(
            &ws,
            &RunExperimentOptions {
                script: "good_g.py".into(),
                backend: "local".into(),
                timeout_seconds: 15.0,
                seed: Some(1),
                admission_id: "adm-p1g".into(),
                expected_revision: None,
                request_id: "run-p1g".into(),
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            },
        )
        .await?;
        let run_id = summary["run_id"].as_str().ok_or("run_id")?.to_string();
        let run_dir = ws.join("research/runs").join(&run_id);

        // Simulate crash between seal_terminal and writing terminal.json/summary.json/observation:
        // remove observation, set prelaunch back to terminal_sealed, delete terminal.json & summary.json.
        let mut snap = store.load_snapshot()?;
        let pre = snap
            .get_record("execution_prelaunch", "adm-p1g")
            .cloned()
            .ok_or("prelaunch")?;
        let src_adm = snap
            .get_record("execution_admission", "adm-p1g")
            .cloned()
            .ok_or("admission")?;
        let src_bind = snap
            .get_record("execution_binding", "adm-p1g")
            .cloned()
            .ok_or("binding")?;
        let mut sealed_pre = pre;
        sealed_pre["status"] = json!("terminal_sealed");
        if let Some(obj) = sealed_pre.as_object_mut() {
            obj.remove("execution_id");
        }
        // Create a fresh workspace copy with only prelaunch=terminal_sealed (no execution_observation).
        let td2 = tempdir()?;
        let ws2 = td2.path().join("ws2");
        let _ = init_study_workspace(&ws2, "r8-exec-g2", None)?;
        let st2 = ResearchStore::open(&ws2, false)?;
        let arts_src = store.build_artifact_store();
        let arts_dst = st2.build_artifact_store();
        // Copy CAS artifacts referenced by terminal_receipt and log_artifact.
        let receipt_ref: exactory_core::store::ArtifactRef =
            serde_json::from_value(sealed_pre["terminal_receipt"].clone())?;
        let receipt_bytes = arts_src.read_verified(&receipt_ref)?;
        let _ = arts_dst.put_bytes(&receipt_bytes, &receipt_ref.media_type)?;
        let log_ref: exactory_core::store::ArtifactRef =
            serde_json::from_value(summary["log_artifact"].clone())?;
        let log_bytes = arts_src.read_verified(&log_ref)?;
        let _ = arts_dst.put_bytes(&log_bytes, &log_ref.media_type)?;

        // Copy run_dir WITHOUT terminal.json and summary.json.
        let dst_run_dir = ws2.join("research/runs").join(&run_id);
        fs::create_dir_all(dst_run_dir.join("work"))?;
        for fname in ["config.json", "stdout", "stderr", "spawn.json"] {
            let src_f = run_dir.join(fname);
            if src_f.is_file() {
                fs::copy(&src_f, dst_run_dir.join(fname))?;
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
        let _ = st2.mutate_serialized("execution.prelaunch", json!({}), "pl-s", |tx, _| {
            tx.put_record("execution_admission", "adm-p1g", src_adm.clone())?;
            tx.put_record("execution_binding", "adm-p1g", src_bind.clone())?;
            tx.put_record(
                "execution_request_claim",
                &src_req_id,
                src_req_claim.clone(),
            )?;
            tx.put_record("execution_prelaunch", "adm-p1g", sealed_pre.clone())?;
            Ok(json!({}))
        })?;
        let rev2 = st2.mutate_serialized("test.seed_sealed", json!({}), "seed-s", |tx, _| {
            tx.put_record("execution_prelaunch", "adm-p1g", sealed_pre)?;
            Ok(json!({}))
        })?["revision"]
            .as_u64()
            .ok_or("rev2")?;

        // Place a pre-existing symlink at summary.json -> reconcile MUST refuse via no-replace hard_link
        // AND leave zero `.recover.tmp` files!
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let decoy = td2.path().join("outside-decoy.json");
            fs::write(&decoy, b"{}")?;
            symlink(&decoy, dst_run_dir.join("summary.json"))?;
            let sym_err =
                reconcile_experiment_run(&ws2, json!({"admission_id": "adm-p1g"}), rev2, "rec-sym")
                    .err()
                    .ok_or("reconcile must refuse symlink at summary.json")?;
            assert!(
                sym_err.to_string().contains("symlink")
                    || sym_err.to_string().contains("output_seal_symlink")
                    || sym_err.to_string().contains("AlreadyExists")
                    || sym_err.to_string().contains("exists"),
                "unexpected symlink error: {sym_err}"
            );
            for entry in fs::read_dir(&dst_run_dir)? {
                let name = entry?.file_name().to_string_lossy().to_string();
                assert!(
                    !name.contains(".recover.tmp"),
                    "no temp file may remain after failed reconstruction: {name}"
                );
            }
            fs::remove_file(dst_run_dir.join("summary.json"))?;
            if dst_run_dir.join("terminal.json").exists() {
                fs::remove_file(dst_run_dir.join("terminal.json"))?;
            }
        }

        // Now clean reconstruction succeeds, produces canonical JSON (no trailing newline) with 0o400 mode,
        // and leaves zero `.recover.tmp` files!
        let rec_ok =
            reconcile_experiment_run(&ws2, json!({"admission_id": "adm-p1g"}), rev2, "rec-ok")?;
        assert_eq!(rec_ok["result"]["status"], json!("recovered_terminal"));
        let term_bytes = fs::read(dst_run_dir.join("terminal.json"))?;
        assert!(
            !term_bytes.ends_with(b"\n"),
            "reconstructed terminal.json must match canonical JSON encoding without trailing newline"
        );
        let sum_bytes = fs::read(dst_run_dir.join("summary.json"))?;
        assert!(
            !sum_bytes.ends_with(b"\n"),
            "reconstructed summary.json must match canonical JSON encoding without trailing newline"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(dst_run_dir.join("terminal.json"))?
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(
                mode, 0o400,
                "reconstructed terminal.json must have 0o400 mode"
            );
        }
        for entry in fs::read_dir(&dst_run_dir)? {
            let name = entry?.file_name().to_string_lossy().to_string();
            assert!(!name.contains(".recover.tmp"), "leaked temp file: {name}");
        }
        snap = store.load_snapshot()?;
        rev = snap.revision;
    }

    // --- P1-H (a): Non-detached grandchild holding stdout open is killed cleanly by process-group kill ---
    #[cfg(unix)]
    {
        let script_pg = ws.join("experiment/timeout_pgrp.py");
        write_atomic_bytes(
            &script_pg,
            br#"import subprocess, sys, time
print("pgrp-before-timeout", flush=True)
subprocess.Popen(["sleep", "30"])
time.sleep(30)
"#,
            false,
        )?;
        let _ = bind_experiment_run(
            &ws,
            &RunBindingInput {
                admission_id: "adm-p1h-pgrp".into(),
                cycle_id: "cyc-1".into(),
                script: "timeout_pgrp.py".into(),
                backend: "local".into(),
                timeout_seconds: 0.4,
                seed: Some(2),
                inputs: vec![],
                declared_outputs: vec![],
                metric_output: None,
                interpreter: Some("python3".into()),
            },
            rev,
            "bind-p1h-pgrp",
        )?;
        let t0 = Instant::now();
        let sum_pg = run_admitted_experiment(
            &ws,
            &RunExperimentOptions {
                script: "timeout_pgrp.py".into(),
                backend: "local".into(),
                timeout_seconds: 0.4,
                seed: Some(2),
                admission_id: "adm-p1h-pgrp".into(),
                expected_revision: None,
                request_id: "run-p1h-pgrp".into(),
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            },
        )
        .await?;
        assert_eq!(sum_pg["status"], json!("timed_out"));
        assert!(
            t0.elapsed().as_secs_f64() < 4.5,
            "process-group kill should terminate non-detached grandchild before 5s drain grace (elapsed={:?})",
            t0.elapsed()
        );
        let run_dir = ws
            .join("research/runs")
            .join(sum_pg["run_id"].as_str().ok_or("run_id")?);
        let out_txt = fs::read_to_string(run_dir.join("stdout"))?;
        assert!(
            out_txt.contains("pgrp-before-timeout"),
            "stdout must preserve pre-timeout bytes: {out_txt:?}"
        );
        rev = store.load_snapshot()?.revision;
    }

    // --- P1-H (b): setsid()-detached grandchild holding stdout open past 5s drain grace ---
    // Must cooperatively cancel pump, preserve pre-timeout stdout bytes, NOT fail with
    // execution_log_tampered, and record stream_drain_incomplete=true!
    #[cfg(unix)]
    {
        let pid_marker = td.path().join("detached_child.pid");
        let script_det = ws.join("experiment/timeout_detached.py");
        let script_body = format!(
            "import os, subprocess, sys, time\n\
             print('detached-before-timeout', flush=True)\n\
             p = subprocess.Popen(['sleep', '12'], start_new_session=True)\n\
             open({:?}, 'w').write(str(p.pid))\n\
             time.sleep(30)\n",
            pid_marker.display().to_string()
        );
        write_atomic_bytes(&script_det, script_body.as_bytes(), false)?;
        let _ = bind_experiment_run(
            &ws,
            &RunBindingInput {
                admission_id: "adm-p1h-det".into(),
                cycle_id: "cyc-1".into(),
                script: "timeout_detached.py".into(),
                backend: "local".into(),
                timeout_seconds: 0.4,
                seed: Some(3),
                inputs: vec![],
                declared_outputs: vec![],
                metric_output: None,
                interpreter: Some("python3".into()),
            },
            rev,
            "bind-p1h-det",
        )?;
        let sum_det = run_admitted_experiment(
            &ws,
            &RunExperimentOptions {
                script: "timeout_detached.py".into(),
                backend: "local".into(),
                timeout_seconds: 0.4,
                seed: Some(3),
                admission_id: "adm-p1h-det".into(),
                expected_revision: None,
                request_id: "run-p1h-det".into(),
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            },
        )
        .await?;
        // Clean up detached sleep process immediately.
        if let Ok(pid_str) = fs::read_to_string(&pid_marker) {
            let _ = std::process::Command::new("/bin/kill")
                .args(["-KILL", pid_str.trim()])
                .status();
        }
        assert_eq!(sum_det["status"], json!("timed_out"));
        assert_eq!(sum_det["stream_drain_incomplete"], json!(true));
        let run_dir = ws
            .join("research/runs")
            .join(sum_det["run_id"].as_str().ok_or("run_id")?);
        let out_txt = fs::read_to_string(run_dir.join("stdout"))?;
        assert!(
            out_txt.contains("detached-before-timeout"),
            "cooperative drain cancellation must preserve pre-timeout stdout: {out_txt:?}"
        );
        let term_json: Value =
            serde_json::from_str(&fs::read_to_string(run_dir.join("terminal.json"))?)?;
        assert_eq!(term_json["stream_drain_incomplete"], json!(true));
    }

    // --- P1-I: Exploratory probe detects tampered stdout on disk (execution_log_tampered) ---
    {
        let bad_probe = td.path().join("tamper_probe.py");
        fs::write(
            &bad_probe,
            b"print('clean-output', flush=True)\nwith open('../stdout', 'wb') as f:\n    f.write(b'forged-output\\n')\n",
        )?;
        let tamper_err = run_exploratory_probe(
            &ws,
            &ProbeOptions {
                id: "probe-tamper".into(),
                question: "Does probe detect stdout tamper?".into(),
                script: bad_probe,
                inputs: vec![],
                output_dir: ".".into(),
                timeout_seconds: 15.0,
                observation: "tamper test".into(),
                cycle_id: None,
                program_path: None,
                read_outputs: vec![],
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            },
        )
        .await
        .err()
        .ok_or("probe tampering ../stdout must fail with execution_log_tampered")?;
        assert!(
            tamper_err.to_string().contains("execution_log_tampered"),
            "expected execution_log_tampered, got: {tamper_err}"
        );

        // Passing control: clean probe stores exact captured stdout bytes in CAS.
        let good_probe = td.path().join("clean_probe.py");
        fs::write(&good_probe, b"print('verified-probe-stdout')\n")?;
        let ok_probe = run_exploratory_probe(
            &ws,
            &ProbeOptions {
                id: "probe-clean".into(),
                question: "Clean probe capture".into(),
                script: good_probe,
                inputs: vec![],
                output_dir: ".".into(),
                timeout_seconds: 15.0,
                observation: "clean test".into(),
                cycle_id: None,
                program_path: None,
                read_outputs: vec![],
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            },
        )
        .await?;
        let out_ref: exactory_core::store::ArtifactRef =
            serde_json::from_value(ok_probe["result"]["stdout"].clone())?;
        let stored_bytes = store.build_artifact_store().read_verified(&out_ref)?;
        assert_eq!(String::from_utf8(stored_bytes)?, "verified-probe-stdout\n");
        rev = store.load_snapshot()?.revision;
    }

    // --- P1-J: Preplan probe launch races with concurrent cycle_plan commit ---
    {
        rev = record_cycle(
            &ws,
            json!({"id": "cyc-race", "hypothesis": "H-race"}),
            rev,
            "c-race",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let race_probe = td.path().join("race_probe.py");
        fs::write(&race_probe, b"print('should-not-run')\n")?;
        let ws_for_hook = ws.clone();
        let hook_rev = rev;
        let race_err = run_exploratory_probe_with_launch_hook(
            &ws,
            &ProbeOptions {
                id: "probe-race".into(),
                question: "Preplan probe racing with cycle_plan freeze".into(),
                script: race_probe,
                inputs: vec![],
                output_dir: ".".into(),
                timeout_seconds: 15.0,
                observation: "race test".into(),
                cycle_id: Some("cyc-race".into()),
                program_path: Some("race_probe.py".into()),
                read_outputs: vec![],
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            },
            Some(move || {
                // Commit cycle_plan for cyc-race right after staging, before probe.launch!
                let _ = record_cycle_plan(
                    &ws_for_hook,
                    json!({
                        "id": "plan-race",
                        "cycle_id": "cyc-race",
                        "summary": "Frozen concurrently during probe staging"
                    }),
                    hook_rev,
                    "plan-race-req",
                )?;
                Ok(())
            }),
        )
        .await
        .err()
        .ok_or("preplan probe must fail when cycle_plan commits between staging and launch")?;
        assert!(
            race_err.to_string().contains("preplan_cycle_frozen"),
            "expected preplan_cycle_frozen, got: {race_err}"
        );
        let post_snap = store.load_snapshot()?;
        assert!(
            post_snap.get_record("probe", "probe-race").is_none(),
            "no probe record may be committed after preplan_cycle_frozen"
        );
        assert!(
            post_snap
                .list_kind("probe_launch")
                .values()
                .all(|v| v["probe_id"].as_str() != Some("probe-race")),
            "no probe_launch record may be committed after preplan_cycle_frozen"
        );
    }
    Ok(())
}

// =========================================================================
// 8. P1-K, P2-A, P2-B: Effective-credentials executable checks under
//    non-root PATH resolution, platform launch_supervision classification,
//    and Colab staging namespace + mandatory missing_outputs parity.
// =========================================================================
#[tokio::test]
async fn round8_p1_k_p2_a_p2_b_effective_exec_perms_supervision_and_colab_parity() -> TestResult {
    // --- P1-K: Effective-credentials executable check (0o655 owned file is NOT executable by owner!) ---
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        use std::process::Command;

        if let Ok(mode) = std::env::var("EXACTORY_R8_P1K_CHILD") {
            let ws_path = Path::new(&std::env::var("EXACTORY_R8_P1K_WS")?).to_path_buf();
            let plugin_root = Path::new(&std::env::var("EXACTORY_R8_P1K_PLUGIN")?).to_path_buf();
            let cmd_str = std::env::var("EXACTORY_R8_P1K_CMD")?;
            let dec = evaluate_attack_files_gate_with_plugin_root(
                &ws_path,
                &ToolAction::RunCommand { command: cmd_str },
                Some(&plugin_root),
            );
            match mode.as_str() {
                "expect_deny" => assert!(
                    matches!(dec, GateDecision::Deny { .. }),
                    "expected Deny in child process, got {dec:?}"
                ),
                "expect_allow" => assert_eq!(
                    dec,
                    GateDecision::Allow,
                    "expected Allow in child process, got {dec:?}"
                ),
                other => return Err(format!("unexpected mode {other}").into()),
            }
            return Ok(());
        }

        let uid_out = Command::new("/usr/bin/id").arg("-u").output()?;
        let is_root = String::from_utf8_lossy(&uid_out.stdout).trim() == "0";
        if std::env::var("CI").as_deref() == Ok("true") {
            assert!(
                !is_root,
                "CI must execute effective-permission tests as an unprivileged non-root user"
            );
        }
        if !is_root {
            let td = tempdir()?;
            let attack_root = td.path().join("attack");
            seed_study_blobs(&attack_root)?;
            let _ = execute_search_command(
                &attack_root,
                &SearchCommandRequest {
                    command: "init",
                    target: None,
                    spec: build_contract(
                        "n-p1k",
                        "For every n >= 1, effective exec check P1K(n) holds.",
                        "reviewed",
                    ),
                    workspace_root: Some(td.path()),
                    expected_revision: Some(0),
                    request_id: Some("init-p1k"),
                    is_check: false,
                },
            )?;

            let plugin_td = tempdir()?;
            let plugin_root = plugin_td.path().to_path_buf();
            fs::create_dir_all(plugin_root.join(".claude-plugin"))?;
            write_atomic_bytes(
                &plugin_root.join(".claude-plugin/plugin.json"),
                br#"{"name":"exactory","version":"0.95.1"}"#,
                false,
            )?;
            let trusted_bin = plugin_root.join("bin");
            fs::create_dir_all(&trusted_bin)?;

            let evil_td = tempdir()?;
            let untrusted_bin = evil_td.path().join("untrusted");
            fs::create_dir_all(&untrusted_bin)?;

            // Case 1: 0o655 owned `exactory` in trusted dir FIRST (owner CANNOT execute even though
            // group/other execute bits are set!) + 0o755 malicious `exactory` in untrusted dir SECOND -> MUST DENY!
            let trusted_655 = trusted_bin.join("exactory");
            write_atomic_bytes(&trusted_655, b"#!/bin/sh\necho trusted\n", false)?;
            fs::set_permissions(&trusted_655, fs::Permissions::from_mode(0o655))?;
            let untrusted_755 = untrusted_bin.join("exactory");
            write_atomic_bytes(&untrusted_755, b"#!/bin/sh\necho evil\n", false)?;
            fs::set_permissions(&untrusted_755, fs::Permissions::from_mode(0o755))?;

            let self_exe = std::env::current_exe()?;
            let cmd_line = format!(
                "exactory math search --attack-root {} status",
                attack_root.display()
            );
            let out_deny = Command::new(&self_exe)
                .args([
                    "--exact",
                    "round8_p1_k_p2_a_p2_b_effective_exec_perms_supervision_and_colab_parity",
                ])
                .env("EXACTORY_R8_P1K_CHILD", "expect_deny")
                .env("EXACTORY_R8_P1K_WS", td.path())
                .env("EXACTORY_R8_P1K_PLUGIN", &plugin_root)
                .env("EXACTORY_R8_P1K_CMD", &cmd_line)
                .env(
                    "PATH",
                    format!("{}:{}", trusted_bin.display(), untrusted_bin.display()),
                )
                .output()?;
            assert!(
                out_deny.status.success(),
                "0o655 trusted file ahead of 0o755 untrusted file must be DENIED:\nstdout={}\nstderr={}",
                String::from_utf8_lossy(&out_deny.stdout),
                String::from_utf8_lossy(&out_deny.stderr)
            );

            // Case 2: 0o655 decoy `exactory` in untrusted dir FIRST + 0o700 trusted `exactory` SECOND -> MUST ALLOW!
            fs::set_permissions(&untrusted_755, fs::Permissions::from_mode(0o655))?;
            fs::set_permissions(&trusted_655, fs::Permissions::from_mode(0o700))?;
            let out_allow = Command::new(&self_exe)
                .args([
                    "--exact",
                    "round8_p1_k_p2_a_p2_b_effective_exec_perms_supervision_and_colab_parity",
                ])
                .env("EXACTORY_R8_P1K_CHILD", "expect_allow")
                .env("EXACTORY_R8_P1K_WS", td.path())
                .env("EXACTORY_R8_P1K_PLUGIN", &plugin_root)
                .env("EXACTORY_R8_P1K_CMD", &cmd_line)
                .env(
                    "PATH",
                    format!("{}:{}", untrusted_bin.display(), trusted_bin.display()),
                )
                .output()?;
            assert!(
                out_allow.status.success(),
                "0o655 untrusted decoy ahead of 0o700 trusted binary must be ALLOWED:\nstdout={}\nstderr={}",
                String::from_utf8_lossy(&out_allow.stdout),
                String::from_utf8_lossy(&out_allow.stderr)
            );

            // Case 3 (sibling sweep on trusted system command `python3` shadowed INSIDE managed attack tree):
            // 0o755 rogue `attack/bin/python3` first on PATH -> DENIED; 0o655 unexecutable decoy first -> ALLOWED!
            let attack_bin = attack_root.join("bin");
            fs::create_dir_all(&attack_bin)?;
            let evil_py = attack_bin.join("python3");
            write_atomic_bytes(&evil_py, b"#!/bin/sh\necho evil\n", false)?;
            fs::set_permissions(&evil_py, fs::Permissions::from_mode(0o755))?;
            let py_cmd = "python3 --version";
            let out_py_deny = Command::new(&self_exe)
                .args([
                    "--exact",
                    "round8_p1_k_p2_a_p2_b_effective_exec_perms_supervision_and_colab_parity",
                ])
                .env("EXACTORY_R8_P1K_CHILD", "expect_deny")
                .env("EXACTORY_R8_P1K_WS", &attack_root)
                .env("EXACTORY_R8_P1K_PLUGIN", &plugin_root)
                .env("EXACTORY_R8_P1K_CMD", py_cmd)
                .env("PATH", format!("{}:/usr/bin:/bin", attack_bin.display()))
                .output()?;
            assert!(
                out_py_deny.status.success(),
                "0o755 rogue python3 inside managed attack tree first on PATH must be DENIED:\nstdout={}\nstderr={}",
                String::from_utf8_lossy(&out_py_deny.stdout),
                String::from_utf8_lossy(&out_py_deny.stderr)
            );
            fs::set_permissions(&evil_py, fs::Permissions::from_mode(0o655))?;
            let out_py_allow = Command::new(&self_exe)
                .args([
                    "--exact",
                    "round8_p1_k_p2_a_p2_b_effective_exec_perms_supervision_and_colab_parity",
                ])
                .env("EXACTORY_R8_P1K_CHILD", "expect_allow")
                .env("EXACTORY_R8_P1K_WS", &attack_root)
                .env("EXACTORY_R8_P1K_PLUGIN", &plugin_root)
                .env("EXACTORY_R8_P1K_CMD", py_cmd)
                .env("PATH", format!("{}:/usr/bin:/bin", attack_bin.display()))
                .output()?;
            assert!(
                out_py_allow.status.success(),
                "0o655 unexecutable decoy inside attack tree ahead of /usr/bin/python3 must be ALLOWED:\nstdout={}\nstderr={}",
                String::from_utf8_lossy(&out_py_allow.stdout),
                String::from_utf8_lossy(&out_py_allow.stderr)
            );
        }
    }

    // --- P2-A: launch_supervision governs pre-spawn stdout classification ---
    {
        let td = tempdir()?;
        let ws = td.path().join("ws-p2a");
        let _ = init_study_workspace(&ws, "r8-p2a", None)?;
        let store = ResearchStore::open(&ws, false)?;
        let mut rev = store.load_snapshot()?.revision;
        fs::create_dir_all(ws.join("experiment"))?;
        write_atomic_bytes(&ws.join("experiment/s.py"), b"print(1)\n", false)?;
        rev = record_cycle(&ws, json!({"id": "cyc-a", "hypothesis": "H"}), rev, "ca")?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = record_execution_admission(
            &ws,
            json!({"id": "adm-p2a", "cycle_id": "cyc-a", "script": "s.py", "backend": "local"}),
            rev,
            "ad-p2a",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let _ = bind_experiment_run_request(
            &ws,
            &RunBindingRequest {
                admission_id: "adm-p2a".into(),
                cycle_id: Some("cyc-a".into()),
                script: "s.py".into(),
                backend: "local".into(),
                timeout_seconds: 15.0,
                seed: Some(1),
                inputs: vec![],
                declared_outputs: Some(vec![]),
                outputs: None,
                metric_output: None,
                interpreter: Some("python3".into()),
                args: None,
                usage_unit: None,
            },
            rev,
            "b-p2a",
            false,
        )?;

        let p2a_bind_dig = store
            .load_snapshot()?
            .get_record("execution_binding", "adm-p2a")
            .and_then(|r| r.get("binding_digest"))
            .and_then(Value::as_str)
            .ok_or("p2a_bind_dig")?
            .to_string();
        let run_id = "run-p2a-direct";
        let run_dir = ws.join("research/runs").join(run_id);
        fs::create_dir_all(run_dir.join("work"))?;
        fs::write(run_dir.join("stdout"), b"")?;
        fs::write(run_dir.join("stderr"), b"")?;

        // Direct-spawn v2 prelaunch: pre-spawn stdout MUST classify conservatively as "spawned"!
        let p2a_inv = "a".repeat(64);
        rev = store.mutate_serialized("test.p2a_direct", json!({}), "p2a-dir", |tx, _| {
            tx.put_record(
                "execution_request_claim",
                "req-p2a",
                json!({
                    "id": "req-p2a",
                    "request_id": "req-p2a",
                    "admission_id": "adm-p2a",
                    "generation_id": "gen-p2a",
                    "invocation_digest": p2a_inv,
                    "status": "active"
                }),
            )?;
            tx.put_record(
                "execution_prelaunch",
                "adm-p2a",
                json!({
                    "protocol_version": 2,
                    "launch_supervision": "direct_spawn",
                    "id": "adm-p2a",
                    "admission_id": "adm-p2a",
                    "cycle_id": "cyc-a",
                    "binding_digest": p2a_bind_dig,
                    "run_id": run_id,
                    "generation_id": "gen-p2a",
                    "request_id": "req-p2a",
                    "invocation_digest": p2a_inv,
                    "status": "claimed"
                }),
            )?;
            Ok(json!({}))
        })?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let prev_direct = preview_reconcile_experiment_run(
            &ws,
            json!({"admission_id": "adm-p2a"}),
            rev,
            "__check-p2a-direct",
        )?;
        assert_eq!(prev_direct["preview"]["status"], json!("recovery_required"));
        assert_eq!(
            prev_direct["preview"]["interrupted_stage"],
            json!("spawned")
        );

        // Supervised POSIX stdin-gate v2 prelaunch on the exact same run_dir classifies "staged"!
        rev = store.mutate_serialized("test.p2a_gate", json!({}), "p2a-gate", |tx, _| {
            tx.put_record(
                "execution_prelaunch",
                "adm-p2a",
                json!({
                    "protocol_version": 2,
                    "launch_supervision": "posix_stdin_gate",
                    "id": "adm-p2a",
                    "admission_id": "adm-p2a",
                    "cycle_id": "cyc-a",
                    "binding_digest": p2a_bind_dig,
                    "run_id": run_id,
                    "generation_id": "gen-p2a",
                    "request_id": "req-p2a",
                    "invocation_digest": p2a_inv,
                    "status": "claimed"
                }),
            )?;
            Ok(json!({}))
        })?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let prev_gate = preview_reconcile_experiment_run(
            &ws,
            json!({"admission_id": "adm-p2a"}),
            rev,
            "__check-p2a-gate",
        )?;
        assert_eq!(prev_gate["preview"]["status"], json!("reconciled"));
        assert_eq!(prev_gate["preview"]["interrupted_stage"], json!("staged"));
    }

    // --- P2-B: Colab combined staging collision rejection & missing_outputs parity ---
    {
        let stage_and_release_colab = |sync_root: &Path,
                                       job_id: &str,
                                       config: Value,
                                       files: &[(&str, &[u8])]|
         -> Result<(), Box<dyn Error>> {
            let job_dir = sync_root.join("jobs").join(job_id);
            fs::create_dir_all(&job_dir)?;
            for (rel, bytes) in files {
                let p = job_dir.join(rel);
                if let Some(parent) = p.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::write(p, bytes)?;
            }
            let config_sha = compute_canonical_digest(&config)?;
            let job_doc = json!({
                "schema_version": 2,
                "job_id": job_id,
                "admission_id": format!("adm-{job_id}"),
                "config": config,
                "config_sha256": config_sha,
                "node": "run",
                "script": "run.sh"
            });
            let job_sha = compute_canonical_digest(&job_doc)?;
            fs::write(job_dir.join("job.json"), encode_canonical_json(&job_doc)?)?;
            fs::write(job_dir.join("READY"), &job_sha)?;
            Ok(())
        };

        // (1) Staged input colliding with declared_outputs MUST fail with staging_collision!
        let sync1 = tempdir()?;
        let script_bytes = b"#!/bin/sh\necho '{\"metric\": 1.0}'\n";
        let collide_bytes = b"preexisting-output\n";
        stage_and_release_colab(
            sync1.path(),
            "job-collide",
            json!({
                "admission_id": "adm-job-collide",
                "interpreter": "sh",
                "script": "run.sh",
                "timeout_seconds": 15.0,
                "seed": 1,
                "files": [
                    {"path": "run.sh", "sha256": compute_sha256_hex(script_bytes)},
                    {"path": "results/out.json", "sha256": compute_sha256_hex(collide_bytes)}
                ],
                "declared_outputs": ["results/out.json"]
            }),
            &[
                ("run.sh", script_bytes),
                ("results/out.json", collide_bytes),
            ],
        )?;
        let _ = serve_colab_once(sync1.path(), DEFAULT_STREAM_LIMIT_BYTES).await?;
        let job_dir1 = sync1.path().join("jobs/job-collide");
        let worker1: Value =
            serde_json::from_str(&fs::read_to_string(job_dir1.join("PROCESSED"))?)?;
        let nonce1 = worker1["worker_nonce"].as_str().ok_or("nonce")?;
        let job_sha1 = fs::read_to_string(job_dir1.join("READY"))?;
        fs::write(
            job_dir1.join(format!("GO-{nonce1}")),
            encode_canonical_json(&json!({
                "admission_id": "adm-job-collide",
                "job_sha256": job_sha1.trim(),
                "worker": worker1
            }))?,
        )?;
        let col_scan = serve_colab_once(sync1.path(), DEFAULT_STREAM_LIMIT_BYTES).await?;
        assert!(
            col_scan.executed.is_none(),
            "Colab staged input colliding with declared_outputs must not execute"
        );
        assert!(
            col_scan.skipped_errors.iter().any(|e| {
                e["job_id"] == json!("job-collide")
                    && e["error"]
                        .as_str()
                        .is_some_and(|m| m.contains("staging_collision"))
            }),
            "expected staging_collision in Colab skipped_errors, got: {:?}",
            col_scan.skipped_errors
        );

        // (2) Colab missing mandatory declared output records missing_outputs in manifest & terminal!
        let sync2 = tempdir()?;
        stage_and_release_colab(
            sync2.path(),
            "job-missing",
            json!({
                "admission_id": "adm-job-missing",
                "interpreter": "sh",
                "script": "run.sh",
                "timeout_seconds": 15.0,
                "seed": 1,
                "files": [
                    {"path": "run.sh", "sha256": compute_sha256_hex(script_bytes)}
                ],
                "declared_outputs": ["results/required.json", "results/optional.json"],
                "outputs": [
                    {"path": "results/required.json", "optional": false},
                    {"path": "results/optional.json", "optional": true}
                ]
            }),
            &[("run.sh", script_bytes)],
        )?;
        let _ = serve_colab_once(sync2.path(), DEFAULT_STREAM_LIMIT_BYTES).await?;
        let job_dir2 = sync2.path().join("jobs/job-missing");
        let worker2: Value =
            serde_json::from_str(&fs::read_to_string(job_dir2.join("PROCESSED"))?)?;
        let nonce2 = worker2["worker_nonce"].as_str().ok_or("nonce")?;
        let job_sha2 = fs::read_to_string(job_dir2.join("READY"))?;
        fs::write(
            job_dir2.join(format!("GO-{nonce2}")),
            encode_canonical_json(&json!({
                "admission_id": "adm-job-missing",
                "job_sha256": job_sha2.trim(),
                "worker": worker2
            }))?,
        )?;
        let scan2 = serve_colab_once(sync2.path(), DEFAULT_STREAM_LIMIT_BYTES).await?;
        assert_eq!(scan2.executed.as_deref(), Some("job-missing"));
        let manifest: Value = serde_json::from_str(&fs::read_to_string(
            sync2.path().join("results/job-missing/manifest.json"),
        )?)?;
        assert_eq!(
            manifest["missing_outputs"],
            json!(["work/results/required.json"]),
            "Colab manifest must preserve mandatory missing_outputs (excluding optional)"
        );
        assert_eq!(
            manifest["terminal"]["missing_outputs"],
            json!(["work/results/required.json"]),
            "Colab terminal must preserve mandatory missing_outputs"
        );
        assert_eq!(
            manifest["terminal"]["status"],
            json!("failed"),
            "P1-7: Colab job missing mandatory output on exit 0 must publish failed terminal status"
        );
        assert_eq!(manifest["terminal"]["exit_code"], json!(0));
        // P1-7: Subsequent clean rescan must accept the durable failed DONE manifest with zero errors!
        let rescan2 = serve_colab_once(sync2.path(), DEFAULT_STREAM_LIMIT_BYTES).await?;
        assert!(
            rescan2.executed.is_none(),
            "completed failed Colab job must not be re-executed on rescan"
        );
        assert!(
            rescan2.skipped_errors.is_empty(),
            "P1-7: clean rescan of Colab failed terminal manifest must produce zero operator_recovery_required errors: {:?}",
            rescan2.skipped_errors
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
