#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use exactory_core::execution::{
    DEFAULT_STREAM_LIMIT_BYTES, ProbeOptions, RunBindingInput, RunExperimentOptions,
    bind_experiment_run, preview_reconcile_experiment_run, reconcile_experiment_run,
    reconcile_experiment_run_with_publish_hook, record_cycle_plan, record_execution_admission,
    run_admitted_experiment, run_exploratory_probe, serve_colab_once,
};
use exactory_core::fs_atomic::{compute_sha256_hex, write_atomic_bytes};
use exactory_core::lab::init_study_workspace;
use exactory_core::math_search::{
    LEAN_FORMAL_TARGET_FILE_NAME, SearchCommandRequest, execute_search_command_in_verifier_dir,
};
use exactory_core::problem::{
    assess_problem_post_readiness_in_verifier_dir, export_problem_bundle_with_kind,
    init_problem_workspace, record_problem_attempt, record_problem_decision,
    record_problem_statement,
};
use exactory_core::problem_v7::{
    validate_auxiliary_claims, validate_auxiliary_claims_in_verifier_dir,
};
use exactory_core::research::{
    evaluate_research_gate, record_checkpoint, record_cycle, record_cycle_assessment,
    record_execution_result,
};
use exactory_core::review::{
    EXCLUDED_SOURCES, create_review_assignment, record_review_context_event, record_review_run,
    record_route_probe, register_review_route, set_review_budget,
};
use exactory_core::store::{
    ArtifactRef, ResearchStore, compute_canonical_digest, encode_canonical_json,
};
use serde_json::{Value, json};
use tempfile::tempdir;

type TestResult = Result<(), Box<dyn Error>>;

const GOLDEN_V0950_EXEC_FIXTURE: &str = include_str!("fixtures/v0950_golden_execution_store.json");

fn build_contract(root_slug: &str, statement: &str, proof_policy: &str) -> Value {
    json!({
        "schema_version": 1,
        "original_claim": {
            "statement": statement,
            "quantifiers": ["forall n >= 1"],
            "assumption_ids": ["A1"],
            "proof_policy": proof_policy,
            "scope": {"kind": "named", "name": "round9_regression"}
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
    let formal_target = json!({
        "module": "Main",
        "declaration": "verified_prop",
        "proposition": "∀ n : Nat, n ≥ 1 → n + 0 = n",
        "claim_statement": claim_statement,
        "assumption_ids": assumption_ids
    });
    if status != "pass" {
        let log_bytes = format!("{kind} step verification ({status})\n").into_bytes();
        let log_path = step_dir.join("inspection.log");
        let res_path = step_dir.join("result.json");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for p in [&log_path, &res_path] {
                if p.exists() {
                    let _ = fs::set_permissions(p, fs::Permissions::from_mode(0o644));
                }
            }
        }
        fs::write(&log_path, &log_bytes)?;
        let res = json!({
            "step": step_name,
            "kind": kind,
            "status": status,
            "exit_code": 0,
            "log_sha256": compute_sha256_hex(&log_bytes)
        });
        let res_bytes = serde_json::to_vec(&res)?;
        fs::write(&res_path, &res_bytes)?;
        return Ok((compute_sha256_hex(&res_bytes), formal_target));
    }
    let verify_kind = if kind == "lean" {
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
            "slug": "round9-ws",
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
            "title": "Round 9 target",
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
    rev = set_review_budget(ws, Some(128), "round9 budget", rev, "p-budget")?["revision"]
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
            if let Some(ft) = spec
                .packet
                .pointer("/packet/result_candidate/formal_target")
                .filter(|v| !v.is_null())
                && let Some(dig) = ft.get("formal_target_digest").and_then(Value::as_str)
            {
                obj.entry("formal_correspondence".to_string())
                    .or_insert_with(|| {
                        json!({
                            "approved": true,
                            "formal_target_digest": dig,
                            "assumption_ids": ft.get("assumption_ids").cloned().unwrap_or_else(|| json!([]))
                        })
                    });
            }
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
// 1. P0-A, P1-C, P1-D: Historical execution trust boundary (unverified
//    standing excluded from managed credit), exact 0.95.0 metric precedence
//    and output semantics, and historical receipt binding-replacement refusal.
// =========================================================================
#[tokio::test]
async fn round9_p0_a_p1_c_p1_d_historical_standing_metrics_and_binding_replay() -> TestResult {
    let fx: Value = serde_json::from_str(GOLDEN_V0950_EXEC_FIXTURE)?;

    // --- Subtest A (P0-A): Unanchored 0.95.0 recovery vs authentic committed 0.95.0 observation ---
    // Build a workspace containing ONLY the unanchored inconsistent 0.95.0 terminal (99.25 vs 42.5 script)
    // and prove reconcile preserves it as unverified_historical_recovery while managed readiness and
    // checkpointing strictly withhold managed execution credit.
    {
        let td = tempdir()?;
        let ws = td.path().join("ws-unanchored-only");
        let _ = init_study_workspace(&ws, "r9-unanchored", None)?;
        let store = ResearchStore::open(&ws, false)?;
        let mut rev = store.load_snapshot()?.revision;
        fs::create_dir_all(ws.join("experiment"))?;
        write_atomic_bytes(
            &ws.join("experiment/run.py"),
            fx["script_utf8"].as_str().ok_or("script")?.as_bytes(),
            false,
        )?;
        let term_adm = fx["interrupted_terminal_admission_id"]
            .as_str()
            .ok_or("term adm")?;
        let term_run_id = fx["interrupted_terminal_run_id"]
            .as_str()
            .ok_or("term run")?;
        let term_files = fx["run_dirs"][term_run_id]
            .as_object()
            .ok_or("term run_dirs")?;
        for (rel, body) in term_files {
            let dst = ws.join("research/runs").join(term_run_id).join(rel);
            if let Some(parent) = dst.parent() {
                fs::create_dir_all(parent)?;
            }
            write_atomic_bytes(&dst, body.as_str().ok_or("body")?.as_bytes(), false)?;
        }
        let rec_adm = fx["store_v2"]["records"]["execution_admission"][term_adm]["value"].clone();
        let rec_bind = fx["store_v2"]["records"]["execution_binding"][term_adm]["value"].clone();
        let rec_pre = fx["store_v2"]["records"]["execution_prelaunch"][term_adm]["value"].clone();
        rev = record_cycle(
            &ws,
            json!({"id": "cyc-1", "hypothesis": "H-0950"}),
            rev,
            "cyc-1",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = store.mutate("test.seed_unanchored", json!({}), rev, "seed-u", |tx| {
            tx.put_record("execution_admission", term_adm, rec_adm)?;
            tx.put_record("execution_binding", term_adm, rec_bind)?;
            tx.put_record("execution_prelaunch", term_adm, rec_pre)?;
            Ok(json!({}))
        })?["revision"]
            .as_u64()
            .ok_or("rev")?;

        let rec = reconcile_experiment_run(
            &ws,
            json!({"admission_id": term_adm, "reason": "recover unanchored 0.95.0"}),
            rev,
            "rec-u",
        )?;
        assert_eq!(rec["result"]["status"], json!("recovered_terminal"));
        assert_eq!(
            rec["result"]["evidence_standing"],
            json!("unverified_historical_recovery")
        );
        assert_eq!(rec["result"]["authenticated_completion"], json!(false));
        let exec_id = rec["result"]["execution_id"]
            .as_str()
            .ok_or("exec_id")?
            .to_string();
        rev = rec["revision"].as_u64().ok_or("rev")?;

        // Direct verification gate readiness MUST NOT count unverified_historical_recovery as successful execution (P2-1).
        let gate_before = evaluate_research_gate(&ws, "verification")?;
        assert_eq!(
            gate_before["ready"],
            json!(false),
            "unverified historical recovery must not satisfy verification gate: {gate_before}"
        );

        // Citing the unverified historical recovery in a positive cycle assessment MUST NOT authorize a valid checkpoint!
        rev = record_cycle_assessment(
            &ws,
            json!({
                "id": "asmt-u",
                "cycle_id": "cyc-1",
                "disposition": "supported",
                "execution_ids": [exec_id],
                "result": {"ok": true, "metric": 99.25}
            }),
            rev,
            "asmt-u",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let cp_err = record_checkpoint(
            &ws,
            json!({"id": "cp-u", "cycle_id": "cyc-1", "status": "valid", "assessment_id": "asmt-u"}),
            rev,
            "cp-u",
        )
        .err()
        .ok_or("checkpoint citing unverified_historical_recovery must be rejected")?;
        assert!(
            cp_err
                .to_string()
                .contains("checkpoint_assessment_not_positive"),
            "expected checkpoint_assessment_not_positive, got: {cp_err}"
        );
    }

    // --- Subtest B (P0-A positive control + P1-D binding replacement refusal) ---
    {
        let td = tempdir()?;
        let ws = td.path().join("ws-golden-0950");
        fs::create_dir_all(ws.join(".exactory"))?;
        fs::create_dir_all(ws.join("experiment"))?;
        write_atomic_bytes(
            &ws.join("experiment/run.py"),
            fx["script_utf8"].as_str().ok_or("script")?.as_bytes(),
            false,
        )?;
        write_atomic_bytes(
            &ws.join(".exactory/store-v2.json"),
            serde_json::to_string_pretty(&fx["store_v2"])?.as_bytes(),
            false,
        )?;
        if let Some(cas) = fx["cas_objects"].as_object() {
            for (rel, body) in cas {
                let dst = ws.join(rel);
                if let Some(parent) = dst.parent() {
                    fs::create_dir_all(parent)?;
                }
                write_atomic_bytes(&dst, body.as_str().ok_or("cas")?.as_bytes(), false)?;
            }
        }
        if let Some(rdirs) = fx["run_dirs"].as_object() {
            for (rid, files) in rdirs {
                if let Some(fmap) = files.as_object() {
                    for (rel, body) in fmap {
                        let dst = ws.join("research/runs").join(rid).join(rel);
                        if let Some(parent) = dst.parent() {
                            fs::create_dir_all(parent)?;
                        }
                        write_atomic_bytes(&dst, body.as_str().ok_or("file")?.as_bytes(), false)?;
                    }
                }
            }
        }

        let done_adm = fx["completed_admission_id"].as_str().ok_or("done adm")?;
        let done_req = fx["completed_request_id"].as_str().ok_or("done req")?;
        let done_run_id = fx["completed_run_id"].as_str().ok_or("done run")?;

        // Authentic committed 0.95.0 observation replays cleanly AND earns managed checkpoint credit!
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

        // Positive control for P2-1: authentic committed 0.95.0 observation satisfies verification gate directly.
        let gate_auth = evaluate_research_gate(&ws, "verification")?;
        assert_eq!(
            gate_auth["ready"],
            json!(true),
            "authentic committed 0.95.0 observation must satisfy verification gate: {gate_auth}"
        );

        let store = ResearchStore::open(&ws, false)?;
        let rev = store.load_snapshot()?.revision;
        let rev = record_cycle_assessment(
            &ws,
            json!({
                "id": "asmt-done",
                "cycle_id": "cyc-1",
                "disposition": "supported",
                "execution_ids": [format!("launched-{done_run_id}")],
                "result": {"ok": true, "metric": 42.5}
            }),
            rev,
            "asmt-done",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let rev = record_checkpoint(
            &ws,
            json!({"id": "cp-done", "cycle_id": "cyc-1", "status": "valid", "assessment_id": "asmt-done"}),
            rev,
            "cp-done",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;

        // P1-D + Round 16 P1-5: Replace execution_binding for adm-v0950-done with a DIFFERENT
        // program_sha256 & recomputed canonical binding_digest while keeping identical
        // script/backend/timeout/seed -> replay MUST be refused with request_id_conflict!
        // First also verify an inconsistent binding_digest fails closed with binding_digest_mismatch.
        let mut tampered_binding =
            fx["store_v2"]["records"]["execution_binding"][done_adm]["value"].clone();
        tampered_binding["program_sha256"] = json!("f".repeat(64));
        tampered_binding["binding_digest"] = json!("e".repeat(64));
        let rev = store.mutate(
            "test.tamper_binding_bad_dig",
            json!({}),
            rev,
            "rep-bind-tamper",
            |tx| {
                tx.put_record("execution_binding", done_adm, tampered_binding)?;
                Ok(json!({}))
            },
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let err_tamper = run_admitted_experiment(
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
        .await
        .err()
        .ok_or("inconsistent binding_digest must fail closed")?;
        assert!(
            err_tamper.to_string().contains("binding_digest_mismatch"),
            "expected binding_digest_mismatch, got: {err_tamper}"
        );

        let mut replaced_binding =
            fx["store_v2"]["records"]["execution_binding"][done_adm]["value"].clone();
        replaced_binding["program_sha256"] = json!("f".repeat(64));
        let mut rep_core = replaced_binding.as_object().cloned().ok_or("obj")?;
        rep_core.remove("id");
        rep_core.remove("binding_digest");
        let rep_dig = compute_canonical_digest(&Value::Object(rep_core))?;
        replaced_binding["binding_digest"] = json!(rep_dig);
        let rev = store.mutate("test.replace_binding", json!({}), rev, "rep-bind-1", |tx| {
            tx.put_record("execution_binding", done_adm, replaced_binding)?;
            Ok(json!({}))
        })?["revision"]
            .as_u64()
            .ok_or("rev")?;

        let err_prog = run_admitted_experiment(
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
        .await
        .err()
        .ok_or("replaced program_sha256/binding_digest must refuse 0.95.0 receipt replay")?;
        assert!(
            err_prog.to_string().contains("request_id_conflict"),
            "expected request_id_conflict, got: {err_prog}"
        );

        // Also test cycle_id replacement while keeping same script/backend/timeout/seed/program_sha256
        // with a valid canonical binding_digest for the mutated record.
        let mut replaced_cycle_binding =
            fx["store_v2"]["records"]["execution_binding"][done_adm]["value"].clone();
        replaced_cycle_binding["cycle_id"] = json!("cyc-other");
        let mut cyc_core = replaced_cycle_binding.as_object().cloned().ok_or("obj")?;
        cyc_core.remove("id");
        cyc_core.remove("binding_digest");
        let cyc_dig = compute_canonical_digest(&Value::Object(cyc_core))?;
        replaced_cycle_binding["binding_digest"] = json!(cyc_dig);
        let _ = store.mutate("test.replace_cycle", json!({}), rev, "rep-bind-2", |tx| {
            tx.put_record("execution_binding", done_adm, replaced_cycle_binding)?;
            Ok(json!({}))
        })?;
        let err_cyc = run_admitted_experiment(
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
        .await
        .err()
        .ok_or("replaced cycle_id must refuse 0.95.0 receipt replay")?;
        assert!(
            err_cyc.to_string().contains("request_id_conflict"),
            "expected request_id_conflict, got: {err_cyc}"
        );
    }

    // --- Subtest C (P1-C): Exact 0.95.0 metric precedence, unsealed explicit metric_output,
    //     and missing historical declared_outputs ---
    {
        struct LegacyMetricCase<'a> {
            adm_id: &'a str,
            stdout: &'a [u8],
            fallback_json: Option<&'a [u8]>,
            explicit_metric_rel: Option<&'a str>,
            explicit_metric_bytes: Option<&'a [u8]>,
            seal_explicit: bool,
            declared_outputs: Vec<&'a str>,
            expected_metric: f64,
            expected_legacy_missing: Vec<&'a str>,
        }
        let cases = [
            // (1) Conflicting sources: stdout (11.0) wins over fallback (22.0) and explicit (33.0)!
            LegacyMetricCase {
                adm_id: "adm-p1c-stdout-first",
                stdout: b"{\"metric\": 11.0}\n",
                fallback_json: Some(b"{\"metric\": 22.0}\n"),
                explicit_metric_rel: Some("results/explicit.json"),
                explicit_metric_bytes: Some(b"{\"metric\": 33.0}\n"),
                seal_explicit: false,
                declared_outputs: vec![],
                expected_metric: 11.0,
                expected_legacy_missing: vec![],
            },
            // (2) No stdout metric: fallback results/run.json (22.0) wins over explicit (33.0)!
            LegacyMetricCase {
                adm_id: "adm-p1c-fallback-second",
                stdout: b"plain log without json metric\n",
                fallback_json: Some(b"{\"metric\": 22.0}\n"),
                explicit_metric_rel: Some("results/explicit.json"),
                explicit_metric_bytes: Some(b"{\"metric\": 33.0}\n"),
                seal_explicit: false,
                declared_outputs: vec![],
                expected_metric: 22.0,
                expected_legacy_missing: vec![],
            },
            // (3) Explicit-only metric_output NOT sealed in 0.95.0 output_seal -> still recovers 33.0!
            LegacyMetricCase {
                adm_id: "adm-p1c-explicit-unsealed",
                stdout: b"no stdout metric\n",
                fallback_json: None,
                explicit_metric_rel: Some("results/explicit.json"),
                explicit_metric_bytes: Some(b"{\"metric\": 33.0}\n"),
                seal_explicit: false,
                declared_outputs: vec![],
                expected_metric: 33.0,
                expected_legacy_missing: vec![],
            },
            // (4) Missing historical declared_outputs -> 0.95.0 ok remains true, missing reported diagnostically!
            LegacyMetricCase {
                adm_id: "adm-p1c-missing-decl",
                stdout: b"{\"metric\": 44.0}\n",
                fallback_json: None,
                explicit_metric_rel: None,
                explicit_metric_bytes: None,
                seal_explicit: false,
                declared_outputs: vec!["results/absent.csv"],
                expected_metric: 44.0,
                expected_legacy_missing: vec!["work/results/absent.csv"],
            },
        ];

        for case in &cases {
            let td = tempdir()?;
            let ws = td.path().join("ws");
            let _ = init_study_workspace(&ws, case.adm_id, None)?;
            let store = ResearchStore::open(&ws, false)?;
            let mut rev = store.load_snapshot()?.revision;
            rev = record_cycle(&ws, json!({"id": "cyc-1", "hypothesis": "H"}), rev, "c1")?
                ["revision"]
                .as_u64()
                .ok_or("rev")?;
            let prog_sha = compute_sha256_hex(b"print('legacy')\n");
            let run_id = compute_canonical_digest(&json!({"admission_id": case.adm_id}))?;
            let binding_core = json!({
                "admission_id": case.adm_id,
                "cycle_id": "cyc-1",
                "script": "run.py",
                "backend": "local",
                "timeout_seconds": 30.0,
                "seed": 5,
                "inputs": [],
                "declared_outputs": case.declared_outputs,
                "metric_output": case.explicit_metric_rel,
                "interpreter": "python3",
                "program_sha256": prog_sha,
            });
            let binding_digest = compute_canonical_digest(&binding_core)?;
            let config_doc = json!({
                "admission_id": case.adm_id,
                "cycle_id": "cyc-1",
                "script": "run.py",
                "backend": "local",
                "timeout_seconds": 30.0,
                "seed": 5,
                "declared_outputs": case.declared_outputs,
                "metric_output": case.explicit_metric_rel,
                "interpreter": "python3",
                "program_sha256": prog_sha,
                "binding_digest": binding_digest,
            });
            let config_str = encode_canonical_json(&config_doc)?;
            let config_sha = compute_sha256_hex(config_str.as_bytes());
            let run_dir = ws.join("research/runs").join(&run_id);
            fs::create_dir_all(run_dir.join("work/results"))?;
            write_atomic_bytes(&run_dir.join("config.json"), config_str.as_bytes(), false)?;
            write_atomic_bytes(&run_dir.join("stdout"), case.stdout, false)?;
            write_atomic_bytes(&run_dir.join("stderr"), b"", false)?;
            let mut sealed_files = vec![
                json!({"path": "stderr", "sha256": compute_sha256_hex(b""), "size": 0}),
                json!({"path": "stdout", "sha256": compute_sha256_hex(case.stdout), "size": case.stdout.len() as u64}),
            ];
            if let Some(fb) = case.fallback_json {
                write_atomic_bytes(&run_dir.join("work/results/run.json"), fb, false)?;
                sealed_files.push(json!({
                    "path": "work/results/run.json",
                    "sha256": compute_sha256_hex(fb),
                    "size": fb.len() as u64
                }));
            }
            if let (Some(rel), Some(bytes)) = (case.explicit_metric_rel, case.explicit_metric_bytes)
            {
                write_atomic_bytes(&run_dir.join("work").join(rel), bytes, false)?;
                if case.seal_explicit {
                    sealed_files.push(json!({
                        "path": format!("work/{rel}"),
                        "sha256": compute_sha256_hex(bytes),
                        "size": bytes.len() as u64
                    }));
                }
            }
            let term_doc = json!({
                "status": "completed",
                "exit_code": 0,
                "duration_s": 0.1,
                "binding_digest": binding_digest,
                "config_sha256": config_sha,
                "actual_argv": ["python3", "run.py"],
                "runtime": {"kind": "exactory-rust", "version": "0.95.0"},
                "backend": "local",
                "output_seal": {"schema_version": 1, "origin": "worker", "files": sealed_files}
            });
            write_atomic_bytes(
                &run_dir.join("terminal.json"),
                encode_canonical_json(&term_doc)?.as_bytes(),
                false,
            )?;
            rev = store.mutate("test.seed_p1c", json!({}), rev, "seed-p1c", |tx| {
                tx.put_record(
                    "execution_prelaunch",
                    case.adm_id,
                    json!({
                        "id": case.adm_id,
                        "admission_id": case.adm_id,
                        "run_id": run_id,
                        "config_sha256": config_sha,
                        "binding_digest": binding_digest,
                        "program_sha256": prog_sha,
                        "backend": "local"
                    }),
                )?;
                Ok(json!({}))
            })?["revision"]
                .as_u64()
                .ok_or("rev")?;

            let rec = reconcile_experiment_run(
                &ws,
                json!({"admission_id": case.adm_id, "reason": "legacy metric compat"}),
                rev,
                "rec-p1c",
            )?;
            assert_eq!(
                rec["result"]["summary"]["metric"],
                json!(case.expected_metric),
                "wrong historical metric for {}",
                case.adm_id
            );
            assert_eq!(rec["result"]["summary"]["ok"], json!(true));
            assert_eq!(
                rec["result"]["evidence_standing"],
                json!("unverified_historical_recovery")
            );
            assert_eq!(rec["result"]["authenticated_completion"], json!(false));
            if case.expected_legacy_missing.is_empty() {
                assert!(rec["result"].get("legacy_missing_outputs").is_none());
            } else {
                assert_eq!(
                    rec["result"]["legacy_missing_outputs"],
                    json!(case.expected_legacy_missing)
                );
            }
        }
    }
    Ok(())
}

// =========================================================================
// 2. P0-B + Section 6.2: Reviewed root obligation upgraded to certificate
//    standard with an analytical reviewed-only dependency (four-consumer
//    parity across complete, deliver-closure, deliver-attempt, and audit),
//    plus end-to-end `accept` admission assertions for lean-kernel chains.
// =========================================================================
#[test]
fn round9_p0_b_upgraded_root_standard_four_consumer_parity_and_lean_accept() -> TestResult {
    let td = tempdir()?;
    let verifier_td = tempdir()?;
    let verifier_dir = verifier_td.path().join("verifier");
    let ws = td.path().join("ws");
    let stmt = "For every positive integer n >= 1, upgraded proof property P0B(n) holds.";
    let mut ws_rev = init_problem_with_openai_route(&ws, stmt)?;
    let attack_root = td.path().join("attack-p0b");
    seed_study_blobs(&attack_root)?;

    let run = |cmd: &str, target: Option<&str>, spec: Value, rev: u64, req: &str| {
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
    let read = |cmd: &str, target: Option<&str>| {
        execute_search_command_in_verifier_dir(
            &attack_root,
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

    // Root obligation has proof_policy: "reviewed", dependency obligation has proof_policy: "reviewed".
    let contract = build_contract("n-root", stmt, "reviewed");
    let claim_root = contract["original_claim"].clone();
    let claim_dep = json!({
        "statement": "Auxiliary analytical lemma D(n) holds for all n >= 1.",
        "quantifiers": ["forall n >= 1"],
        "assumption_ids": ["A1"],
        "proof_policy": "reviewed",
        "scope": {"kind": "named", "name": "dep_d"}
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
        json!({"session_id": "antigravity:p0b", "focus_request_id": "foc-1"}),
        rev,
        "foc",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Propose & admit root node (n-root) and dependency node (n-dep).
    let p_root = run(
        "propose",
        None,
        build_proposal("analytic", "n-root", claim_root.clone(), None, None),
        rev,
        "pr-root",
    )?;
    rev = p_root["revision"].as_u64().ok_or("rev")?;
    let pid_root = p_root["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    let pkt_pr = read("review-packet", Some(&pid_root))?;
    let sha_pr = pkt_pr["packet_sha256"].as_str().ok_or("sha")?.to_string();
    attest_workspace_review(
        &ws,
        &mut ws_rev,
        &WsReviewSpec {
            asg_id: "asg-pr",
            run_id: "run-pr",
            target_id: &pid_root,
            review_role: "proposal",
            packet: &pkt_pr,
            packet_sha: &sha_pr,
            contract_digest: &cdig,
            output: json!({"decision": "approve", "rationale": "root proposal ok"}),
        },
    )?;
    rev = run(
        "review",
        None,
        json!({
            "target_id": pid_root,
            "kind": "proposal",
            "decision": "approve",
            "reviewer": {"id": "rev-asg-pr", "attestation_id": "review-assignment:asg-pr"},
            "findings": {"statement": "ok"}
        }),
        rev,
        "rv-pr",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let adm_root = run("admit", Some(&pid_root), json!({}), rev, "adm-root")?;
    rev = adm_root["revision"].as_u64().ok_or("rev")?;
    let nid_root = adm_root["result"]["node_id"]
        .as_str()
        .ok_or("nid")?
        .to_string();

    let p_dep = run(
        "propose",
        None,
        build_proposal(
            "analytic",
            "n-dep",
            claim_dep.clone(),
            Some(&nid_root),
            None,
        ),
        rev,
        "pr-dep",
    )?;
    rev = p_dep["revision"].as_u64().ok_or("rev")?;
    let pid_dep = p_dep["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    let pkt_pd = read("review-packet", Some(&pid_dep))?;
    let sha_pd = pkt_pd["packet_sha256"].as_str().ok_or("sha")?.to_string();
    attest_workspace_review(
        &ws,
        &mut ws_rev,
        &WsReviewSpec {
            asg_id: "asg-pd",
            run_id: "run-pd",
            target_id: &pid_dep,
            review_role: "proposal",
            packet: &pkt_pd,
            packet_sha: &sha_pd,
            contract_digest: &cdig,
            output: json!({"decision": "approve", "rationale": "dep proposal ok"}),
        },
    )?;
    rev = run(
        "review",
        None,
        json!({
            "target_id": pid_dep,
            "kind": "proposal",
            "decision": "approve",
            "reviewer": {"id": "rev-asg-pd", "attestation_id": "review-assignment:asg-pd"},
            "findings": {"statement": "ok"}
        }),
        rev,
        "rv-pd",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let adm_dep = run("admit", Some(&pid_dep), json!({}), rev, "adm-dep")?;
    rev = adm_dep["revision"].as_u64().ok_or("rev")?;
    let nid_dep = adm_dep["result"]["node_id"]
        .as_str()
        .ok_or("nid")?
        .to_string();

    // Accept analytical reviewed-only dependency (evidence-only certificate step).
    rev = run(
        "begin",
        Some(&nid_dep),
        json!({"move": 1, "author_id": "author-1"}),
        rev,
        "beg-dep",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let (ev_dep_weak, _) = write_step_evidence(
        &attack_root,
        "n-dep",
        "step-weak",
        "certificate",
        "evidence",
        (
            "Auxiliary analytical lemma D(n) holds for all n >= 1.",
            &["A1"],
        ),
        &verifier_dir,
    )?;
    let ck_dep_weak = run(
        "checkpoint",
        Some(&nid_dep),
        json!({
            "kind": "proof",
            "obligation_id": "obligation-000002",
            "claim": claim_dep,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [ev_dep_weak]
        }),
        rev,
        "ck-dep-weak",
    )?;
    rev = ck_dep_weak["revision"].as_u64().ok_or("rev")?;
    let cid_dep_weak = ck_dep_weak["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();
    let pkt_dw = read("review-packet", Some(&cid_dep_weak))?;
    let sha_dw = pkt_dw["packet_sha256"].as_str().ok_or("sha")?.to_string();
    attest_workspace_review(
        &ws,
        &mut ws_rev,
        &WsReviewSpec {
            asg_id: "asg-dw",
            run_id: "run-dw",
            target_id: &cid_dep_weak,
            review_role: "result",
            packet: &pkt_dw,
            packet_sha: &sha_dw,
            contract_digest: &cdig,
            output: json!({"decision": "approve", "rationale": "analytical reviewed dep ok"}),
        },
    )?;
    rev = run(
        "review",
        None,
        json!({
            "target_id": cid_dep_weak,
            "kind": "result",
            "decision": "approve",
            "reviewer": {"id": "rev-asg-dw", "attestation_id": "review-assignment:asg-dw"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        rev,
        "rv-dw",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let acc_dep_weak = run(
        "accept",
        Some(&cid_dep_weak),
        json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": []
        }),
        rev,
        "acc-dw",
    )?;
    rev = acc_dep_weak["revision"].as_u64().ok_or("rev")?;
    let aid_dep_weak = acc_dep_weak["result"]["acceptance_id"]
        .as_str()
        .ok_or("aid")?
        .to_string();
    rev = run(
        "retreat",
        Some(&nid_dep),
        json!({"criterion_id":"switch methods","reason": "switch to root"}),
        rev,
        "ret-dep",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Accept root proof upgraded to `certificate` standard with explicit dependency on `aid_dep_weak`!
    rev = run(
        "begin",
        Some(&nid_root),
        json!({"move": 1, "author_id": "author-1"}),
        rev,
        "beg-root",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let (ev_root_cert, _) = write_step_evidence(
        &attack_root,
        "n-root",
        "step-cert",
        "certificate",
        "pass",
        (stmt, &["A1"]),
        &verifier_dir,
    )?;
    let ck_root_1 = run(
        "checkpoint",
        Some(&nid_root),
        json!({
            "kind": "proof",
            "obligation_id": "obligation-000001",
            "claim": claim_root,
            "standard": "certificate",
            "classification": "analytical",
            "dependency_ids": [aid_dep_weak],
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [ev_root_cert]
        }),
        rev,
        "ck-root-1",
    )?;
    rev = ck_root_1["revision"].as_u64().ok_or("rev")?;
    let cid_root_1 = ck_root_1["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();
    let pkt_r1 = read("review-packet", Some(&cid_root_1))?;
    let sha_r1 = pkt_r1["packet_sha256"].as_str().ok_or("sha")?.to_string();
    attest_workspace_review(
        &ws,
        &mut ws_rev,
        &WsReviewSpec {
            asg_id: "asg-r1",
            run_id: "run-r1",
            target_id: &cid_root_1,
            review_role: "result",
            packet: &pkt_r1,
            packet_sha: &sha_r1,
            contract_digest: &cdig,
            output: json!({"decision": "approve", "rationale": "root cert ok"}),
        },
    )?;
    rev = run(
        "review",
        None,
        json!({
            "target_id": cid_root_1,
            "kind": "result",
            "decision": "approve",
            "reviewer": {"id": "rev-asg-r1", "attestation_id": "review-assignment:asg-r1"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        rev,
        "rv-r1",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Section 6.2 end-to-end `accept` assertion: attempting `standard: "lean-kernel"` depending on
    // reviewed `aid_dep_weak` MUST be rejected at `accept` admission time!
    let (ev_root_lean, ft_root_lean) = write_step_evidence(
        &attack_root,
        "n-root",
        "step-lean",
        "lean",
        "pass",
        (stmt, &["A1"]),
        &verifier_dir,
    )?;
    let ck_root_lean = run(
        "checkpoint",
        Some(&nid_root),
        json!({
            "kind": "proof",
            "obligation_id": "obligation-000001",
            "claim": claim_root,
            "standard": "lean-kernel",
            "formal_target": ft_root_lean,
            "classification": "analytical",
            "dependency_ids": [aid_dep_weak],
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [ev_root_lean]
        }),
        rev,
        "ck-root-lean",
    )?;
    rev = ck_root_lean["revision"].as_u64().ok_or("rev")?;
    let cid_root_lean = ck_root_lean["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();
    let pkt_rl = read("review-packet", Some(&cid_root_lean))?;
    let sha_rl = pkt_rl["packet_sha256"].as_str().ok_or("sha")?.to_string();
    attest_workspace_review(
        &ws,
        &mut ws_rev,
        &WsReviewSpec {
            asg_id: "asg-rl",
            run_id: "run-rl",
            target_id: &cid_root_lean,
            review_role: "result",
            packet: &pkt_rl,
            packet_sha: &sha_rl,
            contract_digest: &cdig,
            output: json!({"decision": "approve", "rationale": "root lean review"}),
        },
    )?;
    rev = run(
        "review",
        None,
        json!({
            "target_id": cid_root_lean,
            "kind": "result",
            "decision": "approve",
            "reviewer": {"id": "rev-asg-rl", "attestation_id": "review-assignment:asg-rl"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        rev,
        "rv-rl",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let lean_dep_err = run(
        "accept",
        Some(&cid_root_lean),
        json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "lean-kernel",
            "dependency_ids": [aid_dep_weak]
        }),
        rev,
        "acc-rl-bad",
    )
    .err()
    .ok_or("lean-kernel accept depending on reviewed dependency must fail at accept time")?;
    assert!(
        lean_dep_err
            .to_string()
            .contains("dependency_policy_mismatch"),
        "expected dependency_policy_mismatch, got: {lean_dep_err}"
    );
    rev = run(
        "set-aside",
        Some(&cid_root_lean),
        json!({
            "objective_id": "objective-000001",
            "session_id": "antigravity:p0b",
            "message_id": "defer-root-lean",
            "instruction": "Set aside the rejected Lean proof with a reviewed-only dependency.",
            "provenance": {"source": "reported_by_agent"}
        }),
        rev,
        "defer-root-lean",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Accept root proof at `certificate` standard depending on analytical `aid_dep_weak`.
    let acc_root_1 = run(
        "accept",
        Some(&cid_root_1),
        json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "certificate",
            "dependency_ids": [aid_dep_weak]
        }),
        rev,
        "acc-r1",
    )?;
    rev = acc_root_1["revision"].as_u64().ok_or("rev")?;
    let aid_root_1 = acc_root_1["result"]["acceptance_id"]
        .as_str()
        .ok_or("aid")?
        .to_string();

    // Add objective closure review so `complete` reaches step-evidence validation.
    let pkt_obj1 = read("review-packet", None)?;
    let sha_obj1 = pkt_obj1["packet_sha256"].as_str().ok_or("sha")?.to_string();
    attest_workspace_review(
        &ws,
        &mut ws_rev,
        &WsReviewSpec {
            asg_id: "asg-obj1",
            run_id: "run-obj1",
            target_id: "objective-000001",
            review_role: "result",
            packet: &pkt_obj1,
            packet_sha: &sha_obj1,
            contract_digest: &cdig,
            output: json!({"decision": "approve", "rationale": "closure review 1"}),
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

    // BEFORE upgrading dependency evidence: complete, deliver-attempt, AND audit ALL reject `aid_dep_weak`!
    let comp_before_err = run(
        "complete",
        None,
        json!({"outcome": "proof", "acceptance_ids": [aid_root_1, aid_dep_weak], "deliverables": ["proof.tex"]}),
        rev,
        "comp-before",
    )
    .err()
    .ok_or("complete must reject analytical reviewed-only dependency under upgraded certificate root")?;
    assert!(
        comp_before_err
            .to_string()
            .contains("evidence_policy_mismatch"),
        "expected evidence_policy_mismatch from complete, got: {comp_before_err}"
    );
    let del_att_before_err = run(
        "deliver-attempt",
        None,
        json!({"workspace": ws.display().to_string()}),
        rev,
        "del-att-before",
    )
    .err()
    .ok_or("deliver-attempt must reject analytical reviewed-only dependency under upgraded certificate root")?;
    assert!(
        del_att_before_err
            .to_string()
            .contains("evidence_policy_mismatch"),
        "expected evidence_policy_mismatch from deliver-attempt, got: {del_att_before_err}"
    );
    let audit_before = read("audit", None)?;
    assert_eq!(audit_before["ok"], json!(false));
    let findings_before = audit_before["findings"].as_array().ok_or("findings")?;
    assert!(
        findings_before.iter().any(|f| {
            f["record_id"].as_str() == Some(aid_dep_weak.as_str())
                && f["detail"]
                    .as_str()
                    .is_some_and(|d| d.contains("evidence_policy_mismatch"))
        }),
        "audit must flag aid_dep_weak with evidence_policy_mismatch: {findings_before:?}"
    );

    // Now build a clean upgraded tree where the dependency has passing certificate evidence,
    // proving ALL FOUR consumers (complete, deliver-closure, deliver-attempt, audit) succeed!
    let attack_ok = td.path().join("attack-p0b-upgraded");
    seed_study_blobs(&attack_ok)?;
    let run_ok = |cmd: &str, target: Option<&str>, spec: Value, rev: u64, req: &str| {
        execute_search_command_in_verifier_dir(
            &attack_ok,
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
    let read_ok = |cmd: &str, target: Option<&str>| {
        execute_search_command_in_verifier_dir(
            &attack_ok,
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
    let init2 = run_ok(
        "init",
        None,
        build_contract("n-root", stmt, "reviewed"),
        0,
        "i2",
    )?;
    let mut r2 = init2["revision"].as_u64().ok_or("r2")?;
    let cdig2 = init2["result"]["contract_digest"]
        .as_str()
        .ok_or("cdig2")?
        .to_string();
    r2 = run_ok(
        "focus",
        None,
        json!({"session_id": "antigravity:p0b-2", "focus_request_id": "f2"}),
        r2,
        "f2",
    )?["revision"]
        .as_u64()
        .ok_or("r2")?;
    let p_r2 = run_ok(
        "propose",
        None,
        build_proposal("analytic", "n-root", claim_root.clone(), None, None),
        r2,
        "pr-r2",
    )?;
    r2 = p_r2["revision"].as_u64().ok_or("r2")?;
    let pid_r2 = p_r2["result"]["proposal_id"]
        .as_str()
        .ok_or("p")?
        .to_string();
    let pkt_pr2 = read_ok("review-packet", Some(&pid_r2))?;
    let sha_pr2 = pkt_pr2["packet_sha256"].as_str().ok_or("s")?.to_string();
    attest_workspace_review(
        &ws,
        &mut ws_rev,
        &WsReviewSpec {
            asg_id: "asg-pr2",
            run_id: "run-pr2",
            target_id: &pid_r2,
            review_role: "proposal",
            packet: &pkt_pr2,
            packet_sha: &sha_pr2,
            contract_digest: &cdig2,
            output: json!({"decision": "approve", "rationale": "ok"}),
        },
    )?;
    r2 = run_ok(
        "review",
        None,
        json!({
            "target_id": pid_r2,
            "kind": "proposal",
            "decision": "approve",
            "reviewer": {"id": "rev-asg-pr2", "attestation_id": "review-assignment:asg-pr2"},
            "findings": {"statement": "ok"}
        }),
        r2,
        "rv-pr2",
    )?["revision"]
        .as_u64()
        .ok_or("r2")?;
    let nid_r2 = run_ok("admit", Some(&pid_r2), json!({}), r2, "adm-r2")?;
    r2 = nid_r2["revision"].as_u64().ok_or("r2")?;
    let nid_r2 = nid_r2["result"]["node_id"].as_str().ok_or("n")?.to_string();

    let p_d2 = run_ok(
        "propose",
        None,
        build_proposal("analytic", "n-dep", claim_dep.clone(), Some(&nid_r2), None),
        r2,
        "pr-d2",
    )?;
    r2 = p_d2["revision"].as_u64().ok_or("r2")?;
    let pid_d2 = p_d2["result"]["proposal_id"]
        .as_str()
        .ok_or("p")?
        .to_string();
    let pkt_pd2 = read_ok("review-packet", Some(&pid_d2))?;
    let sha_pd2 = pkt_pd2["packet_sha256"].as_str().ok_or("s")?.to_string();
    attest_workspace_review(
        &ws,
        &mut ws_rev,
        &WsReviewSpec {
            asg_id: "asg-pd2",
            run_id: "run-pd2",
            target_id: &pid_d2,
            review_role: "proposal",
            packet: &pkt_pd2,
            packet_sha: &sha_pd2,
            contract_digest: &cdig2,
            output: json!({"decision": "approve", "rationale": "ok"}),
        },
    )?;
    r2 = run_ok(
        "review",
        None,
        json!({
            "target_id": pid_d2,
            "kind": "proposal",
            "decision": "approve",
            "reviewer": {"id": "rev-asg-pd2", "attestation_id": "review-assignment:asg-pd2"},
            "findings": {"statement": "ok"}
        }),
        r2,
        "rv-pd2",
    )?["revision"]
        .as_u64()
        .ok_or("r2")?;
    let nid_d2 = run_ok("admit", Some(&pid_d2), json!({}), r2, "adm-d2")?;
    r2 = nid_d2["revision"].as_u64().ok_or("r2")?;
    let nid_d2 = nid_d2["result"]["node_id"].as_str().ok_or("n")?.to_string();

    // Dependency now has passing certificate step!
    r2 = run_ok(
        "begin",
        Some(&nid_d2),
        json!({"move": 1, "author_id": "author-1"}),
        r2,
        "b-d2",
    )?["revision"]
        .as_u64()
        .ok_or("r2")?;
    let (ev_d2, _) = write_step_evidence(
        &attack_ok,
        "n-dep",
        "step-cert-pass",
        "certificate",
        "pass",
        (
            "Auxiliary analytical lemma D(n) holds for all n >= 1.",
            &["A1"],
        ),
        &verifier_dir,
    )?;
    let ck_d2 = run_ok(
        "checkpoint",
        Some(&nid_d2),
        json!({
            "kind": "proof",
            "obligation_id": "obligation-000002",
            "claim": claim_dep,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [ev_d2]
        }),
        r2,
        "ck-d2",
    )?;
    r2 = ck_d2["revision"].as_u64().ok_or("r2")?;
    let cid_d2 = ck_d2["result"]["checkpoint_id"]
        .as_str()
        .ok_or("c")?
        .to_string();
    let pkt_d2 = read_ok("review-packet", Some(&cid_d2))?;
    let sha_d2 = pkt_d2["packet_sha256"].as_str().ok_or("s")?.to_string();
    attest_workspace_review(
        &ws,
        &mut ws_rev,
        &WsReviewSpec {
            asg_id: "asg-d2",
            run_id: "run-d2",
            target_id: &cid_d2,
            review_role: "result",
            packet: &pkt_d2,
            packet_sha: &sha_d2,
            contract_digest: &cdig2,
            output: json!({"decision": "approve", "rationale": "upgraded cert dep ok"}),
        },
    )?;
    r2 = run_ok(
        "review",
        None,
        json!({
            "target_id": cid_d2,
            "kind": "result",
            "decision": "approve",
            "reviewer": {"id": "rev-asg-d2", "attestation_id": "review-assignment:asg-d2"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        r2,
        "rv-d2",
    )?["revision"]
        .as_u64()
        .ok_or("r2")?;
    let acc_d2 = run_ok(
        "accept",
        Some(&cid_d2),
        json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": []
        }),
        r2,
        "acc-d2",
    )?;
    r2 = acc_d2["revision"].as_u64().ok_or("r2")?;
    let aid_d2 = acc_d2["result"]["acceptance_id"]
        .as_str()
        .ok_or("a")?
        .to_string();
    r2 = run_ok(
        "retreat",
        Some(&nid_d2),
        json!({"criterion_id":"switch methods","reason": "back"}),
        r2,
        "ret-d2",
    )?["revision"]
        .as_u64()
        .ok_or("r2")?;

    r2 = run_ok(
        "begin",
        Some(&nid_r2),
        json!({"move": 1, "author_id": "author-1"}),
        r2,
        "b-r2",
    )?["revision"]
        .as_u64()
        .ok_or("r2")?;
    let (ev_r2, _) = write_step_evidence(
        &attack_ok,
        "n-root",
        "step-cert",
        "certificate",
        "pass",
        (stmt, &["A1"]),
        &verifier_dir,
    )?;
    let ck_r2 = run_ok(
        "checkpoint",
        Some(&nid_r2),
        json!({
            "kind": "proof",
            "obligation_id": "obligation-000001",
            "claim": claim_root,
            "standard": "certificate",
            "classification": "analytical",
            "dependency_ids": [aid_d2],
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [ev_r2]
        }),
        r2,
        "ck-r2",
    )?;
    r2 = ck_r2["revision"].as_u64().ok_or("r2")?;
    let cid_r2 = ck_r2["result"]["checkpoint_id"]
        .as_str()
        .ok_or("c")?
        .to_string();
    let pkt_r2 = read_ok("review-packet", Some(&cid_r2))?;
    let sha_r2 = pkt_r2["packet_sha256"].as_str().ok_or("s")?.to_string();
    attest_workspace_review(
        &ws,
        &mut ws_rev,
        &WsReviewSpec {
            asg_id: "asg-r2",
            run_id: "run-r2",
            target_id: &cid_r2,
            review_role: "result",
            packet: &pkt_r2,
            packet_sha: &sha_r2,
            contract_digest: &cdig2,
            output: json!({"decision": "approve", "rationale": "root cert ok"}),
        },
    )?;
    r2 = run_ok(
        "review",
        None,
        json!({
            "target_id": cid_r2,
            "kind": "result",
            "decision": "approve",
            "reviewer": {"id": "rev-asg-r2", "attestation_id": "review-assignment:asg-r2"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        r2,
        "rv-r2",
    )?["revision"]
        .as_u64()
        .ok_or("r2")?;
    let acc_r2 = run_ok(
        "accept",
        Some(&cid_r2),
        json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "certificate",
            "dependency_ids": [aid_d2]
        }),
        r2,
        "acc-r2",
    )?;
    r2 = acc_r2["revision"].as_u64().ok_or("r2")?;
    let aid_r2 = acc_r2["result"]["acceptance_id"]
        .as_str()
        .ok_or("a")?
        .to_string();

    let pkt_obj2 = read_ok("review-packet", None)?;
    let sha_obj2 = pkt_obj2["packet_sha256"].as_str().ok_or("s")?.to_string();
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
            contract_digest: &cdig2,
            output: json!({"decision": "approve", "rationale": "closure review ok"}),
        },
    )?;
    r2 = run_ok(
        "review",
        None,
        json!({
            "target_id": "objective-000001",
            "kind": "result",
            "decision": "approve",
            "reviewer": {"id": "rev-asg-obj2", "attestation_id": "review-assignment:asg-obj2"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        r2,
        "rv-obj2",
    )?["revision"]
        .as_u64()
        .ok_or("r2")?;

    // AFTER upgrading dependency evidence: ALL FOUR consumers succeed cleanly!
    let comp_ok = run_ok(
        "complete",
        None,
        json!({"outcome": "proof", "acceptance_ids": [aid_r2, aid_d2], "deliverables": ["proof.tex"]}),
        r2,
        "comp-ok",
    )?;
    r2 = comp_ok["revision"].as_u64().ok_or("r2")?;
    assert_eq!(comp_ok["result"]["proof_status"], json!("proved"));
    let audit_ok = read_ok("audit", None)?;
    assert_eq!(audit_ok["ok"], json!(true), "audit findings: {audit_ok}");
    let del_cls_ok = run_ok(
        "deliver-closure",
        None,
        json!({"workspace": ws.display().to_string()}),
        r2,
        "del-cls-ok",
    )?;
    r2 = del_cls_ok["revision"].as_u64().ok_or("r2")?;
    let del_att_ok = run_ok(
        "deliver-attempt",
        None,
        json!({"workspace": ws.display().to_string()}),
        r2,
        "del-att-ok",
    )?;
    assert_eq!(
        del_att_ok["result"]["state"]["root_resolution_eligible"],
        json!(true)
    );

    // And degrading the dependency's step evidence after completion causes deliver-closure AND audit to fail!
    let _ = write_step_evidence(
        &attack_ok,
        "n-dep",
        "step-cert-pass",
        "certificate",
        "evidence",
        (
            "Auxiliary analytical lemma D(n) holds for all n >= 1.",
            &["A1"],
        ),
        &verifier_dir,
    )?;
    let del_cls_drift = run_ok(
        "deliver-closure",
        None,
        json!({"workspace": ws.display().to_string()}),
        del_att_ok["revision"].as_u64().ok_or("r2")?,
        "del-cls-drift",
    )
    .err()
    .ok_or("deliver-closure must fail when upgraded dependency evidence drifts")?;
    assert!(
        del_cls_drift.to_string().contains("evidence_drift")
            || del_cls_drift
                .to_string()
                .contains("evidence_result_hash_mismatch")
            || del_cls_drift
                .to_string()
                .contains("evidence_receipt_hash_mismatch")
            || del_cls_drift
                .to_string()
                .contains("evidence_policy_mismatch"),
        "unexpected deliver-closure drift error: {del_cls_drift}"
    );
    Ok(())
}

// =========================================================================
// 3. P0-C & P2-B: Live native assignment contamination invalidates auxiliary
//    claims across readiness, post decision, and ordinary export WITHOUT a
//    new native snapshot (including transitive dependency contamination),
//    and present-but-null identifier aliases are strictly rejected.
// =========================================================================
#[test]
fn round9_p0_c_p2_b_live_native_assignment_contamination_and_null_aliases() -> TestResult {
    let td = tempdir()?;
    let verifier_td = tempdir()?;
    let verifier_dir = verifier_td.path().join("verifier");
    let ws = td.path().join("ws");
    let stmt = "For every positive integer n >= 1, live review property P0C(n) holds.";
    let mut ws_rev = init_problem_with_openai_route(&ws, stmt)?;
    let attack_root = td.path().join("attack-p0c");
    seed_study_blobs(&attack_root)?;

    let run = |cmd: &str, target: Option<&str>, spec: Value, rev: u64, req: &str| {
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
    let read = |cmd: &str, target: Option<&str>| {
        execute_search_command_in_verifier_dir(
            &attack_root,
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

    // Deliver an unconditional native proof chain: root (lean-kernel) -> dep (lean-kernel).
    let mut contract = build_contract("n-root", stmt, "lean-kernel");
    contract["assumption_ids"] = json!([]);
    contract["original_claim"]["assumption_ids"] = json!([]);
    contract["authoring_provenance"] =
        json!([{"model_family": "anthropic", "serving_provider": "anthropic"}]);
    let claim_root = contract["original_claim"].clone();
    let claim_dep = json!({
        "statement": "Auxiliary lemma C_dep(n) holds for every n >= 1.",
        "quantifiers": ["forall n >= 1"],
        "assumption_ids": [],
        "proof_policy": "lean-kernel",
        "scope": {"kind": "named", "name": "c_dep"}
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
        json!({"session_id": "antigravity:p0c", "focus_request_id": "f-p0c"}),
        rev,
        "foc",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    let p_r = run(
        "propose",
        None,
        build_proposal("analytic", "n-root", claim_root.clone(), None, None),
        rev,
        "pr-r",
    )?;
    rev = p_r["revision"].as_u64().ok_or("rev")?;
    let pid_r = p_r["result"]["proposal_id"]
        .as_str()
        .ok_or("p")?
        .to_string();
    let pkt_pr = read("review-packet", Some(&pid_r))?;
    let sha_pr = pkt_pr["packet_sha256"].as_str().ok_or("s")?.to_string();
    attest_workspace_review(
        &ws,
        &mut ws_rev,
        &WsReviewSpec {
            asg_id: "asg-c-pr",
            run_id: "run-c-pr",
            target_id: &pid_r,
            review_role: "proposal",
            packet: &pkt_pr,
            packet_sha: &sha_pr,
            contract_digest: &cdig,
            output: json!({"decision": "approve", "rationale": "ok"}),
        },
    )?;
    rev = run(
        "review",
        None,
        json!({
            "target_id": pid_r,
            "kind": "proposal",
            "decision": "approve",
            "reviewer": {"id": "rev-asg-c-pr", "attestation_id": "review-assignment:asg-c-pr"},
            "findings": {"statement": "ok"}
        }),
        rev,
        "rv-pr",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let adm_r = run("admit", Some(&pid_r), json!({}), rev, "adm-r")?;
    rev = adm_r["revision"].as_u64().ok_or("rev")?;
    let nid_r = adm_r["result"]["node_id"].as_str().ok_or("n")?.to_string();

    let p_d = run(
        "propose",
        None,
        build_proposal("analytic", "n-dep", claim_dep.clone(), Some(&nid_r), None),
        rev,
        "pr-d",
    )?;
    rev = p_d["revision"].as_u64().ok_or("rev")?;
    let pid_d = p_d["result"]["proposal_id"]
        .as_str()
        .ok_or("p")?
        .to_string();
    let pkt_pd = read("review-packet", Some(&pid_d))?;
    let sha_pd = pkt_pd["packet_sha256"].as_str().ok_or("s")?.to_string();
    attest_workspace_review(
        &ws,
        &mut ws_rev,
        &WsReviewSpec {
            asg_id: "asg-c-pd",
            run_id: "run-c-pd",
            target_id: &pid_d,
            review_role: "proposal",
            packet: &pkt_pd,
            packet_sha: &sha_pd,
            contract_digest: &cdig,
            output: json!({"decision": "approve", "rationale": "ok"}),
        },
    )?;
    rev = run(
        "review",
        None,
        json!({
            "target_id": pid_d,
            "kind": "proposal",
            "decision": "approve",
            "reviewer": {"id": "rev-asg-c-pd", "attestation_id": "review-assignment:asg-c-pd"},
            "findings": {"statement": "ok"}
        }),
        rev,
        "rv-pd",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let adm_d = run("admit", Some(&pid_d), json!({}), rev, "adm-d")?;
    rev = adm_d["revision"].as_u64().ok_or("rev")?;
    let nid_d = adm_d["result"]["node_id"].as_str().ok_or("n")?.to_string();

    // Accept dep (lean-kernel, cross-family route-openai).
    rev = run(
        "begin",
        Some(&nid_d),
        json!({"move": 1, "author_id": "author-1"}),
        rev,
        "b-d",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let (ev_d, ft_d) = write_step_evidence(
        &attack_root,
        "n-dep",
        "step-lean",
        "lean",
        "pass",
        ("Auxiliary lemma C_dep(n) holds for every n >= 1.", &[]),
        &verifier_dir,
    )?;
    let ck_d = run(
        "checkpoint",
        Some(&nid_d),
        json!({
            "kind": "proof",
            "obligation_id": "obligation-000002",
            "claim": claim_dep,
            "standard": "lean-kernel",
            "formal_target": ft_d,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [ev_d]
        }),
        rev,
        "ck-d",
    )?;
    rev = ck_d["revision"].as_u64().ok_or("rev")?;
    let cid_d = ck_d["result"]["checkpoint_id"]
        .as_str()
        .ok_or("c")?
        .to_string();
    let pkt_d = read("review-packet", Some(&cid_d))?;
    let sha_d = pkt_d["packet_sha256"].as_str().ok_or("s")?.to_string();
    attest_workspace_review(
        &ws,
        &mut ws_rev,
        &WsReviewSpec {
            asg_id: "asg-c-dep",
            run_id: "run-c-dep",
            target_id: &cid_d,
            review_role: "result",
            packet: &pkt_d,
            packet_sha: &sha_d,
            contract_digest: &cdig,
            output: json!({"decision": "approve", "rationale": "dep lean ok"}),
        },
    )?;
    rev = run(
        "review",
        None,
        json!({
            "target_id": cid_d,
            "kind": "result",
            "decision": "approve",
            "reviewer": {"id": "rev-asg-c-dep", "attestation_id": "review-assignment:asg-c-dep"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        rev,
        "rv-d",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let acc_d = run(
        "accept",
        Some(&cid_d),
        json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "lean-kernel",
            "dependency_ids": []
        }),
        rev,
        "acc-d",
    )?;
    rev = acc_d["revision"].as_u64().ok_or("rev")?;
    let aid_d = acc_d["result"]["acceptance_id"]
        .as_str()
        .ok_or("a")?
        .to_string();
    rev = run(
        "retreat",
        Some(&nid_d),
        json!({"criterion_id":"switch methods","reason": "root"}),
        rev,
        "ret-d",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Accept root (lean-kernel, depending on aid_d).
    rev = run(
        "begin",
        Some(&nid_r),
        json!({"move": 1, "author_id": "author-1"}),
        rev,
        "b-r",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let (ev_r, ft_r) = write_step_evidence(
        &attack_root,
        "n-root",
        "step-lean",
        "lean",
        "pass",
        (stmt, &[]),
        &verifier_dir,
    )?;
    let ck_r = run(
        "checkpoint",
        Some(&nid_r),
        json!({
            "kind": "proof",
            "obligation_id": "obligation-000001",
            "claim": claim_root,
            "standard": "lean-kernel",
            "formal_target": ft_r,
            "classification": "analytical",
            "dependency_ids": [aid_d],
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [ev_r]
        }),
        rev,
        "ck-r",
    )?;
    rev = ck_r["revision"].as_u64().ok_or("rev")?;
    let cid_r = ck_r["result"]["checkpoint_id"]
        .as_str()
        .ok_or("c")?
        .to_string();
    let pkt_r = read("review-packet", Some(&cid_r))?;
    let sha_r = pkt_r["packet_sha256"].as_str().ok_or("s")?.to_string();
    attest_workspace_review(
        &ws,
        &mut ws_rev,
        &WsReviewSpec {
            asg_id: "asg-c-root",
            run_id: "run-c-root",
            target_id: &cid_r,
            review_role: "result",
            packet: &pkt_r,
            packet_sha: &sha_r,
            contract_digest: &cdig,
            output: json!({"decision": "approve", "rationale": "root lean ok"}),
        },
    )?;
    rev = run(
        "review",
        None,
        json!({
            "target_id": cid_r,
            "kind": "result",
            "decision": "approve",
            "reviewer": {"id": "rev-asg-c-root", "attestation_id": "review-assignment:asg-c-root"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        rev,
        "rv-r",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let acc_r = run(
        "accept",
        Some(&cid_r),
        json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "lean-kernel",
            "dependency_ids": [aid_d]
        }),
        rev,
        "acc-r",
    )?;
    rev = acc_r["revision"].as_u64().ok_or("rev")?;
    let aid_r = acc_r["result"]["acceptance_id"]
        .as_str()
        .ok_or("a")?
        .to_string();

    let delivered = run(
        "deliver-attempt",
        None,
        json!({
            "workspace": ws.display().to_string(),
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        rev,
        "del-att-c",
    )?;
    let native_dig = delivered["result"]["native_attempt_digest"]
        .as_str()
        .ok_or("native_dig")?
        .to_string();

    // Seed a problem_value with a formally_checked auxiliary claim citing real delivered `aid_r`
    // (which transitively depends on `aid_d` -> `asg-c-dep`), plus test cross_family_attested
    // live assignment revalidation (clean -> contaminated -> author-family overlap)!
    let store = ResearchStore::open(&ws, false)?;
    let artifacts = store.build_artifact_store();
    let probe_art = artifacts.put_bytes(b"boundary check survived\n", "text/plain")?;
    let probe_ref = json!({
        "kind": "cas_artifact",
        "sha256": probe_art.sha256,
        "path": probe_art.path,
        "size": probe_art.size,
        "media_type": probe_art.media_type
    });
    let aux_formal = json!([{
        "id": "aux-root-formal",
        "statement": stmt,
        "strength_class": "strong_local",
        "weakest_sufficient": {"statement": stmt, "surplus_justification": null},
        "support_ref": {"kind": "result", "id": aid_r},
        "verification_standing": "formally_checked",
        "falsification_audit": {
            "reverse_direction_check": "Searched boundary cases for a counterexample.",
            "checks": [{"probe_kind": "boundary", "description": "b1", "artifact_ref": probe_ref, "result": "survived"}],
            "performer_independence": "independent_route",
            "outcome": "survived"
        }
    }]);

    let snap_clean = store.load_snapshot()?;
    validate_auxiliary_claims_in_verifier_dir(
        &aux_formal,
        &snap_clean,
        &artifacts,
        Some(&verifier_dir),
    )?;

    // Synthetic validator control (P2-2): production single-reviewer native acceptances retain
    // conservative `single_family_degraded` standing (supporting `formally_checked` when
    // Lean-verified). Clone the clean snapshot and inject `cross_family_attested` solely to test
    // live cross-family contamination and author-family overlap enforcement in `problem_v7`.
    let mut xf_native = snap_clean
        .get_record("native_attempt", &native_dig)
        .cloned()
        .ok_or("delivered native_attempt")?;
    if let Some(accs) = xf_native
        .get_mut("acceptances")
        .and_then(Value::as_array_mut)
    {
        for acc in accs {
            acc["independence_standing"] = json!("cross_family_attested");
        }
    }
    let mut xf_body = xf_native.as_object().cloned().ok_or("xf_body")?;
    xf_body.remove("provenance");
    xf_body.remove("recorded_at");
    xf_body.remove("recorded_revision");
    let xf_dig = compute_canonical_digest(&Value::Object(xf_body))?;
    let mut snap_xf_clean = snap_clean.clone();
    if let Some(m) = snap_xf_clean.records.get_mut("native_attempt") {
        let mut stored = m.remove(&native_dig).ok_or("stored native")?;
        stored.value = xf_native.clone();
        m.insert(xf_dig.clone(), stored);
    }
    if let Some(m) = snap_xf_clean.records.get_mut("native_attempt_current") {
        for rec in m.values_mut() {
            if rec.value["native_attempt_digest"].as_str() == Some(native_dig.as_str()) {
                rec.value["native_attempt_digest"] = json!(xf_dig);
            }
        }
    }
    for ev in &mut snap_xf_clean.events {
        if ev.operation == "native_math.deliver_attempt" {
            for ch in &mut ev.changes {
                if ch.kind == "native_attempt_current"
                    && ch.value["native_attempt_digest"].as_str() == Some(native_dig.as_str())
                {
                    ch.value["native_attempt_digest"] = json!(xf_dig);
                }
            }
        }
    }
    let aux_xf = json!([{
        "id": "aux-root-xf",
        "statement": stmt,
        "strength_class": "strong_local",
        "weakest_sufficient": {"statement": stmt, "surplus_justification": null},
        "support_ref": {"kind": "result", "id": aid_r},
        "verification_standing": "cross_family_attested",
        "falsification_audit": {
            "reverse_direction_check": "Searched boundary cases for a counterexample.",
            "checks": [{"probe_kind": "boundary", "description": "b1", "artifact_ref": probe_ref, "result": "survived"}],
            "performer_independence": "independent_route",
            "outcome": "survived"
        }
    }]);
    validate_auxiliary_claims_in_verifier_dir(
        &aux_xf,
        &snap_xf_clean,
        &artifacts,
        Some(&verifier_dir),
    )?;

    // If current statement author family overlaps live route-openai (`openai`), cross_family_attested MUST fail!
    let mut snap_xf_overlap = snap_xf_clean.clone();
    if let Some(stmt_rec) = snap_xf_overlap
        .records
        .get_mut("problem_statement")
        .and_then(|m| m.get_mut("stmt-1"))
    {
        stmt_rec.value["authoring_provenance"] =
            json!([{"model_family": "openai", "serving_provider": "openai"}]);
    }
    let err_overlap = validate_auxiliary_claims_in_verifier_dir(
        &aux_xf,
        &snap_xf_overlap,
        &artifacts,
        Some(&verifier_dir),
    )
    .err()
    .ok_or("overlapping live route family must fail cross_family_attested validation")?;
    assert!(
        err_overlap
            .to_string()
            .contains("cross_family_standing_conflict"),
        "expected cross_family_standing_conflict, got: {err_overlap}"
    );

    let mut cur_ws_rev = snap_clean.revision;
    cur_ws_rev = store.mutate("test.seed_val", json!({}), cur_ws_rev, "seed-val-c", |tx| {
        tx.put_record(
            "problem_value",
            "val-p0c",
            json!({
                "id": "val-p0c",
                "statement_id": "stmt-1",
                "auxiliary_claims": aux_formal
            }),
        )?;
        Ok(json!({}))
    })?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let ready_before = assess_problem_post_readiness_in_verifier_dir(&ws, Some(&verifier_dir))?;
    assert!(
        !ready_before["obligations"]
            .as_array()
            .ok_or("obs")?
            .iter()
            .any(|o| o["code"].as_str() == Some("problem_auxiliary_claims_stale")),
        "before contamination, auxiliary claims must not be stale: {ready_before}"
    );

    // Contaminate the DEPENDENCY acceptance's originating assignment (`asg-c-dep`) WITHOUT
    // delivering another native snapshot! Transitive live revalidation MUST invalidate `aid_r`!
    let ev_art = artifacts.put_bytes(b"prompt leak observed\n", "text/plain")?;
    cur_ws_rev = record_review_context_event(
        &ws,
        json!({
            "id": "ctx-contam-dep",
            "assignment_id": "asg-c-dep",
            "kind": "contamination",
            "source": "audit",
            "reason": "dependency referee saw author scratchpad",
            "evidence": [ev_art]
        }),
        cur_ws_rev,
        "ctx-contam-dep",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    let snap_contam = store.load_snapshot()?;
    let err_formal = validate_auxiliary_claims_in_verifier_dir(
        &aux_formal,
        &snap_contam,
        &artifacts,
        Some(&verifier_dir),
    )
    .err()
    .ok_or("contaminated dependency assignment must fail formally_checked validation")?;
    assert!(
        err_formal
            .to_string()
            .contains("native_review_assignment_unready"),
        "expected native_review_assignment_unready, got: {err_formal}"
    );
    let mut snap_xf_contam = snap_contam.clone();
    if let Some(rec) = snap_xf_contam
        .records
        .get_mut("native_attempt")
        .and_then(|m| m.get_mut(&native_dig))
    {
        rec.value = xf_native;
    }
    let err_xf = validate_auxiliary_claims_in_verifier_dir(
        &aux_xf,
        &snap_xf_contam,
        &artifacts,
        Some(&verifier_dir),
    )
    .err()
    .ok_or("contaminated dependency assignment must fail cross_family_attested validation")?;
    assert!(
        err_xf
            .to_string()
            .contains("native_review_assignment_unready"),
        "expected native_review_assignment_unready, got: {err_xf}"
    );

    // Readiness, decision("post"), AND ordinary export("--kind problem") MUST ALL reject stale standing!
    let ready_after = assess_problem_post_readiness_in_verifier_dir(&ws, Some(&verifier_dir))?;
    assert_eq!(ready_after["ready"], json!(false));
    assert!(
        ready_after["obligations"]
            .as_array()
            .ok_or("obs")?
            .iter()
            .any(|o| o["code"].as_str() == Some("problem_auxiliary_claims_stale")),
        "readiness must emit problem_auxiliary_claims_stale: {ready_after}"
    );
    let dec_err = record_problem_decision(
        &ws,
        json!({"id": "dec-p0c", "statement_id": "stmt-1", "action": "post", "reason": "attempt post"}),
        cur_ws_rev,
        "dec-p0c",
    )
    .err()
    .ok_or("post decision must fail on contaminated native review standing")?;
    assert!(
        dec_err
            .to_string()
            .contains("problem_auxiliary_claims_stale"),
        "expected problem_auxiliary_claims_stale in post decision, got: {dec_err}"
    );
    let export_dir = td.path().join("export-p0c");
    let exp_err = export_problem_bundle_with_kind(&ws, Some(&export_dir), "problem")
        .err()
        .ok_or("ordinary problem export must fail on contaminated native review standing")?;
    assert!(
        exp_err.to_string().contains("problem_not_ready_to_export")
            && exp_err
                .to_string()
                .contains("problem_auxiliary_claims_stale"),
        "expected problem_not_ready_to_export + problem_auxiliary_claims_stale, got: {exp_err}"
    );

    // --- P2-B: Explicit null identifier aliases on otherwise-valid claim-bound review outputs ---
    let cas_art = artifacts.put_bytes(b"cas-support-payload\n", "text/plain")?;
    let claim_stmt = "Every finite k-graph satisfies bound B(k).";
    let cas_claim = json!([{
        "id": "aux-null-test",
        "statement": claim_stmt,
        "strength_class": "strong_local",
        "weakest_sufficient": {"statement": claim_stmt, "surplus_justification": null},
        "support_ref": {
            "kind": "cas_artifact",
            "sha256": cas_art.sha256,
            "path": cas_art.path,
            "size": cas_art.size,
            "media_type": cas_art.media_type
        },
        "verification_standing": "cross_family_attested",
        "falsification_audit": {
            "reverse_direction_check": "Searched boundary cases for a counterexample.",
            "checks": [{"probe_kind": "boundary", "description": "b1", "artifact_ref": probe_ref, "result": "survived"}],
            "performer_independence": "independent_route",
            "outcome": "survived"
        }
    }]);
    let base_valid_output = json!({
        "decision": "approve",
        "blocking_objections": [],
        "claims": [{
            "claim_id": "aux-null-test",
            "decision": "approve",
            "blocking_objections": [],
            "statement": claim_stmt,
            "support_ref": {"kind": "cas_artifact", "sha256": cas_art.sha256}
        }]
    });
    let mut null_mutations: Vec<(&str, Value)> = Vec::new();
    let mut m1 = base_valid_output.clone();
    m1["claims"][0]["auxiliary_claim_id"] = Value::Null;
    null_mutations.push(("auxiliary_claim_id_null", m1));
    let mut m2 = base_valid_output.clone();
    m2["claims"][0]["claim_id"] = Value::Null;
    m2["claims"][0]["auxiliary_claim_id"] = json!("aux-null-test");
    null_mutations.push(("claim_id_null_with_alias", m2));
    let mut m3 = base_valid_output.clone();
    m3["claims"][0]["verdict"] = Value::Null;
    null_mutations.push(("verdict_null", m3));
    let mut m4 = base_valid_output.clone();
    m4["claims"][0]["statement_digest"] = Value::Null;
    null_mutations.push(("statement_digest_null", m4));
    let mut m5 = base_valid_output.clone();
    m5["claims"][0]["support_ref"]["artifact_sha256"] = Value::Null;
    null_mutations.push(("support_ref_artifact_sha256_null", m5));

    for (idx, (label, bad_out)) in null_mutations.into_iter().enumerate() {
        let sub_td = tempdir()?;
        let sub_ws = sub_td.path().join("ws");
        let mut sub_rev = init_problem_with_openai_route(&sub_ws, stmt)?;
        let sub_store = ResearchStore::open(&sub_ws, false)?;
        let sub_arts = sub_store.build_artifact_store();
        let _ = sub_arts.put_bytes(b"cas-support-payload\n", "text/plain")?;
        let _ = sub_arts.put_bytes(b"boundary check survived\n", "text/plain")?;
        let out_ref = sub_arts.put_bytes(
            encode_canonical_json(&bad_out)?.as_bytes(),
            "application/json",
        )?;
        let asg_id = format!("asg-null-{idx}");
        sub_rev = create_review_assignment(
            &sub_ws,
            json!({
                "id": asg_id,
                "dossier_id": "stmt-1",
                "role": "result",
                "route_id": "route-openai",
                "reviewer_id": "rev-null",
                "author_id": "author-1",
                "context": {"claim_id": "aux-null-test"}
            }),
            sub_rev,
            &format!("a-null-{idx}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let _ = record_review_run(
            &sub_ws,
            json!({
                "id": format!("run-null-{idx}"),
                "assignment_id": asg_id,
                "status": "completed",
                "output": out_ref,
                "usage": {},
                "context_evidence": build_verified_context_evidence()
            }),
            sub_rev,
            &format!("r-null-{idx}"),
        )?;
        let sub_snap = sub_store.load_snapshot()?;
        assert!(
            validate_auxiliary_claims(&cas_claim, &sub_snap, &sub_arts).is_err(),
            "explicit null alias '{label}' must be rejected"
        );
    }

    // Positive control without null aliases succeeds!
    let ok_td = tempdir()?;
    let ok_ws = ok_td.path().join("ws");
    let mut ok_rev = init_problem_with_openai_route(&ok_ws, stmt)?;
    let ok_store = ResearchStore::open(&ok_ws, false)?;
    let ok_arts = ok_store.build_artifact_store();
    let _ = ok_arts.put_bytes(b"cas-support-payload\n", "text/plain")?;
    let _ = ok_arts.put_bytes(b"boundary check survived\n", "text/plain")?;
    let ok_out_ref = ok_arts.put_bytes(
        encode_canonical_json(&base_valid_output)?.as_bytes(),
        "application/json",
    )?;
    ok_rev = create_review_assignment(
        &ok_ws,
        json!({
            "id": "asg-null-ok",
            "dossier_id": "stmt-1",
            "role": "result",
            "route_id": "route-openai",
            "reviewer_id": "rev-null-ok",
            "author_id": "author-1",
            "context": {"claim_id": "aux-null-test"}
        }),
        ok_rev,
        "a-null-ok",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let _ = record_review_run(
        &ok_ws,
        json!({
            "id": "run-null-ok",
            "assignment_id": "asg-null-ok",
            "status": "completed",
            "output": ok_out_ref,
            "usage": {},
            "context_evidence": build_verified_context_evidence()
        }),
        ok_rev,
        "r-null-ok",
    )?;
    let ok_snap = ok_store.load_snapshot()?;
    validate_auxiliary_claims(&cas_claim, &ok_snap, &ok_arts)?;
    Ok(())
}

// =========================================================================
// 4. P1-A: Strict declared measurement keys, typed metrics collection,
//    present-but-null flag rejection, and meaningful structured evidence.
// =========================================================================
#[test]
fn round9_p1_a_strict_measurements_null_flags_and_structured_evidence() -> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws");
    let _ = init_study_workspace(&ws, "r9-p1a", None)?;
    let store = ResearchStore::open(&ws, false)?;
    let mut rev = store.load_snapshot()?.revision;

    let rejected_cases = [
        ("revision_only", json!({"revision": 3})),
        ("retry_count_only", json!({"retry_count": 2})),
        ("id_only", json!({"id": 42})),
        ("duration_only", json!({"duration_s": 0.4})),
        ("ok_null_with_metric", json!({"ok": null, "metric": 1.0})),
        ("failed_null_with_ok", json!({"failed": null, "ok": true})),
        (
            "status_null_with_metric",
            json!({"status": null, "metric": 1.0}),
        ),
        (
            "exit_code_null_with_metric",
            json!({"exit_code": null, "metric": 1.0}),
        ),
        ("empty_metrics_obj", json!({"metrics": {}})),
        ("metrics_non_numeric", json!({"metrics": {"acc": "high"}})),
        (
            "structured_dummy_object",
            json!({"statement": "S", "evidence": [{"foo": "bar"}]}),
        ),
        (
            "structured_kind_without_binding",
            json!({"statement": "S", "evidence": [{"kind": "result"}]}),
        ),
        (
            "structured_nested_negative_flag",
            json!({"statement": "S", "evidence": [{"kind": "result", "value": 0.9, "ok": false}]}),
        ),
    ];

    for (idx, (label, res_obj)) in rejected_cases.iter().enumerate() {
        let cid = format!("cyc-bad-{idx}");
        let eid = format!("er-bad-{idx}");
        let aid = format!("asmt-bad-{idx}");
        rev = record_cycle(
            &ws,
            json!({"id": cid, "hypothesis": "H"}),
            rev,
            &format!("c-{idx}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = record_execution_result(
            &ws,
            json!({"id": eid, "cycle_id": cid, "status": "completed", "exit_code": 0, "ok": true, "origin": {"kind": "imported"}}),
            rev,
            &format!("e-{idx}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = record_cycle_assessment(
            &ws,
            json!({"id": aid, "cycle_id": cid, "disposition": "supported", "execution_ids": [eid], "result": res_obj}),
            rev,
            &format!("a-{idx}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let err = record_checkpoint(
            &ws,
            json!({"id": format!("cp-bad-{idx}"), "cycle_id": cid, "status": "valid", "assessment_id": aid}),
            rev,
            &format!("cp-{idx}"),
        )
        .err()
        .ok_or_else(|| format!("case '{label}' must be rejected"))?;
        assert!(
            err.to_string()
                .contains("checkpoint_assessment_not_positive"),
            "unexpected error for '{label}': {err}"
        );
    }

    let ok_out_ref = store
        .build_artifact_store()
        .put_bytes(b"{\"metric\":0.94}\n", "application/json")?;
    let accepted_cases = [
        ("declared_accuracy", json!({"accuracy": 0.94})),
        (
            "typed_metrics",
            json!({"metrics": {"f1": 0.91, "auc": 0.96}}),
        ),
        (
            "structured_meaningful_evidence",
            json!({
                "statement": "Accuracy increased by 3.2 points.",
                "evidence": [{
                    "kind": "result",
                    "execution_id": "er-ok-2",
                    "output_id": "metrics",
                    "artifact": ok_out_ref,
                    "locator": {"kind": "json", "pointer": "/metric", "value": 0.94}
                }]
            }),
        ),
    ];
    for (idx, (label, res_obj)) in accepted_cases.iter().enumerate() {
        let cid = format!("cyc-ok-{idx}");
        let eid = format!("er-ok-{idx}");
        let aid = format!("asmt-ok-{idx}");
        rev = record_cycle(
            &ws,
            json!({"id": cid, "hypothesis": "H"}),
            rev,
            &format!("co-{idx}"),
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
            exec_payload["outputs"] = json!({"metrics": ok_out_ref});
        }
        rev = record_execution_result(&ws, exec_payload, rev, &format!("eo-{idx}"))?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = record_cycle_assessment(
            &ws,
            json!({"id": aid, "cycle_id": cid, "disposition": "supported", "execution_ids": [eid], "result": res_obj}),
            rev,
            &format!("ao-{idx}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = record_checkpoint(
            &ws,
            json!({"id": format!("cp-ok-{idx}"), "cycle_id": cid, "status": "valid", "assessment_id": aid}),
            rev,
            &format!("cpo-{idx}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let _ = label;
    }
    Ok(())
}

// =========================================================================
// 5. P1-B, P1-H, P2-C: Publication-boundary dirfd replacement & target race
//    test, sticky early stream overflow prompt partial termination, and
//    conservative default for missing/unknown launch_supervision.
// =========================================================================
#[tokio::test]
async fn round9_p1_b_p1_h_p2_c_dirfd_publication_overflow_and_supervision() -> TestResult {
    // --- P1-B: Coordinated directory replacement & pre-existing target race at publication boundary ---
    {
        let td = tempdir()?;
        let ws_src = td.path().join("ws-src");
        let _ = init_study_workspace(&ws_src, "r9-p1b-src", None)?;
        let st_src = ResearchStore::open(&ws_src, false)?;
        let rev_src = record_cycle(
            &ws_src,
            json!({"id": "cyc-1", "hypothesis": "H"}),
            st_src.load_snapshot()?.revision,
            "c1",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        fs::create_dir_all(ws_src.join("experiment"))?;
        write_atomic_bytes(
            &ws_src.join("experiment/ok.py"),
            b"import json\nprint(json.dumps({'metric': 5.0}))\n",
            false,
        )?;
        let _ = bind_experiment_run(
            &ws_src,
            &RunBindingInput {
                admission_id: "adm-p1b".into(),
                cycle_id: "cyc-1".into(),
                script: "ok.py".into(),
                backend: "local".into(),
                timeout_seconds: 15.0,
                seed: Some(1),
                inputs: vec![],
                declared_outputs: vec![],
                metric_output: None,
                interpreter: Some("python3".into()),
            },
            rev_src,
            "bind-p1b",
        )?;
        let sum = run_admitted_experiment(
            &ws_src,
            &RunExperimentOptions {
                script: "ok.py".into(),
                backend: "local".into(),
                timeout_seconds: 15.0,
                seed: Some(1),
                admission_id: "adm-p1b".into(),
                expected_revision: None,
                request_id: "run-p1b".into(),
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            },
        )
        .await?;
        let run_id = sum["run_id"].as_str().ok_or("run_id")?.to_string();
        let src_run_dir = ws_src.join("research/runs").join(&run_id);
        let snap_src = st_src.load_snapshot()?;
        let src_adm = snap_src
            .get_record("execution_admission", "adm-p1b")
            .cloned()
            .ok_or("admission")?;
        let src_bind = snap_src
            .get_record("execution_binding", "adm-p1b")
            .cloned()
            .ok_or("binding")?;
        let mut sealed_pre = snap_src
            .get_record("execution_prelaunch", "adm-p1b")
            .cloned()
            .ok_or("prelaunch")?;
        sealed_pre["status"] = json!("terminal_sealed");
        if let Some(obj) = sealed_pre.as_object_mut() {
            obj.remove("execution_id");
        }
        let arts_src = st_src.build_artifact_store();
        let receipt_ref: ArtifactRef =
            serde_json::from_value(sealed_pre["terminal_receipt"].clone())?;
        let receipt_bytes = arts_src.read_verified(&receipt_ref)?;
        let log_ref: ArtifactRef = serde_json::from_value(sum["log_artifact"].clone())?;
        let log_bytes = arts_src.read_verified(&log_ref)?;

        let src_req_id = sealed_pre["request_id"]
            .as_str()
            .ok_or("req_id")?
            .to_string();
        let mut src_req_claim = snap_src
            .get_record("execution_request_claim", &src_req_id)
            .ok_or("req_claim")?
            .clone();
        src_req_claim["status"] = json!("active");

        // Helper to seed a clean recovery workspace missing terminal.json & summary.json.
        let seed_recovery_ws = |dir: &Path| -> Result<u64, Box<dyn Error>> {
            let _ = init_study_workspace(dir, "r9-p1b-rec", None)?;
            let st = ResearchStore::open(dir, false)?;
            let arts = st.build_artifact_store();
            let _ = arts.put_bytes(&receipt_bytes, &receipt_ref.media_type)?;
            let _ = arts.put_bytes(&log_bytes, &log_ref.media_type)?;
            let rdir = dir.join("research/runs").join(&run_id);
            fs::create_dir_all(rdir.join("work"))?;
            for fname in ["config.json", "stdout", "stderr", "spawn.json"] {
                if src_run_dir.join(fname).is_file() {
                    fs::copy(src_run_dir.join(fname), rdir.join(fname))?;
                }
            }
            let _ = st.mutate_serialized("execution.prelaunch", json!({}), "pl-s", |tx, _| {
                tx.put_record("execution_admission", "adm-p1b", src_adm.clone())?;
                tx.put_record("execution_binding", "adm-p1b", src_bind.clone())?;
                tx.put_record(
                    "execution_request_claim",
                    &src_req_id,
                    src_req_claim.clone(),
                )?;
                tx.put_record("execution_prelaunch", "adm-p1b", sealed_pre.clone())?;
                Ok(json!({}))
            })?;
            let rev = st.mutate_serialized("test.seed", json!({}), "s", |tx, _| {
                tx.put_record("execution_prelaunch", "adm-p1b", sealed_pre.clone())?;
                Ok(json!({}))
            })?["revision"]
                .as_u64()
                .ok_or("rev")?;
            Ok(rev)
        };

        // Case 1: Swap the run directory right at the publication boundary (after temp staging,
        // before linkat!). Neither moved original nor replacement may receive terminal.json or temp files!
        let ws_swap = td.path().join("ws-swap");
        let rev_swap = seed_recovery_ws(&ws_swap)?;
        let orig_run_dir = ws_swap.join("research/runs").join(&run_id);
        let moved_run_dir = ws_swap
            .join("research/runs")
            .join(format!("{run_id}.moved"));
        let swapped = AtomicBool::new(false);
        let hook_swap = |fname: &str| -> exactory_core::error::CoreResult<()> {
            if fname == "terminal.json" && !swapped.swap(true, Ordering::SeqCst) {
                fs::rename(&orig_run_dir, &moved_run_dir)
                    .map_err(|e| exactory_core::error::CoreError::format_io(&orig_run_dir, e))?;
                fs::create_dir(&orig_run_dir)
                    .map_err(|e| exactory_core::error::CoreError::format_io(&orig_run_dir, e))?;
            }
            Ok(())
        };
        let swap_err = reconcile_experiment_run_with_publish_hook(
            &ws_swap,
            json!({"admission_id": "adm-p1b"}),
            rev_swap,
            "rec-swap",
            Some(&hook_swap),
        )
        .err()
        .ok_or("directory replacement at publication boundary must fail")?;
        assert!(
            swap_err.to_string().contains("unsafe_run_directory"),
            "expected unsafe_run_directory, got: {swap_err}"
        );
        assert!(swapped.load(Ordering::SeqCst), "swap hook must have fired");
        for dir in [&moved_run_dir, &orig_run_dir] {
            assert!(
                !dir.join("terminal.json").exists(),
                "terminal.json must not be published into {}",
                dir.display()
            );
            assert!(
                !dir.join("summary.json").exists(),
                "summary.json must not be published into {}",
                dir.display()
            );
            for entry in fs::read_dir(dir)? {
                let name = entry?.file_name().to_string_lossy().to_string();
                assert!(
                    !name.contains(".recover.tmp"),
                    "leaked temp file '{name}' in {}",
                    dir.display()
                );
            }
        }

        // Case 2: Place a pre-existing target file right before linkat for summary.json!
        // linkat MUST refuse overwrite without modifying existing bytes or leaking temp files.
        let ws_race = td.path().join("ws-race");
        let rev_race = seed_recovery_ws(&ws_race)?;
        let race_run_dir = ws_race.join("research/runs").join(&run_id);
        let planted = AtomicBool::new(false);
        let hook_race = |fname: &str| -> exactory_core::error::CoreResult<()> {
            if fname == "summary.json" && !planted.swap(true, Ordering::SeqCst) {
                fs::write(race_run_dir.join("summary.json"), b"preexisting-sentinel")
                    .map_err(|e| exactory_core::error::CoreError::format_io(&race_run_dir, e))?;
            }
            Ok(())
        };
        let race_err = reconcile_experiment_run_with_publish_hook(
            &ws_race,
            json!({"admission_id": "adm-p1b"}),
            rev_race,
            "rec-race",
            Some(&hook_race),
        )
        .err()
        .ok_or("pre-existing summary.json at publication boundary must fail")?;
        assert!(
            race_err.to_string().contains("exists")
                || race_err.to_string().contains("AlreadyExists"),
            "expected AlreadyExists error, got: {race_err}"
        );
        assert_eq!(
            fs::read(race_run_dir.join("summary.json"))?,
            b"preexisting-sentinel"
        );
        for entry in fs::read_dir(&race_run_dir)? {
            let name = entry?.file_name().to_string_lossy().to_string();
            assert!(
                !name.contains(".recover.tmp"),
                "leaked temp file after linkat conflict: {name}"
            );
        }
    }

    // --- P1-H: Immediate high-volume output followed by long-running child terminates promptly as `partial` ---
    {
        let td = tempdir()?;
        let ws = td.path().join("ws-overflow");
        let _ = init_study_workspace(&ws, "r9-p1h", None)?;
        let st = ResearchStore::open(&ws, false)?;
        let rev = record_cycle(
            &ws,
            json!({"id": "cyc-1", "hypothesis": "H"}),
            st.load_snapshot()?.revision,
            "c1",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        fs::create_dir_all(ws.join("experiment"))?;
        write_atomic_bytes(
            &ws.join("experiment/burst_sleep.py"),
            b"import sys, time\nsys.stdout.write('X' * 65536)\nsys.stdout.flush()\ntime.sleep(30)\n",
            false,
        )?;
        let _ = bind_experiment_run(
            &ws,
            &RunBindingInput {
                admission_id: "adm-overflow".into(),
                cycle_id: "cyc-1".into(),
                script: "burst_sleep.py".into(),
                backend: "local".into(),
                timeout_seconds: 15.0,
                seed: Some(1),
                inputs: vec![],
                declared_outputs: vec![],
                metric_output: None,
                interpreter: Some("python3".into()),
            },
            rev,
            "bind-ov",
        )?;
        let t0 = Instant::now();
        let sum = run_admitted_experiment(
            &ws,
            &RunExperimentOptions {
                script: "burst_sleep.py".into(),
                backend: "local".into(),
                timeout_seconds: 15.0,
                seed: Some(1),
                admission_id: "adm-overflow".into(),
                expected_revision: None,
                request_id: "run-ov".into(),
                stream_limit_bytes: 1024,
            },
        )
        .await?;
        let elapsed = t0.elapsed().as_secs_f64();
        assert_eq!(sum["status"], json!("partial"));
        assert!(
            elapsed < 6.0,
            "early stream overflow must terminate promptly rather than waiting for 15s timeout (elapsed={elapsed:.2}s)"
        );
    }

    // --- P2-C: Missing, null, wrongly-typed, or unknown launch_supervision stays conservatively "spawned" ---
    {
        let td = tempdir()?;
        let ws = td.path().join("ws-sup");
        let _ = init_study_workspace(&ws, "r9-p2c", None)?;
        let st = ResearchStore::open(&ws, false)?;
        let mut rev = st.load_snapshot()?.revision;
        let cases: [(&str, Option<Value>); 4] = [
            ("adm-missing-sup", None),
            ("adm-null-sup", Some(Value::Null)),
            ("adm-int-sup", Some(json!(123))),
            ("adm-unknown-sup", Some(json!("custom_gate"))),
        ];
        for (idx, (adm_id, sup_val)) in cases.iter().enumerate() {
            let run_id = format!("run-sup-{idx}");
            let rdir = ws.join("research/runs").join(&run_id);
            fs::create_dir_all(rdir.join("work"))?;
            write_atomic_bytes(&rdir.join("stdout"), b"", false)?;
            let sup_bind_base = json!({
                "admission_id": adm_id,
                "cycle_id": "cyc-sup",
                "script": "experiment/code/sup.py",
                "backend": "local",
                "layout_version": 2
            });
            let sup_bind_dig = compute_canonical_digest(&sup_bind_base)?;
            let mut sup_bind_rec = sup_bind_base;
            sup_bind_rec["id"] = json!(adm_id);
            sup_bind_rec["binding_digest"] = json!(sup_bind_dig);
            let sup_req_id = format!("req-sup-{idx}");
            let sup_inv = "b".repeat(64);
            let mut pre = json!({
                "id": adm_id,
                "admission_id": adm_id,
                "cycle_id": "cyc-sup",
                "binding_digest": sup_bind_dig,
                "run_id": run_id,
                "generation_id": format!("gen-{idx}"),
                "request_id": sup_req_id,
                "invocation_digest": sup_inv,
                "protocol_version": 2,
                "status": "claimed"
            });
            if let Some(sv) = sup_val {
                pre["launch_supervision"] = sv.clone();
            }
            rev = st.mutate(
                "test.seed_sup",
                json!({}),
                rev,
                &format!("sup-{idx}"),
                |tx| {
                    tx.put_record(
                        "execution_admission",
                        adm_id,
                        json!({
                            "id": adm_id,
                            "admission_id": adm_id,
                            "cycle_id": "cyc-sup",
                            "script": "experiment/code/sup.py",
                            "backend": "local",
                            "binding_digest": sup_bind_dig
                        }),
                    )?;
                    tx.put_record("execution_binding", adm_id, sup_bind_rec)?;
                    tx.put_record(
                        "execution_request_claim",
                        &sup_req_id,
                        json!({
                            "id": sup_req_id,
                            "request_id": sup_req_id,
                            "admission_id": adm_id,
                            "generation_id": format!("gen-{idx}"),
                            "invocation_digest": sup_inv,
                            "status": "active"
                        }),
                    )?;
                    tx.put_record("execution_prelaunch", adm_id, pre)?;
                    Ok(json!({}))
                },
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
            let prev = preview_reconcile_experiment_run(
                &ws,
                json!({"admission_id": adm_id}),
                rev,
                &format!("__check_sup_{idx}"),
            )?;
            assert_eq!(
                prev["preview"]["status"],
                json!("recovery_required"),
                "case {adm_id} must stay conservative"
            );
            assert_eq!(
                prev["preview"]["interrupted_stage"],
                json!("spawned"),
                "case {adm_id} must classify as spawned"
            );
        }
    }
    Ok(())
}

// =========================================================================
// 6. P1-E, P1-F, P1-G: Colab verified script membership & exclusive workspace,
//    centralized sealed probe artifact refusal across all execution paths,
//    and preplan probe identifier normalization.
// =========================================================================
#[tokio::test]
async fn round9_p1_e_p1_f_p1_g_colab_script_sealed_artifacts_and_probe_ids() -> TestResult {
    // --- P1-E: Colab missing script in config.files & pre-existing work dir refused BEFORE STARTED ---
    {
        let td = tempdir()?;
        let sync_root = td.path().join("sync");
        let job_id = "job-missing-script";
        let job_dir = sync_root.join("jobs").join(job_id);
        fs::create_dir_all(&job_dir)?;
        let data_bytes = b"hello\n";
        write_atomic_bytes(&job_dir.join("data.txt"), data_bytes, false)?;
        let config = json!({
            "script": "run.py",
            "interpreter": "python3",
            "timeout_seconds": 10.0,
            "files": [{"path": "data.txt", "sha256": compute_sha256_hex(data_bytes)}]
        });
        let config_sha = compute_canonical_digest(&config)?;
        let job_doc = json!({
            "schema_version": 2,
            "job_id": job_id,
            "admission_id": "adm-colab-1",
            "config": config,
            "config_sha256": config_sha
        });
        let job_sha = compute_canonical_digest(&job_doc)?;
        write_atomic_bytes(
            &job_dir.join("job.json"),
            encode_canonical_json(&job_doc)?.as_bytes(),
            false,
        )?;
        write_atomic_bytes(&job_dir.join("READY"), job_sha.as_bytes(), false)?;

        // Run first poll to generate PROCESSED (containing worker_nonce and worker), then release with GO-{nonce}.
        let _ = serve_colab_once(&sync_root, DEFAULT_STREAM_LIMIT_BYTES).await?;
        let proc_doc: Value = serde_json::from_slice(&fs::read(job_dir.join("PROCESSED"))?)?;
        let nonce = proc_doc["worker_nonce"]
            .as_str()
            .ok_or("missing worker_nonce in PROCESSED")?
            .to_string();
        let go_doc = json!({
            "admission_id": "adm-colab-1",
            "job_sha256": job_sha,
            "worker": proc_doc
        });
        write_atomic_bytes(
            &job_dir.join(format!("GO-{nonce}")),
            encode_canonical_json(&go_doc)?.as_bytes(),
            false,
        )?;

        // Even if an attacker pre-populates _work/{job_id}/{nonce}/work/run.py, Colab MUST refuse
        // with colab_script_unverified BEFORE writing STARTED-{nonce}!
        let pre_work = sync_root
            .join("_work")
            .join(job_id)
            .join(&nonce)
            .join("work");
        fs::create_dir_all(&pre_work)?;
        write_atomic_bytes(&pre_work.join("run.py"), b"print('unverified!')\n", false)?;

        let scan_unver = serve_colab_once(&sync_root, DEFAULT_STREAM_LIMIT_BYTES).await?;
        assert!(
            scan_unver.executed.is_none(),
            "colab job omitting script from config.files must not execute"
        );
        assert!(
            scan_unver.skipped_errors.iter().any(|e| {
                e["job_id"] == json!(job_id)
                    && e["error"]
                        .as_str()
                        .is_some_and(|m| m.contains("colab_script_unverified"))
            }),
            "expected colab_script_unverified in skipped_errors, got: {:?}",
            scan_unver.skipped_errors
        );
        assert!(
            !job_dir.join(format!("STARTED-{nonce}")).exists(),
            "STARTED marker must not be written when manifest validation fails"
        );

        // Also verify pre-existing _work/{job_id}/{nonce} with a valid script manifest fails
        // with colab_workspace_exists BEFORE writing STARTED-{nonce}!
        let job_id2 = "job-existing-work";
        let job_dir2 = sync_root.join("jobs").join(job_id2);
        fs::create_dir_all(&job_dir2)?;
        let script_bytes = b"import json\nprint(json.dumps({'metric': 1.0}))\n";
        write_atomic_bytes(&job_dir2.join("run.py"), script_bytes, false)?;
        let cfg2 = json!({
            "script": "run.py",
            "interpreter": "python3",
            "timeout_seconds": 10.0,
            "files": [{"path": "run.py", "sha256": compute_sha256_hex(script_bytes)}]
        });
        let jdoc2 = json!({
            "schema_version": 2,
            "job_id": job_id2,
            "admission_id": "adm-colab-2",
            "config": cfg2,
            "config_sha256": compute_canonical_digest(&cfg2)?
        });
        let jsha2 = compute_canonical_digest(&jdoc2)?;
        write_atomic_bytes(
            &job_dir2.join("job.json"),
            encode_canonical_json(&jdoc2)?.as_bytes(),
            false,
        )?;
        write_atomic_bytes(&job_dir2.join("READY"), jsha2.as_bytes(), false)?;
        // Remove the first failing job so serve_colab_once processes job_id2 cleanly.
        fs::remove_dir_all(&job_dir)?;
        let _ = serve_colab_once(&sync_root, DEFAULT_STREAM_LIMIT_BYTES).await?;
        let proc_doc2: Value = serde_json::from_slice(&fs::read(job_dir2.join("PROCESSED"))?)?;
        let nonce2 = proc_doc2["worker_nonce"]
            .as_str()
            .ok_or("missing worker_nonce in PROCESSED 2")?
            .to_string();
        write_atomic_bytes(
            &job_dir2.join(format!("GO-{nonce2}")),
            encode_canonical_json(&json!({
                "admission_id": "adm-colab-2",
                "job_sha256": jsha2,
                "worker": proc_doc2
            }))?
            .as_bytes(),
            false,
        )?;
        fs::create_dir_all(sync_root.join("_work").join(job_id2).join(&nonce2))?;
        let scan_exists = serve_colab_once(&sync_root, DEFAULT_STREAM_LIMIT_BYTES).await?;
        assert!(
            scan_exists.executed.is_none(),
            "pre-existing colab _work/{job_id2}/{nonce2} must not execute"
        );
        assert!(
            scan_exists.skipped_errors.iter().any(|e| {
                e["job_id"] == json!(job_id2)
                    && e["classification"] == json!("orphaned_reservation")
                    && e["error"]
                        .as_str()
                        .is_some_and(|m| m.contains("colab_workspace_orphaned_reservation"))
            }),
            "expected colab_workspace_orphaned_reservation, got: {:?}",
            scan_exists.skipped_errors
        );
        assert!(
            !job_dir2.join(format!("STARTED-{nonce2}")).exists(),
            "STARTED marker must not be written when workspace already exists"
        );
    }

    // --- P1-F & P1-G: Sealed probe artifact refusal + preplan probe identifier normalization ---
    {
        let td = tempdir()?;
        let ws = td.path().join("ws-sealed");
        let _ = init_study_workspace(&ws, "r9-sealed", None)?;
        let store = ResearchStore::open(&ws, false)?;
        let arts = store.build_artifact_store();
        let sealed_ref = arts.put_sealed(b"top-secret-probe-output\n", "text/plain")?;
        let sealed_abs = ws.join(&sealed_ref.path);
        fs::create_dir_all(ws.join("experiment"))?;
        write_atomic_bytes(
            &ws.join("experiment/ok.py"),
            b"import json\nprint(json.dumps({'metric': 1.0}))\n",
            false,
        )?;
        let mut rev = store.load_snapshot()?.revision;
        rev = record_cycle(&ws, json!({"id": "cyc-1", "hypothesis": "H"}), rev, "c1")?["revision"]
            .as_u64()
            .ok_or("rev")?;

        // (1) record_execution_admission refuses sealed path (both string and object {path, sha256})!
        let adm_err_str = record_execution_admission(
            &ws,
            json!({"id": "adm-s1", "cycle_id": "cyc-1", "script": "experiment/ok.py", "backend": "local", "inputs": [sealed_ref.path]}),
            rev,
            "adm-s1",
        )
        .err()
        .ok_or("string sealed path in admission must fail")?;
        assert!(adm_err_str.to_string().contains("artifact_sealed"));

        let adm_err_obj = record_execution_admission(
            &ws,
            json!({
                "id": "adm-s2",
                "cycle_id": "cyc-1",
                "script": "experiment/ok.py",
                "backend": "local",
                "inputs": [{"path": sealed_ref.path, "sha256": sealed_ref.sha256}]
            }),
            rev,
            "adm-s2",
        )
        .err()
        .ok_or("object sealed path in admission must fail")?;
        assert!(adm_err_obj.to_string().contains("artifact_sealed"));

        // (2) bind_experiment_run refuses sealed path in inputs!
        let bind_err = bind_experiment_run(
            &ws,
            &RunBindingInput {
                admission_id: "adm-s3".into(),
                cycle_id: "cyc-1".into(),
                script: "ok.py".into(),
                backend: "local".into(),
                timeout_seconds: 10.0,
                seed: Some(1),
                inputs: vec![sealed_ref.path.clone()],
                declared_outputs: vec![],
                metric_output: None,
                interpreter: Some("python3".into()),
            },
            rev,
            "bind-s3",
        )
        .err()
        .ok_or("bind_experiment_run with sealed input must fail")?;
        assert!(bind_err.to_string().contains("artifact_sealed"));

        // (3) run_admitted_experiment refuses a pre-seeded binding pointing at a sealed artifact!
        let prog_sha = compute_sha256_hex(b"import json\nprint(json.dumps({'metric': 1.0}))\n");
        let bad_bind_core = json!({
            "admission_id": "adm-s4",
            "cycle_id": "cyc-1",
            "script": "ok.py",
            "backend": "local",
            "timeout_seconds": 10.0,
            "seed": 1,
            "inputs": [sealed_ref.path],
            "declared_outputs": [],
            "metric_output": null,
            "interpreter": "python3",
            "program_sha256": prog_sha
        });
        let bad_bind_dig = compute_canonical_digest(&bad_bind_core)?;
        let mut bad_bind = bad_bind_core;
        bad_bind["id"] = json!("adm-s4");
        bad_bind["binding_digest"] = json!(bad_bind_dig);
        rev = store.mutate("test.seed_sealed_bind", json!({}), rev, "sb4", |tx| {
            tx.put_record("execution_binding", "adm-s4", bad_bind)?;
            Ok(json!({}))
        })?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let run_sealed_err = run_admitted_experiment(
            &ws,
            &RunExperimentOptions {
                script: "ok.py".into(),
                backend: "local".into(),
                timeout_seconds: 10.0,
                seed: Some(1),
                admission_id: "adm-s4".into(),
                expected_revision: None,
                request_id: "run-s4".into(),
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            },
        )
        .await
        .err()
        .ok_or("run_admitted_experiment staging sealed input must fail")?;
        assert!(run_sealed_err.to_string().contains("artifact_sealed"));

        // (4) run_exploratory_probe refuses sealed artifact as input OR script!
        let probe_script = td.path().join("probe.py");
        write_atomic_bytes(&probe_script, b"print('hi')\n", false)?;
        let probe_in_err = run_exploratory_probe(
            &ws,
            &ProbeOptions {
                id: "probe-sealed-in".into(),
                question: "Read sealed artifact?".into(),
                script: probe_script.clone(),
                inputs: vec![sealed_abs.clone()],
                output_dir: ".".into(),
                timeout_seconds: 10.0,
                observation: "test".into(),
                cycle_id: None,
                program_path: None,
                read_outputs: vec![],
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            },
        )
        .await
        .err()
        .ok_or("probe reading sealed input must fail")?;
        assert!(probe_in_err.to_string().contains("artifact_sealed"));

        let probe_sc_err = run_exploratory_probe(
            &ws,
            &ProbeOptions {
                id: "probe-sealed-sc".into(),
                question: "Run sealed artifact as script?".into(),
                script: sealed_abs,
                inputs: vec![],
                output_dir: ".".into(),
                timeout_seconds: 10.0,
                observation: "test".into(),
                cycle_id: None,
                program_path: None,
                read_outputs: vec![],
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            },
        )
        .await
        .err()
        .ok_or("probe running sealed artifact as script must fail")?;
        assert!(probe_sc_err.to_string().contains("artifact_sealed"));

        // (5) P1-G: Preplan probe rejects whitespace-padded cycle_id and non-canonical program_path!
        let _ = record_cycle_plan(
            &ws,
            json!({"id": "plan-1", "cycle_id": "cyc-1", "summary": "frozen plan"}),
            rev,
            "plan-1",
        )?;
        let ws_cycle_err = run_exploratory_probe(
            &ws,
            &ProbeOptions {
                id: "probe-ws-cyc".into(),
                question: "Bypass freeze with spaces?".into(),
                script: probe_script.clone(),
                inputs: vec![],
                output_dir: ".".into(),
                timeout_seconds: 10.0,
                observation: "test".into(),
                cycle_id: Some(" cyc-1 ".into()),
                program_path: Some("experiment/ok.py".into()),
                read_outputs: vec![],
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            },
        )
        .await
        .err()
        .ok_or("whitespace-padded cycle_id must fail")?;
        assert!(
            ws_cycle_err.to_string().contains("cycle_id"),
            "unexpected error: {ws_cycle_err}"
        );

        let rev2 = ResearchStore::open(&ws, false)?.load_snapshot()?.revision;
        let _ = record_cycle(
            &ws,
            json!({"id": "cyc-open", "hypothesis": "H2"}),
            rev2,
            "c2",
        )?;
        let bad_prog_err = run_exploratory_probe(
            &ws,
            &ProbeOptions {
                id: "probe-bad-prog".into(),
                question: "Escape program_path?".into(),
                script: probe_script,
                inputs: vec![],
                output_dir: ".".into(),
                timeout_seconds: 10.0,
                observation: "test".into(),
                cycle_id: Some("cyc-open".into()),
                program_path: Some("../escape.py".into()),
                read_outputs: vec![],
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            },
        )
        .await
        .err()
        .ok_or("traversal program_path must fail")?;
        assert!(
            bad_prog_err.to_string().contains("program_path")
                || bad_prog_err.to_string().contains("traversal"),
            "unexpected error: {bad_prog_err}"
        );
    }
    Ok(())
}

// =========================================================================
// 7. P2-A: Complete documented outcome schema validation for BOTH solver
//    and literature attempts (null arrays, claim/scope/description, kind
//    discriminator, and problem_attempt_evidence_missing codes).
// =========================================================================
#[test]
fn round9_p2_a_complete_solver_and_literature_outcome_validation() -> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws");
    let stmt = "For every positive integer n >= 1, outcome schema property P2A(n) holds.";
    let mut rev = init_problem_with_openai_route(&ws, stmt)?;
    let store = ResearchStore::open(&ws, false)?;

    // Seed a valid native_attempt + current pointer AND two fulltext readings.
    let attack_root = "/tmp/r9-p2a";
    let ptr_key = compute_canonical_digest(&json!({
        "attack_root": attack_root,
        "objective_id": "objective-000001"
    }))?;
    let sub_claim = json!({
        "statement": "Sublemma S",
        "quantifiers": [],
        "assumption_ids": [],
        "proof_policy": "reviewed",
        "scope": {"kind": "named", "name": "sublemma_s"}
    });
    let sub_cid = exactory_core::math_search::compute_claim_identity(&sub_claim)?;
    let proof_cand = json!({
        "outcome": "proof",
        "claim_identity": sub_cid,
        "classification": "analytical",
        "standard": "reviewed",
        "dependency_ids": []
    });
    let proof_cand_dig = compute_canonical_digest(&proof_cand)?;
    let proof_ck_sha =
        compute_canonical_digest(&json!({"ckpt": "checkpoint-000002", "cand": proof_cand_dig}))?;
    let obs_cand = json!({
        "outcome": "obstruction",
        "claim_identity": sub_cid,
        "classification": "analytical",
        "standard": "reviewed",
        "dependency_ids": []
    });
    let obs_cand_dig = compute_canonical_digest(&obs_cand)?;
    let obs_ck_sha =
        compute_canonical_digest(&json!({"ckpt": "checkpoint-000003", "cand": obs_cand_dig}))?;
    let mut native_att = json!({
        "schema_version": 1,
        "summary_policy_version": 2,
        "objective_id": "objective-000001",
        "attack_root": attack_root,
        "contract": build_contract("n-p2a", stmt, "reviewed"),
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
        "obligations": [
            {"id": "obligation-000001", "status": "open", "proof_policy": "reviewed", "claim": {"statement": stmt, "quantifiers": ["forall n >= 1"], "assumption_ids": [], "proof_policy": "reviewed", "scope": {"kind": "named", "name": "round9_regression"}}},
            {"id": "obligation-000002", "status": "accepted", "proof_policy": "reviewed", "claim": sub_claim}
        ],
        "routes": [],
        "checkpoints": [
            {
                "id": "checkpoint-000002",
                "obligation_id": "obligation-000002",
                "kind": "proof",
                "claim": sub_claim,
                "claim_identity": sub_cid,
                "checkpoint_sha256": proof_ck_sha,
                "result_candidate": proof_cand,
                "result_candidate_digest": proof_cand_dig
            },
            {
                "id": "checkpoint-000003",
                "obligation_id": "obligation-000002",
                "kind": "obstruction",
                "claim": sub_claim,
                "claim_identity": sub_cid,
                "checkpoint_sha256": obs_ck_sha,
                "result_candidate": obs_cand,
                "result_candidate_digest": obs_cand_dig
            }
        ],
        "acceptances": [
            {
                "id": "acc-sub",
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
                "checkpoint_sha256": proof_ck_sha,
                "result_candidate_digest": proof_cand_dig
            },
            {
                "id": "acc-obs",
                "obligation_id": "obligation-000002",
                "checkpoint_id": "checkpoint-000003",
                "status": "accepted",
                "outcome": "obstruction",
                "classification": "analytical",
                "standard": "reviewed",
                "witness_eligible": true,
                "dependency_ids": [],
                "claim": sub_claim,
                "claim_identity": sub_cid,
                "checkpoint_sha256": obs_ck_sha,
                "result_candidate_digest": obs_cand_dig
            }
        ],
        "totals": {"moves": 1, "runs": 1, "elapsed_seconds": null, "workers": 1, "timeout_seconds": 60, "historical_usage": "known"}
    });
    let arts_p2a = store.build_artifact_store();
    let p2a_contract_dig = compute_canonical_digest(&native_att["contract"])?;
    let mut p2a_link_recs: Vec<(String, Value)> = Vec::new();
    for idx in 0..2 {
        let aid = native_att["acceptances"][idx]["id"]
            .as_str()
            .ok_or("aid")?
            .to_string();
        let cid = native_att["acceptances"][idx]["checkpoint_id"]
            .as_str()
            .ok_or("cid")?
            .to_string();
        let cand = native_att["checkpoints"][idx]["result_candidate"].clone();
        let ck_claim = native_att["checkpoints"][idx]["claim"].clone();
        let ck_kind = native_att["checkpoints"][idx]["kind"]
            .as_str()
            .unwrap_or("proof")
            .to_string();
        let ck_ob_id = native_att["checkpoints"][idx]["obligation_id"]
            .as_str()
            .unwrap_or("obligation-000002")
            .to_string();
        let pkt_obj = json!({
            "id": cid,
            "obligation_id": ck_ob_id,
            "kind": ck_kind,
            "claim": ck_claim,
            "result_candidate": cand
        });
        let ck_sha = compute_canonical_digest(&pkt_obj)?;
        let asg_id = format!("asg-p2a-{aid}");
        let run_id = format!("run-p2a-{aid}");
        let rev_id = format!("rev-p2a-{aid}");
        let out_doc = json!({
            "decision": "approve",
            "objective_id": "objective-000001",
            "contract_digest": p2a_contract_dig,
            "target_id": cid,
            "packet_sha256": ck_sha,
            "checkpoint_sha256": ck_sha,
            "reviewer_id": rev_id,
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open"}}
        });
        let out_ref = arts_p2a.put_bytes(
            encode_canonical_json(&out_doc)?.as_bytes(),
            "application/json",
        )?;
        rev = create_review_assignment(
            &ws,
            json!({
                "id": asg_id,
                "dossier_id": cid,
                "role": "result",
                "route_id": "route-openai",
                "reviewer_id": rev_id,
                "author_id": "author-1",
                "context": {
                    "objective_id": "objective-000001",
                    "contract_digest": p2a_contract_dig,
                    "target_id": cid,
                    "packet_sha256": ck_sha,
                    "checkpoint_sha256": ck_sha,
                    "native_packet": pkt_obj
                }
            }),
            rev,
            &format!("ca-p2a-{aid}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = record_review_run(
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
            rev,
            &format!("rr-p2a-{aid}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        native_att["checkpoints"][idx]["checkpoint_sha256"] = json!(ck_sha);
        native_att["acceptances"][idx]["checkpoint_sha256"] = json!(ck_sha);
        native_att["acceptances"][idx]["review_assignment_id"] = json!(asg_id);
        native_att["acceptances"][idx]["acceptance_policy_version"] = json!(2);
        native_att["acceptances"][idx]["attestation_invocation_id"] = json!(run_id);
        native_att["acceptances"][idx]["attestation_output_digest"] = json!(out_ref.sha256);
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
            if let Some(val) = native_att["acceptances"][idx].get(key)
                && !val.is_null()
            {
                deliv_proj.insert(key.to_string(), val.clone());
            }
        }
        let deliv_dig = compute_canonical_digest(&Value::Object(deliv_proj))?;
        let link_key = compute_canonical_digest(&json!({
            "attack_root": attack_root,
            "objective_id": "objective-000001",
            "acceptance_id": aid
        }))?;
        p2a_link_recs.push((
            link_key,
            json!({
                "attack_root": attack_root,
                "objective_id": "objective-000001",
                "acceptance_id": aid,
                "checkpoint_id": cid,
                "delivered_acceptance_digest": deliv_dig,
                "review": {
                    "assignment_id": asg_id,
                    "invocation_id": run_id,
                    "output_digest": out_ref.sha256,
                    "reviewer_id": rev_id,
                    "checkpoint_sha256": ck_sha,
                    "contract_digest": p2a_contract_dig,
                    "strict_envelope": true,
                    "acceptance_policy_version": 2,
                    "summary_policy_version": 2
                }
            }),
        ));
    }
    let native_dig = compute_canonical_digest(&native_att)?;
    rev = store.mutate("test.seed_p2a", json!({}), rev, "seed-p2a", |tx| {
        for (k, v) in &p2a_link_recs {
            tx.put_record("native_acceptance_review", k, v.clone())?;
        }
        tx.put_record("native_attempt", &native_dig, native_att)?;
        tx.put_record(
            "native_attempt_current",
            &ptr_key,
            json!({"attack_root": attack_root, "objective_id": "objective-000001", "native_attempt_digest": native_dig}),
        )?;
        tx.put_record(
            "reading",
            "read-1",
            json!({"id": "read-1", "version_id": "v1", "depth": "fulltext"}),
        )?;
        tx.put_record(
            "reading",
            "read-2",
            json!({"id": "read-2", "version_id": "v2", "depth": "fulltext"}),
        )?;
        Ok(json!({}))
    })?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Solver negative outcome schema checks.
    let bad_solver_outcomes = [
        (
            "null_footholds",
            json!({"resolved": false, "footholds": null, "unresolved": [], "obstructions": []}),
            "outcomes_invalid",
        ),
        (
            "null_obstructions",
            json!({"resolved": false, "footholds": [], "unresolved": [], "obstructions": null}),
            "outcomes_invalid",
        ),
        (
            "null_unresolved",
            json!({"resolved": false, "footholds": [], "unresolved": null, "obstructions": []}),
            "outcomes_invalid",
        ),
        (
            "unresolved_missing_desc",
            json!({"resolved": false, "footholds": [], "unresolved": [{}], "obstructions": []}),
            "outcomes_invalid",
        ),
        (
            "foothold_missing_claim",
            json!({"resolved": false, "footholds": [{"evidence": {"kind": "acceptance", "acceptance_id": "acc-sub"}}], "unresolved": [], "obstructions": []}),
            "outcomes_invalid",
        ),
        (
            "foothold_wrong_kind",
            json!({"resolved": false, "footholds": [{"claim": "C", "evidence": {"kind": "reading", "acceptance_id": "acc-sub"}}], "unresolved": [], "obstructions": []}),
            "outcomes_invalid",
        ),
        (
            "obstruction_missing_scope",
            json!({"resolved": false, "footholds": [], "unresolved": [], "obstructions": [{"claim": "O", "evidence": {"kind": "acceptance", "acceptance_id": "acc-obs"}}]}),
            "outcomes_invalid",
        ),
        (
            "foothold_unknown_acc",
            json!({"resolved": false, "footholds": [{"claim": "C", "evidence": {"kind": "acceptance", "acceptance_id": "acc-missing"}}], "unresolved": [], "obstructions": []}),
            "problem_attempt_evidence_missing",
        ),
    ];
    for (idx, (label, outcomes, expected_code)) in bad_solver_outcomes.iter().enumerate() {
        let err = record_problem_attempt(
            &ws,
            json!({
                "id": format!("att-sol-bad-{idx}"),
                "statement_id": "stmt-1",
                "kind": "solver",
                "solver": {"native_attempt_digest": native_dig, "applicability": "direct"},
                "literature": null,
                "outcomes": outcomes,
                "proportion": {"extension_reason": null}
            }),
            rev,
            &format!("sol-bad-{idx}"),
        )
        .err()
        .ok_or_else(|| format!("solver outcome '{label}' must fail"))?;
        assert!(
            err.to_string().contains(expected_code),
            "solver outcome '{label}': expected '{expected_code}', got: {err}"
        );
    }

    // Literature negative outcome schema checks.
    let bad_lit_outcomes = [
        (
            "lit_null_footholds",
            json!({"resolved": false, "footholds": null, "unresolved": [], "obstructions": []}),
            "outcomes_invalid",
        ),
        (
            "lit_wrong_kind",
            json!({"resolved": false, "footholds": [{"claim": "C", "evidence": {"kind": "acceptance", "version_id": "v1", "reading_id": "read-1"}}], "unresolved": [], "obstructions": []}),
            "outcomes_invalid",
        ),
        (
            "lit_obstruction_missing_scope",
            json!({"resolved": false, "footholds": [], "unresolved": [], "obstructions": [{"claim": "O", "evidence": {"kind": "reading", "version_id": "v1", "reading_id": "read-1"}}]}),
            "outcomes_invalid",
        ),
        (
            "lit_unbound_reading",
            json!({"resolved": false, "footholds": [{"claim": "C", "evidence": {"kind": "reading", "version_id": "v2", "reading_id": "read-2"}}], "unresolved": [], "obstructions": []}),
            "problem_attempt_evidence_missing",
        ),
    ];
    for (idx, (label, outcomes, expected_code)) in bad_lit_outcomes.iter().enumerate() {
        let err = record_problem_attempt(
            &ws,
            json!({
                "id": format!("att-lit-bad-{idx}"),
                "statement_id": "stmt-1",
                "kind": "literature",
                "solver": null,
                "literature": {
                    "description": "Reviewed paper v1.",
                    "readings": [{"version_id": "v1", "reading_id": "read-1"}]
                },
                "outcomes": outcomes,
                "proportion": {"extension_reason": null}
            }),
            rev,
            &format!("lit-bad-{idx}"),
        )
        .err()
        .ok_or_else(|| format!("literature outcome '{label}' must fail"))?;
        assert!(
            err.to_string().contains(expected_code),
            "literature outcome '{label}': expected '{expected_code}', got: {err}"
        );
    }

    // Positive literature control with complete valid footholds, obstructions, and unresolved succeeds!
    let _ = record_problem_attempt(
        &ws,
        json!({
            "id": "att-lit-ok",
            "statement_id": "stmt-1",
            "kind": "literature",
            "solver": null,
            "literature": {
                "description": "Reviewed paper v1 completely.",
                "readings": [{"version_id": "v1", "reading_id": "read-1"}]
            },
            "outcomes": {
                "resolved": false,
                "footholds": [{"claim": "Partial bound for n <= 10", "evidence": {"kind": "reading", "version_id": "v1", "reading_id": "read-1"}}],
                "obstructions": [{"claim": "Parity barrier blocks naive induction", "scope": "odd n", "evidence": {"kind": "reading", "version_id": "v1", "reading_id": "read-1"}}],
                "unresolved": [{"description": "General n > 10 remains open."}]
            },
            "proportion": {"extension_reason": null}
        }),
        rev,
        "lit-ok",
    )?;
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
