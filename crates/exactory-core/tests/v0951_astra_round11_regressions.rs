#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;
use std::path::Path;

use exactory_core::acquisition::{
    FulltextImportOptions, FulltextOrigin, import_fulltext_file_with_options,
};
use exactory_core::draft::{
    DepositOptions, ZenodoEnvironment, deposit_draft, init_draft_workspace,
};
use exactory_core::execution::{
    DEFAULT_STREAM_LIMIT_BYTES, DeclaredOutputSpec, ProbeOptions, RunBindingRequest,
    RunExperimentOptions, RunOutputEntry, bind_experiment_run_request,
    preview_reconcile_experiment_run, reconcile_experiment_run,
    reconcile_experiment_run_with_publish_hook, record_cycle_plan, record_execution_admission,
    run_admitted_experiment, run_exploratory_probe, serve_colab_once,
};
use exactory_core::fs_atomic::compute_sha256_hex;
use exactory_core::lab::init_study_workspace;
use exactory_core::math_search::{
    LEAN_FORMAL_TARGET_FILE_NAME, STEP_VERIFIER_STANDING_PRODUCTION,
    STEP_VERIFIER_STANDING_SIMULATED, SearchCommandRequest, StepVerifyKind, execute_search_command,
    execute_search_command_in_verifier_dir, verify_attack_step_in_verifier_dir,
    verify_attack_step_with_simulated_lake_in_verifier_dir,
};
use exactory_core::problem::{
    assess_problem_post_readiness, init_problem_workspace, record_problem_attempt,
    record_problem_statement,
};
use exactory_core::problem_v7::{
    compute_auxiliary_claim_digest, validate_auxiliary_claims,
    validate_auxiliary_claims_in_verifier_dir,
};
use exactory_core::research::{
    evaluate_research_gate, record_checkpoint, record_cycle, record_cycle_assessment,
    record_local_artifact_with_options,
};
use exactory_core::review::{
    EXCLUDED_SOURCES, create_review_assignment, record_review_run, record_route_probe,
    register_review_route, set_review_budget,
};
use exactory_core::secret::SecretString;
use exactory_core::store::{
    ArtifactRef, ResearchStore, SEALED_PROBE_MARKER_FILE_NAME, compute_canonical_digest,
    encode_canonical_json,
};
use serde_json::{Value, json};
use tempfile::tempdir;
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, ResponseTemplate};

type TestResult = Result<(), Box<dyn Error>>;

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

fn init_problem_with_openai_route(
    ws: &Path,
    statement: &str,
    assumption_ids: Option<&[&str]>,
) -> Result<u64, Box<dyn Error>> {
    let mut rev = init_problem_workspace(
        ws,
        json!({
            "slug": "round11-ws",
            "area": "math.CO",
            "field": "combinatorics",
            "authors": ["author-1"]
        }),
        0,
        "p-init",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let mut stmt_payload = json!({
        "id": "stmt-1",
        "title": "Round 11 target",
        "area": "math.CO",
        "statement": statement,
        "resolution_criteria": "Prove the stated bound for every integer n >= 1 or exhibit a finite counterexample.",
        "neighbours": [],
        "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
    });
    if let Some(aids) = assumption_ids
        && let Some(obj) = stmt_payload.as_object_mut()
    {
        obj.insert("assumption_ids".into(), json!(aids));
    }
    rev = record_problem_statement(ws, stmt_payload, rev, "p-stmt")?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = register_review_route(
        ws,
        json!({
            "id": "route-openai",
            "adapter": "openai_responses_v1",
            "model": "gpt-6.3-astra",
            "endpoint": "https://api.openai.com/v1/responses",
            "configuration": {}
        }),
        rev,
        "p-route",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = set_review_budget(ws, Some(100), "round11", rev, "p-bud")?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = record_route_probe(
        ws,
        json!({
            "id": "probe-openai",
            "route_id": "route-openai",
            "status": "completed",
            "allowed_control": "allow-r11",
            "evidence_control": "evid-r11",
            "observed_text": "allow-r11 evid-r11",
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
    Ok(rev)
}

fn build_contract(
    root_slug: &str,
    statement: &str,
    proof_policy: &str,
    assumption_ids: &[&str],
) -> Value {
    json!({
        "schema_version": 1,
        "original_claim": {
            "statement": statement,
            "quantifiers": ["forall n >= 1"],
            "assumption_ids": assumption_ids,
            "proof_policy": proof_policy,
            "scope": {"kind": "named", "name": "round11_regression"}
        },
        "assumption_ids": assumption_ids,
        "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}],
        "root_obligation": "obligation-000001",
        "root_attack_slug": root_slug,
        "requested_outcome": "proof",
        "proof_policy": proof_policy,
        "required_deliverables": ["proof.tex"],
        "resource_policy": {"max_total_moves": 64, "max_total_runs": 64, "max_workers": 2}
    })
}

fn build_proposal(method: &str, slug: &str, claim: Value) -> Value {
    json!({
        "schema_version": 3,
        "method": method,
        "category": "main",
        "relationship": "main",
        "role": "research",
        "slug": slug,
        "native_parent": null,
        "claim": claim,
        "task": {"kind": "proof"},
        "studies": {
            "problem": exactory_core::fs_atomic::compute_sha256_hex(b"Problem statement and assumptions"),
            "novelty": exactory_core::fs_atomic::compute_sha256_hex(b"Novelty compared with prior results"),
            "strategies": [{"method": method, "digest": exactory_core::fs_atomic::compute_sha256_hex(b"Strategy and proof obligations")}]
        },
        "limits": {"max_moves": 16, "max_runs": 16, "timeout_seconds": 60, "workers": 1},
        "account": {"mode": "new", "historical_usage": "known"}
    })
}

struct AttestedReviewSpec<'a> {
    asg_id: &'a str,
    run_id: &'a str,
    review_role: &'a str,
    target_id: &'a str,
    contract_digest: &'a str,
}

fn record_attested_review(
    attack_root: &Path,
    ws: &Path,
    ws_rev: &mut u64,
    tree_rev: &mut u64,
    spec: &AttestedReviewSpec<'_>,
) -> Result<String, Box<dyn Error>> {
    let pkt = execute_search_command(
        attack_root,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some(spec.target_id),
            spec: json!({}),
            workspace_root: Some(ws),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    let pkt_sha = pkt["checkpoint_sha256"]
        .as_str()
        .or_else(|| pkt["packet_sha256"].as_str())
        .ok_or("missing packet digest")?
        .to_string();
    let objective_id = pkt["objective_id"]
        .as_str()
        .ok_or("missing objective_id")?
        .to_string();
    let reviewer_id = format!("rev-{}", spec.asg_id);

    let mut out_payload = json!({
        "decision": "approve",
        "objective_id": objective_id,
        "contract_digest": spec.contract_digest,
        "target_id": spec.target_id,
        "packet_sha256": pkt_sha,
        "checkpoint_sha256": pkt_sha,
        "blocking_objections": [],
        "findings": {"openness": {"outcome": "supported_open"}}
    });
    if spec.target_id.starts_with("checkpoint-")
        && let Some(ft) = pkt
            .pointer("/packet/result_candidate/formal_target")
            .filter(|v| !v.is_null())
        && let Some(dig) = ft.get("formal_target_digest").and_then(Value::as_str)
    {
        out_payload["formal_correspondence"] = json!({
            "approved": true,
            "formal_target_digest": dig,
            "assumption_ids": ft.get("assumption_ids").cloned().unwrap_or_else(|| json!([]))
        });
    }
    let out_bytes = serde_json::to_vec(&out_payload)?;
    let store = ResearchStore::open(ws, false)?;
    let out_ref = store
        .build_artifact_store()
        .put_bytes(&out_bytes, "application/json")?;
    let mut ctx_obj = json!({
        "objective_id": objective_id,
        "contract_digest": spec.contract_digest,
        "packet_sha256": pkt_sha,
        "native_packet": pkt["packet"]
    });
    if spec.review_role == "result"
        && let Some(map) = ctx_obj.as_object_mut()
    {
        map.insert("checkpoint_sha256".into(), json!(pkt_sha));
    }
    let assignment_role = if spec.review_role == "proposal" {
        "native_math"
    } else {
        spec.review_role
    };
    *ws_rev = create_review_assignment(
        ws,
        json!({
            "id": spec.asg_id,
            "route_id": "route-openai",
            "dossier_id": spec.target_id,
            "role": assignment_role,
            "reviewer_id": reviewer_id,
            "author_id": "author-1",
            "context": ctx_obj
        }),
        *ws_rev,
        &format!("asg-{}", spec.asg_id),
    )?["revision"]
        .as_u64()
        .ok_or("ws_rev")?;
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
        .ok_or("ws_rev")?;

    let rv = execute_search_command(
        attack_root,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: json!({
                "target_id": spec.target_id,
                "kind": spec.review_role,
                "decision": "approve",
                "reviewer": {"id": reviewer_id, "attestation_id": format!("review-assignment:{}", spec.asg_id)},
                "findings": {"openness": {"outcome": "supported_open"}}
            }),
            workspace_root: Some(ws),
            expected_revision: Some(*tree_rev),
            request_id: Some(&format!("rv-{}", spec.asg_id)),
            is_check: false,
        },
    )?;
    *tree_rev = rv["revision"].as_u64().ok_or("tree_rev")?;
    Ok(pkt_sha)
}

fn write_self_consistent_unregistered_lean_step(
    attack_root: &Path,
    slug: &str,
    step_name: &str,
    claim_statement: &str,
) -> Result<(String, String), Box<dyn Error>> {
    let step_dir = attack_root.join(slug).join("deterministic").join(step_name);
    fs::create_dir_all(&step_dir)?;
    let axioms_lean_bytes = b"import Main\n#print axioms Main.r11_forged\n";
    let axioms_out_bytes = b"'Main.r11_forged' depends on axioms: [propext, Quot.sound]\n";
    let log_bytes = axioms_out_bytes.to_vec();
    let prop = if claim_statement.starts_with("∀ ") {
        claim_statement
    } else {
        "∀ n : Nat, n ≥ 1 → n + 0 = n"
    };
    let ob_expr = format!("({prop})");
    let ob_digest = compute_canonical_digest(&json!({
        "outcome": "proof",
        "formal_obligation_expression": ob_expr,
        "premise_propositions": [],
        "premise_targets": [],
    }))?;
    let ft_core = json!({
        "outcome": "proof",
        "module": "Main",
        "declaration": "Main.r11_forged",
        "proposition": prop,
        "premise_propositions": [],
        "premise_targets": [],
        "formal_obligation_expression": ob_expr,
        "formal_obligation_digest": ob_digest,
        "claim_statement": claim_statement,
        "assumption_ids": []
    });
    let ft_digest = compute_canonical_digest(&ft_core)?;
    let corr_standing = if claim_statement == prop {
        "direct_formal_proposition"
    } else {
        "requires_correspondence_review"
    };
    let formal_target = json!({
        "outcome": "proof",
        "module": "Main",
        "declaration": "Main.r11_forged",
        "proposition": prop,
        "premise_propositions": [],
        "premise_targets": [],
        "formal_obligation_expression": ob_expr,
        "formal_obligation_digest": ob_digest,
        "claim_statement": claim_statement,
        "assumption_ids": [],
        "correspondence_standing": corr_standing,
        "formal_target_digest": ft_digest
    });
    let formal_target_bytes = encode_canonical_json(&formal_target)?.into_bytes();
    let formal_target_sha = compute_sha256_hex(&formal_target_bytes);
    fs::write(step_dir.join("inspection.log"), &log_bytes)?;
    fs::write(step_dir.join("axioms-check.lean"), axioms_lean_bytes)?;
    fs::write(step_dir.join("axioms-check.stdout"), axioms_out_bytes)?;
    fs::write(
        step_dir.join(LEAN_FORMAL_TARGET_FILE_NAME),
        &formal_target_bytes,
    )?;
    let log_sha = compute_sha256_hex(&log_bytes);
    let axioms_sha = compute_sha256_hex(axioms_lean_bytes);
    let axioms_out_sha = compute_sha256_hex(axioms_out_bytes);
    let lean_source_digests = json!({
        "axioms-check.lean": axioms_sha,
        "formal-target.json": compute_sha256_hex(&formal_target_bytes)
    });
    let fake_lean_sha = compute_sha256_hex(b"forged lean binary");
    let formal_semantics = json!({
        "schema_version": 1,
        "lean_program_sha256": fake_lean_sha,
        "conclusion_semantic_digest": compute_sha256_hex(b"forged conclusion semantics"),
        "premise_semantic_digests": []
    });
    let receipt_body = json!({
        "schema_version": 1,
        "runner": "exactory-math-verify",
        "execution_id": "forged-exec-no-registry",
        "verifier_standing": STEP_VERIFIER_STANDING_PRODUCTION,
        "slug": slug,
        "step": step_name,
        "kind": "lean",
        "status": "pass",
        "exit_code": 0,
        "log_sha256": log_sha,
        "checker_input": "axioms-check.lean",
        "checker_input_sha256": axioms_sha,
        "command": [["lake", "build"], ["lake", "env", "lean", "axioms-check.lean"]],
        "toolchain": {"kind": "lean_lake", "program": "lake", "lean_program_sha256": fake_lean_sha},
        "axioms_check_sha256": axioms_sha,
        "axioms_output_sha256": axioms_out_sha,
        "checked_declarations": ["Main.r11_forged"],
        "axioms": ["propext", "Quot.sound"],
        "axiom_check_status": "passed_standard",
        "formal_target": formal_target,
        "formal_target_sha256": formal_target_sha,
        "target_check_decl": "exactory_target_check_0000000000000001",
        "target_check_source_sha256": compute_sha256_hex(b"forged target check"),
        "formal_semantics": formal_semantics,
        "lean_source_digests": lean_source_digests
    });
    let receipt_sha = compute_canonical_digest(&receipt_body)?;
    fs::write(
        step_dir.join("verification-receipt.json"),
        serde_json::to_vec(&json!({"receipt": receipt_body, "receipt_sha256": receipt_sha}))?,
    )?;
    let res = json!({
        "step": step_name,
        "kind": "lean",
        "status": "pass",
        "execution_id": "forged-exec-no-registry",
        "verifier_standing": STEP_VERIFIER_STANDING_PRODUCTION,
        "log_sha256": log_sha,
        "exit_code": 0,
        "checker_input_sha256": axioms_sha,
        "axiom_check_status": "passed_standard",
        "axioms_check_sha256": axioms_sha,
        "axioms_output_sha256": axioms_out_sha,
        "checked_declarations": ["Main.r11_forged"],
        "axioms": ["propext", "Quot.sound"],
        "formal_target": formal_target,
        "formal_target_sha256": formal_target_sha,
        "target_check_decl": "exactory_target_check_0000000000000001",
        "target_check_source_sha256": compute_sha256_hex(b"forged target check"),
        "formal_semantics": formal_semantics,
        "lean_source_digests": lean_source_digests,
        "verification_receipt": receipt_body,
        "receipt_sha256": receipt_sha
    });
    let res_bytes = serde_json::to_vec(&res)?;
    fs::write(step_dir.join("result.json"), &res_bytes)?;
    Ok((compute_sha256_hex(&res_bytes), receipt_sha))
}

// =========================================================================
// 1 & 2 (P0-1): Independently constructed synthetic Lean receipts WITHOUT
// verifier registry records, simulated verifiers, and non-Lean certificates
// cannot establish production formal standing.
// =========================================================================
#[tokio::test]
async fn round11_p0_1_synthetic_and_simulated_verifiers_refused_for_production_formal_standing()
-> TestResult {
    let td = tempdir()?;
    let verifier_td = tempdir()?;
    let verifier_dir = verifier_td.path().join("verifier");
    let ws = td.path().join("ws");
    let stmt = "∀ n m : Nat, n ≥ 1 → m ≥ 1 → (n + 0 = n ∧ m + 0 = m)";
    let mut ws_rev = init_problem_with_openai_route(&ws, stmt, None)?;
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

    let contract = build_contract("n-root", stmt, "certificate", &[]);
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
        json!({"session_id": "antigravity:r11-p01", "focus_request_id": "f-r11-p01"}),
        rev,
        "foc",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let prop = run(
        "propose",
        None,
        build_proposal("formal", "n-root", claim_root.clone()),
        rev,
        "prop",
    )?;
    rev = prop["revision"].as_u64().ok_or("rev")?;
    let pid = prop["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    let _ = record_attested_review(
        &attack_root,
        &ws,
        &mut ws_rev,
        &mut rev,
        &AttestedReviewSpec {
            asg_id: "asg-prop",
            run_id: "run-prop",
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

    // (1) Self-consistent synthetic Lean receipt WITHOUT .search/verified-steps/ MUST fail production accept.
    let (forged_sha, forged_rcpt_sha) =
        write_self_consistent_unregistered_lean_step(&attack_root, "n-root", "step-forged", stmt)?;
    let forged_ft = json!({
        "outcome": "proof",
        "module": "Main",
        "declaration": "Main.r11_forged",
        "proposition": stmt,
        "claim_statement": stmt,
        "assumption_ids": []
    });
    let ck_forged = run(
        "checkpoint",
        Some(&nid),
        json!({
            "kind": "proof",
            "standard": "lean-kernel",
            "obligation_id": "obligation-000001",
            "claim": claim_root.clone(),
            "formal_target": forged_ft.clone(),
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [forged_sha]
        }),
        rev,
        "ck-forged",
    )?;
    rev = ck_forged["revision"].as_u64().ok_or("rev")?;
    let ck_forged_id = ck_forged["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();
    let _ = record_attested_review(
        &attack_root,
        &ws,
        &mut ws_rev,
        &mut rev,
        &AttestedReviewSpec {
            asg_id: "asg-forged",
            run_id: "run-forged",
            review_role: "result",
            target_id: &ck_forged_id,
            contract_digest: &cdig,
        },
    )?;
    let err_forged = run(
        "accept",
        Some(&ck_forged_id),
        json!({"outcome": "proof", "classification": "analytical", "standard": "lean-kernel", "dependency_ids": []}),
        rev,
        "acc-forged",
    )
    .err()
    .ok_or("synthetic Lean receipt without verifier registry record must fail")?;
    assert!(
        err_forged
            .to_string()
            .contains("evidence_verifier_record_missing"),
        "expected evidence_verifier_record_missing, got: {err_forged}"
    );

    // (2) Simulated Lake executable stamps simulated_non_production and cannot establish
    //     production lean-kernel acceptance OR formally_checked standing.
    let sim_dir = attack_root
        .join("n-root")
        .join("deterministic")
        .join("step-sim-lake");
    fs::create_dir_all(&sim_dir)?;
    fs::write(
        sim_dir.join("lean-toolchain"),
        b"leanprover/lean4:v4.14.0\n",
    )?;
    fs::write(
        sim_dir.join("axioms-check.lean"),
        b"import Main\n#print axioms Main.r11_sim\n",
    )?;
    let sim_ft = json!({
        "outcome": "proof",
        "module": "Main",
        "declaration": "Main.r11_sim",
        "proposition": stmt,
        "claim_statement": stmt,
        "assumption_ids": []
    });
    fs::write(
        sim_dir.join(LEAN_FORMAL_TARGET_FILE_NAME),
        serde_json::to_vec(&sim_ft)?,
    )?;
    let fake_lake = td.path().join("sim-lake.sh");
    fs::write(
        &fake_lake,
        b"#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 'Lake 5.0'; exit 0; fi\nif [ \"$1\" = \"build\" ]; then echo 'ok'; exit 0; fi\nif [ \"$1\" = \"env\" ]; then\n  case \"$3\" in\n    *exactory_target_check_*.lean) decl=\"$(basename \"$3\" .lean)\"; echo \"'$decl' depends on axioms: [propext, Quot.sound]\"; exit 0 ;;\n    *) echo \"'Main.r11_sim' depends on axioms: [propext, Quot.sound]\"; exit 0 ;;\n  esac\nfi\nexit 1\n",
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&fake_lake, fs::Permissions::from_mode(0o755))?;
    }
    let sim_res = verify_attack_step_with_simulated_lake_in_verifier_dir(
        &attack_root,
        "n-root",
        "step-sim-lake",
        StepVerifyKind::Lean,
        &fake_lake.to_string_lossy(),
        Some(&verifier_dir),
    )
    .await?;
    assert_eq!(sim_res["status"], json!("pass"));
    assert_eq!(
        sim_res["verifier_standing"],
        json!(STEP_VERIFIER_STANDING_SIMULATED)
    );
    let sim_rcpt_sha = sim_res["receipt_sha256"]
        .as_str()
        .ok_or("sim_rcpt")?
        .to_string();
    let sim_res_sha = compute_sha256_hex(&fs::read(sim_dir.join("result.json"))?);
    let ck_sim = run(
        "checkpoint",
        Some(&nid),
        json!({
            "kind": "proof",
            "standard": "lean-kernel",
            "obligation_id": "obligation-000001",
            "claim": claim_root.clone(),
            "formal_target": sim_ft.clone(),
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [sim_res_sha]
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
    let err_sim = run(
        "accept",
        Some(&ck_sim_id),
        json!({"outcome": "proof", "classification": "analytical", "standard": "lean-kernel", "dependency_ids": []}),
        rev,
        "acc-sim",
    )
    .err()
    .ok_or("simulated Lake verifier must be rejected for production lean-kernel accept")?;
    assert!(
        err_sim
            .to_string()
            .contains("evidence_verifier_non_production"),
        "expected evidence_verifier_non_production, got: {err_sim}"
    );

    // (3) Real production certificate verifier passes certificate acceptance + delivery (persisting
    //     production native_step_verification), yet is refused for Lean-only formally_checked!
    let cert_dir = attack_root
        .join("n-root")
        .join("deterministic")
        .join("step-cert-prod");
    fs::create_dir_all(&cert_dir)?;
    fs::write(cert_dir.join("check.sh"), b"#!/bin/sh\necho 'cert ok'\n")?;
    let cert_res = verify_attack_step_in_verifier_dir(
        &attack_root,
        "n-root",
        "step-cert-prod",
        StepVerifyKind::Certificate,
        Some(&verifier_dir),
    )
    .await?;
    assert_eq!(cert_res["status"], json!("pass"));
    assert_eq!(
        cert_res["verifier_standing"],
        json!(STEP_VERIFIER_STANDING_PRODUCTION)
    );
    let cert_res_sha = compute_sha256_hex(&fs::read(cert_dir.join("result.json"))?);
    let ck_cert = run(
        "checkpoint",
        Some(&nid),
        json!({
            "kind": "proof",
            "standard": "certificate",
            "obligation_id": "obligation-000001",
            "claim": claim_root,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [cert_res_sha]
        }),
        rev,
        "ck-cert",
    )?;
    rev = ck_cert["revision"].as_u64().ok_or("rev")?;
    let ck_cert_id = ck_cert["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();
    let _ = record_attested_review(
        &attack_root,
        &ws,
        &mut ws_rev,
        &mut rev,
        &AttestedReviewSpec {
            asg_id: "asg-cert",
            run_id: "run-cert",
            review_role: "result",
            target_id: &ck_cert_id,
            contract_digest: &cdig,
        },
    )?;
    let acc_cert = run(
        "accept",
        Some(&ck_cert_id),
        json!({"outcome": "proof", "classification": "analytical", "standard": "certificate", "dependency_ids": []}),
        rev,
        "acc-cert",
    )?;
    rev = acc_cert["revision"].as_u64().ok_or("rev")?;
    let acc_cert_id = acc_cert["result"]["acceptance_id"]
        .as_str()
        .ok_or("aid")?
        .to_string();
    let _del = run(
        "deliver-attempt",
        None,
        json!({"workspace": ws.to_string_lossy()}),
        rev,
        "del-cert",
    )?;

    // Also seed defense-in-depth store records for unregistered & simulated Lean receipts.
    let store = ResearchStore::open(&ws, false)?;
    let artifacts = store.build_artifact_store();
    let sv_sim_key = compute_canonical_digest(&json!({
        "attack_root": "/tmp/sim-att",
        "objective_id": "obj-sim",
        "receipt_sha256": sim_rcpt_sha
    }))?;
    let forged_na_doc = json!({
        "attack_root": "/tmp/forged-att",
        "objective_id": "obj-forged",
        "acceptances": [{
            "id": "acc-forged-no-sv",
            "status": "accepted",
            "standard": "lean-kernel",
            "outcome": "proof",
            "claim": stmt,
            "formal_target": forged_ft,
            "isolation_assurance_tier": "harness_constructed_http_wire",
            "independence_standing": "cross_family_attested",
            "axiom_check_status": "passed_standard",
            "verified_step_evidence": {
                "schema_version": 1,
                "entries": [{
                    "step": "step-forged",
                    "kind": "lean",
                    "status": "pass",
                    "exit_code": 0,
                    "result_sha256": forged_sha,
                    "receipt_sha256": forged_rcpt_sha,
                    "axiom_check_status": "passed_standard"
                }]
            }
        }]
    });
    let forged_na_dig = compute_canonical_digest(&forged_na_doc)?;
    let forged_cur_key = compute_canonical_digest(&json!({
        "attack_root": "/tmp/forged-att",
        "objective_id": "obj-forged"
    }))?;
    let sim_na_doc = json!({
        "attack_root": "/tmp/sim-att",
        "objective_id": "obj-sim",
        "acceptances": [{
            "id": "acc-sim-sv",
            "status": "accepted",
            "standard": "lean-kernel",
            "outcome": "proof",
            "claim": stmt,
            "formal_target": sim_ft,
            "isolation_assurance_tier": "harness_constructed_http_wire",
            "independence_standing": "cross_family_attested",
            "axiom_check_status": "passed_standard",
            "verified_step_evidence": {
                "schema_version": 1,
                "entries": [{
                    "step": "step-sim-lake",
                    "kind": "lean",
                    "status": "pass",
                    "exit_code": 0,
                    "result_sha256": sim_res_sha,
                    "receipt_sha256": sim_rcpt_sha,
                    "axiom_check_status": "passed_standard"
                }]
            }
        }]
    });
    let sim_na_dig = compute_canonical_digest(&sim_na_doc)?;
    let sim_cur_key = compute_canonical_digest(&json!({
        "attack_root": "/tmp/sim-att",
        "objective_id": "obj-sim"
    }))?;
    let _ = store.mutate_serialized("test.seed_p01", json!({}), "seed-p01", |tx, _| {
        tx.put_record("native_attempt", &forged_na_dig, forged_na_doc.clone())?;
        tx.put_record(
            "native_attempt_current",
            &forged_cur_key,
            json!({
                "attack_root": "/tmp/forged-att",
                "objective_id": "obj-forged",
                "native_attempt_digest": forged_na_dig,
                "summary_policy_version": 2
            }),
        )?;
        tx.put_record(
            "native_step_verification",
            &sv_sim_key,
            json!({
                "schema_version": 1,
                "attack_root": "/tmp/sim-att",
                "objective_id": "obj-sim",
                "execution_id": "sim-exec-1",
                "verifier_standing": STEP_VERIFIER_STANDING_SIMULATED,
                "slug": "n-root",
                "step": "step-sim-lake",
                "kind": "lean",
                "status": "pass",
                "exit_code": 0,
                "result_sha256": sim_res_sha,
                "receipt_sha256": sim_rcpt_sha,
                "axiom_check_status": "passed_standard"
            }),
        )?;
        tx.put_record("native_attempt", &sim_na_dig, sim_na_doc.clone())?;
        tx.put_record(
            "native_attempt_current",
            &sim_cur_key,
            json!({
                "attack_root": "/tmp/sim-att",
                "objective_id": "obj-sim",
                "native_attempt_digest": sim_na_dig,
                "summary_policy_version": 2
            }),
        )?;
        Ok(json!({}))
    })?;

    let snap = store.load_snapshot()?;
    let mk_formal = |target: &str| {
        json!([{
            "id": "aux-formal",
            "statement": stmt,
            "strength_class": "strong_local",
            "weakest_sufficient": {"statement": stmt, "surplus_justification": null},
            "support_ref": {"kind": "result", "id": target},
            "verification_standing": "formally_checked",
            "falsification_audit": null
        }])
    };
    let err_cert_formal = validate_auxiliary_claims_in_verifier_dir(
        &mk_formal(&acc_cert_id),
        &snap,
        &artifacts,
        Some(&verifier_dir),
    )
    .err()
    .ok_or("certificate acceptance must not obtain formally_checked standing")?;
    assert!(
        err_cert_formal
            .to_string()
            .contains("requires standard 'lean-kernel'"),
        "expected lean-kernel refusal for certificate, got: {err_cert_formal}"
    );
    let err_forged_formal = validate_auxiliary_claims_in_verifier_dir(
        &mk_formal("acc-forged-no-sv"),
        &snap,
        &artifacts,
        Some(&verifier_dir),
    )
    .err()
    .ok_or("missing native_step_verification must fail formally_checked")?;
    assert!(
        err_forged_formal
            .to_string()
            .contains("evidence_verifier_record_missing"),
        "expected evidence_verifier_record_missing, got: {err_forged_formal}"
    );
    let err_sim_formal = validate_auxiliary_claims_in_verifier_dir(
        &mk_formal("acc-sim-sv"),
        &snap,
        &artifacts,
        Some(&verifier_dir),
    )
    .err()
    .ok_or("simulated_non_production native_step_verification must fail formally_checked")?;
    assert!(
        err_sim_formal
            .to_string()
            .contains("evidence_verifier_non_production"),
        "expected evidence_verifier_non_production, got: {err_sim_formal}"
    );
    Ok(())
}

// =========================================================================
// 3 (P0-2): Cross-family claim approvals bind normalized assumption_ids
// across reading, computation, and CAS support references (digest & statement).
// =========================================================================
#[test]
fn round11_p0_2_cross_family_claim_approval_binds_assumption_context() -> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws");
    let stmt = "For every integer n >= 1, cross-family lemma L_r11(n) holds.";
    let _ = init_problem_with_openai_route(&ws, stmt, Some(&["A1"]))?;
    let store = ResearchStore::open(&ws, false)?;
    let artifacts = store.build_artifact_store();
    let cas_ref = artifacts.put_bytes(b"cas witness bytes\n", "text/plain")?;

    let _ = store.mutate_serialized("test.seed_p02", json!({}), "seed-p02", |tx, _| {
        tx.put_record(
            "reading",
            "rd-r11",
            json!({"id": "rd-r11", "version_id": "v1", "depth": "fulltext"}),
        )?;
        tx.put_record(
            "execution",
            "comp-r11",
            json!({"id": "comp-r11", "status": "completed"}),
        )?;
        Ok(json!({}))
    })?;
    let mut rev = store.load_snapshot()?.revision;

    let reading_support = json!({
        "kind": "reading",
        "reading_id": "rd-r11",
        "version_id": "v1",
        "locator": "Theorem 2"
    });
    let comp_support = json!({"kind": "computation", "id": "comp-r11"});
    let cas_support = json!({
        "kind": "cas_artifact",
        "sha256": cas_ref.sha256,
        "path": cas_ref.path,
        "size": cas_ref.size,
        "media_type": cas_ref.media_type
    });

    let reading_claim_a1: exactory_core::problem_v7::AuxiliaryClaim =
        serde_json::from_value(json!({
            "id": "aux-rd",
            "statement": stmt,
            "strength_class": "directional_or_witness_local",
            "weakest_sufficient": null,
            "support_ref": reading_support,
            "verification_standing": "cross_family_attested",
            "falsification_audit": null,
            "assumption_ids": ["A1"]
        }))?;
    let dig_rd_a1 = compute_auxiliary_claim_digest(&reading_claim_a1)?;

    // Historical v1 digest (no assumption_ids) for CAS claim.
    let legacy_v1_cas_digest = compute_canonical_digest(&json!({
        "id": "aux-cas",
        "statement": stmt,
        "support_ref": cas_support
    }))?;

    let review_out = json!({
        "decision": "approve",
        "blocking_objections": [],
        "claim_reviews": [
            {
                "claim_id": "aux-rd",
                "claim_digest": dig_rd_a1,
                "assumption_ids": ["A1"],
                "support_ref": reading_support,
                "decision": "approve",
                "blocking_objections": []
            },
            {
                "claim_id": "aux-comp",
                "statement": stmt,
                "assumption_ids": ["A1"],
                "support_ref": comp_support,
                "decision": "approve",
                "blocking_objections": []
            },
            {
                "claim_id": "aux-cas",
                "claim_digest": legacy_v1_cas_digest,
                "support_ref": cas_support,
                "decision": "approve",
                "blocking_objections": []
            }
        ]
    });
    let out_ref = artifacts.put_bytes(&serde_json::to_vec(&review_out)?, "application/json")?;
    rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-xf-p02",
            "route_id": "route-openai",
            "dossier_id": "stmt-1",
            "role": "result",
            "reviewer_id": "rev-openai",
            "author_id": "author-1",
            "context": {"reading_id": "rd-r11"}
        }),
        rev,
        "asg-xf-p02",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let _ = record_review_run(
        &ws,
        json!({
            "id": "run-xf-p02",
            "assignment_id": "asg-xf-p02",
            "status": "completed",
            "output": out_ref,
            "usage": {},
            "context_evidence": build_verified_context_evidence()
        }),
        rev,
        "run-xf-p02",
    )?;
    let snap = store.load_snapshot()?;

    let mk_claim = |id: &str, support: Value, aids: Option<Value>| {
        let mut obj = json!({
            "id": id,
            "statement": stmt,
            "strength_class": "directional_or_witness_local",
            "weakest_sufficient": null,
            "support_ref": support,
            "verification_standing": "cross_family_attested",
            "falsification_audit": null
        });
        if let Some(a) = aids
            && let Some(m) = obj.as_object_mut()
        {
            m.insert("assumption_ids".into(), a);
        }
        json!([obj])
    };

    // Positive controls: exact assumption match succeeds for BOTH digest-bound (reading) and statement-bound (computation).
    validate_auxiliary_claims(
        &mk_claim("aux-rd", reading_support.clone(), Some(json!(["A1"]))),
        &snap,
        &artifacts,
    )?;
    validate_auxiliary_claims(
        &mk_claim("aux-comp", comp_support.clone(), Some(json!(["A1"]))),
        &snap,
        &artifacts,
    )?;
    // Historical v1 digest approves unconditional CAS claim only.
    validate_auxiliary_claims(
        &mk_claim("aux-cas", cas_support.clone(), None),
        &snap,
        &artifacts,
    )?;

    // Negative controls: removing, adding, or substituting assumptions invalidates approval on ALL 3 families!
    for (label, id, support, mutated_aids) in [
        (
            "reading_removed_none",
            "aux-rd",
            reading_support.clone(),
            None,
        ),
        (
            "reading_removed_empty",
            "aux-rd",
            reading_support.clone(),
            Some(json!([])),
        ),
        (
            "reading_added",
            "aux-rd",
            reading_support.clone(),
            Some(json!(["A1", "A2"])),
        ),
        (
            "reading_substituted",
            "aux-rd",
            reading_support,
            Some(json!(["A2"])),
        ),
        ("comp_removed_none", "aux-comp", comp_support.clone(), None),
        (
            "comp_added",
            "aux-comp",
            comp_support.clone(),
            Some(json!(["A1", "A2"])),
        ),
        (
            "comp_substituted",
            "aux-comp",
            comp_support,
            Some(json!(["A2"])),
        ),
        (
            "cas_v1_rejected_when_conditional",
            "aux-cas",
            cas_support,
            Some(json!(["A1"])),
        ),
    ] {
        let err =
            validate_auxiliary_claims(&mk_claim(id, support, mutated_aids), &snap, &artifacts)
                .err()
                .ok_or_else(|| {
                    format!("expected assumption-context mismatch refusal for '{label}'")
                })?;
        assert!(
            err.to_string().contains("cross_family_route_unverified"),
            "{label}: expected cross_family_route_unverified, got: {err}"
        );
    }
    Ok(())
}

// =========================================================================
// 4 (P1-1): Conditional native root proof cannot resolve an unconditional
// parent problem during record_problem_attempt or live readiness.
// =========================================================================
#[test]
fn round11_p1_1_conditional_native_root_cannot_resolve_unconditional_parent() -> TestResult {
    let td = tempdir()?;
    let stmt = "For every integer n >= 1, root property R_r11(n) holds.";

    let deliver_cond_attempt = |ws_path: &Path,
                                att_dir: &Path,
                                init_rev: u64,
                                tag: &str|
     -> Result<(u64, String), Box<dyn Error>> {
        let mut ws_r = init_rev;
        let run_t = |cmd: &str, tgt: Option<&str>, spec: Value, rev: Option<u64>, req: &str| {
            execute_search_command(
                att_dir,
                &SearchCommandRequest {
                    command: cmd,
                    target: tgt,
                    spec,
                    workspace_root: Some(ws_path),
                    expected_revision: rev,
                    request_id: Some(req),
                    is_check: false,
                },
            )
        };
        seed_study_blobs(att_dir)?;
        let cond_contract = build_contract("n-cond", stmt, "reviewed", &["A1"]);
        let init_r = run_t("init", None, cond_contract, None, &format!("i-{tag}"))?;
        let mut trev = init_r["revision"].as_u64().ok_or("trev")?;
        let cdig = init_r["result"]["contract_digest"]
            .as_str()
            .ok_or("cdig")?
            .to_string();
        let root_claim = json!({
            "statement": stmt,
            "quantifiers": ["forall n >= 1"],
            "assumption_ids": ["A1"],
            "proof_policy": "reviewed",
            "scope": {"kind": "named", "name": "round11_regression"}
        });
        let prop_r = run_t(
            "propose",
            None,
            build_proposal("direct", "n-cond", root_claim.clone()),
            Some(trev),
            &format!("p-{tag}"),
        )?;
        trev = prop_r["revision"].as_u64().ok_or("trev")?;
        let pid = prop_r["result"]["proposal_id"]
            .as_str()
            .ok_or("pid")?
            .to_string();
        let _ = record_attested_review(
            att_dir,
            ws_path,
            &mut ws_r,
            &mut trev,
            &AttestedReviewSpec {
                asg_id: &format!("asg-p-{tag}"),
                run_id: &format!("run-p-{tag}"),
                review_role: "proposal",
                target_id: &pid,
                contract_digest: &cdig,
            },
        )?;
        let adm_r = run_t(
            "admit",
            Some(&pid),
            json!({}),
            Some(trev),
            &format!("a-{tag}"),
        )?;
        trev = adm_r["revision"].as_u64().ok_or("trev")?;
        let nid = adm_r["result"]["node_id"]
            .as_str()
            .ok_or("nid")?
            .to_string();
        trev = run_t(
            "begin",
            Some(&nid),
            json!({"move": 1, "author_id": "author-1"}),
            Some(trev),
            &format!("beg-{tag}"),
        )?["revision"]
            .as_u64()
            .ok_or("trev")?;
        let ev_dir = att_dir.join("n-cond/deterministic/step-cond");
        fs::create_dir_all(&ev_dir)?;
        let ev_log = b"reviewed step ok\n";
        fs::write(ev_dir.join("inspection.log"), ev_log)?;
        let ev_bytes = serde_json::to_vec(&json!({
            "step": "step-cond",
            "kind": "certificate",
            "status": "evidence",
            "exit_code": 0,
            "log_sha256": compute_sha256_hex(ev_log)
        }))?;
        fs::write(ev_dir.join("result.json"), &ev_bytes)?;
        let ev_sha = compute_sha256_hex(&ev_bytes);
        let ck_r = run_t(
            "checkpoint",
            Some(&nid),
            json!({
                "kind": "proof",
                "standard": "reviewed",
                "obligation_id": "obligation-000001",
                "claim": root_claim,
                "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
                "evidence_digests": [ev_sha]
            }),
            Some(trev),
            &format!("c-{tag}"),
        )?;
        trev = ck_r["revision"].as_u64().ok_or("trev")?;
        let cid = ck_r["result"]["checkpoint_id"]
            .as_str()
            .ok_or("cid")?
            .to_string();
        let _ = record_attested_review(
            att_dir,
            ws_path,
            &mut ws_r,
            &mut trev,
            &AttestedReviewSpec {
                asg_id: &format!("asg-c-{tag}"),
                run_id: &format!("run-c-{tag}"),
                review_role: "result",
                target_id: &cid,
                contract_digest: &cdig,
            },
        )?;
        trev = run_t(
                "accept",
                Some(&cid),
                json!({"outcome": "proof", "classification": "analytical", "standard": "reviewed", "dependency_ids": []}),
                Some(trev),
                &format!("acc-{tag}"),
            )?["revision"]
                .as_u64()
                .ok_or("trev")?;
        let del = run_t(
            "deliver-attempt",
            None,
            json!({"workspace": ws_path.to_string_lossy()}),
            Some(trev),
            &format!("del-{tag}"),
        )?;
        let dig = del["result"]["native_attempt_digest"]
            .as_str()
            .ok_or("dig")?
            .to_string();
        let cur_rev = ResearchStore::open(ws_path, false)?
            .load_snapshot()?
            .revision;
        Ok((cur_rev, dig))
    };

    // Workspace A: UNCONDITIONAL parent statement (no assumption_ids).
    let ws_uncond = td.path().join("ws-uncond");
    let init_u = init_problem_with_openai_route(&ws_uncond, stmt, None)?;
    let (ws_rev, dig_cond) =
        deliver_cond_attempt(&ws_uncond, &td.path().join("att-cond-u"), init_u, "u")?;

    // Claiming resolved=true on unconditional parent MUST FAIL with problem_attempt_assumption_mismatch!
    let err_res = record_problem_attempt(
        &ws_uncond,
        json!({
            "id": "pa-bad",
            "statement_id": "stmt-1",
            "kind": "solver",
            "solver": {"native_attempt_digest": dig_cond, "applicability": "direct"},
            "outcomes": {"resolved": true, "footholds": [], "unresolved": [], "obstructions": []},
            "proportion": {"extension_reason": null}
        }),
        ws_rev,
        "pa-bad",
    )
    .err()
    .ok_or("conditional native root proof must not resolve unconditional parent")?;
    assert!(
        err_res
            .to_string()
            .contains("problem_attempt_assumption_mismatch"),
        "expected problem_attempt_assumption_mismatch, got: {err_res}"
    );

    // Recording resolved=false succeeds, and live readiness MUST NOT emit problem_attempt_resolved!
    let _ = record_problem_attempt(
        &ws_uncond,
        json!({
            "id": "pa-ok-unres",
            "statement_id": "stmt-1",
            "kind": "solver",
            "solver": {"native_attempt_digest": dig_cond, "applicability": "direct"},
            "outcomes": {"resolved": false, "footholds": [], "unresolved": [{"description": "requires A1"}], "obstructions": []},
            "proportion": {"extension_reason": null}
        }),
        ws_rev,
        "pa-ok-unres",
    )?;
    let readiness_u = assess_problem_post_readiness(&ws_uncond)?;
    let has_resolved_u = readiness_u["obligations"].as_array().is_some_and(|arr| {
        arr.iter()
            .any(|o| o["code"] == json!("problem_attempt_resolved"))
    });
    assert!(
        !has_resolved_u,
        "conditional native proof must not emit problem_attempt_resolved for unconditional parent: {readiness_u}"
    );

    // Positive control: Workspace B declares matching parent assumption_ids: ["A1"] -> DOES resolve!
    let ws_cond = td.path().join("ws-cond");
    let init_c = init_problem_with_openai_route(&ws_cond, stmt, Some(&["A1"]))?;
    let (ws_rev_c, dig_cond_c) =
        deliver_cond_attempt(&ws_cond, &td.path().join("att-cond-c"), init_c, "c")?;
    let _ = record_problem_attempt(
        &ws_cond,
        json!({
            "id": "pa-cond-ok",
            "statement_id": "stmt-1",
            "kind": "solver",
            "solver": {"native_attempt_digest": dig_cond_c, "applicability": "direct"},
            "outcomes": {"resolved": true, "footholds": [], "unresolved": [], "obstructions": []},
            "proportion": {"extension_reason": null}
        }),
        ws_rev_c,
        "pa-cond-ok",
    )?;
    let readiness_c = assess_problem_post_readiness(&ws_cond)?;
    let has_resolved_c = readiness_c["obligations"].as_array().is_some_and(|arr| {
        arr.iter()
            .any(|o| o["code"] == json!("problem_attempt_resolved"))
    });
    assert!(
        has_resolved_c,
        "matching conditional parent must emit problem_attempt_resolved: {readiness_c}"
    );
    Ok(())
}

// =========================================================================
// 5 (P1-2): Bare SHA-256 evidence verifies CAS bytes, size, and regular-file
// confinement at both checkpoint recording and live gate evaluation.
// =========================================================================
#[test]
fn round11_p1_2_bare_sha256_evidence_verifies_cas_bytes_size_and_file_type() -> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws");
    let _ = init_study_workspace(&ws, "r11-p12", None)?;
    let store = ResearchStore::open(&ws, false)?;
    let artifacts = store.build_artifact_store();
    let orig_bytes = b"authentic-cas-payload\n";
    let aref = artifacts.put_bytes(orig_bytes, "text/plain")?;
    let obj_path = ws.join(&aref.path);

    let mut rev = store.load_snapshot()?.revision;
    rev = record_cycle(&ws, json!({"id": "cyc-1", "hypothesis": "H1"}), rev, "c1")?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = record_cycle_assessment(
        &ws,
        json!({
            "id": "asmt-sha",
            "cycle_id": "cyc-1",
            "disposition": "supported",
            "result": {
                "statement": "Verified by bare CAS SHA-256.",
                "evidence": [{"sha256": aref.sha256, "size": aref.size}]
            }
        }),
        rev,
        "a1",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = record_checkpoint(
        &ws,
        json!({"id": "cp-ok", "cycle_id": "cyc-1", "status": "valid", "assessment_id": "asmt-sha"}),
        rev,
        "cp-ok",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    assert_eq!(
        evaluate_research_gate(&ws, "verification")?["ready"],
        json!(true)
    );

    // (a) Corrupted bytes (same length, flipped byte): gate drops to false AND new checkpoint refuses!
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&obj_path, fs::Permissions::from_mode(0o644))?;
    }
    fs::write(&obj_path, b"Xuthentic-cas-payload\n")?;
    assert_eq!(
        evaluate_research_gate(&ws, "verification")?["ready"],
        json!(false)
    );
    assert!(
        record_checkpoint(
            &ws,
            json!({"id": "cp-corrupt", "cycle_id": "cyc-1", "status": "valid", "assessment_id": "asmt-sha"}),
            rev,
            "cp-corrupt",
        )
        .err()
        .is_some_and(|e| e.to_string().contains("checkpoint_assessment_not_positive"))
    );

    // (b) Wrong-size object: gate and checkpoint both refuse!
    fs::write(&obj_path, b"short\n")?;
    assert_eq!(
        evaluate_research_gate(&ws, "verification")?["ready"],
        json!(false)
    );
    assert!(
        record_checkpoint(
            &ws,
            json!({"id": "cp-short", "cycle_id": "cyc-1", "status": "valid", "assessment_id": "asmt-sha"}),
            rev,
            "cp-short",
        )
        .err()
        .is_some_and(|e| e.to_string().contains("checkpoint_assessment_not_positive"))
    );

    // (c) Symlink pointing to valid bytes: gate and checkpoint both refuse!
    #[cfg(unix)]
    {
        let real_copy = td.path().join("real-copy.txt");
        fs::write(&real_copy, orig_bytes)?;
        fs::remove_file(&obj_path)?;
        std::os::unix::fs::symlink(&real_copy, &obj_path)?;
        assert_eq!(
            evaluate_research_gate(&ws, "verification")?["ready"],
            json!(false)
        );
        assert!(
            record_checkpoint(
                &ws,
                json!({"id": "cp-sym", "cycle_id": "cyc-1", "status": "valid", "assessment_id": "asmt-sha"}),
                rev,
                "cp-sym",
            )
            .err()
            .is_some_and(|e| e.to_string().contains("checkpoint_assessment_not_positive"))
        );
    }
    Ok(())
}

// =========================================================================
// 6 & 7 (P1-3 & P1-4): Structured result evidence binds strictly to the cited
// execution's actual outputs & locators; passed validity checks require
// verified planned validation outputs and boolean validity_checks=true grants
// zero readiness credit.
// =========================================================================
#[tokio::test]
async fn round11_p1_3_p1_4_execution_output_binding_and_validity_check_evidence() -> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws");
    let _ = init_study_workspace(&ws, "r11-p13-p14", None)?;
    fs::create_dir_all(ws.join("experiment/code"))?;
    let script_a = ws.join("experiment/code/run_a.py");
    fs::write(
        &script_a,
        "import json\nopen('val.json','w').write(json.dumps({'ok': True, 'score': 0.91}))\nopen('res.json','w').write(json.dumps({'score': 0.91}))\nprint(json.dumps({'metric': 0.91}))\n",
    )?;
    let script_b = ws.join("experiment/code/run_b.py");
    fs::write(
        &script_b,
        "import json\nopen('other.json','w').write(json.dumps({'ok': True, 'score': 0.50}))\nprint(json.dumps({'metric': 0.50}))\n",
    )?;

    let store = ResearchStore::open(&ws, false)?;
    let mut rev = store.load_snapshot()?.revision;
    rev = record_cycle(
        &ws,
        json!({
            "id": "cyc-1",
            "hypothesis": "H1",
            "evidence_requirements": [
                {"id": "req-val", "kind": "validation"},
                {"id": "req-res", "kind": "result"}
            ]
        }),
        rev,
        "c1",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let plan = record_cycle_plan(
        &ws,
        json!({
            "id": "plan-1",
            "cycle_id": "cyc-1",
            "admissions": ["adm-a", "adm-b"],
            "evidence_requirements": [
                {"id": "req-val", "kind": "validation"},
                {"id": "req-res", "kind": "result"}
            ]
        }),
        rev,
        "p1",
    )?;
    rev = plan["revision"].as_u64().ok_or("rev")?;
    let plan_dig = compute_canonical_digest(&plan["result"])?;

    let run_one = |adm_id: &str,
                   script_rel: &str,
                   script_abs: &Path,
                   outputs: Vec<DeclaredOutputSpec>,
                   rev_cur: u64| {
        let ws_clone = ws.clone();
        let plan_dig_clone = plan_dig.clone();
        let adm_owned = adm_id.to_string();
        let script_rel_owned = script_rel.to_string();
        let script_abs_owned = script_abs.to_path_buf();
        async move {
            let sha = compute_sha256_hex(&fs::read(&script_abs_owned)?);
            let mut r = record_execution_admission(
                &ws_clone,
                json!({
                    "id": adm_owned,
                    "cycle_id": "cyc-1",
                    "plan_id": "plan-1",
                    "plan_digest": plan_dig_clone,
                    "command": {
                        "argv": ["python3", script_abs_owned.to_string_lossy()],
                        "program": {"path": script_rel_owned, "sha256": sha},
                        "inputs": [],
                        "versions": {"python": "3"},
                        "seed": 7,
                        "seed_reason": "deterministic"
                    },
                    "reserved_units": 1
                }),
                rev_cur,
                &format!("adm-{adm_owned}"),
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
            r = bind_experiment_run_request(
                &ws_clone,
                &RunBindingRequest {
                    admission_id: adm_owned.clone(),
                    cycle_id: Some("cyc-1".into()),
                    script: script_rel_owned.clone(),
                    backend: "local".into(),
                    timeout_seconds: 30.0,
                    seed: Some(7),
                    inputs: Vec::new(),
                    declared_outputs: None,
                    outputs: Some(outputs.into_iter().map(RunOutputEntry::Spec).collect()),
                    metric_output: None,
                    interpreter: None,
                    args: None,
                    usage_unit: None,
                },
                r,
                &format!("bind-{adm_owned}"),
                false,
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
            let _ = run_admitted_experiment(
                &ws_clone,
                &RunExperimentOptions {
                    admission_id: adm_owned.clone(),
                    script: script_rel_owned,
                    backend: "local".into(),
                    timeout_seconds: 30.0,
                    seed: Some(7),
                    stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
                    expected_revision: Some(r),
                    request_id: format!("run-{adm_owned}"),
                },
            )
            .await?;
            let snap = ResearchStore::open(&ws_clone, false)?.load_snapshot()?;
            let obs = snap
                .get_record("execution_observation", &adm_owned)
                .ok_or("obs")?;
            let exec_id = obs["execution_id"].as_str().ok_or("exec_id")?.to_string();
            let exec_rec = snap
                .get_record("execution", &exec_id)
                .ok_or("exec")?
                .clone();
            Ok::<(u64, String, Value), Box<dyn Error>>((snap.revision, exec_id, exec_rec))
        }
    };

    let (r_after_a, exec_a_id, exec_a_rec) = run_one(
        "adm-a",
        "code/run_a.py",
        &script_a,
        vec![
            DeclaredOutputSpec {
                id: Some("out-val".into()),
                requirement_id: Some("req-val".into()),
                path: "val.json".into(),
                media_type: Some("application/json".into()),
                optional: false,
            },
            DeclaredOutputSpec {
                id: Some("out-res".into()),
                requirement_id: Some("req-res".into()),
                path: "res.json".into(),
                media_type: Some("application/json".into()),
                optional: false,
            },
        ],
        rev,
    )
    .await?;
    let (mut rev, exec_b_id, exec_b_rec) = run_one(
        "adm-b",
        "code/run_b.py",
        &script_b,
        vec![DeclaredOutputSpec {
            id: Some("out-other".into()),
            requirement_id: Some("req-val".into()),
            path: "other.json".into(),
            media_type: Some("application/json".into()),
            optional: false,
        }],
        r_after_a,
    )
    .await?;

    let val_aref: ArtifactRef = serde_json::from_value(exec_a_rec["outputs"]["out-val"].clone())?;
    let res_aref: ArtifactRef = serde_json::from_value(exec_a_rec["outputs"]["out-res"].clone())?;
    let other_aref: ArtifactRef =
        serde_json::from_value(exec_b_rec["outputs"]["out-other"].clone())?;
    let _ = &exec_b_id;

    // --- P1-3 negative controls: pairing exec_a with exec_b's artifact, missing output_id, mutated descriptor, bad locator ---
    let mut bad_media_aref = val_aref.clone();
    bad_media_aref.media_type = "text/plain".into();
    let bad_result_items = [
        (
            "exec_a_with_exec_b_artifact_no_output_id",
            json!({"execution_id": exec_a_id, "artifact": other_aref}),
        ),
        (
            "exec_a_with_exec_b_artifact_and_output_id",
            json!({"kind": "result", "execution_id": exec_a_id, "output_id": "out-val", "artifact": other_aref}),
        ),
        (
            "exec_a_with_nonexistent_output_id",
            json!({"kind": "result", "execution_id": exec_a_id, "output_id": "does-not-exist", "artifact": val_aref}),
        ),
        (
            "exec_a_with_mutated_media_type",
            json!({"kind": "result", "execution_id": exec_a_id, "output_id": "out-val", "artifact": bad_media_aref}),
        ),
        (
            "exec_a_with_conflicting_sha256_alias",
            json!({"kind": "result", "execution_id": exec_a_id, "output_id": "out-val", "artifact": val_aref, "sha256": other_aref.sha256}),
        ),
        (
            "exec_a_with_mismatched_json_locator",
            json!({"kind": "result", "execution_id": exec_a_id, "output_id": "out-val", "artifact": val_aref, "locator": {"kind": "json", "pointer": "/score", "value": 999.0}}),
        ),
    ];
    for (idx, (label, item)) in bad_result_items.iter().enumerate() {
        let aid = format!("asmt-bad-p13-{idx}");
        rev = record_cycle_assessment(
            &ws,
            json!({
                "id": aid,
                "cycle_id": "cyc-1",
                "disposition": "supported",
                "result": {"statement": "Claim", "evidence": [item]}
            }),
            rev,
            &format!("ba-p13-{idx}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let err = record_checkpoint(
            &ws,
            json!({"id": format!("cp-bad-p13-{idx}"), "cycle_id": "cyc-1", "status": "valid", "assessment_id": aid}),
            rev,
            &format!("bcp-p13-{idx}"),
        )
        .err()
        .ok_or_else(|| format!("P1-3 negative '{label}' must fail checkpoint"))?;
        assert!(
            err.to_string()
                .contains("checkpoint_assessment_not_positive"),
            "{label}: unexpected error: {err}"
        );
    }

    // --- P1-4 negative controls: missing/wrong-requirement/boolean validity_checks ---
    for (idx, (label, vc_val)) in [
        ("passed_without_evidence", json!([{"id": "vc-no-ev", "status": "passed"}])),
        (
            "passed_citing_result_instead_of_validation_req",
            json!([{
                "id": "vc-wrong-req",
                "status": "passed",
                "evidence": [{"kind": "result", "execution_id": exec_a_id, "output_id": "out-res", "artifact": res_aref}]
            }]),
        ),
        ("literal_boolean_true", json!(true)),
    ]
    .iter()
    .enumerate()
    {
        let err = record_cycle_assessment(
            &ws,
            json!({
                "id": format!("asmt-bad-vc-{idx}"),
                "cycle_id": "cyc-1",
                "disposition": "supported",
                "validity_checks": vc_val
            }),
            rev,
            &format!("bvc-{idx}"),
        )
        .err()
        .ok_or_else(|| format!("P1-4 negative '{label}' must fail record_cycle_assessment"))?;
        assert!(
            err.to_string().contains("validity_evidence_missing"),
            "{label}: expected validity_evidence_missing, got: {err}"
        );
    }

    // Historical store seeded directly with boolean validity_checks: true grants ZERO readiness credit!
    let ws_hist = td.path().join("ws-hist-bool");
    let _ = init_study_workspace(&ws_hist, "r11-hist-bool", None)?;
    let store_h = ResearchStore::open(&ws_hist, false)?;
    let rev_h = store_h.load_snapshot()?.revision;
    let rev_h = record_cycle(
        &ws_hist,
        json!({"id": "cyc-h", "hypothesis": "H"}),
        rev_h,
        "ch",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let rev_h = store_h.mutate("test.seed_bool_vc", json!({}), rev_h, "seed-bvc", |tx| {
        tx.put_record(
            "cycle_assessment",
            "asmt-hist-bool",
            json!({
                "id": "asmt-hist-bool",
                "cycle_id": "cyc-h",
                "disposition": "supported",
                "validity_checks": true
            }),
        )?;
        Ok(json!({}))
    })?["revision"]
        .as_u64()
        .ok_or("rev")?;
    assert!(
        record_checkpoint(
            &ws_hist,
            json!({"id": "cp-hist-bool", "cycle_id": "cyc-h", "status": "valid", "assessment_id": "asmt-hist-bool"}),
            rev_h,
            "cp-hb",
        )
        .err()
        .is_some_and(|e| e.to_string().contains("checkpoint_assessment_not_positive"))
    );
    assert_eq!(
        evaluate_research_gate(&ws_hist, "verification")?["ready"],
        json!(false)
    );

    // Positive control: canonical output descriptor + exact JSON locator + planned validation output SUCCEEDS!
    rev = record_cycle_assessment(
        &ws,
        json!({
            "id": "asmt-good-p13-p14",
            "cycle_id": "cyc-1",
            "disposition": "supported",
            "execution_ids": [exec_a_id],
            "result": {
                "statement": "Verified output bound to execution A.",
                "evidence": [{
                    "kind": "result",
                    "execution_id": exec_a_id,
                    "output_id": "out-res",
                    "artifact": res_aref,
                    "locator": {"kind": "json", "pointer": "/score", "value": 0.91}
                }]
            },
            "validity_checks": [{
                "id": "vc-ok",
                "requirement_id": "req-val",
                "status": "passed",
                "evidence": [{
                    "kind": "result",
                    "execution_id": exec_a_id,
                    "output_id": "out-val",
                    "artifact": val_aref,
                    "locator": {"kind": "json", "pointer": "/ok", "value": true}
                }]
            }]
        }),
        rev,
        "good-p13-p14",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let _ = record_checkpoint(
        &ws,
        json!({"id": "cp-good-p13-p14", "cycle_id": "cyc-1", "status": "valid", "assessment_id": "asmt-good-p13-p14"}),
        rev,
        "cp-good-p13-p14",
    )?;
    assert_eq!(
        evaluate_research_gate(&ws, "verification")?["ready"],
        json!(true)
    );
    Ok(())
}

// =========================================================================
// 8 (P1-5): Marker-only PID in spawn.json refuses live processes but cannot
// establish durable ownership or authorize confirm_terminated release.
// =========================================================================
#[test]
fn round11_p1_5_marker_only_pid_refuses_live_and_cannot_establish_durable_ownership() -> TestResult
{
    let td = tempdir()?;
    let ws = td.path().join("ws");
    let _ = init_study_workspace(&ws, "r11-p15", None)?;
    let store = ResearchStore::open(&ws, false)?;
    let run_id = "run-marker-only";
    let gen_id = "gen-marker-only";
    let run_dir = ws.join("research/runs").join(run_id);
    fs::create_dir_all(&run_dir)?;

    let mut rev = store.load_snapshot()?.revision;
    let p15_bind = json!({
        "admission_id": "adm-p15",
        "cycle_id": "cyc-1",
        "script": "experiment/code/p15.py",
        "backend": "local",
        "layout_version": 2
    });
    let p15_bind_dig = compute_canonical_digest(&p15_bind)?;
    let mut p15_bind_rec = p15_bind;
    p15_bind_rec["id"] = json!("adm-p15");
    p15_bind_rec["binding_digest"] = json!(p15_bind_dig);
    rev = store.mutate("test.seed_p15", json!({}), rev, "seed-p15", |tx| {
        tx.put_record(
            "execution_admission",
            "adm-p15",
            json!({
                "id": "adm-p15",
                "admission_id": "adm-p15",
                "cycle_id": "cyc-1",
                "script": "experiment/code/p15.py",
                "backend": "local",
                "binding_digest": p15_bind_dig
            }),
        )?;
        let p15_inv = "a".repeat(64);
        tx.put_record("execution_binding", "adm-p15", p15_bind_rec)?;
        tx.put_record(
            "execution_request_claim",
            "req-p15",
            json!({
                "id": "req-p15",
                "request_id": "req-p15",
                "admission_id": "adm-p15",
                "generation_id": gen_id,
                "invocation_digest": p15_inv,
                "status": "active"
            }),
        )?;
        tx.put_record(
            "execution_prelaunch",
            "adm-p15",
            json!({
                "id": "adm-p15",
                "admission_id": "adm-p15",
                "cycle_id": "cyc-1",
                "run_id": run_id,
                "generation_id": gen_id,
                "protocol_version": 2,
                "status": "claimed",
                "request_id": "req-p15",
                "invocation_digest": p15_inv,
                "binding_digest": p15_bind_dig,
                "program_sha256": "b".repeat(64),
                "backend": "local"
            }),
        )?;
        Ok(json!({}))
    })?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // (a) Live PID in spawn.json (without durable child_pid): refuses recovery as execution_in_progress!
    let live_pid = std::process::id();
    fs::write(
        run_dir.join("spawn.json"),
        encode_canonical_json(&json!({
            "protocol_version": 2,
            "status": "spawned",
            "pid": live_pid,
            "run_id": run_id,
            "generation_id": gen_id
        }))?,
    )?;
    let err_live = reconcile_experiment_run(
        &ws,
        json!({"admission_id": "adm-p15", "reason": "check live"}),
        rev,
        "rec-live",
    )
    .err()
    .ok_or("marker-only live PID must still refuse recovery")?;
    assert!(
        err_live.to_string().contains("execution_in_progress"),
        "expected execution_in_progress, got: {err_live}"
    );

    // (b) Dead PID in spawn.json (without durable child_pid): confirm_terminated=true MUST FAIL
    //     with execution_ownership_unestablished, and recovery_required MUST NOT persist child_pid!
    let dead_pid: u32 = 999_999;
    fs::write(
        run_dir.join("spawn.json"),
        encode_canonical_json(&json!({
            "protocol_version": 2,
            "status": "spawned",
            "pid": dead_pid,
            "run_id": run_id,
            "generation_id": gen_id
        }))?,
    )?;
    let err_confirm = reconcile_experiment_run(
        &ws,
        json!({
            "admission_id": "adm-p15",
            "reason": "attempt release",
            "confirm_terminated": true,
            "termination_evidence": "observed gone"
        }),
        rev,
        "rec-confirm",
    )
    .err()
    .ok_or("marker-only PID without durable ownership must reject confirm_terminated")?;
    assert!(
        err_confirm
            .to_string()
            .contains("execution_ownership_unestablished"),
        "expected execution_ownership_unestablished, got: {err_confirm}"
    );

    let prev_out =
        preview_reconcile_experiment_run(&ws, json!({"admission_id": "adm-p15"}), rev, "rec-prev")?;
    assert_eq!(prev_out["preview"]["ownership_established"], json!(false));
    assert_eq!(prev_out["preview"]["spawn_pid"], Value::Null);
    assert_eq!(prev_out["preview"]["marker_pid"], json!(dead_pid));

    let rec_out = reconcile_experiment_run(
        &ws,
        json!({"admission_id": "adm-p15", "reason": "record recovery_required"}),
        rev,
        "rec-block",
    )?;
    assert_eq!(rec_out["result"]["status"], json!("recovery_required"));
    assert_eq!(rec_out["result"]["ownership_established"], json!(false));
    assert_eq!(rec_out["result"]["spawn_pid"], Value::Null);
    assert_eq!(rec_out["result"]["marker_pid"], json!(dead_pid));
    let persisted = store
        .load_snapshot()?
        .get_record("execution_prelaunch", "adm-p15")
        .ok_or("prelaunch")?
        .clone();
    assert!(
        persisted.get("child_pid").is_none(),
        "marker-only PID must never be written into durable execution_prelaunch: {persisted}"
    );
    Ok(())
}

// =========================================================================
// 9 (P1-6): Deterministic same-inode temp-file mutation during recovery
// leaves no corrupt destination on disk, and an immediate clean retry recovers.
// =========================================================================
#[cfg(unix)]
#[tokio::test]
async fn round11_p1_6_same_inode_recovery_temp_mutation_leaves_no_corrupt_dest_and_retries_cleanly()
-> TestResult {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let td = tempdir()?;
    let ws = td.path().join("ws");
    let _ = init_study_workspace(&ws, "r11-p16", None)?;
    fs::create_dir_all(ws.join("experiment/code"))?;
    let script_abs = ws.join("experiment/code/prog.py");
    fs::write(
        &script_abs,
        "import json\nprint(json.dumps({'metric': 2.5}))\n",
    )?;
    let prog_sha = compute_sha256_hex(&fs::read(&script_abs)?);

    let store = ResearchStore::open(&ws, false)?;
    let mut rev = store.load_snapshot()?.revision;
    rev = record_cycle(&ws, json!({"id": "cyc-1", "hypothesis": "H"}), rev, "c1")?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let plan = record_cycle_plan(
        &ws,
        json!({"id": "plan-1", "cycle_id": "cyc-1", "admissions": ["adm-p16"]}),
        rev,
        "p1",
    )?;
    rev = plan["revision"].as_u64().ok_or("rev")?;
    let plan_dig = compute_canonical_digest(&plan["result"])?;
    rev = record_execution_admission(
        &ws,
        json!({
            "id": "adm-p16",
            "cycle_id": "cyc-1",
            "plan_id": "plan-1",
            "plan_digest": plan_dig,
            "command": {
                "argv": ["python3", script_abs.to_string_lossy()],
                "program": {"path": "code/prog.py", "sha256": prog_sha},
                "inputs": [],
                "versions": {"python": "3"},
                "seed": 11,
                "seed_reason": "fixed"
            },
            "reserved_units": 1
        }),
        rev,
        "a1",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = bind_experiment_run_request(
        &ws,
        &RunBindingRequest {
            admission_id: "adm-p16".into(),
            cycle_id: Some("cyc-1".into()),
            script: "code/prog.py".into(),
            backend: "local".into(),
            timeout_seconds: 30.0,
            seed: Some(11),
            inputs: Vec::new(),
            declared_outputs: Some(Vec::new()),
            outputs: None,
            metric_output: None,
            interpreter: None,
            args: None,
            usage_unit: None,
        },
        rev,
        "b1",
        false,
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let summary = run_admitted_experiment(
        &ws,
        &RunExperimentOptions {
            admission_id: "adm-p16".into(),
            script: "code/prog.py".into(),
            backend: "local".into(),
            timeout_seconds: 30.0,
            seed: Some(11),
            stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            expected_revision: Some(rev),
            request_id: "run-p16".into(),
        },
    )
    .await?;

    // Seed a clean pre-finalization terminal_sealed workspace (missing terminal.json, summary.json, and observation).
    let snap = store.load_snapshot()?;
    let src_adm = snap
        .get_record("execution_admission", "adm-p16")
        .ok_or("adm")?
        .clone();
    let src_bind = snap
        .get_record("execution_binding", "adm-p16")
        .ok_or("bind")?
        .clone();
    let pre = snap
        .get_record("execution_prelaunch", "adm-p16")
        .ok_or("pre")?
        .clone();
    let run_id = pre["run_id"].as_str().ok_or("run_id")?.to_string();
    let src_run_dir = ws.join("research/runs").join(&run_id);
    let mut sealed_pre = pre.clone();
    sealed_pre["status"] = json!("terminal_sealed");
    if let Some(obj) = sealed_pre.as_object_mut() {
        obj.remove("execution_id");
    }
    let src_arts = store.build_artifact_store();
    let receipt_ref: ArtifactRef = serde_json::from_value(sealed_pre["terminal_receipt"].clone())?;
    let receipt_bytes = src_arts.read_verified(&receipt_ref)?;
    let log_ref: ArtifactRef = serde_json::from_value(summary["log_artifact"].clone())?;
    let log_bytes = src_arts.read_verified(&log_ref)?;

    let ws_rec = td.path().join("ws-rec-p16");
    let _ = init_study_workspace(&ws_rec, "r11-rec-p16", None)?;
    let store_rec = ResearchStore::open(&ws_rec, false)?;
    let arts_rec = store_rec.build_artifact_store();
    let _ = arts_rec.put_bytes(&receipt_bytes, &receipt_ref.media_type)?;
    let _ = arts_rec.put_bytes(&log_bytes, &log_ref.media_type)?;
    let run_dir = ws_rec.join("research/runs").join(&run_id);
    fs::create_dir_all(run_dir.join("work"))?;
    for fname in ["config.json", "stdout", "stderr", "spawn.json"] {
        if src_run_dir.join(fname).is_file() {
            fs::copy(src_run_dir.join(fname), run_dir.join(fname))?;
        }
    }
    let src_cyc = snap.get_record("cycle", "cyc-1").ok_or("cyc")?.clone();
    let src_plan = snap
        .get_record("cycle_plan", "plan-1")
        .ok_or("plan")?
        .clone();
    let src_req_id = pre["request_id"].as_str().ok_or("req_id")?.to_string();
    let mut src_req_claim = snap
        .get_record("execution_request_claim", &src_req_id)
        .ok_or("req_claim")?
        .clone();
    src_req_claim["status"] = json!("active");
    let _ = store_rec.mutate_serialized("execution.prelaunch", json!({}), "pl-p16", |tx, _| {
        tx.put_record("cycle", "cyc-1", src_cyc.clone())?;
        tx.put_record("cycle_plan", "plan-1", src_plan.clone())?;
        tx.put_record("execution_admission", "adm-p16", src_adm.clone())?;
        tx.put_record("execution_binding", "adm-p16", src_bind.clone())?;
        tx.put_record(
            "execution_request_claim",
            &src_req_id,
            src_req_claim.clone(),
        )?;
        tx.put_record("execution_prelaunch", "adm-p16", sealed_pre.clone())?;
        Ok(json!({}))
    })?;
    let cur_rev = store_rec.mutate_serialized("test.seed_p16", json!({}), "s-p16", |tx, _| {
        tx.put_record("execution_prelaunch", "adm-p16", sealed_pre.clone())?;
        Ok(json!({}))
    })?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let ws = ws_rec;
    let run_dir_hook = run_dir.clone();
    let hook = |fname: &str| -> exactory_core::error::CoreResult<()> {
        if fname != "terminal.json" {
            return Ok(());
        }
        // Locate the staged temp file, mutate its contents IN PLACE (same inode!), and restore 0o400!
        for entry in fs::read_dir(&run_dir_hook)
            .map_err(|e| exactory_core::error::CoreError::format_io(&run_dir_hook, e))?
        {
            let entry =
                entry.map_err(|e| exactory_core::error::CoreError::format_io(&run_dir_hook, e))?;
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with(".terminal.json.") && name.ends_with(".recover.tmp") {
                let p = entry.path();
                let ino_before = fs::symlink_metadata(&p)
                    .map_err(|e| exactory_core::error::CoreError::format_io(&p, e))?
                    .ino();
                fs::set_permissions(&p, fs::Permissions::from_mode(0o600))
                    .map_err(|e| exactory_core::error::CoreError::format_io(&p, e))?;
                let mut f = fs::OpenOptions::new()
                    .write(true)
                    .truncate(true)
                    .open(&p)
                    .map_err(|e| exactory_core::error::CoreError::format_io(&p, e))?;
                std::io::Write::write_all(&mut f, b"{\"tampered\":true}\n")
                    .map_err(|e| exactory_core::error::CoreError::format_io(&p, e))?;
                drop(f);
                fs::set_permissions(&p, fs::Permissions::from_mode(0o400))
                    .map_err(|e| exactory_core::error::CoreError::format_io(&p, e))?;
                let ino_after = fs::symlink_metadata(&p)
                    .map_err(|e| exactory_core::error::CoreError::format_io(&p, e))?
                    .ino();
                assert_eq!(ino_before, ino_after, "mutation must keep identical inode");
            }
        }
        Ok(())
    };
    let err_mut = reconcile_experiment_run_with_publish_hook(
        &ws,
        json!({"admission_id": "adm-p16", "reason": "same-inode tamper"}),
        cur_rev,
        "rec-tamper",
        Some(&hook),
    )
    .err()
    .ok_or("same-inode temp mutation must fail publication")?;
    assert!(
        err_mut.to_string().contains("unsafe_run_directory"),
        "expected unsafe_run_directory, got: {err_mut}"
    );
    assert!(
        !run_dir.join("terminal.json").exists(),
        "corrupt terminal.json must NOT remain published on disk"
    );

    // Immediate clean retry MUST succeed without wedging!
    let retry_ok = reconcile_experiment_run(
        &ws,
        json!({"admission_id": "adm-p16", "reason": "clean retry"}),
        cur_rev,
        "rec-clean-retry",
    )?;
    assert_eq!(retry_ok["result"]["status"], json!("recovered_terminal"));
    assert!(run_dir.join("terminal.json").is_file());
    assert!(run_dir.join("summary.json").is_file());
    Ok(())
}

// =========================================================================
// 10 & 11 (P1-7): Completion-only probe run paths fail closed with
// artifact_sealed, and draft deposit refuses sealed PDF, sources archive, and
// abstract BEFORE issuing any HTTP request.
// =========================================================================
#[tokio::test]
async fn round11_p1_7_sealed_probe_origin_and_deposit_inputs_refused_before_io_or_http()
-> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws");
    let _ = init_study_workspace(&ws, "r11-p17", None)?;
    let _ = init_draft_workspace(&ws, "Sealed Deposit Test", "math.CO", "arxiv")?;
    let store = ResearchStore::open(&ws, false)?;
    let artifacts = store.build_artifact_store();

    // (10) Completion-only probe seals CAS copies, marks .sealed, purges unsealed run copies,
    //      and refuses ingestion through its original research/probes/... path with artifact_sealed!
    let probe_script = td.path().join("probe_secret.py");
    fs::write(
        &probe_script,
        "open('secret_out.txt', 'w').write('classified probe output\\n')\nprint('classified stdout')\n",
    )?;
    let probe_rec = run_exploratory_probe(
        &ws,
        &ProbeOptions {
            id: "probe-sealed-r11".into(),
            question: "Check feasibility without reading outputs".into(),
            observation: "Completion only".into(),
            script: probe_script,
            inputs: Vec::new(),
            output_dir: ".".into(),
            timeout_seconds: 15.0,
            cycle_id: Some("cyc-1".into()),
            program_path: Some("code/probe.py".into()),
            read_outputs: Vec::new(),
            stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
        },
    )
    .await?;
    assert_eq!(probe_rec["result"]["outputs_unread"], json!(true));
    let run_key = probe_rec["result"]["run_key"].as_str().ok_or("run_key")?;
    let run_tag = run_key
        .split_once(':')
        .map(|(_, tag)| tag)
        .ok_or("run_tag")?;
    let probe_run_dir = ws.join("research/probes/probe-sealed-r11").join(run_tag);
    assert!(probe_run_dir.join(SEALED_PROBE_MARKER_FILE_NAME).is_file());
    assert!(!probe_run_dir.join("stdout").exists());
    assert!(!probe_run_dir.join("stderr").exists());
    assert!(!probe_run_dir.join("work/secret_out.txt").exists());

    let rev = store.load_snapshot()?.revision;
    for sealed_probe_path in [
        probe_run_dir.join("work/secret_out.txt"),
        probe_run_dir.join("stdout"),
    ] {
        let err_art = record_local_artifact_with_options(
            &ws,
            "art-sealed-probe",
            &sealed_probe_path,
            "text/plain",
            rev,
            "req-sealed-probe-art",
            false,
        )
        .err()
        .ok_or("ingesting completion-only probe run path must fail")?;
        assert!(
            err_art.to_string().contains("artifact_sealed"),
            "expected artifact_sealed for {}, got: {err_art}",
            sealed_probe_path.display()
        );
        let err_put = artifacts
            .put_file(&sealed_probe_path, "text/plain")
            .err()
            .ok_or("put_file on sealed probe run path must fail")?;
        assert!(
            err_put.to_string().contains("artifact_sealed"),
            "expected artifact_sealed from put_file, got: {err_put}"
        );
        let err_ft = import_fulltext_file_with_options(
            &ws,
            "arxiv:2401.00001v1",
            &sealed_probe_path,
            &FulltextOrigin {
                saved_by: "test".into(),
                obtained_from: "https://example.org/test".into(),
                obtained_at: "2026-12-16T00:00:00Z".into(),
                statement: "test".into(),
            },
            "req-sealed-probe-ft",
            rev,
            FulltextImportOptions::default(),
        )
        .err()
        .ok_or("import_fulltext on sealed probe run path must fail")?;
        assert!(
            err_ft.to_string().contains("artifact_sealed"),
            "expected artifact_sealed from import_fulltext, got: {err_ft}"
        );
    }

    // (11) Sealed PDF, sealed sources archive, and sealed abstract MUST fail with artifact_sealed
    //      BEFORE issuing any HTTP call to Zenodo (verified by MockServer expect(0))!
    let mock_server = MockServer::start().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&mock_server)
        .await;

    let sealed_pdf = artifacts.put_sealed(b"%PDF-1.4\nsealed pdf\n", "application/pdf")?;
    let sealed_pdf_abs = ws.join(&sealed_pdf.path);
    let sealed_zip = artifacts.put_sealed(b"PK\x03\x04sealed-zip", "application/zip")?;
    let sealed_zip_abs = ws.join(&sealed_zip.path);

    let normal_pdf = ws.join("draft/paper.pdf");
    fs::create_dir_all(ws.join("draft"))?;
    fs::write(&normal_pdf, b"%PDF-1.4\nnormal paper\n")?;
    let normal_abs = ws.join("draft/abstract.txt");
    fs::write(&normal_abs, b"Normal non-sealed abstract text.\n")?;
    let token = SecretString::new("fake-zenodo-token");

    let deposit_cases = [
        (
            "sealed_pdf",
            DepositOptions {
                workspace: ws.clone(),
                environment: ZenodoEnvironment::Sandbox,
                creators: vec!["Author, Test".into()],
                abstract_file: normal_abs.clone(),
                pdf_path: Some(sealed_pdf_abs),
                sources_path: None,
                is_new_version: false,
                should_publish: false,
                is_publish_confirmed: false,
                math_problem_id: None,
                api_base_url: "https://www.exactory.ai".into(),
                zenodo_api_url_override: Some(mock_server.uri()),
            },
        ),
        (
            "sealed_sources",
            DepositOptions {
                workspace: ws.clone(),
                environment: ZenodoEnvironment::Sandbox,
                creators: vec!["Author, Test".into()],
                abstract_file: normal_abs.clone(),
                pdf_path: Some(normal_pdf.clone()),
                sources_path: Some(sealed_zip_abs),
                is_new_version: false,
                should_publish: false,
                is_publish_confirmed: false,
                math_problem_id: None,
                api_base_url: "https://www.exactory.ai".into(),
                zenodo_api_url_override: Some(mock_server.uri()),
            },
        ),
        (
            "sealed_probe_abstract",
            DepositOptions {
                workspace: ws.clone(),
                environment: ZenodoEnvironment::Sandbox,
                creators: vec!["Author, Test".into()],
                abstract_file: probe_run_dir.join("stdout"),
                pdf_path: Some(normal_pdf),
                sources_path: None,
                is_new_version: false,
                should_publish: false,
                is_publish_confirmed: false,
                math_problem_id: None,
                api_base_url: "https://www.exactory.ai".into(),
                zenodo_api_url_override: Some(mock_server.uri()),
            },
        ),
    ];

    for (label, opts) in deposit_cases {
        let err = deposit_draft(&opts, &token, None)
            .await
            .err()
            .ok_or_else(|| format!("deposit_draft '{label}' must fail"))?;
        assert!(
            err.to_string().contains("artifact_sealed"),
            "{label}: expected artifact_sealed, got: {err}"
        );
    }
    mock_server.verify().await;
    Ok(())
}

// =========================================================================
// 12 & 13 (P1-8 & P1-9): Probe output-directory replacement fails confined
// capture safely, and missing declared read_outputs still records durable
// terminal accounting before returning probe_read_output_missing.
// =========================================================================
#[tokio::test]
async fn round11_p1_8_p1_9_probe_dir_swap_and_missing_read_outputs_record_durable_failure()
-> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws");
    let _ = init_study_workspace(&ws, "r11-p18-p19", None)?;

    // (12) Probe replaces its own output_dir during execution -> fails safely with
    //      unsafe_probe_output_directory AND commits durable failed probe record with no spoofed outputs!
    let swap_script = td.path().join("swap_dir.py");
    fs::write(
        &swap_script,
        "import os\nos.rename('out', 'out_old')\nos.mkdir('out')\nopen('out/spoof.txt', 'w').write('spoofed')\nprint('swapped')\n",
    )?;
    let err_swap = run_exploratory_probe(
        &ws,
        &ProbeOptions {
            id: "probe-swap-r11".into(),
            question: "Test confined output root identity".into(),
            observation: "Swap test".into(),
            script: swap_script,
            inputs: Vec::new(),
            output_dir: "out".into(),
            timeout_seconds: 15.0,
            cycle_id: None,
            program_path: None,
            read_outputs: Vec::new(),
            stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
        },
    )
    .await
    .err()
    .ok_or("replacing probe output_dir during execution must fail confined capture")?;
    assert!(
        err_swap
            .to_string()
            .contains("unsafe_probe_output_directory"),
        "expected unsafe_probe_output_directory, got: {err_swap}"
    );
    let store = ResearchStore::open(&ws, false)?;
    let snap = store.load_snapshot()?;
    let swap_rec = snap
        .get_record("probe", "probe-swap-r11")
        .ok_or("durable failed probe record must exist after dir swap")?;
    assert_eq!(swap_rec["status"], json!("failed"));
    assert_eq!(swap_rec["exit_status"], json!("failed"));
    assert_eq!(swap_rec["exit_code"], json!(0));
    assert_eq!(swap_rec["outputs"], json!([]));
    assert!(
        swap_rec["capture_failure"]
            .as_str()
            .is_some_and(|s| s.contains("unsafe_probe_output_directory"))
    );

    // (13) Missing declared read_output returns probe_read_output_missing AFTER committing
    //      terminal.json and durable failed probe record retaining elapsed time, exit_code,
    //      captured stdout/stderr, requested_read_outputs, and missing_read_outputs!
    let missing_script = td.path().join("no_metric.py");
    fs::write(&missing_script, "print('stdout captured cleanly')\n")?;
    let err_miss = run_exploratory_probe(
        &ws,
        &ProbeOptions {
            id: "probe-missing-out-r11".into(),
            question: "Verify durable failure accounting on missing read_output".into(),
            observation: "Missing disclosure test".into(),
            script: missing_script,
            inputs: Vec::new(),
            output_dir: ".".into(),
            timeout_seconds: 15.0,
            cycle_id: Some("cyc-1".into()),
            program_path: Some("code/no_metric.py".into()),
            read_outputs: vec!["stdout".into(), "work/missing_metric.json".into()],
            stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
        },
    )
    .await
    .err()
    .ok_or("missing declared read_output must return probe_read_output_missing")?;
    assert!(
        err_miss.to_string().contains("probe_read_output_missing"),
        "expected probe_read_output_missing, got: {err_miss}"
    );
    let snap2 = store.load_snapshot()?;
    let miss_rec = snap2
        .get_record("probe", "probe-missing-out-r11")
        .ok_or("durable failed probe record must exist on missing read_output")?;
    assert_eq!(miss_rec["status"], json!("failed"));
    assert_eq!(miss_rec["exit_status"], json!("failed"));
    assert_eq!(miss_rec["exit_code"], json!(0));
    assert!(miss_rec["duration_s"].as_f64().is_some_and(|d| d >= 0.0));
    assert_eq!(
        miss_rec["requested_read_outputs"],
        json!(["stdout", "work/missing_metric.json"])
    );
    assert_eq!(
        miss_rec["missing_read_outputs"],
        json!(["work/missing_metric.json"])
    );
    assert!(
        miss_rec["diagnostic"]
            .as_str()
            .is_some_and(|s| s.contains("probe_read_output_missing"))
    );
    assert!(miss_rec["stdout"]["sha256"].as_str().is_some());
    let run_tag = miss_rec["run_key"]
        .as_str()
        .and_then(|k| k.split_once(':'))
        .map(|(_, t)| t)
        .ok_or("run_tag")?;
    let term_path = ws
        .join("research/probes/probe-missing-out-r11")
        .join(run_tag)
        .join("terminal.json");
    assert!(
        term_path.is_file(),
        "terminal.json must be written on missing read_output"
    );
    let term_doc: Value = serde_json::from_slice(&fs::read(&term_path)?)?;
    assert_eq!(term_doc["status"], json!("failed"));
    assert_eq!(
        term_doc["missing_read_outputs"],
        json!(["work/missing_metric.json"])
    );
    Ok(())
}

// =========================================================================
// 14 (P2-1): Checkpoint subject_envelope with ONLY packet_sha256 mutated
// (while checkpoint_sha256 still matches) is rejected by live validation.
// =========================================================================
#[tokio::test]
async fn round11_p2_1_checkpoint_envelope_packet_sha256_only_mutation_rejected() -> TestResult {
    let td = tempdir()?;
    let verifier_td = tempdir()?;
    let verifier_dir = verifier_td.path().join("verifier");
    let ws = td.path().join("ws");
    let stmt = "For every integer n >= 1, envelope consistency E_r11(n) holds.";
    let mut ws_rev = init_problem_with_openai_route(&ws, stmt, None)?;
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

    let contract = build_contract("n-env", stmt, "lean-kernel", &[]);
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
        json!({"session_id": "antigravity:r11-p21", "focus_request_id": "f-r11-p21"}),
        rev,
        "foc",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let prop = run(
        "propose",
        None,
        build_proposal("analytic", "n-env", claim_root.clone()),
        rev,
        "prop",
    )?;
    rev = prop["revision"].as_u64().ok_or("rev")?;
    let pid = prop["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    let _ = record_attested_review(
        &attack_root,
        &ws,
        &mut ws_rev,
        &mut rev,
        &AttestedReviewSpec {
            asg_id: "asg-prop",
            run_id: "run-prop",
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
    // Negative control: manually writing both a self-consistent step receipt AND an unsigned
    // .search/verified-steps/<receipt_sha>.json file MUST be refused as unauthenticated!
    let (forged_sha, forged_receipt_sha) = write_self_consistent_unregistered_lean_step(
        &attack_root,
        "n-env",
        "step-lean-forged",
        stmt,
    )?;
    let reg_dir = attack_root.join(".search/verified-steps");
    fs::create_dir_all(&reg_dir)?;
    let forged_step_dir = attack_root.join("n-env/deterministic/step-lean-forged");
    let forged_res_doc: Value =
        serde_json::from_slice(&fs::read(forged_step_dir.join("result.json"))?)?;
    let forged_rcpt = &forged_res_doc["verification_receipt"];
    fs::write(
        reg_dir.join(format!("{forged_receipt_sha}.json")),
        serde_json::to_vec(&json!({
            "schema_version": 2,
            "runner": "exactory-math-verify",
            "execution_id": forged_rcpt["execution_id"],
            "verifier_standing": STEP_VERIFIER_STANDING_PRODUCTION,
            "slug": "n-env",
            "step": "step-lean-forged",
            "kind": "lean",
            "status": "pass",
            "exit_code": 0,
            "result_sha256": forged_sha,
            "receipt_sha256": forged_receipt_sha,
            "log_sha256": forged_rcpt["log_sha256"],
            "checker_input": forged_rcpt["checker_input"],
            "checker_input_sha256": forged_rcpt["checker_input_sha256"],
            "axioms_check_sha256": forged_rcpt["axioms_check_sha256"],
            "axioms_output_sha256": forged_rcpt["axioms_output_sha256"],
            "checked_declarations": forged_rcpt["checked_declarations"],
            "axioms": forged_rcpt["axioms"],
            "axiom_check_status": forged_rcpt["axiom_check_status"],
            "formal_target": forged_rcpt["formal_target"],
            "formal_target_sha256": forged_rcpt["formal_target_sha256"],
            "target_check_decl": forged_rcpt["target_check_decl"],
            "target_check_source_sha256": forged_rcpt["target_check_source_sha256"],
            "formal_semantics": forged_rcpt["formal_semantics"],
            "lean_source_digests": forged_rcpt["lean_source_digests"],
            "command": forged_rcpt["command"],
            "toolchain": forged_rcpt["toolchain"]
        }))?,
    )?;
    let forged_ft = json!({
        "outcome": "proof",
        "module": "Main",
        "declaration": "Main.r11_forged",
        "proposition": stmt,
        "claim_statement": stmt,
        "assumption_ids": []
    });
    let ck_forged = run(
        "checkpoint",
        Some(&nid),
        json!({
            "kind": "proof",
            "standard": "lean-kernel",
            "obligation_id": "obligation-000001",
            "claim": claim_root.clone(),
            "formal_target": forged_ft,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [forged_sha]
        }),
        rev,
        "ck-forged",
    )?;
    rev = ck_forged["revision"].as_u64().ok_or("rev")?;
    let ck_forged_id = ck_forged["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();
    let _ = record_attested_review(
        &attack_root,
        &ws,
        &mut ws_rev,
        &mut rev,
        &AttestedReviewSpec {
            asg_id: "asg-ck-forged",
            run_id: "run-ck-forged",
            review_role: "result",
            target_id: &ck_forged_id,
            contract_digest: &cdig,
        },
    )?;
    let forged_acc_err = run(
        "accept",
        Some(&ck_forged_id),
        json!({"outcome": "proof", "classification": "analytical", "standard": "lean-kernel", "dependency_ids": []}),
        rev,
        "acc-forged",
    )
    .err()
    .ok_or("manually written unsigned .search/verified-steps record must be refused")?;
    assert!(
        forged_acc_err
            .to_string()
            .contains("evidence_verifier_unauthenticated")
            || forged_acc_err
                .to_string()
                .contains("evidence_verifier_record_invalid"),
        "expected unauthenticated/invalid verifier record error, got: {forged_acc_err}"
    );

    // Positive control: execute real Lean 4 production verification via verify_attack_step.
    let step_dir = attack_root.join("n-env/deterministic/step-lean");
    fs::create_dir_all(&step_dir)?;
    fs::write(
        step_dir.join("lakefile.toml"),
        "name = \"step_check\"\ndefaultTargets = [\"Main\"]\n\n[[lean_lib]]\nname = \"Main\"\n",
    )?;
    fs::write(
        step_dir.join("Main.lean"),
        "theorem verified_prop : ∀ n : Nat, n ≥ 1 → n + 0 = n := by\n  intro n _\n  exact Nat.add_zero n\n",
    )?;
    fs::write(
        step_dir.join("axioms-check.lean"),
        "import Main\n#print axioms verified_prop\n",
    )?;
    let lean_ft = json!({
        "module": "Main",
        "declaration": "verified_prop",
        "proposition": "∀ n : Nat, n ≥ 1 → n + 0 = n",
        "claim_statement": stmt,
        "assumption_ids": []
    });
    fs::write(
        step_dir.join(LEAN_FORMAL_TARGET_FILE_NAME),
        serde_json::to_vec(&lean_ft)?,
    )?;
    let _ = verify_attack_step_in_verifier_dir(
        &attack_root,
        "n-env",
        "step-lean",
        StepVerifyKind::Lean,
        Some(&verifier_dir),
    )
    .await?;
    let ev_sha = compute_sha256_hex(&fs::read(step_dir.join("result.json"))?);
    let ck = run(
        "checkpoint",
        Some(&nid),
        json!({
            "kind": "proof",
            "standard": "lean-kernel",
            "obligation_id": "obligation-000001",
            "claim": claim_root,
            "formal_target": lean_ft,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [ev_sha]
        }),
        rev,
        "ck",
    )?;
    rev = ck["revision"].as_u64().ok_or("rev")?;
    let ck_id = ck["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();

    let ck_sha = record_attested_review(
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
    let _ = run(
        "deliver-attempt",
        None,
        json!({"workspace": ws.to_string_lossy()}),
        rev,
        "del",
    )?;

    let store = ResearchStore::open(&ws, false)?;
    let artifacts = store.build_artifact_store();
    let aux_claim = json!([{
        "id": "aux-env",
        "statement": stmt,
        "strength_class": "strong_local",
        "weakest_sufficient": {"statement": stmt, "surplus_justification": null},
        "support_ref": {"kind": "result", "id": acc_id},
        "verification_standing": "formally_checked",
        "falsification_audit": null
    }]);
    // Positive control passes before mutation.
    let snap_clean = store.load_snapshot()?;
    validate_auxiliary_claims_in_verifier_dir(
        &aux_claim,
        &snap_clean,
        &artifacts,
        Some(&verifier_dir),
    )?;

    // (a) Mutate ONLY review_subject.subject_envelope.packet_sha256 inside the blind-packet CAS artifact
    // while keeping subject_envelope.checkpoint_sha256 and review_subject.packet_sha256 unchanged!
    let asg_rec = snap_clean
        .get_record("review_assignment", "asg-ck")
        .ok_or("asg-ck")?;
    let pkt_ref: ArtifactRef = serde_json::from_value(asg_rec["packet"].clone())?;
    let orig_pkt_json: Value = serde_json::from_slice(&artifacts.read_verified(&pkt_ref)?)?;
    assert_eq!(
        orig_pkt_json["review_subject"]["subject_envelope"]["checkpoint_sha256"],
        json!(ck_sha)
    );
    assert_eq!(
        orig_pkt_json["review_subject"]["subject_envelope"]["packet_sha256"],
        json!(ck_sha)
    );

    for (label, mutator) in [
        (
            "envelope_packet_sha256_mutated",
            Box::new(|doc: &mut Value| {
                doc["review_subject"]["subject_envelope"]["packet_sha256"] = json!("9".repeat(64));
            }) as Box<dyn Fn(&mut Value)>,
        ),
        (
            "envelope_packet_sha256_removed",
            Box::new(|doc: &mut Value| {
                if let Some(obj) = doc
                    .pointer_mut("/review_subject/subject_envelope")
                    .and_then(Value::as_object_mut)
                {
                    obj.remove("packet_sha256");
                }
            }) as Box<dyn Fn(&mut Value)>,
        ),
        (
            "enclosing_review_subject_packet_sha256_mutated",
            Box::new(|doc: &mut Value| {
                doc["review_subject"]["packet_sha256"] = json!("8".repeat(64));
            }) as Box<dyn Fn(&mut Value)>,
        ),
    ] {
        let mut mutated = orig_pkt_json.clone();
        mutator(&mut mutated);
        let forged_pkt_ref = artifacts.put_bytes(
            encode_canonical_json(&mutated)?.as_bytes(),
            "application/json",
        )?;
        let mut snap_bad_pkt = snap_clean.clone();
        if let Some(rec) = snap_bad_pkt
            .records
            .get_mut("review_assignment")
            .and_then(|m| m.get_mut("asg-ck"))
        {
            rec.value["packet"] = serde_json::to_value(&forged_pkt_ref)?;
        }
        let err_live = validate_auxiliary_claims_in_verifier_dir(
            &aux_claim,
            &snap_bad_pkt,
            &artifacts,
            Some(&verifier_dir),
        )
        .err()
        .ok_or_else(|| format!("{label}: mutated blind packet must fail live validation"))?;
        assert!(
            err_live
                .to_string()
                .contains("native_review_attestation_invalid")
                || err_live.to_string().contains("attestation_packet_mismatch")
                || err_live
                    .to_string()
                    .contains("attestation_envelope_invalid"),
            "{label}: expected attestation mismatch error, got: {err_live}"
        );
    }
    Ok(())
}

// =========================================================================
// 15 (P2-2): Orphan Colab reservation is classified and isolated in
// skipped_errors so a healthy sibling job executes in the same poll scan.
// =========================================================================
#[tokio::test]
async fn round11_p2_2_orphan_colab_reservation_isolated_from_healthy_sibling_job() -> TestResult {
    let td = tempdir()?;
    let sync_root = td.path().join("colab-sync");

    let stage_released_job = |job_id: &str, nonce: &str| -> Result<(), Box<dyn Error>> {
        let job_dir = sync_root.join("jobs").join(job_id);
        fs::create_dir_all(&job_dir)?;
        let script_bytes = b"import json\nprint(json.dumps({'metric': 3.14}))\n";
        fs::write(job_dir.join("run.py"), script_bytes)?;
        let cfg = json!({
            "script": "run.py",
            "interpreter": "python3",
            "timeout_seconds": 30.0,
            "files": [{"path": "run.py", "sha256": compute_sha256_hex(script_bytes)}]
        });
        let jdoc = json!({
            "schema_version": 2,
            "job_id": job_id,
            "admission_id": format!("adm-{job_id}"),
            "config_sha256": compute_canonical_digest(&cfg)?,
            "config": cfg
        });
        let jsha = compute_canonical_digest(&jdoc)?;
        fs::write(job_dir.join("job.json"), encode_canonical_json(&jdoc)?)?;
        fs::write(job_dir.join("READY"), format!("{jsha}\n"))?;
        let worker = json!({
            "worker_nonce": nonce,
            "runtime": {"kind": "test"},
            "job_sha256": jsha
        });
        fs::write(job_dir.join("PROCESSED"), encode_canonical_json(&worker)?)?;
        fs::write(
            job_dir.join(format!("GO-{nonce}")),
            encode_canonical_json(&json!({
                "admission_id": format!("adm-{job_id}"),
                "job_sha256": jsha,
                "worker": worker
            }))?,
        )?;
        Ok(())
    };

    // job-a sorts BEFORE job-b and has an orphaned _work/job-a/nonce_a directory (no STARTED marker).
    stage_released_job("job-a-orphan", "nonce_orphan_a")?;
    stage_released_job("job-b-healthy", "nonce_healthy_b")?;
    fs::create_dir_all(sync_root.join("_work/job-a-orphan/nonce_orphan_a"))?;

    let scan = serve_colab_once(&sync_root, DEFAULT_STREAM_LIMIT_BYTES).await?;
    assert_eq!(scan.executed.as_deref(), Some("job-b-healthy"));
    assert!(sync_root.join("results/job-b-healthy/DONE").is_file());
    assert!(
        !sync_root
            .join("jobs/job-a-orphan/STARTED-nonce_orphan_a")
            .exists()
    );
    assert!(
        scan.skipped_errors.iter().any(|e| {
            e["job_id"] == json!("job-a-orphan")
                && e["classification"] == json!("orphaned_reservation")
                && e["error"]
                    .as_str()
                    .is_some_and(|m| m.contains("colab_workspace_orphaned_reservation"))
        }),
        "expected isolated orphaned_reservation entry for job-a-orphan, got: {:?}",
        scan.skipped_errors
    );
    Ok(())
}

// =========================================================================
// 16 (P2-3): Genuine historical 0.95.0 non-local (`colab`) 2-field
// `execution.observe` receipt replays on exact match and independently rejects
// mutated backend, script, binding_digest, and seed with request_id_conflict.
// =========================================================================
#[tokio::test]
async fn round11_p2_3_genuine_historical_non_local_receipt_replay_and_drift_rejection() -> TestResult
{
    let td = tempdir()?;
    let ws = td.path().join("ws");
    let _ = init_study_workspace(&ws, "r11-p23", None)?;
    let store = ResearchStore::open(&ws, false)?;
    let artifacts = store.build_artifact_store();
    let log_ref = artifacts.put_bytes(b"historical colab stdout\n", "text/plain")?;

    let adm_id = "adm-colab-0950";
    let script_rel = "code/train.py";
    let prog_sha = "7".repeat(64);
    let legacy_run_id = compute_canonical_digest(&json!({"admission_id": adm_id}))?;
    let legacy_exec_key = format!("launched-{legacy_run_id}");
    let seed_val = 42i64;
    let timeout_secs = 30.0f64;

    let binding_core = json!({
        "admission_id": adm_id,
        "cycle_id": "cyc-1",
        "script": format!("experiment/{script_rel}"),
        "backend": "colab",
        "timeout_seconds": timeout_secs,
        "seed": seed_val,
        "seed_reason": "deterministic historical run",
        "inputs": [],
        "declared_outputs": [],
        "metric_output": null,
        "program_sha256": prog_sha
    });
    let binding_digest = compute_canonical_digest(&binding_core)?;
    let mut binding_rec = binding_core.as_object().cloned().ok_or("obj")?;
    binding_rec.insert("binding_digest".into(), json!(binding_digest));

    let hist_summary = json!({
        "admission_id": adm_id,
        "cycle_id": "cyc-1",
        "node": "train",
        "ok": true,
        "is_buggy": false,
        "returncode": 0,
        "timed_out": false,
        "duration_s": 1.25,
        "metric": 0.98,
        "seed": seed_val,
        "log": log_ref.path,
        "stderr_tail": "",
        "backend": "colab",
        "program_sha256": prog_sha,
        "timeout_seconds": timeout_secs,
        "scientific_validation": false
    });

    // Commit genuine 0.95.0 event history: binding -> execution.prelaunch -> 2-field execution.observe
    // with NO invocation_digest on execution_observation!
    let mut rev = store.load_snapshot()?.revision;
    rev = store.mutate("execution.bind", binding_core, rev, "req-bind-0950", |tx| {
        tx.put_record(
            "execution_binding",
            adm_id,
            Value::Object(binding_rec.clone()),
        )?;
        Ok(Value::Object(binding_rec.clone()))
    })?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = store.mutate(
        "execution.prelaunch",
        json!({"admission_id": adm_id, "run_id": legacy_run_id}),
        rev,
        "req-prelaunch-0950",
        |tx| {
            tx.put_record(
                "execution_prelaunch",
                adm_id,
                json!({
                    "admission_id": adm_id,
                    "cycle_id": "cyc-1",
                    "run_id": legacy_run_id,
                    "binding_digest": binding_digest,
                    "program_sha256": prog_sha,
                    "backend": "colab",
                    "status": "claimed"
                }),
            )?;
            Ok(json!({"run_id": legacy_run_id}))
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let _ = store.mutate(
        "execution.observe",
        json!({"admission_id": adm_id, "run_id": legacy_run_id}),
        rev,
        "req-colab-0950:observe",
        |tx| {
            tx.put_record(
                "execution",
                &legacy_exec_key,
                json!({
                    "id": legacy_exec_key,
                    "admission_id": adm_id,
                    "cycle_id": "cyc-1",
                    "run_id": legacy_run_id,
                    "status": "completed",
                    "terminal": {
                        "binding_digest": binding_digest,
                        "backend": "colab",
                        "status": "completed",
                        "exit_code": 0
                    },
                    "log_artifact": log_ref
                }),
            )?;
            tx.put_record(
                "execution_observation",
                adm_id,
                json!({
                    "id": adm_id,
                    "admission_id": adm_id,
                    "execution_id": legacy_exec_key,
                    "summary": hist_summary
                }),
            )?;
            Ok(hist_summary.clone())
        },
    )?;

    let hist_rev = store.load_snapshot()?.revision;

    // Positive control: exact original non-local replay succeeds!
    let replayed = run_admitted_experiment(
        &ws,
        &RunExperimentOptions {
            admission_id: adm_id.into(),
            script: script_rel.into(),
            backend: "colab".into(),
            timeout_seconds: timeout_secs,
            seed: Some(seed_val),
            stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            expected_revision: Some(hist_rev),
            request_id: "req-colab-0950".into(),
        },
    )
    .await?;
    assert_eq!(replayed, hist_summary);

    // Negative 1: mutated backend -> request_id_conflict
    let err_backend = run_admitted_experiment(
        &ws,
        &RunExperimentOptions {
            admission_id: adm_id.into(),
            script: script_rel.into(),
            backend: "local".into(),
            timeout_seconds: timeout_secs,
            seed: Some(seed_val),
            stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            expected_revision: Some(hist_rev),
            request_id: "req-colab-0950".into(),
        },
    )
    .await
    .err()
    .ok_or("changed backend on historical replay must fail")?;
    assert!(
        err_backend.to_string().contains("request_id_conflict"),
        "backend drift expected request_id_conflict, got: {err_backend}"
    );

    // Negative 2: mutated script -> request_id_conflict
    let err_script = run_admitted_experiment(
        &ws,
        &RunExperimentOptions {
            admission_id: adm_id.into(),
            script: "code/other.py".into(),
            backend: "colab".into(),
            timeout_seconds: timeout_secs,
            seed: Some(seed_val),
            stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            expected_revision: Some(hist_rev),
            request_id: "req-colab-0950".into(),
        },
    )
    .await
    .err()
    .ok_or("changed script on historical replay must fail")?;
    assert!(
        err_script.to_string().contains("request_id_conflict"),
        "script drift expected request_id_conflict, got: {err_script}"
    );

    // Negative 3: mutated seed -> request_id_conflict
    let err_seed = run_admitted_experiment(
        &ws,
        &RunExperimentOptions {
            admission_id: adm_id.into(),
            script: script_rel.into(),
            backend: "colab".into(),
            timeout_seconds: timeout_secs,
            seed: Some(99),
            stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            expected_revision: Some(hist_rev),
            request_id: "req-colab-0950".into(),
        },
    )
    .await
    .err()
    .ok_or("changed seed on historical replay must fail")?;
    assert!(
        err_seed.to_string().contains("request_id_conflict"),
        "seed drift expected request_id_conflict, got: {err_seed}"
    );

    // Negative 4a: tampered binding_digest inconsistent with binding contents -> binding_digest_mismatch
    let mut tampered_binding = binding_rec.clone();
    tampered_binding.insert("binding_digest".into(), json!("8".repeat(64)));
    let tampered_rev = store.mutate_serialized(
        "test.tamper_binding_dig",
        json!({}),
        "tamper-binding-dig",
        |tx, _| {
            tx.put_record(
                "execution_binding",
                adm_id,
                Value::Object(tampered_binding.clone()),
            )?;
            Ok(json!({}))
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let err_tamper = run_admitted_experiment(
        &ws,
        &RunExperimentOptions {
            admission_id: adm_id.into(),
            script: script_rel.into(),
            backend: "colab".into(),
            timeout_seconds: timeout_secs,
            seed: Some(seed_val),
            stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            expected_revision: Some(tampered_rev),
            request_id: "req-colab-0950".into(),
        },
    )
    .await
    .err()
    .ok_or("inconsistent binding_digest on historical replay must fail")?;
    assert!(
        err_tamper.to_string().contains("binding_digest_mismatch"),
        "tampered binding_digest expected binding_digest_mismatch, got: {err_tamper}"
    );

    // Negative 4b: replaced canonically signed binding (different program_sha256 & recomputed digest) -> request_id_conflict
    let mut drifted_binding = binding_rec.clone();
    drifted_binding.insert("program_sha256".into(), json!("8".repeat(64)));
    drifted_binding.remove("binding_digest");
    let drifted_dig = compute_canonical_digest(&Value::Object(drifted_binding.clone()))?;
    drifted_binding.insert("binding_digest".into(), json!(drifted_dig));
    let drifted_rev =
        store.mutate_serialized("test.drift_binding", json!({}), "drift-binding", |tx, _| {
            tx.put_record(
                "execution_binding",
                adm_id,
                Value::Object(drifted_binding.clone()),
            )?;
            Ok(json!({}))
        })?["revision"]
            .as_u64()
            .ok_or("rev")?;
    let err_bind = run_admitted_experiment(
        &ws,
        &RunExperimentOptions {
            admission_id: adm_id.into(),
            script: script_rel.into(),
            backend: "colab".into(),
            timeout_seconds: timeout_secs,
            seed: Some(seed_val),
            stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            expected_revision: Some(drifted_rev),
            request_id: "req-colab-0950".into(),
        },
    )
    .await
    .err()
    .ok_or("changed binding_digest on historical replay must fail")?;
    assert!(
        err_bind.to_string().contains("request_id_conflict"),
        "binding_digest drift expected request_id_conflict, got: {err_bind}"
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
