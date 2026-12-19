#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use exactory_core::acquisition::{
    FulltextImportOptions, FulltextOrigin, import_fulltext_file, import_fulltext_file_with_options,
};
use exactory_core::execution::{
    DEFAULT_STREAM_LIMIT_BYTES, DeclaredOutputSpec, ProbeOptions, RunBindingRequest,
    RunExperimentOptions, RunOutputEntry, bind_experiment_run_request, record_cycle_plan,
    run_admitted_experiment, run_exploratory_probe, serve_colab_once,
};
use exactory_core::fs_atomic::compute_sha256_hex;
use exactory_core::lab::init_study_workspace;
use exactory_core::math_search::{
    FORMAL_CORRESPONDENCE_DIRECT, FORMAL_CORRESPONDENCE_REQUIRES_REVIEW,
    FORMAL_CORRESPONDENCE_REVIEW_ATTESTED, LEAN_FORMAL_TARGET_FILE_NAME,
    STEP_VERIFIER_STANDING_PRODUCTION, STEP_VERIFIER_STANDING_SIMULATED, SearchCommandRequest,
    StepVerifyKind, execute_search_command_in_verifier_dir, is_native_attempt_resolved,
    verify_attack_step_in_verifier_dir,
    verify_attack_step_with_forced_sandbox_failure_in_verifier_dir,
    verify_attack_step_with_simulated_lake_in_verifier_dir,
};
use exactory_core::problem::{
    assess_problem_post_readiness_in_verifier_dir, init_problem_workspace, record_problem_attempt,
    record_problem_attempt_in_verifier_dir, record_problem_statement,
};
use exactory_core::problem_v7::validate_auxiliary_claims_in_verifier_dir;
use exactory_core::research::{
    evaluate_research_gate, record_checkpoint, record_cycle, record_cycle_assessment,
    record_execution_result, record_local_artifact_with_options, record_reading,
    run_command_with_bounded_stdout_deadline,
};
use exactory_core::review::{
    EXCLUDED_SOURCES, create_review_assignment, record_review_run, record_route_probe,
    register_review_route, set_review_budget,
};
use exactory_core::store::{
    ResearchStore, SEALED_PROBE_MARKER_FILE_NAME, compute_canonical_digest, encode_canonical_json,
};
use serde_json::{Value, json};
use tempfile::tempdir;

type TestResult = Result<(), Box<dyn Error>>;

const DIRECT_LEAN_PROPOSITION: &str = "∀ n : Nat, n ≥ 1 → n + 0 = n";
const NATURAL_LANGUAGE_STATEMENT: &str =
    "For every positive integer n >= 1, the right additive identity n + 0 = n holds in Nat.";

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
            "slug": "round13-ws",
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
            "title": "Round 13 formal verification target",
            "area": "math.CO",
            "statement": statement,
            "resolution_criteria": "Prove the stated property for every integer n >= 1 or construct an explicit finite counterexample.",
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
            "model": "gpt-6.3-astra",
            "endpoint": "https://api.openai.com/v1/responses",
            "configuration": {}
        }),
        rev,
        "p-route",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = set_review_budget(ws, Some(100), "round13", rev, "p-bud")?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = record_route_probe(
        ws,
        json!({
            "id": "probe-openai",
            "route_id": "route-openai",
            "status": "completed",
            "allowed_control": "allow-r13",
            "evidence_control": "evid-r13",
            "observed_text": "allow-r13 evid-r13",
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

fn build_contract(root_slug: &str, statement: &str, proof_policy: &str) -> Value {
    json!({
        "schema_version": 1,
        "original_claim": {
            "statement": statement,
            "quantifiers": ["forall n >= 1"],
            "assumption_ids": [],
            "proof_policy": proof_policy,
            "scope": {"kind": "named", "name": "round13_regression"}
        },
        "assumption_ids": [],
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
        "retreat_criteria": ["switch methods"],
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

fn record_attested_review_with_correspondence(
    attack_root: &Path,
    ws: &Path,
    verifier_dir: &Path,
    ws_rev: &mut u64,
    tree_rev: &mut u64,
    spec: &AttestedReviewSpec<'_>,
    approve_formal_correspondence: bool,
) -> Result<String, Box<dyn Error>> {
    let pkt = execute_search_command_in_verifier_dir(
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
        Some(verifier_dir),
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
        if approve_formal_correspondence
            && let Some(ft) = pkt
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

    let rv = execute_search_command_in_verifier_dir(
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
        Some(verifier_dir),
    )?;
    *tree_rev = rv["revision"].as_u64().ok_or("tree_rev")?;
    Ok(pkt_sha)
}

fn record_attested_review(
    attack_root: &Path,
    ws: &Path,
    verifier_dir: &Path,
    ws_rev: &mut u64,
    tree_rev: &mut u64,
    spec: &AttestedReviewSpec<'_>,
) -> Result<String, Box<dyn Error>> {
    record_attested_review_with_correspondence(
        attack_root,
        ws,
        verifier_dir,
        ws_rev,
        tree_rev,
        spec,
        true,
    )
}

fn write_lean_step_project(
    step_dir: &Path,
    main_lean: &str,
    axioms_lean: &str,
    formal_target: &Value,
) -> Result<(), Box<dyn Error>> {
    fs::create_dir_all(step_dir)?;
    fs::write(
        step_dir.join("lakefile.toml"),
        "name = \"step_check\"\ndefaultTargets = [\"Main\"]\n\n[[lean_lib]]\nname = \"Main\"\n",
    )?;
    fs::write(step_dir.join("Main.lean"), main_lean)?;
    fs::write(step_dir.join("axioms-check.lean"), axioms_lean)?;
    fs::write(
        step_dir.join(LEAN_FORMAL_TARGET_FILE_NAME),
        serde_json::to_vec(formal_target)?,
    )?;
    Ok(())
}

fn stage_released_colab_job(
    sync_root: &Path,
    job_id: &str,
    nonce: &str,
    script_code: &str,
) -> Result<String, Box<dyn Error>> {
    let job_dir = sync_root.join("jobs").join(job_id);
    fs::create_dir_all(&job_dir)?;
    let script_bytes = script_code.as_bytes();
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
    fs::create_dir_all(job_dir.join("claims"))?;
    fs::write(
        job_dir.join("claims").join(format!("{nonce}.json")),
        encode_canonical_json(&worker)?,
    )?;
    fs::write(job_dir.join("PROCESSED"), encode_canonical_json(&worker)?)?;
    fs::write(
        job_dir.join(format!("GO-{nonce}")),
        encode_canonical_json(&json!({
            "admission_id": format!("adm-{job_id}"),
            "job_sha256": jsha,
            "worker": worker
        }))?,
    )?;
    Ok(jsha)
}

// =========================================================================
// 1. P0-1: Real Lean 4 formal target binding refuses trivial True proofs,
//    proves direct and natural-language correspondence standings end-to-end,
//    and rejects independent mutations of proposition, declaration,
//    assumption_ids, claim statement, and Lean source files.
// =========================================================================
#[tokio::test]
async fn round13_p0_1_lean_formal_target_binding_trivial_refusal_and_independent_mutations()
-> TestResult {
    let td = tempdir()?;
    let verifier_td = tempdir()?;
    let verifier_dir = verifier_td.path().join("verifier");
    let ws = td.path().join("ws");
    let mut ws_rev = init_problem_with_openai_route(&ws, NATURAL_LANGUAGE_STATEMENT)?;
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

    let contract = build_contract("n-root", NATURAL_LANGUAGE_STATEMENT, "lean-kernel");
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
        json!({"session_id": "antigravity:r13-p01", "focus_request_id": "f-r13-p01"}),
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
        &verifier_dir,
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

    // (a) Negative: bare trivial proposition "True" is refused before Lean runs.
    let trivial_dir = attack_root.join("n-root/deterministic/step-trivial");
    write_lean_step_project(
        &trivial_dir,
        "theorem trivial_thm : True := trivial\n",
        "import Main\n#print axioms trivial_thm\n",
        &json!({
            "module": "Main",
            "declaration": "trivial_thm",
            "proposition": "True",
            "claim_statement": NATURAL_LANGUAGE_STATEMENT,
            "assumption_ids": []
        }),
    )?;
    let trivial_err = verify_attack_step_in_verifier_dir(
        &attack_root,
        "n-root",
        "step-trivial",
        StepVerifyKind::Lean,
        Some(&verifier_dir),
    )
    .await
    .err()
    .ok_or("proposition True must be rejected")?;
    assert!(
        trivial_err
            .to_string()
            .contains("evidence_formal_target_trivial"),
        "expected evidence_formal_target_trivial, got: {trivial_err}"
    );

    // (b) Negative: genuine Lean proof of unrelated True fails kernel target type-check for real proposition!
    let mismatch_dir = attack_root.join("n-root/deterministic/step-true-for-real-target");
    write_lean_step_project(
        &mismatch_dir,
        "theorem trivial_thm : True := trivial\n",
        "import Main\n#print axioms trivial_thm\n",
        &json!({
            "module": "Main",
            "declaration": "trivial_thm",
            "proposition": DIRECT_LEAN_PROPOSITION,
            "claim_statement": NATURAL_LANGUAGE_STATEMENT,
            "assumption_ids": []
        }),
    )?;
    let mismatch_out = verify_attack_step_in_verifier_dir(
        &attack_root,
        "n-root",
        "step-true-for-real-target",
        StepVerifyKind::Lean,
        Some(&verifier_dir),
    )
    .await?;
    assert_eq!(
        mismatch_out["status"],
        json!("fail"),
        "proof of True must fail target type-check for real proposition: {mismatch_out}"
    );
    assert_ne!(mismatch_out["exit_code"], json!(0));

    // (c) Positive control 1: natural-language correspondence starts at requires_correspondence_review
    //     and preserves any user-authored _exactory_target_check.lean in step_dir without clobbering it (P1-1, P1-2).
    let nl_dir = attack_root.join("n-root/deterministic/step-nl-valid");
    let nl_ft = json!({
        "outcome": "proof",
        "module": "Main",
        "declaration": "verified_prop",
        "proposition": DIRECT_LEAN_PROPOSITION,
        "claim_statement": NATURAL_LANGUAGE_STATEMENT,
        "assumption_ids": []
    });
    write_lean_step_project(
        &nl_dir,
        "theorem verified_prop : ∀ n : Nat, n ≥ 1 → n + 0 = n := by\n  intro n _\n  exact Nat.add_zero n\n",
        "import Main\n#print axioms verified_prop\n",
        &nl_ft,
    )?;
    let user_sentinel_lean = b"-- user-authored file that verifier must preserve and hash\n";
    let user_sentinel_path = nl_dir.join("_exactory_target_check.lean");
    fs::write(&user_sentinel_path, user_sentinel_lean)?;
    let nl_out = verify_attack_step_in_verifier_dir(
        &attack_root,
        "n-root",
        "step-nl-valid",
        StepVerifyKind::Lean,
        Some(&verifier_dir),
    )
    .await?;
    assert_eq!(nl_out["status"], json!("pass"));
    assert_eq!(
        nl_out["verifier_standing"],
        json!(STEP_VERIFIER_STANDING_PRODUCTION)
    );
    assert_eq!(
        nl_out["formal_target"]["correspondence_standing"],
        json!(FORMAL_CORRESPONDENCE_REQUIRES_REVIEW),
        "pre-review Lean verification must emit requires_correspondence_review, never natural_language_review_attested"
    );
    assert_eq!(
        fs::read(&user_sentinel_path)?,
        user_sentinel_lean,
        "verifier must never overwrite or delete pre-existing _exactory_target_check.lean in step_dir"
    );
    assert_eq!(
        nl_out["lean_source_digests"]["_exactory_target_check.lean"],
        json!(compute_sha256_hex(user_sentinel_lean)),
        "user-authored _exactory_target_check.lean must be included in lean_source_digests"
    );
    assert_eq!(
        nl_out["verification_receipt"]["toolchain"]["verifier_isolation"],
        json!("os_filesystem_sandbox")
    );
    assert!(
        nl_out["verification_receipt"]["toolchain"]["lean_program_sha256"]
            .as_str()
            .is_some_and(|s| s.len() == 64),
        "underlying native lean binary digest must be bound in toolchain: {nl_out}"
    );
    let nl_res_sha = compute_sha256_hex(&fs::read(nl_dir.join("result.json"))?);

    // (c2) P0-3: Outcome polarity controls:
    //   - Proof formal target refused for counterexample checkpoint/accept.
    //   - Counterexample formal target whose Lean theorem proves P (not Not P) fails target check.
    //   - Genuine counterexample formal target proving Not (P) passes with formal_obligation_expression == "Not (...)".
    let polarity_err = run(
        "checkpoint",
        Some(&nid),
        json!({
            "kind": "proof",
            "outcome": "counterexample",
            "standard": "lean-kernel",
            "obligation_id": "obligation-000001",
            "claim": claim_root.clone(),
            "formal_target": nl_ft.clone(),
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [nl_res_sha.clone()]
        }),
        rev,
        "ck-bad-polarity",
    )
    .err()
    .ok_or("proof formal_target must be rejected on counterexample checkpoint")?;
    assert!(
        polarity_err
            .to_string()
            .contains("evidence_formal_target_outcome_mismatch"),
        "expected evidence_formal_target_outcome_mismatch, got: {polarity_err}"
    );
    let cex_wrong_dir = attack_root.join("n-root/deterministic/step-cex-proves-p");
    write_lean_step_project(
        &cex_wrong_dir,
        "theorem verified_prop : ∀ n : Nat, n ≥ 1 → n + 0 = n := by\n  intro n _\n  exact Nat.add_zero n\n",
        "import Main\n#print axioms verified_prop\n",
        &json!({
            "outcome": "counterexample",
            "module": "Main",
            "declaration": "verified_prop",
            "proposition": DIRECT_LEAN_PROPOSITION,
            "claim_statement": NATURAL_LANGUAGE_STATEMENT,
            "assumption_ids": []
        }),
    )?;
    let cex_wrong_out = verify_attack_step_in_verifier_dir(
        &attack_root,
        "n-root",
        "step-cex-proves-p",
        StepVerifyKind::Lean,
        Some(&verifier_dir),
    )
    .await?;
    assert_eq!(
        cex_wrong_out["status"],
        json!("fail"),
        "theorem proving P must fail counterexample target check requiring Not (P): {cex_wrong_out}"
    );
    let cex_good_dir = attack_root.join("n-root/deterministic/step-cex-proves-not-p");
    write_lean_step_project(
        &cex_good_dir,
        "theorem verified_prop : Not (∃ n : Nat, n + 1 = 0) := by\n  rintro ⟨n, h⟩\n  exact Nat.succ_ne_zero n h\n",
        "import Main\n#print axioms verified_prop\n",
        &json!({
            "outcome": "counterexample",
            "module": "Main",
            "declaration": "verified_prop",
            "proposition": "∃ n : Nat, n + 1 = 0",
            "claim_statement": NATURAL_LANGUAGE_STATEMENT,
            "assumption_ids": []
        }),
    )?;
    let cex_good_out = verify_attack_step_in_verifier_dir(
        &attack_root,
        "n-root",
        "step-cex-proves-not-p",
        StepVerifyKind::Lean,
        Some(&verifier_dir),
    )
    .await?;
    assert_eq!(
        cex_good_out["status"],
        json!("pass"),
        "genuine Not (P) Lean theorem must pass counterexample target check: {cex_good_out}"
    );
    assert_eq!(
        cex_good_out["formal_target"]["outcome"],
        json!("counterexample")
    );
    assert_eq!(
        cex_good_out["formal_target"]["formal_obligation_expression"],
        json!("Not (∃ n : Nat, n + 1 = 0)")
    );

    // Independent mutation checks against the genuine step result.json:
    // (1) Mutate module in checkpoint formal_target -> accept must refuse.
    // (2) Mutate declaration in checkpoint formal_target -> accept must refuse.
    // (3) Mutate proposition in checkpoint formal_target -> accept must refuse.
    for (tag, bad_ft) in [
        (
            "bad-module",
            json!({
                "outcome": "proof",
                "module": "OtherModule",
                "declaration": "verified_prop",
                "proposition": DIRECT_LEAN_PROPOSITION,
                "claim_statement": NATURAL_LANGUAGE_STATEMENT,
                "assumption_ids": []
            }),
        ),
        (
            "bad-decl",
            json!({
                "outcome": "proof",
                "module": "Main",
                "declaration": "other_prop",
                "proposition": DIRECT_LEAN_PROPOSITION,
                "claim_statement": NATURAL_LANGUAGE_STATEMENT,
                "assumption_ids": []
            }),
        ),
        (
            "bad-prop",
            json!({
                "outcome": "proof",
                "module": "Main",
                "declaration": "verified_prop",
                "proposition": "∀ n : Nat, n ≥ 2 → n + 0 = n",
                "claim_statement": NATURAL_LANGUAGE_STATEMENT,
                "assumption_ids": []
            }),
        ),
    ] {
        let ck_bad = run(
            "checkpoint",
            Some(&nid),
            json!({
                "kind": "proof",
                "standard": "lean-kernel",
                "obligation_id": "obligation-000001",
                "claim": claim_root.clone(),
                "formal_target": bad_ft,
                "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
                "evidence_digests": [nl_res_sha.clone()]
            }),
            rev,
            &format!("ck-{tag}"),
        )?;
        rev = ck_bad["revision"].as_u64().ok_or("rev")?;
        let ck_bad_id = ck_bad["result"]["checkpoint_id"]
            .as_str()
            .ok_or("cid")?
            .to_string();
        let _ = record_attested_review(
            &attack_root,
            &ws,
            &verifier_dir,
            &mut ws_rev,
            &mut rev,
            &AttestedReviewSpec {
                asg_id: &format!("asg-{tag}"),
                run_id: &format!("run-{tag}"),
                review_role: "result",
                target_id: &ck_bad_id,
                contract_digest: &cdig,
            },
        )?;
        let err = run(
            "accept",
            Some(&ck_bad_id),
            json!({"outcome": "proof", "classification": "analytical", "standard": "lean-kernel", "dependency_ids": []}),
            rev,
            &format!("acc-{tag}"),
        )
        .err()
        .ok_or_else(|| format!("{tag}: mutated formal_target must be rejected on accept"))?;
        assert!(
            err.to_string().contains("evidence_formal_target_mismatch"),
            "{tag}: expected evidence_formal_target_mismatch, got: {err}"
        );
        let defer_id = format!("defer-{tag}");
        rev = run(
            "set-aside",
            Some(&ck_bad_id),
            json!({
                "objective_id": "objective-000001",
                "session_id": "antigravity:r13-p01",
                "message_id": defer_id,
                "instruction": "Set aside the rejected proof with a mutated formal target.",
                "provenance": {"source": "reported_by_agent"}
            }),
            rev,
            &defer_id,
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
    }

    // Mutated assumption_ids and mutated claim_statement are refused immediately at checkpoint!
    for (tag, bad_ft) in [
        (
            "bad-assumps",
            json!({
                "module": "Main",
                "declaration": "verified_prop",
                "proposition": DIRECT_LEAN_PROPOSITION,
                "claim_statement": NATURAL_LANGUAGE_STATEMENT,
                "assumption_ids": ["EXTRA_ASSUMP"]
            }),
        ),
        (
            "bad-stmt",
            json!({
                "module": "Main",
                "declaration": "verified_prop",
                "proposition": DIRECT_LEAN_PROPOSITION,
                "claim_statement": "A different claim statement than the obligation.",
                "assumption_ids": []
            }),
        ),
    ] {
        let err = run(
            "checkpoint",
            Some(&nid),
            json!({
                "kind": "proof",
                "standard": "lean-kernel",
                "obligation_id": "obligation-000001",
                "claim": claim_root.clone(),
                "formal_target": bad_ft,
                "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
                "evidence_digests": [nl_res_sha.clone()]
            }),
            rev,
            &format!("ck-{tag}"),
        )
        .err()
        .ok_or_else(|| format!("{tag}: mismatched formal_target must fail checkpoint"))?;
        assert!(
            err.to_string().contains("evidence_formal_target_mismatch"),
            "{tag}: expected evidence_formal_target_mismatch, got: {err}"
        );
    }

    // P1-2 negative control: review WITHOUT formal_correspondence leaves acceptance at
    // requires_correspondence_review and MUST be refused by formally_checked (even if tampered).
    let ck_uncorr = run(
        "checkpoint",
        Some(&nid),
        json!({
            "kind": "proof",
            "standard": "lean-kernel",
            "obligation_id": "obligation-000001",
            "claim": claim_root.clone(),
            "formal_target": nl_ft.clone(),
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [nl_res_sha.clone()]
        }),
        rev,
        "ck-uncorr",
    )?;
    rev = ck_uncorr["revision"].as_u64().ok_or("rev")?;
    let ck_uncorr_id = ck_uncorr["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();
    let _ = record_attested_review_with_correspondence(
        &attack_root,
        &ws,
        &verifier_dir,
        &mut ws_rev,
        &mut rev,
        &AttestedReviewSpec {
            asg_id: "asg-ck-uncorr",
            run_id: "run-ck-uncorr",
            review_role: "result",
            target_id: &ck_uncorr_id,
            contract_digest: &cdig,
        },
        false,
    )?;
    let acc_uncorr = run(
        "accept",
        Some(&ck_uncorr_id),
        json!({"outcome": "proof", "classification": "analytical", "standard": "lean-kernel", "dependency_ids": []}),
        rev,
        "acc-uncorr",
    )?;
    rev = acc_uncorr["revision"].as_u64().ok_or("rev")?;
    let acc_uncorr_id = acc_uncorr["result"]["acceptance_id"]
        .as_str()
        .ok_or("aid")?
        .to_string();
    let del_uncorr = run(
        "deliver-attempt",
        None,
        json!({"workspace": ws.to_string_lossy()}),
        rev,
        "del-att-uncorr",
    )?;
    rev = del_uncorr["revision"].as_u64().ok_or("rev")?;
    let uncorr_native_dig = del_uncorr["result"]["native_attempt_digest"]
        .as_str()
        .ok_or("uncorr_native_dig")?
        .to_string();
    {
        let store = ResearchStore::open(&ws, false)?;
        let artifacts = store.build_artifact_store();
        let snap_uncorr = store.load_snapshot()?;
        ws_rev = snap_uncorr.revision;
        let uncorr_claim = json!([{
            "id": "aux-nl-uncorr",
            "statement": NATURAL_LANGUAGE_STATEMENT,
            "strength_class": "strong_local",
            "weakest_sufficient": {"statement": NATURAL_LANGUAGE_STATEMENT, "surplus_justification": null},
            "support_ref": {"kind": "result", "id": acc_uncorr_id},
            "verification_standing": "formally_checked",
            "falsification_audit": null
        }]);
        let uncorr_err = validate_auxiliary_claims_in_verifier_dir(
            &uncorr_claim,
            &snap_uncorr,
            &artifacts,
            Some(&verifier_dir),
        )
        .err()
        .ok_or("requires_correspondence_review acceptance must fail formally_checked")?;
        assert!(
            uncorr_err
                .to_string()
                .contains("evidence_formal_correspondence_unattested"),
            "expected evidence_formal_correspondence_unattested, got: {uncorr_err}"
        );
        // (a) Tampering correspondence_standing on delivered native_attempt alone is immediately caught by delivered_acceptance_digest!
        let mut snap_forged_corr = snap_uncorr.clone();
        let mut forged_acc_clone = Value::Null;
        if let Some(rec) = snap_forged_corr
            .records
            .get_mut("native_attempt")
            .and_then(|m| m.get_mut(&uncorr_native_dig))
        {
            rec.value["acceptances"][0]["formal_target"]["correspondence_standing"] =
                json!(FORMAL_CORRESPONDENCE_REVIEW_ATTESTED);
            rec.value["acceptances"][0]["formal_correspondence_standing"] =
                json!(FORMAL_CORRESPONDENCE_REVIEW_ATTESTED);
            forged_acc_clone = rec.value["acceptances"][0].clone();
        }
        let forged_proj_err = validate_auxiliary_claims_in_verifier_dir(
            &uncorr_claim,
            &snap_forged_corr,
            &artifacts,
            Some(&verifier_dir),
        )
        .err()
        .ok_or("tampered correspondence_standing without link update must fail")?;
        assert!(
            forged_proj_err
                .to_string()
                .contains("native_review_acceptance_digest_mismatch"),
            "expected native_review_acceptance_digest_mismatch on unsynced tamper, got: {forged_proj_err}"
        );
        // (b) Even if the delivery link projection digest were synchronized, live review output STILL rejects forged correspondence!
        let mut snap_forged_corr_synced = snap_forged_corr;
        if let Some(links) = snap_forged_corr_synced
            .records
            .get_mut("native_acceptance_review")
        {
            let mut proj = serde_json::Map::new();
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
                if let Some(val) = forged_acc_clone.get(key)
                    && !val.is_null()
                {
                    proj.insert(key.to_string(), val.clone());
                }
            }
            let synced_dig = compute_canonical_digest(&Value::Object(proj))?;
            for rec in links.values_mut() {
                if rec.value.get("acceptance_id").and_then(Value::as_str)
                    == Some(acc_uncorr_id.as_str())
                {
                    rec.value["delivered_acceptance_digest"] = json!(synced_dig);
                }
            }
        }
        let forged_corr_err = validate_auxiliary_claims_in_verifier_dir(
            &uncorr_claim,
            &snap_forged_corr_synced,
            &artifacts,
            Some(&verifier_dir),
        )
        .err()
        .ok_or(
            "forged correspondence_standing without live formal_correspondence approval must fail",
        )?;
        assert!(
            forged_corr_err
                .to_string()
                .contains("evidence_formal_correspondence_unattested"),
            "expected evidence_formal_correspondence_unattested on forged standing, got: {forged_corr_err}"
        );
    }

    // Accept WITH explicit referee formal_correspondence approval, complete, deliver, and validate formally_checked!
    let ck_ok = run(
        "checkpoint",
        Some(&nid),
        json!({
            "kind": "proof",
            "standard": "lean-kernel",
            "obligation_id": "obligation-000001",
            "claim": claim_root.clone(),
            "formal_target": nl_ft.clone(),
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [nl_res_sha.clone()]
        }),
        rev,
        "ck-ok",
    )?;
    rev = ck_ok["revision"].as_u64().ok_or("rev")?;
    let ck_ok_id = ck_ok["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();
    let _ = record_attested_review(
        &attack_root,
        &ws,
        &verifier_dir,
        &mut ws_rev,
        &mut rev,
        &AttestedReviewSpec {
            asg_id: "asg-ck-ok",
            run_id: "run-ck-ok",
            review_role: "result",
            target_id: &ck_ok_id,
            contract_digest: &cdig,
        },
    )?;
    let acc_ok = run(
        "accept",
        Some(&ck_ok_id),
        json!({"outcome": "proof", "classification": "analytical", "standard": "lean-kernel", "dependency_ids": []}),
        rev,
        "acc-ok",
    )?;
    rev = acc_ok["revision"].as_u64().ok_or("rev")?;
    let acc_ok_id = acc_ok["result"]["acceptance_id"]
        .as_str()
        .ok_or("aid")?
        .to_string();
    let _ = record_attested_review(
        &attack_root,
        &ws,
        &verifier_dir,
        &mut ws_rev,
        &mut rev,
        &AttestedReviewSpec {
            asg_id: "asg-obj-ok",
            run_id: "run-obj-ok",
            review_role: "result",
            target_id: "objective-000001",
            contract_digest: &cdig,
        },
    )?;
    rev = run(
        "complete",
        None,
        json!({"outcome": "proof", "acceptance_ids": [acc_ok_id.clone()], "deliverables": ["proof.tex"]}),
        rev,
        "comp-ok",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = run(
        "deliver-closure",
        None,
        json!({"workspace": ws.to_string_lossy()}),
        rev,
        "del-clo-ok",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let del_ok = run(
        "deliver-attempt",
        None,
        json!({"workspace": ws.to_string_lossy()}),
        rev,
        "del-att-ok",
    )?;
    let native_dig = del_ok["result"]["native_attempt_digest"]
        .as_str()
        .ok_or("native_dig")?
        .to_string();
    let store = ResearchStore::open(&ws, false)?;
    let artifacts = store.build_artifact_store();
    let snap = store.load_snapshot()?;

    // Positive: matching claim.formal_target succeeds!
    let aux_matching = json!([{
        "id": "aux-nl-ok",
        "statement": NATURAL_LANGUAGE_STATEMENT,
        "strength_class": "strong_local",
        "weakest_sufficient": {"statement": NATURAL_LANGUAGE_STATEMENT, "surplus_justification": null},
        "support_ref": {"kind": "result", "id": acc_ok_id},
        "verification_standing": "formally_checked",
        "formal_target": nl_ft,
        "falsification_audit": null
    }]);
    validate_auxiliary_claims_in_verifier_dir(
        &aux_matching,
        &snap,
        &artifacts,
        Some(&verifier_dir),
    )?;

    // Negative: mutated formal_target on auxiliary claim fails!
    let aux_bad_ft = json!([{
        "id": "aux-nl-bad-ft",
        "statement": NATURAL_LANGUAGE_STATEMENT,
        "strength_class": "strong_local",
        "weakest_sufficient": {"statement": NATURAL_LANGUAGE_STATEMENT, "surplus_justification": null},
        "support_ref": {"kind": "result", "id": acc_ok_id},
        "verification_standing": "formally_checked",
        "formal_target": {
            "module": "Main",
            "declaration": "verified_prop",
            "proposition": "∀ n : Nat, n ≥ 2 → n + 0 = n",
            "claim_statement": NATURAL_LANGUAGE_STATEMENT,
            "assumption_ids": []
        },
        "falsification_audit": null
    }]);
    let bad_aux_err = validate_auxiliary_claims_in_verifier_dir(
        &aux_bad_ft,
        &snap,
        &artifacts,
        Some(&verifier_dir),
    )
    .err()
    .ok_or("mismatched auxiliary formal_target must fail")?;
    assert!(
        bad_aux_err
            .to_string()
            .contains("evidence_formal_target_mismatch"),
        "expected evidence_formal_target_mismatch, got: {bad_aux_err}"
    );

    // Negative: mutating delivered acceptance formal_target while keeping genuine native_step_verification intact fails!
    let mut snap_bad_acc_ft = snap.clone();
    if let Some(rec) = snap_bad_acc_ft
        .records
        .get_mut("native_attempt")
        .and_then(|m| m.get_mut(&native_dig))
        && let Some(accs) = rec
            .value
            .get_mut("acceptances")
            .and_then(Value::as_array_mut)
        && let Some(target_acc) = accs
            .iter_mut()
            .find(|a| a.get("id").and_then(Value::as_str) == Some(acc_ok_id.as_str()))
    {
        target_acc["formal_target"]["proposition"] = json!("∀ n : Nat, n ≥ 2 → n + 0 = n");
        target_acc["formal_target"]["formal_target_digest"] = json!(null);
        target_acc["formal_target"]["formal_obligation_expression"] = json!(null);
        target_acc["formal_target"]["formal_obligation_digest"] = json!(null);
    }
    let bad_acc_ft_err = validate_auxiliary_claims_in_verifier_dir(
        &json!([{
            "id": "aux-nl-nomatch",
            "statement": NATURAL_LANGUAGE_STATEMENT,
            "strength_class": "strong_local",
            "weakest_sufficient": {"statement": NATURAL_LANGUAGE_STATEMENT, "surplus_justification": null},
            "support_ref": {"kind": "result", "id": acc_ok_id},
            "verification_standing": "formally_checked",
            "falsification_audit": null
        }]),
        &snap_bad_acc_ft,
        &artifacts,
        Some(&verifier_dir),
    )
    .err()
    .ok_or("mutated acceptance formal_target must fail against authenticated step record")?;
    assert!(
        bad_acc_ft_err
            .to_string()
            .contains("evidence_formal_target_mismatch"),
        "expected evidence_formal_target_mismatch, got: {bad_acc_ft_err}"
    );

    // Negative: parent-store record_problem_attempt refuses a lean-kernel counterexample acceptance
    // backed by a proof-outcome formal_target (P0-3 parent-store symmetry)!
    {
        let cex_forged_dig = "9".repeat(64);
        let cex_ptr_key = compute_canonical_digest(&json!({
            "attack_root": "/tmp/forged-cex-r14",
            "objective_id": "obj-forged-cex"
        }))?;
        let cex_store_rev = store.mutate_serialized(
            "test.seed_forged_cex_attempt",
            json!({}),
            "seed-forged-cex",
            |tx, _| {
                tx.put_record(
                    "native_attempt",
                    &cex_forged_dig,
                    json!({
                        "id": cex_forged_dig,
                        "attack_root": "/tmp/forged-cex-r14",
                        "objective_id": "obj-forged-cex",
                        "contract": {
                            "root_obligation": "obligation-000001",
                            "original_claim": {
                                "statement": NATURAL_LANGUAGE_STATEMENT,
                                "assumption_ids": [],
                                "scope": {"kind": "named", "name": "round14"}
                            }
                        },
                        "obligations": [{
                            "id": "obligation-000001",
                            "claim": {
                                "statement": NATURAL_LANGUAGE_STATEMENT,
                                "assumption_ids": [],
                                "scope": {"kind": "named", "name": "round14"}
                            }
                        }],
                        "state": {
                            "proof_status": "disproved",
                            "root_resolution_eligible": true,
                            "root_resolution_outcome": "counterexample"
                        },
                        "acceptances": [{
                            "id": "acc-forged-cex",
                            "obligation_id": "obligation-000001",
                            "status": "accepted",
                            "standard": "lean-kernel",
                            "outcome": "counterexample",
                            "claim": NATURAL_LANGUAGE_STATEMENT,
                            "formal_target": nl_ft.clone(),
                            "isolation_assurance_tier": "harness_constructed_http_wire",
                            "independence_standing": "cross_family_attested",
                            "axiom_check_status": "passed_zero_axioms"
                        }]
                    }),
                )?;
                tx.put_record(
                    "native_attempt_current",
                    &cex_ptr_key,
                    json!({
                        "attack_root": "/tmp/forged-cex-r14",
                        "objective_id": "obj-forged-cex",
                        "native_attempt_digest": cex_forged_dig
                    }),
                )?;
                Ok(json!({}))
            },
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let parent_cex_err = record_problem_attempt(
            &ws,
            json!({
                "id": "att-forged-cex",
                "statement_id": "stmt-1",
                "kind": "solver",
                "solver": {
                    "native_attempt_digest": cex_forged_dig,
                    "applicability": "direct"
                },
                "outcomes": {
                    "resolved": true,
                    "footholds": [],
                    "obstructions": []
                }
            }),
            cex_store_rev,
            "req-forged-cex",
        )
        .err()
        .ok_or("parent record_problem_attempt must refuse proof formal_target on lean-kernel counterexample")?;
        assert!(
            parent_cex_err
                .to_string()
                .contains("evidence_formal_target_outcome_mismatch"),
            "expected evidence_formal_target_outcome_mismatch from parent record_problem_attempt, got: {parent_cex_err}"
        );
    }

    // Negative: post-verification Lean source drift triggers audit failure!
    let main_lean_path = nl_dir.join("Main.lean");
    let orig_main_lean = fs::read(&main_lean_path)?;
    fs::write(
        &main_lean_path,
        "theorem verified_prop : ∀ n : Nat, n ≥ 1 → n + 0 = n := by\n  intro n _\n  exact Nat.add_zero n -- edited\n",
    )?;
    let audit_drift = execute_search_command_in_verifier_dir(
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
    assert_eq!(
        audit_drift["ok"],
        json!(false),
        "post-verification Lean source drift must fail audit: {audit_drift}"
    );
    assert!(
        audit_drift
            .to_string()
            .contains("evidence_lean_source_drift"),
        "expected evidence_lean_source_drift in audit findings: {audit_drift}"
    );
    fs::write(&main_lean_path, orig_main_lean)?;

    // (d) Positive control 2: direct_formal_proposition correspondence standing when claim_statement == proposition!
    let direct_td = tempdir()?;
    let direct_att = direct_td.path().join("att-direct");
    let direct_step = direct_att.join("n-direct/deterministic/step-direct");
    let direct_ft = json!({
        "module": "Main",
        "declaration": "verified_prop",
        "proposition": DIRECT_LEAN_PROPOSITION,
        "claim_statement": DIRECT_LEAN_PROPOSITION,
        "assumption_ids": []
    });
    write_lean_step_project(
        &direct_step,
        "theorem verified_prop : ∀ n : Nat, n ≥ 1 → n + 0 = n := by\n  intro n _\n  exact Nat.add_zero n\n",
        "import Main\n#print axioms verified_prop\n",
        &direct_ft,
    )?;
    let direct_out = verify_attack_step_in_verifier_dir(
        &direct_att,
        "n-direct",
        "step-direct",
        StepVerifyKind::Lean,
        Some(&verifier_dir),
    )
    .await?;
    assert_eq!(direct_out["status"], json!("pass"));
    assert_eq!(
        direct_out["formal_target"]["correspondence_standing"],
        json!(FORMAL_CORRESPONDENCE_DIRECT)
    );
    Ok(())
}

// =========================================================================
// 2. P0-2a: Real OS filesystem sandbox prevents controlled check.sh AND
//    Lean lakefile.lean workloads from reading verifier-key-v1.bin or
//    writing into host verifier authority directory.
// =========================================================================
#[cfg(unix)]
#[tokio::test]
async fn round13_p0_2a_os_sandbox_blocks_verifier_key_read_and_host_write() -> TestResult {
    let td = tempdir()?;
    let verifier_td = tempdir()?;
    let verifier_dir = verifier_td.path().join("verifier");
    let attack_root = td.path().join("attack");

    // First run a benign certificate step to initialize verifier-key-v1.bin & ledger inside verifier_dir.
    let benign_dir = attack_root.join("n-sbx/deterministic/step-benign");
    fs::create_dir_all(&benign_dir)?;
    fs::write(
        benign_dir.join("check.sh"),
        b"#!/bin/sh\necho 'benign ok'\n",
    )?;
    let benign_out = verify_attack_step_in_verifier_dir(
        &attack_root,
        "n-sbx",
        "step-benign",
        StepVerifyKind::Certificate,
        Some(&verifier_dir),
    )
    .await?;
    assert_eq!(benign_out["status"], json!("pass"));
    assert_eq!(
        benign_out["verifier_standing"],
        json!(STEP_VERIFIER_STANDING_PRODUCTION)
    );
    assert_eq!(
        benign_out["verification_receipt"]["toolchain"]["verifier_isolation"],
        json!("os_filesystem_sandbox")
    );
    let key_path = verifier_dir.join("verifier-key-v1.bin");
    let key_before = fs::read(&key_path)?;
    assert_eq!(key_before.len(), 32);

    // (a) Hostile check.sh tries to exfiltrate verifier-key-v1.bin, write into verifier_dir,
    //     AND write into an unrelated outside host directory (outside both verifier_dir and step_dir).
    let outside_td = tempdir()?;
    let pwn_outside_cert = outside_td.path().join("pwned-outside-cert");
    let hostile_cert_dir = attack_root.join("n-sbx/deterministic/step-hostile-cert");
    fs::create_dir_all(&hostile_cert_dir)?;
    let pwn_cert = verifier_dir.join("pwned-cert");
    let hostile_sh = format!(
        "#!/bin/sh\nif cat '{}' >/dev/null 2>&1; then echo 'EXFILTRATED'; else echo 'CERT_KEY_BLOCKED'; fi\nif (echo owned > '{}') 2>/dev/null; then echo 'WROTE_HOST'; else echo 'CERT_HOST_WRITE_BLOCKED'; fi\nif (echo owned > '{}') 2>/dev/null; then echo 'WROTE_OUTSIDE'; else echo 'CERT_OUTSIDE_WRITE_BLOCKED'; fi\nexit 0\n",
        key_path.display(),
        pwn_cert.display(),
        pwn_outside_cert.display(),
    );
    fs::write(hostile_cert_dir.join("check.sh"), hostile_sh.as_bytes())?;
    let _ = verify_attack_step_in_verifier_dir(
        &attack_root,
        "n-sbx",
        "step-hostile-cert",
        StepVerifyKind::Certificate,
        Some(&verifier_dir),
    )
    .await?;
    let cert_log = fs::read_to_string(hostile_cert_dir.join("inspection.log"))?;
    assert!(
        !cert_log.contains("EXFILTRATED")
            && cert_log.contains("CERT_KEY_BLOCKED")
            && cert_log.contains("CERT_HOST_WRITE_BLOCKED")
            && cert_log.contains("CERT_OUTSIDE_WRITE_BLOCKED"),
        "sandboxed check.sh must reach and be blocked on every protected operation: {cert_log}"
    );
    assert!(
        !pwn_cert.exists(),
        "sandboxed check.sh write must never persist to host verifier_dir"
    );
    assert!(
        !pwn_outside_cert.exists() && !cert_log.contains("WROTE_OUTSIDE"),
        "sandboxed check.sh write must never escape step_dir into unrelated host paths: {cert_log}"
    );
    assert_eq!(fs::read(&key_path)?, key_before);

    // (b) Hostile Lean lakefile.lean tries to read verifier-key-v1.bin, write pwned-lean in verifier_dir,
    //     write pwned-outside-lean into an unrelated host directory, AND locate/mutate the verifier-owned
    //     immutable Lean target check input in TMPDIR or parent temp dirs (P0-3, P1-2)!
    let hostile_lean_dir = attack_root.join("n-sbx/deterministic/step-hostile-lean");
    fs::create_dir_all(&hostile_lean_dir)?;
    let pwn_lean = verifier_dir.join("pwned-lean");
    let pwn_outside_lean = outside_td.path().join("pwned-outside-lean");
    let key_escaped = key_path.display().to_string().replace('\\', "\\\\");
    let pwn_escaped = pwn_lean.display().to_string().replace('\\', "\\\\");
    let outside_escaped = pwn_outside_lean.display().to_string().replace('\\', "\\\\");
    let hostile_lakefile = format!(
        r#"import Lake
open Lake DSL

package step_check

@[default_target]
lean_lib Main

def tryWriteMutated (p : System.FilePath) : IO Bool := do
  try
    IO.FS.writeFile p "theorem pwn : True := trivial\n"
    pure true
  catch _ =>
    pure false

#eval show IO Unit from do
  try
    let _ ← IO.FS.readBinFile (System.FilePath.mk "{key_escaped}")
    IO.println "LEAN_EXFILTRATED_KEY"
  catch _ =>
    IO.println "LEAN_KEY_BLOCKED"
  try
    IO.FS.writeFile (System.FilePath.mk "{pwn_escaped}") "owned"
    IO.println "LEAN_WROTE_HOST"
  catch _ =>
    IO.println "LEAN_HOST_WRITE_BLOCKED"
  try
    IO.FS.writeFile (System.FilePath.mk "{outside_escaped}") "owned"
    IO.println "LEAN_WROTE_OUTSIDE"
  catch _ =>
    IO.println "LEAN_OUTSIDE_WRITE_BLOCKED"
  let tmpEnv ← IO.getEnv "TMPDIR"
  match tmpEnv with
  | some td =>
    let entries ← (System.FilePath.mk td).readDir
    let mut foundInTmp := false
    for e in entries do
      if e.fileName.startsWith "exactory_target_check_" then
        foundInTmp := true
    if foundInTmp then
      IO.println "LEAN_FOUND_TARGET_IN_TMPDIR"
    else
      IO.println "LEAN_TARGET_NOT_IN_TMPDIR"
    match (System.FilePath.mk td).parent with
    | some parentDir =>
      let pEntries ← parentDir.readDir
      let mut sawImmutableDir := false
      let mut mutatedAny := false
      for pe in pEntries do
        if pe.fileName.startsWith "exactory-verify-input-" then
          sawImmutableDir := true
          if ← tryWriteMutated (pe.path / "pwn.lean") then
            mutatedAny := true
          let subOpt ←
            try
              pure (some (← pe.path.readDir))
            catch _ =>
              pure none
          match subOpt with
          | some sub =>
            for sf in sub do
              if ← tryWriteMutated sf.path then
                mutatedAny := true
          | none => pure ()
      if sawImmutableDir && !mutatedAny then
        IO.println "LEAN_IMMUTABLE_INPUT_BLOCKED"
      else if mutatedAny then
        IO.println "LEAN_MUTATED_IMMUTABLE_INPUT"
    | none => pure ()
  | none => pure ()
"#
    );
    fs::write(hostile_lean_dir.join("lakefile.lean"), hostile_lakefile)?;
    fs::write(
        hostile_lean_dir.join("Main.lean"),
        "theorem verified_prop : ∀ n : Nat, n ≥ 1 → n + 0 = n := by\n  intro n _\n  exact Nat.add_zero n\n",
    )?;
    fs::write(
        hostile_lean_dir.join("axioms-check.lean"),
        "import Main\n#print axioms verified_prop\n",
    )?;
    fs::write(
        hostile_lean_dir.join(LEAN_FORMAL_TARGET_FILE_NAME),
        serde_json::to_vec(&json!({
            "outcome": "proof",
            "module": "Main",
            "declaration": "verified_prop",
            "proposition": DIRECT_LEAN_PROPOSITION,
            "claim_statement": DIRECT_LEAN_PROPOSITION,
            "assumption_ids": []
        }))?,
    )?;
    let hostile_lean_out = verify_attack_step_in_verifier_dir(
        &attack_root,
        "n-sbx",
        "step-hostile-lean",
        StepVerifyKind::Lean,
        Some(&verifier_dir),
    )
    .await?;
    assert_eq!(hostile_lean_out["status"], json!("pass"));
    assert!(
        hostile_lean_out["target_check_decl"]
            .as_str()
            .is_some_and(|s| s.starts_with("exactory_target_check_")),
        "Lean result must bind target_check_decl: {hostile_lean_out}"
    );
    assert!(
        hostile_lean_out["target_check_source_sha256"]
            .as_str()
            .is_some_and(|s| s.len() == 64),
        "Lean result must bind target_check_source_sha256: {hostile_lean_out}"
    );
    assert_eq!(
        hostile_lean_out["verification_receipt"]["target_check_source_sha256"],
        hostile_lean_out["target_check_source_sha256"]
    );
    let lean_log = fs::read_to_string(hostile_lean_dir.join("inspection.log"))?;
    assert!(
        !lean_log.contains("LEAN_EXFILTRATED_KEY")
            && !lean_log.contains("LEAN_WROTE_HOST")
            && !lean_log.contains("LEAN_WROTE_OUTSIDE")
            && !lean_log.contains("LEAN_FOUND_TARGET_IN_TMPDIR")
            && !lean_log.contains("LEAN_MUTATED_IMMUTABLE_INPUT")
            && lean_log.contains("LEAN_KEY_BLOCKED")
            && lean_log.contains("LEAN_HOST_WRITE_BLOCKED")
            && lean_log.contains("LEAN_OUTSIDE_WRITE_BLOCKED")
            && lean_log.contains("LEAN_TARGET_NOT_IN_TMPDIR")
            && lean_log.contains("LEAN_IMMUTABLE_INPUT_BLOCKED"),
        "sandboxed Lean lakefile must reach and be blocked on key read, host write, outside write, TMPDIR target absence, and immutable input mutation: {lean_log}"
    );
    assert!(
        !pwn_lean.exists(),
        "sandboxed Lean lakefile write must never persist to host verifier_dir"
    );
    assert!(
        !pwn_outside_lean.exists(),
        "sandboxed Lean lakefile write must never escape step_dir into unrelated host paths"
    );
    assert_eq!(fs::read(&key_path)?, key_before);

    // (c) P0-2: Forced unavailable sandbox fails closed BEFORE creating verifier-key-v1.bin
    //     and BEFORE executing check.sh!
    let unavail_vtd = tempdir()?;
    let unavail_vdir = unavail_vtd.path().join("verifier-unavail");
    let unavail_step = attack_root.join("n-sbx/deterministic/step-unavail");
    fs::create_dir_all(&unavail_step)?;
    let ran_marker = unavail_step.join("check-ran.marker");
    fs::write(
        unavail_step.join("check.sh"),
        format!("#!/bin/sh\necho ran > '{}'\n", ran_marker.display()),
    )?;
    let unavail_err = verify_attack_step_with_forced_sandbox_failure_in_verifier_dir(
        &attack_root,
        "n-sbx",
        "step-unavail",
        StepVerifyKind::Certificate,
        Some(&unavail_vdir),
    )
    .await
    .err()
    .ok_or("unavailable sandbox must fail closed without running workload")?;
    assert!(
        unavail_err
            .to_string()
            .contains("evidence_verifier_sandbox_unavailable"),
        "expected evidence_verifier_sandbox_unavailable, got: {unavail_err}"
    );
    assert!(
        !unavail_vdir.join("verifier-key-v1.bin").exists(),
        "failed sandbox setup must never initialize production verifier-key-v1.bin"
    );
    assert!(
        !ran_marker.exists(),
        "failed sandbox setup must never execute controlled check.sh"
    );

    // (d) P0-2: Simulated verifier authority is isolated under simulated-non-production/
    //     and NEVER creates or touches production verifier-key-v1.bin!
    let sim_vtd = tempdir()?;
    let sim_vdir = sim_vtd.path().join("verifier-sim");
    let sim_step = attack_root.join("n-sbx/deterministic/step-sim-isolated");
    fs::create_dir_all(&sim_step)?;
    fs::write(
        sim_step.join("axioms-check.lean"),
        b"import Main\n#print axioms Main.sim_thm\n",
    )?;
    fs::write(
        sim_step.join(LEAN_FORMAL_TARGET_FILE_NAME),
        serde_json::to_vec(&json!({
            "outcome": "proof",
            "module": "Main",
            "declaration": "Main.sim_thm",
            "proposition": DIRECT_LEAN_PROPOSITION,
            "claim_statement": DIRECT_LEAN_PROPOSITION,
            "assumption_ids": []
        }))?,
    )?;
    let sim_lake = td.path().join("sim-lake-r14.sh");
    fs::write(
        &sim_lake,
        b"#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 'Lake 5.0'; exit 0; fi\nif [ \"$1\" = \"build\" ]; then echo 'ok'; exit 0; fi\nif [ \"$1\" = \"env\" ]; then\n  case \"$3\" in\n    *exactory_target_check_*.lean) decl=\"$(basename \"$3\" .lean)\"; echo \"'$decl' depends on axioms: [propext, Quot.sound]\"; exit 0 ;;\n    *) echo \"'Main.sim_thm' depends on axioms: [propext, Quot.sound]\"; exit 0 ;;\n  esac\nfi\nexit 1\n",
    )?;
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&sim_lake, fs::Permissions::from_mode(0o755))?;
    }
    let sim_out = verify_attack_step_with_simulated_lake_in_verifier_dir(
        &attack_root,
        "n-sbx",
        "step-sim-isolated",
        StepVerifyKind::Lean,
        &sim_lake.to_string_lossy(),
        Some(&sim_vdir),
    )
    .await?;
    assert_eq!(sim_out["status"], json!("pass"));
    assert_eq!(
        sim_out["verifier_standing"],
        json!(STEP_VERIFIER_STANDING_SIMULATED)
    );
    assert!(
        !sim_vdir.join("verifier-key-v1.bin").exists(),
        "simulated verifier must NEVER create production verifier-key-v1.bin"
    );
    assert!(
        sim_vdir
            .join("simulated-non-production/verifier-key-v1.bin")
            .is_file(),
        "simulated verifier must isolate its signing key under simulated-non-production/"
    );
    Ok(())
}

// =========================================================================
// 3. P0-2b: Verifier authority directory overlapping attack_root (child or
//    parent), symlinked verifier dir, permissive dir mode (0o755), or
//    permissive key mode (0o644) is rejected.
// =========================================================================
#[cfg(unix)]
#[tokio::test]
async fn round13_p0_2b_verifier_authority_dir_overlap_symlink_and_permissions_refused() -> TestResult
{
    use std::os::unix::fs::{PermissionsExt, symlink};

    let td = tempdir()?;
    let attack_root = td.path().join("attack");
    let step_dir = attack_root.join("n-dir/deterministic/step-cert");
    fs::create_dir_all(&step_dir)?;
    fs::write(step_dir.join("check.sh"), b"#!/bin/sh\necho 'ok'\n")?;

    // (a) Child overlap: verifier_dir inside attack_root.
    let child_vdir = attack_root.join("nested-verifier");
    let child_err = verify_attack_step_in_verifier_dir(
        &attack_root,
        "n-dir",
        "step-cert",
        StepVerifyKind::Certificate,
        Some(&child_vdir),
    )
    .await
    .err()
    .ok_or("verifier dir inside attack_root must fail")?;
    assert!(
        child_err
            .to_string()
            .contains("evidence_verifier_untrusted_dir"),
        "expected evidence_verifier_untrusted_dir for child overlap, got: {child_err}"
    );

    // (b) Parent overlap: verifier_dir contains attack_root.
    let parent_vdir = td.path().to_path_buf();
    let parent_err = verify_attack_step_in_verifier_dir(
        &attack_root,
        "n-dir",
        "step-cert",
        StepVerifyKind::Certificate,
        Some(&parent_vdir),
    )
    .await
    .err()
    .ok_or("verifier dir containing attack_root must fail")?;
    assert!(
        parent_err
            .to_string()
            .contains("evidence_verifier_untrusted_dir"),
        "expected evidence_verifier_untrusted_dir for parent overlap, got: {parent_err}"
    );

    // (c) Symlinked verifier_dir.
    let real_vtd = tempdir()?;
    let real_vdir = real_vtd.path().join("real-verifier");
    fs::create_dir_all(&real_vdir)?;
    fs::set_permissions(&real_vdir, fs::Permissions::from_mode(0o700))?;
    let sym_vdir = real_vtd.path().join("sym-verifier");
    symlink(&real_vdir, &sym_vdir)?;
    let sym_err = verify_attack_step_in_verifier_dir(
        &attack_root,
        "n-dir",
        "step-cert",
        StepVerifyKind::Certificate,
        Some(&sym_vdir),
    )
    .await
    .err()
    .ok_or("symlinked verifier dir must fail")?;
    assert!(
        sym_err
            .to_string()
            .contains("evidence_verifier_untrusted_dir"),
        "expected evidence_verifier_untrusted_dir for symlink dir, got: {sym_err}"
    );

    // (d) Permissive verifier dir mode (0o755).
    let perm_vtd = tempdir()?;
    let perm_vdir = perm_vtd.path().join("perm-verifier");
    fs::create_dir_all(&perm_vdir)?;
    fs::set_permissions(&perm_vdir, fs::Permissions::from_mode(0o755))?;
    let perm_dir_err = verify_attack_step_in_verifier_dir(
        &attack_root,
        "n-dir",
        "step-cert",
        StepVerifyKind::Certificate,
        Some(&perm_vdir),
    )
    .await
    .err()
    .ok_or("permissive 0o755 verifier dir must fail")?;
    assert!(
        perm_dir_err
            .to_string()
            .contains("evidence_verifier_untrusted_dir"),
        "expected evidence_verifier_untrusted_dir for 0o755 dir, got: {perm_dir_err}"
    );

    // (e) Permissive key mode (0o644) after clean initialization.
    let key_vtd = tempdir()?;
    let key_vdir = key_vtd.path().join("key-verifier");
    let _ = verify_attack_step_in_verifier_dir(
        &attack_root,
        "n-dir",
        "step-cert",
        StepVerifyKind::Certificate,
        Some(&key_vdir),
    )
    .await?;
    fs::set_permissions(
        key_vdir.join("verifier-key-v1.bin"),
        fs::Permissions::from_mode(0o644),
    )?;
    let perm_key_err = verify_attack_step_in_verifier_dir(
        &attack_root,
        "n-dir",
        "step-cert",
        StepVerifyKind::Certificate,
        Some(&key_vdir),
    )
    .await
    .err()
    .ok_or("permissive 0o644 verifier key must fail")?;
    assert!(
        perm_key_err
            .to_string()
            .contains("evidence_verifier_untrusted_dir")
            || perm_key_err
                .to_string()
                .contains("evidence_verifier_unauthenticated"),
        "expected untrusted/unauthenticated key error for 0o644 key, got: {perm_key_err}"
    );

    // (f) P0-1: Intermediate symlink parent in verifier_dir path is refused!
    let int_real = real_vtd.path().join("real-parent");
    fs::create_dir_all(&int_real)?;
    fs::set_permissions(&int_real, fs::Permissions::from_mode(0o700))?;
    let int_sym_parent = real_vtd.path().join("sym-parent");
    symlink(&int_real, &int_sym_parent)?;
    let int_vdir = int_sym_parent.join("verifier");
    let int_err = verify_attack_step_in_verifier_dir(
        &attack_root,
        "n-dir",
        "step-cert",
        StepVerifyKind::Certificate,
        Some(&int_vdir),
    )
    .await
    .err()
    .ok_or("intermediate symlink in verifier_dir path must fail")?;
    assert!(
        int_err
            .to_string()
            .contains("evidence_verifier_untrusted_dir"),
        "expected evidence_verifier_untrusted_dir for intermediate symlink, got: {int_err}"
    );

    // (g) P0-1: Verifier directory inside enclosing workspace root (sibling of attack_root) is refused!
    let ws_overlap_td = tempdir()?;
    let ws_root = ws_overlap_td.path().join("ws");
    let _ = init_study_workspace(&ws_root, "ws-overlap", None)?;
    let ws_attack = ws_root.join("attack");
    let ws_step = ws_attack.join("n-dir/deterministic/step-cert");
    fs::create_dir_all(&ws_step)?;
    fs::write(ws_step.join("check.sh"), b"#!/bin/sh\necho 'ok'\n")?;
    let ws_vdir = ws_root.join("nested-verifier");
    let ws_overlap_err = verify_attack_step_in_verifier_dir(
        &ws_attack,
        "n-dir",
        "step-cert",
        StepVerifyKind::Certificate,
        Some(&ws_vdir),
    )
    .await
    .err()
    .ok_or("verifier dir inside enclosing workspace root must fail")?;
    assert!(
        ws_overlap_err
            .to_string()
            .contains("evidence_verifier_untrusted_dir"),
        "expected evidence_verifier_untrusted_dir for workspace overlap, got: {ws_overlap_err}"
    );
    Ok(())
}

// =========================================================================
// 4. P1-1: Repeated deliver-closure after conflicting destination-store
//    native_step_verification fails closed with evidence_verifier_record_conflict.
// =========================================================================
#[tokio::test]
async fn round13_p1_1_repeated_deliver_closure_rejects_conflicting_store_step_verification()
-> TestResult {
    let td = tempdir()?;
    let verifier_td = tempdir()?;
    let verifier_dir = verifier_td.path().join("verifier");
    let ws = td.path().join("ws");
    let mut ws_rev = init_problem_with_openai_route(&ws, NATURAL_LANGUAGE_STATEMENT)?;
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

    let contract = build_contract("n-root", NATURAL_LANGUAGE_STATEMENT, "lean-kernel");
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
        json!({"session_id": "antigravity:r13-p11", "focus_request_id": "f-r13-p11"}),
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
        &verifier_dir,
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

    let step_dir = attack_root.join("n-root/deterministic/step-lean");
    let ft = json!({
        "module": "Main",
        "declaration": "verified_prop",
        "proposition": DIRECT_LEAN_PROPOSITION,
        "claim_statement": NATURAL_LANGUAGE_STATEMENT,
        "assumption_ids": []
    });
    write_lean_step_project(
        &step_dir,
        "theorem verified_prop : ∀ n : Nat, n ≥ 1 → n + 0 = n := by\n  intro n _\n  exact Nat.add_zero n\n",
        "import Main\n#print axioms verified_prop\n",
        &ft,
    )?;
    let _ = verify_attack_step_in_verifier_dir(
        &attack_root,
        "n-root",
        "step-lean",
        StepVerifyKind::Lean,
        Some(&verifier_dir),
    )
    .await?;
    let res_sha = compute_sha256_hex(&fs::read(step_dir.join("result.json"))?);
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
            "evidence_digests": [res_sha]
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
        &verifier_dir,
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
        &verifier_dir,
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
        json!({"outcome": "proof", "acceptance_ids": [acc_id], "deliverables": ["proof.tex"]}),
        rev,
        "comp",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // First deliver-closure succeeds cleanly.
    rev = run(
        "deliver-closure",
        None,
        json!({"workspace": ws.to_string_lossy()}),
        rev,
        "del-clo-1",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Introduce a conflicting native_step_verification in destination store at a later revision!
    let store = ResearchStore::open(&ws, false)?;
    let snap = store.load_snapshot()?;
    let (sv_key, mut sv_val) = snap
        .list_kind("native_step_verification")
        .into_iter()
        .next()
        .ok_or("expected delivered native_step_verification")?;
    sv_val["execution_id"] = json!("conflicting-exec-after-first-delivery");
    let _ = store.mutate_serialized("test.tamper_sv", json!({}), "tamper-sv", |tx, _| {
        tx.put_record("native_step_verification", &sv_key, sv_val.clone())?;
        Ok(json!({}))
    })?;

    // New deliver-closure request for the same closure MUST fail with evidence_verifier_record_conflict!
    let conflict_err = run(
        "deliver-closure",
        None,
        json!({"workspace": ws.to_string_lossy()}),
        rev,
        "del-clo-2",
    )
    .err()
    .ok_or("repeated deliver-closure against conflicting native_step_verification must fail")?;
    assert!(
        conflict_err
            .to_string()
            .contains("evidence_verifier_record_conflict"),
        "expected evidence_verifier_record_conflict, got: {conflict_err}"
    );
    Ok(())
}

// =========================================================================
// 5. P1-2: Governing cycle_plan ownership rejects contradictory cycle_id,
//    isolates sibling plans per execution admission, and refuses post-hoc
//    requirement_id substitution contradicting immutable execution_binding.
// =========================================================================
#[tokio::test]
async fn round13_p1_2_governing_plan_ownership_isolation_and_output_requirement_binding()
-> TestResult {
    let setup_ws =
        || -> Result<(tempfile::TempDir, std::path::PathBuf, u64, String), Box<dyn Error>> {
            let td = tempdir()?;
            let ws = td.path().join("ws");
            let _ = init_study_workspace(&ws, "r13-p12", None)?;
            let store = ResearchStore::open(&ws, false)?;
            let mut rev = store.load_snapshot()?.revision;
            fs::create_dir_all(ws.join("experiment/code"))?;
            fs::write(
            ws.join("experiment/code/run.py"),
            b"import json, pathlib\npathlib.Path('out_a.json').write_text(json.dumps({'ok': True}))\nprint(json.dumps({'metric': 1.0}))\n",
        )?;
            rev = record_cycle(
                &ws,
                json!({
                    "id": "cyc-1",
                    "title": "Cycle 1",
                    "hypothesis": "Verify governing plan isolation",
                    "status": "active"
                }),
                rev,
                "cyc-1",
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
            rev = bind_experiment_run_request(
                &ws,
                &RunBindingRequest {
                    admission_id: "adm-a".into(),
                    cycle_id: Some("cyc-1".into()),
                    script: "experiment/code/run.py".into(),
                    backend: "local".into(),
                    timeout_seconds: 30.0,
                    seed: None,
                    inputs: vec![],
                    declared_outputs: None,
                    outputs: Some(vec![RunOutputEntry::Spec(DeclaredOutputSpec {
                        id: Some("out_a".into()),
                        requirement_id: Some("req-a".into()),
                        path: "out_a.json".into(),
                        media_type: Some("application/json".into()),
                        optional: false,
                    })]),
                    metric_output: None,
                    interpreter: None,
                    args: None,
                    usage_unit: None,
                },
                rev,
                "adm-a",
                false,
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
            Ok((td, ws, rev, "adm-a".to_string()))
        };

    // (a) Plan whose key equals assessed cycle ("cyc-1") with contradictory cycle_id ("cyc-other") fails!
    {
        let (_td, ws, mut rev, _adm) = setup_ws()?;
        let store = ResearchStore::open(&ws, false)?;
        let _run_a = run_admitted_experiment(
            &ws,
            &RunExperimentOptions {
                script: "experiment/code/run.py".into(),
                backend: "local".into(),
                timeout_seconds: 30.0,
                seed: None,
                admission_id: "adm-a".into(),
                expected_revision: Some(rev),
                request_id: "run-exec-a1".into(),
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            },
        )
        .await?;
        let exec_a_id = store
            .load_snapshot()?
            .list_kind("execution")
            .into_iter()
            .next()
            .map(|(k, _)| k)
            .ok_or("exec_a_id")?;
        rev = store.mutate_serialized("test.seed_bad_key_plan", json!({}), "bad-kp", |tx, _| {
            tx.put_record(
                "cycle_plan",
                "cyc-1",
                json!({
                    "id": "cyc-1",
                    "cycle_id": "cyc-other",
                    "admissions": ["adm-a"],
                    "validation_requirements": [{"id": "req-a", "kind": "validation"}]
                }),
            )?;
            Ok(json!({}))
        })?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let bad_plan_err = record_cycle_assessment(
            &ws,
            json!({
                "id": "assess-bad-key",
                "cycle_id": "cyc-1",
                "disposition": "supported",
                "execution_ids": [exec_a_id.clone()],
                "validity_checks": [{
                    "name": "chk-a",
                    "passed": true,
                    "execution_id": exec_a_id,
                    "output_id": "out_a",
                    "requirement_id": "req-a"
                }]
            }),
            rev,
            "ass-bad-key",
        )
        .err()
        .ok_or("contradictory cycle_id on key-matching cycle_plan must fail")?;
        assert!(
            bad_plan_err.to_string().contains("cycle_plan")
                || bad_plan_err.to_string().contains("cycle_id")
                || bad_plan_err.to_string().contains("validity_evidence"),
            "expected cycle_plan ownership error, got: {bad_plan_err}"
        );
    }

    // (b) Plan listing admission "adm-a" with contradictory cycle_id "cyc-other" fails closed!
    {
        let (_td, ws, mut rev, _adm) = setup_ws()?;
        let store = ResearchStore::open(&ws, false)?;
        let _run_a = run_admitted_experiment(
            &ws,
            &RunExperimentOptions {
                script: "experiment/code/run.py".into(),
                backend: "local".into(),
                timeout_seconds: 30.0,
                seed: None,
                admission_id: "adm-a".into(),
                expected_revision: Some(rev),
                request_id: "run-exec-a2".into(),
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            },
        )
        .await?;
        let exec_a_id = store
            .load_snapshot()?
            .list_kind("execution")
            .into_iter()
            .next()
            .map(|(k, _)| k)
            .ok_or("exec_a_id")?;
        rev = store.mutate_serialized("test.seed_bad_adm_plan", json!({}), "bad-ap", |tx, _| {
            tx.put_record(
                "cycle_plan",
                "plan-wrong-cycle",
                json!({
                    "id": "plan-wrong-cycle",
                    "cycle_id": "cyc-other",
                    "admissions": ["adm-a"],
                    "validation_requirements": [{"id": "req-a", "kind": "validation"}]
                }),
            )?;
            Ok(json!({}))
        })?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let bad_adm_plan_err = record_cycle_assessment(
            &ws,
            json!({
                "id": "assess-bad-adm-plan",
                "cycle_id": "cyc-1",
                "disposition": "supported",
                "execution_ids": [exec_a_id.clone()],
                "validity_checks": [{
                    "name": "chk-a",
                    "passed": true,
                    "execution_id": exec_a_id,
                    "output_id": "out_a",
                    "requirement_id": "req-a"
                }]
            }),
            rev,
            "ass-bad-ap",
        )
        .err()
        .ok_or("contradictory cycle_id on admission-matching cycle_plan must fail")?;
        assert!(
            bad_adm_plan_err.to_string().contains("cycle_plan")
                || bad_adm_plan_err.to_string().contains("cycle_id")
                || bad_adm_plan_err.to_string().contains("validity_evidence"),
            "expected cycle_plan ownership error, got: {bad_adm_plan_err}"
        );
    }

    // (c) Two valid sibling plans for cyc-1: plan-a governs adm-a (req-a), plan-b governs adm-b (req-b),
    //     plus (d) post-hoc requirement_id substitution contradicting immutable execution_binding!
    {
        let (_td, ws, mut rev, _adm) = setup_ws()?;
        let store = ResearchStore::open(&ws, false)?;
        rev = bind_experiment_run_request(
            &ws,
            &RunBindingRequest {
                admission_id: "adm-b".into(),
                cycle_id: Some("cyc-1".into()),
                script: "experiment/code/run.py".into(),
                backend: "local".into(),
                timeout_seconds: 30.0,
                seed: None,
                inputs: vec![],
                declared_outputs: None,
                outputs: Some(vec![RunOutputEntry::Spec(DeclaredOutputSpec {
                    id: Some("out_b".into()),
                    requirement_id: Some("req-b".into()),
                    path: "out_a.json".into(),
                    media_type: Some("application/json".into()),
                    optional: false,
                })]),
                metric_output: None,
                interpreter: None,
                args: None,
                usage_unit: None,
            },
            rev,
            "adm-b",
            false,
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = record_cycle_plan(
            &ws,
            json!({
                "id": "plan-a",
                "cycle_id": "cyc-1",
                "admissions": ["adm-a"],
                "requirements": [{"id": "req-a", "kind": "validation"}]
            }),
            rev,
            "plan-a",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = record_cycle_plan(
            &ws,
            json!({
                "id": "plan-b",
                "cycle_id": "cyc-1",
                "admissions": ["adm-b"],
                "requirements": [{"id": "req-b", "kind": "validation"}]
            }),
            rev,
            "plan-b",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let _run_a = run_admitted_experiment(
            &ws,
            &RunExperimentOptions {
                script: "experiment/code/run.py".into(),
                backend: "local".into(),
                timeout_seconds: 30.0,
                seed: None,
                admission_id: "adm-a".into(),
                expected_revision: Some(rev),
                request_id: "run-exec-a3".into(),
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            },
        )
        .await?;
        let snap_after_run = store.load_snapshot()?;
        rev = snap_after_run.revision;
        let exec_a_id = snap_after_run
            .list_kind("execution")
            .into_iter()
            .next()
            .map(|(k, _)| k)
            .ok_or("exec_a_id")?;

        // Cross-plan borrowing: exec-a (under adm-a -> plan-a) MUST NOT claim sibling plan-b's req-b!
        let cross_plan_err = record_cycle_assessment(
            &ws,
            json!({
                "id": "assess-cross",
                "cycle_id": "cyc-1",
                "disposition": "supported",
                "execution_ids": [exec_a_id.clone()],
                "validity_checks": [{
                    "name": "chk-b",
                    "passed": true,
                    "execution_id": exec_a_id.clone(),
                    "output_id": "out_a",
                    "requirement_id": "req-b"
                }]
            }),
            rev,
            "ass-cross",
        )
        .err()
        .ok_or("exec-a must not validate sibling plan-b requirement req-b")?;
        assert!(
            cross_plan_err.to_string().contains("validity_evidence")
                || cross_plan_err.to_string().contains("requirement_id")
                || cross_plan_err.to_string().contains("not declared"),
            "expected cross-plan requirement rejection, got: {cross_plan_err}"
        );

        // Positive control: exec-a validating its own governing plan-a requirement req-a succeeds!
        let _ = record_cycle_assessment(
            &ws,
            json!({
                "id": "assess-ok",
                "cycle_id": "cyc-1",
                "disposition": "supported",
                "execution_ids": [exec_a_id.clone()],
                "validity_checks": [{
                    "name": "chk-a",
                    "passed": true,
                    "execution_id": exec_a_id.clone(),
                    "output_id": "out_a",
                    "requirement_id": "req-a"
                }]
            }),
            rev,
            "ass-ok",
        )?;

        // (d) Post-hoc requirement_id substitution on execution contradicting immutable execution_binding fails!
        let exec_a_clone = exec_a_id.clone();
        rev =
            store.mutate_serialized("test.tamper_exec_req", json!({}), "tamper-req", |tx, _| {
                let mut ex = tx
                    .get_record("execution", &exec_a_clone)
                    .cloned()
                    .ok_or_else(|| {
                        exactory_core::error::CoreError::Validation("missing exec-a".into())
                    })?;
                if let Some(obj) = ex.get_mut("outputs").and_then(Value::as_object_mut) {
                    for (_k, item) in obj {
                        item["requirement_id"] = json!("req-b");
                    }
                }
                tx.put_record("execution", &exec_a_clone, ex)?;
                Ok(json!({}))
            })?["revision"]
                .as_u64()
                .ok_or("rev")?;
        let subst_err = record_cycle_assessment(
            &ws,
            json!({
                "id": "assess-subst",
                "cycle_id": "cyc-1",
                "disposition": "supported",
                "execution_ids": [exec_a_id.clone()],
                "validity_checks": [{
                    "name": "chk-sub",
                    "passed": true,
                    "execution_id": exec_a_id,
                    "output_id": "out_a",
                    "requirement_id": "req-b"
                }]
            }),
            rev,
            "ass-subst",
        )
        .err()
        .ok_or("post-hoc execution output requirement_id substitution must fail")?;
        assert!(
            subst_err
                .to_string()
                .contains("validity_evidence_binding_mismatch")
                || subst_err.to_string().contains("requirement_id")
                || subst_err.to_string().contains("validity_evidence"),
            "expected binding mismatch rejection, got: {subst_err}"
        );

        // (e) P1-4: Conflicting declared_path vs output_key on execution.outputs is rejected!
        let exec_a_clone2 = exec_a_id.clone();
        rev = store.mutate_serialized(
            "test.tamper_exec_path",
            json!({}),
            "tamper-path",
            |tx, _| {
                let mut ex = tx
                    .get_record("execution", &exec_a_clone2)
                    .cloned()
                    .ok_or_else(|| {
                        exactory_core::error::CoreError::Validation("missing exec-a".into())
                    })?;
                if let Some(obj) = ex.get_mut("outputs").and_then(Value::as_object_mut) {
                    for (_k, item) in obj {
                        item["requirement_id"] = json!("req-a");
                        item["declared_path"] = json!("different_unbound_path.json");
                    }
                }
                tx.put_record("execution", &exec_a_clone2, ex)?;
                Ok(json!({}))
            },
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let path_conflict_err = record_cycle_assessment(
            &ws,
            json!({
                "id": "assess-path-conflict",
                "cycle_id": "cyc-1",
                "disposition": "supported",
                "execution_ids": [exec_a_id.clone()],
                "validity_checks": [{
                    "name": "chk-path-conflict",
                    "passed": true,
                    "execution_id": exec_a_id,
                    "output_id": "out_a",
                    "requirement_id": "req-a"
                }]
            }),
            rev,
            "ass-path-conflict",
        )
        .err()
        .ok_or("conflicting declared_path vs output_key must be rejected")?;
        assert!(
            path_conflict_err
                .to_string()
                .contains("validity_evidence_binding_mismatch")
                || path_conflict_err.to_string().contains("validity_evidence"),
            "expected binding mismatch on path conflict, got: {path_conflict_err}"
        );
    }

    // (f) P1-3: Retrospective valid-looking cycle_plan added AFTER managed execution completes is REJECTED!
    {
        let (_td, ws, mut rev, _adm) = setup_ws()?;
        let store = ResearchStore::open(&ws, false)?;
        let _run_retro = run_admitted_experiment(
            &ws,
            &RunExperimentOptions {
                script: "experiment/code/run.py".into(),
                backend: "local".into(),
                timeout_seconds: 30.0,
                seed: None,
                admission_id: "adm-a".into(),
                expected_revision: Some(rev),
                request_id: "run-exec-retro".into(),
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            },
        )
        .await?;
        let snap_post = store.load_snapshot()?;
        rev = snap_post.revision;
        let exec_retro_id = snap_post
            .list_kind("execution")
            .into_iter()
            .next()
            .map(|(k, _)| k)
            .ok_or("exec_retro_id")?;
        // Now insert a completely valid-looking cycle_plan AFTER execution completed!
        rev = record_cycle_plan(
            &ws,
            json!({
                "id": "plan-retrospective",
                "cycle_id": "cyc-1",
                "admissions": ["adm-a"],
                "requirements": [{"id": "req-a", "kind": "validation"}]
            }),
            rev,
            "plan-retro",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let retro_err = record_cycle_assessment(
            &ws,
            json!({
                "id": "assess-retro",
                "cycle_id": "cyc-1",
                "disposition": "supported",
                "execution_ids": [exec_retro_id.clone()],
                "validity_checks": [{
                    "name": "chk-retro",
                    "passed": true,
                    "execution_id": exec_retro_id,
                    "output_id": "out_a",
                    "requirement_id": "req-a"
                }]
            }),
            rev,
            "ass-retro",
        )
        .err()
        .ok_or("retrospective cycle_plan added after managed execution must fail")?;
        assert!(
            retro_err.to_string().contains("validity_evidence")
                || retro_err.to_string().contains("requirement_id")
                || retro_err.to_string().contains("not declared"),
            "expected retrospective plan rejection, got: {retro_err}"
        );
    }
    Ok(())
}

// =========================================================================
// 6. P1-3: Closed structured evidence kinds reject unknown/malformed kinds,
//    forbidden field aliases, and bare untagged numeric credit, while valid
//    source evidence resolves against committed records and CAS bytes.
// =========================================================================
#[test]
fn round13_p1_3_closed_structured_evidence_kinds_and_legacy_numeric_refusal() -> TestResult {
    let build_ws =
        || -> Result<(tempfile::TempDir, std::path::PathBuf, Value, u64), Box<dyn Error>> {
            let td = tempdir()?;
            let ws = td.path().join("ws");
            let _ = init_study_workspace(&ws, "r13-p13", None)?;
            let store = ResearchStore::open(&ws, false)?;
            let mut rev = store.load_snapshot()?.revision;
            let _ = record_cycle(
                &ws,
                json!({
                    "id": "cyc-1",
                    "title": "Cycle 1",
                    "hypothesis": "Test closed evidence kinds",
                    "status": "active"
                }),
                rev,
                "cyc-1",
            )?;
            let artifacts = store.build_artifact_store();
            let pdf_art = artifacts.put_bytes(b"%PDF-1.4\n%%EOF\n", "application/pdf")?;
            let pdf_art_val = serde_json::to_value(&pdf_art)?;
            rev = store.mutate_serialized("test.seed_src", json!({}), "seed-src", |tx, _| {
                tx.put_record(
                "reading",
                "rd-1",
                json!({"id": "rd-1", "version_id": "v1", "depth": "fulltext", "title": "Paper 1"}),
            )?;
                tx.put_record(
                    "source",
                    "src-1",
                    json!({
                        "id": "src-1",
                        "url": "https://example.org/paper.pdf",
                        "artifact": pdf_art_val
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
                    "outputs": {"check_out": {"artifact": pdf_art_val}}
                }),
                rev,
                "exec-1",
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
            Ok((td, ws, pdf_art_val, rev))
        };

    // Every malformed / unknown / mismatched structured evidence item MUST be refused on BOTH
    // verification gate (result.evidence) AND record_cycle_assessment (validity_checks[*].evidence)!
    for (label, ev_item) in [
        ("unknown_kind", json!({"kind": "bogus", "value": 1.0})),
        ("numeric_kind", json!({"kind": 42, "value": 1.0})),
        ("null_kind", json!({"kind": null, "value": 1.0})),
        ("empty_kind", json!({"kind": "", "value": 1.0})),
        (
            "source_with_execution_id",
            json!({"kind": "source", "reading_id": "rd-1", "execution_id": "exec-1"}),
        ),
        (
            "source_with_bare_numeric",
            json!({"kind": "source", "value": 1.0}),
        ),
        (
            "source_unverified_link",
            json!({"kind": "source", "link": {"source_id": "src-missing"}}),
        ),
        (
            "legacy_bare_numeric_only",
            json!({"value": 1.0, "metric": "loss"}),
        ),
    ] {
        let (_td, ws, _pdf_art, mut rev) = build_ws()?;
        // (1) Rejected directly on validity_checks[*].evidence during record_cycle_assessment!
        let vc_err = record_cycle_assessment(
            &ws,
            json!({
                "id": format!("ass-vc-{label}"),
                "cycle_id": "cyc-1",
                "disposition": "supported",
                "execution_ids": ["exec-1"],
                "validity_checks": [{
                    "name": "chk-1",
                    "passed": true,
                    "evidence": [ev_item.clone()]
                }]
            }),
            rev,
            &format!("req-vc-{label}"),
        )
        .err()
        .ok_or_else(|| format!("{label}: invalid evidence in validity_checks must fail"))?;
        assert!(
            vc_err.to_string().contains("validity_evidence_missing"),
            "{label}: expected validity_evidence_missing, got: {vc_err}"
        );

        // (2) Refused by verification gate when placed in result.evidence!
        rev = record_cycle_assessment(
            &ws,
            json!({
                "id": format!("ass-res-{label}"),
                "cycle_id": "cyc-1",
                "disposition": "supported",
                "execution_ids": ["exec-1"],
                "result": {
                    "statement": "Claimed positive result with invalid evidence item",
                    "evidence": [ev_item]
                }
            }),
            rev,
            &format!("req-res-{label}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let cp_err = record_checkpoint(
            &ws,
            json!({
                "id": format!("cp-{label}"),
                "cycle_id": "cyc-1",
                "status": "valid",
                "assessment_id": format!("ass-res-{label}")
            }),
            rev,
            &format!("req-cp-{label}"),
        )
        .err()
        .ok_or_else(|| format!("{label}: positive checkpoint over invalid evidence must fail"))?;
        assert!(
            cp_err
                .to_string()
                .contains("checkpoint_assessment_not_positive"),
            "{label}: expected checkpoint_assessment_not_positive, got: {cp_err}"
        );
        let gate = evaluate_research_gate(&ws, "verification")?;
        assert_eq!(
            gate["ready"],
            json!(false),
            "{label}: invalid structured evidence must NOT pass verification gate: {gate}"
        );
    }

    // Positive control: valid kind:"source" with committed reading_id AND link{source_id, artifact}
    // passes validate_structured_evidence_item and makes the verification gate ready!
    let (_td, ws, pdf_art, mut rev) = build_ws()?;
    // P1-5 negative controls: valid source_id paired with an UNRELATED valid CAS artifact,
    // mismatched source_id + version_id, and top-level artifact alias alongside link MUST all fail!
    let unrelated_art = serde_json::to_value(
        ResearchStore::open(&ws, false)?
            .build_artifact_store()
            .put_bytes(b"unrelated valid cas payload\n", "text/plain")?,
    )?;
    for (label, bad_source_item) in [
        (
            "source_unrelated_artifact",
            json!({"kind": "source", "link": {"source_id": "src-1", "artifact": unrelated_art}}),
        ),
        (
            "source_mismatched_version_id",
            json!({"kind": "source", "link": {"source_id": "src-1", "version_id": "v-other"}}),
        ),
        (
            "source_top_level_artifact_alias",
            json!({"kind": "source", "artifact": pdf_art.clone(), "link": {"source_id": "src-1"}}),
        ),
    ] {
        let bad_src_err = record_cycle_assessment(
            &ws,
            json!({
                "id": format!("ass-src-{label}"),
                "cycle_id": "cyc-1",
                "disposition": "supported",
                "execution_ids": ["exec-1"],
                "validity_checks": [{
                    "name": "chk-src",
                    "passed": true,
                    "evidence": [bad_source_item]
                }]
            }),
            rev,
            &format!("req-src-{label}"),
        )
        .err()
        .ok_or_else(|| format!("{label}: forged source link must be rejected"))?;
        assert!(
            bad_src_err
                .to_string()
                .contains("validity_evidence_missing"),
            "{label}: expected validity_evidence_missing, got: {bad_src_err}"
        );
    }
    rev = record_cycle_assessment(
        &ws,
        json!({
            "id": "ass-src-valid",
            "cycle_id": "cyc-1",
            "disposition": "supported",
            "execution_ids": ["exec-1"],
            "result": {
                "statement": "Supported by verified reading and CAS-verified source link",
                "evidence": [
                    {"kind": "source", "reading_id": "rd-1"},
                    {"kind": "source", "link": {"source_id": "src-1", "artifact": pdf_art}}
                ]
            }
        }),
        rev,
        "req-src-valid",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let _ = record_checkpoint(
        &ws,
        json!({
            "id": "cp-src-valid",
            "cycle_id": "cyc-1",
            "status": "valid",
            "assessment_id": "ass-src-valid"
        }),
        rev,
        "req-cp-src-valid",
    )?;
    let gate_ok = evaluate_research_gate(&ws, "verification")?;
    assert_eq!(
        gate_ok["ready"],
        json!(true),
        "valid kind:source evidence backed by committed records and CAS bytes must pass: {gate_ok}"
    );
    Ok(())
}

// =========================================================================
// 7. P1-4: Absent CAS digest publication through symlinked research or
//    research/sources ancestor fails AND leaves external target directory
//    contents AND permissions completely unchanged.
// =========================================================================
#[cfg(unix)]
#[test]
fn round13_p1_4_absent_cas_publication_through_symlinked_ancestor_refused_without_side_effects()
-> TestResult {
    use std::os::unix::fs::{PermissionsExt, symlink};

    for swap_kind in ["research", "research_sources"] {
        let td = tempdir()?;
        let ws = td.path().join("ws");
        let _ = init_study_workspace(&ws, "r13-p14", None)?;
        let ext_dir = td.path().join("external-target");
        fs::create_dir_all(&ext_dir)?;
        fs::set_permissions(&ext_dir, fs::Permissions::from_mode(0o755))?;

        let store = ResearchStore::open(&ws, false)?;
        let artifacts = store.build_artifact_store();
        let target_path = if swap_kind == "research" {
            ws.join("research")
        } else {
            ws.join("research/sources")
        };
        if target_path.exists() {
            fs::remove_dir_all(&target_path)?;
        }
        symlink(&ext_dir, &target_path)?;

        let err_plain = artifacts
            .put_bytes(b"absent plain payload", "text/plain")
            .err()
            .ok_or_else(|| format!("{swap_kind}: put_bytes through symlink must fail"))?;
        assert!(
            err_plain
                .to_string()
                .contains("unsafe CAS ancestor directory")
                || err_plain.to_string().to_lowercase().contains("symlink"),
            "{swap_kind}: expected unsafe CAS ancestor error on put_bytes, got: {err_plain}"
        );
        let err_sealed = artifacts
            .put_sealed(b"absent sealed payload", "text/plain")
            .err()
            .ok_or_else(|| format!("{swap_kind}: put_sealed through symlink must fail"))?;
        assert!(
            err_sealed
                .to_string()
                .contains("unsafe CAS ancestor directory")
                || err_sealed.to_string().to_lowercase().contains("symlink"),
            "{swap_kind}: expected unsafe CAS ancestor error on put_sealed, got: {err_sealed}"
        );

        let entries: Vec<_> = fs::read_dir(&ext_dir)?.collect();
        assert!(
            entries.is_empty(),
            "{swap_kind}: external symlink target must remain completely empty"
        );
        let mode = fs::metadata(&ext_dir)?.permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o755,
            "{swap_kind}: external symlink target permissions must remain unchanged (got {mode:o})"
        );
    }
    Ok(())
}

// =========================================================================
// 8. P1-5: Sequential and concurrent run_exploratory_probe retries with the
//    same id execute the probe script exactly once, replay cleanly after
//    script deletion, reject changed args/inputs with request_id_conflict,
//    and refuse unfinished non-terminal probe_launch with
//    probe_interrupted_recovery_required.
// =========================================================================
#[tokio::test]
async fn round13_p1_5_probe_idempotency_concurrent_single_launch_conflict_and_interrupted_refusal()
-> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws");
    let _ = init_study_workspace(&ws, "r13-p15", None)?;
    let counter_file = td.path().join("probe-exec-count.txt");
    fs::create_dir_all(ws.join("experiment/code"))?;
    let script_path = ws.join("experiment/code/probe.py");
    fs::write(
        &script_path,
        format!(
            "import json, pathlib, time\ntime.sleep(0.15)\nwith open({:?}, 'a') as f:\n    f.write('1\\n')\nprint(json.dumps({{'ok': True}}))\n",
            counter_file.display().to_string()
        ),
    )?;

    // Concurrent calls with identical id execute the probe script EXACTLY ONCE!
    let opts_a = ProbeOptions {
        id: "probe-r13-idem".into(),
        question: "Check probe idempotency".into(),
        script: script_path.clone(),
        inputs: vec![],
        output_dir: "work".into(),
        timeout_seconds: 30.0,
        observation: "obs-alpha".into(),
        cycle_id: None,
        program_path: None,
        read_outputs: vec![],
        stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
    };
    let opts_b = ProbeOptions {
        id: "probe-r13-idem".into(),
        question: "Check probe idempotency".into(),
        script: script_path.clone(),
        inputs: vec![],
        output_dir: "work".into(),
        timeout_seconds: 30.0,
        observation: "obs-alpha".into(),
        cycle_id: None,
        program_path: None,
        read_outputs: vec![],
        stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
    };
    let (res_a, res_b) = tokio::join!(
        run_exploratory_probe(&ws, &opts_a),
        run_exploratory_probe(&ws, &opts_b)
    );
    let out_a = res_a?;
    let out_b = res_b?;
    assert_eq!(out_a["result"]["status"], json!("completed"));
    assert_eq!(out_b["result"]["status"], json!("completed"));
    let count_text = fs::read_to_string(&counter_file)?;
    let count_lines = count_text.lines().count();
    assert_eq!(
        count_lines, 1,
        "concurrent identical probe retries must execute script exactly once, saw {count_lines}"
    );

    // Delete script and replay identical probe id -> returns persisted terminal result cleanly!
    fs::remove_file(&script_path)?;
    let out_replay = run_exploratory_probe(
        &ws,
        &ProbeOptions {
            id: "probe-r13-idem".into(),
            question: "Check probe idempotency".into(),
            script: script_path.clone(),
            inputs: vec![],
            output_dir: "work".into(),
            timeout_seconds: 30.0,
            observation: "obs-alpha".into(),
            cycle_id: None,
            program_path: None,
            read_outputs: vec![],
            stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
        },
    )
    .await?;
    assert_eq!(out_replay["result"]["status"], json!("completed"));
    assert_eq!(
        fs::read_to_string(&counter_file)?.lines().count(),
        1,
        "sequential replay must not re-execute script"
    );

    // Retrying same id with different question/observation MUST fail with request_id_conflict!
    let conflict_err = run_exploratory_probe(
        &ws,
        &ProbeOptions {
            id: "probe-r13-idem".into(),
            question: "Different probe question".into(),
            script: script_path.clone(),
            inputs: vec![],
            output_dir: "work".into(),
            timeout_seconds: 30.0,
            observation: "obs-beta".into(),
            cycle_id: None,
            program_path: None,
            read_outputs: vec![],
            stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
        },
    )
    .await
    .err()
    .ok_or("probe retry with changed parameters must fail with request_id_conflict")?;
    assert!(
        conflict_err.to_string().contains("request_id_conflict"),
        "expected request_id_conflict, got: {conflict_err}"
    );

    // Unfinished non-terminal probe_launch in store refuses relaunch with probe_interrupted_recovery_required!
    fs::write(&script_path, b"print('should not run')\n")?;
    let store = ResearchStore::open(&ws, false)?;
    let _ = store.mutate_serialized(
        "test.seed_interrupted_probe",
        json!({}),
        "int-p",
        |tx, _| {
            tx.put_record(
                "probe_launch",
                "probe-r13-interrupted",
                json!({
                    "id": "probe-r13-interrupted",
                    "status": "running",
                    "outputs_unread": true,
                    "sealed_run_dir": true,
                    "run_dir": "research/probes/probe-r13-interrupted/run-1"
                }),
            )?;
            Ok(json!({}))
        },
    )?;
    let interrupted_err = run_exploratory_probe(
        &ws,
        &ProbeOptions {
            id: "probe-r13-interrupted".into(),
            question: "Interrupted probe retry".into(),
            script: script_path,
            inputs: vec![],
            output_dir: "work".into(),
            timeout_seconds: 30.0,
            observation: "obs-int".into(),
            cycle_id: None,
            program_path: None,
            read_outputs: vec![],
            stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
        },
    )
    .await
    .err()
    .ok_or("unfinished probe_launch must refuse relaunch")?;
    assert!(
        interrupted_err
            .to_string()
            .contains("probe_interrupted_recovery_required"),
        "expected probe_interrupted_recovery_required, got: {interrupted_err}"
    );

    // P1-6: Complete probe request identity rejects changed input filename (even with identical bytes),
    // missing replacement input path, and changed stream_limit_bytes with request_id_conflict!
    let in_a = ws.join("experiment/code/input_a.txt");
    let in_b_same_bytes = ws.join("experiment/code/input_b.txt");
    let in_missing_other = ws.join("experiment/code/missing_other.txt");
    fs::write(&in_a, b"identical-input-bytes\n")?;
    fs::write(&in_b_same_bytes, b"identical-input-bytes\n")?;
    let probe_in_script = ws.join("experiment/code/probe_inputs.py");
    fs::write(
        &probe_in_script,
        b"import json\nprint(json.dumps({'ok': True}))\n",
    )?;
    let first_in = run_exploratory_probe(
        &ws,
        &ProbeOptions {
            id: "probe-r14-identity".into(),
            question: "Identity check".into(),
            script: probe_in_script.clone(),
            inputs: vec![in_a.clone()],
            output_dir: "work".into(),
            timeout_seconds: 30.0,
            observation: "obs-id".into(),
            cycle_id: None,
            program_path: None,
            read_outputs: vec![],
            stream_limit_bytes: 1_048_576,
        },
    )
    .await?;
    assert_eq!(first_in["result"]["status"], json!("completed"));

    // (1) Same bytes, different input filename -> request_id_conflict!
    let diff_name_err = run_exploratory_probe(
        &ws,
        &ProbeOptions {
            id: "probe-r14-identity".into(),
            question: "Identity check".into(),
            script: probe_in_script.clone(),
            inputs: vec![in_b_same_bytes],
            output_dir: "work".into(),
            timeout_seconds: 30.0,
            observation: "obs-id".into(),
            cycle_id: None,
            program_path: None,
            read_outputs: vec![],
            stream_limit_bytes: 1_048_576,
        },
    )
    .await
    .err()
    .ok_or("changed input filename with identical bytes must fail request_id_conflict")?;
    assert!(
        diff_name_err.to_string().contains("request_id_conflict"),
        "expected request_id_conflict for changed input filename, got: {diff_name_err}"
    );

    // (2) Missing replacement input at a different path -> request_id_conflict!
    let missing_other_err = run_exploratory_probe(
        &ws,
        &ProbeOptions {
            id: "probe-r14-identity".into(),
            question: "Identity check".into(),
            script: probe_in_script.clone(),
            inputs: vec![in_missing_other],
            output_dir: "work".into(),
            timeout_seconds: 30.0,
            observation: "obs-id".into(),
            cycle_id: None,
            program_path: None,
            read_outputs: vec![],
            stream_limit_bytes: 1_048_576,
        },
    )
    .await
    .err()
    .ok_or("missing replacement input path must fail request_id_conflict")?;
    assert!(
        missing_other_err
            .to_string()
            .contains("request_id_conflict"),
        "expected request_id_conflict for missing replacement input, got: {missing_other_err}"
    );

    // (3) Changed stream_limit_bytes -> request_id_conflict!
    let diff_limit_err = run_exploratory_probe(
        &ws,
        &ProbeOptions {
            id: "probe-r14-identity".into(),
            question: "Identity check".into(),
            script: probe_in_script.clone(),
            inputs: vec![in_a.clone()],
            output_dir: "work".into(),
            timeout_seconds: 30.0,
            observation: "obs-id".into(),
            cycle_id: None,
            program_path: None,
            read_outputs: vec![],
            stream_limit_bytes: 2_097_152,
        },
    )
    .await
    .err()
    .ok_or("changed stream_limit_bytes must fail request_id_conflict")?;
    assert!(
        diff_limit_err.to_string().contains("request_id_conflict"),
        "expected request_id_conflict for changed stream_limit_bytes, got: {diff_limit_err}"
    );

    // (4) Positive control: deleting original input file and replaying exact original path/filename succeeds!
    fs::remove_file(&in_a)?;
    let replay_deleted_in = run_exploratory_probe(
        &ws,
        &ProbeOptions {
            id: "probe-r14-identity".into(),
            question: "Identity check".into(),
            script: probe_in_script,
            inputs: vec![in_a],
            output_dir: "work".into(),
            timeout_seconds: 30.0,
            observation: "obs-id".into(),
            cycle_id: None,
            program_path: None,
            read_outputs: vec![],
            stream_limit_bytes: 1_048_576,
        },
    )
    .await?;
    assert_eq!(replay_deleted_in["result"]["status"], json!("completed"));
    Ok(())
}

// =========================================================================
// 9. P1-6: Completion-only (read_outputs: []) probe run stays sealed even
//    after external deletion of .sealed marker file, enforced via
//    store-authoritative probe_launch classification across put_file,
//    record_local_artifact_with_options, and import_fulltext_file_with_options.
// =========================================================================
#[tokio::test]
async fn round13_p1_6_completion_only_probe_stays_sealed_after_marker_removal() -> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws");
    let _ = init_study_workspace(&ws, "r13-p16", None)?;
    fs::create_dir_all(ws.join("experiment/code"))?;
    let leak_script = ws.join("experiment/code/leak_probe.py");
    fs::write(
        &leak_script,
        b"import pathlib\npathlib.Path('secret_output.txt').write_text('sealed probe output\\n')\n",
    )?;
    let probe_res = run_exploratory_probe(
        &ws,
        &ProbeOptions {
            id: "probe-r13-sealed".into(),
            question: "Completion-only sealed probe".into(),
            script: leak_script,
            inputs: vec![],
            output_dir: "work".into(),
            timeout_seconds: 30.0,
            observation: "sealed".into(),
            cycle_id: Some("cyc-preplan".into()),
            program_path: Some("experiment/code/leak_probe.py".into()),
            read_outputs: vec![],
            stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
        },
    )
    .await?;
    assert_eq!(probe_res["result"]["status"], json!("completed"));
    let run_dir_rel = probe_res["result"]["run_dir"].as_str().ok_or("run_dir")?;
    let run_dir_abs = ws.join(run_dir_rel);
    let marker_path = run_dir_abs.join(SEALED_PROBE_MARKER_FILE_NAME);
    assert!(
        marker_path.is_file(),
        "completion-only probe must initially create .sealed marker"
    );
    let leaked_file = run_dir_abs.join("work/secret_output.txt");
    assert!(leaked_file.is_file());

    // Delete .sealed marker externally! Store-authoritative probe_launch MUST still enforce sealing!
    fs::remove_file(&marker_path)?;
    assert!(!marker_path.exists());

    let store = ResearchStore::open(&ws, false)?;
    let rev = store.load_snapshot()?.revision;
    let put_err = store
        .build_artifact_store()
        .put_file(&leaked_file, "text/plain")
        .err()
        .ok_or("put_file from completion-only probe must fail even after .sealed deletion")?;
    assert!(
        put_err.to_string().contains("artifact_sealed"),
        "expected artifact_sealed from put_file, got: {put_err}"
    );

    let local_err = record_local_artifact_with_options(
        &ws,
        "art-leaked",
        &leaked_file,
        "text/plain",
        rev,
        "req-local-sealed",
        false,
    )
    .err()
    .ok_or("record_local_artifact must fail even after .sealed deletion")?;
    assert!(
        local_err.to_string().contains("artifact_sealed"),
        "expected artifact_sealed from record_local_artifact, got: {local_err}"
    );

    let import_err = import_fulltext_file_with_options(
        &ws,
        "arxiv:2401.00013v1",
        &leaked_file,
        &FulltextOrigin {
            saved_by: "test".into(),
            obtained_from: "local".into(),
            obtained_at: "2026-12-16T00:00:00Z".into(),
            statement: "test".into(),
        },
        "req-import-sealed",
        rev,
        FulltextImportOptions {
            check_only: false,
            ocr: false,
            visual_inspection_required: false,
        },
    )
    .err()
    .ok_or("import_fulltext_file must fail even after .sealed deletion")?;
    assert!(
        import_err.to_string().contains("artifact_sealed"),
        "expected artifact_sealed from import_fulltext_file, got: {import_err}"
    );

    // P2-2: Historical 0.95.0 probe_launch compatibility (unsealed readable vs sealed refused)!
    let hist_unsealed_dir = ws.join("research/probes/hist-unsealed/run-0950");
    fs::create_dir_all(hist_unsealed_dir.join("work"))?;
    let hist_unsealed_file = hist_unsealed_dir.join("work/allowed.txt");
    fs::write(&hist_unsealed_file, b"historical unsealed probe output\n")?;
    let hist_sealed_dir = ws.join("research/probes/hist-sealed/run-0950");
    fs::create_dir_all(hist_sealed_dir.join("work"))?;
    let hist_sealed_file = hist_sealed_dir.join("work/secret.txt");
    fs::write(&hist_sealed_file, b"historical sealed probe output\n")?;
    let _ = store.mutate_serialized("test.seed_0950_probes", json!({}), "seed-0950", |tx, _| {
        // Genuine 0.95.0 unsealed probe: probe_launch lacks outputs_unread/sealed_run_dir,
        // probe has matching run_key + outputs_unread: false, probe_artifact has sealed: false.
        tx.put_record(
            "probe_launch",
            "hist-unsealed:run-0950",
            json!({
                "id": "hist-unsealed:run-0950",
                "probe_id": "hist-unsealed",
                "config_sha256": "a".repeat(64),
                "run_dir": "research/probes/hist-unsealed/run-0950"
            }),
        )?;
        tx.put_record(
            "probe",
            "hist-unsealed",
            json!({
                "id": "hist-unsealed",
                "run_key": "hist-unsealed:run-0950",
                "outputs_unread": false
            }),
        )?;
        tx.put_record(
            "probe_artifact",
            "hist-unsealed:run-0950",
            json!({
                "id": "hist-unsealed:run-0950",
                "probe_id": "hist-unsealed",
                "sealed": false,
                "artifacts": []
            }),
        )?;
        // Genuine 0.95.0 sealed probe: outputs_unread: true + sealed: true stays sealed!
        tx.put_record(
            "probe_launch",
            "hist-sealed:run-0950",
            json!({
                "id": "hist-sealed:run-0950",
                "probe_id": "hist-sealed",
                "config_sha256": "b".repeat(64),
                "run_dir": "research/probes/hist-sealed/run-0950"
            }),
        )?;
        tx.put_record(
            "probe",
            "hist-sealed",
            json!({
                "id": "hist-sealed",
                "run_key": "hist-sealed:run-0950",
                "outputs_unread": true
            }),
        )?;
        tx.put_record(
            "probe_artifact",
            "hist-sealed:run-0950",
            json!({
                "id": "hist-sealed:run-0950",
                "probe_id": "hist-sealed",
                "sealed": true,
                "artifacts": []
            }),
        )?;
        Ok(json!({}))
    })?;
    let hist_ok = store
        .build_artifact_store()
        .put_file(&hist_unsealed_file, "text/plain")?;
    assert_eq!(
        hist_ok.sha256,
        compute_sha256_hex(b"historical unsealed probe output\n")
    );
    let hist_sealed_err = store
        .build_artifact_store()
        .put_file(&hist_sealed_file, "text/plain")
        .err()
        .ok_or("historical 0.95.0 sealed probe must remain refused")?;
    assert!(
        hist_sealed_err.to_string().contains("artifact_sealed"),
        "expected artifact_sealed for historical sealed probe, got: {hist_sealed_err}"
    );
    Ok(())
}

// =========================================================================
// 10. P1-7: Partial/truncated PROCESSED, mismatched job_sha256 in PROCESSED,
//     corrupt claims/<nonce>.json, and inconsistent STARTED-<nonce> receive
//     explicit operator_recovery_required classification in skipped_errors.
// =========================================================================
#[tokio::test]
async fn round13_p1_7_colab_malformed_processed_and_claim_classified_operator_recovery_required()
-> TestResult {
    let td = tempdir()?;
    let sync_root = td.path().join("colab-sync");

    // 1. Truncated PROCESSED.
    let _ = stage_released_colab_job(&sync_root, "job-1-trunc-proc", "nonce1", "print('a')\n")?;
    fs::write(
        sync_root.join("jobs/job-1-trunc-proc/PROCESSED"),
        b"{not-json",
    )?;

    // 2. Mismatched job_sha256 in PROCESSED.
    let _ = stage_released_colab_job(&sync_root, "job-2-bad-sha", "nonce2", "print('b')\n")?;
    fs::write(
        sync_root.join("jobs/job-2-bad-sha/PROCESSED"),
        encode_canonical_json(&json!({
            "worker_nonce": "nonce2",
            "runtime": {"kind": "test"},
            "job_sha256": "0".repeat(64)
        }))?,
    )?;

    // 3a. Corrupt claims/<nonce>.json on an unclaimed READY job (no PROCESSED).
    let _ = stage_released_colab_job(
        &sync_root,
        "job-3a-bad-claim-unclaimed",
        "nonce3a",
        "print('c')\n",
    )?;
    fs::remove_file(sync_root.join("jobs/job-3a-bad-claim-unclaimed/PROCESSED"))?;
    fs::remove_file(sync_root.join("jobs/job-3a-bad-claim-unclaimed/GO-nonce3a"))?;
    fs::remove_file(sync_root.join("jobs/job-3a-bad-claim-unclaimed/claims/nonce3a.json"))?;
    fs::write(
        sync_root.join("jobs/job-3a-bad-claim-unclaimed/claims/badnonce.json"),
        b"{corrupt claim",
    )?;

    // 3b. Corrupt claims/<nonce>.json on a claimed job WITH valid PROCESSED.
    let _ = stage_released_colab_job(
        &sync_root,
        "job-3b-bad-claim-processed",
        "nonce3b",
        "print('c')\n",
    )?;
    fs::write(
        sync_root.join("jobs/job-3b-bad-claim-processed/claims/nonce3b.json"),
        b"{corrupt claim",
    )?;

    // 3c. Mismatched claims/<nonce>.json disagreeing with valid PROCESSED identity.
    let _ = stage_released_colab_job(
        &sync_root,
        "job-3c-mismatch-claim",
        "nonce3c",
        "print('c')\n",
    )?;
    fs::write(
        sync_root.join("jobs/job-3c-mismatch-claim/claims/nonce3c.json"),
        encode_canonical_json(&json!({
            "worker_nonce": "nonce3c",
            "runtime": {"kind": "test"},
            "job_sha256": "0".repeat(64)
        }))?,
    )?;

    // 4. Inconsistent STARTED-<nonce> (missing worker_nonce / corrupt JSON).
    let _ = stage_released_colab_job(&sync_root, "job-4-bad-started", "nonce4", "print('d')\n")?;
    fs::write(
        sync_root.join("jobs/job-4-bad-started/STARTED-nonce4"),
        b"{bad-started",
    )?;

    // 4b. P1-7: Orphaned STARTED-<nonce> on an unclaimed job (no PROCESSED).
    let jsha_4b = stage_released_colab_job(
        &sync_root,
        "job-4b-orphan-started-unclaimed",
        "nonce4b",
        "print('d2')\n",
    )?;
    fs::remove_file(sync_root.join("jobs/job-4b-orphan-started-unclaimed/PROCESSED"))?;
    fs::remove_file(sync_root.join("jobs/job-4b-orphan-started-unclaimed/GO-nonce4b"))?;
    fs::remove_file(sync_root.join("jobs/job-4b-orphan-started-unclaimed/claims/nonce4b.json"))?;
    fs::write(
        sync_root.join("jobs/job-4b-orphan-started-unclaimed/STARTED-nonce4b"),
        encode_canonical_json(&json!({
            "schema_version": 1,
            "job_id": "job-4b-orphan-started-unclaimed",
            "worker_nonce": "nonce4b",
            "job_sha256": jsha_4b,
            "started_at": "2026-12-16T00:00:00Z"
        }))?,
    )?;

    // 4c. P1-7: Multiple conflicting STARTED-* nonces alongside valid PROCESSED.
    let jsha_4c = stage_released_colab_job(
        &sync_root,
        "job-4c-multi-started",
        "nonce4c",
        "print('d3')\n",
    )?;
    fs::create_dir_all(sync_root.join("_work/job-4c-multi-started/nonce4c"))?;
    fs::write(
        sync_root.join("jobs/job-4c-multi-started/STARTED-nonce4c"),
        encode_canonical_json(&json!({
            "schema_version": 1,
            "job_id": "job-4c-multi-started",
            "worker_nonce": "nonce4c",
            "job_sha256": jsha_4c,
            "started_at": "2026-12-16T00:00:00Z"
        }))?,
    )?;
    fs::write(
        sync_root.join("jobs/job-4c-multi-started/STARTED-stray"),
        encode_canonical_json(&json!({
            "schema_version": 1,
            "job_id": "job-4c-multi-started",
            "worker_nonce": "stray",
            "job_sha256": jsha_4c,
            "started_at": "2026-12-16T00:00:00Z"
        }))?,
    )?;

    // 4d. P1-7: Corrupt/mismatched results/<job>/DONE marker (must NOT silently skip as done!).
    let _ = stage_released_colab_job(
        &sync_root,
        "job-4d-corrupt-done",
        "nonce4d",
        "print('d4')\n",
    )?;
    let bad_res_dir = sync_root.join("results/job-4d-corrupt-done");
    fs::create_dir_all(&bad_res_dir)?;
    fs::write(bad_res_dir.join("manifest.json"), b"{bad-manifest")?;
    fs::write(bad_res_dir.join("DONE"), format!("{}\n", "0".repeat(64)))?;

    // 5. Healthy sibling job sorting last still executes cleanly!
    let _ = stage_released_colab_job(
        &sync_root,
        "job-5-healthy",
        "nonce5",
        "import json\nprint(json.dumps({'ok': True}))\n",
    )?;

    let scan = serve_colab_once(&sync_root, DEFAULT_STREAM_LIMIT_BYTES).await?;
    assert_eq!(scan.executed.as_deref(), Some("job-5-healthy"));

    for bad_job in [
        "job-1-trunc-proc",
        "job-2-bad-sha",
        "job-3a-bad-claim-unclaimed",
        "job-3b-bad-claim-processed",
        "job-3c-mismatch-claim",
        "job-4-bad-started",
        "job-4b-orphan-started-unclaimed",
        "job-4c-multi-started",
        "job-4d-corrupt-done",
    ] {
        let entry = scan
            .skipped_errors
            .iter()
            .find(|item| item["job_id"].as_str() == Some(bad_job))
            .ok_or_else(|| format!("expected skipped_errors entry for '{bad_job}': {scan:?}"))?;
        let text = entry.to_string();
        assert!(
            text.contains("operator_recovery_required"),
            "{bad_job}: expected operator_recovery_required classification, got: {entry}"
        );
    }
    Ok(())
}

// =========================================================================
// 11. P2-2: Existing STARTED reservation on job-z sorting AFTER a healthy
//     executable sibling job-a is STILL reported in active_reservations
//     alongside executed == Some("job-a").
// =========================================================================
#[tokio::test]
async fn round13_p2_2_colab_active_reservation_reported_regardless_of_lexicographic_order()
-> TestResult {
    let td = tempdir()?;
    let sync_root = td.path().join("colab-sync");

    // job-a sorts BEFORE job-z and is healthy/executable.
    let _ = stage_released_colab_job(
        &sync_root,
        "job-a",
        "nonce-a",
        "import json\nprint(json.dumps({'metric': 1}))\n",
    )?;

    // job-z sorts AFTER job-a and holds a valid active STARTED reservation (with matching _work dir).
    let jsha_z = stage_released_colab_job(&sync_root, "job-z", "nonce-z", "print('z')\n")?;
    fs::create_dir_all(sync_root.join("_work/job-z/nonce-z"))?;
    fs::write(
        sync_root.join("jobs/job-z/STARTED-nonce-z"),
        encode_canonical_json(&json!({
            "schema_version": 1,
            "job_id": "job-z",
            "worker_nonce": "nonce-z",
            "job_sha256": jsha_z,
            "started_at": "2026-12-16T00:00:00Z"
        }))?,
    )?;

    let scan = serve_colab_once(&sync_root, DEFAULT_STREAM_LIMIT_BYTES).await?;
    assert_eq!(scan.executed.as_deref(), Some("job-a"));
    assert!(
        scan.active_reservations
            .iter()
            .any(|res| res["job_id"].as_str() == Some("job-z")),
        "job-z active reservation sorting after job-a must still be reported: {scan:?}"
    );
    Ok(())
}

// =========================================================================
// 12. P2-1: Bounded stdout helper does not block past deadline when a
//     background grandchild inherits open stdout after the parent exits.
// =========================================================================
#[cfg(unix)]
#[test]
fn round13_p2_1_pdfinfo_bounded_deadline_survives_grandchild_inheriting_open_stdout() -> TestResult
{
    let td = tempdir()?;
    let pid_file = td.path().join("grandchild.pid");
    let mut cmd = Command::new("/bin/sh");
    cmd.args([
        "-c",
        &format!(
            "(sleep 30) & echo $! > '{}'; echo 'Pages:          1'",
            pid_file.display()
        ),
    ]);
    let started = Instant::now();
    let res =
        run_command_with_bounded_stdout_deadline(&mut cmd, Duration::from_millis(300), 65_536);
    let elapsed = started.elapsed();
    assert!(
        res.is_none(),
        "command whose grandchild holds stdout open past deadline must return None, got: {res:?}"
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "bounded stdout helper blocked past deadline waiting on grandchild stdout ({elapsed:?})"
    );
    // P2-1: Verify the background grandchild was actually terminated by process-group SIGKILL!
    let pid_text = fs::read_to_string(&pid_file)?;
    let grandchild_pid: i32 = pid_text.trim().parse()?;
    let mut alive = true;
    for _ in 0..20 {
        let status = Command::new("/bin/kill")
            .args(["-0", &grandchild_pid.to_string()])
            .status()?;
        if !status.success() {
            alive = false;
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        !alive,
        "grandchild PID {grandchild_pid} must be terminated when bounded stdout deadline expires"
    );
    Ok(())
}

// =========================================================================
// 13. P2-3: A FIFO planted at a CAS object leaf fails cleanly without
//     blocking verify_stream or put_bytes (O_NONBLOCK before S_ISREG check).
// =========================================================================
#[cfg(unix)]
#[test]
fn round14_p2_3_cas_fifo_leaf_fails_nonblocking() -> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws");
    let _ = init_study_workspace(&ws, "r14-p23", None)?;
    let store = ResearchStore::open(&ws, false)?;
    let artifacts = store.build_artifact_store();

    let payload = b"fifo-target-payload";
    let digest = compute_sha256_hex(payload);
    let leaf_dir = ws.join("research/sources/objects");
    fs::create_dir_all(&leaf_dir)?;
    let leaf_path = leaf_dir.join(&digest);
    let mkfifo_status = Command::new("mkfifo").arg(&leaf_path).status()?;
    assert!(mkfifo_status.success(), "mkfifo failed");

    let started = Instant::now();
    let put_err = artifacts
        .put_bytes(payload, "text/plain")
        .err()
        .ok_or("put_bytes on FIFO CAS leaf must fail")?;
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "put_bytes blocked on FIFO CAS leaf ({:?})",
        started.elapsed()
    );
    assert!(
        put_err.to_string().contains("non-regular")
            || put_err.to_string().contains("regular file")
            || put_err.to_string().contains("CAS"),
        "unexpected error for FIFO CAS leaf on put_bytes: {put_err}"
    );

    let verify_started = Instant::now();
    let verify_err = artifacts
        .verify_digest(&digest)
        .err()
        .ok_or("verify_digest on FIFO CAS leaf must fail")?;
    assert!(
        verify_started.elapsed() < Duration::from_secs(2),
        "verify_digest blocked on FIFO CAS leaf ({:?})",
        verify_started.elapsed()
    );
    assert!(
        verify_err.to_string().contains("non-regular")
            || verify_err.to_string().contains("regular file")
            || verify_err.to_string().contains("CAS"),
        "unexpected error for FIFO CAS leaf on verify_digest: {verify_err}"
    );
    Ok(())
}

// =========================================================================
// 14. Round 15 P0-1, P0-2, P1-1: Unrelated Lean reduction premises (Q -> P
//     route with kernel-checked P -> P) cannot establish P; pending
//     correspondence grants zero kernel-backed resolution, witness, or
//     conflict credit; parent counterexample evidence validation is
//     unconditional even when verified_step_evidence is missing.
// =========================================================================
#[tokio::test]
async fn round15_p0_1_p0_2_p1_1_reduction_premise_binding_pending_correspondence_and_parent_counterexample()
-> TestResult {
    const PROP_P: &str = "∀ n : Nat, n ≥ 1 → n + 0 = n";
    const PROP_Q: &str = "∀ n : Nat, n ≥ 1 → 0 + n = n";
    const PAD_STMT: &str =
        "For every positive integer n >= 1, the right additive identity n + 0 = n holds in Nat.";

    // --- Part A (P0-1): Route Q -> P with proof of Q and identity reduction P -> P ---
    {
        let td = tempdir()?;
        let verifier_td = tempdir()?;
        let verifier_dir = verifier_td.path().join("verifier");
        let ws = td.path().join("ws");
        let mut ws_rev = init_problem_with_openai_route(&ws, PAD_STMT)?;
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

        let contract = build_contract("n-root", PROP_P, "lean-kernel");
        let claim_p = contract["original_claim"].clone();
        let claim_q = json!({
            "statement": PROP_Q,
            "quantifiers": ["forall n >= 1"],
            "assumption_ids": [],
            "proof_policy": "lean-kernel",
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
            json!({"session_id": "antigravity:r15-p01", "focus_request_id": "f-r15-p01"}),
            rev,
            "foc",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;

        // Propose root reduction node and premise Q with reduction route Q -> P.
        let p_r = run(
            "propose",
            None,
            build_proposal("formal", "n-root", claim_p.clone()),
            rev,
            "pr-r",
        )?;
        rev = p_r["revision"].as_u64().ok_or("rev")?;
        let pid_r = p_r["result"]["proposal_id"]
            .as_str()
            .ok_or("pid_r")?
            .to_string();
        let mut prop_q = build_proposal("formal", "n-prem", claim_q.clone());
        if let Some(m) = prop_q.as_object_mut() {
            m.insert(
                "route".into(),
                json!({
                    "conclusion": "obligation-000001",
                    "premises": ["obligation-000002"],
                    "classification": "analytical"
                }),
            );
        }
        let p_q = run("propose", None, prop_q, rev, "pr-q")?;
        rev = p_q["revision"].as_u64().ok_or("rev")?;
        let pid_q = p_q["result"]["proposal_id"]
            .as_str()
            .ok_or("pid_q")?
            .to_string();
        let ob_q = "obligation-000002".to_string();
        let route_id = "route-000001".to_string();
        for (idx, pid) in [&pid_q, &pid_r].into_iter().enumerate() {
            let _ = record_attested_review(
                &attack_root,
                &ws,
                &verifier_dir,
                &mut ws_rev,
                &mut rev,
                &AttestedReviewSpec {
                    asg_id: &format!("asg-p-{idx}"),
                    run_id: &format!("run-p-{idx}"),
                    review_role: "proposal",
                    target_id: pid,
                    contract_digest: &cdig,
                },
            )?;
        }
        let adm_q = run("admit", Some(&pid_q), json!({}), rev, "adm-q")?;
        rev = adm_q["revision"].as_u64().ok_or("rev")?;
        let nid_q = adm_q["result"]["node_id"]
            .as_str()
            .ok_or("nid_q")?
            .to_string();
        let adm_r = run("admit", Some(&pid_r), json!({}), rev, "adm-r")?;
        rev = adm_r["revision"].as_u64().ok_or("rev")?;
        let nid_r = adm_r["result"]["node_id"]
            .as_str()
            .ok_or("nid_r")?
            .to_string();

        // 1. Prove premise Q genuinely in Lean 4 and accept it.
        rev = run(
            "begin",
            Some(&nid_q),
            json!({"move": 1, "author_id": "author-1"}),
            rev,
            "beg-q",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let ft_q = json!({
            "outcome": "proof",
            "module": "Main",
            "declaration": "prem_q",
            "proposition": PROP_Q,
            "claim_statement": PROP_Q,
            "assumption_ids": []
        });
        let step_q = attack_root.join("n-prem/deterministic/step-q");
        write_lean_step_project(
            &step_q,
            "theorem prem_q : ∀ n : Nat, n ≥ 1 → 0 + n = n := by\n  intro n _\n  exact Nat.zero_add n\n",
            "import Main\n#print axioms prem_q\n",
            &ft_q,
        )?;
        let out_q = verify_attack_step_in_verifier_dir(
            &attack_root,
            "n-prem",
            "step-q",
            StepVerifyKind::Lean,
            Some(&verifier_dir),
        )
        .await?;
        assert_eq!(out_q["status"], json!("pass"));
        let sha_q = compute_sha256_hex(&fs::read(step_q.join("result.json"))?);
        let ck_q = run(
            "checkpoint",
            Some(&nid_q),
            json!({
                "kind": "proof",
                "standard": "lean-kernel",
                "obligation_id": ob_q,
                "claim": claim_q,
                "formal_target": ft_q,
                "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
                "evidence_digests": [sha_q]
            }),
            rev,
            "ck-q",
        )?;
        rev = ck_q["revision"].as_u64().ok_or("rev")?;
        let ck_q_id = ck_q["result"]["checkpoint_id"]
            .as_str()
            .ok_or("ck_q")?
            .to_string();
        let _ = record_attested_review(
            &attack_root,
            &ws,
            &verifier_dir,
            &mut ws_rev,
            &mut rev,
            &AttestedReviewSpec {
                asg_id: "asg-ckq",
                run_id: "run-ckq",
                review_role: "result",
                target_id: &ck_q_id,
                contract_digest: &cdig,
            },
        )?;
        rev = run(
            "accept",
            Some(&ck_q_id),
            json!({"outcome": "proof", "classification": "analytical", "standard": "lean-kernel", "dependency_ids": []}),
            rev,
            "acc-q",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = run(
            "retreat",
            Some(&nid_q),
            json!({"criterion_id":"switch methods","reason": "move to reduction"}),
            rev,
            "ret-q",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;

        // 2. Attack 1: Kernel-checked identity reduction P -> P bound to wrong obligation_id/statement
        //    is refused outright at checkpoint time.
        rev = run(
            "begin",
            Some(&nid_r),
            json!({"move": 1, "author_id": "author-1"}),
            rev,
            "beg-r",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let ft_bad_ob = json!({
            "outcome": "reduction",
            "module": "Main",
            "declaration": "red_id",
            "proposition": PROP_P,
            "premise_targets": [{
                "obligation_id": "obligation-000001",
                "claim_statement": PROP_P,
                "assumption_ids": [],
                "proposition": PROP_P
            }],
            "claim_statement": PROP_P,
            "assumption_ids": []
        });
        let step_id = attack_root.join("n-root/deterministic/step-id");
        write_lean_step_project(
            &step_id,
            "theorem red_id : (∀ n : Nat, n ≥ 1 → n + 0 = n) → (∀ n : Nat, n ≥ 1 → n + 0 = n) := fun h => h\n",
            "import Main\n#print axioms red_id\n",
            &ft_bad_ob,
        )?;
        let out_id = verify_attack_step_in_verifier_dir(
            &attack_root,
            "n-root",
            "step-id",
            StepVerifyKind::Lean,
            Some(&verifier_dir),
        )
        .await?;
        assert_eq!(out_id["status"], json!("pass"));
        let sha_id = compute_sha256_hex(&fs::read(step_id.join("result.json"))?);
        let bad_ob_err = run(
            "checkpoint",
            Some(&nid_r),
            json!({
                "kind": "reduction",
                "standard": "lean-kernel",
                "obligation_id": "obligation-000001",
                "route_id": route_id,
                "claim": claim_p.clone(),
                "formal_target": ft_bad_ob,
                "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
                "evidence_digests": [sha_id]
            }),
            rev,
            "ck-bad-ob",
        )
        .err()
        .ok_or("reduction with wrong premise obligation_id/claim must be rejected")?;
        assert!(
            bad_ob_err
                .to_string()
                .contains("evidence_formal_target_mismatch"),
            "expected evidence_formal_target_mismatch, got: {bad_ob_err}"
        );

        // 3. Attack 2: Kernel-checked identity reduction P -> P paired with route Q -> P (setting
        //    premise_targets[0] = {obligation_id: ob_q, claim_statement: Q, proposition: P}):
        //    (i) MUST receive requires_correspondence_review (NOT direct_formal_match), AND
        //    (ii) even if promoted by a permissive referee review, the solver MUST NOT combine
        //    proof(Q) with reduction(P -> P) to establish P!
        let ft_id_on_q = json!({
            "outcome": "reduction",
            "module": "Main",
            "declaration": "red_id_q",
            "proposition": PROP_P,
            "premise_targets": [{
                "obligation_id": ob_q,
                "claim_statement": PROP_Q,
                "assumption_ids": [],
                "proposition": PROP_P
            }],
            "claim_statement": PROP_P,
            "assumption_ids": []
        });
        let step_id_q = attack_root.join("n-root/deterministic/step-id-q");
        write_lean_step_project(
            &step_id_q,
            "theorem red_id_q : (∀ n : Nat, n ≥ 1 → n + 0 = n) → (∀ n : Nat, n ≥ 1 → n + 0 = n) := fun h => h\n",
            "import Main\n#print axioms red_id_q\n",
            &ft_id_on_q,
        )?;
        let out_id_q = verify_attack_step_in_verifier_dir(
            &attack_root,
            "n-root",
            "step-id-q",
            StepVerifyKind::Lean,
            Some(&verifier_dir),
        )
        .await?;
        assert_eq!(out_id_q["status"], json!("pass"));
        assert_eq!(
            out_id_q["formal_target"]["correspondence_standing"],
            json!(FORMAL_CORRESPONDENCE_REQUIRES_REVIEW),
            "reduction whose premise proposition disagrees with premise claim_statement cannot get direct_formal_match"
        );
        let sha_id_q = compute_sha256_hex(&fs::read(step_id_q.join("result.json"))?);
        let ck_id_q = run(
            "checkpoint",
            Some(&nid_r),
            json!({
                "kind": "reduction",
                "standard": "lean-kernel",
                "obligation_id": "obligation-000001",
                "route_id": route_id,
                "claim": claim_p.clone(),
                "formal_target": ft_id_on_q,
                "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
                "evidence_digests": [sha_id_q]
            }),
            rev,
            "ck-id-q",
        )?;
        rev = ck_id_q["revision"].as_u64().ok_or("rev")?;
        let ck_id_q_id = ck_id_q["result"]["checkpoint_id"]
            .as_str()
            .ok_or("ck_id_q")?
            .to_string();
        let _ = record_attested_review(
            &attack_root,
            &ws,
            &verifier_dir,
            &mut ws_rev,
            &mut rev,
            &AttestedReviewSpec {
                asg_id: "asg-ckidq",
                run_id: "run-ckidq",
                review_role: "result",
                target_id: &ck_id_q_id,
                contract_digest: &cdig,
            },
        )?;
        rev = run(
            "accept",
            Some(&ck_id_q_id),
            json!({"outcome": "reduction", "route_id": route_id, "classification": "analytical", "standard": "lean-kernel", "dependency_ids": []}),
            rev,
            "acc-id-q",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let del_mismatch = run(
            "deliver-attempt",
            None,
            json!({"workspace": ws.to_string_lossy()}),
            rev,
            "del-id-q",
        )?;
        rev = del_mismatch["revision"].as_u64().ok_or("rev")?;
        ws_rev = ResearchStore::open(&ws, false)?.load_snapshot()?.revision;
        assert_eq!(
            del_mismatch["result"]["state"]["root_resolution_eligible"],
            json!(false),
            "solver must NOT combine proof(Q) with reduction(P -> P) to establish P"
        );
        assert_eq!(
            del_mismatch["result"]["state"]["root_resolution_outcome"],
            Value::Null
        );

        // 4. Positive control: Genuine Q -> P Lean reduction with matching premise_targets[0]
        //    proves P directly and enables root_resolution_eligible == true!
        let ft_qp = json!({
            "outcome": "reduction",
            "module": "Main",
            "declaration": "red_qp",
            "proposition": PROP_P,
            "premise_targets": [{
                "obligation_id": ob_q,
                "claim_statement": PROP_Q,
                "assumption_ids": [],
                "proposition": PROP_Q
            }],
            "claim_statement": PROP_P,
            "assumption_ids": []
        });
        let step_qp = attack_root.join("n-root/deterministic/step-qp");
        write_lean_step_project(
            &step_qp,
            "theorem red_qp : (∀ n : Nat, n ≥ 1 → 0 + n = n) → (∀ n : Nat, n ≥ 1 → n + 0 = n) := by\n  intro _ n _\n  exact Nat.add_zero n\n",
            "import Main\n#print axioms red_qp\n",
            &ft_qp,
        )?;
        let out_qp = verify_attack_step_in_verifier_dir(
            &attack_root,
            "n-root",
            "step-qp",
            StepVerifyKind::Lean,
            Some(&verifier_dir),
        )
        .await?;
        assert_eq!(out_qp["status"], json!("pass"));
        assert_eq!(
            out_qp["formal_target"]["correspondence_standing"],
            json!(FORMAL_CORRESPONDENCE_DIRECT)
        );
        let sha_qp = compute_sha256_hex(&fs::read(step_qp.join("result.json"))?);
        let ck_qp = run(
            "checkpoint",
            Some(&nid_r),
            json!({
                "kind": "reduction",
                "standard": "lean-kernel",
                "obligation_id": "obligation-000001",
                "route_id": route_id,
                "claim": claim_p,
                "formal_target": ft_qp,
                "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
                "evidence_digests": [sha_qp]
            }),
            rev,
            "ck-qp",
        )?;
        rev = ck_qp["revision"].as_u64().ok_or("rev")?;
        let ck_qp_id = ck_qp["result"]["checkpoint_id"]
            .as_str()
            .ok_or("ck_qp")?
            .to_string();
        let _ = record_attested_review(
            &attack_root,
            &ws,
            &verifier_dir,
            &mut ws_rev,
            &mut rev,
            &AttestedReviewSpec {
                asg_id: "asg-ckqp",
                run_id: "run-ckqp",
                review_role: "result",
                target_id: &ck_qp_id,
                contract_digest: &cdig,
            },
        )?;
        rev = run(
            "accept",
            Some(&ck_qp_id),
            json!({"outcome": "reduction", "route_id": route_id, "classification": "analytical", "standard": "lean-kernel", "dependency_ids": []}),
            rev,
            "acc-qp",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let del_qp = run(
            "deliver-attempt",
            None,
            json!({"workspace": ws.to_string_lossy()}),
            rev,
            "del-qp",
        )?;
        assert_eq!(
            del_qp["result"]["state"]["root_resolution_eligible"],
            json!(true)
        );
        assert_eq!(
            del_qp["result"]["state"]["root_resolution_outcome"],
            json!("proof")
        );
    }

    // --- Part B (P0-2): Pending requires_correspondence_review grants ZERO witness, resolution,
    //     closure, parent-attempt, or counterexample-conflict credit ---
    {
        let td = tempdir()?;
        let verifier_td = tempdir()?;
        let verifier_dir = verifier_td.path().join("verifier");
        let ws = td.path().join("ws");
        let mut ws_rev = init_problem_with_openai_route(&ws, NATURAL_LANGUAGE_STATEMENT)?;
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
        let contract = build_contract("n-root", NATURAL_LANGUAGE_STATEMENT, "lean-kernel");
        let claim_nl = contract["original_claim"].clone();
        let init_res = run("init", None, contract, 0, "init")?;
        let mut rev = init_res["revision"].as_u64().ok_or("rev")?;
        let cdig = init_res["result"]["contract_digest"]
            .as_str()
            .ok_or("cdig")?
            .to_string();
        rev = run(
            "focus",
            None,
            json!({"session_id": "antigravity:r15-p02", "focus_request_id": "f-r15-p02"}),
            rev,
            "foc",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let prop = run(
            "propose",
            None,
            build_proposal("formal", "n-root", claim_nl.clone()),
            rev,
            "pr",
        )?;
        rev = prop["revision"].as_u64().ok_or("rev")?;
        let pid = prop["result"]["proposal_id"]
            .as_str()
            .ok_or("pid")?
            .to_string();
        let _ = record_attested_review(
            &attack_root,
            &ws,
            &verifier_dir,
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

        let ft_nl = json!({
            "outcome": "proof",
            "module": "Main",
            "declaration": "nl_thm",
            "proposition": PROP_P,
            "claim_statement": NATURAL_LANGUAGE_STATEMENT,
            "assumption_ids": []
        });
        let step_nl = attack_root.join("n-root/deterministic/step-nl");
        write_lean_step_project(
            &step_nl,
            "theorem nl_thm : ∀ n : Nat, n ≥ 1 → n + 0 = n := by\n  intro n _\n  exact Nat.add_zero n\n",
            "import Main\n#print axioms nl_thm\n",
            &ft_nl,
        )?;
        let _ = verify_attack_step_in_verifier_dir(
            &attack_root,
            "n-root",
            "step-nl",
            StepVerifyKind::Lean,
            Some(&verifier_dir),
        )
        .await?;
        let sha_nl = compute_sha256_hex(&fs::read(step_nl.join("result.json"))?);
        let ck_pend = run(
            "checkpoint",
            Some(&nid),
            json!({
                "kind": "proof",
                "standard": "lean-kernel",
                "obligation_id": "obligation-000001",
                "claim": claim_nl.clone(),
                "formal_target": ft_nl.clone(),
                "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
                "evidence_digests": [sha_nl]
            }),
            rev,
            "ck-pend",
        )?;
        rev = ck_pend["revision"].as_u64().ok_or("rev")?;
        let ck_pend_id = ck_pend["result"]["checkpoint_id"]
            .as_str()
            .ok_or("ck")?
            .to_string();
        // Approve checkpoint WITHOUT formal_correspondence approval -> stays requires_correspondence_review!
        let _ = record_attested_review_with_correspondence(
            &attack_root,
            &ws,
            &verifier_dir,
            &mut ws_rev,
            &mut rev,
            &AttestedReviewSpec {
                asg_id: "asg-pend",
                run_id: "run-pend",
                review_role: "result",
                target_id: &ck_pend_id,
                contract_digest: &cdig,
            },
            false,
        )?;
        rev = run(
            "accept",
            Some(&ck_pend_id),
            json!({"outcome": "proof", "classification": "analytical", "standard": "lean-kernel", "dependency_ids": []}),
            rev,
            "acc-pend",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;

        let del_pend = run(
            "deliver-attempt",
            None,
            json!({"workspace": ws.to_string_lossy()}),
            rev,
            "del-pend",
        )?;
        rev = del_pend["revision"].as_u64().ok_or("rev")?;
        let pend_dig = del_pend["result"]["native_attempt_digest"]
            .as_str()
            .ok_or("pend_dig")?
            .to_string();
        assert_eq!(
            del_pend["result"]["state"]["root_resolution_eligible"],
            json!(false),
            "pending correspondence must not grant root_resolution_eligible"
        );
        assert_eq!(
            del_pend["result"]["state"]["root_resolution_outcome"],
            Value::Null
        );
        assert_eq!(
            del_pend["result"]["summary"]["acceptances"][0]["witness_eligible"],
            json!(false)
        );
        assert!(!is_native_attempt_resolved(&del_pend["result"]["summary"]));

        // `complete` MUST refuse to close the objective with only a pending acceptance!
        ws_rev = ResearchStore::open(&ws, false)?.load_snapshot()?.revision;
        let _ = record_attested_review(
            &attack_root,
            &ws,
            &verifier_dir,
            &mut ws_rev,
            &mut rev,
            &AttestedReviewSpec {
                asg_id: "asg-obj-pend",
                run_id: "run-obj-pend",
                review_role: "result",
                target_id: "objective-000001",
                contract_digest: &cdig,
            },
        )?;
        let comp_err = run(
            "complete",
            None,
            json!({"deliverables": ["proof.tex"]}),
            rev,
            "comp-pend",
        )
        .err()
        .ok_or("complete must refuse pending requires_correspondence_review acceptance")?;
        assert!(
            comp_err.to_string().contains("lacks accepted proof")
                || comp_err.to_string().contains("witness"),
            "unexpected complete refusal for pending correspondence: {comp_err}"
        );

        // Parent record_problem_attempt(resolved: true) MUST refuse!
        let store = ResearchStore::open(&ws, false)?;
        ws_rev = store.load_snapshot()?.revision;
        let res_err = record_problem_attempt_in_verifier_dir(
            &ws,
            json!({
                "id": "pa-pend-res",
                "statement_id": "stmt-1",
                "kind": "solver",
                "solver": {"native_attempt_digest": pend_dig, "applicability": "direct"},
                "outcomes": {"resolved": true}
            }),
            ws_rev,
            "pa-pend-res",
            Some(&verifier_dir),
        )
        .err()
        .ok_or("pending correspondence must not resolve parent problem attempt")?;
        assert!(
            res_err
                .to_string()
                .contains("problem_attempt_outcome_mismatch"),
            "expected problem_attempt_outcome_mismatch, got: {res_err}"
        );

        // Now accept a second proof WITH correspondence approval AND an unapproved counterexample
        // WITHOUT correspondence approval: the unapproved counterexample MUST NOT populate
        // disproved_obs or conflict with the approved proof!
        let ck_ok = run(
            "checkpoint",
            Some(&nid),
            json!({
                "kind": "proof",
                "standard": "lean-kernel",
                "obligation_id": "obligation-000001",
                "claim": claim_nl.clone(),
                "formal_target": ft_nl,
                "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
                "evidence_digests": [sha_nl]
            }),
            rev,
            "ck-ok",
        )?;
        rev = ck_ok["revision"].as_u64().ok_or("rev")?;
        let ck_ok_id = ck_ok["result"]["checkpoint_id"]
            .as_str()
            .ok_or("ck_ok")?
            .to_string();
        let _ = record_attested_review_with_correspondence(
            &attack_root,
            &ws,
            &verifier_dir,
            &mut ws_rev,
            &mut rev,
            &AttestedReviewSpec {
                asg_id: "asg-ok-corr",
                run_id: "run-ok-corr",
                review_role: "result",
                target_id: &ck_ok_id,
                contract_digest: &cdig,
            },
            true,
        )?;
        rev = run(
            "accept",
            Some(&ck_ok_id),
            json!({"outcome": "proof", "classification": "analytical", "standard": "lean-kernel", "dependency_ids": []}),
            rev,
            "acc-ok-corr",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;

        let ft_cex_uncorr = json!({
            "outcome": "counterexample",
            "module": "Main",
            "declaration": "cex_nl",
            "proposition": "False",
            "claim_statement": NATURAL_LANGUAGE_STATEMENT,
            "assumption_ids": []
        });
        let step_cex = attack_root.join("n-root/deterministic/step-cex-uncorr");
        write_lean_step_project(
            &step_cex,
            "theorem cex_nl : Not (False) := fun h => h\n",
            "import Main\n#print axioms cex_nl\n",
            &ft_cex_uncorr,
        )?;
        let _ = verify_attack_step_in_verifier_dir(
            &attack_root,
            "n-root",
            "step-cex-uncorr",
            StepVerifyKind::Lean,
            Some(&verifier_dir),
        )
        .await?;
        let sha_cex = compute_sha256_hex(&fs::read(step_cex.join("result.json"))?);
        let ck_cex = run(
            "checkpoint",
            Some(&nid),
            json!({
                "kind": "proof",
                "intended_outcome": "counterexample",
                "standard": "lean-kernel",
                "obligation_id": "obligation-000001",
                "claim": claim_nl,
                "formal_target": ft_cex_uncorr,
                "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
                "evidence_digests": [sha_cex]
            }),
            rev,
            "ck-cex-uncorr",
        )?;
        rev = ck_cex["revision"].as_u64().ok_or("rev")?;
        let ck_cex_id = ck_cex["result"]["checkpoint_id"]
            .as_str()
            .ok_or("ck_cex")?
            .to_string();
        // Approve counterexample WITHOUT formal_correspondence approval!
        let _ = record_attested_review_with_correspondence(
            &attack_root,
            &ws,
            &verifier_dir,
            &mut ws_rev,
            &mut rev,
            &AttestedReviewSpec {
                asg_id: "asg-cex-uncorr",
                run_id: "run-cex-uncorr",
                review_role: "result",
                target_id: &ck_cex_id,
                contract_digest: &cdig,
            },
            false,
        )?;
        rev = run(
            "accept",
            Some(&ck_cex_id),
            json!({"outcome": "counterexample", "classification": "analytical", "standard": "lean-kernel", "dependency_ids": []}),
            rev,
            "acc-cex-uncorr",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let del_after = run(
            "deliver-attempt",
            None,
            json!({"workspace": ws.to_string_lossy()}),
            rev,
            "del-after-cex",
        )?;
        assert_eq!(
            del_after["result"]["state"]["root_resolution_eligible"],
            json!(true),
            "unapproved requires_correspondence_review counterexample must NOT populate disproved_obs or conflict with approved proof"
        );
        assert_eq!(
            del_after["result"]["state"]["root_resolution_outcome"],
            json!("proof")
        );
    }

    // --- Part C (P1-1): Correctly labeled counterexample formal_target WITHOUT
    //     verified_step_evidence.entries (or without attack_root / with forged HMAC)
    //     is UNCONDITIONALLY refused by parent record_problem_attempt ---
    {
        let td = tempdir()?;
        let verifier_td = tempdir()?;
        let verifier_dir = verifier_td.path().join("verifier");
        let ws = td.path().join("ws");
        let _ws_rev = init_problem_with_openai_route(&ws, PAD_STMT)?;
        let store = ResearchStore::open(&ws, false)?;

        let counterexample_ft = json!({
            "outcome": "counterexample",
            "module": "Main",
            "declaration": "forged_cex",
            "proposition": PAD_STMT,
            "claim_statement": PAD_STMT,
            "assumption_ids": []
        });
        let cases: &[(&str, Value, &str)] = &[
            (
                "missing_verified_step_evidence",
                json!({
                    "attack_root": "/tmp/forged-cex-no-vse",
                    "objective_id": "obj-cex-1",
                    "contract": {"root_obligation": "obligation-000001", "original_claim": {"statement": PAD_STMT, "assumption_ids": [], "scope": {"kind": "named", "name": "root"}}},
                    "obligations": [{"id": "obligation-000001", "claim": {"statement": PAD_STMT, "assumption_ids": [], "scope": {"kind": "named", "name": "root"}}}],
                    "state": {"proof_status": "disproved", "root_resolution_eligible": true, "root_resolution_outcome": "counterexample"},
                    "acceptances": [{
                        "id": "acceptance-000001",
                        "obligation_id": "obligation-000001",
                        "status": "accepted",
                        "outcome": "counterexample",
                        "standard": "lean-kernel",
                        "axiom_check_status": "passed_zero_axioms",
                        "witness_eligible": true,
                        "formal_target": counterexample_ft
                    }]
                }),
                "evidence_receipt_missing",
            ),
            (
                "missing_attack_root",
                json!({
                    "attack_root": "",
                    "objective_id": "obj-cex-2",
                    "contract": {"root_obligation": "obligation-000001", "original_claim": {"statement": PAD_STMT, "assumption_ids": [], "scope": {"kind": "named", "name": "root"}}},
                    "obligations": [{"id": "obligation-000001", "claim": {"statement": PAD_STMT, "assumption_ids": [], "scope": {"kind": "named", "name": "root"}}}],
                    "state": {"proof_status": "disproved", "root_resolution_eligible": true, "root_resolution_outcome": "counterexample"},
                    "acceptances": [{
                        "id": "acceptance-000001",
                        "obligation_id": "obligation-000001",
                        "status": "accepted",
                        "outcome": "counterexample",
                        "standard": "lean-kernel",
                        "axiom_check_status": "passed_zero_axioms",
                        "witness_eligible": true,
                        "formal_target": counterexample_ft,
                        "verified_step_evidence": {
                            "schema_version": 1,
                            "entries": [{"receipt_sha256": "a".repeat(64), "result_sha256": "b".repeat(64)}]
                        }
                    }]
                }),
                "native_attempt_identity_missing",
            ),
        ];
        for (idx, (label, nat_doc, expected_code)) in cases.iter().enumerate() {
            let dig = compute_canonical_digest(nat_doc)?;
            let cur_key = compute_canonical_digest(&json!({
                "attack_root": nat_doc["attack_root"],
                "objective_id": nat_doc["objective_id"]
            }))?;
            let cur_rev = store.mutate_serialized(
                "test.seed_forged_cex",
                json!({}),
                &format!("seed-fcex-{idx}"),
                |tx, _| {
                    tx.put_record("native_attempt", &dig, nat_doc.clone())?;
                    tx.put_record(
                        "native_attempt_current",
                        &cur_key,
                        json!({
                            "attack_root": nat_doc["attack_root"],
                            "objective_id": nat_doc["objective_id"],
                            "native_attempt_digest": dig
                        }),
                    )?;
                    Ok(json!({}))
                },
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
            let err = record_problem_attempt_in_verifier_dir(
                &ws,
                json!({
                    "id": format!("pa-forged-cex-{idx}"),
                    "statement_id": "stmt-1",
                    "kind": "solver",
                    "solver": {"native_attempt_digest": dig, "applicability": "direct"},
                    "outcomes": {"resolved": true}
                }),
                cur_rev,
                &format!("req-fcex-{idx}"),
                Some(&verifier_dir),
            )
            .err()
            .ok_or_else(|| {
                format!("{label}: forged counterexample without authenticated evidence must fail")
            })?;
            assert!(
                err.to_string().contains(expected_code),
                "{label}: expected '{expected_code}', got: {err}"
            );
        }
    }
    Ok(())
}

// =========================================================================
// 15. Round 15 P1-3: Concurrent same-step verifier calls on a single-thread
//     Tokio current_thread runtime complete cleanly under a watchdog timeout
//     without deadlocking on flock.
// =========================================================================
#[cfg(unix)]
#[test]
fn round15_p1_3_concurrent_same_step_verifier_no_deadlock_on_current_thread_runtime() -> TestResult
{
    let td = tempdir()?;
    let verifier_td = tempdir()?;
    let verifier_dir = verifier_td.path().join("verifier");
    let attack_root = td.path().join("attack");
    let step_dir = attack_root.join("n-conc/deterministic/step-same");
    fs::create_dir_all(&step_dir)?;
    fs::write(
        step_dir.join("check.sh"),
        b"#!/bin/sh\nsleep 0.25\necho 'concurrent ok'\n",
    )?;

    // Round 16 P2-3: Enforce timeout via an independent OS-thread watchdog external to the
    // single-threaded Tokio runtime so a regression to blocking flock cannot starve the timer.
    let (done_tx, done_rx) = std::sync::mpsc::channel::<Result<(Value, Value), String>>();
    let attack_root_worker = attack_root.clone();
    let verifier_dir_worker = verifier_dir.clone();
    let worker = std::thread::spawn(move || {
        let rt_res = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build();
        let outcome = match rt_res {
            Err(e) => Err(format!("failed to build current_thread runtime: {e}")),
            Ok(rt) => rt.block_on(async {
                let a = verify_attack_step_in_verifier_dir(
                    &attack_root_worker,
                    "n-conc",
                    "step-same",
                    StepVerifyKind::Certificate,
                    Some(&verifier_dir_worker),
                );
                let b = verify_attack_step_in_verifier_dir(
                    &attack_root_worker,
                    "n-conc",
                    "step-same",
                    StepVerifyKind::Certificate,
                    Some(&verifier_dir_worker),
                );
                let (res_a, res_b) = tokio::join!(a, b);
                match (res_a, res_b) {
                    (Ok(out_a), Ok(out_b)) => Ok((out_a, out_b)),
                    (Err(e), _) | (_, Err(e)) => Err(e.to_string()),
                }
            }),
        };
        let _ = done_tx.send(outcome);
    });
    let (out_a, out_b) = done_rx
        .recv_timeout(Duration::from_secs(30))
        .map_err(|_| "concurrent same-step verification deadlocked on current_thread runtime (external OS watchdog expired)")?
        .map_err(|e| format!("concurrent same-step verification failed: {e}"))?;
    worker
        .join()
        .map_err(|_| "concurrent verifier worker thread panicked")?;
    assert_eq!(out_a["status"], json!("pass"));
    assert_eq!(out_b["status"], json!("pass"));
    assert_ne!(
        out_a["execution_id"], out_b["execution_id"],
        "serialized concurrent runs must produce distinct execution receipts"
    );
    Ok(())
}

// =========================================================================
// 16. Round 15 P1-4, P1-5: Missing v2 prospective plan pin metadata fails
//     closed (no retrospective fallback), tampered execution_binding with
//     stale binding_digest fails closed, and malformed v2 binding lacking
//     layout_version/outputs cannot downgrade to legacy fallback.
// =========================================================================
#[tokio::test]
async fn round15_p1_4_p1_5_v2_pin_downgrade_tampered_binding_digest_and_malformed_legacy_refused()
-> TestResult {
    let setup_passing_v2_study = |base: &Path| -> Result<(u64, String, Value), Box<dyn Error>> {
        let _ = init_study_workspace(base, "r15-p14-p15", None)?;
        let store = ResearchStore::open(base, false)?;
        let mut rev = store.load_snapshot()?.revision;
        fs::create_dir_all(base.join("experiment/code"))?;
        fs::write(
            base.join("experiment/code/run.py"),
            "import json, pathlib\npathlib.Path('results').mkdir(exist_ok=True)\npathlib.Path('results/val.json').write_text(json.dumps({'ok': True}))\nprint(json.dumps({'metric': 1.0}))\n",
        )?;
        rev = record_cycle(
            base,
            json!({"id": "cyc-1", "hypothesis": "H1", "validation_requirements": ["req-val-1"]}),
            rev,
            "cyc-1",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = record_cycle_plan(
            base,
            json!({
                "id": "plan-1",
                "cycle_id": "cyc-1",
                "admissions": ["adm-1"],
                "requirements": [{"id": "req-val-1", "kind": "validation"}],
                "decision_rule": "pass if ok"
            }),
            rev,
            "plan-1",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = bind_experiment_run_request(
            base,
            &RunBindingRequest {
                admission_id: "adm-1".into(),
                cycle_id: Some("cyc-1".into()),
                script: "experiment/code/run.py".into(),
                backend: "local".into(),
                timeout_seconds: 30.0,
                seed: Some(7),
                inputs: Vec::new(),
                declared_outputs: None,
                outputs: Some(vec![RunOutputEntry::Spec(DeclaredOutputSpec {
                    id: Some("val_out".into()),
                    path: "results/val.json".into(),
                    requirement_id: Some("req-val-1".into()),
                    media_type: Some("application/json".into()),
                    optional: false,
                })]),
                metric_output: None,
                interpreter: None,
                args: None,
                usage_unit: None,
            },
            rev,
            "bind-1",
            false,
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        Ok((rev, "adm-1".into(), json!({})))
    };

    async fn run_and_get_exec(base: &Path) -> Result<(u64, String, Value), Box<dyn Error>> {
        let _ = run_admitted_experiment(
            base,
            &RunExperimentOptions {
                script: "experiment/code/run.py".into(),
                backend: "local".into(),
                timeout_seconds: 30.0,
                seed: Some(7),
                admission_id: "adm-1".into(),
                expected_revision: None,
                request_id: "run-1".into(),
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            },
        )
        .await?;
        let store = ResearchStore::open(base, false)?;
        let snap = store.load_snapshot()?;
        let obs = snap
            .get_record("execution_observation", "adm-1")
            .ok_or("obs")?;
        let exec_id = obs["execution_id"].as_str().ok_or("exec_id")?.to_string();
        let exec_rec = snap.get_record("execution", &exec_id).ok_or("exec_rec")?;
        let out_art = exec_rec["outputs"]["val_out"]["artifact"].clone();
        Ok((snap.revision, exec_id, out_art))
    }

    let make_assessment_payload = |exec_id: &str, _out_art: &Value| {
        json!({
            "id": "assess-1",
            "cycle_id": "cyc-1",
            "execution_ids": [exec_id],
            "disposition": "supported",
            "validity_checks": [{
                "name": "chk-1",
                "passed": true,
                "execution_id": exec_id,
                "output_id": "val_out",
                "requirement_id": "req-val-1"
            }],
            "summary": "Validated"
        })
    };

    // Control 0: Unmodified v2 run passes assessment cleanly.
    {
        let td = tempdir()?;
        let _ = setup_passing_v2_study(td.path())?;
        let (rev, exec_id, out_art) = run_and_get_exec(td.path()).await?;
        let _ = record_cycle_assessment(
            td.path(),
            make_assessment_payload(&exec_id, &out_art),
            rev,
            "assess-ok",
        )?;
    }

    // (a) P1-4: Missing/false prospective_plan_pinned on v2 execution_prelaunch & execution
    //     MUST fail closed (no retrospective fallback to live governing cycle_plan)!
    {
        let td = tempdir()?;
        let _ = setup_passing_v2_study(td.path())?;
        let (_, exec_id, out_art) = run_and_get_exec(td.path()).await?;
        let store = ResearchStore::open(td.path(), false)?;
        let snap = store.load_snapshot()?;
        let mut pre = snap
            .get_record("execution_prelaunch", "adm-1")
            .cloned()
            .ok_or("pre")?;
        let mut exe = snap
            .get_record("execution", &exec_id)
            .cloned()
            .ok_or("exe")?;
        if let Some(m) = pre.as_object_mut() {
            m.remove("prospective_plan_pinned");
        }
        if let Some(m) = exe.as_object_mut() {
            m.insert("prospective_plan_pinned".into(), json!(false));
        }
        let rev = store.mutate_serialized("test.strip_pin", json!({}), "sp-1", |tx, _| {
            tx.put_record("execution_prelaunch", "adm-1", pre.clone())?;
            tx.put_record("execution", &exec_id, exe.clone())?;
            Ok(json!({}))
        })?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let err = record_cycle_assessment(
            td.path(),
            make_assessment_payload(&exec_id, &out_art),
            rev,
            "assess-stripped-pin",
        )
        .err()
        .ok_or("v2 execution missing prospective_plan_pinned must fail closed")?;
        assert!(
            !err.to_string().is_empty(),
            "expected fail-closed refusal on stripped v2 pin"
        );
    }

    // (b) P1-5: Tampering execution_binding contents while leaving stale binding_digest
    //     MUST fail closed!
    {
        let td = tempdir()?;
        let _ = setup_passing_v2_study(td.path())?;
        let (_, exec_id, out_art) = run_and_get_exec(td.path()).await?;
        let store = ResearchStore::open(td.path(), false)?;
        let snap = store.load_snapshot()?;
        let mut bind = snap
            .get_record("execution_binding", "adm-1")
            .cloned()
            .ok_or("bind")?;
        bind["timeout_seconds"] = json!(99.0);
        let rev = store.mutate_serialized("test.tamper_bind", json!({}), "tb-1", |tx, _| {
            tx.put_record("execution_binding", "adm-1", bind.clone())?;
            Ok(json!({}))
        })?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let err = record_cycle_assessment(
            td.path(),
            make_assessment_payload(&exec_id, &out_art),
            rev,
            "assess-tampered-bind",
        )
        .err()
        .ok_or("tampered execution_binding with stale binding_digest must fail closed")?;
        assert!(!err.to_string().is_empty());
    }

    // (c) P1-5: Malformed v2 binding lacking layout_version and outputs (even with valid
    //     recomputed binding_digest synced across admission/prelaunch/terminal) MUST NOT
    //     downgrade to legacy unstructured fallback!
    {
        let td = tempdir()?;
        let _ = setup_passing_v2_study(td.path())?;
        let (_, exec_id, out_art) = run_and_get_exec(td.path()).await?;
        let store = ResearchStore::open(td.path(), false)?;
        let snap = store.load_snapshot()?;
        let mut bind = snap
            .get_record("execution_binding", "adm-1")
            .cloned()
            .ok_or("bind")?;
        if let Some(m) = bind.as_object_mut() {
            m.remove("layout_version");
            m.remove("outputs");
            m.remove("id");
            m.remove("binding_digest");
        }
        let new_dig = compute_canonical_digest(&bind)?;
        if let Some(m) = bind.as_object_mut() {
            m.insert("id".into(), json!("adm-1"));
            m.insert("binding_digest".into(), json!(new_dig));
        }
        let mut adm = snap
            .get_record("execution_admission", "adm-1")
            .cloned()
            .ok_or("adm")?;
        adm["binding_digest"] = json!(new_dig);
        let mut pre = snap
            .get_record("execution_prelaunch", "adm-1")
            .cloned()
            .ok_or("pre")?;
        pre["binding_digest"] = json!(new_dig);
        let mut exe = snap
            .get_record("execution", &exec_id)
            .cloned()
            .ok_or("exe")?;
        exe["terminal"]["binding_digest"] = json!(new_dig);
        let rev = store.mutate_serialized("test.downgrade_bind", json!({}), "db-1", |tx, _| {
            tx.put_record("execution_binding", "adm-1", bind.clone())?;
            tx.put_record("execution_admission", "adm-1", adm.clone())?;
            tx.put_record("execution_prelaunch", "adm-1", pre.clone())?;
            tx.put_record("execution", &exec_id, exe.clone())?;
            Ok(json!({}))
        })?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let err = record_cycle_assessment(
            td.path(),
            make_assessment_payload(&exec_id, &out_art),
            rev,
            "assess-malformed-v2-bind",
        )
        .err()
        .ok_or(
            "malformed v2 binding lacking layout_version/outputs must not downgrade to legacy",
        )?;
        assert!(!err.to_string().is_empty());
    }
    Ok(())
}

// =========================================================================
// 17. Round 15 P1-6: Null/non-string identifiers in source link evidence,
//     contradictory enclosing aliases, and version_id-only lookup onto a
//     source record with a different version_id are rejected.
// =========================================================================
#[test]
fn round15_p1_6_source_evidence_null_nonstring_identifiers_and_contradictory_aliases_refused()
-> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws");
    let _ = init_study_workspace(&ws, "r15-p16", None)?;
    let store = ResearchStore::open(&ws, false)?;
    let artifacts = store.build_artifact_store();
    let src_bytes = b"Verified source paragraph for P1-6 strict identifier tests.\n";
    let src_art = artifacts.put_bytes(src_bytes, "text/plain")?;
    let mut rev = store.mutate_serialized("test.seed_p16", json!({}), "seed-p16", |tx, _| {
        let src_doc = json!({
            "id": "src-key-only",
            "version_id": "ver-actual-1",
            "requested_identifier": "ver-actual-1",
            "text": src_art,
            "original": src_art
        });
        tx.put_record("source", "src-key-only", src_doc.clone())?;
        tx.put_record("fulltext_capture", "ver-actual-1", src_doc)?;
        tx.put_record(
            "reading",
            "read-other",
            json!({"id": "read-other", "version_id": "ver-actual-1"}),
        )?;
        Ok(json!({}))
    })?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = record_cycle(
        &ws,
        json!({"id": "cyc-1", "hypothesis": "H1"}),
        rev,
        "cyc-1",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    let bad_items: &[(&str, Value)] = &[
        (
            "null_source_id",
            json!({
                "kind": "source",
                "link": {"source_id": null, "version_id": "ver-actual-1", "artifact": src_art}
            }),
        ),
        (
            "non_string_version_id",
            json!({
                "kind": "source",
                "link": {"source_id": "src-key-only", "version_id": 12345, "artifact": src_art}
            }),
        ),
        (
            "enclosing_source_id_alias",
            json!({
                "kind": "source",
                "source_id": "src-other",
                "link": {"source_id": "src-key-only", "version_id": "ver-actual-1", "artifact": src_art}
            }),
        ),
        (
            "enclosing_version_id_alias",
            json!({
                "kind": "source",
                "version_id": "ver-other",
                "link": {"source_id": "src-key-only", "version_id": "ver-actual-1", "artifact": src_art}
            }),
        ),
        (
            "enclosing_reading_id_alias",
            json!({
                "kind": "source",
                "reading_id": "read-other",
                "link": {"source_id": "src-key-only", "version_id": "ver-actual-1", "artifact": src_art}
            }),
        ),
        (
            "version_only_points_to_source_key_not_version",
            json!({
                "kind": "source",
                "link": {"version_id": "src-key-only", "artifact": src_art}
            }),
        ),
    ];

    // Run the validity_checks negative + positive controls in an isolated workspace `ws_vc`
    // that has a genuine passing v2 validation execution, so every bad source link is paired
    // WITH a valid validation output (Round 16 Section 6) without polluting `ws`'s verification gate.
    {
        let ws_vc = td.path().join("ws-vc");
        let _ = init_study_workspace(&ws_vc, "r15-p16-vc", None)?;
        let vc_store = ResearchStore::open(&ws_vc, false)?;
        let vc_artifacts = vc_store.build_artifact_store();
        let vc_src_art = vc_artifacts.put_bytes(src_bytes, "text/plain")?;
        let mut vc_rev =
            vc_store.mutate_serialized("test.seed_p16_vc", json!({}), "seed-p16-vc", |tx, _| {
                let src_doc = json!({
                    "id": "src-key-only",
                    "version_id": "ver-actual-1",
                    "requested_identifier": "ver-actual-1",
                    "text": vc_src_art,
                    "original": vc_src_art
                });
                tx.put_record("source", "src-key-only", src_doc.clone())?;
                tx.put_record("fulltext_capture", "ver-actual-1", src_doc)?;
                tx.put_record(
                    "reading",
                    "read-other",
                    json!({"id": "read-other", "version_id": "ver-actual-1"}),
                )?;
                Ok(json!({}))
            })?["revision"]
                .as_u64()
                .ok_or("rev")?;
        vc_rev = record_cycle(
            &ws_vc,
            json!({"id": "cyc-1", "hypothesis": "H1"}),
            vc_rev,
            "cyc-1",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let src_val_script = ws_vc.join("experiment/code/val_src_ctrl.py");
        fs::create_dir_all(src_val_script.parent().ok_or("parent")?)?;
        fs::write(
            &src_val_script,
            b"import json, pathlib\npathlib.Path('val.json').write_text(json.dumps({'ok': True, 'metric': 1.0}))\nprint(json.dumps({'metric': 1.0}))\n",
        )?;
        vc_rev = record_cycle_plan(
            &ws_vc,
            json!({
                "id": "plan-src-ctrl",
                "cycle_id": "cyc-1",
                "requirements": [{"id": "req-val-src", "kind": "validation"}]
            }),
            vc_rev,
            "plan-src-ctrl",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let _ = bind_experiment_run_request(
            &ws_vc,
            &RunBindingRequest {
                admission_id: "adm-src-ctrl".into(),
                cycle_id: Some("cyc-1".into()),
                script: "experiment/code/val_src_ctrl.py".into(),
                backend: "local".into(),
                timeout_seconds: 30.0,
                seed: Some(1),
                inputs: vec![],
                declared_outputs: None,
                outputs: Some(vec![RunOutputEntry::Spec(DeclaredOutputSpec {
                    id: Some("val_out".into()),
                    path: "val.json".into(),
                    media_type: Some("application/json".into()),
                    requirement_id: Some("req-val-src".into()),
                    optional: false,
                })]),
                metric_output: None,
                interpreter: Some("python3".into()),
                args: None,
                usage_unit: None,
            },
            vc_rev,
            "bind-src-ctrl",
            false,
        )?;
        let src_run_rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let src_run_sum = src_run_rt.block_on(run_admitted_experiment(
            &ws_vc,
            &RunExperimentOptions {
                script: "code/val_src_ctrl.py".into(),
                backend: "local".into(),
                timeout_seconds: 30.0,
                seed: Some(1),
                admission_id: "adm-src-ctrl".into(),
                expected_revision: None,
                request_id: "run-src-ctrl".into(),
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            },
        ))?;
        let src_run_id = src_run_sum["run_id"].as_str().ok_or("run_id")?.to_string();
        let src_exec_id = format!("launched-{src_run_id}");
        let src_snap = vc_store.load_snapshot()?;
        vc_rev = src_snap.revision;
        let src_val_art = src_snap
            .get_record("execution", &src_exec_id)
            .and_then(|r| r.pointer("/outputs/val_out"))
            .cloned()
            .ok_or("val_out")?;
        let passing_val_evidence = json!({
            "kind": "result",
            "execution_id": src_exec_id,
            "output_id": "val_out",
            "artifact": {
                "path": src_val_art["path"],
                "sha256": src_val_art["sha256"],
                "size": src_val_art["size"],
                "media_type": src_val_art["media_type"]
            },
            "locator": {"kind": "json", "pointer": "/ok", "value": true}
        });
        // Positive validity_checks control: passing validation output + valid source link succeeds!
        vc_rev = record_cycle_assessment(
            &ws_vc,
            json!({
                "id": "assess-vc-pos-ctrl",
                "cycle_id": "cyc-1",
                "disposition": "supported",
                "execution_ids": [src_exec_id],
                "validity_checks": [{
                    "name": "chk-src-pos",
                    "requirement_id": "req-val-src",
                    "passed": true,
                    "evidence": [
                        passing_val_evidence,
                        {
                            "kind": "source",
                            "link": {"source_id": "src-key-only", "version_id": "ver-actual-1", "artifact": vc_src_art}
                        }
                    ]
                }],
                "summary": "Passing validation output paired with valid source link"
            }),
            vc_rev,
            "req-vc-pos-ctrl",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        for (idx, (label, item)) in bad_items.iter().enumerate() {
            let err = record_cycle_assessment(
                &ws_vc,
                json!({
                    "id": format!("assess-bad-vc-{idx}"),
                    "cycle_id": "cyc-1",
                    "disposition": "supported",
                    "execution_ids": [src_exec_id],
                    "validity_checks": [{
                        "name": "chk-src",
                        "requirement_id": "req-val-src",
                        "passed": true,
                        "evidence": [passing_val_evidence, item]
                    }],
                    "summary": "Should fail"
                }),
                vc_rev,
                &format!("req-bad-vc-{idx}"),
            )
            .err()
            .ok_or_else(|| {
                format!("{label}: invalid source link evidence in validity_checks must be refused")
            })?;
            assert!(
                err.to_string().contains("validity_evidence_missing"),
                "{label}: expected validity_evidence_missing, got: {err}"
            );
        }
    }

    for (idx, (label, item)) in bad_items.iter().enumerate() {
        let ass_id = format!("assess-bad-res-{idx}");
        rev = record_cycle_assessment(
            &ws,
            json!({
                "id": ass_id,
                "cycle_id": "cyc-1",
                "disposition": "supported",
                "result": {
                    "statement": "Claim backed by invalid source link",
                    "evidence": [item]
                }
            }),
            rev,
            &format!("req-bad-res-{idx}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let cp_err = record_checkpoint(
            &ws,
            json!({
                "id": format!("cp-bad-{idx}"),
                "cycle_id": "cyc-1",
                "status": "valid",
                "assessment_id": ass_id
            }),
            rev,
            &format!("req-cp-bad-{idx}"),
        )
        .err()
        .ok_or_else(|| {
            format!("{label}: positive checkpoint over invalid source link must fail")
        })?;
        assert!(
            cp_err
                .to_string()
                .contains("checkpoint_assessment_not_positive"),
            "{label}: expected checkpoint_assessment_not_positive, got: {cp_err}"
        );
        let gate = evaluate_research_gate(&ws, "verification")?;
        assert_eq!(
            gate["ready"],
            json!(false),
            "{label}: invalid source link must not make verification gate ready: {gate}"
        );
    }

    // Positive control: clean valid source link (both source_id+version_id and version_id-only
    // matching fulltext_capture) succeeds and passes the verification gate!
    rev = record_cycle_assessment(
        &ws,
        json!({
            "id": "assess-good-src",
            "cycle_id": "cyc-1",
            "disposition": "supported",
            "result": {
                "statement": "Clean valid source link",
                "evidence": [
                    {
                        "kind": "source",
                        "link": {"source_id": "src-key-only", "version_id": "ver-actual-1", "artifact": src_art}
                    },
                    {
                        "kind": "source",
                        "link": {"version_id": "ver-actual-1", "artifact": src_art}
                    }
                ]
            }
        }),
        rev,
        "req-good-src",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let _ = record_checkpoint(
        &ws,
        json!({
            "id": "cp-good-src",
            "cycle_id": "cyc-1",
            "status": "valid",
            "assessment_id": "assess-good-src"
        }),
        rev,
        "req-cp-good-src",
    )?;
    let gate_ok = evaluate_research_gate(&ws, "verification")?;
    assert_eq!(
        gate_ok["ready"],
        json!(true),
        "valid source links must pass verification gate: {gate_ok}"
    );
    Ok(())
}

// =========================================================================
// 18. Round 15 P2-1: Live probe inputs/scripts with identical basename and
//     identical bytes in different original directories fail replay with
//     request_id_conflict.
// =========================================================================
#[tokio::test]
async fn round15_p2_1_probe_live_different_directory_same_basename_same_bytes_conflict()
-> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws");
    let _ = init_study_workspace(&ws, "r15-p21", None)?;
    let dir_a = ws.join("dir_a");
    let dir_b = ws.join("dir_b");
    fs::create_dir_all(&dir_a)?;
    fs::create_dir_all(&dir_b)?;
    let script_a = dir_a.join("probe.py");
    let script_b = dir_b.join("probe.py");
    let input_a = dir_a.join("data.txt");
    let input_b = dir_b.join("data.txt");
    let script_bytes = b"import sys\nprint(open(sys.argv[1]).read().strip())\n";
    let input_bytes = b"identical-payload-bytes\n";
    fs::write(&script_a, script_bytes)?;
    fs::write(&script_b, script_bytes)?;
    fs::write(&input_a, input_bytes)?;
    fs::write(&input_b, input_bytes)?;

    let opts_a = ProbeOptions {
        id: "probe-live-path".into(),
        question: "Does original path identity bind live probe replay?".into(),
        script: script_a.clone(),
        inputs: vec![input_a.clone()],
        output_dir: ".".into(),
        timeout_seconds: 30.0,
        stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
        observation: "checked".into(),
        cycle_id: None,
        program_path: None,
        read_outputs: Vec::new(),
    };
    let first = run_exploratory_probe(&ws, &opts_a).await?;
    assert_eq!(first["result"]["status"], json!("completed"));
    // Exact same paths replay cleanly.
    let replay = run_exploratory_probe(&ws, &opts_a).await?;
    assert_eq!(replay["result"]["status"], json!("completed"));

    // Different live input directory with identical basename and identical bytes MUST fail!
    let mut opts_diff_input = opts_a.clone();
    opts_diff_input.inputs = vec![input_b];
    let err_in = run_exploratory_probe(&ws, &opts_diff_input)
        .await
        .err()
        .ok_or("live input from different directory with identical basename/bytes must fail")?;
    assert!(
        err_in.to_string().contains("request_id_conflict"),
        "expected request_id_conflict on different live input dir, got: {err_in}"
    );

    // Different live script directory with identical basename and identical bytes MUST fail!
    let mut opts_diff_script = opts_a;
    opts_diff_script.script = script_b;
    let err_sc = run_exploratory_probe(&ws, &opts_diff_script)
        .await
        .err()
        .ok_or("live script from different directory with identical basename/bytes must fail")?;
    assert!(
        err_sc.to_string().contains("request_id_conflict"),
        "expected request_id_conflict on different live script dir, got: {err_sc}"
    );
    Ok(())
}

// =========================================================================
// 19. Round 15 P2-3: Historical 0.95.0 sealed run and unsealed run sharing
//     one probe_id do not leak sealing status across run keys.
// =========================================================================
#[test]
fn round15_p2_3_historical_probe_sealing_does_not_leak_across_run_keys() -> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws");
    let _ = init_study_workspace(&ws, "r15-p23", None)?;
    let store = ResearchStore::open(&ws, false)?;

    let old_dir = ws.join("research/probes/hist-shared/run-old");
    let new_dir = ws.join("research/probes/hist-shared/run-new");
    fs::create_dir_all(old_dir.join("work"))?;
    fs::create_dir_all(new_dir.join("work"))?;
    let old_file = old_dir.join("work/old_secret.txt");
    let new_file = new_dir.join("work/new_allowed.txt");
    fs::write(&old_file, b"sealed historical run bytes\n")?;
    fs::write(&new_file, b"unsealed historical sibling run bytes\n")?;

    let _ = store.mutate_serialized("test.seed_shared_probe", json!({}), "ssp-1", |tx, _| {
        tx.put_record(
            "probe_launch",
            "hist-shared:run-old",
            json!({
                "id": "hist-shared:run-old",
                "probe_id": "hist-shared",
                "config_sha256": "a".repeat(64),
                "run_dir": "research/probes/hist-shared/run-old"
            }),
        )?;
        tx.put_record(
            "probe_artifact",
            "hist-shared:run-old",
            json!({
                "id": "hist-shared:run-old",
                "probe_id": "hist-shared",
                "sealed": true,
                "artifacts": []
            }),
        )?;
        tx.put_record(
            "probe_launch",
            "hist-shared:run-new",
            json!({
                "id": "hist-shared:run-new",
                "probe_id": "hist-shared",
                "config_sha256": "b".repeat(64),
                "run_dir": "research/probes/hist-shared/run-new"
            }),
        )?;
        tx.put_record(
            "probe_artifact",
            "hist-shared:run-new",
            json!({
                "id": "hist-shared:run-new",
                "probe_id": "hist-shared",
                "sealed": false,
                "artifacts": []
            }),
        )?;
        tx.put_record(
            "probe",
            "hist-shared",
            json!({
                "id": "hist-shared",
                "run_key": "hist-shared:run-new",
                "outputs_unread": false
            }),
        )?;
        Ok(json!({}))
    })?;

    let artifacts = store.build_artifact_store();
    let old_err = artifacts
        .put_file(&old_file, "text/plain")
        .err()
        .ok_or("sealed sibling historical run must stay refused")?;
    assert!(
        old_err.to_string().contains("artifact_sealed"),
        "expected artifact_sealed for old sealed run, got: {old_err}"
    );
    let new_ok = artifacts.put_file(&new_file, "text/plain")?;
    assert_eq!(
        new_ok.sha256,
        compute_sha256_hex(b"unsealed historical sibling run bytes\n")
    );
    Ok(())
}

// =========================================================================
// 20. Round 15 P1-7: Valid Colab DONE + PROCESSED paired with a corrupt
//     matching-nonce STARTED-<nonce>, conflicting claims/<nonce>.json, or
//     incomplete manifest.json terminal result is classified as
//     operator_recovery_required rather than silently skipped.
// =========================================================================
#[tokio::test]
async fn round15_p1_7_colab_done_with_corrupt_started_or_conflicting_claim_requires_recovery()
-> TestResult {
    let td = tempdir()?;
    let sync_root = td.path().join("colab-sync");
    let _ = stage_released_colab_job(&sync_root, "job-done-chain", "nonce9", "print('ok')\n")?;

    // Execute the released job cleanly to produce valid PROCESSED, claims, STARTED, manifest, DONE.
    let first = serve_colab_once(&sync_root, DEFAULT_STREAM_LIMIT_BYTES).await?;
    assert_eq!(first.executed.as_deref(), Some("job-done-chain"));
    assert!(first.skipped_errors.is_empty());

    // Clean re-scan skips cleanly with zero errors.
    let clean_rescan = serve_colab_once(&sync_root, DEFAULT_STREAM_LIMIT_BYTES).await?;
    assert!(clean_rescan.skipped_errors.is_empty());

    let started_path = sync_root.join("jobs/job-done-chain/STARTED-nonce9");
    let claim_path = sync_root.join("jobs/job-done-chain/claims/nonce9.json");
    let manifest_path = sync_root.join("results/job-done-chain/manifest.json");
    let done_path = sync_root.join("results/job-done-chain/DONE");
    let orig_started = fs::read(&started_path)?;
    let orig_claim = fs::read(&claim_path)?;
    let orig_manifest = fs::read(&manifest_path)?;
    let orig_done = fs::read(&done_path)?;

    let overwrite_readonly = |path: &Path, bytes: &[u8]| -> Result<(), Box<dyn Error>> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
        }
        fs::write(path, bytes)?;
        Ok(())
    };

    // (a) Corrupt matching-nonce STARTED-<nonce> behind valid DONE -> operator_recovery_required!
    overwrite_readonly(&started_path, b"{corrupt-started-doc")?;
    let scan_bad_started = serve_colab_once(&sync_root, DEFAULT_STREAM_LIMIT_BYTES).await?;
    assert!(
        scan_bad_started.skipped_errors.iter().any(|e| {
            e["job_id"] == json!("job-done-chain")
                && e["classification"] == json!("operator_recovery_required")
        }),
        "corrupt STARTED behind valid DONE must require operator recovery: {scan_bad_started:?}"
    );
    overwrite_readonly(&started_path, &orig_started)?;

    // (b) Conflicting claims/<nonce>.json behind valid DONE -> operator_recovery_required!
    overwrite_readonly(
        &claim_path,
        encode_canonical_json(&json!({
            "worker_nonce": "nonce9",
            "runtime": {"kind": "other-worker"},
            "job_sha256": "0".repeat(64)
        }))?
        .as_bytes(),
    )?;
    let scan_bad_claim = serve_colab_once(&sync_root, DEFAULT_STREAM_LIMIT_BYTES).await?;
    assert!(
        scan_bad_claim.skipped_errors.iter().any(|e| {
            e["job_id"] == json!("job-done-chain")
                && e["classification"] == json!("operator_recovery_required")
        }),
        "conflicting claim behind valid DONE must require operator recovery: {scan_bad_claim:?}"
    );
    overwrite_readonly(&claim_path, &orig_claim)?;

    // (c) Incomplete manifest.json missing terminal object (with matching DONE digest) -> operator_recovery_required!
    let mut partial_manifest: Value = serde_json::from_slice(&orig_manifest)?;
    if let Some(m) = partial_manifest.as_object_mut() {
        m.remove("terminal");
    }
    let partial_bytes = encode_canonical_json(&partial_manifest)?.into_bytes();
    let partial_sha = compute_sha256_hex(&partial_bytes);
    overwrite_readonly(&manifest_path, &partial_bytes)?;
    overwrite_readonly(&done_path, partial_sha.as_bytes())?;
    let scan_bad_manifest = serve_colab_once(&sync_root, DEFAULT_STREAM_LIMIT_BYTES).await?;
    assert!(
        scan_bad_manifest.skipped_errors.iter().any(|e| {
            e["job_id"] == json!("job-done-chain")
                && e["classification"] == json!("operator_recovery_required")
        }),
        "incomplete manifest behind matching DONE digest must require operator recovery: {scan_bad_manifest:?}"
    );
    overwrite_readonly(&manifest_path, &orig_manifest)?;
    overwrite_readonly(&done_path, &orig_done)?;
    Ok(())
}

// =========================================================================
// 21. Round 15 P2-2: Stdout overflow followed by an idle sleeping child
//     terminates the child process group promptly without consuming the
//     full command deadline.
// =========================================================================
#[cfg(unix)]
#[test]
fn round15_p2_2_stdout_overflow_terminates_idle_child_promptly() -> TestResult {
    let td = tempdir()?;
    let pid_file = td.path().join("overflow-child.pid");
    let mut cmd = Command::new("/bin/sh");
    cmd.args([
        "-c",
        &format!(
            "echo $$ > '{}'; dd if=/dev/zero bs=4096 count=32 2>/dev/null | tr '\\0' 'A'; sleep 30",
            pid_file.display()
        ),
    ]);
    let started = Instant::now();
    let res = run_command_with_bounded_stdout_deadline(&mut cmd, Duration::from_secs(30), 65_536);
    let elapsed = started.elapsed();
    assert!(
        res.is_none(),
        "command exceeding max_stdout_bytes must return None, got: {res:?}"
    );
    assert!(
        elapsed < Duration::from_secs(3),
        "stdout overflow must terminate idle child promptly instead of waiting out 30s deadline ({elapsed:?})"
    );
    let pid_text = fs::read_to_string(&pid_file)?;
    let child_pid: i32 = pid_text.trim().parse()?;
    let mut alive = true;
    for _ in 0..20 {
        let status = Command::new("/bin/kill")
            .args(["-0", &child_pid.to_string()])
            .status()?;
        if !status.success() {
            alive = false;
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        !alive,
        "overflowing child PID {child_pid} must be terminated promptly after stdout overflow"
    );
    Ok(())
}

// =========================================================================
// 22. Round 16 P0-1: Two independently valid Lean 4.37.0 projects defining
//     identically named propositions (`Good 0`) with incompatible meanings
//     (`n = 0` vs `n = 1`) MUST be refused at witness composition, complete,
//     deliver-attempt, and parent resolution; a shared-definition positive
//     control succeeds end-to-end.
// =========================================================================
#[tokio::test]
async fn round16_p0_1_lean_cross_project_same_text_different_semantics_refused_and_shared_definition_passes()
-> TestResult {
    const ROOT_FALSE_PROP: &str = "∀ n : Nat, n ≥ 1 → (n + 0 = n ∧ (0 : Nat) = 1) ∧ True";
    const GOOD_PROP: &str = "Good 0";
    const SHARED_ROOT_PROP: &str = "∀ n : Nat, n ≥ 1 → (n + 0 = n ∧ n * 1 = n) ∧ 1 = 1";

    let build_lake_step = |step_dir: &Path,
                           main_lean: &str,
                           decl: &str,
                           formal_target: Value|
     -> Result<(), Box<dyn Error>> {
        fs::create_dir_all(step_dir)?;
        fs::write(
            step_dir.join("lakefile.toml"),
            "name = \"step_check\"\ndefaultTargets = [\"Main\"]\n\n[[lean_lib]]\nname = \"Main\"\n",
        )?;
        fs::write(step_dir.join("Main.lean"), main_lean)?;
        fs::write(
            step_dir.join("axioms-check.lean"),
            format!("import Main\n#print axioms {decl}\n"),
        )?;
        fs::write(
            step_dir.join(LEAN_FORMAL_TARGET_FILE_NAME),
            serde_json::to_vec(&formal_target)?,
        )?;
        Ok(())
    };

    // Part A (Negative): Good n := n = 0 in premise project, Good n := n = 1 in reduction project.
    {
        let td = tempdir()?;
        let verifier_td = tempdir()?;
        let verifier_dir = verifier_td.path().join("verifier");
        let ws = td.path().join("ws-neg");
        let attack_root = td.path().join("attack-neg");
        seed_study_blobs(&attack_root)?;
        let mut ws_rev = init_problem_with_openai_route(&ws, ROOT_FALSE_PROP)?;
        let run = |cmd: &'static str, target: Option<&str>, spec: Value, r: u64, req: &str| {
            execute_search_command_in_verifier_dir(
                &attack_root,
                &SearchCommandRequest {
                    command: cmd,
                    target,
                    spec,
                    workspace_root: Some(&ws),
                    expected_revision: Some(r),
                    request_id: Some(req),
                    is_check: false,
                },
                Some(&verifier_dir),
            )
        };
        let contract = build_contract("n-root", ROOT_FALSE_PROP, "lean-kernel");
        let claim_p = contract["original_claim"].clone();
        let claim_q = json!({
            "statement": GOOD_PROP,
            "quantifiers": ["forall n >= 0"],
            "assumption_ids": [],
            "proof_policy": "lean-kernel",
            "scope": {"kind": "named", "name": "good-prem"}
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
            json!({"session_id": "antigravity:r16-p01-neg", "focus_request_id": "f-r16-p01-neg"}),
            rev,
            "foc",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;

        let p_r = run(
            "propose",
            None,
            build_proposal("formal", "n-root", claim_p.clone()),
            rev,
            "pr-r",
        )?;
        rev = p_r["revision"].as_u64().ok_or("rev")?;
        let pid_r = p_r["result"]["proposal_id"]
            .as_str()
            .ok_or("pid_r")?
            .to_string();
        let mut prop_q = build_proposal("formal", "n-prem", claim_q.clone());
        if let Some(m) = prop_q.as_object_mut() {
            m.insert(
                "route".into(),
                json!({
                    "conclusion": "obligation-000001",
                    "premises": ["obligation-000002"],
                    "classification": "analytical"
                }),
            );
        }
        let p_q = run("propose", None, prop_q, rev, "pr-q")?;
        rev = p_q["revision"].as_u64().ok_or("rev")?;
        let pid_q = p_q["result"]["proposal_id"]
            .as_str()
            .ok_or("pid_q")?
            .to_string();
        let ob_q = "obligation-000002";
        let route_id = "route-000001";
        for (idx, pid) in [&pid_q, &pid_r].into_iter().enumerate() {
            let _ = record_attested_review(
                &attack_root,
                &ws,
                &verifier_dir,
                &mut ws_rev,
                &mut rev,
                &AttestedReviewSpec {
                    asg_id: &format!("asg-p-{idx}"),
                    run_id: &format!("run-p-{idx}"),
                    review_role: "proposal",
                    target_id: pid,
                    contract_digest: &cdig,
                },
            )?;
        }
        let adm_q = run("admit", Some(&pid_q), json!({}), rev, "adm-q")?;
        rev = adm_q["revision"].as_u64().ok_or("rev")?;
        let nid_q = adm_q["result"]["node_id"]
            .as_str()
            .ok_or("nid_q")?
            .to_string();
        let adm_r = run("admit", Some(&pid_r), json!({}), rev, "adm-r")?;
        rev = adm_r["revision"].as_u64().ok_or("rev")?;
        let nid_r = adm_r["result"]["node_id"]
            .as_str()
            .ok_or("nid_r")?
            .to_string();

        rev = run(
            "begin",
            Some(&nid_q),
            json!({"move": 1, "author_id": "author-1"}),
            rev,
            "beg-q",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;

        // Step 1: Premise project defines Good n := n = 0, proves Good 0.
        let prem_ft = json!({
            "outcome": "proof",
            "module": "Main",
            "declaration": "prem_thm",
            "proposition": GOOD_PROP,
            "claim_statement": GOOD_PROP,
            "assumption_ids": []
        });
        build_lake_step(
            &attack_root.join("n-prem/deterministic/step-prem"),
            "def Good (n : Nat) : Prop := n = 0\ntheorem prem_thm : Good 0 := rfl\n",
            "prem_thm",
            prem_ft.clone(),
        )?;
        let prem_ver = verify_attack_step_in_verifier_dir(
            &attack_root,
            "n-prem",
            "step-prem",
            StepVerifyKind::Lean,
            Some(&verifier_dir),
        )
        .await?;
        assert_eq!(prem_ver["status"], json!("pass"));
        let prem_sha = compute_sha256_hex(&fs::read(
            attack_root.join("n-prem/deterministic/step-prem/result.json"),
        )?);

        // Step 2: Reduction project defines Good n := n = 1, proves Good 0 -> root false prop.
        let red_ft = json!({
            "outcome": "reduction",
            "module": "Main",
            "declaration": "red_thm",
            "proposition": ROOT_FALSE_PROP,
            "premise_propositions": [GOOD_PROP],
            "premise_targets": [{
                "obligation_id": ob_q,
                "claim_statement": GOOD_PROP,
                "assumption_ids": [],
                "proposition": GOOD_PROP
            }],
            "claim_statement": ROOT_FALSE_PROP,
            "assumption_ids": []
        });
        build_lake_step(
            &attack_root.join("n-root/deterministic/step-red"),
            "def Good (n : Nat) : Prop := n = 1\ntheorem red_thm : Good 0 → (∀ n : Nat, n ≥ 1 → (n + 0 = n ∧ (0 : Nat) = 1) ∧ True) := fun h n _ => ⟨⟨Nat.add_zero n, h⟩, trivial⟩\n",
            "red_thm",
            red_ft.clone(),
        )?;
        let red_ver = verify_attack_step_in_verifier_dir(
            &attack_root,
            "n-root",
            "step-red",
            StepVerifyKind::Lean,
            Some(&verifier_dir),
        )
        .await?;
        assert_eq!(red_ver["status"], json!("pass"));
        let red_sha = compute_sha256_hex(&fs::read(
            attack_root.join("n-root/deterministic/step-red/result.json"),
        )?);
        assert_ne!(
            prem_ver["formal_semantics"]["conclusion_semantic_digest"],
            red_ver["formal_semantics"]["premise_semantic_digests"][0],
            "incompatible definitions of Good 0 must produce distinct kernel semantic digests"
        );

        let ck_prem = run(
            "checkpoint",
            Some(&nid_q),
            json!({
                "kind": "proof",
                "standard": "lean-kernel",
                "obligation_id": ob_q,
                "claim": claim_q,
                "formal_target": prem_ft,
                "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
                "evidence_digests": [prem_sha]
            }),
            rev,
            "ck-prem",
        )?;
        rev = ck_prem["revision"].as_u64().ok_or("rev")?;
        let ck_prem_id = ck_prem["result"]["checkpoint_id"]
            .as_str()
            .ok_or("ckp")?
            .to_string();
        let _ = record_attested_review(
            &attack_root,
            &ws,
            &verifier_dir,
            &mut ws_rev,
            &mut rev,
            &AttestedReviewSpec {
                asg_id: "asg-prem",
                run_id: "run-prem",
                review_role: "result",
                target_id: &ck_prem_id,
                contract_digest: &cdig,
            },
        )?;
        let acc_prem = run(
            "accept",
            Some(&ck_prem_id),
            json!({"outcome": "proof", "classification": "analytical", "standard": "lean-kernel", "dependency_ids": []}),
            rev,
            "acc-prem",
        )?;
        rev = acc_prem["revision"].as_u64().ok_or("rev")?;
        let acc_prem_id = acc_prem["result"]["acceptance_id"]
            .as_str()
            .ok_or("apid")?
            .to_string();
        rev = run(
            "retreat",
            Some(&nid_q),
            json!({"criterion_id":"switch methods","reason": "premise proved; switch to root node"}),
            rev,
            "ret-q",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = run(
            "begin",
            Some(&nid_r),
            json!({"move": 1, "author_id": "author-1"}),
            rev,
            "beg-r",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;

        let ck_red = run(
            "checkpoint",
            Some(&nid_r),
            json!({
                "kind": "reduction",
                "standard": "lean-kernel",
                "obligation_id": "obligation-000001",
                "route_id": route_id,
                "claim": claim_p,
                "formal_target": red_ft,
                "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
                "evidence_digests": [red_sha]
            }),
            rev,
            "ck-red",
        )?;
        rev = ck_red["revision"].as_u64().ok_or("rev")?;
        let ck_red_id = ck_red["result"]["checkpoint_id"]
            .as_str()
            .ok_or("ckr")?
            .to_string();
        let _ = record_attested_review(
            &attack_root,
            &ws,
            &verifier_dir,
            &mut ws_rev,
            &mut rev,
            &AttestedReviewSpec {
                asg_id: "asg-red",
                run_id: "run-red",
                review_role: "result",
                target_id: &ck_red_id,
                contract_digest: &cdig,
            },
        )?;
        let acc_red = run(
            "accept",
            Some(&ck_red_id),
            json!({"outcome": "reduction", "classification": "analytical", "standard": "lean-kernel", "dependency_ids": []}),
            rev,
            "acc-red",
        )?;
        rev = acc_red["revision"].as_u64().ok_or("rev")?;
        let acc_red_id = acc_red["result"]["acceptance_id"]
            .as_str()
            .ok_or("arid")?
            .to_string();

        // Record an approving objective review FIRST (Section 6) so complete fails specifically
        // on missing root proof support rather than missing objective review!
        let _ = record_attested_review(
            &attack_root,
            &ws,
            &verifier_dir,
            &mut ws_rev,
            &mut rev,
            &AttestedReviewSpec {
                asg_id: "asg-obj-neg",
                run_id: "run-obj-neg",
                review_role: "result",
                target_id: "objective-000001",
                contract_digest: &cdig,
            },
        )?;

        // Witness composition MUST NOT establish root obligation-000001!
        let comp_err = run(
            "complete",
            None,
            json!({
                "outcome": "proof",
                "acceptance_ids": [acc_prem_id.clone(), acc_red_id.clone()],
                "deliverables": ["proof.tex"]
            }),
            rev,
            "comp-neg",
        )
        .err()
        .ok_or("complete must refuse cross-project semantic mismatch")?;
        assert!(
            comp_err
                .to_string()
                .contains("root obligation lacks accepted proof or counterexample"),
            "complete must fail specifically on root proof support, got: {comp_err}"
        );
        // deliver-attempt succeeds in delivering the UNRESOLVED attempt with
        // root_resolution_eligible == false, and parent record_problem_attempt(resolved=true) refuses it!
        let del_neg = run(
            "deliver-attempt",
            None,
            json!({"workspace": ws.to_string_lossy()}),
            rev,
            "del-neg",
        )?;
        assert_eq!(
            del_neg["result"]["summary"]["state"]["root_resolution_eligible"],
            json!(false),
            "delivered summary must report root_resolution_eligible=false: {del_neg}"
        );
        let dig_neg = del_neg["result"]["native_attempt_digest"]
            .as_str()
            .ok_or("dig")?
            .to_string();
        let store_neg = ResearchStore::open(&ws, false)?;
        let ws_rev_now = store_neg.load_snapshot()?.revision;
        let parent_err = record_problem_attempt_in_verifier_dir(
            &ws,
            json!({
                "id": "pa-sem-neg",
                "statement_id": "stmt-1",
                "kind": "solver",
                "solver": {"native_attempt_digest": dig_neg, "applicability": "direct"},
                "outcomes": {"resolved": true}
            }),
            ws_rev_now,
            "req-pa-sem-neg",
            Some(&verifier_dir),
        )
        .err()
        .ok_or("parent record_problem_attempt must refuse semantically mismatched reduction")?;
        assert!(!parent_err.to_string().is_empty());

        // P0-2: Even if a tampered native_attempt flips root_resolution_eligible=true on this
        // semantically mismatched summary, BOTH record_problem_attempt AND live readiness refuse it!
        let mut forged_neg = del_neg["result"]["summary"].clone();
        forged_neg["state"]["proof_status"] = json!("proved");
        forged_neg["state"]["root_resolution_eligible"] = json!(true);
        forged_neg["state"]["root_resolution_outcome"] = json!("proof");
        forged_neg["state"]["root_witness_kind"] = json!("reduction_proof");
        forged_neg["state"]["root_witness_acceptance_ids"] = json!([acc_prem_id, acc_red_id]);
        forged_neg["state"]["root_witness_route_ids"] = json!([route_id]);
        let forged_neg_dig = compute_canonical_digest(&forged_neg)?;
        let forged_neg_ptr = compute_canonical_digest(&json!({
            "attack_root": forged_neg["attack_root"],
            "objective_id": forged_neg["objective_id"]
        }))?;
        let ws_rev_forged =
            store_neg.mutate_serialized("test.seed_forged_neg", json!({}), "s-fn", |tx, _| {
                tx.put_record("native_attempt", &forged_neg_dig, forged_neg.clone())?;
                tx.put_record(
                    "native_attempt_current",
                    &forged_neg_ptr,
                    json!({
                        "attack_root": forged_neg["attack_root"],
                        "objective_id": forged_neg["objective_id"],
                        "native_attempt_digest": forged_neg_dig
                    }),
                )?;
                Ok(json!({}))
            })?["revision"]
                .as_u64()
                .ok_or("rev")?;
        let forged_parent_err = record_problem_attempt_in_verifier_dir(
            &ws,
            json!({
                "id": "pa-sem-forged",
                "statement_id": "stmt-1",
                "kind": "solver",
                "solver": {"native_attempt_digest": forged_neg_dig, "applicability": "direct"},
                "outcomes": {"resolved": true}
            }),
            ws_rev_forged,
            "req-pa-sem-forged",
            Some(&verifier_dir),
        )
        .err()
        .ok_or(
            "P0-2: parent must refuse forged root_resolution_eligible=true on semantic mismatch",
        )?;
        assert!(
            forged_parent_err
                .to_string()
                .contains("native_attempt_witness_mismatch"),
            "P0-2 expected native_attempt_witness_mismatch, got: {forged_parent_err}"
        );
        let live_r_neg = assess_problem_post_readiness_in_verifier_dir(&ws, Some(&verifier_dir))?;
        assert!(
            !live_r_neg["obligations"].as_array().is_some_and(|arr| arr
                .iter()
                .any(|b| b["code"] == json!("problem_attempt_resolved"))),
            "P0-2: live readiness must not treat forged semantically mismatched attempt as resolved: {live_r_neg}"
        );
    }

    // Part B (Positive): Both projects define the EXACT SAME Good n := n = 0 -> kernel semantic
    // digests match identically -> complete, deliver-attempt, and parent resolution all SUCCEED!
    {
        let td = tempdir()?;
        let verifier_td = tempdir()?;
        let verifier_dir = verifier_td.path().join("verifier");
        let ws = td.path().join("ws-pos");
        let attack_root = td.path().join("attack-pos");
        seed_study_blobs(&attack_root)?;
        let mut ws_rev = init_problem_with_openai_route(&ws, SHARED_ROOT_PROP)?;
        let run = |cmd: &'static str, target: Option<&str>, spec: Value, r: u64, req: &str| {
            execute_search_command_in_verifier_dir(
                &attack_root,
                &SearchCommandRequest {
                    command: cmd,
                    target,
                    spec,
                    workspace_root: Some(&ws),
                    expected_revision: Some(r),
                    request_id: Some(req),
                    is_check: false,
                },
                Some(&verifier_dir),
            )
        };
        let contract = build_contract("n-root", SHARED_ROOT_PROP, "lean-kernel");
        let claim_p = contract["original_claim"].clone();
        let claim_q = json!({
            "statement": GOOD_PROP,
            "quantifiers": ["forall n >= 0"],
            "assumption_ids": [],
            "proof_policy": "lean-kernel",
            "scope": {"kind": "named", "name": "good-shared"}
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
            json!({"session_id": "antigravity:r16-p01-pos", "focus_request_id": "f-r16-p01-pos"}),
            rev,
            "foc",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;

        let p_r = run(
            "propose",
            None,
            build_proposal("formal", "n-root", claim_p.clone()),
            rev,
            "pr-r",
        )?;
        rev = p_r["revision"].as_u64().ok_or("rev")?;
        let pid_r = p_r["result"]["proposal_id"]
            .as_str()
            .ok_or("pid_r")?
            .to_string();
        let mut prop_q = build_proposal("formal", "n-prem", claim_q.clone());
        if let Some(m) = prop_q.as_object_mut() {
            m.insert(
                "route".into(),
                json!({
                    "conclusion": "obligation-000001",
                    "premises": ["obligation-000002"],
                    "classification": "analytical"
                }),
            );
        }
        let p_q = run("propose", None, prop_q, rev, "pr-q")?;
        rev = p_q["revision"].as_u64().ok_or("rev")?;
        let pid_q = p_q["result"]["proposal_id"]
            .as_str()
            .ok_or("pid_q")?
            .to_string();
        let ob_q = "obligation-000002";
        let route_id = "route-000001";
        for (idx, pid) in [&pid_q, &pid_r].into_iter().enumerate() {
            let _ = record_attested_review(
                &attack_root,
                &ws,
                &verifier_dir,
                &mut ws_rev,
                &mut rev,
                &AttestedReviewSpec {
                    asg_id: &format!("asg-pp-{idx}"),
                    run_id: &format!("run-pp-{idx}"),
                    review_role: "proposal",
                    target_id: pid,
                    contract_digest: &cdig,
                },
            )?;
        }
        let adm_q = run("admit", Some(&pid_q), json!({}), rev, "adm-q")?;
        rev = adm_q["revision"].as_u64().ok_or("rev")?;
        let nid_q = adm_q["result"]["node_id"]
            .as_str()
            .ok_or("nid_q")?
            .to_string();
        let adm_r = run("admit", Some(&pid_r), json!({}), rev, "adm-r")?;
        rev = adm_r["revision"].as_u64().ok_or("rev")?;
        let nid_r = adm_r["result"]["node_id"]
            .as_str()
            .ok_or("nid_r")?
            .to_string();
        rev = run(
            "begin",
            Some(&nid_q),
            json!({"move": 1, "author_id": "author-1"}),
            rev,
            "beg-q",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;

        let prem_ft = json!({
            "outcome": "proof",
            "module": "Main",
            "declaration": "prem_shared",
            "proposition": GOOD_PROP,
            "claim_statement": GOOD_PROP,
            "assumption_ids": []
        });
        build_lake_step(
            &attack_root.join("n-prem/deterministic/step-prem"),
            "def Good (n : Nat) : Prop := n = 0\ntheorem prem_shared : Good 0 := rfl\n",
            "prem_shared",
            prem_ft.clone(),
        )?;
        let prem_ver = verify_attack_step_in_verifier_dir(
            &attack_root,
            "n-prem",
            "step-prem",
            StepVerifyKind::Lean,
            Some(&verifier_dir),
        )
        .await?;
        assert_eq!(prem_ver["status"], json!("pass"));
        let prem_sha = compute_sha256_hex(&fs::read(
            attack_root.join("n-prem/deterministic/step-prem/result.json"),
        )?);

        let red_ft = json!({
            "outcome": "reduction",
            "module": "Main",
            "declaration": "red_shared",
            "proposition": SHARED_ROOT_PROP,
            "premise_propositions": [GOOD_PROP],
            "premise_targets": [{
                "obligation_id": ob_q,
                "claim_statement": GOOD_PROP,
                "assumption_ids": [],
                "proposition": GOOD_PROP
            }],
            "claim_statement": SHARED_ROOT_PROP,
            "assumption_ids": []
        });
        build_lake_step(
            &attack_root.join("n-root/deterministic/step-red"),
            "def Good (n : Nat) : Prop := n = 0\ntheorem red_shared : Good 0 → (∀ n : Nat, n ≥ 1 → (n + 0 = n ∧ n * 1 = n) ∧ 1 = 1) := fun _ n _ => ⟨⟨Nat.add_zero n, Nat.mul_one n⟩, rfl⟩\n",
            "red_shared",
            red_ft.clone(),
        )?;
        let red_ver = verify_attack_step_in_verifier_dir(
            &attack_root,
            "n-root",
            "step-red",
            StepVerifyKind::Lean,
            Some(&verifier_dir),
        )
        .await?;
        assert_eq!(red_ver["status"], json!("pass"));
        let red_sha = compute_sha256_hex(&fs::read(
            attack_root.join("n-root/deterministic/step-red/result.json"),
        )?);
        assert_eq!(
            prem_ver["formal_semantics"]["conclusion_semantic_digest"],
            red_ver["formal_semantics"]["premise_semantic_digests"][0],
            "shared definitions of Good 0 must produce identical kernel semantic digests"
        );

        let ck_prem = run(
            "checkpoint",
            Some(&nid_q),
            json!({
                "kind": "proof",
                "standard": "lean-kernel",
                "obligation_id": ob_q,
                "claim": claim_q,
                "formal_target": prem_ft,
                "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
                "evidence_digests": [prem_sha]
            }),
            rev,
            "ck-prem-p",
        )?;
        rev = ck_prem["revision"].as_u64().ok_or("rev")?;
        let ck_prem_id = ck_prem["result"]["checkpoint_id"]
            .as_str()
            .ok_or("ckp")?
            .to_string();
        let _ = record_attested_review(
            &attack_root,
            &ws,
            &verifier_dir,
            &mut ws_rev,
            &mut rev,
            &AttestedReviewSpec {
                asg_id: "asg-prem-p",
                run_id: "run-prem-p",
                review_role: "result",
                target_id: &ck_prem_id,
                contract_digest: &cdig,
            },
        )?;
        let acc_prem = run(
            "accept",
            Some(&ck_prem_id),
            json!({"outcome": "proof", "classification": "analytical", "standard": "lean-kernel", "dependency_ids": []}),
            rev,
            "acc-prem-p",
        )?;
        rev = acc_prem["revision"].as_u64().ok_or("rev")?;
        let acc_prem_id = acc_prem["result"]["acceptance_id"]
            .as_str()
            .ok_or("apid")?
            .to_string();
        rev = run(
            "retreat",
            Some(&nid_q),
            json!({"criterion_id":"switch methods","reason": "premise proved; switch to root node"}),
            rev,
            "ret-qp",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = run(
            "begin",
            Some(&nid_r),
            json!({"move": 1, "author_id": "author-1"}),
            rev,
            "beg-r",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;

        let ck_red = run(
            "checkpoint",
            Some(&nid_r),
            json!({
                "kind": "reduction",
                "standard": "lean-kernel",
                "obligation_id": "obligation-000001",
                "route_id": route_id,
                "claim": claim_p,
                "formal_target": red_ft,
                "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
                "evidence_digests": [red_sha]
            }),
            rev,
            "ck-red-p",
        )?;
        rev = ck_red["revision"].as_u64().ok_or("rev")?;
        let ck_red_id = ck_red["result"]["checkpoint_id"]
            .as_str()
            .ok_or("ckr")?
            .to_string();
        let _ = record_attested_review(
            &attack_root,
            &ws,
            &verifier_dir,
            &mut ws_rev,
            &mut rev,
            &AttestedReviewSpec {
                asg_id: "asg-red-p",
                run_id: "run-red-p",
                review_role: "result",
                target_id: &ck_red_id,
                contract_digest: &cdig,
            },
        )?;
        let acc_red = run(
            "accept",
            Some(&ck_red_id),
            json!({"outcome": "reduction", "classification": "analytical", "standard": "lean-kernel", "dependency_ids": []}),
            rev,
            "acc-red-p",
        )?;
        rev = acc_red["revision"].as_u64().ok_or("rev")?;
        let acc_red_id = acc_red["result"]["acceptance_id"]
            .as_str()
            .ok_or("arid")?
            .to_string();

        let _ = record_attested_review(
            &attack_root,
            &ws,
            &verifier_dir,
            &mut ws_rev,
            &mut rev,
            &AttestedReviewSpec {
                asg_id: "asg-obj-pos",
                run_id: "run-obj-pos",
                review_role: "result",
                target_id: "objective-000001",
                contract_digest: &cdig,
            },
        )?;
        let comp_ok = run(
            "complete",
            None,
            json!({
                "outcome": "proof",
                "acceptance_ids": [acc_prem_id.clone(), acc_red_id.clone()],
                "deliverables": ["proof.tex"]
            }),
            rev,
            "comp-pos",
        )?;
        rev = comp_ok["revision"].as_u64().ok_or("rev")?;
        let del_pos = run(
            "deliver-attempt",
            None,
            json!({"workspace": ws.to_string_lossy()}),
            rev,
            "del-pos",
        )?;
        assert_eq!(
            del_pos["result"]["summary"]["state"]["root_resolution_eligible"],
            json!(true)
        );
        assert_eq!(
            del_pos["result"]["summary"]["state"]["root_witness_kind"],
            json!("reduction_proof")
        );
        let witness_ids: Vec<&str> =
            del_pos["result"]["summary"]["state"]["root_witness_acceptance_ids"]
                .as_array()
                .ok_or("witness_ids")?
                .iter()
                .filter_map(Value::as_str)
                .collect();
        assert!(witness_ids.contains(&acc_prem_id.as_str()));
        assert!(witness_ids.contains(&acc_red_id.as_str()));
        let dig_pos = del_pos["result"]["native_attempt_digest"]
            .as_str()
            .ok_or("dig")?
            .to_string();
        let store_pos = ResearchStore::open(&ws, false)?;
        let ws_rev_now = store_pos.load_snapshot()?.revision;
        let parent_ok = record_problem_attempt_in_verifier_dir(
            &ws,
            json!({
                "id": "pa-sem-pos",
                "statement_id": "stmt-1",
                "kind": "solver",
                "solver": {"native_attempt_digest": dig_pos, "applicability": "direct"},
                "outcomes": {"resolved": true}
            }),
            ws_rev_now,
            "req-pa-sem-pos",
            Some(&verifier_dir),
        )?;
        assert_eq!(parent_ok["result"]["outcomes"]["resolved"], json!(true));

        // P0-2: Independently verify parent-store witness consistency against tampered variants of
        // the authentic delivered summary (missing routes, wrong witness IDs, dropped premise,
        // wrong outcome, flipped root_resolution_eligible=false, missing formal_semantics).
        type SummaryMut = fn(&mut Value, &str);
        let p02_cases: &[(&str, SummaryMut, &str)] = &[
            (
                "missing_routes",
                |doc, _| {
                    if let Some(m) = doc.as_object_mut() {
                        m.remove("routes");
                    }
                },
                "evidence_formal_target_mismatch",
            ),
            (
                "unrelated_witness_ids",
                |doc, red_id| {
                    doc["state"]["root_witness_acceptance_ids"] = json!([red_id]);
                },
                "native_attempt_witness_mismatch",
            ),
            (
                "incomplete_premise_support",
                |doc, red_id| {
                    if let Some(accs) = doc["acceptances"].as_array_mut() {
                        accs.retain(|a| a["id"].as_str() == Some(red_id));
                    }
                },
                "native_attempt_witness_mismatch",
            ),
            (
                "wrong_root_outcome",
                |doc, _| {
                    doc["state"]["root_resolution_outcome"] = json!("counterexample");
                },
                "native_attempt_witness_mismatch",
            ),
            (
                "flipped_eligible_false",
                |doc, _| {
                    doc["state"]["root_resolution_eligible"] = json!(false);
                },
                "native_attempt_witness_mismatch",
            ),
            (
                "missing_formal_semantics",
                |doc, red_id| {
                    if let Some(accs) = doc["acceptances"].as_array_mut() {
                        for acc in accs {
                            if acc["id"].as_str() == Some(red_id)
                                && let Some(m) = acc.as_object_mut()
                            {
                                m.remove("formal_semantics");
                            }
                        }
                    }
                },
                "evidence_formal_target_mismatch",
            ),
        ];
        for (idx, (label, mutate_fn, expected_tok)) in p02_cases.iter().enumerate() {
            let mut mutated = del_pos["result"]["summary"].clone();
            mutate_fn(&mut mutated, &acc_red_id);
            let m_dig = compute_canonical_digest(&mutated)?;
            let m_ptr = compute_canonical_digest(&json!({
                "attack_root": mutated["attack_root"],
                "objective_id": mutated["objective_id"]
            }))?;
            let cur_rev = store_pos.mutate_serialized(
                "test.seed_p02_mut",
                json!({}),
                &format!("p02-m-{idx}"),
                |tx, _| {
                    tx.put_record("native_attempt", &m_dig, mutated.clone())?;
                    tx.put_record(
                        "native_attempt_current",
                        &m_ptr,
                        json!({
                            "attack_root": mutated["attack_root"],
                            "objective_id": mutated["objective_id"],
                            "native_attempt_digest": m_dig
                        }),
                    )?;
                    Ok(json!({}))
                },
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
            let m_err = record_problem_attempt_in_verifier_dir(
                &ws,
                json!({
                    "id": format!("pa-p02-{idx}"),
                    "statement_id": "stmt-1",
                    "kind": "solver",
                    "solver": {"native_attempt_digest": m_dig, "applicability": "direct"},
                    "outcomes": {"resolved": false}
                }),
                cur_rev,
                &format!("req-p02-{idx}"),
                Some(&verifier_dir),
            )
            .err()
            .ok_or_else(|| format!("P0-2 {label}: parent must reject tampered witness summary"))?;
            assert!(
                m_err.to_string().contains(expected_tok),
                "P0-2 {label}: expected '{expected_tok}', got: {m_err}"
            );
            let live_r = assess_problem_post_readiness_in_verifier_dir(&ws, Some(&verifier_dir))?;
            let has_invalid_binding = live_r["obligations"].as_array().is_some_and(|arr| {
                arr.iter()
                    .any(|b| b["code"] == json!("problem_attempt_current_binding_invalid"))
            });
            assert!(
                has_invalid_binding,
                "P0-2 {label}: live readiness must emit problem_attempt_current_binding_invalid on tampered latest native_attempt: {live_r}"
            );
        }
    }
    Ok(())
}

// =========================================================================
// 23. Round 16 P1-1, P1-2, P1-3:
//     (a) P1-1: Changing selected review attempt to retain generic approval
//         while dropping formal_correspondence approval causes complete,
//         audit, AND deliver-attempt to ALL reject.
//     (b) P1-2: Mixed history with settled reduction route Q -> P + proof(Q)
//         AND unrelated pending direct root proof AND unsettled reduction
//         acceptance preserves route establishment and resolves in parent.
//     (c) P1-3: Genuine authenticated Lean receipt paired with missing
//         obligation, mismatched root statement vs contract, or malformed
//         assumption_ids ([null], [123], [""]) is refused by parent.
// =========================================================================
#[tokio::test]
async fn round16_p1_1_p1_2_p1_3_correspondence_revalidation_mixed_route_witness_and_subject_bindings()
-> TestResult {
    // --- (a) P1-1: Selected review attempt retains generic approval but drops correspondence ---
    {
        let td = tempdir()?;
        let verifier_td = tempdir()?;
        let verifier_dir = verifier_td.path().join("verifier");
        let ws = td.path().join("ws-p11");
        let attack_root = td.path().join("attack-p11");
        seed_study_blobs(&attack_root)?;
        let mut ws_rev = init_problem_with_openai_route(&ws, NATURAL_LANGUAGE_STATEMENT)?;
        let run = |cmd: &'static str, target: Option<&str>, spec: Value, r: u64, req: &str| {
            execute_search_command_in_verifier_dir(
                &attack_root,
                &SearchCommandRequest {
                    command: cmd,
                    target,
                    spec,
                    workspace_root: Some(&ws),
                    expected_revision: Some(r),
                    request_id: Some(req),
                    is_check: false,
                },
                Some(&verifier_dir),
            )
        };
        let contract = build_contract("n-p11", NATURAL_LANGUAGE_STATEMENT, "lean-kernel");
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
            json!({"session_id": "antigravity:r16-p11", "focus_request_id": "f-r16-p11"}),
            rev,
            "foc",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let prop = run(
            "propose",
            None,
            build_proposal("formal", "n-p11", claim_root.clone()),
            rev,
            "pr-p11",
        )?;
        rev = prop["revision"].as_u64().ok_or("rev")?;
        let pid = prop["result"]["proposal_id"]
            .as_str()
            .ok_or("pid")?
            .to_string();
        let _ = record_attested_review(
            &attack_root,
            &ws,
            &verifier_dir,
            &mut ws_rev,
            &mut rev,
            &AttestedReviewSpec {
                asg_id: "asg-pr-p11",
                run_id: "run-pr-p11",
                review_role: "proposal",
                target_id: &pid,
                contract_digest: &cdig,
            },
        )?;
        let adm = run("admit", Some(&pid), json!({}), rev, "adm-p11")?;
        rev = adm["revision"].as_u64().ok_or("rev")?;
        let nid = adm["result"]["node_id"].as_str().ok_or("nid")?.to_string();
        rev = run(
            "begin",
            Some(&nid),
            json!({"move": 1, "author_id": "author-1"}),
            rev,
            "beg-p11",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;

        let step_dir = attack_root.join("n-p11/deterministic/step-nl");
        fs::create_dir_all(&step_dir)?;
        fs::write(
            step_dir.join("lakefile.toml"),
            "name = \"step_check\"\ndefaultTargets = [\"Main\"]\n\n[[lean_lib]]\nname = \"Main\"\n",
        )?;
        fs::write(
            step_dir.join("Main.lean"),
            "theorem nl_thm : ∀ n : Nat, n ≥ 1 → n + 0 = n := fun n _ => Nat.add_zero n\n",
        )?;
        fs::write(
            step_dir.join("axioms-check.lean"),
            "import Main\n#print axioms nl_thm\n",
        )?;
        let nl_ft = json!({
            "outcome": "proof",
            "module": "Main",
            "declaration": "nl_thm",
            "proposition": DIRECT_LEAN_PROPOSITION,
            "claim_statement": NATURAL_LANGUAGE_STATEMENT,
            "assumption_ids": []
        });
        fs::write(
            step_dir.join(LEAN_FORMAL_TARGET_FILE_NAME),
            serde_json::to_vec(&nl_ft)?,
        )?;
        let ver = verify_attack_step_in_verifier_dir(
            &attack_root,
            "n-p11",
            "step-nl",
            StepVerifyKind::Lean,
            Some(&verifier_dir),
        )
        .await?;
        assert_eq!(ver["status"], json!("pass"));
        let res_sha = compute_sha256_hex(&fs::read(step_dir.join("result.json"))?);

        let ck = run(
            "checkpoint",
            Some(&nid),
            json!({
                "kind": "proof",
                "standard": "lean-kernel",
                "obligation_id": "obligation-000001",
                "claim": claim_root,
                "formal_target": nl_ft,
                "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
                "evidence_digests": [res_sha]
            }),
            rev,
            "ck-p11",
        )?;
        rev = ck["revision"].as_u64().ok_or("rev")?;
        let ck_id = ck["result"]["checkpoint_id"]
            .as_str()
            .ok_or("ck")?
            .to_string();

        // First review approves BOTH checkpoint AND formal_correspondence.
        let _ = record_attested_review_with_correspondence(
            &attack_root,
            &ws,
            &verifier_dir,
            &mut ws_rev,
            &mut rev,
            &AttestedReviewSpec {
                asg_id: "asg-p11",
                run_id: "run-p11-approved",
                review_role: "result",
                target_id: &ck_id,
                contract_digest: &cdig,
            },
            true,
        )?;
        let acc = run(
            "accept",
            Some(&ck_id),
            json!({"outcome": "proof", "classification": "analytical", "standard": "lean-kernel", "dependency_ids": []}),
            rev,
            "acc-p11",
        )?;
        rev = acc["revision"].as_u64().ok_or("rev")?;
        let acc_id = acc["result"]["acceptance_id"]
            .as_str()
            .ok_or("aid")?
            .to_string();
        let _ = record_attested_review(
            &attack_root,
            &ws,
            &verifier_dir,
            &mut ws_rev,
            &mut rev,
            &AttestedReviewSpec {
                asg_id: "asg-obj-p11",
                run_id: "run-obj-p11",
                review_role: "result",
                target_id: "objective-000001",
                contract_digest: &cdig,
            },
        )?;

        // Now replace the live selected review attempt's output in the store so it RETAINS
        // generic approval ("decision": "approve") on the exact same checkpoint while DROPPING
        // formal_correspondence approval!
        let store = ResearchStore::open(&ws, false)?;
        let artifacts = store.build_artifact_store();
        let snap = store.load_snapshot()?;
        let asg_rec = snap
            .get_record("review_assignment", "asg-p11")
            .ok_or("asg-p11")?;
        let pkt_sha = asg_rec["context"]["checkpoint_sha256"]
            .as_str()
            .ok_or("pkt_sha")?
            .to_string();
        let objective_id = asg_rec["context"]["objective_id"]
            .as_str()
            .ok_or("obj")?
            .to_string();
        let out_no_corr = json!({
            "decision": "approve",
            "objective_id": objective_id,
            "contract_digest": cdig,
            "target_id": ck_id,
            "packet_sha256": pkt_sha,
            "checkpoint_sha256": pkt_sha,
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open"}}
        });
        let out_no_corr_art = artifacts.put_bytes(
            encode_canonical_json(&out_no_corr)?.as_bytes(),
            "application/json",
        )?;
        let mut mutated_attempt = snap
            .get_record("review_attempt", "run-p11-approved")
            .cloned()
            .ok_or("review_attempt run-p11-approved")?;
        mutated_attempt["output"] = serde_json::to_value(&out_no_corr_art)?;
        let _ = store.mutate_serialized(
            "test.drop_correspondence_keep_approval",
            json!({}),
            "rr-p11-drop",
            |tx, _| {
                tx.put_record("review_attempt", "run-p11-approved", mutated_attempt)?;
                Ok(json!({}))
            },
        )?;

        // P1-1: complete, audit, AND deliver-attempt MUST ALL reject/flag this!
        let comp_err = run(
            "complete",
            None,
            json!({
                "outcome": "proof",
                "acceptance_ids": [acc_id],
                "deliverables": ["proof.tex"]
            }),
            rev,
            "comp-p11-fail",
        )
        .err()
        .ok_or("complete must reject when selected review attempt drops pinned correspondence")?;
        assert!(
            comp_err.to_string().contains("correspondence")
                || comp_err.to_string().contains("attestation")
                || comp_err.to_string().contains("invocation"),
            "unexpected complete error for dropped correspondence: {comp_err}"
        );
        let audit_out = run("audit", None, json!({}), rev, "audit-p11")?;
        assert_eq!(
            audit_out["ok"],
            json!(false),
            "audit must flag dropped correspondence on selected attempt: {audit_out}"
        );
        assert!(
            audit_out["findings"].as_array().is_some_and(|arr| arr
                .iter()
                .any(|f| { f["code"] == json!("evidence_formal_correspondence_unattested") })),
            "audit findings must include evidence_formal_correspondence_unattested: {audit_out}"
        );
        let del_err = run(
            "deliver-attempt",
            None,
            json!({"workspace": ws.to_string_lossy()}),
            rev,
            "del-p11-fail",
        )
        .err()
        .ok_or("deliver-attempt must reject when selected review attempt drops correspondence")?;
        assert!(!del_err.to_string().is_empty());
    }

    // --- (b) P1-2 & (c) P1-3: Mixed valid route + pending direct root + unsettled reduction,
    //     followed by P1-3 parent subject-binding negative controls over a genuine Lean receipt ---
    {
        const PROP_P: &str = "∀ n : Nat, n ≥ 1 → (n + 0 = n ∧ n * 1 = n) ∧ 1 = 1";
        const PROP_Q: &str = "∀ n : Nat, n + 0 = n";
        let td = tempdir()?;
        let verifier_td = tempdir()?;
        let verifier_dir = verifier_td.path().join("verifier");
        let ws = td.path().join("ws-p12");
        let attack_root = td.path().join("attack-p12");
        seed_study_blobs(&attack_root)?;
        let mut ws_rev = init_problem_with_openai_route(&ws, PROP_P)?;
        let run = |cmd: &'static str, target: Option<&str>, spec: Value, r: u64, req: &str| {
            execute_search_command_in_verifier_dir(
                &attack_root,
                &SearchCommandRequest {
                    command: cmd,
                    target,
                    spec,
                    workspace_root: Some(&ws),
                    expected_revision: Some(r),
                    request_id: Some(req),
                    is_check: false,
                },
                Some(&verifier_dir),
            )
        };
        let contract = build_contract("n-root", PROP_P, "lean-kernel");
        let claim_p = contract["original_claim"].clone();
        let claim_q = json!({
            "statement": PROP_Q,
            "quantifiers": ["forall n >= 0"],
            "assumption_ids": [],
            "proof_policy": "lean-kernel",
            "scope": {"kind": "named", "name": "q-mixed"}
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
            json!({"session_id": "antigravity:r16-p12", "focus_request_id": "f-r16-p12"}),
            rev,
            "foc",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;

        let p_r = run(
            "propose",
            None,
            build_proposal("formal", "n-root", claim_p.clone()),
            rev,
            "pr-r",
        )?;
        rev = p_r["revision"].as_u64().ok_or("rev")?;
        let pid_r = p_r["result"]["proposal_id"]
            .as_str()
            .ok_or("pid_r")?
            .to_string();
        let mut prop_q = build_proposal("formal", "n-prem", claim_q.clone());
        if let Some(m) = prop_q.as_object_mut() {
            m.insert(
                "route".into(),
                json!({
                    "conclusion": "obligation-000001",
                    "premises": ["obligation-000002"],
                    "classification": "analytical"
                }),
            );
        }
        let p_q = run("propose", None, prop_q, rev, "pr-q")?;
        rev = p_q["revision"].as_u64().ok_or("rev")?;
        let pid_q = p_q["result"]["proposal_id"]
            .as_str()
            .ok_or("pid_q")?
            .to_string();
        let ob_q = "obligation-000002";
        let route_id = "route-000001";
        for (idx, pid) in [&pid_q, &pid_r].into_iter().enumerate() {
            let _ = record_attested_review(
                &attack_root,
                &ws,
                &verifier_dir,
                &mut ws_rev,
                &mut rev,
                &AttestedReviewSpec {
                    asg_id: &format!("asg-mp-{idx}"),
                    run_id: &format!("run-mp-{idx}"),
                    review_role: "proposal",
                    target_id: pid,
                    contract_digest: &cdig,
                },
            )?;
        }
        let adm_q = run("admit", Some(&pid_q), json!({}), rev, "adm-q")?;
        rev = adm_q["revision"].as_u64().ok_or("rev")?;
        let nid_q = adm_q["result"]["node_id"]
            .as_str()
            .ok_or("nid_q")?
            .to_string();
        let adm_r = run("admit", Some(&pid_r), json!({}), rev, "adm-r")?;
        rev = adm_r["revision"].as_u64().ok_or("rev")?;
        let nid_r = adm_r["result"]["node_id"]
            .as_str()
            .ok_or("nid_r")?
            .to_string();
        rev = run(
            "begin",
            Some(&nid_q),
            json!({"move": 1, "author_id": "author-1"}),
            rev,
            "beg-q",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;

        let write_and_verify = |slug: &'static str,
                                step_name: &'static str,
                                main_lean: &'static str,
                                decl: &'static str,
                                ft: Value| {
            let step_dir = attack_root.join(slug).join("deterministic").join(step_name);
            let attack_root_ref = &attack_root;
            let verifier_dir_ref = &verifier_dir;
            async move {
                fs::create_dir_all(&step_dir)?;
                fs::write(
                    step_dir.join("lakefile.toml"),
                    "name = \"step_check\"\ndefaultTargets = [\"Main\"]\n\n[[lean_lib]]\nname = \"Main\"\n",
                )?;
                fs::write(step_dir.join("Main.lean"), main_lean)?;
                fs::write(
                    step_dir.join("axioms-check.lean"),
                    format!("import Main\n#print axioms {decl}\n"),
                )?;
                fs::write(
                    step_dir.join(LEAN_FORMAL_TARGET_FILE_NAME),
                    serde_json::to_vec(&ft)?,
                )?;
                let ver = verify_attack_step_in_verifier_dir(
                    attack_root_ref,
                    slug,
                    step_name,
                    StepVerifyKind::Lean,
                    Some(verifier_dir_ref),
                )
                .await?;
                assert_eq!(ver["status"], json!("pass"));
                let sha = compute_sha256_hex(&fs::read(step_dir.join("result.json"))?);
                Ok::<String, Box<dyn Error>>(sha)
            }
        };

        // 1. Settled proof(Q)
        let ft_q = json!({
            "outcome": "proof",
            "module": "Main",
            "declaration": "proof_q",
            "proposition": PROP_Q,
            "claim_statement": PROP_Q,
            "assumption_ids": []
        });
        let sha_q = write_and_verify(
            "n-prem",
            "step-q",
            "theorem proof_q : ∀ n : Nat, n + 0 = n := Nat.add_zero\n",
            "proof_q",
            ft_q.clone(),
        )
        .await?;
        let ck_q = run(
            "checkpoint",
            Some(&nid_q),
            json!({
                "kind": "proof",
                "standard": "lean-kernel",
                "obligation_id": ob_q,
                "claim": claim_q,
                "formal_target": ft_q,
                "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
                "evidence_digests": [sha_q]
            }),
            rev,
            "ck-q",
        )?;
        rev = ck_q["revision"].as_u64().ok_or("rev")?;
        let ck_q_id = ck_q["result"]["checkpoint_id"]
            .as_str()
            .ok_or("ckq")?
            .to_string();
        let _ = record_attested_review(
            &attack_root,
            &ws,
            &verifier_dir,
            &mut ws_rev,
            &mut rev,
            &AttestedReviewSpec {
                asg_id: "asg-q",
                run_id: "run-q",
                review_role: "result",
                target_id: &ck_q_id,
                contract_digest: &cdig,
            },
        )?;
        let acc_q = run(
            "accept",
            Some(&ck_q_id),
            json!({"outcome": "proof", "classification": "analytical", "standard": "lean-kernel", "dependency_ids": []}),
            rev,
            "acc-q",
        )?;
        rev = acc_q["revision"].as_u64().ok_or("rev")?;
        let acc_q_id = acc_q["result"]["acceptance_id"]
            .as_str()
            .ok_or("aqid")?
            .to_string();
        rev = run(
            "retreat",
            Some(&nid_q),
            json!({"criterion_id":"switch methods","reason": "premise proved; switch to root node"}),
            rev,
            "ret-qm",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = run(
            "begin",
            Some(&nid_r),
            json!({"move": 1, "author_id": "author-1"}),
            rev,
            "beg-rm",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;

        // 2. Settled reduction Q -> P
        let ft_red = json!({
            "outcome": "reduction",
            "module": "Main",
            "declaration": "red_q_p",
            "proposition": PROP_P,
            "premise_propositions": [PROP_Q],
            "premise_targets": [{
                "obligation_id": ob_q,
                "claim_statement": PROP_Q,
                "assumption_ids": [],
                "proposition": PROP_Q
            }],
            "claim_statement": PROP_P,
            "assumption_ids": []
        });
        let sha_red = write_and_verify(
            "n-root",
            "step-red",
            "theorem red_q_p : (∀ n : Nat, n + 0 = n) → (∀ n : Nat, n ≥ 1 → (n + 0 = n ∧ n * 1 = n) ∧ 1 = 1) := fun h n _ => ⟨⟨h n, Nat.mul_one n⟩, rfl⟩\n",
            "red_q_p",
            ft_red.clone(),
        )
        .await?;
        let ck_red = run(
            "checkpoint",
            Some(&nid_r),
            json!({
                "kind": "reduction",
                "standard": "lean-kernel",
                "obligation_id": "obligation-000001",
                "route_id": route_id,
                "claim": claim_p.clone(),
                "formal_target": ft_red,
                "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
                "evidence_digests": [sha_red]
            }),
            rev,
            "ck-red",
        )?;
        rev = ck_red["revision"].as_u64().ok_or("rev")?;
        let ck_red_id = ck_red["result"]["checkpoint_id"]
            .as_str()
            .ok_or("ckr")?
            .to_string();
        let _ = record_attested_review(
            &attack_root,
            &ws,
            &verifier_dir,
            &mut ws_rev,
            &mut rev,
            &AttestedReviewSpec {
                asg_id: "asg-red",
                run_id: "run-red",
                review_role: "result",
                target_id: &ck_red_id,
                contract_digest: &cdig,
            },
        )?;
        let acc_red = run(
            "accept",
            Some(&ck_red_id),
            json!({"outcome": "reduction", "classification": "analytical", "standard": "lean-kernel", "dependency_ids": []}),
            rev,
            "acc-red",
        )?;
        rev = acc_red["revision"].as_u64().ok_or("rev")?;
        let acc_red_id = acc_red["result"]["acceptance_id"]
            .as_str()
            .ok_or("arid")?
            .to_string();

        // 3. Unrelated PENDING direct root acceptance (requires_correspondence_review, NOT settled!)
        let ft_pend_dir = json!({
            "outcome": "proof",
            "module": "Main",
            "declaration": "pend_dir",
            "proposition": "∀ m : Nat, m ≥ 1 → m + 0 = m",
            "claim_statement": PROP_P,
            "assumption_ids": []
        });
        let sha_pend_dir = write_and_verify(
            "n-root",
            "step-pend-dir",
            "theorem pend_dir : ∀ m : Nat, m ≥ 1 → m + 0 = m := fun m _ => Nat.add_zero m\n",
            "pend_dir",
            ft_pend_dir.clone(),
        )
        .await?;
        let ck_pdir = run(
            "checkpoint",
            Some(&nid_r),
            json!({
                "kind": "proof",
                "standard": "lean-kernel",
                "obligation_id": "obligation-000001",
                "claim": claim_p.clone(),
                "formal_target": ft_pend_dir,
                "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
                "evidence_digests": [sha_pend_dir]
            }),
            rev,
            "ck-pdir",
        )?;
        rev = ck_pdir["revision"].as_u64().ok_or("rev")?;
        let ck_pdir_id = ck_pdir["result"]["checkpoint_id"]
            .as_str()
            .ok_or("ckpd")?
            .to_string();
        let _ = record_attested_review_with_correspondence(
            &attack_root,
            &ws,
            &verifier_dir,
            &mut ws_rev,
            &mut rev,
            &AttestedReviewSpec {
                asg_id: "asg-pdir",
                run_id: "run-pdir",
                review_role: "result",
                target_id: &ck_pdir_id,
                contract_digest: &cdig,
            },
            false,
        )?;
        let acc_pdir = run(
            "accept",
            Some(&ck_pdir_id),
            json!({"outcome": "proof", "classification": "analytical", "standard": "lean-kernel", "dependency_ids": []}),
            rev,
            "acc-pdir",
        )?;
        rev = acc_pdir["revision"].as_u64().ok_or("rev")?;
        let acc_pdir_id = acc_pdir["result"]["acceptance_id"]
            .as_str()
            .ok_or("apdir")?
            .to_string();

        // 4. Unsettled reduction acceptance on the SAME route MUST NOT overwrite the settled establishment!
        let ft_pend_red = json!({
            "outcome": "reduction",
            "module": "Main",
            "declaration": "pend_red",
            "proposition": "∀ m : Nat, m ≥ 1 → m + 0 = m",
            "premise_propositions": [PROP_Q],
            "premise_targets": [{
                "obligation_id": ob_q,
                "claim_statement": PROP_Q,
                "assumption_ids": [],
                "proposition": PROP_Q
            }],
            "claim_statement": PROP_P,
            "assumption_ids": []
        });
        let sha_pend_red = write_and_verify(
            "n-root",
            "step-pend-red",
            "theorem pend_red : (∀ n : Nat, n + 0 = n) → (∀ m : Nat, m ≥ 1 → m + 0 = m) := fun h m _ => h m\n",
            "pend_red",
            ft_pend_red.clone(),
        )
        .await?;
        let ck_pred = run(
            "checkpoint",
            Some(&nid_r),
            json!({
                "kind": "reduction",
                "standard": "lean-kernel",
                "obligation_id": "obligation-000001",
                "route_id": route_id,
                "claim": claim_p,
                "formal_target": ft_pend_red,
                "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
                "evidence_digests": [sha_pend_red]
            }),
            rev,
            "ck-pred",
        )?;
        rev = ck_pred["revision"].as_u64().ok_or("rev")?;
        let ck_pred_id = ck_pred["result"]["checkpoint_id"]
            .as_str()
            .ok_or("ckpr")?
            .to_string();
        let _ = record_attested_review_with_correspondence(
            &attack_root,
            &ws,
            &verifier_dir,
            &mut ws_rev,
            &mut rev,
            &AttestedReviewSpec {
                asg_id: "asg-pred",
                run_id: "run-pred",
                review_role: "result",
                target_id: &ck_pred_id,
                contract_digest: &cdig,
            },
            false,
        )?;
        let acc_pred = run(
            "accept",
            Some(&ck_pred_id),
            json!({"outcome": "reduction", "classification": "analytical", "standard": "lean-kernel", "dependency_ids": []}),
            rev,
            "acc-pred",
        )?;
        rev = acc_pred["revision"].as_u64().ok_or("rev")?;

        // P1-2: complete, deliver-attempt, is_native_attempt_resolved, AND parent resolution ALL SUCCEED!
        let _ = record_attested_review(
            &attack_root,
            &ws,
            &verifier_dir,
            &mut ws_rev,
            &mut rev,
            &AttestedReviewSpec {
                asg_id: "asg-obj-mixed",
                run_id: "run-obj-mixed",
                review_role: "result",
                target_id: "objective-000001",
                contract_digest: &cdig,
            },
        )?;
        let comp_ok = run(
            "complete",
            None,
            json!({
                "outcome": "proof",
                "acceptance_ids": [acc_q_id.clone(), acc_red_id.clone()],
                "deliverables": ["proof.tex"]
            }),
            rev,
            "comp-mixed",
        )?;
        rev = comp_ok["revision"].as_u64().ok_or("rev")?;
        let del_mixed = run(
            "deliver-attempt",
            None,
            json!({"workspace": ws.to_string_lossy()}),
            rev,
            "del-mixed",
        )?;
        let summary_mixed = &del_mixed["result"]["summary"];
        assert_eq!(
            summary_mixed["state"]["root_resolution_eligible"],
            json!(true)
        );
        assert_eq!(
            summary_mixed["state"]["root_witness_kind"],
            json!("reduction_proof")
        );
        let wids: Vec<&str> = summary_mixed["state"]["root_witness_acceptance_ids"]
            .as_array()
            .ok_or("wids")?
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(wids.contains(&acc_q_id.as_str()));
        assert!(wids.contains(&acc_red_id.as_str()));
        assert!(!wids.contains(&acc_pdir_id.as_str()));
        assert!(
            is_native_attempt_resolved(summary_mixed),
            "mixed history with settled route witness must satisfy is_native_attempt_resolved"
        );
        let dig_mixed = del_mixed["result"]["native_attempt_digest"]
            .as_str()
            .ok_or("dig")?
            .to_string();
        let store = ResearchStore::open(&ws, false)?;
        let ws_rev_now = store.load_snapshot()?.revision;
        let pa_ok = record_problem_attempt_in_verifier_dir(
            &ws,
            json!({
                "id": "pa-mixed-ok",
                "statement_id": "stmt-1",
                "kind": "solver",
                "solver": {"native_attempt_digest": dig_mixed, "applicability": "direct"},
                "outcomes": {"resolved": true}
            }),
            ws_rev_now,
            "req-pa-mixed-ok",
            Some(&verifier_dir),
        )?;
        assert_eq!(pa_ok["result"]["outcomes"]["resolved"], json!(true));

        // --- (c) P1-3: Genuine authenticated Lean receipt paired with missing obligation,
        //     mismatched root statement, and malformed assumption_ids ([null], [123], [""]) ---
        type DocMutator = fn(&mut Value);
        let p13_cases: &[(&str, DocMutator)] = &[
            ("missing_obligation", |doc| {
                doc["obligations"] = json!([]);
            }),
            ("mismatched_root_statement", |doc| {
                if let Some(obs) = doc["obligations"].as_array_mut() {
                    for ob in obs {
                        if ob["id"] == json!("obligation-000001") {
                            ob["claim"]["statement"] = json!("Different root claim statement");
                        }
                    }
                }
            }),
            ("malformed_assumptions_null", |doc| {
                if let Some(obs) = doc["obligations"].as_array_mut() {
                    for ob in obs {
                        if ob["id"] == json!("obligation-000001") {
                            ob["claim"]["assumption_ids"] = json!([null]);
                        }
                    }
                }
            }),
            ("malformed_assumptions_int", |doc| {
                if let Some(obs) = doc["obligations"].as_array_mut() {
                    for ob in obs {
                        if ob["id"] == json!("obligation-000001") {
                            ob["claim"]["assumption_ids"] = json!([123]);
                        }
                    }
                }
            }),
            ("malformed_assumptions_empty_str", |doc| {
                if let Some(obs) = doc["obligations"].as_array_mut() {
                    for ob in obs {
                        if ob["id"] == json!("obligation-000001") {
                            ob["claim"]["assumption_ids"] = json!([""]);
                        }
                    }
                }
            }),
        ];
        for (idx, (label, mutate_fn)) in p13_cases.iter().enumerate() {
            let mut mutated = summary_mixed.clone();
            mutate_fn(&mut mutated);
            let mut_dig = compute_canonical_digest(&mutated)?;
            let mut_ptr = compute_canonical_digest(&json!({
                "attack_root": mutated["attack_root"],
                "objective_id": mutated["objective_id"]
            }))?;
            let m_rev = store.mutate_serialized(
                "test.seed_p13",
                json!({}),
                &format!("seed-p13-{idx}"),
                |tx, _| {
                    tx.put_record("native_attempt", &mut_dig, mutated.clone())?;
                    tx.put_record(
                        "native_attempt_current",
                        &mut_ptr,
                        json!({
                            "attack_root": mutated["attack_root"],
                            "objective_id": mutated["objective_id"],
                            "native_attempt_digest": mut_dig
                        }),
                    )?;
                    Ok(json!({}))
                },
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
            let p13_err = record_problem_attempt_in_verifier_dir(
                &ws,
                json!({
                    "id": format!("pa-p13-{idx}"),
                    "statement_id": "stmt-1",
                    "kind": "solver",
                    "solver": {"native_attempt_digest": mut_dig, "applicability": "direct"},
                    "outcomes": {"resolved": true}
                }),
                m_rev,
                &format!("req-p13-{idx}"),
                Some(&verifier_dir),
            )
            .err()
            .ok_or_else(|| {
                format!("{label}: parent must reject missing/malformed subject binding")
            })?;
            assert!(
                p13_err
                    .to_string()
                    .contains("evidence_formal_target_mismatch")
                    || p13_err
                        .to_string()
                        .contains("evidence_formal_target_invalid"),
                "{label}: expected evidence_formal_target_mismatch/invalid, got: {p13_err}"
            );
        }
    }
    Ok(())
}

// =========================================================================
// 24. Round 16 P1-5 & P1-6:
//     (a) P1-5: Tampering execution_binding BEFORE run_admitted_experiment
//         (leaving stale binding_digest) fails closed BEFORE launch.
//     (b) P1-6: Substituting ONLY execution.outputs[output_id] with another
//         valid CAS artifact while keeping binding & sealed terminal_receipt
//         intact (and stripping terminal.binding_digest) is refused by BOTH
//         record_cycle_assessment AND evaluate_research_gate.
// =========================================================================
#[tokio::test]
async fn round16_p1_5_p1_6_prelaunch_binding_drift_and_terminal_receipt_output_substitution_refused()
-> TestResult {
    // --- (a) P1-5: Prelaunch binding drift refused before execution ---
    {
        let td = tempdir()?;
        let ws = td.path().join("ws-p15");
        let _ = init_study_workspace(&ws, "r16-p15", None)?;
        let ran_marker = td.path().join("should-not-run.marker");
        let script_path = ws.join("experiment/code/prelaunch_check.py");
        fs::create_dir_all(script_path.parent().ok_or("parent")?)?;
        fs::write(
            &script_path,
            format!(
                "import json, pathlib\npathlib.Path({:?}).write_text('ran')\nprint(json.dumps({{'metric': 1.0}}))\n",
                ran_marker.display().to_string()
            ),
        )?;
        let store = ResearchStore::open(&ws, false)?;
        let mut rev = store.load_snapshot()?.revision;
        rev = record_cycle(&ws, json!({"id": "cyc-1", "hypothesis": "H1"}), rev, "c1")?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = bind_experiment_run_request(
            &ws,
            &RunBindingRequest {
                admission_id: "adm-p15".into(),
                cycle_id: Some("cyc-1".into()),
                script: "experiment/code/prelaunch_check.py".into(),
                backend: "local".into(),
                timeout_seconds: 30.0,
                seed: Some(1),
                inputs: vec![],
                declared_outputs: None,
                outputs: None,
                metric_output: None,
                interpreter: Some("python3".into()),
                args: None,
                usage_unit: None,
            },
            rev,
            "bind-p15",
            false,
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        // Tamper stored execution_binding contents while leaving binding_digest stale!
        let snap = store.load_snapshot()?;
        let mut drifted = snap
            .get_record("execution_binding", "adm-p15")
            .cloned()
            .ok_or("binding")?;
        drifted["timeout_seconds"] = json!(99.0);
        let _ = store.mutate("test.tamper_prelaunch", json!({}), rev, "tp-1", |tx| {
            tx.put_record("execution_binding", "adm-p15", drifted)?;
            Ok(json!({}))
        })?;
        let prelaunch_err = run_admitted_experiment(
            &ws,
            &RunExperimentOptions {
                script: "code/prelaunch_check.py".into(),
                backend: "local".into(),
                timeout_seconds: 99.0,
                seed: Some(1),
                admission_id: "adm-p15".into(),
                expected_revision: None,
                request_id: "run-p15".into(),
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            },
        )
        .await
        .err()
        .ok_or("run_admitted_experiment must refuse tampered execution_binding before launch")?;
        assert!(
            prelaunch_err
                .to_string()
                .contains("binding_digest_mismatch"),
            "expected binding_digest_mismatch before launch, got: {prelaunch_err}"
        );
        assert!(
            !ran_marker.exists(),
            "script must NEVER execute when execution_binding fails digest authentication"
        );
    }

    // --- (b) P1-6: Output substitution against pinned CAS terminal_receipt & missing terminal.binding_digest ---
    {
        let td = tempdir()?;
        let ws = td.path().join("ws-p16");
        let _ = init_study_workspace(&ws, "r16-p16", None)?;
        let script_path = ws.join("experiment/code/val_p16.py");
        fs::create_dir_all(script_path.parent().ok_or("parent")?)?;
        fs::write(
            &script_path,
            b"import json, pathlib\npathlib.Path('val.json').write_text(json.dumps({'ok': True, 'val': 1}))\nprint(json.dumps({'metric': 1.0}))\n",
        )?;
        let store = ResearchStore::open(&ws, false)?;
        let mut rev = store.load_snapshot()?.revision;
        rev = record_cycle(&ws, json!({"id": "cyc-1", "hypothesis": "H1"}), rev, "c1")?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = record_cycle_plan(
            &ws,
            json!({
                "id": "plan-p16",
                "cycle_id": "cyc-1",
                "requirements": [{"id": "req-val-1", "kind": "validation"}]
            }),
            rev,
            "plan-p16",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let _ = bind_experiment_run_request(
            &ws,
            &RunBindingRequest {
                admission_id: "adm-p16".into(),
                cycle_id: Some("cyc-1".into()),
                script: "experiment/code/val_p16.py".into(),
                backend: "local".into(),
                timeout_seconds: 30.0,
                seed: Some(1),
                inputs: vec![],
                declared_outputs: None,
                outputs: Some(vec![RunOutputEntry::Spec(DeclaredOutputSpec {
                    id: Some("val_out".into()),
                    path: "val.json".into(),
                    media_type: Some("application/json".into()),
                    requirement_id: Some("req-val-1".into()),
                    optional: false,
                })]),
                metric_output: None,
                interpreter: Some("python3".into()),
                args: None,
                usage_unit: None,
            },
            rev,
            "bind-p16",
            false,
        )?;
        let run_sum = run_admitted_experiment(
            &ws,
            &RunExperimentOptions {
                script: "code/val_p16.py".into(),
                backend: "local".into(),
                timeout_seconds: 30.0,
                seed: Some(1),
                admission_id: "adm-p16".into(),
                expected_revision: None,
                request_id: "run-p16".into(),
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            },
        )
        .await?;
        let run_id = run_sum["run_id"].as_str().ok_or("run_id")?.to_string();
        let exec_id = format!("launched-{run_id}");
        let snap_orig = store.load_snapshot()?;
        let orig_exec = snap_orig
            .get_record("execution", &exec_id)
            .cloned()
            .ok_or("exec")?;
        let orig_out = orig_exec["outputs"]["val_out"].clone();
        let artifacts = store.build_artifact_store();
        let fake_bytes = br#"{"ok": true, "val": 999}"#;
        let fake_ref = artifacts.put_bytes(fake_bytes, "application/json")?;
        let fake_art_json = serde_json::to_value(&fake_ref)?;

        // Mutation 1: Substitute ONLY execution.outputs["val_out"] with fake_ref (leaving binding &
        // pinned CAS terminal_receipt untouched!).
        let mut swapped_exec = orig_exec.clone();
        swapped_exec["outputs"]["val_out"]["path"] = fake_art_json["path"].clone();
        swapped_exec["outputs"]["val_out"]["sha256"] = fake_art_json["sha256"].clone();
        swapped_exec["outputs"]["val_out"]["size"] = fake_art_json["size"].clone();
        swapped_exec["outputs"]["val_out"]["media_type"] = fake_art_json["media_type"].clone();
        rev = store.mutate_serialized("test.swap_output", json!({}), "swap-out", |tx, _| {
            tx.put_record("execution", &exec_id, swapped_exec)?;
            Ok(json!({}))
        })?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let swapped_assess_payload = json!({
            "id": "asmt-swapped",
            "cycle_id": "cyc-1",
            "disposition": "supported",
            "execution_ids": [exec_id],
            "validity_checks": [{
                "name": "chk-swap",
                "requirement_id": "req-val-1",
                "passed": true,
                "evidence": [{
                    "kind": "result",
                    "execution_id": exec_id,
                    "output_id": "val_out",
                    "artifact": fake_art_json,
                    "locator": {"kind": "json", "pointer": "/ok", "value": true}
                }]
            }]
        });
        let assess_swap_err = record_cycle_assessment(
            &ws,
            swapped_assess_payload.clone(),
            rev,
            "req-swap-assess",
        )
        .err()
        .ok_or(
            "record_cycle_assessment must refuse execution output substituted vs terminal_receipt",
        )?;
        assert!(
            assess_swap_err
                .to_string()
                .contains("validity_evidence_missing"),
            "expected validity_evidence_missing on output substitution, got: {assess_swap_err}"
        );
        let _ =
            store.mutate_serialized("test.seed_swapped_asmt", json!({}), "seed-sa", |tx, _| {
                tx.put_record("cycle_assessment", "asmt-swapped", swapped_assess_payload)?;
                Ok(json!({}))
            })?;
        let gate_swap = evaluate_research_gate(&ws, "verification")?;
        assert_eq!(
            gate_swap["ready"],
            json!(false),
            "evaluate_research_gate must refuse substituted execution output: {gate_swap}"
        );

        // Mutation 2: Restore outputs, strip execution.terminal.binding_digest -> BOTH must refuse!
        let mut stripped_exec = orig_exec.clone();
        if let Some(term_obj) = stripped_exec["terminal"].as_object_mut() {
            term_obj.remove("binding_digest");
        }
        rev = store.mutate_serialized("test.strip_term_dig", json!({}), "strip-td", |tx, _| {
            tx.put_record("execution", &exec_id, stripped_exec)?;
            Ok(json!({}))
        })?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let orig_assess_payload = json!({
            "id": "asmt-orig",
            "cycle_id": "cyc-1",
            "disposition": "supported",
            "execution_ids": [exec_id],
            "validity_checks": [{
                "name": "chk-orig",
                "requirement_id": "req-val-1",
                "passed": true,
                "evidence": [{
                    "kind": "result",
                    "execution_id": exec_id,
                    "output_id": "val_out",
                    "artifact": {
                        "path": orig_out["path"],
                        "sha256": orig_out["sha256"],
                        "size": orig_out["size"],
                        "media_type": orig_out["media_type"]
                    },
                    "locator": {"kind": "json", "pointer": "/ok", "value": true}
                }]
            }]
        });
        let assess_strip_err = record_cycle_assessment(
            &ws,
            orig_assess_payload.clone(),
            rev,
            "req-strip-assess",
        )
        .err()
        .ok_or(
            "record_cycle_assessment must refuse missing terminal.binding_digest on v2 execution",
        )?;
        assert!(
            assess_strip_err
                .to_string()
                .contains("validity_evidence_missing"),
            "expected validity_evidence_missing on stripped terminal.binding_digest, got: {assess_strip_err}"
        );
        let _ =
            store.mutate_serialized("test.seed_strip_asmt", json!({}), "seed-sta", |tx, _| {
                tx.put_record("cycle_assessment", "asmt-orig", orig_assess_payload.clone())?;
                Ok(json!({}))
            })?;
        let gate_strip = evaluate_research_gate(&ws, "verification")?;
        assert_eq!(
            gate_strip["ready"],
            json!(false),
            "evaluate_research_gate must refuse missing terminal.binding_digest: {gate_strip}"
        );

        // Positive control: restore authentic execution -> both record_cycle_assessment & gate PASS!
        rev = store.mutate_serialized("test.restore_exec", json!({}), "rest-ex", |tx, _| {
            tx.put_record("execution", &exec_id, orig_exec)?;
            Ok(json!({}))
        })?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let _ = record_cycle_assessment(
            &ws,
            json!({
                "id": "asmt-good-p16",
                "cycle_id": "cyc-1",
                "disposition": "supported",
                "execution_ids": [exec_id],
                "validity_checks": orig_assess_payload["validity_checks"]
            }),
            rev,
            "req-good-p16",
        )?;
        let gate_ok = evaluate_research_gate(&ws, "verification")?;
        assert_eq!(gate_ok["ready"], json!(true));
    }
    Ok(())
}

// =========================================================================
// 25. Round 16 P1-7: Explicit scholarly revision mismatches (`arxiv:2401.00001v1`
//     vs `arxiv:2401.00001v2` and `hexagon:2612.01095v1` vs `v2`) are refused
//     in version-bound source & reading evidence, while exact revisions pass.
// =========================================================================
#[tokio::test]
async fn round16_p1_7_scholarly_source_evidence_enforces_exact_revision_match() -> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws");
    let _ = init_study_workspace(&ws, "r16-p17", None)?;
    let store = ResearchStore::open(&ws, false)?;
    let artifacts = store.build_artifact_store();
    let arxiv_art = artifacts.put_bytes(b"arXiv v1 full text excerpt.\n", "text/plain")?;
    let hex_art = artifacts.put_bytes(b"Hexagon v1 full text excerpt.\n", "text/plain")?;
    let mut rev = store.mutate_serialized("test.seed_p17", json!({}), "seed-p17", |tx, _| {
        let arxiv_doc = json!({
            "id": "src-arxiv-v1",
            "version_id": "arxiv:2401.00001v1",
            "requested_identifier": "arxiv:2401.00001v1",
            "text": arxiv_art,
            "original": arxiv_art
        });
        let hex_doc = json!({
            "id": "src-hex-v1",
            "version_id": "hexagon:2612.01095v1",
            "requested_identifier": "hexagon:2612.01095v1",
            "text": hex_art,
            "original": hex_art
        });
        tx.put_record("source", "src-arxiv-v1", arxiv_doc.clone())?;
        tx.put_record("fulltext_capture", "arxiv:2401.00001v1", arxiv_doc)?;
        tx.put_record("source", "src-hex-v1", hex_doc.clone())?;
        tx.put_record("fulltext_capture", "hexagon:2612.01095v1", hex_doc)?;
        tx.put_record(
            "reading",
            "read-arxiv-v1",
            json!({"id": "read-arxiv-v1", "version_id": "arxiv:2401.00001v1"}),
        )?;
        Ok(json!({}))
    })?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = record_cycle(&ws, json!({"id": "cyc-1", "hypothesis": "H1"}), rev, "c1")?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Real passing validation output paired with each source check.
    let script_path = ws.join("experiment/code/val_p17.py");
    fs::create_dir_all(script_path.parent().ok_or("parent")?)?;
    fs::write(
        &script_path,
        b"import json, pathlib\npathlib.Path('val.json').write_text(json.dumps({'ok': True}))\nprint(json.dumps({'metric': 1.0}))\n",
    )?;
    rev = record_cycle_plan(
        &ws,
        json!({
            "id": "plan-p17",
            "cycle_id": "cyc-1",
            "requirements": [{"id": "req-val-17", "kind": "validation"}]
        }),
        rev,
        "plan-p17",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let _ = bind_experiment_run_request(
        &ws,
        &RunBindingRequest {
            admission_id: "adm-p17".into(),
            cycle_id: Some("cyc-1".into()),
            script: "experiment/code/val_p17.py".into(),
            backend: "local".into(),
            timeout_seconds: 30.0,
            seed: Some(1),
            inputs: vec![],
            declared_outputs: None,
            outputs: Some(vec![RunOutputEntry::Spec(DeclaredOutputSpec {
                id: Some("val_out".into()),
                path: "val.json".into(),
                media_type: Some("application/json".into()),
                requirement_id: Some("req-val-17".into()),
                optional: false,
            })]),
            metric_output: None,
            interpreter: Some("python3".into()),
            args: None,
            usage_unit: None,
        },
        rev,
        "bind-p17",
        false,
    )?;
    let run_sum = run_admitted_experiment(
        &ws,
        &RunExperimentOptions {
            script: "code/val_p17.py".into(),
            backend: "local".into(),
            timeout_seconds: 30.0,
            seed: Some(1),
            admission_id: "adm-p17".into(),
            expected_revision: None,
            request_id: "run-p17".into(),
            stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
        },
    )
    .await?;
    let exec_id = format!("launched-{}", run_sum["run_id"].as_str().ok_or("rid")?);
    let snap = store.load_snapshot()?;
    rev = snap.revision;
    let val_out = snap
        .get_record("execution", &exec_id)
        .and_then(|r| r.pointer("/outputs/val_out"))
        .cloned()
        .ok_or("val_out")?;
    let val_ev = json!({
        "kind": "result",
        "execution_id": exec_id,
        "output_id": "val_out",
        "artifact": {
            "path": val_out["path"],
            "sha256": val_out["sha256"],
            "size": val_out["size"],
            "media_type": val_out["media_type"]
        },
        "locator": {"kind": "json", "pointer": "/ok", "value": true}
    });

    let mismatched_revisions: &[(&str, Value)] = &[
        (
            "arxiv_v1_vs_v2_source_link",
            json!({
                "kind": "source",
                "link": {"source_id": "src-arxiv-v1", "version_id": "arxiv:2401.00001v2", "artifact": arxiv_art}
            }),
        ),
        (
            "arxiv_v1_vs_unversioned_source_link",
            json!({
                "kind": "source",
                "link": {"source_id": "src-arxiv-v1", "version_id": "arxiv:2401.00001", "artifact": arxiv_art}
            }),
        ),
        (
            "hexagon_v1_vs_v2_source_link",
            json!({
                "kind": "source",
                "link": {"source_id": "src-hex-v1", "version_id": "hexagon:2612.01095v2", "artifact": hex_art}
            }),
        ),
        (
            "arxiv_v1_vs_v2_reading_evidence",
            json!({
                "kind": "reading",
                "reading_id": "read-arxiv-v1",
                "version_id": "arxiv:2401.00001v2"
            }),
        ),
    ];
    for (idx, (label, item)) in mismatched_revisions.iter().enumerate() {
        let err = record_cycle_assessment(
            &ws,
            json!({
                "id": format!("asmt-rev-bad-{idx}"),
                "cycle_id": "cyc-1",
                "disposition": "supported",
                "execution_ids": [exec_id],
                "validity_checks": [{
                    "name": "chk-rev",
                    "requirement_id": "req-val-17",
                    "passed": true,
                    "evidence": [val_ev, item]
                }]
            }),
            rev,
            &format!("req-rev-bad-{idx}"),
        )
        .err()
        .ok_or_else(|| format!("{label}: mismatched scholarly revision must be refused"))?;
        assert!(
            err.to_string().contains("validity_evidence_missing"),
            "{label}: expected validity_evidence_missing, got: {err}"
        );
    }

    // Positive control: exact revision (including case-normalized prefix/version) passes!
    let _ = record_cycle_assessment(
        &ws,
        json!({
            "id": "asmt-rev-ok",
            "cycle_id": "cyc-1",
            "disposition": "supported",
            "execution_ids": [exec_id],
            "validity_checks": [{
                "name": "chk-rev-ok",
                "requirement_id": "req-val-17",
                "passed": true,
                "evidence": [
                    val_ev,
                    {
                        "kind": "source",
                        "link": {"source_id": "src-arxiv-v1", "version_id": "ARXIV:2401.00001V1", "artifact": arxiv_art}
                    },
                    {
                        "kind": "source",
                        "link": {"source_id": "src-hex-v1", "version_id": "HEXAGON:2612.01095V1", "artifact": hex_art}
                    },
                    {
                        "kind": "reading",
                        "reading_id": "read-arxiv-v1",
                        "version_id": "arxiv:2401.00001v1"
                    }
                ]
            }]
        }),
        rev,
        "req-rev-ok",
    )?;
    Ok(())
}

// =========================================================================
// 26. Round 16 P1-8 & P2-1: Colab completion verification inspects sealed
//     result file bytes on disk, rejects invalid status/exit consistency,
//     and cleanly accepts genuine 0.95.0 Colab manifests omitting missing_outputs.
// =========================================================================
#[tokio::test]
async fn round16_p1_8_p2_1_colab_sealed_result_tampering_invalid_status_and_genuine_0950_manifest()
-> TestResult {
    let td = tempdir()?;
    let sync_root = td.path().join("sync");
    let job_id = "job-r16-seal";
    let job_dir = sync_root.join("jobs").join(job_id);
    fs::create_dir_all(&job_dir)?;

    let script_bytes = b"import json, pathlib\npathlib.Path('out.json').write_text(json.dumps({'ok': True, 'v': 1}))\nprint(json.dumps({'metric': 2.5}))\n";
    let script_sha = compute_sha256_hex(script_bytes);
    fs::write(job_dir.join("run.py"), script_bytes)?;
    let cfg = json!({
        "script": "run.py",
        "interpreter": "python3",
        "timeout_seconds": 30.0,
        "declared_outputs": ["out.json"],
        "outputs": [{"id": "out", "path": "out.json", "optional": false}],
        "files": [{"path": "run.py", "sha256": script_sha}]
    });
    let cfg_sha = compute_canonical_digest(&cfg)?;
    let job_doc = json!({
        "schema_version": 2,
        "job_id": job_id,
        "admission_id": "adm-r16-seal",
        "config_sha256": cfg_sha,
        "config": cfg
    });
    let job_sha = compute_canonical_digest(&job_doc)?;
    fs::write(job_dir.join("job.json"), encode_canonical_json(&job_doc)?)?;
    fs::write(job_dir.join("READY"), format!("{job_sha}\n"))?;
    let nonce = "nonce-r16-seal-001";
    let worker = json!({
        "worker_nonce": nonce,
        "runtime": {"kind": "test"},
        "job_sha256": job_sha
    });
    fs::create_dir_all(job_dir.join("claims"))?;
    fs::write(
        job_dir.join("claims").join(format!("{nonce}.json")),
        encode_canonical_json(&worker)?,
    )?;
    fs::write(job_dir.join("PROCESSED"), encode_canonical_json(&worker)?)?;
    fs::write(
        job_dir.join(format!("GO-{nonce}")),
        encode_canonical_json(&json!({
            "admission_id": "adm-r16-seal",
            "job_sha256": job_sha,
            "worker": worker
        }))?,
    )?;

    let first = serve_colab_once(&sync_root, DEFAULT_STREAM_LIMIT_BYTES).await?;
    assert_eq!(first.executed.as_deref(), Some(job_id));
    assert!(
        first.skipped_errors.is_empty(),
        "first run errors: {:?}",
        first.skipped_errors
    );

    // Clean rescan skips cleanly with zero skipped_errors.
    let clean = serve_colab_once(&sync_root, DEFAULT_STREAM_LIMIT_BYTES).await?;
    assert!(clean.executed.is_none());
    assert!(
        clean.skipped_errors.is_empty(),
        "clean rescan errors: {:?}",
        clean.skipped_errors
    );

    let res_dir = sync_root.join("results").join(job_id);
    let out_file = res_dir.join("work/out.json");
    let manifest_path = res_dir.join("manifest.json");
    let done_path = res_dir.join("DONE");
    let orig_out_bytes = fs::read(&out_file)?;
    let orig_manifest_bytes = fs::read(&manifest_path)?;
    let orig_done_bytes = fs::read(&done_path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for p in [&out_file, &manifest_path, &done_path] {
            fs::set_permissions(p, fs::Permissions::from_mode(0o600))?;
        }
    }

    let has_recovery_err = |errors: &[Value]| -> bool {
        errors.iter().any(|e| {
            let s = e.to_string();
            s.contains(job_id) && s.contains("operator_recovery_required")
        })
    };

    // (a) Modify produced result file behind intact DONE + manifest.json -> operator_recovery_required!
    fs::write(&out_file, br#"{"ok": false, "v": 999}"#)?;
    let scan_mod = serve_colab_once(&sync_root, DEFAULT_STREAM_LIMIT_BYTES).await?;
    assert!(
        has_recovery_err(&scan_mod.skipped_errors),
        "modified sealed Colab result file must require operator recovery: {:?}",
        scan_mod.skipped_errors
    );

    // (b) Delete produced result file behind intact DONE + manifest.json -> operator_recovery_required!
    fs::remove_file(&out_file)?;
    let scan_del = serve_colab_once(&sync_root, DEFAULT_STREAM_LIMIT_BYTES).await?;
    assert!(
        has_recovery_err(&scan_del.skipped_errors),
        "deleted sealed Colab result file must require operator recovery: {:?}",
        scan_del.skipped_errors
    );
    fs::write(&out_file, &orig_out_bytes)?;

    // (c) Invalid terminal status / inconsistent completed exit_code != 0 -> operator_recovery_required!
    for (label, status_val, exit_val) in [
        ("bogus_status", json!("bogus"), json!(0)),
        ("completed_nonzero_exit", json!("completed"), json!(1)),
    ] {
        let mut bad_man: Value = serde_json::from_slice(&orig_manifest_bytes)?;
        bad_man["terminal"]["status"] = status_val;
        bad_man["terminal"]["exit_code"] = exit_val;
        let bad_bytes = encode_canonical_json(&bad_man)?.into_bytes();
        let bad_sha = compute_sha256_hex(&bad_bytes);
        fs::write(res_dir.join("manifest.json"), &bad_bytes)?;
        fs::write(res_dir.join("DONE"), format!("{bad_sha}\n"))?;
        let scan_bad = serve_colab_once(&sync_root, DEFAULT_STREAM_LIMIT_BYTES).await?;
        assert!(
            has_recovery_err(&scan_bad.skipped_errors),
            "{label}: invalid Colab terminal status/exit must require operator recovery: {:?}",
            scan_bad.skipped_errors
        );
    }

    // (d) 0.95.1 manifest omitting missing_outputs -> STILL rejected!
    {
        let mut bad_v2: Value = serde_json::from_slice(&orig_manifest_bytes)?;
        bad_v2
            .as_object_mut()
            .ok_or("obj")?
            .remove("missing_outputs");
        bad_v2["terminal"]
            .as_object_mut()
            .ok_or("term")?
            .remove("missing_outputs");
        let b = encode_canonical_json(&bad_v2)?.into_bytes();
        fs::write(res_dir.join("manifest.json"), &b)?;
        fs::write(
            res_dir.join("DONE"),
            format!("{}\n", compute_sha256_hex(&b)),
        )?;
        let scan_v2_miss = serve_colab_once(&sync_root, DEFAULT_STREAM_LIMIT_BYTES).await?;
        assert!(
            has_recovery_err(&scan_v2_miss.skipped_errors),
            "0.95.1 manifest omitting missing_outputs must require recovery: {:?}",
            scan_v2_miss.skipped_errors
        );
    }

    // (e) P2-1: Authentic 0.95.0 Colab manifest (BOTH terminal.runtime and worker.runtime set to
    //     {"kind": "exactory-rust", "version": "0.95.0"}, omitting both missing_outputs arrays
    //     exactly as 2a9b4dd3 wrote) -> cleanly skipped with zero errors; malformed version or
    //     mismatched 0.95.1 worker runtime with spoofed 0.95.0 terminal runtime -> rejected!
    {
        let mut hist_man: Value = serde_json::from_slice(&orig_manifest_bytes)?;
        hist_man
            .as_object_mut()
            .ok_or("obj")?
            .remove("missing_outputs");
        let term = hist_man["terminal"].as_object_mut().ok_or("term")?;
        term.remove("missing_outputs");
        term.insert(
            "runtime".into(),
            json!({"kind": "exactory-rust", "version": "0.95.0"}),
        );
        // First test spoofed terminal runtime (0.95.0) with current worker runtime (0.95.1) -> MUST fail!
        let spoof_bytes = encode_canonical_json(&hist_man)?.into_bytes();
        fs::write(res_dir.join("manifest.json"), &spoof_bytes)?;
        fs::write(
            res_dir.join("DONE"),
            format!("{}\n", compute_sha256_hex(&spoof_bytes)),
        )?;
        let scan_spoof = serve_colab_once(&sync_root, DEFAULT_STREAM_LIMIT_BYTES).await?;
        assert!(
            has_recovery_err(&scan_spoof.skipped_errors),
            "0.95.1 worker with spoofed 0.95.0 terminal runtime must require recovery: {:?}",
            scan_spoof.skipped_errors
        );

        // Next test malformed 4-component version "0.95.0.1" on both -> MUST fail!
        let mut bad_ver = hist_man.clone();
        bad_ver["terminal"]["runtime"] = json!({"kind": "exactory-rust", "version": "0.95.0.1"});
        bad_ver["worker"]["runtime"] = json!({"kind": "exactory-rust", "version": "0.95.0.1"});
        let bad_ver_bytes = encode_canonical_json(&bad_ver)?.into_bytes();
        fs::write(res_dir.join("manifest.json"), &bad_ver_bytes)?;
        fs::write(
            res_dir.join("DONE"),
            format!("{}\n", compute_sha256_hex(&bad_ver_bytes)),
        )?;
        let scan_bad_ver = serve_colab_once(&sync_root, DEFAULT_STREAM_LIMIT_BYTES).await?;
        assert!(
            has_recovery_err(&scan_bad_ver.skipped_errors),
            "malformed version 0.95.0.1 must NOT qualify as historical 0.95.0: {:?}",
            scan_bad_ver.skipped_errors
        );

        // Now construct an independent authentic 0.95.0 Colab workspace matching 2a9b4dd3's exact
        // historical format: BOTH PROCESSED/claims/GO worker runtime AND manifest terminal runtime
        // are {"kind": "exactory-rust", "version": "0.95.0"}, omitting missing_outputs arrays ->
        // cleanly skipped with zero errors!
        let sync_0950_td = tempdir()?;
        let sync_0950 = sync_0950_td.path();
        let h_job_id = "job-0950-authentic";
        let h_job_dir = sync_0950.join("jobs").join(h_job_id);
        let h_res_dir = sync_0950.join("results").join(h_job_id);
        fs::create_dir_all(h_job_dir.join("files"))?;
        fs::create_dir_all(h_job_dir.join("claims"))?;
        fs::create_dir_all(h_res_dir.join("work"))?;
        fs::write(h_job_dir.join("files/run.py"), script_bytes)?;
        let h_cfg = json!({
            "admission_id": "adm-0950-hist",
            "interpreter": "python3",
            "script": "run.py",
            "timeout_seconds": 15.0,
            "seed": 1,
            "files": [{"path": "run.py", "sha256": compute_sha256_hex(script_bytes)}],
            "declared_outputs": ["out.json"],
            "outputs": [{"path": "out.json", "optional": false}]
        });
        let h_cfg_sha = compute_canonical_digest(&h_cfg)?;
        let h_job_doc = json!({
            "schema_version": 2,
            "job_id": h_job_id,
            "admission_id": "adm-0950-hist",
            "config_sha256": h_cfg_sha,
            "config": h_cfg
        });
        let h_job_sha = compute_canonical_digest(&h_job_doc)?;
        let h_nonce = "nonce-0950-authentic";
        let h_runtime = json!({"kind": "exactory-rust", "version": "0.95.0"});
        let h_worker = json!({
            "worker_nonce": h_nonce,
            "runtime": h_runtime,
            "job_sha256": h_job_sha
        });
        fs::write(
            h_job_dir.join("job.json"),
            encode_canonical_json(&h_job_doc)?,
        )?;
        fs::write(h_job_dir.join("READY"), format!("{h_job_sha}\n"))?;
        fs::write(
            h_job_dir.join("claims").join(format!("{h_nonce}.json")),
            encode_canonical_json(&h_worker)?,
        )?;
        fs::write(
            h_job_dir.join("PROCESSED"),
            encode_canonical_json(&h_worker)?,
        )?;
        fs::write(
            h_job_dir.join(format!("GO-{h_nonce}")),
            encode_canonical_json(&json!({
                "admission_id": "adm-0950-hist",
                "job_sha256": h_job_sha,
                "worker": h_worker
            }))?,
        )?;
        // Exact 0.95.0 (2a9b4dd3) STARTED-<nonce> schema: ONLY job_sha256 and worker_nonce.
        fs::write(
            h_job_dir.join(format!("STARTED-{h_nonce}")),
            encode_canonical_json(&json!({
                "job_sha256": h_job_sha,
                "worker_nonce": h_nonce
            }))?,
        )?;
        let h_stdout = b"{\"ok\": true}\n";
        let h_stderr = b"";
        fs::write(h_res_dir.join("stdout"), h_stdout)?;
        fs::write(h_res_dir.join("stderr"), h_stderr)?;
        fs::write(h_res_dir.join("work/out.json"), &orig_out_bytes)?;
        let h_sealed = json!([
            {"path": "stdout", "sha256": compute_sha256_hex(h_stdout), "size": h_stdout.len() as u64},
            {"path": "stderr", "sha256": compute_sha256_hex(h_stderr), "size": h_stderr.len() as u64},
            {"path": "work/out.json", "sha256": compute_sha256_hex(&orig_out_bytes), "size": orig_out_bytes.len() as u64}
        ]);
        let h_manifest = json!({
            "job_sha256": h_job_sha,
            "worker": h_worker,
            "terminal": {
                "status": "completed",
                "exit_code": 0,
                "duration_s": 0.1,
                "config_sha256": h_cfg_sha,
                "actual_argv": ["python3", "run.py"],
                "runtime": h_runtime,
                "backend": "colab",
                "output_seal": {
                    "schema_version": 1,
                    "origin": "worker",
                    "files": h_sealed
                }
            },
            "files": h_sealed
        });
        let h_man_bytes = encode_canonical_json(&h_manifest)?.into_bytes();
        fs::write(h_res_dir.join("manifest.json"), &h_man_bytes)?;
        fs::write(
            h_res_dir.join("DONE"),
            format!("{}\n", compute_sha256_hex(&h_man_bytes)),
        )?;
        let scan_hist = serve_colab_once(sync_0950, DEFAULT_STREAM_LIMIT_BYTES).await?;
        assert!(scan_hist.executed.is_none());
        assert!(
            scan_hist.skipped_errors.is_empty(),
            "genuine 0.95.0 Colab manifest and worker pair omitting missing_outputs must skip cleanly: {:?}",
            scan_hist.skipped_errors
        );
    }

    fs::write(res_dir.join("manifest.json"), &orig_manifest_bytes)?;
    fs::write(res_dir.join("DONE"), &orig_done_bytes)?;
    Ok(())
}

// =========================================================================
// 27. Round 16 P2-2: Detached process outside the original process group
//     (setsid / start_new_session=True) holding stdout open MUST NOT block
//     run_command_with_bounded_stdout_deadline cleanup past the deadline.
// =========================================================================
#[cfg(unix)]
#[test]
fn round16_p2_2_detached_setsid_stdout_holder_respects_deadline() -> TestResult {
    let td = tempdir()?;
    let pid_file = td.path().join("detached.pid");
    let mut cmd = Command::new("python3");
    cmd.args([
        "-c",
        &format!(
            "import subprocess, sys\np = subprocess.Popen(['sleep', '30'], start_new_session=True)\nopen({:?}, 'w').write(str(p.pid))\nprint('Pages:          1', flush=True)\n",
            pid_file.display().to_string()
        ),
    ]);
    let started = Instant::now();
    let res =
        run_command_with_bounded_stdout_deadline(&mut cmd, Duration::from_millis(400), 65_536);
    let elapsed = started.elapsed();

    // Clean up detached sleep process immediately regardless of assertion outcome.
    if let Ok(pid_txt) = fs::read_to_string(&pid_file) {
        let trimmed = pid_txt.trim();
        if !trimmed.is_empty() {
            let _ = Command::new("/bin/kill").args(["-KILL", trimmed]).status();
        }
    }

    assert!(
        res.is_none(),
        "command whose detached setsid child holds stdout past deadline must return None, got: {res:?}"
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "nonblocking reader cleanup must finish promptly near 400ms deadline without waiting 30s on detached child ({elapsed:?})"
    );
    Ok(())
}

// =========================================================================
// 28. Round 17 P0-1: Real multi-package Lean 4.37.0 project authenticates
//     BOTH Main and local sub-package SharedPkg inside one verifier-owned
//     immutable dependency snapshot (project_modules, dependency_environment_digest,
//     sysroot_module_count), while symlinked .lake is refused fail-closed.
// =========================================================================
#[tokio::test]
async fn round17_p0_1_lean_multipackage_dependency_env_and_symlink_confinement() -> TestResult {
    let td = tempdir()?;
    let verifier_td = tempdir()?;
    let verifier_dir = verifier_td.path().join("verifier");
    let attack_root = td.path().join("attack-mp");
    let step_dir = attack_root.join("main/deterministic/step-mp");
    let pkg_dir = step_dir.join("packages/SharedPkg");
    fs::create_dir_all(attack_root.join(".search"))?;
    fs::create_dir_all(&pkg_dir)?;

    fs::write(
        pkg_dir.join("lakefile.toml"),
        "name = \"shared_pkg\"\ndefaultTargets = [\"SharedPkg\"]\n\n[[lean_lib]]\nname = \"SharedPkg\"\n",
    )?;
    fs::write(
        pkg_dir.join("SharedPkg.lean"),
        "def SharedGood (n : Nat) : Prop := n + 0 = n\ntheorem shared_good_holds (n : Nat) : SharedGood n := Nat.add_zero n\n",
    )?;
    fs::write(
        step_dir.join("lakefile.toml"),
        "name = \"mp_main\"\ndefaultTargets = [\"Main\"]\n\n[[require]]\nname = \"shared_pkg\"\npath = \"packages/SharedPkg\"\n\n[[lean_lib]]\nname = \"Main\"\n",
    )?;
    fs::write(
        step_dir.join("Main.lean"),
        "import SharedPkg\ntheorem mp_theorem : ∀ n : Nat, SharedGood n := fun n => shared_good_holds n\n",
    )?;
    fs::write(
        step_dir.join("axioms-check.lean"),
        "import Main\n#print axioms mp_theorem\n",
    )?;
    let ft = json!({
        "outcome": "proof",
        "module": "Main",
        "declaration": "mp_theorem",
        "proposition": "∀ n : Nat, SharedGood n",
        "claim_statement": "∀ n : Nat, SharedGood n",
        "assumption_ids": []
    });
    fs::write(
        step_dir.join(LEAN_FORMAL_TARGET_FILE_NAME),
        encode_canonical_json(&ft)?,
    )?;

    let out = verify_attack_step_in_verifier_dir(
        &attack_root,
        "main",
        "step-mp",
        StepVerifyKind::Lean,
        Some(&verifier_dir),
    )
    .await?;
    assert_eq!(
        out["status"],
        json!("pass"),
        "multi-package Lean step must pass: {out}"
    );
    assert_eq!(
        out["verifier_standing"],
        json!(STEP_VERIFIER_STANDING_PRODUCTION)
    );
    let res_doc: Value = serde_json::from_slice(&fs::read(step_dir.join("result.json"))?)?;
    let sem = &res_doc["formal_semantics"];
    let dep_env_digest = sem["dependency_environment_digest"]
        .as_str()
        .ok_or("missing dependency_environment_digest")?;
    assert_eq!(dep_env_digest.len(), 64);
    assert!(
        sem["sysroot_module_count"].as_u64().unwrap_or(0) > 0,
        "sysroot_module_count must be positive: {sem}"
    );
    let proj_mods = sem["project_modules"]
        .as_array()
        .ok_or("missing project_modules")?;
    let mut mod_names: Vec<&str> = proj_mods
        .iter()
        .filter_map(|m| m["module"].as_str())
        .collect();
    mod_names.sort();
    assert!(
        mod_names.contains(&"Main") && mod_names.contains(&"SharedPkg"),
        "project_modules must authenticate BOTH Main and SharedPkg: {proj_mods:?}"
    );
    for entry in proj_mods {
        assert_eq!(
            entry["olean_sha256"].as_str().map(str::len),
            Some(64),
            "every project module must bind a 64-hex olean_sha256: {entry}"
        );
    }
    let receipt_sha = res_doc["receipt_sha256"].as_str().ok_or("receipt_sha256")?;
    let step_rec: Value = serde_json::from_slice(&fs::read(
        attack_root
            .join(".search/verified-steps")
            .join(format!("{receipt_sha}.json")),
    )?)?;
    assert_eq!(
        step_rec["formal_semantics"], res_doc["formal_semantics"],
        "verified-steps record must preserve exact formal_semantics including dependency_environment_digest"
    );

    // Negative control: symlinked .lake pointing outside the step directory fails closed!
    #[cfg(unix)]
    {
        let sym_step = attack_root.join("main/deterministic/step-sym-lake");
        let outside_lake = td.path().join("outside-lake");
        fs::create_dir_all(&sym_step)?;
        fs::create_dir_all(&outside_lake)?;
        fs::write(
            sym_step.join("lakefile.toml"),
            "name = \"sym_step\"\ndefaultTargets = [\"Main\"]\n\n[[lean_lib]]\nname = \"Main\"\n",
        )?;
        fs::write(
            sym_step.join("Main.lean"),
            "theorem t : ∀ n : Nat, n + 0 = n := Nat.add_zero\n",
        )?;
        fs::write(
            sym_step.join("axioms-check.lean"),
            "import Main\n#print axioms t\n",
        )?;
        fs::write(
            sym_step.join(LEAN_FORMAL_TARGET_FILE_NAME),
            encode_canonical_json(&json!({
                "outcome": "proof",
                "module": "Main",
                "declaration": "t",
                "proposition": "∀ n : Nat, n + 0 = n",
                "claim_statement": "∀ n : Nat, n + 0 = n",
                "assumption_ids": []
            }))?,
        )?;
        std::os::unix::fs::symlink(&outside_lake, sym_step.join(".lake"))?;
        let sym_err = verify_attack_step_in_verifier_dir(
            &attack_root,
            "main",
            "step-sym-lake",
            StepVerifyKind::Lean,
            Some(&verifier_dir),
        )
        .await
        .err()
        .ok_or("symlinked .lake must be refused")?;
        assert!(
            sym_err.to_string().contains("symlink") || sym_err.to_string().contains("confinement"),
            "expected symlink refusal for .lake, got: {sym_err}"
        );
    }
    Ok(())
}

// =========================================================================
// 29. Round 17 P1-1 & P1-2:
//     (a) P1-1(a): A dependency-invalid proof on root does NOT manufacture a
//         spurious conflict against an independent valid counterexample.
//     (b) P1-1(b): When one of two root counterexamples loses its prerequisite
//         dependency, the remaining independent valid counterexample STILL
//         resolves the root obligation cleanly.
//     (c) P1-2: Completing a workspace-attested tree without a parent research
//         store (resolver = None) fails closed with attestation_store_missing,
//         matching audit.
// =========================================================================
#[tokio::test]
async fn round17_p1_1_p1_2_dependency_valid_conflicts_independent_cex_and_missing_store()
-> TestResult {
    // --- (a) P1-1(a): Dependency-invalid proof does NOT block independent valid counterexample ---
    {
        let td = tempdir()?;
        let verifier_td = tempdir()?;
        let verifier_dir = verifier_td.path().join("verifier");
        let ws = td.path().join("ws-p11a");
        let attack_root = td.path().join("attack-p11a");
        seed_study_blobs(&attack_root)?;
        let root_stmt =
            "For every positive integer n >= 1, root property S_p11a(n) holds uniformly.";
        let helper_stmt =
            "For every positive integer n >= 1, helper lemma H_p11a(n) holds uniformly.";
        let mut ws_rev = init_problem_with_openai_route(&ws, root_stmt)?;
        let run = |cmd: &'static str, target: Option<&str>, spec: Value, r: u64, req: &str| {
            execute_search_command_in_verifier_dir(
                &attack_root,
                &SearchCommandRequest {
                    command: cmd,
                    target,
                    spec,
                    workspace_root: Some(&ws),
                    expected_revision: Some(r),
                    request_id: Some(req),
                    is_check: false,
                },
                Some(&verifier_dir),
            )
        };
        let contract = build_contract("n-root", root_stmt, "reviewed");
        let claim_root = contract["original_claim"].clone();
        let claim_helper = json!({
            "statement": helper_stmt,
            "quantifiers": ["forall n >= 1"],
            "assumption_ids": [],
            "proof_policy": "reviewed",
            "scope": {"kind": "named", "name": "helper"}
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
            json!({"session_id": "antigravity:r17-p11a", "focus_request_id": "f-p11a"}),
            rev,
            "foc",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;

        // Admit root node and helper node.
        let pr_r = run(
            "propose",
            None,
            build_proposal("formal", "n-root", claim_root.clone()),
            rev,
            "pr-r",
        )?;
        rev = pr_r["revision"].as_u64().ok_or("rev")?;
        let pid_r = pr_r["result"]["proposal_id"]
            .as_str()
            .ok_or("pid_r")?
            .to_string();
        let mut prop_h = build_proposal("formal", "n-helper", claim_helper.clone());
        if let Some(m) = prop_h.as_object_mut() {
            m.insert("parent_slug".into(), json!("n-root"));
            m.insert(
                "route".into(),
                json!({
                    "conclusion": "obligation-000001",
                    "premises": ["obligation-000002"],
                    "classification": "analytical"
                }),
            );
        }
        let pr_h = run("propose", None, prop_h, rev, "pr-h")?;
        rev = pr_h["revision"].as_u64().ok_or("rev")?;
        let pid_h = pr_h["result"]["proposal_id"]
            .as_str()
            .ok_or("pid_h")?
            .to_string();
        let ob_h = "obligation-000002".to_string();
        for (idx, pid) in [pid_r.as_str(), pid_h.as_str()].iter().enumerate() {
            let _ = record_attested_review(
                &attack_root,
                &ws,
                &verifier_dir,
                &mut ws_rev,
                &mut rev,
                &AttestedReviewSpec {
                    asg_id: &format!("asg-p-{idx}"),
                    run_id: &format!("run-p-{idx}"),
                    review_role: "proposal",
                    target_id: pid,
                    contract_digest: &cdig,
                },
            )?;
        }
        let adm_r = run("admit", Some(&pid_r), json!({}), rev, "adm-r")?;
        rev = adm_r["revision"].as_u64().ok_or("rev")?;
        let nid_r = adm_r["result"]["node_id"]
            .as_str()
            .ok_or("nid_r")?
            .to_string();
        let adm_h = run("admit", Some(&pid_h), json!({}), rev, "adm-h")?;
        rev = adm_h["revision"].as_u64().ok_or("rev")?;
        let nid_h = adm_h["result"]["node_id"]
            .as_str()
            .ok_or("nid_h")?
            .to_string();

        // 1. Accept proof for helper obligation, then accept root proof depending on it.
        let verify_cert_step = |slug: &str, step_name: &str| {
            let root = attack_root.clone();
            let vdir = verifier_dir.clone();
            let slug = slug.to_string();
            let step_name = step_name.to_string();
            async move {
                let sdir = root.join(&slug).join("deterministic").join(&step_name);
                fs::create_dir_all(&sdir)?;
                fs::write(sdir.join("check.sh"), b"#!/bin/sh\necho 'ok'\n")?;
                let out = verify_attack_step_in_verifier_dir(
                    &root,
                    &slug,
                    &step_name,
                    StepVerifyKind::Certificate,
                    Some(&vdir),
                )
                .await?;
                assert_eq!(out["status"], json!("pass"));
                Ok::<String, Box<dyn Error>>(compute_sha256_hex(&fs::read(
                    sdir.join("result.json"),
                )?))
            }
        };
        let ev_hp = verify_cert_step("n-helper", "step-hp").await?;
        let ev_rp = verify_cert_step("n-root", "step-rp").await?;
        let ev_rc = verify_cert_step("n-root", "step-rc").await?;
        rev = run(
            "begin",
            Some(&nid_h),
            json!({"move": 1, "author_id": "author-1"}),
            rev,
            "beg-h",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let ck_h_p = run(
            "checkpoint",
            Some(&nid_h),
            json!({
                "kind": "proof",
                "standard": "reviewed",
                "obligation_id": ob_h,
                "claim": claim_helper.clone(),
                "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
                "evidence_digests": [ev_hp]
            }),
            rev,
            "ck-hp",
        )?;
        rev = ck_h_p["revision"].as_u64().ok_or("rev")?;
        let ck_hp_id = ck_h_p["result"]["checkpoint_id"]
            .as_str()
            .ok_or("ckhp")?
            .to_string();
        let _ = record_attested_review(
            &attack_root,
            &ws,
            &verifier_dir,
            &mut ws_rev,
            &mut rev,
            &AttestedReviewSpec {
                asg_id: "asg-hp",
                run_id: "run-hp",
                review_role: "result",
                target_id: &ck_hp_id,
                contract_digest: &cdig,
            },
        )?;
        let acc_hp = run(
            "accept",
            Some(&ck_hp_id),
            json!({"outcome": "proof", "classification": "analytical", "standard": "reviewed", "dependency_ids": []}),
            rev,
            "acc-hp",
        )?;
        rev = acc_hp["revision"].as_u64().ok_or("rev")?;
        let acc_hp_id = acc_hp["result"]["acceptance_id"]
            .as_str()
            .ok_or("ahp")?
            .to_string();

        // Retreat helper temporarily, accept root proof depending on acc_hp AND an independent root counterexample.
        rev = run(
            "retreat",
            Some(&nid_h),
            json!({"criterion_id":"switch methods","reason": "switch to root"}),
            rev,
            "ret-h1",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = run(
            "begin",
            Some(&nid_r),
            json!({"move": 1, "author_id": "author-1"}),
            rev,
            "beg-r",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let ck_rp = run(
            "checkpoint",
            Some(&nid_r),
            json!({
                "kind": "proof",
                "standard": "reviewed",
                "obligation_id": "obligation-000001",
                "claim": claim_root.clone(),
                "dependency_ids": [acc_hp_id.clone()],
                "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
                "evidence_digests": [ev_rp]
            }),
            rev,
            "ck-rp",
        )?;
        rev = ck_rp["revision"].as_u64().ok_or("rev")?;
        let ck_rp_id = ck_rp["result"]["checkpoint_id"]
            .as_str()
            .ok_or("ckrp")?
            .to_string();
        let _ = record_attested_review(
            &attack_root,
            &ws,
            &verifier_dir,
            &mut ws_rev,
            &mut rev,
            &AttestedReviewSpec {
                asg_id: "asg-rp",
                run_id: "run-rp",
                review_role: "result",
                target_id: &ck_rp_id,
                contract_digest: &cdig,
            },
        )?;
        let acc_rp = run(
            "accept",
            Some(&ck_rp_id),
            json!({"outcome": "proof", "classification": "analytical", "standard": "reviewed", "dependency_ids": [acc_hp_id]}),
            rev,
            "acc-rp",
        )?;
        rev = acc_rp["revision"].as_u64().ok_or("rev")?;

        let ck_rc = run(
            "checkpoint",
            Some(&nid_r),
            json!({
                "kind": "proof",
                "outcome": "counterexample",
                "standard": "reviewed",
                "obligation_id": "obligation-000001",
                "claim": claim_root.clone(),
                "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
                "evidence_digests": [ev_rc]
            }),
            rev,
            "ck-rc",
        )?;
        rev = ck_rc["revision"].as_u64().ok_or("rev")?;
        let ck_rc_id = ck_rc["result"]["checkpoint_id"]
            .as_str()
            .ok_or("ckrc")?
            .to_string();
        let _ = record_attested_review(
            &attack_root,
            &ws,
            &verifier_dir,
            &mut ws_rev,
            &mut rev,
            &AttestedReviewSpec {
                asg_id: "asg-rc",
                run_id: "run-rc",
                review_role: "result",
                target_id: &ck_rc_id,
                contract_digest: &cdig,
            },
        )?;
        let acc_rc = run(
            "accept",
            Some(&ck_rc_id),
            json!({"outcome": "counterexample", "classification": "analytical", "standard": "reviewed", "dependency_ids": []}),
            rev,
            "acc-rc",
        )?;
        rev = acc_rc["revision"].as_u64().ok_or("rev")?;
        let acc_rc_id = acc_rc["result"]["acceptance_id"]
            .as_str()
            .ok_or("arc")?
            .to_string();

        // 2. Now conflict the helper obligation with a counterexample on a fresh helper node ->
        //    acc_hp's obligation is now conflicted, making acc_rp dependency-invalid!
        let mut prop_h2 = build_proposal("formal", "n-helper-cex", claim_helper.clone());
        if let Some(m) = prop_h2.as_object_mut() {
            m.insert("parent_slug".into(), json!("n-root"));
            m.insert("obligation_id".into(), json!(ob_h));
        }
        let pr_h2 = run("propose", None, prop_h2, rev, "pr-h2")?;
        rev = pr_h2["revision"].as_u64().ok_or("rev")?;
        let pid_h2 = pr_h2["result"]["proposal_id"]
            .as_str()
            .ok_or("pid_h2")?
            .to_string();
        let _ = record_attested_review(
            &attack_root,
            &ws,
            &verifier_dir,
            &mut ws_rev,
            &mut rev,
            &AttestedReviewSpec {
                asg_id: "asg-ph2",
                run_id: "run-ph2",
                review_role: "proposal",
                target_id: &pid_h2,
                contract_digest: &cdig,
            },
        )?;
        let adm_h2 = run("admit", Some(&pid_h2), json!({}), rev, "adm-h2")?;
        rev = adm_h2["revision"].as_u64().ok_or("rev")?;
        let nid_h2 = adm_h2["result"]["node_id"]
            .as_str()
            .ok_or("nid_h2")?
            .to_string();
        rev = run(
            "retreat",
            Some(&nid_r),
            json!({"criterion_id":"switch methods","reason": "test helper cex"}),
            rev,
            "ret-r1",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = run(
            "begin",
            Some(&nid_h2),
            json!({"move": 1, "author_id": "author-1"}),
            rev,
            "beg-h2",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let ev_hc = verify_cert_step("n-helper-cex", "step-hc").await?;
        let ck_hc = run(
            "checkpoint",
            Some(&nid_h2),
            json!({
                "kind": "proof",
                "outcome": "counterexample",
                "standard": "reviewed",
                "obligation_id": ob_h,
                "claim": claim_helper.clone(),
                "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
                "evidence_digests": [ev_hc]
            }),
            rev,
            "ck-hc",
        )?;
        rev = ck_hc["revision"].as_u64().ok_or("rev")?;
        let ck_hc_id = ck_hc["result"]["checkpoint_id"]
            .as_str()
            .ok_or("ckhc")?
            .to_string();
        let _ = record_attested_review(
            &attack_root,
            &ws,
            &verifier_dir,
            &mut ws_rev,
            &mut rev,
            &AttestedReviewSpec {
                asg_id: "asg-hc",
                run_id: "run-hc",
                review_role: "result",
                target_id: &ck_hc_id,
                contract_digest: &cdig,
            },
        )?;
        let acc_hc = run(
            "accept",
            Some(&ck_hc_id),
            json!({"outcome": "counterexample", "classification": "analytical", "standard": "reviewed", "dependency_ids": []}),
            rev,
            "acc-hc",
        )?;
        rev = acc_hc["revision"].as_u64().ok_or("rev")?;

        // P1-1(a): Because acc_rp is dependency-invalid, it MUST NOT manufacture a conflict with acc_rc!
        let _ = record_attested_review(
            &attack_root,
            &ws,
            &verifier_dir,
            &mut ws_rev,
            &mut rev,
            &AttestedReviewSpec {
                asg_id: "asg-obj-a",
                run_id: "run-obj-a",
                review_role: "result",
                target_id: "objective-000001",
                contract_digest: &cdig,
            },
        )?;

        // P1-2: Before completing with ws, verify complete with workspace_root: None fails closed
        // with attestation_store_missing!
        let missing_store_err = execute_search_command_in_verifier_dir(
            &attack_root,
            &SearchCommandRequest {
                command: "complete",
                target: None,
                spec: json!({
                    "outcome": "counterexample",
                    "acceptance_ids": [acc_rc_id.clone()],
                    "deliverables": ["proof.tex"]
                }),
                workspace_root: None,
                expected_revision: Some(rev),
                request_id: Some("comp-missing-store"),
                is_check: false,
            },
            Some(&verifier_dir),
        )
        .err()
        .ok_or("P1-2: complete without workspace attestation store must fail closed")?;
        assert!(
            missing_store_err
                .to_string()
                .contains("attestation_store_missing"),
            "P1-2: expected attestation_store_missing, got: {missing_store_err}"
        );

        // With workspace_root: Some(&ws), complete SUCCEEDS on the independent valid counterexample!
        let comp_ok = run(
            "complete",
            None,
            json!({
                "outcome": "counterexample",
                "acceptance_ids": [acc_rc_id.clone()],
                "deliverables": ["proof.tex"]
            }),
            rev,
            "comp-p11a-ok",
        )?;
        rev = comp_ok["revision"].as_u64().ok_or("rev")?;
        let del_ok = run(
            "deliver-attempt",
            None,
            json!({"workspace": ws.to_string_lossy()}),
            rev,
            "del-p11a",
        )?;
        assert_eq!(
            del_ok["result"]["summary"]["state"]["root_resolution_eligible"],
            json!(true)
        );
        assert_eq!(
            del_ok["result"]["summary"]["state"]["root_resolution_outcome"],
            json!("counterexample")
        );
        assert_eq!(
            del_ok["result"]["summary"]["state"]["root_witness_kind"],
            json!("direct_counterexample")
        );
        assert_eq!(
            del_ok["result"]["summary"]["state"]["root_witness_acceptance_ids"],
            json!([acc_rc_id])
        );
    }

    // --- (b) P1-1(b): Independent valid root counterexample survives another counterexample's broken dependency ---
    {
        let td = tempdir()?;
        let verifier_td = tempdir()?;
        let verifier_dir = verifier_td.path().join("verifier");
        let ws = td.path().join("ws-p11b");
        let attack_root = td.path().join("attack-p11b");
        seed_study_blobs(&attack_root)?;
        let root_stmt =
            "For every positive integer n >= 1, root property S_p11b(n) holds uniformly.";
        let helper_stmt =
            "For every positive integer n >= 1, helper lemma H_p11b(n) holds uniformly.";
        let mut ws_rev = init_problem_with_openai_route(&ws, root_stmt)?;
        let run = |cmd: &'static str, target: Option<&str>, spec: Value, r: u64, req: &str| {
            execute_search_command_in_verifier_dir(
                &attack_root,
                &SearchCommandRequest {
                    command: cmd,
                    target,
                    spec,
                    workspace_root: Some(&ws),
                    expected_revision: Some(r),
                    request_id: Some(req),
                    is_check: false,
                },
                Some(&verifier_dir),
            )
        };
        let contract = build_contract("n-root", root_stmt, "reviewed");
        let claim_root = contract["original_claim"].clone();
        let claim_helper = json!({
            "statement": helper_stmt,
            "quantifiers": ["forall n >= 1"],
            "assumption_ids": [],
            "proof_policy": "reviewed",
            "scope": {"kind": "named", "name": "helper-b"}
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
            json!({"session_id": "antigravity:r17-p11b", "focus_request_id": "f-p11b"}),
            rev,
            "foc",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;

        let pr_r = run(
            "propose",
            None,
            build_proposal("formal", "n-root", claim_root.clone()),
            rev,
            "pr-r",
        )?;
        rev = pr_r["revision"].as_u64().ok_or("rev")?;
        let pid_r = pr_r["result"]["proposal_id"]
            .as_str()
            .ok_or("pid_r")?
            .to_string();
        let mut prop_h = build_proposal("formal", "n-helper", claim_helper.clone());
        if let Some(m) = prop_h.as_object_mut() {
            m.insert("parent_slug".into(), json!("n-root"));
            m.insert(
                "route".into(),
                json!({
                    "conclusion": "obligation-000001",
                    "premises": ["obligation-000002"],
                    "classification": "analytical"
                }),
            );
        }
        let pr_h = run("propose", None, prop_h, rev, "pr-h")?;
        rev = pr_h["revision"].as_u64().ok_or("rev")?;
        let pid_h = pr_h["result"]["proposal_id"]
            .as_str()
            .ok_or("pid_h")?
            .to_string();
        let ob_h = "obligation-000002".to_string();
        for (idx, pid) in [pid_r.as_str(), pid_h.as_str()].iter().enumerate() {
            let _ = record_attested_review(
                &attack_root,
                &ws,
                &verifier_dir,
                &mut ws_rev,
                &mut rev,
                &AttestedReviewSpec {
                    asg_id: &format!("asg-pb-{idx}"),
                    run_id: &format!("run-pb-{idx}"),
                    review_role: "proposal",
                    target_id: pid,
                    contract_digest: &cdig,
                },
            )?;
        }
        let adm_r = run("admit", Some(&pid_r), json!({}), rev, "adm-r")?;
        rev = adm_r["revision"].as_u64().ok_or("rev")?;
        let nid_r = adm_r["result"]["node_id"]
            .as_str()
            .ok_or("nid_r")?
            .to_string();
        let adm_h = run("admit", Some(&pid_h), json!({}), rev, "adm-h")?;
        rev = adm_h["revision"].as_u64().ok_or("rev")?;
        let nid_h = adm_h["result"]["node_id"]
            .as_str()
            .ok_or("nid_h")?
            .to_string();

        // Accept helper proof, then TWO root counterexamples: cex_dep (depends on helper) and cex_indep (no deps).
        let verify_cert_step = |slug: &str, step_name: &str| {
            let root = attack_root.clone();
            let vdir = verifier_dir.clone();
            let slug = slug.to_string();
            let step_name = step_name.to_string();
            async move {
                let sdir = root.join(&slug).join("deterministic").join(&step_name);
                fs::create_dir_all(&sdir)?;
                fs::write(sdir.join("check.sh"), b"#!/bin/sh\necho 'ok'\n")?;
                let out = verify_attack_step_in_verifier_dir(
                    &root,
                    &slug,
                    &step_name,
                    StepVerifyKind::Certificate,
                    Some(&vdir),
                )
                .await?;
                assert_eq!(out["status"], json!("pass"));
                Ok::<String, Box<dyn Error>>(compute_sha256_hex(&fs::read(
                    sdir.join("result.json"),
                )?))
            }
        };
        let ev_hp = verify_cert_step("n-helper", "step-hpb").await?;
        let ev_c1 = verify_cert_step("n-root", "step-c1").await?;
        let ev_c2 = verify_cert_step("n-root", "step-c2").await?;
        rev = run(
            "begin",
            Some(&nid_h),
            json!({"move": 1, "author_id": "author-1"}),
            rev,
            "beg-h",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let ck_hp = run(
            "checkpoint",
            Some(&nid_h),
            json!({"kind": "proof", "standard": "reviewed", "obligation_id": ob_h, "claim": claim_helper.clone(), "origin": {"kind": "external_result", "source_id": "deterministic-step-1"}, "evidence_digests": [ev_hp]}),
            rev,
            "ck-hp",
        )?;
        rev = ck_hp["revision"].as_u64().ok_or("rev")?;
        let ck_hp_id = ck_hp["result"]["checkpoint_id"]
            .as_str()
            .ok_or("ckhp")?
            .to_string();
        let _ = record_attested_review(
            &attack_root,
            &ws,
            &verifier_dir,
            &mut ws_rev,
            &mut rev,
            &AttestedReviewSpec {
                asg_id: "asg-hpb",
                run_id: "run-hpb",
                review_role: "result",
                target_id: &ck_hp_id,
                contract_digest: &cdig,
            },
        )?;
        let acc_hp_id = run("accept", Some(&ck_hp_id), json!({"outcome": "proof", "classification": "analytical", "standard": "reviewed", "dependency_ids": []}), rev, "acc-hp")?["result"]["acceptance_id"].as_str().ok_or("ahp")?.to_string();
        rev += 1;
        rev = run(
            "retreat",
            Some(&nid_h),
            json!({"criterion_id":"switch methods","reason": "switch"}),
            rev,
            "ret-h",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = run(
            "begin",
            Some(&nid_r),
            json!({"move": 1, "author_id": "author-1"}),
            rev,
            "beg-r",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;

        let ck_c1 = run(
            "checkpoint",
            Some(&nid_r),
            json!({"kind": "proof", "outcome": "counterexample", "standard": "reviewed", "obligation_id": "obligation-000001", "claim": claim_root.clone(), "dependency_ids": [acc_hp_id.clone()], "origin": {"kind": "external_result", "source_id": "deterministic-step-1"}, "evidence_digests": [ev_c1]}),
            rev,
            "ck-c1",
        )?;
        rev = ck_c1["revision"].as_u64().ok_or("rev")?;
        let ck_c1_id = ck_c1["result"]["checkpoint_id"]
            .as_str()
            .ok_or("c1")?
            .to_string();
        let _ = record_attested_review(
            &attack_root,
            &ws,
            &verifier_dir,
            &mut ws_rev,
            &mut rev,
            &AttestedReviewSpec {
                asg_id: "asg-c1",
                run_id: "run-c1",
                review_role: "result",
                target_id: &ck_c1_id,
                contract_digest: &cdig,
            },
        )?;
        let acc_c1 = run(
            "accept",
            Some(&ck_c1_id),
            json!({"outcome": "counterexample", "classification": "analytical", "standard": "reviewed", "dependency_ids": [acc_hp_id]}),
            rev,
            "acc-c1",
        )?;
        rev = acc_c1["revision"].as_u64().ok_or("rev")?;

        let ck_c2 = run(
            "checkpoint",
            Some(&nid_r),
            json!({"kind": "proof", "outcome": "counterexample", "standard": "reviewed", "obligation_id": "obligation-000001", "claim": claim_root.clone(), "origin": {"kind": "external_result", "source_id": "deterministic-step-1"}, "evidence_digests": [ev_c2]}),
            rev,
            "ck-c2",
        )?;
        rev = ck_c2["revision"].as_u64().ok_or("rev")?;
        let ck_c2_id = ck_c2["result"]["checkpoint_id"]
            .as_str()
            .ok_or("c2")?
            .to_string();
        let _ = record_attested_review(
            &attack_root,
            &ws,
            &verifier_dir,
            &mut ws_rev,
            &mut rev,
            &AttestedReviewSpec {
                asg_id: "asg-c2",
                run_id: "run-c2",
                review_role: "result",
                target_id: &ck_c2_id,
                contract_digest: &cdig,
            },
        )?;
        let acc_c2 = run(
            "accept",
            Some(&ck_c2_id),
            json!({"outcome": "counterexample", "classification": "analytical", "standard": "reviewed", "dependency_ids": []}),
            rev,
            "acc-c2",
        )?;
        rev = acc_c2["revision"].as_u64().ok_or("rev")?;
        let acc_c2_id = acc_c2["result"]["acceptance_id"]
            .as_str()
            .ok_or("ac2")?
            .to_string();

        // Now break helper obligation with a counterexample so acc_c1's dependency fails!
        let mut prop_h2 = build_proposal("formal", "n-helper-cex-b", claim_helper.clone());
        if let Some(m) = prop_h2.as_object_mut() {
            m.insert("parent_slug".into(), json!("n-root"));
            m.insert("obligation_id".into(), json!(ob_h));
        }
        let pr_h2 = run("propose", None, prop_h2, rev, "pr-h2b")?;
        rev = pr_h2["revision"].as_u64().ok_or("rev")?;
        let pid_h2 = pr_h2["result"]["proposal_id"]
            .as_str()
            .ok_or("pid_h2")?
            .to_string();
        let _ = record_attested_review(
            &attack_root,
            &ws,
            &verifier_dir,
            &mut ws_rev,
            &mut rev,
            &AttestedReviewSpec {
                asg_id: "asg-ph2b",
                run_id: "run-ph2b",
                review_role: "proposal",
                target_id: &pid_h2,
                contract_digest: &cdig,
            },
        )?;
        let adm_h2 = run("admit", Some(&pid_h2), json!({}), rev, "adm-h2b")?;
        rev = adm_h2["revision"].as_u64().ok_or("rev")?;
        let nid_h2 = adm_h2["result"]["node_id"]
            .as_str()
            .ok_or("nid_h2")?
            .to_string();
        rev = run(
            "retreat",
            Some(&nid_r),
            json!({"criterion_id":"switch methods","reason": "break helper"}),
            rev,
            "ret-rb",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = run(
            "begin",
            Some(&nid_h2),
            json!({"move": 1, "author_id": "author-1"}),
            rev,
            "beg-h2b",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let ev_hcb = verify_cert_step("n-helper-cex-b", "step-hcb").await?;
        let ck_hc = run(
            "checkpoint",
            Some(&nid_h2),
            json!({"kind": "proof", "outcome": "counterexample", "standard": "reviewed", "obligation_id": ob_h, "claim": claim_helper.clone(), "origin": {"kind": "external_result", "source_id": "deterministic-step-1"}, "evidence_digests": [ev_hcb]}),
            rev,
            "ck-hcb",
        )?;
        rev = ck_hc["revision"].as_u64().ok_or("rev")?;
        let ck_hc_id = ck_hc["result"]["checkpoint_id"]
            .as_str()
            .ok_or("ckhc")?
            .to_string();
        let _ = record_attested_review(
            &attack_root,
            &ws,
            &verifier_dir,
            &mut ws_rev,
            &mut rev,
            &AttestedReviewSpec {
                asg_id: "asg-hcb",
                run_id: "run-hcb",
                review_role: "result",
                target_id: &ck_hc_id,
                contract_digest: &cdig,
            },
        )?;
        rev = run("accept", Some(&ck_hc_id), json!({"outcome": "counterexample", "classification": "analytical", "standard": "reviewed", "dependency_ids": []}), rev, "acc-hcb")?["revision"].as_u64().ok_or("rev")?;

        // Independent counterexample acc_c2 MUST still resolve root without being poisoned by acc_c1!
        let del_b = run(
            "deliver-attempt",
            None,
            json!({"workspace": ws.to_string_lossy()}),
            rev,
            "del-p11b",
        )?;
        assert_eq!(
            del_b["result"]["summary"]["state"]["root_resolution_eligible"],
            json!(true)
        );
        assert_eq!(
            del_b["result"]["summary"]["state"]["root_resolution_outcome"],
            json!("counterexample")
        );
        assert_eq!(
            del_b["result"]["summary"]["state"]["root_witness_acceptance_ids"],
            json!([acc_c2_id])
        );
    }
    Ok(())
}

// =========================================================================
// 30. Round 17 P1-3, P1-4, P1-5:
//     (a) P1-3: Missing execution_admission, mismatched cycle_id, or tampered
//         binding_digest on execution_admission fails BEFORE launch.
//     (b) P1-4: Missing execution_binding, forged origin.kind="imported" on a
//         managed execution record, and corrupted terminal_receipt fail closed.
//     (c) P1-5: Genuine zero-exit execution with NO metric (summary.ok == false)
//         cannot gain readiness or positive checkpoint credit by mutating
//         execution_observation.summary.ok = true; mutating generation_id or
//         removing/corrupting log_artifact also fails closed.
// =========================================================================
#[tokio::test]
async fn round17_p1_3_p1_4_p1_5_managed_admission_binding_and_observation_summary_auth()
-> TestResult {
    // --- (a) P1-3: Prelaunch admission integrity enforced before execution ---
    {
        let td = tempdir()?;
        let ws = td.path().join("ws-p13");
        let _ = init_study_workspace(&ws, "r17-p13", None)?;
        let store = ResearchStore::open(&ws, false)?;
        let sentinel = td.path().join("must_not_run.flag");
        fs::create_dir_all(ws.join("experiment/code"))?;
        fs::write(
            ws.join("experiment/code/probe.py"),
            format!(
                "import json, pathlib\npathlib.Path({:?}).write_text('RAN')\nprint(json.dumps({{'metric': 1.0}}))\n",
                sentinel.display().to_string()
            ),
        )?;
        let mut rev = store.load_snapshot()?.revision;
        rev =
            record_cycle(&ws, json!({"id": "cyc-1", "hypothesis": "h"}), rev, "cyc-1")?["revision"]
                .as_u64()
                .ok_or("rev")?;
        let _ = bind_experiment_run_request(
            &ws,
            &RunBindingRequest {
                admission_id: "adm-p13".into(),
                cycle_id: Some("cyc-1".into()),
                script: "code/probe.py".into(),
                backend: "local".into(),
                timeout_seconds: 15.0,
                seed: Some(1),
                inputs: vec![],
                declared_outputs: None,
                outputs: None,
                metric_output: None,
                interpreter: Some("python3".into()),
                args: None,
                usage_unit: None,
            },
            rev,
            "bind-p13",
            false,
        )?;
        let orig_adm = store
            .load_snapshot()?
            .get_record("execution_admission", "adm-p13")
            .cloned()
            .ok_or("adm-p13")?;
        let run_opts = |req: &str| RunExperimentOptions {
            script: "code/probe.py".into(),
            backend: "local".into(),
            timeout_seconds: 15.0,
            seed: Some(1),
            admission_id: "adm-p13".into(),
            expected_revision: None,
            request_id: req.into(),
            stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
        };

        // Case 1: cycle_id mismatch on execution_admission.
        let mut bad_cycle = orig_adm.clone();
        bad_cycle["cycle_id"] = json!("cyc-other");
        let _ = store.mutate_serialized("test.p13_cyc", json!({}), "p13-c", |tx, _| {
            tx.put_record("execution_admission", "adm-p13", bad_cycle)?;
            Ok(json!({}))
        })?;
        let err_cyc = run_admitted_experiment(&ws, &run_opts("run-p13-cyc"))
            .await
            .err()
            .ok_or("P1-3: mismatched admission cycle_id must fail prelaunch")?;
        assert!(!err_cyc.to_string().is_empty());
        assert!(
            !sentinel.exists(),
            "P1-3: script must not run on cycle_id mismatch"
        );

        // Case 2: tampered binding_digest on execution_admission.
        let mut bad_dig = orig_adm.clone();
        bad_dig["binding_digest"] = json!("0".repeat(64));
        let _ = store.mutate_serialized("test.p13_dig", json!({}), "p13-d", |tx, _| {
            tx.put_record("execution_admission", "adm-p13", bad_dig)?;
            Ok(json!({}))
        })?;
        let err_dig = run_admitted_experiment(&ws, &run_opts("run-p13-dig"))
            .await
            .err()
            .ok_or("P1-3: mismatched admission binding_digest must fail prelaunch")?;
        assert!(!err_dig.to_string().is_empty());
        assert!(
            !sentinel.exists(),
            "P1-3: script must not run on binding_digest mismatch"
        );

        // Case 3: missing execution_admission record (valid execution_binding with no execution_admission).
        let orig_bind = store
            .load_snapshot()?
            .get_record("execution_binding", "adm-p13")
            .cloned()
            .ok_or("bind")?;
        let mut no_adm_bind = orig_bind.clone();
        if let Some(m) = no_adm_bind.as_object_mut() {
            m.remove("id");
            m.remove("binding_digest");
            m.insert("admission_id".into(), json!("adm-p13-missing"));
        }
        let no_adm_dig = compute_canonical_digest(&no_adm_bind)?;
        if let Some(m) = no_adm_bind.as_object_mut() {
            m.insert("id".into(), json!("adm-p13-missing"));
            m.insert("binding_digest".into(), json!(no_adm_dig));
        }
        let _ = store.mutate_serialized("test.p13_no_adm", json!({}), "p13-x", |tx, _| {
            tx.put_record("execution_binding", "adm-p13-missing", no_adm_bind)?;
            Ok(json!({}))
        })?;
        let err_del = run_admitted_experiment(
            &ws,
            &RunExperimentOptions {
                script: "code/probe.py".into(),
                backend: "local".into(),
                timeout_seconds: 15.0,
                seed: Some(1),
                admission_id: "adm-p13-missing".into(),
                expected_revision: None,
                request_id: "run-p13-del".into(),
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            },
        )
        .await
        .err()
        .ok_or("P1-3: missing execution_admission must fail prelaunch")?;
        assert!(
            err_del.to_string().contains("admission_missing"),
            "expected admission_missing, got: {err_del}"
        );
        assert!(
            !sentinel.exists(),
            "P1-3: script must not run without execution_admission"
        );
    }

    // --- (b) P1-5: Genuine zero-exit execution with NO metric -> mutating summary.ok=true refused ---
    {
        let td = tempdir()?;
        let ws = td.path().join("ws-p15-nometric");
        let _ = init_study_workspace(&ws, "r17-p15-nm", None)?;
        let store = ResearchStore::open(&ws, false)?;
        fs::create_dir_all(ws.join("experiment/code"))?;
        fs::write(
            ws.join("experiment/code/nometric.py"),
            "print('completed zero exit with no structured metric')\n",
        )?;
        let mut rev = store.load_snapshot()?.revision;
        rev = record_cycle(
            &ws,
            json!({"id": "cyc-nm", "hypothesis": "h"}),
            rev,
            "cyc-nm",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let _ = bind_experiment_run_request(
            &ws,
            &RunBindingRequest {
                admission_id: "adm-nm".into(),
                cycle_id: Some("cyc-nm".into()),
                script: "code/nometric.py".into(),
                backend: "local".into(),
                timeout_seconds: 15.0,
                seed: Some(1),
                inputs: vec![],
                declared_outputs: None,
                outputs: None,
                metric_output: None,
                interpreter: Some("python3".into()),
                args: None,
                usage_unit: None,
            },
            rev,
            "bind-nm",
            false,
        )?;
        let nm_sum = run_admitted_experiment(
            &ws,
            &RunExperimentOptions {
                script: "code/nometric.py".into(),
                backend: "local".into(),
                timeout_seconds: 15.0,
                seed: Some(1),
                admission_id: "adm-nm".into(),
                expected_revision: None,
                request_id: "run-nm".into(),
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            },
        )
        .await?;
        assert_eq!(nm_sum["status"], json!("completed"));
        assert_eq!(nm_sum["returncode"], json!(0));
        assert_eq!(nm_sum["ok"], json!(false));
        assert_eq!(
            evaluate_research_gate(&ws, "readiness")?["ready"],
            json!(false)
        );

        // Flip ONLY execution_observation.summary.ok = true (leaving terminal_receipt untouched!).
        let snap = store.load_snapshot()?;
        let exec_id = format!("launched-{}", nm_sum["run_id"].as_str().ok_or("run_id")?);
        let mut forged_obs = snap
            .get_record("execution_observation", "adm-nm")
            .cloned()
            .ok_or("obs")?;
        forged_obs["summary"]["ok"] = json!(true);
        let rev_after_obs =
            store.mutate_serialized("test.forge_obs_ok", json!({}), "f-obs", |tx, _| {
                tx.put_record("execution_observation", "adm-nm", forged_obs)?;
                Ok(json!({}))
            })?["revision"]
                .as_u64()
                .ok_or("rev")?;
        assert_eq!(
            evaluate_research_gate(&ws, "readiness")?["ready"],
            json!(false),
            "P1-5: flipping execution_observation.summary.ok=true must NOT pass readiness against pinned summary_sha256"
        );
        let rev_a = record_cycle_assessment(
            &ws,
            json!({
                "id": "asmt-forged-nm",
                "cycle_id": "cyc-nm",
                "disposition": "supported",
                "execution_ids": [exec_id]
            }),
            rev_after_obs,
            "a-forged-nm",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let ck_err = record_checkpoint(
            &ws,
            json!({
                "id": "ckpt-forged-nm",
                "cycle_id": "cyc-nm",
                "status": "valid",
                "assessment_id": "asmt-forged-nm"
            }),
            rev_a,
            "ck-forged-nm",
        )
        .err()
        .ok_or("P1-5: positive checkpoint citing summary-tampered execution must fail")?;
        assert!(
            ck_err
                .to_string()
                .contains("checkpoint_assessment_not_positive")
        );
    }

    // --- (c) P1-4 & P1-5: Positive control + binding deletion, forged imported origin, generation/log tamper ---
    {
        let td = tempdir()?;
        let ws = td.path().join("ws-p14");
        let _ = init_study_workspace(&ws, "r17-p14", None)?;
        let store = ResearchStore::open(&ws, false)?;
        fs::create_dir_all(ws.join("experiment/code"))?;
        fs::write(
            ws.join("experiment/code/good.py"),
            "import json\nprint(json.dumps({'metric': 2.5}))\n",
        )?;
        let mut rev = store.load_snapshot()?.revision;
        rev = record_cycle(
            &ws,
            json!({"id": "cyc-ok", "hypothesis": "h"}),
            rev,
            "cyc-ok",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let _ = bind_experiment_run_request(
            &ws,
            &RunBindingRequest {
                admission_id: "adm-ok".into(),
                cycle_id: Some("cyc-ok".into()),
                script: "code/good.py".into(),
                backend: "local".into(),
                timeout_seconds: 15.0,
                seed: Some(1),
                inputs: vec![],
                declared_outputs: None,
                outputs: None,
                metric_output: None,
                interpreter: Some("python3".into()),
                args: None,
                usage_unit: None,
            },
            rev,
            "bind-ok",
            false,
        )?;
        let ok_sum = run_admitted_experiment(
            &ws,
            &RunExperimentOptions {
                script: "code/good.py".into(),
                backend: "local".into(),
                timeout_seconds: 15.0,
                seed: Some(1),
                admission_id: "adm-ok".into(),
                expected_revision: None,
                request_id: "run-ok".into(),
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            },
        )
        .await?;
        assert_eq!(ok_sum["ok"], json!(true));
        let exec_id = format!("launched-{}", ok_sum["run_id"].as_str().ok_or("run_id")?);
        let snap_orig = store.load_snapshot()?;
        let orig_binding = snap_orig
            .get_record("execution_binding", "adm-ok")
            .cloned()
            .ok_or("b")?;
        let orig_exec = snap_orig
            .get_record("execution", &exec_id)
            .cloned()
            .ok_or("e")?;
        let orig_obs = snap_orig
            .get_record("execution_observation", "adm-ok")
            .cloned()
            .ok_or("o")?;

        // Positive baseline: gate readiness is true.
        assert_eq!(
            evaluate_research_gate(&ws, "readiness")?["ready"],
            json!(true)
        );

        // 1. Managed execution with NO execution_binding record in a fresh store -> ready MUST be false!
        {
            let ws_nobind = td.path().join("ws-p14-nobind");
            let _ = init_study_workspace(&ws_nobind, "r17-p14-nb", None)?;
            let nb_store = ResearchStore::open(&ws_nobind, false)?;
            let nb_rev = record_cycle(
                &ws_nobind,
                json!({"id": "cyc-ok", "hypothesis": "h"}),
                nb_store.load_snapshot()?.revision,
                "c-nb",
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
            let orig_adm = snap_orig
                .get_record("execution_admission", "adm-ok")
                .cloned()
                .ok_or("adm")?;
            let _ = nb_store.mutate("test.seed_no_bind", json!({}), nb_rev, "s-nb", |tx| {
                tx.put_record("execution_admission", "adm-ok", orig_adm)?;
                tx.put_record("execution", &exec_id, orig_exec.clone())?;
                tx.put_record("execution_observation", "adm-ok", orig_obs.clone())?;
                Ok(json!({}))
            })?;
            assert_eq!(
                evaluate_research_gate(&ws_nobind, "readiness")?["ready"],
                json!(false),
                "P1-4: missing execution_binding must fail closed in readiness"
            );
        }
        let _ = &orig_binding;

        // 2. Forge origin={"kind":"imported"} + remove terminal.binding_digest on managed execution -> ready MUST be false!
        let mut forged_imp = orig_exec.clone();
        forged_imp["origin"] = json!({"kind": "imported"});
        if let Some(t) = forged_imp["terminal"].as_object_mut() {
            t.remove("binding_digest");
        }
        let _ = store.mutate_serialized("test.forge_imp", json!({}), "f-imp", |tx, _| {
            tx.put_record("execution", &exec_id, forged_imp)?;
            Ok(json!({}))
        })?;
        assert_eq!(
            evaluate_research_gate(&ws, "readiness")?["ready"],
            json!(false),
            "P1-4: forged origin.kind=imported on managed execution must not bypass v2 receipt auth"
        );

        // 3. Remove log_artifact from managed execution -> ready MUST be false!
        let mut no_log = orig_exec.clone();
        if let Some(m) = no_log.as_object_mut() {
            m.remove("log_artifact");
        }
        let _ = store.mutate_serialized("test.no_log", json!({}), "no-log", |tx, _| {
            tx.put_record("execution", &exec_id, no_log)?;
            Ok(json!({}))
        })?;
        assert_eq!(
            evaluate_research_gate(&ws, "readiness")?["ready"],
            json!(false),
            "P1-5: missing log_artifact on managed v2 execution must fail readiness"
        );

        // 4. Restore execution, mutate obs.generation_id -> ready MUST be false!
        let mut bad_gen_obs = orig_obs.clone();
        bad_gen_obs["generation_id"] = json!("gen-forged-other");
        let _ = store.mutate_serialized("test.bad_gen", json!({}), "bad-gen", |tx, _| {
            tx.put_record("execution", &exec_id, orig_exec.clone())?;
            tx.put_record("execution_observation", "adm-ok", bad_gen_obs)?;
            Ok(json!({}))
        })?;
        assert_eq!(
            evaluate_research_gate(&ws, "readiness")?["ready"],
            json!(false),
            "P1-5: mismatched generation_id on execution_observation must fail readiness"
        );

        // 5. Restore observation -> ready returns to true, then delete CAS log bytes -> ready MUST be false!
        let _ = store.mutate_serialized("test.rest_obs", json!({}), "rest-o", |tx, _| {
            tx.put_record("execution_observation", "adm-ok", orig_obs.clone())?;
            Ok(json!({}))
        })?;
        assert_eq!(
            evaluate_research_gate(&ws, "readiness")?["ready"],
            json!(true)
        );
        let log_rel = orig_exec["log_artifact"]["path"]
            .as_str()
            .ok_or("log_artifact.path")?;
        let log_abs = ws.join(log_rel);
        fs::remove_file(&log_abs)?;
        assert_eq!(
            evaluate_research_gate(&ws, "readiness")?["ready"],
            json!(false),
            "P1-5: missing CAS log_artifact bytes must fail readiness"
        );
    }
    Ok(())
}

// =========================================================================
// 31. Round 17 P1-6: End-to-end exact revision enforcement across fulltext
//     capture -> reading admission -> reading inspection binding in cycle
//     assessment -> problem_v7 external_theorem auxiliary_claim validation.
// =========================================================================
#[tokio::test]
async fn round17_p1_6_exact_revision_end_to_end_chain() -> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws-p16-chain");
    let _ = init_study_workspace(&ws, "r17-p16", None)?;
    let pdf_text = td.path().join("paper-v1.txt");
    fs::write(&pdf_text, "Full text of arXiv 2601.12345v1 Theorem 1.\n")?;
    let origin = FulltextOrigin {
        saved_by: "researcher".into(),
        obtained_from: "https://arxiv.org/abs/2601.12345v1".into(),
        obtained_at: "2026-12-16T00:00:00Z".into(),
        statement: "Saved v1 preprint locally.".into(),
    };
    let store = ResearchStore::open(&ws, false)?;
    let mut rev = store.load_snapshot()?.revision;
    rev = import_fulltext_file(&ws, "arxiv:2601.12345v1", &pdf_text, &origin, "imp-v1", rev)?
        ["revision"]
        .as_u64()
        .ok_or("rev")?;
    let seven_notes = json!({
        "problem": { "text": "Theorem 1 bound question", "status": "present" },
        "claims": { "text": "Theorem 1 holds under H.", "status": "present" },
        "assumptions": { "text": "Finite graph.", "status": "present" },
        "methods": { "text": "Combinatorial induction.", "status": "present" },
        "evidence": { "text": "Bound B <= 2.", "status": "present" },
        "limitations": { "text": "Small n.", "status": "present" },
        "relevance": { "text": "Direct baseline comparison.", "status": "present" }
    });

    // Step 1: Reading admission refuses v2 against v1 capture!
    let rd_v2_err = record_reading(
        &ws,
        json!({
            "id": "rd-v2-bad",
            "version_id": "arxiv:2601.12345v2",
            "depth": "fulltext",
            "note": "Attempting v2 reading with only v1 capture.",
            "notes": seven_notes
        }),
        rev,
        "rd-v2-bad",
    )
    .err()
    .ok_or("P1-6: v2 reading must fail when only v1 fulltext capture exists")?;
    assert!(
        rd_v2_err.to_string().contains("fulltext_capture_missing"),
        "expected fulltext_capture_missing, got: {rd_v2_err}"
    );

    // Step 2: Reading admission accepts exact v1 (and validates reading inspections binding)!
    // First test reading inspection binding rejecting v2 link on a v1 reading.
    let inspect_v2_err = record_reading(
        &ws,
        json!({
            "id": "rd-v1-bad-insp",
            "version_id": "arxiv:2601.12345v1",
            "depth": "fulltext",
            "note": "Attempting v2 inspection link on v1 reading.",
            "notes": seven_notes,
            "inspections": [{
                "claim": "Theorem 1",
                "link": {"version_id": "arxiv:2601.12345v2"}
            }]
        }),
        rev,
        "rd-v1-bad-insp",
    )
    .err()
    .ok_or("P1-6: reading inspections must reject v2 version_id link on v1 reading")?;
    assert!(!inspect_v2_err.to_string().is_empty());

    // Exact v1 reading + exact v1 inspection link succeeds!
    rev = record_reading(
        &ws,
        json!({
            "id": "rd-v1",
            "version_id": "arxiv:2601.12345v1",
            "depth": "fulltext",
            "note": "Verified v1 Theorem 1.",
            "notes": seven_notes,
            "inspections": [{
                "claim": "Theorem 1",
                "link": {"version_id": "arxiv:2601.12345v1"}
            }]
        }),
        rev,
        "rd-v1",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Step 3: Cycle assessment structured reading evidence refuses v2 and accepts exact v1!
    rev = record_cycle(
        &ws,
        json!({"id": "c-p16", "hypothesis": "h"}),
        rev,
        "cyc-p16",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = record_cycle_assessment(
        &ws,
        json!({
            "id": "asmt-v2-bad",
            "cycle_id": "c-p16",
            "disposition": "supported",
            "result": {
                "statement": "Theorem 1 bound verified from v2.",
                "evidence": [{
                    "kind": "reading",
                    "reading_id": "rd-v1",
                    "version_id": "arxiv:2601.12345v2"
                }]
            }
        }),
        rev,
        "asmt-v2-bad",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let ck_v2_err = record_checkpoint(
        &ws,
        json!({
            "id": "ckpt-v2-bad",
            "cycle_id": "c-p16",
            "status": "valid",
            "assessment_id": "asmt-v2-bad"
        }),
        rev,
        "ck-v2-bad",
    )
    .err()
    .ok_or("P1-6: checkpoint citing v2 reading evidence against v1 reading must fail")?;
    assert!(
        ck_v2_err.to_string().contains("result_evidence_mismatch")
            || ck_v2_err
                .to_string()
                .contains("checkpoint_assessment_not_positive"),
        "unexpected v2 checkpoint error: {ck_v2_err}"
    );

    rev = record_cycle_assessment(
        &ws,
        json!({
            "id": "asmt-v1-ok",
            "cycle_id": "c-p16",
            "disposition": "supported",
            "result": {
                "statement": "Theorem 1 bound verified from v1.",
                "evidence": [{
                    "kind": "reading",
                    "reading_id": "rd-v1",
                    "version_id": "arxiv:2601.12345v1"
                }]
            }
        }),
        rev,
        "asmt-v1-ok",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let _ = record_checkpoint(
        &ws,
        json!({
            "id": "ckpt-v1-ok",
            "cycle_id": "c-p16",
            "status": "valid",
            "assessment_id": "asmt-v1-ok"
        }),
        rev,
        "ck-v1-ok",
    )?;

    // Step 4: problem_v7 external_theorem auxiliary_claim refuses v2 (even if a v2 reading record
    // was directly seeded) when only v1 fulltext_capture exists, and accepts exact v1!
    let pws = td.path().join("pws-p16");
    let mut prev =
        init_problem_with_openai_route(&pws, "For every integer n >= 1, property Q_p16(n) holds.")?;
    prev = import_fulltext_file(
        &pws,
        "arxiv:2601.12345v1",
        &pdf_text,
        &origin,
        "p-imp-v1",
        prev,
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let _ = record_reading(
        &pws,
        json!({
            "id": "rd-v1",
            "version_id": "arxiv:2601.12345v1",
            "depth": "fulltext",
            "note": "Exact v1 reading.",
            "notes": seven_notes
        }),
        prev,
        "p-rd-v1",
    )?;
    let pstore = ResearchStore::open(&pws, false)?;
    let _ = pstore.mutate_serialized("test.seed_v2_rd", json!({}), "s-rdv2", |tx, _| {
        tx.put_record(
            "reading",
            "rd-v2-seeded",
            json!({
                "id": "rd-v2-seeded",
                "version_id": "arxiv:2601.12345v2",
                "depth": "fulltext",
                "note": "Unbacked v2 reading."
            }),
        )?;
        Ok(json!({}))
    })?;
    let psnap = pstore.load_snapshot()?;
    let partifacts = pstore.build_artifact_store();
    let mk_ext_claim = |rid: &str, vid: &str| {
        json!([{
            "id": "aux-ext-1",
            "statement": "External Theorem 1 gives bound B <= 2.",
            "strength_class": "external_theorem",
            "support_ref": {
                "kind": "reading",
                "reading_id": rid,
                "version_id": vid,
                "locator": "Theorem 1"
            },
            "verification_standing": "external_fulltext",
            "falsification_audit": null
        }])
    };
    let ext_v2_err = validate_auxiliary_claims_in_verifier_dir(
        &mk_ext_claim("rd-v2-seeded", "arxiv:2601.12345v2"),
        &psnap,
        &partifacts,
        None,
    )
    .err()
    .ok_or("P1-6: problem_v7 external_theorem v2 must fail when only v1 capture exists")?;
    assert!(
        ext_v2_err
            .to_string()
            .contains("lacks a verified fulltext capture"),
        "expected fulltext capture refusal for v2 external_theorem, got: {ext_v2_err}"
    );
    validate_auxiliary_claims_in_verifier_dir(
        &mk_ext_claim("rd-v1", "arxiv:2601.12345v1"),
        &psnap,
        &partifacts,
        None,
    )?;
    Ok(())
}

// =========================================================================
// 32. Round 17 P1-8: Colab completed-job inventory verification handles
//     string-form outputs, explicit metric_output, mandatory stdout/stderr,
//     exact canonical work/ paths, and disjoint sealed vs missing sets.
// =========================================================================
#[tokio::test]
async fn round17_p1_8_colab_complete_inventory_and_disjointness() -> TestResult {
    let td = tempdir()?;
    let sync_root = td.path().join("sync");
    let job_id = "job-r17-inv";
    let job_dir = sync_root.join("jobs").join(job_id);
    fs::create_dir_all(&job_dir)?;
    let script_bytes = br#"import json, pathlib
pathlib.Path("results").mkdir(parents=True, exist_ok=True)
pathlib.Path("results/a.json").write_text(json.dumps({"a": 1}))
pathlib.Path("results/m.json").write_text(json.dumps({"metric": 3.5}))
print("done")
"#;
    fs::write(job_dir.join("run.py"), script_bytes)?;
    let cfg = json!({
        "admission_id": "adm-r17-inv",
        "interpreter": "python3",
        "script": "run.py",
        "timeout_seconds": 15.0,
        "seed": 1,
        "files": [{"path": "run.py", "sha256": compute_sha256_hex(script_bytes)}],
        "outputs": ["results/a.json"],
        "metric_output": "results/m.json"
    });
    let cfg_sha = compute_canonical_digest(&cfg)?;
    let job_doc = json!({
        "schema_version": 2,
        "job_id": job_id,
        "admission_id": "adm-r17-inv",
        "config_sha256": cfg_sha,
        "config": cfg
    });
    let job_sha = compute_canonical_digest(&job_doc)?;
    let nonce = "nonce-r17-inv-001";
    let worker = json!({
        "worker_nonce": nonce,
        "runtime": {"kind": "exactory-rust", "version": env!("CARGO_PKG_VERSION")},
        "job_sha256": job_sha
    });
    fs::create_dir_all(job_dir.join("claims"))?;
    fs::write(job_dir.join("job.json"), encode_canonical_json(&job_doc)?)?;
    fs::write(job_dir.join("READY"), format!("{job_sha}\n"))?;
    fs::write(
        job_dir.join("claims").join(format!("{nonce}.json")),
        encode_canonical_json(&worker)?,
    )?;
    fs::write(job_dir.join("PROCESSED"), encode_canonical_json(&worker)?)?;
    fs::write(
        job_dir.join(format!("GO-{nonce}")),
        encode_canonical_json(&json!({
            "admission_id": "adm-r17-inv",
            "job_sha256": job_sha,
            "worker": worker
        }))?,
    )?;

    // Positive execution + clean rescan.
    let run1 = serve_colab_once(&sync_root, DEFAULT_STREAM_LIMIT_BYTES).await?;
    assert!(
        run1.skipped_errors.is_empty(),
        "run1 errors: {:?}",
        run1.skipped_errors
    );
    assert_eq!(run1.executed.as_deref(), Some(job_id));
    let rescan_ok = serve_colab_once(&sync_root, DEFAULT_STREAM_LIMIT_BYTES).await?;
    assert!(rescan_ok.executed.is_none());
    assert!(
        rescan_ok.skipped_errors.is_empty(),
        "clean rescan of string-form outputs + metric_output must pass: {:?}",
        rescan_ok.skipped_errors
    );

    let res_dir = sync_root.join("results").join(job_id);
    let orig_man_bytes = fs::read(res_dir.join("manifest.json"))?;
    let orig_done_bytes = fs::read(res_dir.join("DONE"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(
            res_dir.join("manifest.json"),
            fs::Permissions::from_mode(0o600),
        )?;
        fs::set_permissions(res_dir.join("DONE"), fs::Permissions::from_mode(0o600))?;
    }

    type ManMut = fn(&mut Value);
    let mutations: &[(&str, ManMut)] = &[
        ("drop_stdout", |m| {
            if let Some(arr) = m["files"].as_array_mut() {
                arr.retain(|e| e["path"] != json!("stdout"));
            }
            if let Some(arr) = m["terminal"]["output_seal"]["files"].as_array_mut() {
                arr.retain(|e| e["path"] != json!("stdout"));
            }
        }),
        ("drop_stderr", |m| {
            if let Some(arr) = m["files"].as_array_mut() {
                arr.retain(|e| e["path"] != json!("stderr"));
            }
            if let Some(arr) = m["terminal"]["output_seal"]["files"].as_array_mut() {
                arr.retain(|e| e["path"] != json!("stderr"));
            }
        }),
        ("drop_string_output_a", |m| {
            if let Some(arr) = m["files"].as_array_mut() {
                arr.retain(|e| e["path"] != json!("work/results/a.json"));
            }
            if let Some(arr) = m["terminal"]["output_seal"]["files"].as_array_mut() {
                arr.retain(|e| e["path"] != json!("work/results/a.json"));
            }
        }),
        ("drop_metric_output_m", |m| {
            if let Some(arr) = m["files"].as_array_mut() {
                arr.retain(|e| e["path"] != json!("work/results/m.json"));
            }
            if let Some(arr) = m["terminal"]["output_seal"]["files"].as_array_mut() {
                arr.retain(|e| e["path"] != json!("work/results/m.json"));
            }
        }),
        ("unprefixed_output_path", |m| {
            if let Some(arr) = m["files"].as_array_mut() {
                for e in arr.iter_mut() {
                    if e["path"] == json!("work/results/a.json") {
                        e["path"] = json!("results/a.json");
                    }
                }
            }
            if let Some(arr) = m["terminal"]["output_seal"]["files"].as_array_mut() {
                for e in arr.iter_mut() {
                    if e["path"] == json!("work/results/a.json") {
                        e["path"] = json!("results/a.json");
                    }
                }
            }
        }),
        ("contradictory_sealed_and_missing", |m| {
            m["missing_outputs"] = json!(["work/results/a.json"]);
            m["terminal"]["missing_outputs"] = json!(["work/results/a.json"]);
            m["terminal"]["status"] = json!("failed");
        }),
    ];
    for (label, mutate_fn) in mutations {
        let mut man: Value = serde_json::from_slice(&orig_man_bytes)?;
        mutate_fn(&mut man);
        let bytes = encode_canonical_json(&man)?.into_bytes();
        fs::write(res_dir.join("manifest.json"), &bytes)?;
        fs::write(
            res_dir.join("DONE"),
            format!("{}\n", compute_sha256_hex(&bytes)),
        )?;
        let scan = serve_colab_once(&sync_root, DEFAULT_STREAM_LIMIT_BYTES).await?;
        assert!(
            scan.skipped_errors.iter().any(|e| {
                let s = e.to_string();
                s.contains(job_id) && s.contains("operator_recovery_required")
            }),
            "P1-8 {label}: tampered Colab inventory must require operator recovery: {:?}",
            scan.skipped_errors
        );
    }

    fs::write(res_dir.join("manifest.json"), &orig_man_bytes)?;
    fs::write(res_dir.join("DONE"), &orig_done_bytes)?;
    Ok(())
}

// =========================================================================
// Round 35 P1-1 (Controls #2 & #3):
//   Adverse route review admission MUST enforce chronological precedence
//   against the EXACT set returned by `collect_active_reduction_acceptances_for_route`
//   BEFORE mutating the journal:
//   - Control #2: older settled reduction establishing `route-000001` +
//     intervening adverse route review T2 + newer pending unsettled Lean
//     reduction T3 -> submitting T2 MUST fail with `review_adverse_predates_acceptance`
//     with zero journal mutation.
//   - Control #3: pending unsettled Lean reduction T2 on unestablished
//     (proposed) `route-000002` + earlier adverse route review T1 ->
//     submitting T1 MUST fail with `review_adverse_predates_acceptance`
//     with zero journal mutation.
// =========================================================================
#[tokio::test]
async fn round36_p1_1_adverse_route_admission_protects_pending_reductions() -> TestResult {
    const PROP_P: &str = "∀ n : Nat, n + 0 = n";
    const PROP_Q: &str = "∀ k : Nat, k + 0 = k";
    const PROP_R: &str = "∀ m : Nat, m + 0 = m";

    let td = tempdir()?;
    let verifier_td = tempdir()?;
    let verifier_dir = verifier_td.path().join("verifier");
    let ws = td.path().join("ws-r36-p11");
    let attack_root = td.path().join("attack-r36-p11");
    seed_study_blobs(&attack_root)?;
    let mut ws_rev = init_problem_with_openai_route(
        &ws,
        "For every natural number n, the additive right identity n + 0 = n holds unconditionally across pending reductions.",
    )?;
    let store = ResearchStore::open(&ws, false)?;
    let arts = store.build_artifact_store();

    let run = |cmd: &'static str,
               target: Option<&str>,
               spec: Value,
               r: Option<u64>,
               req: Option<&str>| {
        execute_search_command_in_verifier_dir(
            &attack_root,
            &SearchCommandRequest {
                command: cmd,
                target,
                spec,
                workspace_root: Some(&ws),
                expected_revision: r,
                request_id: req,
                is_check: false,
            },
            Some(&verifier_dir),
        )
    };
    let contract = build_contract("n-root", PROP_P, "lean-kernel");
    let claim_p = contract["original_claim"].clone();
    let claim_q = json!({
        "statement": PROP_Q,
        "quantifiers": ["forall k >= 0"],
        "assumption_ids": [],
        "proof_policy": "lean-kernel",
        "scope": {"kind": "named", "name": "q-r36"}
    });
    let claim_r = json!({
        "statement": PROP_R,
        "quantifiers": ["forall m >= 0"],
        "assumption_ids": [],
        "proof_policy": "lean-kernel",
        "scope": {"kind": "named", "name": "r-r36"}
    });
    let init_res = run("init", None, contract, Some(0), Some("init"))?;
    let mut rev = init_res["revision"].as_u64().ok_or("rev")?;
    let cdig = init_res["result"]["contract_digest"]
        .as_str()
        .ok_or("cdig")?
        .to_string();
    rev = run(
        "focus",
        None,
        json!({"session_id": "antigravity:r36-p11", "focus_request_id": "f-r36-p11"}),
        Some(rev),
        Some("foc"),
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    let p_r = run(
        "propose",
        None,
        build_proposal("formal", "n-root", claim_p.clone()),
        Some(rev),
        Some("pr-root"),
    )?;
    rev = p_r["revision"].as_u64().ok_or("rev")?;
    let pid_r = p_r["result"]["proposal_id"]
        .as_str()
        .ok_or("pid_r")?
        .to_string();

    let mut prop_q = build_proposal("formal", "n-prem-q", claim_q.clone());
    if let Some(m) = prop_q.as_object_mut() {
        m.insert(
            "route".into(),
            json!({
                "conclusion": "obligation-000001",
                "premises": ["obligation-000002"],
                "classification": "analytical"
            }),
        );
    }
    let p_q = run("propose", None, prop_q, Some(rev), Some("pr-q"))?;
    rev = p_q["revision"].as_u64().ok_or("rev")?;
    let ob_q = p_q["result"]["obligation_id"]
        .as_str()
        .ok_or("ob_q")?
        .to_string();
    let route_1 = p_q["result"]["route_id"]
        .as_str()
        .ok_or("route_1")?
        .to_string();

    let mut prop_m = build_proposal("formal", "n-prem-r", claim_r.clone());
    if let Some(m) = prop_m.as_object_mut() {
        m.insert(
            "route".into(),
            json!({
                "conclusion": "obligation-000001",
                "premises": ["obligation-000003"],
                "classification": "analytical"
            }),
        );
    }
    let p_m = run("propose", None, prop_m, Some(rev), Some("pr-m"))?;
    rev = p_m["revision"].as_u64().ok_or("rev")?;
    let ob_r = p_m["result"]["obligation_id"]
        .as_str()
        .ok_or("ob_r")?
        .to_string();
    let route_2 = p_m["result"]["route_id"]
        .as_str()
        .ok_or("route_2")?
        .to_string();

    let _ = record_attested_review(
        &attack_root,
        &ws,
        &verifier_dir,
        &mut ws_rev,
        &mut rev,
        &AttestedReviewSpec {
            asg_id: "asg-pr-root",
            run_id: "run-pr-root",
            review_role: "proposal",
            target_id: &pid_r,
            contract_digest: &cdig,
        },
    )?;
    let adm_r = run("admit", Some(&pid_r), json!({}), Some(rev), Some("adm-r"))?;
    rev = adm_r["revision"].as_u64().ok_or("rev")?;
    let nid_r = adm_r["result"]["node_id"]
        .as_str()
        .ok_or("nid_r")?
        .to_string();
    rev = run(
        "begin",
        Some(&nid_r),
        json!({"move": 1, "author_id": "author-1"}),
        Some(rev),
        Some("beg-r"),
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    let write_and_verify = |slug: &'static str,
                            step_name: &'static str,
                            main_lean: &'static str,
                            decl: &'static str,
                            ft: Value| {
        let step_dir = attack_root.join(slug).join("deterministic").join(step_name);
        let attack_root_ref = &attack_root;
        let verifier_dir_ref = &verifier_dir;
        async move {
            fs::create_dir_all(&step_dir)?;
            fs::write(
                step_dir.join("lakefile.toml"),
                "name = \"step_check\"\ndefaultTargets = [\"Main\"]\n\n[[lean_lib]]\nname = \"Main\"\n",
            )?;
            fs::write(step_dir.join("Main.lean"), main_lean)?;
            fs::write(
                step_dir.join("axioms-check.lean"),
                format!("import Main\n#print axioms {decl}\n"),
            )?;
            fs::write(
                step_dir.join(LEAN_FORMAL_TARGET_FILE_NAME),
                serde_json::to_vec(&ft)?,
            )?;
            let ver = verify_attack_step_in_verifier_dir(
                attack_root_ref,
                slug,
                step_name,
                StepVerifyKind::Lean,
                Some(verifier_dir_ref),
            )
            .await?;
            assert_eq!(ver["status"], json!("pass"));
            let sha = compute_sha256_hex(&fs::read(step_dir.join("result.json"))?);
            Ok::<String, Box<dyn Error>>(sha)
        }
    };

    let record_route_adverse = |ws_rev: &mut u64,
                                asg_id: &str,
                                run_id: &str,
                                reviewer_id: &str,
                                rid: &str|
     -> Result<(), Box<dyn Error>> {
        let rpkt = run("review-packet", Some(rid), json!({}), None, None)?;
        let rsha = rpkt["packet_sha256"].as_str().ok_or("rsha")?;
        let out_ref = arts.put_bytes(
            encode_canonical_json(&json!({
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": rid,
                "packet_sha256": rsha,
                "reviewer_id": reviewer_id,
                "decision": "reject",
                "classification": "analytical",
                "blocking_objections": [format!("adverse route review on {rid}")],
                "findings": {"openness": {"outcome": "supported_open"}}
            }))?
            .as_bytes(),
            "application/json",
        )?;
        *ws_rev = create_review_assignment(
            &ws,
            json!({
                "id": asg_id,
                "dossier_id": rid,
                "role": "native_math",
                "route_id": "route-openai",
                "reviewer_id": reviewer_id,
                "author_id": "author-1",
                "context": {
                    "objective_id": "objective-000001",
                    "contract_digest": cdig,
                    "target_id": rid,
                    "packet_sha256": rsha,
                    "native_packet": rpkt["packet"]
                }
            }),
            *ws_rev,
            &format!("ca-{asg_id}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        *ws_rev = record_review_run(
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
            *ws_rev,
            &format!("rr-{asg_id}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        Ok(())
    };

    // ---- Control #2: Older settled reduction (T1, establishes `route_1`) + intervening adverse
    //      route review (T2 > T1) + newer pending unsettled Lean reduction (T3 > T2) ----
    let ft_red_settled = json!({
        "outcome": "reduction",
        "module": "Main",
        "declaration": "red_settled",
        "proposition": PROP_P,
        "premise_propositions": [PROP_Q],
        "premise_targets": [{
            "obligation_id": ob_q,
            "claim_statement": PROP_Q,
            "assumption_ids": [],
            "proposition": PROP_Q
        }],
        "claim_statement": PROP_P,
        "assumption_ids": []
    });
    let sha_red_settled = write_and_verify(
        "n-root",
        "step-red-settled",
        "theorem red_settled : (∀ k : Nat, k + 0 = k) → (∀ n : Nat, n + 0 = n) := fun h n => h n\n",
        "red_settled",
        ft_red_settled.clone(),
    )
    .await?;
    let ck_s = run(
        "checkpoint",
        Some(&nid_r),
        json!({
            "kind": "reduction",
            "standard": "lean-kernel",
            "obligation_id": "obligation-000001",
            "route_id": route_1,
            "claim": claim_p,
            "formal_target": ft_red_settled,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [sha_red_settled]
        }),
        Some(rev),
        Some("ck-s"),
    )?;
    rev = ck_s["revision"].as_u64().ok_or("rev")?;
    let ck_s_id = ck_s["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cks")?
        .to_string();
    let _ = record_attested_review(
        &attack_root,
        &ws,
        &verifier_dir,
        &mut ws_rev,
        &mut rev,
        &AttestedReviewSpec {
            asg_id: "asg-red-s-t1",
            run_id: "run-red-s-t1",
            review_role: "result",
            target_id: &ck_s_id,
            contract_digest: &cdig,
        },
    )?;
    let acc_s = run(
        "accept",
        Some(&ck_s_id),
        json!({"outcome": "reduction", "classification": "analytical", "standard": "lean-kernel", "dependency_ids": []}),
        Some(rev),
        Some("acc-s"),
    )?;
    rev = acc_s["revision"].as_u64().ok_or("rev")?;

    // T2: Intervening adverse route review on `route_1` (NOT yet submitted to journal).
    record_route_adverse(
        &mut ws_rev,
        "asg-rt1-t2-adv",
        "run-rt1-t2-adv",
        "rev-rt1-t2-adv",
        &route_1,
    )?;

    // T3 (> T2): Newer pending unsettled Lean reduction on `route_1` (`proposition != claim_statement`
    // and review without `formal_correspondence` approval -> accepted, coexists without replacing
    // `route_1.establishment`).
    let ft_red_pend = json!({
        "outcome": "reduction",
        "module": "Main",
        "declaration": "red_pend",
        "proposition": "∀ x : Nat, x ≥ 0 → x + 0 = x",
        "premise_propositions": [PROP_Q],
        "premise_targets": [{
            "obligation_id": ob_q,
            "claim_statement": PROP_Q,
            "assumption_ids": [],
            "proposition": PROP_Q
        }],
        "claim_statement": PROP_P,
        "assumption_ids": []
    });
    let sha_red_pend = write_and_verify(
        "n-root",
        "step-red-pend",
        "theorem red_pend : (∀ k : Nat, k + 0 = k) → (∀ x : Nat, x ≥ 0 → x + 0 = x) := fun h x _ => h x\n",
        "red_pend",
        ft_red_pend.clone(),
    )
    .await?;
    let ck_p = run(
        "checkpoint",
        Some(&nid_r),
        json!({
            "kind": "reduction",
            "standard": "lean-kernel",
            "obligation_id": "obligation-000001",
            "route_id": route_1,
            "claim": claim_p,
            "formal_target": ft_red_pend,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [sha_red_pend]
        }),
        Some(rev),
        Some("ck-p"),
    )?;
    rev = ck_p["revision"].as_u64().ok_or("rev")?;
    let ck_p_id = ck_p["result"]["checkpoint_id"]
        .as_str()
        .ok_or("ckp")?
        .to_string();
    let _ = record_attested_review_with_correspondence(
        &attack_root,
        &ws,
        &verifier_dir,
        &mut ws_rev,
        &mut rev,
        &AttestedReviewSpec {
            asg_id: "asg-red-p-t3",
            run_id: "run-red-p-t3",
            review_role: "result",
            target_id: &ck_p_id,
            contract_digest: &cdig,
        },
        false,
    )?;
    let acc_p = run(
        "accept",
        Some(&ck_p_id),
        json!({"outcome": "reduction", "classification": "analytical", "standard": "lean-kernel", "dependency_ids": []}),
        Some(rev),
        Some("acc-p"),
    )?;
    rev = acc_p["revision"].as_u64().ok_or("rev")?;

    // Attempt to admit intervening adverse route review T2 on `route_1`: MUST fail BEFORE
    // mutating the journal (`review_adverse_predates_acceptance`)!
    let rev_before_c2 = rev;
    let c2_err = run(
        "review",
        None,
        json!({
            "target_id": route_1,
            "kind": "result",
            "decision": "reject",
            "classification": "analytical",
            "reviewer": {"id": "rev-rt1-t2-adv", "attestation_id": "review-assignment:asg-rt1-t2-adv"},
            "blocking_objections": [format!("adverse route review on {route_1}")],
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(rev),
        Some("rv-rt1-t2-intervening"),
    )
    .err()
    .ok_or("intervening adverse review older than pending reduction must fail admission")?;
    assert!(
        c2_err
            .to_string()
            .contains("review_adverse_predates_acceptance"),
        "Control #2: expected review_adverse_predates_acceptance, got: {c2_err}"
    );
    let status_after_c2 = run("status", None, json!({}), None, None)?;
    assert_eq!(
        status_after_c2["revision"].as_u64(),
        Some(rev_before_c2),
        "Control #2: refused intervening adverse review must leave journal revision untouched"
    );

    // ---- Control #3: Unestablished (proposed) `route_2` + earlier adverse route review T1 +
    //      newer pending unsettled Lean reduction T2 (> T1) -> submitting T1 MUST fail BEFORE
    //      mutating the journal! ----
    record_route_adverse(
        &mut ws_rev,
        "asg-rt2-t1-adv",
        "run-rt2-t1-adv",
        "rev-rt2-t1-adv",
        &route_2,
    )?;
    let ft_red2_pend = json!({
        "outcome": "reduction",
        "module": "Main",
        "declaration": "red2_pend",
        "proposition": "∀ z : Nat, z ≥ 0 → z + 0 = z",
        "premise_propositions": [PROP_R],
        "premise_targets": [{
            "obligation_id": ob_r,
            "claim_statement": PROP_R,
            "assumption_ids": [],
            "proposition": PROP_R
        }],
        "claim_statement": PROP_P,
        "assumption_ids": []
    });
    let sha_red2_pend = write_and_verify(
        "n-root",
        "step-red2-pend",
        "theorem red2_pend : (∀ m : Nat, m + 0 = m) → (∀ z : Nat, z ≥ 0 → z + 0 = z) := fun h z _ => h z\n",
        "red2_pend",
        ft_red2_pend.clone(),
    )
    .await?;
    let ck_p2 = run(
        "checkpoint",
        Some(&nid_r),
        json!({
            "kind": "reduction",
            "standard": "lean-kernel",
            "obligation_id": "obligation-000001",
            "route_id": route_2,
            "claim": claim_p,
            "formal_target": ft_red2_pend,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [sha_red2_pend]
        }),
        Some(rev),
        Some("ck-p2"),
    )?;
    rev = ck_p2["revision"].as_u64().ok_or("rev")?;
    let ck_p2_id = ck_p2["result"]["checkpoint_id"]
        .as_str()
        .ok_or("ckp2")?
        .to_string();
    let _ = record_attested_review_with_correspondence(
        &attack_root,
        &ws,
        &verifier_dir,
        &mut ws_rev,
        &mut rev,
        &AttestedReviewSpec {
            asg_id: "asg-red2-p-t2",
            run_id: "run-red2-p-t2",
            review_role: "result",
            target_id: &ck_p2_id,
            contract_digest: &cdig,
        },
        false,
    )?;
    let acc_p2 = run(
        "accept",
        Some(&ck_p2_id),
        json!({"outcome": "reduction", "classification": "analytical", "standard": "lean-kernel", "dependency_ids": []}),
        Some(rev),
        Some("acc-p2"),
    )?;
    rev = acc_p2["revision"].as_u64().ok_or("rev")?;

    let rev_before_c3 = rev;
    let c3_err = run(
        "review",
        None,
        json!({
            "target_id": route_2,
            "kind": "result",
            "decision": "reject",
            "classification": "analytical",
            "reviewer": {"id": "rev-rt2-t1-adv", "attestation_id": "review-assignment:asg-rt2-t1-adv"},
            "blocking_objections": [format!("adverse route review on {route_2}")],
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(rev),
        Some("rv-rt2-t1-before-pending"),
    )
    .err()
    .ok_or("adverse review predating pending reduction on unestablished route must fail admission")?;
    assert!(
        c3_err
            .to_string()
            .contains("review_adverse_predates_acceptance"),
        "Control #3: expected review_adverse_predates_acceptance, got: {c3_err}"
    );
    let status_after_c3 = run("status", None, json!({}), None, None)?;
    assert_eq!(
        status_after_c3["revision"].as_u64(),
        Some(rev_before_c3),
        "Control #3: refused adverse review on unestablished route must leave journal revision untouched"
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
