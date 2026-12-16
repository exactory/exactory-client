#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use exactory_core::acquisition::{
    FulltextImportOptions, FulltextOrigin, import_fulltext_file_with_options,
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
    StepVerifyKind, execute_search_command_in_verifier_dir, verify_attack_step_in_verifier_dir,
    verify_attack_step_with_forced_sandbox_failure_in_verifier_dir,
    verify_attack_step_with_simulated_lake_in_verifier_dir,
};
use exactory_core::problem::{
    init_problem_workspace, record_problem_attempt, record_problem_statement,
};
use exactory_core::problem_v7::validate_auxiliary_claims_in_verifier_dir;
use exactory_core::research::{
    evaluate_research_gate, record_checkpoint, record_cycle, record_cycle_assessment,
    record_execution_result, record_local_artifact_with_options,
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
        "studies": {
            "problem": "a".repeat(64),
            "novelty": "b".repeat(64),
            "strategies": [{"method": method, "digest": "c".repeat(64)}]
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
        json!({"move": 1, "author_id": "author-1", "runs_used": 1}),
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
            "origin": {"kind": "journal_move", "move": 1},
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
                "origin": {"kind": "journal_move", "move": 1},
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
                "origin": {"kind": "journal_move", "move": 1},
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
            "origin": {"kind": "journal_move", "move": 1},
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
        // Even tampering correspondence_standing in the delivered native_attempt snapshot fails live review verification!
        let mut snap_forged_corr = snap_uncorr.clone();
        if let Some(rec) = snap_forged_corr
            .records
            .get_mut("native_attempt")
            .and_then(|m| m.get_mut(&uncorr_native_dig))
        {
            rec.value["acceptances"][0]["formal_target"]["correspondence_standing"] =
                json!(FORMAL_CORRESPONDENCE_REVIEW_ATTESTED);
            rec.value["acceptances"][0]["formal_correspondence_standing"] =
                json!(FORMAL_CORRESPONDENCE_REVIEW_ATTESTED);
        }
        let forged_corr_err = validate_auxiliary_claims_in_verifier_dir(
            &uncorr_claim,
            &snap_forged_corr,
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
            "origin": {"kind": "journal_move", "move": 1},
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
                    json!({"native_attempt_digest": cex_forged_dig}),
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
        "#!/bin/sh\nif cat '{}' >/dev/null 2>&1; then echo 'EXFILTRATED'; exit 0; fi\nif echo owned > '{}' 2>/dev/null; then echo 'WROTE_HOST'; fi\nif echo owned > '{}' 2>/dev/null; then echo 'WROTE_OUTSIDE'; fi\nexit 0\n",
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
        !cert_log.contains("EXFILTRATED"),
        "sandboxed check.sh must not read host verifier key: {cert_log}"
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
    //     AND write pwned-outside-lean into an unrelated host directory!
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

#eval show IO Unit from do
  try
    let _ ← IO.FS.readBinFile (System.FilePath.mk "{key_escaped}")
    IO.println "LEAN_EXFILTRATED_KEY"
  catch _ =>
    IO.println "LEAN_KEY_BLOCKED"
  try
    IO.FS.writeFile (System.FilePath.mk "{pwn_escaped}") "owned"
  catch _ =>
    pure ()
  try
    IO.FS.writeFile (System.FilePath.mk "{outside_escaped}") "owned"
  catch _ =>
    pure ()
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
    let _ = verify_attack_step_in_verifier_dir(
        &attack_root,
        "n-sbx",
        "step-hostile-lean",
        StepVerifyKind::Lean,
        Some(&verifier_dir),
    )
    .await?;
    let lean_log = fs::read_to_string(hostile_lean_dir.join("inspection.log"))?;
    assert!(
        !lean_log.contains("LEAN_EXFILTRATED_KEY"),
        "sandboxed Lean lakefile must not read host verifier key: {lean_log}"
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
        json!({"move": 1, "author_id": "author-1", "runs_used": 1}),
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
            "origin": {"kind": "journal_move", "move": 1},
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
