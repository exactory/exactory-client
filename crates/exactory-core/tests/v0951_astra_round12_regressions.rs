#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;
use std::path::Path;

use exactory_core::acquisition::{
    FulltextImportOptions, FulltextOrigin, import_fulltext_file_with_options,
};
use exactory_core::error::CoreError;
use exactory_core::execution::{
    DEFAULT_STREAM_LIMIT_BYTES, ProbeOptions, RunExperimentOptions, record_cycle_plan,
    run_admitted_experiment, run_exploratory_probe, run_exploratory_probe_with_launch_hook,
    serve_colab_once,
};
use exactory_core::fs_atomic::compute_sha256_hex;
use exactory_core::gates::{GateDecision, ToolAction, evaluate_pre_tool_gate};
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
    ArtifactRef, ResearchStore, SEALED_PROBE_MARKER_FILE_NAME, compute_canonical_digest,
    encode_canonical_json,
};
use serde_json::{Value, json};
use tempfile::tempdir;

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
            "slug": "round12-ws",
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
        "title": "Round 12 target",
        "area": "math.CO",
        "statement": statement,
        "resolution_criteria": "Prove the stated property for every integer n >= 1 or exhibit a finite counterexample.",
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
    rev = set_review_budget(ws, Some(100), "round12", rev, "p-bud")?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = record_route_probe(
        ws,
        json!({
            "id": "probe-openai",
            "route_id": "route-openai",
            "status": "completed",
            "allowed_control": "allow-r12",
            "evidence_control": "evid-r12",
            "observed_text": "allow-r12 evid-r12",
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
            "scope": {"kind": "named", "name": "round12_regression"}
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

    let is_ckpt = spec.target_id.starts_with("checkpoint-");
    let mut out_payload = json!({
        "decision": "approve",
        "objective_id": objective_id,
        "contract_digest": spec.contract_digest,
        "target_id": spec.target_id,
        "packet_sha256": pkt_sha,
        "blocking_objections": [],
        "findings": {"openness": {"outcome": "supported_open"}}
    });
    if is_ckpt && let Some(map) = out_payload.as_object_mut() {
        map.insert("checkpoint_sha256".into(), json!(pkt_sha));
        if let Some(ft) = pkt
            .pointer("/packet/result_candidate/formal_target")
            .filter(|v| !v.is_null())
            && let Some(dig) = ft.get("formal_target_digest").and_then(Value::as_str)
        {
            map.insert(
                "formal_correspondence".into(),
                json!({
                    "approved": true,
                    "formal_target_digest": dig,
                    "assumption_ids": ft.get("assumption_ids").cloned().unwrap_or_else(|| json!([]))
                }),
            );
        }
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
    if is_ckpt && let Some(map) = ctx_obj.as_object_mut() {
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

fn write_minimal_lean_step_inputs(
    step_dir: &Path,
    claim_stmt: &str,
    assumption_ids: &[&str],
) -> Result<Value, Box<dyn Error>> {
    fs::create_dir_all(step_dir)?;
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
    let ft = json!({
        "module": "Main",
        "declaration": "verified_prop",
        "proposition": "∀ n : Nat, n ≥ 1 → n + 0 = n",
        "claim_statement": claim_stmt,
        "assumption_ids": assumption_ids
    });
    fs::write(
        step_dir.join(LEAN_FORMAL_TARGET_FILE_NAME),
        serde_json::to_vec(&ft)?,
    )?;
    Ok(ft)
}

fn build_valid_single_page_pdf_bytes() -> Vec<u8> {
    let objs = [
        b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".as_slice(),
        b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n".as_slice(),
        b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>\nendobj\n".as_slice(),
    ];
    let mut buf = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::with_capacity(objs.len());
    for obj in objs {
        offsets.push(buf.len());
        buf.extend_from_slice(obj);
    }
    let xref_off = buf.len();
    buf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
    for off in offsets {
        buf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    buf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_off}\n%%EOF\n",
            objs.len() + 1
        )
        .as_bytes(),
    );
    buf
}

fn create_colab_job(
    sync_root: &Path,
    job_id: &str,
    admission_id: &str,
    script_code: &str,
) -> Result<String, Box<dyn Error>> {
    let job_dir = sync_root.join("jobs").join(job_id);
    fs::create_dir_all(&job_dir)?;
    let script_bytes = script_code.as_bytes();
    let script_sha = compute_sha256_hex(script_bytes);
    fs::write(job_dir.join("run.py"), script_bytes)?;
    let cfg = json!({
        "admission_id": admission_id,
        "cycle_id": "cyc-1",
        "script": "run.py",
        "interpreter": "python3",
        "timeout_seconds": 30,
        "seed": 1,
        "declared_outputs": [],
        "files": [{"path": "run.py", "sha256": script_sha, "size": script_bytes.len()}]
    });
    let cfg_sha = compute_canonical_digest(&cfg)?;
    let job_doc = json!({
        "schema_version": 2,
        "job_id": job_id,
        "admission_id": admission_id,
        "config_sha256": cfg_sha,
        "config": cfg,
    });
    let job_sha = compute_canonical_digest(&job_doc)?;
    let job_bytes = encode_canonical_json(&job_doc)?;
    fs::write(job_dir.join("job.json"), job_bytes.as_bytes())?;
    fs::write(job_dir.join("READY"), job_sha.as_bytes())?;
    Ok(job_sha)
}

// =========================================================================
// 1. P0-1: Inconsistent verifier registry standing or execution_id on a
//    simulated verification MUST be rejected across accept, audit, complete,
//    and deliver-attempt, and conflicting pre-existing store-pinned
//    native_step_verification records MUST be rejected on delivery.
// =========================================================================
#[tokio::test]
async fn round12_p0_1_registry_standing_and_execution_id_disagreement_rejected_everywhere()
-> TestResult {
    let td = tempdir()?;
    let verifier_td = tempdir()?;
    let verifier_dir = verifier_td.path().join("verifier");
    let ws = td.path().join("ws");
    let stmt =
        "For every positive integer n >= 1, the right additive identity n + 0 = n holds in Nat.";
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
    let read_cmd = |cmd: &'static str| {
        execute_search_command_in_verifier_dir(
            &attack_root,
            &SearchCommandRequest {
                command: cmd,
                target: None,
                spec: json!({}),
                workspace_root: Some(&ws),
                expected_revision: None,
                request_id: None,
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
        json!({"session_id": "antigravity:r12-p01", "focus_request_id": "f-r12-p01"}),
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

    // Run real simulated Lake verification so result.json and verification-receipt.json are
    // internally consistent with verifier_standing = "simulated_non_production".
    let sim_dir = attack_root.join("n-root/deterministic/step-sim");
    fs::create_dir_all(&sim_dir)?;
    fs::write(
        sim_dir.join("axioms-check.lean"),
        b"import Main\n#print axioms Main.r12_sim\n",
    )?;
    let sim_ft = json!({
        "module": "Main",
        "declaration": "Main.r12_sim",
        "proposition": "∀ n : Nat, n ≥ 1 → n + 0 = n",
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
        b"#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 'Lake version 5.0 (Lean version 4.37.0)'; exit 0; fi\nif [ \"$1\" = \"build\" ]; then echo 'ok'; exit 0; fi\nif [ \"$1\" = \"env\" ]; then\n  case \"$3\" in\n    *exactory_target_check_*.lean) decl=\"$(basename \"$3\" .lean)\"; echo \"'$decl' depends on axioms: [propext, Quot.sound]\"; exit 0 ;;\n    *) echo \"'Main.r12_sim' depends on axioms: [propext, Quot.sound]\"; exit 0 ;;\n  esac\nfi\nexit 1\n",
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&fake_lake, fs::Permissions::from_mode(0o755))?;
    }
    let sim_res = verify_attack_step_with_simulated_lake_in_verifier_dir(
        &attack_root,
        "n-root",
        "step-sim",
        StepVerifyKind::Lean,
        &fake_lake.to_string_lossy(),
        Some(&verifier_dir),
    )
    .await?;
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
            "formal_target": sim_ft,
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

    let reg_path = attack_root
        .join(".search/verified-steps")
        .join(format!("{sim_rcpt_sha}.json"));
    let orig_reg_bytes = fs::read(&reg_path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&reg_path, fs::Permissions::from_mode(0o644))?;
    }

    // Independently mutate ONLY verifier_standing and ONLY execution_id in the registry while
    // keeping result.json, verification-receipt.json, and all digests byte-identical!
    for (label, field, new_val) in [
        (
            "registry_standing_mutated",
            "verifier_standing",
            STEP_VERIFIER_STANDING_PRODUCTION,
        ),
        (
            "registry_execution_id_mutated",
            "execution_id",
            "forged-exec-id-mismatch",
        ),
    ] {
        let mut mutated: Value = serde_json::from_slice(&orig_reg_bytes)?;
        mutated[field] = json!(new_val);
        fs::write(&reg_path, serde_json::to_vec(&mutated)?)?;
        let acc_err = run(
            "accept",
            Some(&ck_sim_id),
            json!({"outcome": "proof", "classification": "analytical", "standard": "lean-kernel", "dependency_ids": []}),
            rev,
            &format!("acc-{label}"),
        )
        .err()
        .ok_or_else(|| format!("{label}: accept must refuse inconsistent registry"))?;
        assert!(
            acc_err
                .to_string()
                .contains("evidence_verifier_record_mismatch")
                || acc_err
                    .to_string()
                    .contains("evidence_verifier_unauthenticated"),
            "{label}: unexpected accept error: {acc_err}"
        );
    }
    fs::write(&reg_path, &orig_reg_bytes)?;

    // Now test post-accept registry mutation across audit, complete, and deliver-attempt using a
    // REAL production Lean 4 step, plus conflicting pre-existing store-pinned native_step_verification!
    let prod_dir = attack_root.join("n-root/deterministic/step-prod");
    let prod_ft = write_minimal_lean_step_inputs(&prod_dir, stmt, &[])?;
    let prod_res = verify_attack_step_in_verifier_dir(
        &attack_root,
        "n-root",
        "step-prod",
        StepVerifyKind::Lean,
        Some(&verifier_dir),
    )
    .await?;
    let prod_rcpt_sha = prod_res["receipt_sha256"]
        .as_str()
        .ok_or("prod_rcpt")?
        .to_string();
    let prod_res_sha = compute_sha256_hex(&fs::read(prod_dir.join("result.json"))?);
    let ck_prod = run(
        "checkpoint",
        Some(&nid),
        json!({
            "kind": "proof",
            "standard": "lean-kernel",
            "obligation_id": "obligation-000001",
            "claim": claim_root,
            "formal_target": prod_ft,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [prod_res_sha]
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

    // Mutate execution_id in .search/verified-steps/<prod_rcpt_sha>.json -> audit, complete, and deliver-attempt MUST fail!
    let prod_reg_path = attack_root
        .join(".search/verified-steps")
        .join(format!("{prod_rcpt_sha}.json"));
    let orig_prod_reg = fs::read(&prod_reg_path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&prod_reg_path, fs::Permissions::from_mode(0o644))?;
    }
    let mut bad_prod_reg: Value = serde_json::from_slice(&orig_prod_reg)?;
    bad_prod_reg["execution_id"] = json!("tampered-exec-id");
    fs::write(&prod_reg_path, serde_json::to_vec(&bad_prod_reg)?)?;

    let audit_bad = read_cmd("audit")?;
    assert_eq!(
        audit_bad["ok"],
        json!(false),
        "audit must fail on registry execution_id mutation: {audit_bad}"
    );
    assert!(
        run(
            "complete",
            None,
            json!({"outcome": "proof", "acceptance_ids": [acc_prod_id.clone()], "deliverables": ["proof.tex"]}),
            rev,
            "comp-bad"
        )
        .is_err(),
        "complete must refuse mutated verifier registry"
    );
    assert!(
        run(
            "deliver-attempt",
            None,
            json!({"workspace": ws.to_string_lossy()}),
            rev,
            "del-bad"
        )
        .is_err(),
        "deliver-attempt must refuse mutated verifier registry"
    );
    fs::write(&prod_reg_path, &orig_prod_reg)?;

    // Seed a conflicting pre-existing native_step_verification in store-v2.json -> deliver-attempt MUST reject!
    let canon_root = fs::canonicalize(&attack_root)?
        .to_string_lossy()
        .into_owned();
    let step_key = compute_canonical_digest(&json!({
        "attack_root": canon_root,
        "objective_id": "objective-000001",
        "receipt_sha256": prod_rcpt_sha
    }))?;
    let mut conflicting_rec: Value = serde_json::from_slice(&orig_prod_reg)?;
    conflicting_rec["execution_id"] = json!("conflicting-store-exec-id");
    let store = ResearchStore::open(&ws, false)?;
    let _ = store.mutate_serialized("test.seed_conflict", json!({}), "seed-conf", |tx, _| {
        tx.put_record(
            "native_step_verification",
            &step_key,
            conflicting_rec.clone(),
        )?;
        Ok(json!({}))
    })?;
    let conf_err = run(
        "deliver-attempt",
        None,
        json!({"workspace": ws.to_string_lossy()}),
        rev,
        "del-conflict",
    )
    .err()
    .ok_or("conflicting pre-existing native_step_verification must fail delivery")?;
    assert!(
        conf_err
            .to_string()
            .contains("evidence_verifier_record_conflict"),
        "expected evidence_verifier_record_conflict, got: {conf_err}"
    );
    Ok(())
}

// =========================================================================
// 2. P0-2: Real production Lean 4 end-to-end authenticated issuance passes
//    through accept/complete/delivery/formally_checked, while forged records
//    in .search/verified-steps/ or store-v2.json and verifier-key access in
//    GuardAttackFiles are all refused.
// =========================================================================
#[tokio::test]
async fn round12_p0_2_real_lean4_authenticated_issuance_and_forged_record_refusal() -> TestResult {
    let td = tempdir()?;
    let verifier_td = tempdir()?;
    let verifier_dir = verifier_td.path().join("verifier");
    let ws = td.path().join("ws");
    let stmt =
        "For every positive integer n >= 1, the right additive identity n + 0 = n holds in Nat.";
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

    let contract = build_contract("n-prod", stmt, "lean-kernel", &[]);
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
        json!({"session_id": "antigravity:r12-p02", "focus_request_id": "f-r12-p02"}),
        rev,
        "foc",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let prop = run(
        "propose",
        None,
        build_proposal("formal", "n-prod", claim_root.clone()),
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

    // Real production Lean 4 step verification under isolated OS sandbox authority dir.
    let step_dir = attack_root.join("n-prod/deterministic/step-lean");
    let prod_ft = write_minimal_lean_step_inputs(&step_dir, stmt, &[])?;
    let lean_out = verify_attack_step_in_verifier_dir(
        &attack_root,
        "n-prod",
        "step-lean",
        StepVerifyKind::Lean,
        Some(&verifier_dir),
    )
    .await?;
    assert_eq!(lean_out["status"], json!("pass"));
    assert_eq!(
        lean_out["verifier_standing"],
        json!(STEP_VERIFIER_STANDING_PRODUCTION)
    );
    assert_eq!(lean_out["axiom_check_status"], json!("passed_zero_axioms"));
    let rcpt = &lean_out["verification_receipt"];
    assert!(
        rcpt["toolchain"]["lake_version"]
            .as_str()
            .is_some_and(|v| v.contains("Lake version ")),
        "expected Lake version bound in receipt: {rcpt}"
    );
    assert!(
        rcpt["toolchain"]["lean_version"]
            .as_str()
            .is_some_and(|v| v.contains("Lean (version ")),
        "expected Lean version bound in receipt: {rcpt}"
    );
    assert_eq!(
        rcpt["toolchain"]["program_sha256"].as_str().map(str::len),
        Some(64)
    );
    assert_eq!(
        rcpt["toolchain"]["lean_program_sha256"]
            .as_str()
            .map(str::len),
        Some(64)
    );
    assert_eq!(
        rcpt["toolchain"]["verifier_isolation"],
        json!("os_filesystem_sandbox")
    );
    assert_eq!(
        rcpt["toolchain"]["verifier_binary_sha256"]
            .as_str()
            .map(str::len),
        Some(64)
    );
    let receipt_sha = lean_out["receipt_sha256"]
        .as_str()
        .ok_or("receipt_sha")?
        .to_string();
    let reg_doc: Value = serde_json::from_slice(&fs::read(
        attack_root
            .join(".search/verified-steps")
            .join(format!("{receipt_sha}.json")),
    )?)?;
    assert_eq!(
        reg_doc["issuance_mac_sha256"].as_str().map(str::len),
        Some(64)
    );

    // Confirm authoritative external host verifier ledger entry exists in isolated verifier_dir outside attack_root & ws.
    let canon_root = fs::canonicalize(&attack_root)?
        .to_string_lossy()
        .into_owned();
    let ledger_key = compute_canonical_digest(&json!({
        "attack_root_canonical": canon_root,
        "receipt_sha256": receipt_sha,
    }))?;
    let ledger_path = verifier_dir
        .join("verified-steps")
        .join(format!("{ledger_key}.json"));
    assert!(
        ledger_path.is_file(),
        "external host verifier ledger must exist at {}",
        ledger_path.display()
    );

    // Full end-to-end checkpoint -> attested review -> accept -> complete -> deliver -> formally_checked!
    let ev_sha = compute_sha256_hex(&fs::read(step_dir.join("result.json"))?);
    let ck = run(
        "checkpoint",
        Some(&nid),
        json!({
            "kind": "proof",
            "standard": "lean-kernel",
            "obligation_id": "obligation-000001",
            "claim": claim_root,
            "formal_target": prod_ft,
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
    let _ = record_attested_review(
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
    rev = run(
        "complete",
        None,
        json!({"outcome": "proof", "acceptance_ids": [acc_id.clone()], "deliverables": ["proof.tex"]}),
        rev,
        "comp",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = run(
        "deliver-closure",
        None,
        json!({"workspace": ws.to_string_lossy()}),
        rev,
        "del-clo",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let del = run(
        "deliver-attempt",
        None,
        json!({"workspace": ws.to_string_lossy()}),
        rev,
        "del-att",
    )?;
    assert_eq!(
        del["result"]["state"]["root_resolution_outcome"],
        json!("proof")
    );

    let store = ResearchStore::open(&ws, false)?;
    let artifacts = store.build_artifact_store();
    let snap = store.load_snapshot()?;
    let aux_claim = json!([{
        "id": "aux-prod-lean",
        "statement": stmt,
        "strength_class": "strong_local",
        "weakest_sufficient": {"statement": stmt, "surplus_justification": null},
        "support_ref": {"kind": "result", "id": acc_id},
        "verification_standing": "formally_checked",
        "falsification_audit": null
    }]);
    validate_auxiliary_claims_in_verifier_dir(&aux_claim, &snap, &artifacts, Some(&verifier_dir))?;

    // Negative control: forged native_step_verification with bogus MAC in store-v2.json is refused!
    let forged_rcpt = "1".repeat(64);
    let forged_sv_key = compute_canonical_digest(&json!({
        "attack_root": "/tmp/forged-r12",
        "objective_id": "obj-forged",
        "receipt_sha256": forged_rcpt
    }))?;
    let mut forged_rec = reg_doc.clone();
    forged_rec["attack_root"] = json!("/tmp/forged-r12");
    forged_rec["attack_root_canonical"] = json!("/tmp/forged-r12");
    forged_rec["objective_id"] = json!("obj-forged");
    forged_rec["receipt_sha256"] = json!(forged_rcpt);
    forged_rec["result_sha256"] = json!(forged_rcpt);
    forged_rec["issuance_mac_sha256"] = json!("2".repeat(64));
    let forged_direct_stmt = "∀ n : Nat, n ≥ 1 → n + 0 = n";
    let forged_direct_ft = json!({
        "outcome": "proof",
        "module": "Main",
        "declaration": "verified_prop",
        "proposition": forged_direct_stmt,
        "claim_statement": forged_direct_stmt,
        "assumption_ids": []
    });
    let forged_na_doc = json!({
        "id": "na-forged-r12",
        "attack_root": "/tmp/forged-r12",
        "objective_id": "obj-forged",
        "acceptances": [{
            "id": "acc-forged-r12",
            "status": "accepted",
            "standard": "lean-kernel",
            "outcome": "proof",
            "claim": forged_direct_stmt,
            "formal_target": forged_direct_ft,
            "isolation_assurance_tier": "harness_constructed_http_wire",
            "independence_standing": "cross_family_attested",
            "axiom_check_status": "passed_zero_axioms",
            "verified_step_evidence": {
                "schema_version": 1,
                "entries": [{
                    "step": "step-lean",
                    "kind": "lean",
                    "status": "pass",
                    "exit_code": 0,
                    "result_sha256": forged_rcpt,
                    "receipt_sha256": forged_rcpt,
                    "axiom_check_status": "passed_zero_axioms"
                }]
            }
        }]
    });
    let forged_na_dig = compute_canonical_digest(&forged_na_doc)?;
    let forged_cur_key = compute_canonical_digest(&json!({
        "attack_root": "/tmp/forged-r12",
        "objective_id": "obj-forged"
    }))?;
    let _ = store.mutate_serialized("test.seed_forged_sv", json!({}), "fsv", |tx, _| {
        tx.put_record("native_step_verification", &forged_sv_key, forged_rec)?;
        tx.put_record("native_attempt", &forged_na_dig, forged_na_doc.clone())?;
        tx.put_record(
            "native_attempt_current",
            &forged_cur_key,
            json!({
                "attack_root": "/tmp/forged-r12",
                "objective_id": "obj-forged",
                "native_attempt_digest": forged_na_dig,
                "summary_policy_version": 2
            }),
        )?;
        Ok(json!({}))
    })?;
    let snap_forged = store.load_snapshot()?;
    let forged_aux = json!([{
        "id": "aux-forged",
        "statement": forged_direct_stmt,
        "strength_class": "strong_local",
        "weakest_sufficient": {"statement": forged_direct_stmt, "surplus_justification": null},
        "support_ref": {"kind": "result", "id": forged_na_dig},
        "verification_standing": "formally_checked",
        "falsification_audit": null
    }]);
    let forged_err = validate_auxiliary_claims_in_verifier_dir(
        &forged_aux,
        &snap_forged,
        &artifacts,
        Some(&verifier_dir),
    )
    .err()
    .ok_or("forged store-pinned native_step_verification must be refused")?;
    assert!(
        forged_err
            .to_string()
            .contains("evidence_verifier_unauthenticated"),
        "expected evidence_verifier_unauthenticated, got: {forged_err}"
    );

    // GuardAttackFiles defense-in-depth blocks direct reads/writes/shell access to verifier key & env overrides!
    let key_path = verifier_dir.join("verifier-key-v1.bin");
    for action in [
        ToolAction::ReadFile {
            path: key_path.clone(),
        },
        ToolAction::WriteFile {
            path: key_path.clone(),
        },
        ToolAction::DeleteFile {
            path: key_path.clone(),
        },
        ToolAction::RunCommand {
            command: format!("cat {}", key_path.display()),
        },
        ToolAction::RunCommand {
            command: "ELAN_HOME=/tmp/fake lake --version".into(),
        },
        ToolAction::RunCommand {
            command: "XDG_STATE_HOME=/tmp/fake exactory math search status".into(),
        },
    ] {
        let dec = evaluate_pre_tool_gate(&attack_root, &action);
        assert!(
            matches!(dec, GateDecision::Deny { .. }),
            "GuardAttackFiles must deny verifier key / env override action {action:?}, got {dec:?}"
        );
    }
    Ok(())
}

// =========================================================================
// 3. P1-1: Counterexample assumption semantics in BOTH directions (exact
//    equality required) vs proof subset containment across attempt recording
//    and live readiness.
// =========================================================================
#[test]
fn round12_p1_1_counterexample_assumptions_both_directions_and_proof_contrast() -> TestResult {
    let cases = [
        (
            "uncond_cex_on_cond_parent",
            &["A1"][..],
            &[][..],
            "counterexample",
            false,
        ),
        (
            "cond_cex_on_uncond_parent",
            &[][..],
            &["A1"][..],
            "counterexample",
            false,
        ),
        (
            "exact_cex_on_cond_parent",
            &["A1"][..],
            &["A1"][..],
            "counterexample",
            true,
        ),
        (
            "uncond_proof_on_cond_parent",
            &["A1"][..],
            &[][..],
            "proof",
            true,
        ),
        (
            "cond_proof_on_uncond_parent",
            &[][..],
            &["A1"][..],
            "proof",
            false,
        ),
    ];

    for (label, parent_assumptions, native_assumptions, outcome, should_resolve) in cases {
        let td = tempdir()?;
        let ws = td.path().join("ws");
        let stmt = format!("For every n >= 1, property P_{label}(n) holds.");
        let mut ws_rev = init_problem_with_openai_route(&ws, &stmt, Some(parent_assumptions))?;
        let att_dir = td.path().join(format!("att-{label}"));
        seed_study_blobs(&att_dir)?;
        let run_t = |cmd: &str, tgt: Option<&str>, spec: Value, rev: Option<u64>, req: &str| {
            execute_search_command(
                &att_dir,
                &SearchCommandRequest {
                    command: cmd,
                    target: tgt,
                    spec,
                    workspace_root: Some(&ws),
                    expected_revision: rev,
                    request_id: Some(req),
                    is_check: false,
                },
            )
        };
        let contract = build_contract("n-root", &stmt, "reviewed", native_assumptions);
        let init_r = run_t("init", None, contract, None, "r12-init")?;
        let mut trev = init_r["revision"].as_u64().ok_or("trev")?;
        let cdig = init_r["result"]["contract_digest"]
            .as_str()
            .ok_or("cdig")?
            .to_string();
        let root_claim = json!({
            "statement": stmt,
            "quantifiers": ["forall n >= 1"],
            "assumption_ids": native_assumptions,
            "proof_policy": "reviewed",
            "scope": {"kind": "named", "name": "round12_regression"}
        });
        let prop_r = run_t(
            "propose",
            None,
            build_proposal("direct", "n-root", root_claim.clone()),
            Some(trev),
            "r12-prop",
        )?;
        trev = prop_r["revision"].as_u64().ok_or("trev")?;
        let pid = prop_r["result"]["proposal_id"]
            .as_str()
            .ok_or("pid")?
            .to_string();
        let _ = record_attested_review(
            &att_dir,
            &ws,
            &mut ws_rev,
            &mut trev,
            &AttestedReviewSpec {
                asg_id: "asg-r12-prop",
                run_id: "run-r12-prop",
                review_role: "proposal",
                target_id: &pid,
                contract_digest: &cdig,
            },
        )?;
        let adm_r = run_t("admit", Some(&pid), json!({}), Some(trev), "r12-adm")?;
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
            "r12-beg",
        )?["revision"]
            .as_u64()
            .ok_or("trev")?;
        let ev_dir = att_dir.join("n-root/deterministic/step-r12");
        fs::create_dir_all(&ev_dir)?;
        let ev_log = b"reviewed step ok\n";
        fs::write(ev_dir.join("inspection.log"), ev_log)?;
        let ev_bytes = serde_json::to_vec(&json!({
            "step": "step-r12",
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
                "outcome": outcome,
                "standard": "reviewed",
                "obligation_id": "obligation-000001",
                "claim": root_claim,
                "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
                "evidence_digests": [ev_sha]
            }),
            Some(trev),
            "r12-ckpt",
        )?;
        trev = ck_r["revision"].as_u64().ok_or("trev")?;
        let cid = ck_r["result"]["checkpoint_id"]
            .as_str()
            .ok_or("cid")?
            .to_string();
        let _ = record_attested_review(
            &att_dir,
            &ws,
            &mut ws_rev,
            &mut trev,
            &AttestedReviewSpec {
                asg_id: "asg-r12-ckpt",
                run_id: "run-r12-ckpt",
                review_role: "result",
                target_id: &cid,
                contract_digest: &cdig,
            },
        )?;
        trev = run_t(
            "accept",
            Some(&cid),
            json!({"outcome": outcome, "classification": "analytical", "standard": "reviewed", "dependency_ids": []}),
            Some(trev),
            "r12-acc",
        )?["revision"]
            .as_u64()
            .ok_or("trev")?;
        let del = run_t(
            "deliver-attempt",
            None,
            json!({"workspace": ws.to_string_lossy()}),
            Some(trev),
            "r12-del",
        )?;
        let dig = del["result"]["native_attempt_digest"]
            .as_str()
            .ok_or("dig")?
            .to_string();
        ws_rev = ResearchStore::open(&ws, false)?.load_snapshot()?.revision;

        let attempt_res = record_problem_attempt(
            &ws,
            json!({
                "id": "pa-1",
                "statement_id": "stmt-1",
                "kind": "solver",
                "solver": {"native_attempt_digest": dig, "applicability": "direct"},
                "outcomes": {"resolved": true, "footholds": [], "unresolved": [], "obstructions": []},
                "proportion": {"extension_reason": null}
            }),
            ws_rev,
            "pa-1",
        );
        if should_resolve {
            attempt_res
                .map_err(|e| format!("{label}: expected resolution to succeed, got: {e}"))?;
            let readiness = assess_problem_post_readiness(&ws)?;
            let has_resolved_blocker = readiness["obligations"].as_array().is_some_and(|a| {
                a.iter()
                    .any(|b| b["code"] == json!("problem_attempt_resolved"))
            });
            assert!(
                has_resolved_blocker,
                "{label}: live readiness must emit problem_attempt_resolved: {readiness}"
            );
        } else {
            let err = attempt_res
                .err()
                .ok_or_else(|| format!("{label}: expected assumption mismatch refusal"))?;
            assert!(
                err.to_string()
                    .contains("problem_attempt_assumption_mismatch"),
                "{label}: expected problem_attempt_assumption_mismatch, got: {err}"
            );
            // Record as unresolved and confirm live readiness does NOT falsely emit problem_attempt_resolved!
            let _ = record_problem_attempt(
                &ws,
                json!({
                    "id": "pa-unres",
                    "statement_id": "stmt-1",
                    "kind": "solver",
                    "solver": {"native_attempt_digest": dig, "applicability": "direct"},
                    "outcomes": {"resolved": false, "footholds": [], "unresolved": [{"description": "assumptions differ"}], "obstructions": []},
                    "proportion": {"extension_reason": null}
                }),
                ws_rev,
                "pa-unres",
            )?;
            let readiness = assess_problem_post_readiness(&ws)?;
            let has_resolved_blocker = readiness["obligations"].as_array().is_some_and(|a| {
                a.iter()
                    .any(|b| b["code"] == json!("problem_attempt_resolved"))
            });
            assert!(
                !has_resolved_blocker,
                "{label}: live readiness must NOT emit problem_attempt_resolved when assumptions mismatch: {readiness}"
            );
        }
    }
    Ok(())
}

// =========================================================================
// 4. P1-2: Identical valid CAS bytes behind a symlinked CAS ancestor MUST
//    fail closed across bare SHA-256, typed ArtifactRef, AND checkpoint
//    evidence_artifacts.
// =========================================================================
#[cfg(unix)]
#[test]
fn round12_p1_2_symlinked_cas_ancestor_refused_across_all_representations() -> TestResult {
    use std::os::unix::fs::symlink;

    let td = tempdir()?;
    let ws = td.path().join("ws");
    let _ = init_study_workspace(&ws, "r12-p12", None)?;
    let store = ResearchStore::open(&ws, false)?;
    let artifacts = store.build_artifact_store();
    let payload = b"{\"metric\": 0.99}\n";
    let aref = artifacts.put_bytes(payload, "application/json")?;

    let mut rev = store.load_snapshot()?.revision;
    rev = record_cycle(&ws, json!({"id": "cyc-1", "hypothesis": "H"}), rev, "c1")?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = record_execution_result(
        &ws,
        json!({
            "id": "exec-1",
            "cycle_id": "cyc-1",
            "status": "completed",
            "exit_code": 0,
            "ok": true,
            "origin": {"kind": "imported"},
            "outputs": {"out": aref}
        }),
        rev,
        "e1",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Copy real objects dir outside workspace and replace research/sources/objects with a symlink!
    let external_objects = td.path().join("external-objects");
    fs::create_dir_all(&external_objects)?;
    fs::copy(
        ws.join("research/sources/objects").join(&aref.sha256),
        external_objects.join(&aref.sha256),
    )?;
    fs::remove_dir_all(ws.join("research/sources/objects"))?;
    symlink(&external_objects, ws.join("research/sources/objects"))?;

    // (1) Bare SHA-256 verification fails!
    assert!(artifacts.verify_digest(&aref.sha256).is_err());
    assert!(artifacts.read_verified_digest(&aref.sha256).is_err());

    // (2) Typed ArtifactRef verification fails across read_verified and verify_any!
    assert!(artifacts.read_verified(&aref).is_err());
    assert!(artifacts.verify_any(&aref).is_err());

    // (3) Checkpoint with evidence_artifacts carrying the typed ArtifactRef fails!
    rev = record_cycle_assessment(
        &ws,
        json!({
            "id": "asmt-ok",
            "cycle_id": "cyc-1",
            "disposition": "supported",
            "execution_ids": ["exec-1"],
            "result": {"ok": true}
        }),
        rev,
        "a1",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    assert!(
        record_checkpoint(
            &ws,
            json!({
                "id": "cp-sym-ev",
                "cycle_id": "cyc-1",
                "status": "valid",
                "assessment_id": "asmt-ok",
                "evidence_artifacts": [aref]
            }),
            rev,
            "cp-sym"
        )
        .is_err(),
        "checkpoint evidence_artifacts must reject symlinked CAS ancestor"
    );

    // Also test symlinked research/sources ancestor!
    let external_sources = td.path().join("external-sources");
    fs::create_dir_all(external_sources.join("objects"))?;
    fs::copy(
        external_objects.join(&aref.sha256),
        external_sources.join("objects").join(&aref.sha256),
    )?;
    fs::remove_dir_all(ws.join("research/sources"))?;
    symlink(&external_sources, ws.join("research/sources"))?;
    assert!(artifacts.verify_digest(&aref.sha256).is_err());
    assert!(artifacts.read_verified(&aref).is_err());
    assert!(artifacts.verify_any(&aref).is_err());
    Ok(())
}

// =========================================================================
// 5. P1-3 & P2-4: Result evidence MUST require resolved output bytes before
//    locator checks, enforce kind=="result" mandatory fields, emit
//    result_evidence_mismatch, and validate PDF page bounds via pdfinfo.
// =========================================================================
#[test]
fn round12_p1_3_p2_4_result_evidence_requires_bytes_and_pdfinfo_page_bounds() -> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws");
    let _ = init_study_workspace(&ws, "r12-p13", None)?;
    let store = ResearchStore::open(&ws, false)?;
    let artifacts = store.build_artifact_store();
    let mut rev = store.load_snapshot()?.revision;

    let valid_pdf = build_valid_single_page_pdf_bytes();
    let pdf_ref = artifacts.put_bytes(&valid_pdf, "application/pdf")?;
    let corrupt_pdf_ref =
        artifacts.put_bytes(b"%PDF-1.4\nnot-a-valid-xref\n", "application/pdf")?;
    let json_ref = artifacts.put_bytes(b"{\"x\": 1}\n", "application/json")?;

    rev = record_cycle(&ws, json!({"id": "cyc-1", "hypothesis": "H"}), rev, "c1")?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = record_execution_result(
        &ws,
        json!({
            "id": "exec-ok",
            "cycle_id": "cyc-1",
            "status": "completed",
            "exit_code": 0,
            "ok": true,
            "origin": {"kind": "imported"},
            "outputs": {
                "json_out": json_ref,
                "pdf_out": pdf_ref,
                "bad_pdf_out": corrupt_pdf_ref
            }
        }),
        rev,
        "e1",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    let bad_items = [
        (
            "locator_without_resolved_bytes",
            json!({"execution_id": "exec-ok", "locator": {"kind": "json", "pointer": "/x", "value": 1}}),
        ),
        (
            "result_kind_missing_output_artifact_locator",
            json!({"kind": "result", "execution_id": "exec-ok", "metric": 0.9}),
        ),
        (
            "pdf_page_index_out_of_bounds",
            json!({
                "kind": "result",
                "execution_id": "exec-ok",
                "output_id": "pdf_out",
                "artifact": pdf_ref,
                "locator": {"kind": "pdf", "page_index": 1, "printed_page": "2", "region": [0.0, 0.0, 1.0, 1.0]}
            }),
        ),
        (
            "pdf_corrupt_bytes_rejected_by_pdfinfo",
            json!({
                "kind": "result",
                "execution_id": "exec-ok",
                "output_id": "bad_pdf_out",
                "artifact": corrupt_pdf_ref,
                "locator": {"kind": "pdf", "page_index": 0, "printed_page": "1", "region": [0.0, 0.0, 1.0, 1.0]}
            }),
        ),
    ];

    for (idx, (label, item)) in bad_items.iter().enumerate() {
        let aid = format!("asmt-bad-{idx}");
        rev = record_cycle_assessment(
            &ws,
            json!({
                "id": aid,
                "cycle_id": "cyc-1",
                "disposition": "supported",
                "execution_ids": ["exec-ok"],
                "result": {"statement": "Claim", "evidence": [item]}
            }),
            rev,
            &format!("ab-{idx}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let err = record_checkpoint(
            &ws,
            json!({"id": format!("cp-bad-{idx}"), "cycle_id": "cyc-1", "status": "valid", "assessment_id": aid}),
            rev,
            &format!("cpb-{idx}"),
        )
        .err()
        .ok_or_else(|| format!("{label}: must be rejected"))?;
        assert!(
            err.to_string().contains("result_evidence_mismatch")
                && err
                    .to_string()
                    .contains("checkpoint_assessment_not_positive"),
            "{label}: expected result_evidence_mismatch + checkpoint_assessment_not_positive, got: {err}"
        );
    }

    // Positive control: real 1-page PDF at page_index 0 passes pdfinfo validation!
    rev = record_cycle_assessment(
        &ws,
        json!({
            "id": "asmt-pdf-ok",
            "cycle_id": "cyc-1",
            "disposition": "supported",
            "execution_ids": ["exec-ok"],
            "result": {
                "statement": "Verified figure on page 0.",
                "evidence": [{
                    "kind": "result",
                    "execution_id": "exec-ok",
                    "output_id": "pdf_out",
                    "artifact": pdf_ref,
                    "locator": {"kind": "pdf", "page_index": 0, "printed_page": "1", "region": [0.0, 0.0, 1.0, 1.0]}
                }]
            }
        }),
        rev,
        "a-pdf-ok",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let _ = record_checkpoint(
        &ws,
        json!({"id": "cp-pdf-ok", "cycle_id": "cyc-1", "status": "valid", "assessment_id": "asmt-pdf-ok"}),
        rev,
        "cp-pdf-ok",
    )?;
    assert_eq!(
        evaluate_research_gate(&ws, "verification")?["ready"],
        json!(true)
    );
    Ok(())
}

// =========================================================================
// 6. P1-4: Passed validity_checks MUST require positive membership in a
//    planned validation requirement (empty index, unrelated plan, and
//    contradictory validation+measurement IDs rejected; plan_id==cycle_id
//    and admission.plan_id accepted) with NO unrelated managed observation
//    masking the verification gate!
// =========================================================================
#[test]
fn round12_p1_4_validity_checks_require_positive_planned_validation_membership() -> TestResult {
    let mk_ws = || -> Result<(tempfile::TempDir, ArtifactRef, u64), Box<dyn Error>> {
        let td = tempdir()?;
        let ws = td.path().join("ws");
        let _ = init_study_workspace(&ws, "r12-p14", None)?;
        let store = ResearchStore::open(&ws, false)?;
        let out_ref = store
            .build_artifact_store()
            .put_bytes(b"{\"ok\":true}\n", "application/json")?;
        let mut rev = store.load_snapshot()?.revision;
        rev = record_cycle(&ws, json!({"id": "cyc-1", "hypothesis": "H"}), rev, "c1")?["revision"]
            .as_u64()
            .ok_or("rev")?;
        Ok((td, out_ref, rev))
    };

    // Case 1: Empty requirement index (no cycle_plan, no cycle.requirements) -> REJECTED at assess AND checkpoint!
    {
        let (td, out_ref, mut rev) = mk_ws()?;
        let ws = td.path().join("ws");
        rev = record_execution_result(
            &ws,
            json!({
                "id": "exec-1",
                "cycle_id": "cyc-1",
                "status": "completed",
                "exit_code": 0,
                "ok": true,
                "origin": {"kind": "imported"},
                "outputs": {"check_out": out_ref}
            }),
            rev,
            "e1",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let assess_payload = json!({
            "id": "asmt-empty",
            "cycle_id": "cyc-1",
            "disposition": "supported",
            "execution_ids": ["exec-1"],
            "validity_checks": [{
                "name": "vc-1",
                "passed": true,
                "execution_id": "exec-1",
                "output_id": "check_out"
            }]
        });
        let asmt_err = record_cycle_assessment(&ws, assess_payload.clone(), rev, "a1")
            .err()
            .ok_or("empty requirement index must reject passed validity_check at assess time")?;
        assert!(asmt_err.to_string().contains("validity_evidence_missing"));
        // Even if seeded directly as a legacy record, checkpoint & gate MUST reject!
        let store = ResearchStore::open(&ws, false)?;
        rev = store.mutate("test.seed_asmt", json!({}), rev, "sa1", |tx| {
            tx.put_record("cycle_assessment", "asmt-empty", assess_payload)?;
            Ok(json!({}))
        })?["revision"]
            .as_u64()
            .ok_or("rev")?;
        assert!(
            record_checkpoint(
                &ws,
                json!({"id": "cp-empty", "cycle_id": "cyc-1", "status": "valid", "assessment_id": "asmt-empty"}),
                rev,
                "cp1"
            )
            .is_err(),
            "empty requirement index must reject validity_check credit at checkpoint"
        );
        assert_eq!(
            evaluate_research_gate(&ws, "verification")?["ready"],
            json!(false)
        );
    }

    // Case 2: Unrelated cycle_plan for another cycle cyc-other -> REJECTED!
    {
        let (td, out_ref, mut rev) = mk_ws()?;
        let ws = td.path().join("ws");
        rev = record_cycle(
            &ws,
            json!({"id": "cyc-other", "hypothesis": "Other"}),
            rev,
            "c2",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = record_cycle_plan(
            &ws,
            json!({
                "id": "plan-other",
                "cycle_id": "cyc-other",
                "requirements": [{"id": "req-val", "kind": "validation"}]
            }),
            rev,
            "pl-other",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = record_execution_result(
            &ws,
            json!({
                "id": "exec-1",
                "cycle_id": "cyc-1",
                "status": "completed",
                "exit_code": 0,
                "ok": true,
                "origin": {"kind": "imported"},
                "outputs": {"check_out": {"artifact": out_ref, "requirement_id": "req-val"}}
            }),
            rev,
            "e1",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let assess_payload = json!({
            "id": "asmt-unrel",
            "cycle_id": "cyc-1",
            "disposition": "supported",
            "execution_ids": ["exec-1"],
            "validity_checks": [{
                "name": "vc-1",
                "passed": true,
                "execution_id": "exec-1",
                "output_id": "check_out",
                "requirement_id": "req-val"
            }]
        });
        let asmt_err = record_cycle_assessment(&ws, assess_payload.clone(), rev, "a1")
            .err()
            .ok_or("unrelated cycle_plan must fail at assess time")?;
        assert!(asmt_err.to_string().contains("validity_evidence_missing"));
        let store = ResearchStore::open(&ws, false)?;
        rev = store.mutate("test.seed_asmt", json!({}), rev, "sa2", |tx| {
            tx.put_record("cycle_assessment", "asmt-unrel", assess_payload)?;
            Ok(json!({}))
        })?["revision"]
            .as_u64()
            .ok_or("rev")?;
        assert!(
            record_checkpoint(
                &ws,
                json!({"id": "cp-unrel", "cycle_id": "cyc-1", "status": "valid", "assessment_id": "asmt-unrel"}),
                rev,
                "cp1"
            )
            .is_err(),
            "unrelated cycle_plan must not satisfy validity_check on cyc-1"
        );
        assert_eq!(
            evaluate_research_gate(&ws, "verification")?["ready"],
            json!(false)
        );
    }

    // Case 3: Contradictory requirement ID declared as BOTH validation and measurement -> REJECTED!
    {
        let (td, out_ref, mut rev) = mk_ws()?;
        let ws = td.path().join("ws");
        rev = record_cycle_plan(
            &ws,
            json!({
                "id": "plan-contra",
                "cycle_id": "cyc-1",
                "requirements": [
                    {"id": "req-dup", "kind": "validation"},
                    {"id": "req-dup", "kind": "measurement"}
                ]
            }),
            rev,
            "pl-contra",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = record_execution_result(
            &ws,
            json!({
                "id": "exec-1",
                "cycle_id": "cyc-1",
                "status": "completed",
                "exit_code": 0,
                "ok": true,
                "origin": {"kind": "imported"},
                "outputs": {"check_out": {"artifact": out_ref, "requirement_id": "req-dup"}}
            }),
            rev,
            "e1",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let assess_payload = json!({
            "id": "asmt-contra",
            "cycle_id": "cyc-1",
            "disposition": "supported",
            "execution_ids": ["exec-1"],
            "validity_checks": [{
                "name": "vc-1",
                "passed": true,
                "execution_id": "exec-1",
                "output_id": "check_out",
                "requirement_id": "req-dup"
            }]
        });
        let asmt_err = record_cycle_assessment(&ws, assess_payload.clone(), rev, "a1")
            .err()
            .ok_or("contradictory validation+measurement requirement_id must fail at assess")?;
        assert!(asmt_err.to_string().contains("validity_evidence_missing"));
        let store = ResearchStore::open(&ws, false)?;
        rev = store.mutate("test.seed_asmt", json!({}), rev, "sa3", |tx| {
            tx.put_record("cycle_assessment", "asmt-contra", assess_payload)?;
            Ok(json!({}))
        })?["revision"]
            .as_u64()
            .ok_or("rev")?;
        assert!(
            record_checkpoint(
                &ws,
                json!({"id": "cp-contra", "cycle_id": "cyc-1", "status": "valid", "assessment_id": "asmt-contra"}),
                rev,
                "cp1"
            )
            .is_err(),
            "contradictory validation+measurement requirement_id must be rejected"
        );
    }

    // Case 4 (Positive): Plan owned via plan_id == cycle_id (no explicit cycle_id field on plan) -> ACCEPTED!
    {
        let (td, out_ref, mut rev) = mk_ws()?;
        let ws = td.path().join("ws");
        let store = ResearchStore::open(&ws, false)?;
        rev = store.mutate("test.seed_id_owned_plan", json!({}), rev, "seed-pl", |tx| {
            tx.put_record(
                "cycle_plan",
                "cyc-1",
                json!({
                    "id": "cyc-1",
                    "requirements": [{"id": "req-val-1", "kind": "validation"}]
                }),
            )?;
            Ok(json!({}))
        })?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = record_execution_result(
            &ws,
            json!({
                "id": "exec-1",
                "cycle_id": "cyc-1",
                "status": "completed",
                "exit_code": 0,
                "ok": true,
                "origin": {"kind": "imported"},
                "outputs": {"check_out": {"artifact": out_ref, "requirement_id": "req-val-1"}}
            }),
            rev,
            "e1",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = record_cycle_assessment(
            &ws,
            json!({
                "id": "asmt-pos",
                "cycle_id": "cyc-1",
                "disposition": "supported",
                "execution_ids": ["exec-1"],
                "validity_checks": [{
                    "name": "vc-1",
                    "passed": true,
                    "execution_id": "exec-1",
                    "output_id": "check_out",
                    "requirement_id": "req-val-1"
                }]
            }),
            rev,
            "a1",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let _ = record_checkpoint(
            &ws,
            json!({"id": "cp-pos", "cycle_id": "cyc-1", "status": "valid", "assessment_id": "asmt-pos"}),
            rev,
            "cp1",
        )?;
        assert_eq!(
            evaluate_research_gate(&ws, "verification")?["ready"],
            json!(true)
        );
    }

    // Case 5 (Positive): Plan owned via admission.plan_id -> ACCEPTED!
    {
        let (td, out_ref, mut rev) = mk_ws()?;
        let ws = td.path().join("ws");
        let store = ResearchStore::open(&ws, false)?;
        rev = store.mutate(
            "test.seed_adm_owned_plan",
            json!({}),
            rev,
            "seed-pl2",
            |tx| {
                tx.put_record(
                    "cycle_plan",
                    "plan-linked",
                    json!({
                        "id": "plan-linked",
                        "requirements": [{"id": "req-val-2", "kind": "validation"}]
                    }),
                )?;
                tx.put_record(
                    "execution_admission",
                    "adm-1",
                    json!({
                        "id": "adm-1",
                        "cycle_id": "cyc-1",
                        "plan_id": "plan-linked"
                    }),
                )?;
                Ok(json!({}))
            },
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = record_execution_result(
            &ws,
            json!({
                "id": "exec-1",
                "cycle_id": "cyc-1",
                "status": "completed",
                "exit_code": 0,
                "ok": true,
                "origin": {"kind": "imported"},
                "outputs": {"check_out": {"artifact": out_ref, "requirement_id": "req-val-2"}}
            }),
            rev,
            "e1",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = record_cycle_assessment(
            &ws,
            json!({
                "id": "asmt-pos2",
                "cycle_id": "cyc-1",
                "disposition": "supported",
                "execution_ids": ["exec-1"],
                "validity_checks": [{
                    "name": "vc-2",
                    "passed": true,
                    "execution_id": "exec-1",
                    "output_id": "check_out",
                    "requirement_id": "req-val-2"
                }]
            }),
            rev,
            "a1",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let _ = record_checkpoint(
            &ws,
            json!({"id": "cp-pos2", "cycle_id": "cyc-1", "status": "valid", "assessment_id": "asmt-pos2"}),
            rev,
            "cp1",
        )?;
        assert_eq!(
            evaluate_research_gate(&ws, "verification")?["ready"],
            json!(true)
        );
    }
    Ok(())
}

// =========================================================================
// 7. P1-5: Completion-only probe .sealed marker is written BEFORE launch so
//    even interrupted runs before child execution or before capture cannot
//    escape ordinary ingestion guards!
// =========================================================================
#[tokio::test]
async fn round12_p1_5_completion_only_probe_sealed_before_launch_covers_interrupted_runs()
-> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws");
    let _ = init_study_workspace(&ws, "r12-p15", None)?;
    fs::create_dir_all(ws.join("experiment"))?;
    let script = ws.join("experiment/check.py");
    fs::write(&script, b"print('should not execute')\n")?;

    let ws_clone = ws.clone();
    let res = run_exploratory_probe_with_launch_hook(
        &ws,
        &ProbeOptions {
            id: "probe-prelaunch-interrupt".into(),
            question: "Interrupted completion-only probe".into(),
            script,
            inputs: vec![],
            output_dir: "work".into(),
            timeout_seconds: 15.0,
            observation: "prelaunch".into(),
            cycle_id: Some("cyc-future".into()),
            program_path: Some("experiment/check.py".into()),
            read_outputs: vec![],
            stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
        },
        Some(move || {
            let probe_base = ws_clone.join("research/probes/probe-prelaunch-interrupt");
            let mut found_run_dir = None;
            for entry in
                fs::read_dir(&probe_base).map_err(|e| CoreError::format_io(&probe_base, e))?
            {
                let path = entry
                    .map_err(|e| CoreError::format_io(&probe_base, e))?
                    .path();
                if path.is_dir() {
                    found_run_dir = Some(path);
                }
            }
            let run_dir = found_run_dir
                .ok_or_else(|| CoreError::Validation("missing staged probe run_dir".into()))?;
            if !run_dir.join(SEALED_PROBE_MARKER_FILE_NAME).is_file() {
                return Err(CoreError::Validation(
                    "expected .sealed marker to exist BEFORE child launch".into(),
                ));
            }
            // Simulate partial plaintext artifact written before crash/interruption!
            fs::write(
                run_dir.join("work/partial_secret.json"),
                b"{\"secret\":1}\n",
            )
            .map_err(|e| CoreError::format_io(&run_dir, e))?;
            Err(CoreError::Validation(
                "simulated_prelaunch_interrupt".into(),
            ))
        }),
    )
    .await;
    assert!(
        res.err()
            .is_some_and(|e| e.to_string().contains("simulated_prelaunch_interrupt")),
        "expected simulated prelaunch interrupt"
    );

    // Locate the interrupted run directory and verify ordinary ingestion refuses partial_secret.json!
    let probe_base = ws.join("research/probes/probe-prelaunch-interrupt");
    let run_dir = fs::read_dir(&probe_base)?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| p.is_dir())
        .ok_or("interrupted run_dir")?;
    assert!(run_dir.join(SEALED_PROBE_MARKER_FILE_NAME).is_file());
    let partial_secret = run_dir.join("work/partial_secret.json");
    assert!(partial_secret.is_file());

    let store = ResearchStore::open(&ws, false)?;
    let rev = store.load_snapshot()?.revision;
    let err_put = store
        .build_artifact_store()
        .put_file(&partial_secret, "application/json")
        .err()
        .ok_or("put_file must refuse interrupted .sealed probe artifact")?;
    assert!(err_put.to_string().contains("artifact_sealed"));
    let err_art = record_local_artifact_with_options(
        &ws,
        "art-interrupted",
        &partial_secret,
        "application/json",
        rev,
        "req-art-int",
        false,
    )
    .err()
    .ok_or("record_local_artifact must refuse interrupted .sealed probe artifact")?;
    assert!(err_art.to_string().contains("artifact_sealed"));
    let err_ft = import_fulltext_file_with_options(
        &ws,
        "arxiv:2401.00009v1",
        &partial_secret,
        &FulltextOrigin {
            saved_by: "test".into(),
            obtained_from: "local".into(),
            obtained_at: "2026-12-16T00:00:00Z".into(),
            statement: "test".into(),
        },
        "req-ft-int",
        rev,
        FulltextImportOptions {
            check_only: false,
            ocr: false,
            visual_inspection_required: false,
        },
    )
    .err()
    .ok_or("import_fulltext must refuse interrupted .sealed probe artifact")?;
    assert!(err_ft.to_string().contains("artifact_sealed"));
    Ok(())
}

// =========================================================================
// 8. P1-6: Unified post-launch probe failure accounting records durable
//    failed probe.record for combined capture + missing read_outputs,
//    pumped log integrity tampering, AND unwritable/corrupt artifact store
//    (without fabricating ArtifactRef values)!
// =========================================================================
#[cfg(unix)]
#[tokio::test]
async fn round12_p1_6_unified_post_launch_probe_failure_accounting() -> TestResult {
    use std::os::unix::fs::symlink;

    // Case 1: Combined symlink output capture failure + missing declared read_outputs ->
    // returns Err AND commits durable failed probe.record preserving BOTH diagnostics!
    {
        let td = tempdir()?;
        let ws = td.path().join("ws");
        let _ = init_study_workspace(&ws, "r12-p16-combo", None)?;
        fs::create_dir_all(ws.join("experiment"))?;
        let script = ws.join("experiment/combo.py");
        fs::write(
            &script,
            b"import os\nos.makedirs('work', exist_ok=True)\nos.symlink('/etc/hosts', 'work/bad_link.txt')\nprint('done')\n",
        )?;
        let err = run_exploratory_probe(
            &ws,
            &ProbeOptions {
                id: "probe-combo-fail".into(),
                question: "Combined capture and missing disclosure".into(),
                script,
                inputs: vec![],
                output_dir: "work".into(),
                timeout_seconds: 15.0,
                observation: "combo".into(),
                cycle_id: Some("cyc-1".into()),
                program_path: Some("experiment/combo.py".into()),
                read_outputs: vec!["work/missing_declared.json".into()],
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            },
        )
        .await
        .err()
        .ok_or("combined capture + missing read_output must return Err")?;
        let err_msg = err.to_string();
        assert!(
            err_msg.contains("probe_read_output_missing") || err_msg.contains("symlink"),
            "unexpected combined error: {err_msg}"
        );
        let snap = ResearchStore::open(&ws, false)?.load_snapshot()?;
        let rec = snap
            .get_record("probe", "probe-combo-fail")
            .ok_or("durable failed probe.record must be committed")?;
        assert_eq!(rec["exit_status"], json!("failed"));
        assert!(
            rec["capture_failure"]
                .as_str()
                .is_some_and(|s| s.contains("capture_failure:") || s.contains("symlink")),
            "expected capture_failure string: {rec}"
        );
        assert_eq!(
            rec["missing_read_outputs"],
            json!(["work/missing_declared.json"])
        );
        assert!(
            rec["diagnostics"].as_array().is_some_and(|d| d.len() >= 2),
            "expected both capture and missing_read_outputs diagnostics: {rec}"
        );
    }

    // Case 2: Pumped log integrity failure (tampered stdout during child run) ->
    // returns Err AND commits durable failed probe.record!
    {
        let td = tempdir()?;
        let ws = td.path().join("ws");
        let _ = init_study_workspace(&ws, "r12-p16-log", None)?;
        fs::create_dir_all(ws.join("experiment"))?;
        let script = ws.join("experiment/tamper_log.py");
        fs::write(
            &script,
            b"import os\nprint('original line', flush=True)\nos.unlink('../stdout')\nwith open('../stdout', 'w') as f:\n    f.write('forged replacement\\n')\n",
        )?;
        let err = run_exploratory_probe(
            &ws,
            &ProbeOptions {
                id: "probe-log-tamper".into(),
                question: "Tampered stdout log".into(),
                script,
                inputs: vec![],
                output_dir: "work".into(),
                timeout_seconds: 15.0,
                observation: "log-tamper".into(),
                cycle_id: None,
                program_path: None,
                read_outputs: vec![],
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            },
        )
        .await
        .err()
        .ok_or("log tamper must return Err")?;
        assert!(
            err.to_string().contains("execution_log_tampered"),
            "expected execution_log_tampered, got: {err}"
        );
        let snap = ResearchStore::open(&ws, false)?.load_snapshot()?;
        let rec = snap
            .get_record("probe", "probe-log-tamper")
            .ok_or("durable failed probe.record must be committed on log tamper")?;
        assert_eq!(rec["exit_status"], json!("failed"));
        assert!(rec["stdout"].is_null());
        assert!(
            rec["capture_failure"]
                .as_str()
                .is_some_and(|s| s.contains("execution_log_tampered")),
            "expected execution_log_tampered capture_failure: {rec}"
        );
    }

    // Case 3: Artifact store failure (objects dir replaced with symlink during execution) ->
    // returns Err AND commits durable failed probe.record with null stdout/stderr (no fabricated ArtifactRef)!
    {
        let td = tempdir()?;
        let ws = td.path().join("ws");
        let _ = init_study_workspace(&ws, "r12-p16-cas", None)?;
        let outside = td.path().join("outside-cas");
        fs::create_dir_all(&outside)?;
        fs::create_dir_all(ws.join("experiment"))?;
        let script = ws.join("experiment/ok.py");
        fs::write(&script, b"print('hello')\n")?;
        let ws_clone = ws.clone();
        let outside_clone = outside.clone();
        let err = run_exploratory_probe_with_launch_hook(
            &ws,
            &ProbeOptions {
                id: "probe-cas-fail".into(),
                question: "CAS storage failure".into(),
                script,
                inputs: vec![],
                output_dir: "work".into(),
                timeout_seconds: 15.0,
                observation: "cas-fail".into(),
                cycle_id: None,
                program_path: None,
                read_outputs: vec![],
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            },
            Some(move || {
                let sources_dir = ws_clone.join("research/sources");
                fs::create_dir_all(&sources_dir)
                    .map_err(|e| CoreError::format_io(&sources_dir, e))?;
                let obj_dir = sources_dir.join("objects");
                let _ = fs::remove_dir_all(&obj_dir);
                symlink(&outside_clone, &obj_dir).map_err(|e| CoreError::format_io(&obj_dir, e))?;
                Ok(())
            }),
        )
        .await
        .err()
        .ok_or("CAS storage failure must return Err")?;
        assert!(
            err.to_string().contains("symlink") || err.to_string().contains("unsafe"),
            "unexpected CAS storage error: {err}"
        );
        let snap = ResearchStore::open(&ws, false)?.load_snapshot()?;
        let rec = snap
            .get_record("probe", "probe-cas-fail")
            .ok_or("durable failed probe.record must be committed when CAS fails")?;
        assert_eq!(rec["exit_status"], json!("failed"));
        assert!(
            rec["stdout"].is_null(),
            "must not fabricate stdout ArtifactRef: {rec}"
        );
        assert!(
            rec["stderr"].is_null(),
            "must not fabricate stderr ArtifactRef: {rec}"
        );
        assert!(
            rec["capture_failure"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty()),
            "expected non-empty capture_failure on CAS error: {rec}"
        );
    }
    Ok(())
}

// =========================================================================
// 9. P1-7 & P2-2: Symlinked Colab jobs ancestor fails before writing worker
//    state, symlinked claims dir never leaves orphaned PROCESSED, incomplete
//    claims are verified & repaired, and existing STARTED reservations are
//    classified consistently into active_reservations vs skipped_errors.
// =========================================================================
#[cfg(unix)]
#[tokio::test]
async fn round12_p1_7_p2_2_colab_confinement_recoverable_claims_and_active_reservations()
-> TestResult {
    use std::os::unix::fs::symlink;

    // (1) Symlinked jobs directory fails closed BEFORE writing runner_alive or job state!
    {
        let td = tempdir()?;
        let sync_root = td.path().join("sync");
        let outside_jobs = td.path().join("outside-jobs");
        fs::create_dir_all(&sync_root)?;
        fs::create_dir_all(&outside_jobs)?;
        symlink(&outside_jobs, sync_root.join("jobs"))?;
        let err = serve_colab_once(&sync_root, DEFAULT_STREAM_LIMIT_BYTES)
            .await
            .err()
            .ok_or("symlinked jobs directory must fail closed")?;
        assert!(err.to_string().contains("unsafe_run_directory"));
        assert!(
            !sync_root.join("runner_alive").exists(),
            "must fail before writing runner_alive"
        );
    }

    // (2) Symlinked jobs/<id>/claims fails cleanly into skipped_errors WITHOUT leaving PROCESSED!
    {
        let td = tempdir()?;
        let sync_root = td.path().join("sync");
        let outside_claims = td.path().join("outside-claims");
        fs::create_dir_all(&outside_claims)?;
        let _ = create_colab_job(&sync_root, "job-bad-claims", "adm-bc", "print('x')\n")?;
        symlink(
            &outside_claims,
            sync_root.join("jobs/job-bad-claims/claims"),
        )?;
        let scan = serve_colab_once(&sync_root, DEFAULT_STREAM_LIMIT_BYTES).await?;
        assert!(scan.claimed.is_empty());
        assert!(
            !sync_root.join("jobs/job-bad-claims/PROCESSED").exists(),
            "failed claims confinement must NEVER leave orphaned PROCESSED"
        );
        assert!(
            scan.skipped_errors
                .iter()
                .any(|e| e["job_id"] == json!("job-bad-claims")),
            "expected job-bad-claims in skipped_errors: {scan:?}"
        );
    }

    // (3) Incomplete claim (PROCESSED exists without claims/<nonce>.json) is verified & repaired!
    {
        let td = tempdir()?;
        let sync_root = td.path().join("sync");
        let job_sha = create_colab_job(&sync_root, "job-repair", "adm-rep", "print('ok')\n")?;
        let worker_doc = json!({
            "worker_nonce": "nonce_repair_1",
            "runtime": {"os": "test"},
            "job_sha256": job_sha
        });
        fs::write(
            sync_root.join("jobs/job-repair/PROCESSED"),
            encode_canonical_json(&worker_doc)?.as_bytes(),
        )?;
        let scan = serve_colab_once(&sync_root, DEFAULT_STREAM_LIMIT_BYTES).await?;
        assert!(
            sync_root
                .join("jobs/job-repair/claims/nonce_repair_1.json")
                .is_file(),
            "incomplete claim must be repaired when PROCESSED carries verified worker identity"
        );
        assert!(scan.claimed.contains(&"job-repair".to_string()));
    }

    // (4) P2-2: Consistent active_reservation vs operator_recovery_required alongside healthy sibling!
    {
        let td = tempdir()?;
        let sync_root = td.path().join("sync");
        // Job A: STARTED-<nonce> WITH confined _work/job-a/<nonce> -> active_reservation!
        let sha_a = create_colab_job(&sync_root, "job-a", "adm-a", "print('a')\n")?;
        let worker_a = json!({
            "worker_nonce": "nonce_a",
            "runtime": {"os": "test"},
            "job_sha256": sha_a
        });
        fs::create_dir_all(sync_root.join("jobs/job-a/claims"))?;
        fs::write(
            sync_root.join("jobs/job-a/claims/nonce_a.json"),
            encode_canonical_json(&worker_a)?.as_bytes(),
        )?;
        fs::write(
            sync_root.join("jobs/job-a/PROCESSED"),
            encode_canonical_json(&worker_a)?.as_bytes(),
        )?;
        fs::write(sync_root.join("jobs/job-a/GO-nonce_a"), sha_a.as_bytes())?;
        fs::create_dir_all(sync_root.join("_work/job-a/nonce_a"))?;
        fs::write(
            sync_root.join("jobs/job-a/STARTED-nonce_a"),
            encode_canonical_json(&json!({"job_sha256": sha_a, "worker_nonce": "nonce_a"}))?
                .as_bytes(),
        )?;

        // Job B: STARTED-<nonce> WITHOUT _work/job-b/<nonce> -> operator_recovery_required in skipped_errors!
        let sha_b = create_colab_job(&sync_root, "job-b", "adm-b", "print('b')\n")?;
        let worker_b = json!({
            "worker_nonce": "nonce_b",
            "runtime": {"os": "test"},
            "job_sha256": sha_b
        });
        fs::create_dir_all(sync_root.join("jobs/job-b/claims"))?;
        fs::write(
            sync_root.join("jobs/job-b/claims/nonce_b.json"),
            encode_canonical_json(&worker_b)?.as_bytes(),
        )?;
        fs::write(
            sync_root.join("jobs/job-b/PROCESSED"),
            encode_canonical_json(&worker_b)?.as_bytes(),
        )?;
        fs::write(sync_root.join("jobs/job-b/GO-nonce_b"), sha_b.as_bytes())?;
        fs::write(
            sync_root.join("jobs/job-b/STARTED-nonce_b"),
            encode_canonical_json(&json!({"job_sha256": sha_b, "worker_nonce": "nonce_b"}))?
                .as_bytes(),
        )?;

        // Job C: Healthy released sibling -> executes cleanly!
        let sha_c = create_colab_job(
            &sync_root,
            "job-c",
            "adm-c",
            "import json\nprint(json.dumps({'metric': 2.0}))\n",
        )?;
        let worker_c = json!({
            "worker_nonce": "nonce_c",
            "runtime": {"os": "test"},
            "job_sha256": sha_c
        });
        fs::create_dir_all(sync_root.join("jobs/job-c/claims"))?;
        fs::write(
            sync_root.join("jobs/job-c/claims/nonce_c.json"),
            encode_canonical_json(&worker_c)?.as_bytes(),
        )?;
        fs::write(
            sync_root.join("jobs/job-c/PROCESSED"),
            encode_canonical_json(&worker_c)?.as_bytes(),
        )?;
        fs::write(
            sync_root.join("jobs/job-c/GO-nonce_c"),
            encode_canonical_json(&json!({
                "admission_id": "adm-c",
                "job_sha256": sha_c,
                "worker": worker_c
            }))?
            .as_bytes(),
        )?;

        let scan = serve_colab_once(&sync_root, DEFAULT_STREAM_LIMIT_BYTES).await?;
        assert!(
            scan.active_reservations.iter().any(|r| {
                r["job_id"] == json!("job-a") && r["classification"] == json!("active_reservation")
            }),
            "expected job-a in active_reservations: {scan:?}"
        );
        assert!(
            scan.skipped_errors.iter().any(|e| {
                e["job_id"] == json!("job-b")
                    && e["classification"] == json!("operator_recovery_required")
            }),
            "expected job-b in skipped_errors as operator_recovery_required: {scan:?}"
        );
        assert_eq!(scan.executed.as_deref(), Some("job-c"));
        assert!(sync_root.join("results/job-c/DONE").is_file());
    }
    Ok(())
}

// =========================================================================
// 10. P2-1: Strict non-checkpoint blind-packet validation MUST reject
//     absent OR non-object review_subject.subject_envelope!
// =========================================================================
#[test]
fn round12_p2_1_strict_non_checkpoint_packet_requires_typed_subject_envelope() -> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws");
    let stmt = "For every integer n >= 1, non-checkpoint envelope E12(n) holds.";
    let mut ws_rev = init_problem_with_openai_route(&ws, stmt, None)?;
    let attack_root = td.path().join("attack");
    seed_study_blobs(&attack_root)?;
    let run = |cmd: &'static str, target: Option<&str>, spec: Value, rev: u64, req: &str| {
        execute_search_command(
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
        )
    };

    let contract = build_contract("n-env", stmt, "reviewed", &[]);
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
        json!({"session_id": "antigravity:r12-p21", "focus_request_id": "f-r12-p21"}),
        rev,
        "foc",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let prop = run(
        "propose",
        None,
        build_proposal("analytic", "n-env", claim_root),
        rev,
        "prop",
    )?;
    rev = prop["revision"].as_u64().ok_or("rev")?;
    let pid = prop["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    let pkt = execute_search_command(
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
    let pkt_sha = pkt["packet_sha256"].as_str().ok_or("sha")?.to_string();
    let store = ResearchStore::open(&ws, false)?;
    let artifacts = store.build_artifact_store();

    for (idx, (label, mutate_envelope)) in [
        (
            "absent_subject_envelope",
            Box::new(|doc: &mut Value| {
                if let Some(obj) = doc.get_mut("review_subject").and_then(Value::as_object_mut) {
                    obj.remove("subject_envelope");
                }
            }) as Box<dyn Fn(&mut Value)>,
        ),
        (
            "non_object_subject_envelope",
            Box::new(|doc: &mut Value| {
                doc["review_subject"]["subject_envelope"] = json!("malformed-string");
            }) as Box<dyn Fn(&mut Value)>,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let asg_id = format!("asg-p21-{idx}");
        let run_id = format!("run-p21-{idx}");
        let out_bytes = serde_json::to_vec(&json!({
            "decision": "approve",
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": pid,
            "packet_sha256": pkt_sha,
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open"}}
        }))?;
        let out_ref = artifacts.put_bytes(&out_bytes, "application/json")?;
        ws_rev = create_review_assignment(
            &ws,
            json!({
                "id": asg_id,
                "route_id": "route-openai",
                "dossier_id": pid,
                "role": "native_math",
                "reviewer_id": format!("rev-{asg_id}"),
                "author_id": "author-1",
                "context": {
                    "objective_id": "objective-000001",
                    "contract_digest": cdig,
                    "packet_sha256": pkt_sha,
                    "native_packet": pkt["packet"]
                }
            }),
            ws_rev,
            &format!("asg-{idx}"),
        )?["revision"]
            .as_u64()
            .ok_or("ws_rev")?;
        let _ = record_review_run(
            &ws,
            json!({
                "id": run_id,
                "assignment_id": asg_id,
                "status": "completed",
                "output": out_ref,
                "usage": {},
                "context_evidence": build_verified_context_evidence()
            }),
            ws_rev,
            &format!("run-{idx}"),
        )?;

        // Mutate blind-packet CAS artifact on review_assignment!
        let snap = store.load_snapshot()?;
        let mut asg_rec = snap
            .get_record("review_assignment", &asg_id)
            .cloned()
            .ok_or("asg")?;
        let orig_ref: ArtifactRef = serde_json::from_value(asg_rec["packet"].clone())?;
        let mut pkt_doc: Value = serde_json::from_slice(&artifacts.read_verified(&orig_ref)?)?;
        mutate_envelope(&mut pkt_doc);
        let new_ref = artifacts.put_bytes(&serde_json::to_vec(&pkt_doc)?, "application/json")?;
        asg_rec["packet"] = serde_json::to_value(new_ref)?;
        ws_rev =
            store.mutate_serialized("test.mut_pkt", json!({}), &format!("mp-{idx}"), |tx, _| {
                tx.put_record("review_assignment", &asg_id, asg_rec.clone())?;
                Ok(json!({}))
            })?["revision"]
                .as_u64()
                .ok_or("ws_rev")?;

        let err = run(
            "review",
            None,
            json!({
                "target_id": pid,
                "kind": "proposal",
                "decision": "approve",
                "reviewer": {"id": format!("rev-{asg_id}"), "attestation_id": format!("review-assignment:{asg_id}")},
                "findings": {"openness": {"outcome": "supported_open"}}
            }),
            rev,
            &format!("rv-p21-{idx}"),
        )
        .err()
        .ok_or_else(|| format!("{label}: strict non-checkpoint packet must fail"))?;
        assert!(
            err.to_string().contains("attestation_envelope_missing")
                || err.to_string().contains("attestation_envelope_invalid"),
            "{label}: expected attestation_envelope_missing/invalid, got: {err}"
        );
    }
    Ok(())
}

// =========================================================================
// 11. P2-3: Authentic 2a9b4dd3 (0.95.0) non-local execution schema replay
//     with exact 11-key binding_core digest, execution_admission,
//     execution_binding, execution.prelaunch, 2-field execution.observe,
//     and full execution/execution_observation records, plus independent
//     refusal on backend, script, binding_digest, and seed drift!
// =========================================================================
#[tokio::test]
async fn round12_p2_3_authentic_v0950_non_local_execution_schema_replay_and_drift() -> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws");
    let _ = init_study_workspace(&ws, "r12-p23", None)?;
    let store = ResearchStore::open(&ws, false)?;
    let artifacts = store.build_artifact_store();
    let mut rev = store.load_snapshot()?.revision;

    rev = record_cycle(&ws, json!({"id": "cyc-1", "hypothesis": "H"}), rev, "c1")?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let script_bytes = b"import json\nprint(json.dumps({'metric': 4.25}))\n";
    let prog_sha = compute_sha256_hex(script_bytes);
    fs::create_dir_all(ws.join("experiment"))?;
    fs::write(ws.join("experiment/remote_job.py"), script_bytes)?;
    let log_ref = artifacts.put_bytes(b"{\"metric\": 4.25}\n", "text/plain")?;

    let req_id = "req-v0950-colab-1";
    let admission_id = "adm-v0950-1";
    let run_id = compute_canonical_digest(&json!({"admission_id": admission_id}))?;
    let execution_id = format!("launched-{run_id}");
    // Exact 2a9b4dd3 binding_core (11 keys, no layout_version, no outputs).
    let binding_core = json!({
        "admission_id": admission_id,
        "cycle_id": "cyc-1",
        "script": "remote_job.py",
        "backend": "colab",
        "timeout_seconds": 60.0,
        "seed": 7,
        "inputs": [],
        "declared_outputs": [],
        "metric_output": null,
        "interpreter": "python3",
        "program_sha256": prog_sha
    });
    let binding_digest = compute_canonical_digest(&binding_core)?;
    let config_sha = compute_canonical_digest(&json!({
        "admission_id": admission_id,
        "cycle_id": "cyc-1",
        "script": "remote_job.py",
        "backend": "colab",
        "timeout_seconds": 60.0,
        "seed": 7,
        "declared_outputs": [],
        "metric_output": null,
        "interpreter": "python3",
        "program_sha256": prog_sha,
        "binding_digest": binding_digest
    }))?;
    let mut binding_rec = binding_core.as_object().cloned().unwrap_or_default();
    binding_rec.insert("id".into(), json!(admission_id));
    binding_rec.insert("binding_digest".into(), json!(binding_digest));

    let obs_summary = json!({
        "admission_id": admission_id,
        "cycle_id": "cyc-1",
        "node": "remote_job",
        "ok": true,
        "is_buggy": false,
        "returncode": 0,
        "timed_out": false,
        "duration_s": 1.25,
        "metric": 4.25,
        "seed": 7,
        "log": log_ref.path,
        "log_artifact": log_ref,
        "stderr_tail": "",
        "backend": "colab",
        "program_sha256": prog_sha,
        "timeout_seconds": 60.0,
        "scientific_validation": false,
        "status": "completed"
    });
    let terminal_doc = json!({
        "status": "completed",
        "exit_code": 0,
        "duration_s": 1.25,
        "binding_digest": binding_digest,
        "config_sha256": config_sha,
        "actual_argv": ["python3", "remote_job.py"],
        "runtime": {"os": "linux"},
        "backend": "colab",
        "output_seal": {"schema_version": 1, "origin": "worker", "files": []}
    });

    // Seed exact 2a9b4dd3 records + committed {req}:prelaunch and 2-field {req}:observe events
    // matching exact 2a9b4dd3 execution.rs:646-663 & 773-795 payloads and returned results (P2-3)!
    let binding_record_val = Value::Object(binding_rec);
    rev = store.mutate("execution.bind", binding_core, rev, "bind-v0950-1", |tx| {
        tx.put_record(
            "execution_admission",
            admission_id,
            json!({
                "id": admission_id,
                "admission_id": admission_id,
                "cycle_id": "cyc-1",
                "script": "remote_job.py",
                "backend": "colab",
                "binding_digest": binding_digest
            }),
        )?;
        tx.put_record(
            "execution_binding",
            admission_id,
            binding_record_val.clone(),
        )?;
        Ok(binding_record_val)
    })?["revision"]
        .as_u64()
        .ok_or("rev")?;

    let prelaunch_payload = json!({
        "id": admission_id,
        "admission_id": admission_id,
        "run_id": run_id,
        "config_sha256": config_sha,
        "binding_digest": binding_digest,
        "program_sha256": prog_sha,
        "backend": "colab"
    });
    rev = store.mutate(
        "execution.prelaunch",
        prelaunch_payload.clone(),
        rev,
        &format!("{req_id}:prelaunch"),
        |tx| {
            tx.put_record(
                "execution_prelaunch",
                admission_id,
                prelaunch_payload.clone(),
            )?;
            Ok(prelaunch_payload)
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    let _ = store.mutate(
        "execution.observe",
        json!({"admission_id": admission_id, "run_id": run_id}),
        rev,
        &format!("{req_id}:observe"),
        |tx| {
            tx.put_record(
                "execution",
                &execution_id,
                json!({
                    "id": execution_id,
                    "admission_id": admission_id,
                    "cycle_id": "cyc-1",
                    "run_id": run_id,
                    "status": "completed",
                    "terminal": terminal_doc.clone(),
                    "log_artifact": log_ref
                }),
            )?;
            tx.put_record(
                "execution_observation",
                admission_id,
                json!({
                    "id": admission_id,
                    "admission_id": admission_id,
                    "execution_id": execution_id,
                    "summary": obs_summary.clone()
                }),
            )?;
            Ok(obs_summary.clone())
        },
    )?;

    // Exact replay MUST succeed and return the committed 0.95.0 summary!
    let replayed = run_admitted_experiment(
        &ws,
        &RunExperimentOptions {
            script: "remote_job.py".into(),
            backend: "colab".into(),
            timeout_seconds: 60.0,
            seed: Some(7),
            admission_id: admission_id.into(),
            expected_revision: None,
            request_id: req_id.into(),
            stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
        },
    )
    .await?;
    assert_eq!(replayed["metric"], json!(4.25));
    assert_eq!(replayed["backend"], json!("colab"));

    // Independent drift refusal on backend, script, seed, and replaced binding_digest!
    for (label, script, backend, seed) in [
        ("backend_changed", "remote_job.py", "local", Some(7)),
        ("script_changed", "other.py", "colab", Some(7)),
        ("seed_changed", "remote_job.py", "colab", Some(99)),
    ] {
        let err = run_admitted_experiment(
            &ws,
            &RunExperimentOptions {
                script: script.into(),
                backend: backend.into(),
                timeout_seconds: 60.0,
                seed,
                admission_id: admission_id.into(),
                expected_revision: None,
                request_id: req_id.into(),
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            },
        )
        .await
        .err()
        .ok_or_else(|| format!("{label}: drift must be refused"))?;
        assert!(
            err.to_string().contains("request_id_conflict"),
            "{label}: expected request_id_conflict, got: {err}"
        );
    }

    // Tampered inconsistent binding_digest MUST fail closed with binding_digest_mismatch (Round 16 P1-5)!
    let snap_now = store.load_snapshot()?;
    let orig_binding = snap_now
        .get_record("execution_binding", admission_id)
        .cloned()
        .ok_or("binding")?;
    let mut tampered_binding = orig_binding.clone();
    tampered_binding["binding_digest"] = json!("f".repeat(64));
    let _ = store.mutate_serialized("test.tamper_binding", json!({}), "db-tamper", |tx, _| {
        tx.put_record("execution_binding", admission_id, tampered_binding.clone())?;
        Ok(json!({}))
    })?;
    let err_tamper = run_admitted_experiment(
        &ws,
        &RunExperimentOptions {
            script: "remote_job.py".into(),
            backend: "colab".into(),
            timeout_seconds: 60.0,
            seed: Some(7),
            admission_id: admission_id.into(),
            expected_revision: None,
            request_id: req_id.into(),
            stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
        },
    )
    .await
    .err()
    .ok_or("inconsistent binding_digest must refuse replay")?;
    assert!(
        err_tamper.to_string().contains("binding_digest_mismatch"),
        "expected binding_digest_mismatch on inconsistent binding_digest, got: {err_tamper}"
    );

    // Replaced canonically signed execution_binding with drifted binding_digest MUST fail replay with request_id_conflict!
    let mut alt_binding = orig_binding;
    alt_binding["program_sha256"] = json!("f".repeat(64));
    let mut alt_core = alt_binding.as_object().cloned().ok_or("obj")?;
    alt_core.remove("id");
    alt_core.remove("binding_digest");
    let alt_dig = compute_canonical_digest(&Value::Object(alt_core))?;
    alt_binding["binding_digest"] = json!(alt_dig);
    let _ = store.mutate_serialized("test.drift_binding", json!({}), "db-1", |tx, _| {
        tx.put_record("execution_binding", admission_id, alt_binding.clone())?;
        Ok(json!({}))
    })?;
    let err_bind = run_admitted_experiment(
        &ws,
        &RunExperimentOptions {
            script: "remote_job.py".into(),
            backend: "colab".into(),
            timeout_seconds: 60.0,
            seed: Some(7),
            admission_id: admission_id.into(),
            expected_revision: None,
            request_id: req_id.into(),
            stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
        },
    )
    .await
    .err()
    .ok_or("drifted binding_digest must refuse replay")?;
    assert!(
        err_bind.to_string().contains("request_id_conflict"),
        "expected request_id_conflict on binding_digest drift, got: {err_bind}"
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
