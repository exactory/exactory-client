use std::error::Error;
use std::fs;
use std::path::Path;
use std::time::Duration;

use exactory_core::error::CoreError;
use exactory_core::execution::{
    DEFAULT_STREAM_LIMIT_BYTES, DeclaredOutputSpec, RunBindingRequest, RunExperimentOptions,
    RunOutputEntry, bind_experiment_run_request, reconcile_experiment_run,
    record_execution_admission, run_admitted_experiment,
};
use exactory_core::fs_atomic::{compute_sha256_hex, write_atomic_bytes};
use exactory_core::gates::{GateDecision, ToolAction, evaluate_attack_files_gate};
use exactory_core::lab::init_study_workspace;
use exactory_core::math_search::{
    SearchCommandRequest, compute_attack_status, execute_search_command,
    execute_search_command_in_verifier_dir, finish_attack,
};
use exactory_core::problem::{init_problem_workspace, record_problem_statement};
use exactory_core::problem_v7::validate_auxiliary_claims;
use exactory_core::research::{evaluate_research_gate, record_gate_override, record_scoped_review};
use exactory_core::review::{
    EXCLUDED_SOURCES, assess_route_state, create_review_assignment,
    record_imported_output_correction, record_imported_review_run, record_imported_route_probe,
    record_review_run, record_route_probe, register_review_route, set_review_budget,
};
use exactory_core::settings::UpdateMode;
use exactory_core::store::{ResearchStore, compute_canonical_digest};
use exactory_core::update::{
    PluginStartupSyncOptions, PluginStartupSyncOutcome, UNPUBLISHED_MANIFEST_COOLDOWN_SECS,
    UpdateEndpoints, load_update_state, run_plugin_startup_sync, save_update_state,
    try_acquire_update_lock,
};
use serde_json::{Value, json};
use tempfile::tempdir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

type TestResult = Result<(), Box<dyn Error>>;

fn build_contract(root_slug: &str) -> Value {
    json!({
        "schema_version": 1,
        "original_claim": {
            "statement": "For all integers n >= 1, f(n) >= n.",
            "quantifiers": ["forall n >= 1"],
            "assumption_ids": ["A1"],
            "proof_policy": "reviewed",
            "scope": {"kind": "named", "name": "astra_regression"}
        },
        "assumption_ids": ["A1"],
        "root_obligation": "obligation-000001",
        "root_attack_slug": root_slug,
        "requested_outcome": "proof",
        "proof_policy": "reviewed",
        "required_deliverables": ["proof.tex"],
        "resource_policy": {"max_total_moves": 32, "max_total_runs": 32, "max_workers": 2}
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
        "studies": {
            "problem": "a".repeat(64),
            "novelty": "b".repeat(64),
            "strategies": [{"method": method, "digest": "c".repeat(64)}]
        },
        "limits": {"max_moves": 12, "max_runs": 10, "timeout_seconds": 120, "workers": 1},
        "account": {"mode": "new", "historical_usage": "known"}
    });
    if let (Some(r), Some(obj)) = (route, prop.as_object_mut()) {
        obj.insert("route".into(), r);
    }
    prop
}

fn build_live_proposal(
    root: &Path,
    method: &str,
    slug: &str,
    claim: Value,
    native_parent: Option<&str>,
    route: Option<Value>,
) -> std::io::Result<Value> {
    let mut proposal = build_proposal(method, slug, claim, native_parent, route);
    let study = root.join(slug).join("study");
    fs::create_dir_all(&study)?;
    let write_study = |name: &str, bytes: &[u8]| -> std::io::Result<String> {
        fs::write(study.join(format!("{name}.md")), bytes)?;
        Ok(compute_sha256_hex(bytes))
    };
    proposal["studies"] = json!({
        "problem": write_study("problem", b"Problem statement and assumptions")?,
        "novelty": write_study("novelty", b"Novelty compared with prior results")?,
        "strategies": [{"method": method, "digest": write_study(method, b"Strategy and proof obligations")?}]
    });
    Ok(proposal)
}

fn verified_context_evidence() -> Value {
    json!({
        "input_verified": true,
        "isolation_assurance_tier": "harness_constructed_http_wire",
        "details": {}
    })
}

fn setup_parent_problem_store_with_verified_route(root: &Path) -> Result<u64, Box<dyn Error>> {
    let mut rev = init_problem_workspace(
        root,
        json!({
            "slug": "astra-review-reg",
            "area": "math.CO",
            "field": "combinatorics",
            "authors": ["author-1"]
        }),
        0,
        "req-prob-init",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = record_problem_statement(
        root,
        json!({
            "id": "stmt-1",
            "title": "Astra regression statement",
            "area": "math.CO",
            "statement": "For all integers n >= 1, f(n) >= n holds unconditionally.",
            "resolution_criteria": "Provide a complete proof for all n >= 1 or construct a counterexample.",
            "neighbours": []
        }),
        rev,
        "req-prob-stmt",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = set_review_budget(root, Some(40), "regression tests", rev, "req-bud")?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = register_review_route(
        root,
        json!({
            "id": "route-1",
            "adapter": "openai_responses_v1",
            "model": "gpt-6.3-astra",
            "endpoint": "https://api.openai.com/v1/responses",
            "configuration": {}
        }),
        rev,
        "req-rt",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = record_route_probe(
        root,
        json!({
            "id": "probe-1",
            "route_id": "route-1",
            "status": "completed",
            "allowed_control": "allow-1",
            "evidence_control": "evid-1",
            "observed_text": "allow-1 evid-1",
            "excluded_sources_checked": EXCLUDED_SOURCES,
            "excluded_controls": [],
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": verified_context_evidence()
        }),
        rev,
        "req-probe",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    Ok(rev)
}

struct SeededAssignment<'a> {
    asg_id: &'a str,
    run_id: &'a str,
    role: &'a str,
    reviewer_id: &'a str,
    context: Value,
    output_json: Value,
}

fn seed_assignment_with_json_output(
    root: &Path,
    spec: SeededAssignment<'_>,
    rev: u64,
) -> Result<u64, Box<dyn Error>> {
    let out_bytes = serde_json::to_vec(&spec.output_json)?;
    let out_ref = ResearchStore::open(root, false)?
        .build_artifact_store()
        .put_bytes(&out_bytes, "application/json")?;
    let next_rev = create_review_assignment(
        root,
        json!({
            "id": spec.asg_id,
            "route_id": "route-1",
            "dossier_id": "stmt-1",
            "role": spec.role,
            "reviewer_id": spec.reviewer_id,
            "author_id": "author-1",
            "context": spec.context
        }),
        rev,
        &format!("req-{}", spec.asg_id),
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let final_rev = record_review_run(
        root,
        json!({
            "id": spec.run_id,
            "assignment_id": spec.asg_id,
            "status": "completed",
            "output": out_ref,
            "usage": {},
            "context_evidence": verified_context_evidence()
        }),
        next_rev,
        &format!("req-{}", spec.run_id),
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    Ok(final_rev)
}

fn write_pass_step_evidence(
    attack_root: &Path,
    slug: &str,
    step: &str,
    verifier_dir: &Path,
) -> Result<String, Box<dyn Error>> {
    let step_dir = attack_root.join(slug).join("deterministic").join(step);
    fs::create_dir_all(&step_dir)?;
    fs::write(
        step_dir.join("check.sh"),
        b"#!/bin/sh\necho 'deterministic certificate verified'\n",
    )?;
    let root_owned = attack_root.to_path_buf();
    let slug_owned = slug.to_string();
    let step_owned = step.to_string();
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
                exactory_core::math_search::StepVerifyKind::Certificate,
                Some(&verifier_owned),
            ),
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
    })
    .join()
    .map_err(|_| "verifier thread panicked".to_string())?;
    run_res.map_err(std::io::Error::other)?;
    Ok(compute_sha256_hex(&fs::read(step_dir.join("result.json"))?))
}

struct IsolatedReviewArtifactSpec<'a> {
    rel_path: &'a str,
    decision: &'a str,
    target_id: &'a str,
    packet_sha256: &'a str,
    reviewer_id: &'a str,
    subagent_id: &'a str,
    openness_outcome: Option<&'a str>,
}

fn write_isolated_review_artifact(
    ws_root: &Path,
    spec: &IsolatedReviewArtifactSpec<'_>,
) -> Result<String, Box<dyn Error>> {
    let full = ws_root.join(spec.rel_path);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut doc = json!({
        "decision": spec.decision,
        "target_id": spec.target_id,
        "packet_sha256": spec.packet_sha256,
        "reviewer_id": spec.reviewer_id,
        "subagent_id": spec.subagent_id,
        "blocking_objections": [],
        "notes": format!("Isolated review for {}", spec.target_id)
    });
    if let (Some(outcome), Some(obj)) = (spec.openness_outcome, doc.as_object_mut()) {
        obj.insert("findings".into(), json!({"openness": {"outcome": outcome}}));
    }
    let bytes = serde_json::to_vec(&doc)?;
    fs::write(&full, &bytes)?;
    Ok(compute_sha256_hex(&bytes))
}

// Merge Criterion 1 (P0-1, P1-1): Concurrent same-request and different-request execution launches
// produce exactly one process execution, replay works after source removal, and interrupted claims
// require explicit reconciliation (including recovery of completed terminal artifacts).
#[tokio::test]
async fn criterion1_concurrent_execution_ownership_replay_and_reconcile() -> TestResult {
    let ws = tempdir()?;
    let _ = init_study_workspace(ws.path(), "exec-race", None)?;
    fs::create_dir_all(ws.path().join("experiment/code"))?;
    let launch_log = ws.path().join("launches.log");
    let script_path = ws.path().join("experiment/code/slow_run.py");
    let script_src = format!(
        "import json, time\nwith open({:?}, 'a') as f:\n    f.write('launch\\n')\ntime.sleep(0.25)\nprint(json.dumps({{'metric': 7.5}}))\n",
        launch_log.display().to_string()
    );
    fs::write(&script_path, &script_src)?;

    let req = RunBindingRequest {
        admission_id: "adm-race-1".into(),
        cycle_id: Some("cycle-1".into()),
        script: "code/slow_run.py".into(),
        backend: "local".into(),
        timeout_seconds: 15.0,
        seed: Some(42),
        inputs: vec![],
        declared_outputs: None,
        outputs: None,
        metric_output: None,
        interpreter: None,
        args: None,
        usage_unit: None,
    };
    let bound = bind_experiment_run_request(ws.path(), &req, 0, "req-bind-race", false)?;
    let _rev = bound["revision"].as_u64().ok_or("rev")?;

    let opts_same_a = RunExperimentOptions {
        admission_id: "adm-race-1".into(),
        script: "code/slow_run.py".into(),
        backend: "local".into(),
        timeout_seconds: 15.0,
        seed: Some(42),
        stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
        expected_revision: None,
        request_id: "req-same-race".into(),
    };
    let opts_same_b = opts_same_a.clone();

    let (res_a, res_b) = tokio::join!(
        run_admitted_experiment(ws.path(), &opts_same_a),
        run_admitted_experiment(ws.path(), &opts_same_b)
    );

    let launches = fs::read_to_string(&launch_log)?;
    assert_eq!(
        launches.lines().count(),
        1,
        "concurrent same-request_id callers must spawn at most one process"
    );
    let winning_summary = match (res_a, res_b) {
        (Ok(s), Err(err)) | (Err(err), Ok(s)) => {
            assert!(
                err.to_string().contains("execution_in_progress")
                    || err.to_string().contains("execution_already_claimed")
                    || err.to_string().contains("execution_already_completed"),
                "unexpected losing error: {err}"
            );
            s
        }
        (Ok(sa), Ok(sb)) => {
            assert_eq!(sa, sb, "replayed summary must match committed observation");
            sa
        }
        (Err(ea), Err(eb)) => return Err(format!("both callers failed: {ea}; {eb}").into()),
    };
    assert_eq!(winning_summary["ok"], json!(true));
    assert_eq!(winning_summary["metric"], json!(7.5));

    // Delete original script and verify checked replay still recovers the committed summary (P1-1).
    fs::remove_file(&script_path)?;
    let replayed = run_admitted_experiment(ws.path(), &opts_same_a).await?;
    assert_eq!(replayed, winning_summary);

    // Reusing the same request_id with different parameters must conflict (P1-1).
    let mut bad_replay = opts_same_a.clone();
    bad_replay.seed = Some(99);
    let conflict_err = run_admitted_experiment(ws.path(), &bad_replay).await;
    assert!(
        conflict_err.is_err(),
        "reusing request_id with altered invocation identity must fail"
    );

    // Interrupted claim after claim -> reconcile -> clean relaunch; and recovery after terminal output.
    let script2_path = ws.path().join("experiment/code/recover.py");
    fs::write(&script2_path, "print('{\"metric\": 11.0}')\n")?;
    let store = ResearchStore::open(ws.path(), false)?;
    let rev2 = store.load_snapshot()?.revision;
    let req2 = RunBindingRequest {
        admission_id: "adm-recover-1".into(),
        cycle_id: Some("cycle-1".into()),
        script: "code/recover.py".into(),
        backend: "local".into(),
        timeout_seconds: 15.0,
        seed: None,
        inputs: vec![],
        declared_outputs: None,
        outputs: None,
        metric_output: None,
        interpreter: None,
        args: None,
        usage_unit: None,
    };
    let bound2 = bind_experiment_run_request(ws.path(), &req2, rev2, "req-bind-rec", false)?;
    let rev3 = bound2["revision"].as_u64().ok_or("rev3")?;
    let bind2_digest = bound2["result"]["binding_digest"]
        .as_str()
        .ok_or("binding_digest")?
        .to_string();

    // Inject an interrupted prelaunch claim (crash after claim, before staging).
    let rev4 = store.mutate(
        "test.simulate_interrupted_claim",
        json!({}),
        rev3,
        "req-sim-crash",
        |tx| {
            tx.put_record(
                "execution_request_claim",
                "req-crashed-caller",
                json!({
                    "id": "req-crashed-caller",
                    "request_id": "req-crashed-caller",
                    "admission_id": "adm-recover-1",
                    "generation_id": "gen-dead-1",
                    "invocation_digest": "b".repeat(64),
                    "status": "active"
                }),
            )?;
            tx.put_record(
                "execution_prelaunch",
                "adm-recover-1",
                json!({
                    "id": "adm-recover-1",
                    "admission_id": "adm-recover-1",
                    "cycle_id": "cycle-1",
                    "run_id": "dead-run-001",
                    "generation_id": "gen-dead-1",
                    "request_id": "req-crashed-caller",
                    "invocation_digest": "b".repeat(64),
                    "binding_digest": bind2_digest,
                    "config_sha256": "a".repeat(64),
                    "protocol_version": 2,
                    "status": "claimed"
                }),
            )?;
            Ok(json!({}))
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev4")?;

    let blocked = run_admitted_experiment(
        ws.path(),
        &RunExperimentOptions {
            admission_id: "adm-recover-1".into(),
            script: "code/recover.py".into(),
            backend: "local".into(),
            timeout_seconds: 15.0,
            seed: None,
            stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            expected_revision: None,
            request_id: "req-fresh-after-crash".into(),
        },
    )
    .await;
    assert!(
        blocked
            .err()
            .is_some_and(|e| e.to_string().contains("execution_recovery_required")),
        "interrupted claim must require reconciliation before relaunch"
    );

    let reconciled = reconcile_experiment_run(
        ws.path(),
        json!({"admission_id": "adm-recover-1", "reason": "caller crashed after claim"}),
        rev4,
        "req-reconcile-1",
    )?;
    assert_eq!(reconciled["result"]["status"], json!("reconciled"));
    assert_eq!(reconciled["result"]["interrupted_stage"], json!("claimed"));

    let relaunched = run_admitted_experiment(
        ws.path(),
        &RunExperimentOptions {
            admission_id: "adm-recover-1".into(),
            script: "code/recover.py".into(),
            backend: "local".into(),
            timeout_seconds: 15.0,
            seed: None,
            stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            expected_revision: None,
            request_id: "req-relaunch-ok".into(),
        },
    )
    .await?;
    assert_eq!(relaunched["ok"], json!(true));
    assert_eq!(relaunched["metric"], json!(11.0));

    // Fabricated terminal evidence lacking verified config/log/output seal must FAIL CLOSED (P0-2)
    // and must NOT release execution_prelaunch to reconciled.
    let rev5 = store.load_snapshot()?.revision;
    let fake_cfg_sha = "b".repeat(64);
    let term_run_dir = ws.path().join("research/runs/term-run-002");
    fs::create_dir_all(&term_run_dir)?;
    fs::write(
        term_run_dir.join("terminal.json"),
        serde_json::to_vec(&json!({
            "status": "completed",
            "exit_code": 0,
            "binding_digest": bind2_digest,
            "config_sha256": fake_cfg_sha,
            "generation_id": "gen-term-2"
        }))?,
    )?;
    fs::write(
        term_run_dir.join("summary.json"),
        serde_json::to_vec(&json!({
            "admission_id": "adm-term-2",
            "cycle_id": "cycle-1",
            "ok": true,
            "metric": 99.0
        }))?,
    )?;
    let rev6 = store.mutate(
        "test.simulate_terminal_crash",
        json!({}),
        rev5,
        "req-sim-term",
        |tx| {
            tx.put_record(
                "execution_prelaunch",
                "adm-term-2",
                json!({
                    "id": "adm-term-2",
                    "admission_id": "adm-term-2",
                    "cycle_id": "cycle-1",
                    "run_id": "term-run-002",
                    "generation_id": "gen-term-2",
                    "request_id": "req-orig-term",
                    "binding_digest": bind2_digest,
                    "config_sha256": fake_cfg_sha,
                    "status": "claimed"
                }),
            )?;
            Ok(json!({}))
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev6")?;
    let forged_term_err = reconcile_experiment_run(
        ws.path(),
        json!({"admission_id": "adm-term-2"}),
        rev6,
        "req-reconcile-term",
    );
    assert!(
        forged_term_err.err().is_some_and(|e| e
            .to_string()
            .contains("execution_terminal_evidence_invalid")),
        "fabricated terminal evidence must fail closed with execution_terminal_evidence_invalid"
    );
    let snap_after_forged = store.load_snapshot()?;
    assert_eq!(
        snap_after_forged
            .get_record("execution_prelaunch", "adm-term-2")
            .and_then(|r| r.get("status")),
        Some(&json!("claimed")),
        "failed terminal recovery must NOT release execution_prelaunch to reconciled"
    );
    Ok(())
}

// Merge Criterion 2 (P0-2, P0-3): Mismatched claims, unestablished routes, and counterexamples
// cannot establish positive root proof support; only an established route over proved premises does.
#[test]
fn criterion2_claim_ownership_hypothesis_routes_and_counterexamples_soundness() -> TestResult {
    let ws = tempdir()?;
    let verifier_td = tempdir()?;
    let verifier_dir = verifier_td.path().join("verifier");
    let attack_root = ws.path().join("attack");
    let contract = build_contract("main-root");

    let run = |cmd: &str, target: Option<&str>, spec: Value, rev: u64, req_id: &str| {
        execute_search_command_in_verifier_dir(
            &attack_root,
            &SearchCommandRequest {
                command: cmd,
                target,
                spec,
                workspace_root: Some(ws.path()),
                expected_revision: Some(rev),
                request_id: Some(req_id),
                is_check: false,
            },
            Some(&verifier_dir),
        )
    };

    let mut rev = run("init", None, contract.clone(), 0, "req-init")?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = run(
        "focus",
        None,
        json!({"session_id": "antigravity:sess-1", "focus_request_id": "foc-1"}),
        rev,
        "req-foc",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Propose a sub-lemma node owning obligation-000002 with a HYPOTHESIS route to obligation-000001.
    let sub_claim = json!({
        "statement": "Sub-lemma Q holds for all n >= 1.",
        "quantifiers": ["forall n >= 1"],
        "assumption_ids": ["A1"],
        "proof_policy": "reviewed",
        "scope": {"kind": "named", "name": "sub_lemma"}
    });
    let prop_sub = run(
        "propose",
        None,
        build_live_proposal(
            &attack_root,
            "analytic",
            "sub-node",
            sub_claim.clone(),
            None,
            Some(json!({
                "conclusion": "obligation-000001",
                "premises": ["obligation-000002"]
            })),
        )?,
        rev,
        "req-prop-sub",
    )?;
    rev = prop_sub["revision"].as_u64().ok_or("rev")?;
    let prop_id = prop_sub["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    assert_eq!(
        prop_sub["result"]["obligation_id"],
        json!("obligation-000002")
    );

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
    let prop_sha = prop_pkt["packet_sha256"].as_str().ok_or("pkt")?.to_string();
    let prop_art_sha = write_isolated_review_artifact(
        ws.path(),
        &IsolatedReviewArtifactSpec {
            rel_path: "reviews/prop-sub.json",
            decision: "approve",
            target_id: &prop_id,
            packet_sha256: &prop_sha,
            reviewer_id: "sub-rev-1",
            subagent_id: "conv-1",
            openness_outcome: None,
        },
    )?;
    rev = run(
        "review",
        None,
        json!({
            "target_id": prop_id,
            "kind": "proposal",
            "decision": "approve",
            "reviewer": {
                "id": "sub-rev-1",
                "attestation_id": "isolated-same-family:prop-sub",
                "isolated_subagent": {
                    "host": "antigravity",
                    "model_family": "google",
                    "subagent_id": "conv-1",
                    "blind_packet_sha256": prop_sha,
                    "artifact_path": "reviews/prop-sub.json",
                    "artifact_sha256": prop_art_sha,
                    "author_context_excluded": true
                }
            },
            "findings": {"statement": "ok"}
        }),
        rev,
        "req-rv-prop",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let adm = run("admit", Some(&prop_id), json!({}), rev, "req-adm")?;
    rev = adm["revision"].as_u64().ok_or("rev")?;
    let node_id = adm["result"]["node_id"].as_str().ok_or("nid")?.to_string();
    rev = run(
        "begin",
        Some(&node_id),
        json!({"move": 1, "author_id": "author-1"}),
        rev,
        "req-beg",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    let ev_sha = write_pass_step_evidence(&attack_root, "sub-node", "step-1", &verifier_dir)?;
    let origin = json!({"kind": "external_result", "source_id": "deterministic-step-1"});

    // P0-2: node owning obligation-000002 MUST NOT credit obligation-000001 directly.
    let bad_ob_err = run(
        "checkpoint",
        Some(&node_id),
        json!({
            "kind": "proof",
            "obligation_id": "obligation-000001",
            "claim": contract["original_claim"],
            "origin": origin,
            "evidence_digests": [ev_sha]
        }),
        rev,
        "req-bad-ob",
    );
    assert!(
        bad_ob_err
            .err()
            .is_some_and(|e| e.to_string().contains("obligation_ownership_mismatch")),
        "node owning obligation-000002 must not credit obligation-000001 without an established route"
    );

    // P0-2: checkpoint with mismatched claim statement on obligation-000002 must be refused.
    let bad_claim_err = run(
        "checkpoint",
        Some(&node_id),
        json!({
            "kind": "proof",
            "obligation_id": "obligation-000002",
            "claim": {
                "statement": "Unrelated statement R.",
                "quantifiers": ["forall n >= 1"],
                "assumption_ids": ["A1"],
                "proof_policy": "reviewed",
                "scope": {"kind": "named", "name": "other"}
            },
            "origin": origin,
            "evidence_digests": [ev_sha]
        }),
        rev,
        "req-bad-claim",
    );
    assert!(
        bad_claim_err
            .err()
            .is_some_and(|e| e.to_string().contains("checkpoint_claim_mismatch")),
        "checkpoint with mismatched claim identity must be refused"
    );

    // Record valid checkpoint for obligation-000002 intended as COUNTEREXAMPLE first.
    let ck_ce = run(
        "checkpoint",
        Some(&node_id),
        json!({
            "kind": "proof",
            "intended_outcome": "counterexample",
            "obligation_id": "obligation-000002",
            "claim": sub_claim,
            "origin": origin,
            "evidence_digests": [ev_sha]
        }),
        rev,
        "req-ck-ce",
    )?;
    rev = ck_ce["revision"].as_u64().ok_or("rev")?;
    let ck_ce_id = ck_ce["result"]["checkpoint_id"]
        .as_str()
        .ok_or("ck")?
        .to_string();
    let ck_ce_pkt = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some(&ck_ce_id),
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    let ck_ce_sha = ck_ce_pkt["packet_sha256"]
        .as_str()
        .ok_or("sha")?
        .to_string();
    let ck_ce_obj = ck_ce_pkt["objective_id"]
        .as_str()
        .ok_or("objective_id")?
        .to_string();
    let ck_ce_contract = ck_ce_pkt["contract_digest"]
        .as_str()
        .ok_or("contract_digest")?
        .to_string();
    fs::create_dir_all(ws.path().join("reviews"))?;
    let ck_ce_bytes = serde_json::to_vec(&json!({
        "decision": "approve",
        "target_id": ck_ce_id,
        "objective_id": ck_ce_obj,
        "contract_digest": ck_ce_contract,
        "packet_sha256": ck_ce_sha,
        "reviewer_id": "sub-rev-2",
        "subagent_id": "conv-2",
        "blocking_objections": [],
        "findings": {"openness": {"outcome": "supported_open"}},
        "notes": format!("Isolated review for {ck_ce_id}")
    }))?;
    fs::write(ws.path().join("reviews/ck-ce.json"), &ck_ce_bytes)?;
    let ck_ce_art = compute_sha256_hex(&ck_ce_bytes);
    rev = run(
        "review",
        None,
        json!({
            "target_id": ck_ce_id,
            "kind": "result",
            "decision": "approve",
            "reviewer": {
                "id": "sub-rev-2",
                "attestation_id": "isolated-same-family:ck-ce",
                "isolated_subagent": {
                    "host": "antigravity",
                    "model_family": "google",
                    "subagent_id": "conv-2",
                    "blind_packet_sha256": ck_ce_sha,
                    "artifact_path": "reviews/ck-ce.json",
                    "artifact_sha256": ck_ce_art,
                    "author_context_excluded": true
                }
            },
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        rev,
        "req-rv-ce",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = run(
        "accept",
        Some(&ck_ce_id),
        json!({
            "outcome": "counterexample",
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": []
        }),
        rev,
        "req-acc-ce",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Establish route-000001 by approving it as a result review.
    let rt_pkt = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some("route-000001"),
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    let rt_sha = rt_pkt["packet_sha256"].as_str().ok_or("sha")?.to_string();
    let rt_art = write_isolated_review_artifact(
        ws.path(),
        &IsolatedReviewArtifactSpec {
            rel_path: "reviews/rt-1.json",
            decision: "approve",
            target_id: "route-000001",
            packet_sha256: &rt_sha,
            reviewer_id: "sub-rev-rt",
            subagent_id: "conv-rt",
            openness_outcome: Some("supported_open"),
        },
    )?;
    let _ = run(
        "review",
        None,
        json!({
            "target_id": "route-000001",
            "kind": "result",
            "decision": "approve",
            "reviewer": {
                "id": "sub-rev-rt",
                "attestation_id": "isolated-same-family:rt-1",
                "isolated_subagent": {
                    "host": "antigravity",
                    "model_family": "google",
                    "subagent_id": "conv-rt",
                    "blind_packet_sha256": rt_sha,
                    "artifact_path": "reviews/rt-1.json",
                    "artifact_sha256": rt_art,
                    "author_context_excluded": true
                }
            },
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        rev,
        "req-rv-rt",
    )?;

    // P0-3: Even with route-000001 established, a COUNTEREXAMPLE on obligation-000002
    // must NOT propagate positive proof support to obligation-000001!
    let cls_pkt_before = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some("objective-000001"),
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    assert!(
        cls_pkt_before["packet"]["support_graph"].is_null(),
        "counterexample on premise must never produce root proof support: {cls_pkt_before}"
    );

    // P0-3: A hypothesis route (unestablished) also cannot establish root proof support.
    let ws2 = tempdir()?;
    let attack2 = ws2.path().join("attack");
    let run2 = |cmd: &str, target: Option<&str>, spec: Value, r: u64, id: &str| {
        execute_search_command_in_verifier_dir(
            &attack2,
            &SearchCommandRequest {
                command: cmd,
                target,
                spec,
                workspace_root: Some(ws2.path()),
                expected_revision: Some(r),
                request_id: Some(id),
                is_check: false,
            },
            Some(&verifier_dir),
        )
    };
    let mut r2 = run2("init", None, contract, 0, "i1")?["revision"]
        .as_u64()
        .ok_or("r")?;
    r2 = run2(
        "focus",
        None,
        json!({"session_id": "antigravity:s2", "focus_request_id": "f2"}),
        r2,
        "f1",
    )?["revision"]
        .as_u64()
        .ok_or("r")?;
    let p2 = run2(
        "propose",
        None,
        build_live_proposal(
            &attack2,
            "analytic",
            "sub-hyp",
            sub_claim.clone(),
            None,
            Some(json!({
                "conclusion": "obligation-000001",
                "premises": ["obligation-000002"]
            })),
        )?,
        r2,
        "p2",
    )?;
    r2 = p2["revision"].as_u64().ok_or("r")?;
    let p2_id = p2["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    let p2_pkt = execute_search_command(
        &attack2,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some(&p2_id),
            spec: json!({}),
            workspace_root: Some(ws2.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    let p2_sha = p2_pkt["packet_sha256"].as_str().ok_or("sha")?.to_string();
    let p2_art = write_isolated_review_artifact(
        ws2.path(),
        &IsolatedReviewArtifactSpec {
            rel_path: "r/p2.json",
            decision: "approve",
            target_id: &p2_id,
            packet_sha256: &p2_sha,
            reviewer_id: "rev-hyp-1",
            subagent_id: "c-p2",
            openness_outcome: None,
        },
    )?;
    r2 = run2(
        "review",
        None,
        json!({
            "target_id": p2_id,
            "kind": "proposal",
            "decision": "approve",
            "reviewer": {
                "id": "rev-hyp-1",
                "attestation_id": "isolated-same-family:p2",
                "isolated_subagent": {
                    "host": "antigravity",
                    "model_family": "google",
                    "subagent_id": "c-p2",
                    "blind_packet_sha256": p2_sha,
                    "artifact_path": "r/p2.json",
                    "artifact_sha256": p2_art,
                    "author_context_excluded": true
                }
            },
            "findings": {"statement": "ok"}
        }),
        r2,
        "rv-p2",
    )?["revision"]
        .as_u64()
        .ok_or("r")?;
    let a2 = run2("admit", Some(&p2_id), json!({}), r2, "adm-p2")?;
    r2 = a2["revision"].as_u64().ok_or("r")?;
    let n2 = a2["result"]["node_id"].as_str().ok_or("n2")?.to_string();
    r2 = run2(
        "begin",
        Some(&n2),
        json!({"move": 1, "author_id": "author-1"}),
        r2,
        "beg-n2",
    )?["revision"]
        .as_u64()
        .ok_or("r")?;
    let ev2 = write_pass_step_evidence(&attack2, "sub-hyp", "step-1", &verifier_dir)?;
    let c2 = run2(
        "checkpoint",
        Some(&n2),
        json!({
            "kind": "proof",
            "obligation_id": "obligation-000002",
            "claim": sub_claim,
            "origin": origin,
            "evidence_digests": [ev2]
        }),
        r2,
        "ck-2",
    )?;
    r2 = c2["revision"].as_u64().ok_or("r")?;
    let c2_id = c2["result"]["checkpoint_id"]
        .as_str()
        .ok_or("c2")?
        .to_string();
    let c2_pkt = execute_search_command(
        &attack2,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some(&c2_id),
            spec: json!({}),
            workspace_root: Some(ws2.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    let c2_sha = c2_pkt["packet_sha256"].as_str().ok_or("sha")?.to_string();
    let c2_obj = c2_pkt["objective_id"]
        .as_str()
        .ok_or("objective_id")?
        .to_string();
    let c2_contract = c2_pkt["contract_digest"]
        .as_str()
        .ok_or("contract_digest")?
        .to_string();
    fs::create_dir_all(ws2.path().join("r"))?;
    let c2_bytes = serde_json::to_vec(&json!({
        "decision": "approve",
        "target_id": c2_id,
        "objective_id": c2_obj,
        "contract_digest": c2_contract,
        "packet_sha256": c2_sha,
        "reviewer_id": "rev-hyp-2",
        "subagent_id": "c-c2",
        "blocking_objections": [],
        "findings": {"openness": {"outcome": "supported_open"}},
        "notes": format!("Isolated review for {c2_id}")
    }))?;
    fs::write(ws2.path().join("r/c2.json"), &c2_bytes)?;
    let c2_art = compute_sha256_hex(&c2_bytes);
    r2 = run2(
        "review",
        None,
        json!({
            "target_id": c2_id,
            "kind": "result",
            "decision": "approve",
            "reviewer": {
                "id": "rev-hyp-2",
                "attestation_id": "isolated-same-family:c2",
                "isolated_subagent": {
                    "host": "antigravity",
                    "model_family": "google",
                    "subagent_id": "c-c2",
                    "blind_packet_sha256": c2_sha,
                    "artifact_path": "r/c2.json",
                    "artifact_sha256": c2_art,
                    "author_context_excluded": true
                }
            },
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        r2,
        "rv-c2",
    )?["revision"]
        .as_u64()
        .ok_or("r")?;
    r2 = run2(
        "accept",
        Some(&c2_id),
        json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": []
        }),
        r2,
        "acc-c2",
    )?["revision"]
        .as_u64()
        .ok_or("r")?;
    // Hypothesis route is NOT established -> complete MUST fail!
    let cls2_pkt = execute_search_command(
        &attack2,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some("objective-000001"),
            spec: json!({}),
            workspace_root: Some(ws2.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    assert!(
        cls2_pkt["packet"]["support_graph"].is_null(),
        "unestablished hypothesis route must not establish root proof support"
    );
    let comp_err = run2(
        "complete",
        None,
        json!({"acceptance_ids": ["acceptance-000001"], "deliverables": ["proof.tex"]}),
        r2,
        "comp-hyp",
    );
    assert!(
        comp_err.err().is_some_and(|e| e
            .to_string()
            .contains("root obligation lacks accepted proof")),
        "unestablished hypothesis route must block completion"
    );
    Ok(())
}

// Merge Criterion 3 (P0-4, P1-9): Imported review evidence cannot acquire instrumented provenance;
// math assignment verdicts must match verified JSON referee outputs; problem_v7 and scoped-review
// reject unverified cross-family/reserved provenance claims.
#[test]
fn criterion3_imported_review_boundary_output_decision_binding_and_provenance() -> TestResult {
    let ws = tempdir()?;
    let root = ws.path();
    let mut rev = init_problem_workspace(
        root,
        json!({
            "slug": "imported-boundary",
            "area": "math.CO",
            "field": "combinatorics",
            "authors": ["author-1"]
        }),
        0,
        "req-init",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = record_problem_statement(
        root,
        json!({
            "id": "stmt-1",
            "title": "Imported boundary test",
            "area": "math.CO",
            "statement": "For all integers n >= 1, f(n) >= n holds unconditionally.",
            "resolution_criteria": "Provide a complete proof for all n >= 1 or construct a counterexample.",
            "neighbours": []
        }),
        rev,
        "req-stmt",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = set_review_budget(root, Some(20), "boundary test", rev, "req-bud")?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = register_review_route(
        root,
        json!({
            "id": "route-imp",
            "adapter": "openai_responses_v1",
            "model": "gpt-6.3-astra",
            "endpoint": "https://api.openai.com/v1/responses",
            "configuration": {}
        }),
        rev,
        "req-rt",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    let probe_base = json!({
        "id": "probe-imp-1",
        "route_id": "route-imp",
        "status": "completed",
        "allowed_control": "allow-1",
        "evidence_control": "evid-1",
        "observed_text": "allow-1 evid-1",
        "excluded_sources_checked": EXCLUDED_SOURCES,
        "excluded_controls": [],
        "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
        "context_evidence": verified_context_evidence()
    });
    // Explicitly asserting origin: "instrumented" through imported boundary must fail.
    let mut forged_probe = probe_base.clone();
    forged_probe["origin"] = json!("instrumented");
    assert!(
        record_imported_route_probe(root, forged_probe, rev, "req-imp-forged")
            .err()
            .is_some_and(|e| e.to_string().contains("imported_origin_forbidden"))
    );

    // Ordinary file-mode import records origin: "imported" and CANNOT verify the route.
    let imp_probe = record_imported_route_probe(root, probe_base, rev, "req-imp-ok")?;
    assert_eq!(imp_probe["result"]["origin"], json!("imported"));
    assert_eq!(imp_probe["result"]["context_status"], json!("unverified"));
    rev = imp_probe["revision"].as_u64().ok_or("rev")?;
    let snap = ResearchStore::open(root, false)?.load_snapshot()?;
    let route_state = assess_route_state(&snap, "route-imp")?;
    assert_ne!(route_state["context_status"], json!("verified_for_route"));

    // Problem v7 must refuse cross_family_attested auxiliary claim without a verified route (P1-9).
    let artifacts = ResearchStore::open(root, false)?.build_artifact_store();
    let cas_ref = artifacts.put_bytes(b"derivation notes", "text/plain")?;
    let pv_err = validate_auxiliary_claims(
        &json!([{
            "id": "aux-1",
            "statement": "Auxiliary bound holds.",
            "strength_class": "strong_local",
            "weakest_sufficient": {"statement": "Auxiliary bound holds.", "surplus_justification": null},
            "support_ref": {
                "kind": "cas_artifact",
                "sha256": cas_ref.sha256,
                "path": cas_ref.path,
                "size": cas_ref.size,
                "media_type": cas_ref.media_type
            },
            "verification_standing": "cross_family_attested",
            "falsification_audit": {
                "reverse_direction_check": "checked converse",
                "checks": [{
                    "probe_kind": "boundary",
                    "description": "boundary check",
                    "artifact_ref": {
                        "kind": "cas_artifact",
                        "sha256": cas_ref.sha256,
                        "path": cas_ref.path,
                        "size": cas_ref.size,
                        "media_type": cas_ref.media_type
                    },
                    "result": "survived"
                }],
                "performer_independence": "independent_route",
                "outcome": "survived"
            }
        }]),
        &snap,
        &artifacts,
    );
    assert!(
        pv_err
            .as_ref()
            .err()
            .is_some_and(|e| e.to_string().contains("cross_family_route_unverified")),
        "problem_v7 must refuse cross_family_attested without a harness-verified review_route, got: {pv_err:?}"
    );

    // Imported review run and output correction also refuse origin: "instrumented".
    assert!(
        record_imported_review_run(
            root,
            json!({"id": "r1", "assignment_id": "a1", "origin": "instrumented"}),
            rev,
            "req-imp-run"
        )
        .err()
        .is_some_and(|e| e.to_string().contains("imported_origin_forbidden"))
    );
    assert!(
        record_imported_output_correction(
            root,
            json!({"id": "c1", "assignment_id": "a1", "route_id": "route-imp", "origin": "instrumented"}),
            rev,
            "req-imp-cor"
        )
        .err()
        .is_some_and(|e| e.to_string().contains("imported_origin_forbidden"))
    );

    // Scoped review rejects reserved assurance fields and derives server standing (P1-9).
    let scoped_err = record_scoped_review(
        root,
        json!({
            "id": "sr-forged",
            "candidate_digest": "a".repeat(64),
            "verdict": "ready",
            "assessor": {"id": "rev-1", "independent_route": true}
        }),
        rev,
        "req-sr-forged",
    );
    assert!(
        scoped_err
            .err()
            .is_some_and(|e| e.to_string().contains("scoped_review_reserved_field"))
    );

    // Math assignment verification must reject decision mismatch against verified JSON output (P0-4).
    let ws2 = tempdir()?;
    let p_rev = setup_parent_problem_store_with_verified_route(ws2.path())?;
    let attack_root = ws2.path().join("attack");
    let contract = build_contract("main-root");
    let srev = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "init",
            target: None,
            spec: contract.clone(),
            workspace_root: Some(ws2.path()),
            expected_revision: Some(0),
            request_id: Some("s-init"),
            is_check: false,
        },
    )?["revision"]
        .as_u64()
        .ok_or("srev")?;
    let srev = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "propose",
            target: None,
            spec: build_live_proposal(
                &attack_root,
                "analytic",
                "n1",
                contract["original_claim"].clone(),
                None,
                None,
            )?,
            workspace_root: Some(ws2.path()),
            expected_revision: Some(srev),
            request_id: Some("s-prop"),
            is_check: false,
        },
    )?["revision"]
        .as_u64()
        .ok_or("srev")?;
    let prop_pkt_out = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some("proposal-000001"),
            spec: json!({}),
            workspace_root: Some(ws2.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    let prop_pkt_sha = prop_pkt_out["packet_sha256"]
        .as_str()
        .ok_or("packet_sha256")?
        .to_string();
    let _ = seed_assignment_with_json_output(
        ws2.path(),
        SeededAssignment {
            asg_id: "asg-prop-reject",
            run_id: "run-prop-reject",
            role: "native_math",
            reviewer_id: "rev-1",
            context: json!({"target_id": "proposal-000001", "packet_sha256": prop_pkt_sha, "native_packet": prop_pkt_out["packet"]}),
            output_json: json!({
                "decision": "reject",
                "target_id": "proposal-000001",
                "packet_sha256": prop_pkt_sha,
                "blocking_objections": ["Missing base case."]
            }),
        },
        p_rev,
    )?;
    let mismatch_err = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: json!({
                "target_id": "proposal-000001",
                "kind": "proposal",
                "decision": "approve",
                "blocking_objections": [],
                "reviewer": {"id": "rev-1", "attestation_id": "review-assignment:asg-prop-reject"},
                "findings": {"statement": "claimed approve despite reject output"}
            }),
            workspace_root: Some(ws2.path()),
            expected_revision: Some(srev),
            request_id: Some("s-rv-mismatch"),
            is_check: false,
        },
    );
    assert!(
        mismatch_err
            .err()
            .is_some_and(|e| e.to_string().contains("attestation_decision_mismatch")),
        "search review approving over a rejected JSON referee output must fail"
    );
    Ok(())
}

// Merge Criterion 4 (P1-7, P1-8, P1-14): Option B delivery refuses proposal-only, acceptance-only,
// and closure-only isolated lineage with exact `isolated_same_family_delivery_unsupported`, does
// NOT false-refuse when an isolated review was superseded by a verified assignment, propagates
// adverse result review supersession, and distinguishes delivery destinations on retry.
#[test]
fn criterion4_option_b_delivery_lineage_supersession_and_destination_idempotency() -> TestResult {
    // Test three isolated-only lineage cases (proposal-only, acceptance-only, closure-only)
    // plus the clean superseded-isolated case.
    for mode in [
        "proposal_only_iso",
        "acceptance_only_iso",
        "closure_only_iso",
        "superseded_iso_ok",
    ] {
        let ws = tempdir()?;
        let verifier_td = tempdir()?;
        let verifier_dir = verifier_td.path().join("verifier");
        let mut p_rev = setup_parent_problem_store_with_verified_route(ws.path())?;
        let attack_root = ws.path().join("attack");
        let contract = build_contract("main-root");

        let run = |cmd: &str, target: Option<&str>, spec: Value, rev: u64, req_id: &str| {
            execute_search_command_in_verifier_dir(
                &attack_root,
                &SearchCommandRequest {
                    command: cmd,
                    target,
                    spec,
                    workspace_root: Some(ws.path()),
                    expected_revision: Some(rev),
                    request_id: Some(req_id),
                    is_check: false,
                },
                Some(&verifier_dir),
            )
        };

        let mut rev = run("init", None, contract.clone(), 0, "init")?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = run(
            "focus",
            None,
            json!({"session_id": "antigravity:s1", "focus_request_id": "f1"}),
            rev,
            "foc",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let prop = run(
            "propose",
            None,
            build_live_proposal(
                &attack_root,
                "analytic",
                "n1",
                contract["original_claim"].clone(),
                None,
                None,
            )?,
            rev,
            "prop",
        )?;
        rev = prop["revision"].as_u64().ok_or("rev")?;
        let prop_id = prop["result"]["proposal_id"]
            .as_str()
            .ok_or("pid")?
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
        let prop_pkt_sha = prop_pkt["packet_sha256"].as_str().ok_or("sha")?.to_string();

        // Proposal review
        if mode == "proposal_only_iso" || mode == "superseded_iso_ok" {
            let pkt_sha = prop_pkt_sha.clone();
            let art_sha = write_isolated_review_artifact(
                ws.path(),
                &IsolatedReviewArtifactSpec {
                    rel_path: "rev/prop-iso.json",
                    decision: "approve",
                    target_id: &prop_id,
                    packet_sha256: &pkt_sha,
                    reviewer_id: "iso-prop-rev",
                    subagent_id: "c-iso-prop",
                    openness_outcome: None,
                },
            )?;
            rev = run(
                "review",
                None,
                json!({
                    "target_id": prop_id,
                    "kind": "proposal",
                    "decision": "approve",
                    "reviewer": {
                        "id": "iso-prop-rev",
                        "attestation_id": "isolated-same-family:prop-1",
                        "isolated_subagent": {
                            "host": "antigravity",
                            "model_family": "google",
                            "subagent_id": "c-iso-prop",
                            "blind_packet_sha256": pkt_sha,
                            "artifact_path": "rev/prop-iso.json",
                            "artifact_sha256": art_sha,
                            "author_context_excluded": true
                        }
                    },
                    "findings": {"statement": "ok"}
                }),
                rev,
                "rv-prop-iso",
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
            if mode == "superseded_iso_ok" {
                // Supersede the isolated reviewer with a reject so ONLY the verified assignment authorizes admit.
                let rej_sha = write_isolated_review_artifact(
                    ws.path(),
                    &IsolatedReviewArtifactSpec {
                        rel_path: "rev/prop-iso-rej.json",
                        decision: "reject",
                        target_id: &prop_id,
                        packet_sha256: &pkt_sha,
                        reviewer_id: "iso-prop-rev",
                        subagent_id: "c-iso-prop-rej",
                        openness_outcome: None,
                    },
                )?;
                rev = run(
                    "review",
                    None,
                    json!({
                        "target_id": prop_id,
                        "kind": "proposal",
                        "decision": "reject",
                        "reviewer": {
                            "id": "iso-prop-rev",
                            "attestation_id": "isolated-same-family:prop-1-rej",
                            "isolated_subagent": {
                                "host": "antigravity",
                                "model_family": "google",
                                "subagent_id": "c-iso-prop-rej",
                                "blind_packet_sha256": pkt_sha,
                                "artifact_path": "rev/prop-iso-rej.json",
                                "artifact_sha256": rej_sha,
                                "author_context_excluded": true
                            }
                        },
                        "findings": {"statement": "withdrawn"}
                    }),
                    rev,
                    "rv-prop-iso-rej",
                )?["revision"]
                    .as_u64()
                    .ok_or("rev")?;
            }
        }
        if mode != "proposal_only_iso" {
            p_rev = seed_assignment_with_json_output(
                ws.path(),
                SeededAssignment {
                    asg_id: "asg-prop",
                    run_id: "run-prop",
                    role: "native_math",
                    reviewer_id: "rev-prop",
                    context: json!({"target_id": prop_id, "packet_sha256": prop_pkt_sha, "native_packet": prop_pkt["packet"]}),
                    output_json: json!({
                        "decision": "approve",
                        "target_id": prop_id,
                        "packet_sha256": prop_pkt_sha,
                        "blocking_objections": []
                    }),
                },
                p_rev,
            )?;
            rev = run(
                "review",
                None,
                json!({
                    "target_id": prop_id,
                    "kind": "proposal",
                    "decision": "approve",
                    "reviewer": {"id": "rev-prop", "attestation_id": "review-assignment:asg-prop"},
                    "findings": {"statement": "ok"}
                }),
                rev,
                "rv-prop-attested",
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
        }

        let adm = run("admit", Some(&prop_id), json!({}), rev, "adm")?;
        rev = adm["revision"].as_u64().ok_or("rev")?;
        let node_id = adm["result"]["node_id"].as_str().ok_or("nid")?.to_string();
        rev = run(
            "begin",
            Some(&node_id),
            json!({"move": 1, "author_id": "author-1"}),
            rev,
            "beg",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let ev_sha = write_pass_step_evidence(&attack_root, "n1", "step-1", &verifier_dir)?;
        let ckpt = run(
            "checkpoint",
            Some(&node_id),
            json!({
                "kind": "proof",
                "obligation_id": "obligation-000001",
                "claim": contract["original_claim"],
                "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
                "evidence_digests": [ev_sha]
            }),
            rev,
            "ckpt",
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
                workspace_root: Some(ws.path()),
                expected_revision: None,
                request_id: None,
                is_check: false,
            },
        )?;
        let ckpt_sha = ckpt_pkt["checkpoint_sha256"]
            .as_str()
            .ok_or("sha")?
            .to_string();
        let ckpt_objective_id = ckpt_pkt["objective_id"]
            .as_str()
            .ok_or("objective_id")?
            .to_string();
        let ckpt_contract_digest = ckpt_pkt["contract_digest"]
            .as_str()
            .ok_or("contract_digest")?
            .to_string();

        // Acceptance review
        if mode == "acceptance_only_iso" {
            fs::create_dir_all(ws.path().join("rev"))?;
            let art_bytes = serde_json::to_vec(&json!({
                "decision": "approve",
                "target_id": ckpt_id,
                "objective_id": ckpt_objective_id,
                "contract_digest": ckpt_contract_digest,
                "packet_sha256": ckpt_sha,
                "reviewer_id": "iso-acc-rev",
                "subagent_id": "c-iso-acc",
                "blocking_objections": [],
                "findings": {"openness": {"outcome": "supported_open"}},
                "notes": format!("Isolated review for {ckpt_id}")
            }))?;
            fs::write(ws.path().join("rev/acc-iso.json"), &art_bytes)?;
            let art_sha = compute_sha256_hex(&art_bytes);
            rev = run(
                "review",
                None,
                json!({
                    "target_id": ckpt_id,
                    "kind": "result",
                    "decision": "approve",
                    "reviewer": {
                        "id": "iso-acc-rev",
                        "attestation_id": "isolated-same-family:acc-1",
                        "isolated_subagent": {
                            "host": "antigravity",
                            "model_family": "google",
                            "subagent_id": "c-iso-acc",
                            "blind_packet_sha256": ckpt_sha,
                            "artifact_path": "rev/acc-iso.json",
                            "artifact_sha256": art_sha,
                            "author_context_excluded": true
                        }
                    },
                    "findings": {"openness": {"outcome": "supported_open"}}
                }),
                rev,
                "rv-acc-iso",
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
        } else {
            p_rev = seed_assignment_with_json_output(
                ws.path(),
                SeededAssignment {
                    asg_id: "asg-acc",
                    run_id: "run-acc",
                    role: "result",
                    reviewer_id: "rev-acc",
                    context: json!({
                        "objective_id": ckpt_objective_id,
                        "contract_digest": ckpt_contract_digest,
                        "checkpoint_sha256": ckpt_sha,
                        "packet_sha256": ckpt_sha,
                        "native_packet": ckpt_pkt["packet"]
                    }),
                    output_json: json!({
                        "decision": "approve",
                        "objective_id": ckpt_objective_id,
                        "contract_digest": ckpt_contract_digest,
                        "target_id": ckpt_id,
                        "packet_sha256": ckpt_sha,
                        "checkpoint_sha256": ckpt_sha,
                        "blocking_objections": [],
                        "findings": {"openness": {"outcome": "supported_open"}}
                    }),
                },
                p_rev,
            )?;
            rev = run(
                "review",
                None,
                json!({
                    "target_id": ckpt_id,
                    "kind": "result",
                    "decision": "approve",
                    "reviewer": {"id": "rev-acc", "attestation_id": "review-assignment:asg-acc"},
                    "findings": {"openness": {"outcome": "supported_open"}}
                }),
                rev,
                "rv-acc-att",
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
        }

        let acc = run(
            "accept",
            Some(&ckpt_id),
            json!({
                "outcome": "proof",
                "classification": "analytical",
                "standard": "reviewed",
                "dependency_ids": []
            }),
            rev,
            "acc",
        )?;
        rev = acc["revision"].as_u64().ok_or("rev")?;
        let acc_id = acc["result"]["acceptance_id"]
            .as_str()
            .ok_or("aid")?
            .to_string();

        // Closure review
        let cls_pkt = execute_search_command(
            &attack_root,
            &SearchCommandRequest {
                command: "review-packet",
                target: Some("objective-000001"),
                spec: json!({}),
                workspace_root: Some(ws.path()),
                expected_revision: None,
                request_id: None,
                is_check: false,
            },
        )?;
        let cls_sha = cls_pkt["packet_sha256"].as_str().ok_or("sha")?.to_string();
        if mode == "closure_only_iso" {
            let art_sha = write_isolated_review_artifact(
                ws.path(),
                &IsolatedReviewArtifactSpec {
                    rel_path: "rev/cls-iso.json",
                    decision: "approve",
                    target_id: "objective-000001",
                    packet_sha256: &cls_sha,
                    reviewer_id: "iso-cls-rev",
                    subagent_id: "c-iso-cls",
                    openness_outcome: Some("supported_open"),
                },
            )?;
            rev = run(
                "review",
                None,
                json!({
                    "target_id": "objective-000001",
                    "kind": "result",
                    "decision": "approve",
                    "reviewer": {
                        "id": "iso-cls-rev",
                        "attestation_id": "isolated-same-family:cls-1",
                        "isolated_subagent": {
                            "host": "antigravity",
                            "model_family": "google",
                            "subagent_id": "c-iso-cls",
                            "blind_packet_sha256": cls_sha,
                            "artifact_path": "rev/cls-iso.json",
                            "artifact_sha256": art_sha,
                            "author_context_excluded": true
                        }
                    },
                    "findings": {"openness": {"outcome": "supported_open"}}
                }),
                rev,
                "rv-cls-iso",
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
        } else {
            let _ = seed_assignment_with_json_output(
                ws.path(),
                SeededAssignment {
                    asg_id: "asg-cls",
                    run_id: "run-cls",
                    role: "result",
                    reviewer_id: "rev-cls",
                    context: json!({"objective_id": "objective-000001", "packet_sha256": cls_sha, "native_packet": cls_pkt["packet"]}),
                    output_json: json!({
                        "decision": "approve",
                        "target_id": "objective-000001",
                        "packet_sha256": cls_sha,
                        "blocking_objections": [],
                        "findings": {"openness": {"outcome": "supported_open"}}
                    }),
                },
                p_rev,
            )?;
            rev = run(
                "review",
                None,
                json!({
                    "target_id": "objective-000001",
                    "kind": "result",
                    "decision": "approve",
                    "reviewer": {"id": "rev-cls", "attestation_id": "review-assignment:asg-cls"},
                    "findings": {"openness": {"outcome": "supported_open"}}
                }),
                rev,
                "rv-cls-att",
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
        }

        rev = run(
            "complete",
            None,
            json!({"acceptance_ids": [acc_id], "deliverables": ["proof.tex"]}),
            rev,
            "comp",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;

        let del_attempt = run(
            "deliver-attempt",
            None,
            json!({"workspace": ws.path().display().to_string()}),
            rev,
            "del-att",
        );
        let del_closure = run(
            "deliver-closure",
            None,
            json!({"workspace": ws.path().display().to_string()}),
            rev,
            "del-cls",
        );
        if mode == "superseded_iso_ok" {
            let att_rcpt = del_attempt?;
            let att_rev = att_rcpt["revision"].as_u64().ok_or("rev")?;
            let _ = run(
                "deliver-closure",
                None,
                json!({"workspace": ws.path().display().to_string()}),
                att_rev,
                "del-cls-ok",
            )?;
            // Retrying deliver-attempt with same request_id to a DIFFERENT workspace must conflict (P1-14).
            let other_ws = tempdir()?;
            let _ = setup_parent_problem_store_with_verified_route(other_ws.path())?;
            let diff_dest_err = execute_search_command(
                &attack_root,
                &SearchCommandRequest {
                    command: "deliver-attempt",
                    target: None,
                    spec: json!({"workspace": other_ws.path().display().to_string()}),
                    workspace_root: Some(other_ws.path()),
                    expected_revision: None,
                    request_id: Some("del-att"),
                    is_check: false,
                },
            );
            assert!(
                diff_dest_err
                    .err()
                    .is_some_and(|e| e.to_string().contains("request_id_conflict")),
                "retrying delivery to a different destination workspace must return request_id_conflict"
            );
        } else {
            assert!(
                del_attempt.err().is_some_and(|e| e
                    .to_string()
                    .contains("isolated_same_family_delivery_unsupported")),
                "mode '{mode}': deliver-attempt must fail with isolated_same_family_delivery_unsupported"
            );
            assert!(
                del_closure.err().is_some_and(|e| e
                    .to_string()
                    .contains("isolated_same_family_delivery_unsupported")),
                "mode '{mode}': deliver-closure must fail with isolated_same_family_delivery_unsupported"
            );
        }
    }
    Ok(())
}

// Merge Criterion 5 (P1-10, P1-11, P1-12): Rendered multi-level tree (creating SEARCH_TREE.md)
// supports native status, child finish, reconcile syncing FINISHED.json into managed state,
// blocking begin/admit on finished nodes, and parent finish cleanly.
#[test]
fn criterion5_rendered_multilevel_tree_status_finish_reconcile_and_gates() -> TestResult {
    let ws = tempdir()?;
    let attack_root = ws.path().join("attack");
    let contract = build_contract("main-root");

    let run = |cmd: &str, target: Option<&str>, spec: Value, rev: u64, req_id: &str| {
        execute_search_command(
            &attack_root,
            &SearchCommandRequest {
                command: cmd,
                target,
                spec,
                workspace_root: Some(ws.path()),
                expected_revision: Some(rev),
                request_id: Some(req_id),
                is_check: false,
            },
        )
    };

    let mut rev = run("init", None, contract.clone(), 0, "init")?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let mut node_ids = Vec::new();
    let mut parent: Option<String> = None;
    for (idx, slug) in ["lvl0", "lvl1", "lvl2"].iter().enumerate() {
        let claim = json!({
            "statement": format!("Claim for {slug}."),
            "quantifiers": ["forall n >= 1"],
            "assumption_ids": ["A1"],
            "proof_policy": "reviewed",
            "scope": {"kind": "named", "name": slug}
        });
        let prop = run(
            "propose",
            None,
            build_live_proposal(
                &attack_root,
                "algebraic",
                slug,
                claim,
                parent.as_deref(),
                None,
            )?,
            rev,
            &format!("prop-{idx}"),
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
                workspace_root: Some(ws.path()),
                expected_revision: None,
                request_id: None,
                is_check: false,
            },
        )?;
        let sha = pkt["packet_sha256"].as_str().ok_or("sha")?.to_string();
        let art = write_isolated_review_artifact(
            ws.path(),
            &IsolatedReviewArtifactSpec {
                rel_path: &format!("rev/p-{idx}.json"),
                decision: "approve",
                target_id: &pid,
                packet_sha256: &sha,
                reviewer_id: &format!("rev-{idx}"),
                subagent_id: &format!("sub-{idx}"),
                openness_outcome: None,
            },
        )?;
        rev = run(
            "review",
            None,
            json!({
                "target_id": pid,
                "kind": "proposal",
                "decision": "approve",
                "reviewer": {
                    "id": format!("rev-{idx}"),
                    "attestation_id": format!("isolated-same-family:p-{idx}"),
                    "isolated_subagent": {
                        "host": "antigravity",
                        "model_family": "google",
                        "subagent_id": format!("sub-{idx}"),
                        "blind_packet_sha256": sha,
                        "artifact_path": format!("rev/p-{idx}.json"),
                        "artifact_sha256": art,
                        "author_context_excluded": true
                    }
                },
                "findings": {"statement": "ok"}
            }),
            rev,
            &format!("rv-{idx}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let adm = run("admit", Some(&pid), json!({}), rev, &format!("adm-{idx}"))?;
        rev = adm["revision"].as_u64().ok_or("rev")?;
        let nid = adm["result"]["node_id"].as_str().ok_or("nid")?.to_string();
        parent = Some(nid.clone());
        node_ids.push(nid);
    }

    // Render creates SEARCH_TREE.md (a regular file in attack_root).
    rev = run("render", None, json!({}), rev, "req-render")?["revision"]
        .as_u64()
        .ok_or("rev")?;
    assert!(attack_root.join("SEARCH_TREE.md").is_file());

    // P1-10: native compute_attack_status MUST NOT fail with NotADirectory on SEARCH_TREE.md!
    let st_lvl2 = compute_attack_status(&attack_root, "lvl2")?;
    assert_eq!(st_lvl2["parent"], json!("lvl1"));
    assert_eq!(st_lvl2["ancestors"], json!(["lvl1", "lvl0"]));
    assert_eq!(st_lvl2["depth"], json!(2));

    for slug in ["lvl0", "lvl1", "lvl2"] {
        let dir = attack_root.join(slug);
        fs::copy(dir.join("study/novelty.md"), dir.join("novelty.md"))?;
    }

    // Finish leaf lvl2 natively, then reconcile managed controller state (P1-11).
    finish_attack(&attack_root, "lvl2")?;
    // Even BEFORE reconcile, `begin` on lvl2 must refuse because units/FINISHED.json exists on disk!
    let beg_before_reconcile = run(
        "begin",
        Some(&node_ids[2]),
        json!({"move": 1, "author_id": "author-1"}),
        rev,
        "beg-lvl2-pre",
    );
    assert!(
        beg_before_reconcile
            .err()
            .is_some_and(|e| e.to_string().contains("node_finished"))
    );

    let rec = run("reconcile", None, json!({}), rev, "req-reconcile")?;
    rev = rec["revision"].as_u64().ok_or("rev")?;
    assert_eq!(rec["result"]["reconciled_nodes"], json!([node_ids[2]]));

    // After reconcile, `begin` on finished lvl2 is still refused cleanly.
    let beg_after_reconcile = run(
        "begin",
        Some(&node_ids[2]),
        json!({"move": 1, "author_id": "author-1"}),
        rev,
        "beg-lvl2-post",
    );
    assert!(
        beg_after_reconcile
            .err()
            .is_some_and(|e| e.to_string().contains("node_finished"))
    );

    // Admitting a child under finished lvl2 must be refused with parent_already_finished.
    let child_prop = run(
        "propose",
        None,
        build_live_proposal(
            &attack_root,
            "algebraic",
            "lvl3",
            json!({
                "statement": "Claim for lvl3.",
                "quantifiers": ["forall n >= 1"],
                "assumption_ids": ["A1"],
                "proof_policy": "reviewed",
                "scope": {"kind": "named", "name": "lvl3"}
            }),
            Some(&node_ids[2]),
            None,
        )?,
        rev,
        "prop-lvl3",
    )?;
    rev = child_prop["revision"].as_u64().ok_or("rev")?;
    let p3_id = child_prop["result"]["proposal_id"]
        .as_str()
        .ok_or("p3")?
        .to_string();
    let p3_pkt = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some(&p3_id),
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    let p3_sha = p3_pkt["packet_sha256"].as_str().ok_or("sha")?.to_string();
    let p3_art = write_isolated_review_artifact(
        ws.path(),
        &IsolatedReviewArtifactSpec {
            rel_path: "rev/p3.json",
            decision: "approve",
            target_id: &p3_id,
            packet_sha256: &p3_sha,
            reviewer_id: "rev-3",
            subagent_id: "sub-3",
            openness_outcome: None,
        },
    )?;
    rev = run(
        "review",
        None,
        json!({
            "target_id": p3_id,
            "kind": "proposal",
            "decision": "approve",
            "reviewer": {
                "id": "rev-3",
                "attestation_id": "isolated-same-family:p3",
                "isolated_subagent": {
                    "host": "antigravity",
                    "model_family": "google",
                    "subagent_id": "sub-3",
                    "blind_packet_sha256": p3_sha,
                    "artifact_path": "rev/p3.json",
                    "artifact_sha256": p3_art,
                    "author_context_excluded": true
                }
            },
            "findings": {"statement": "ok"}
        }),
        rev,
        "rv-p3",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let adm_under_finished = run("admit", Some(&p3_id), json!({}), rev, "adm-lvl3");
    assert!(
        adm_under_finished
            .err()
            .is_some_and(|e| e.to_string().contains("parent_already_finished"))
    );

    // Finish lvl1 and lvl0 natively after render -> succeeds cleanly.
    finish_attack(&attack_root, "lvl1")?;
    finish_attack(&attack_root, "lvl0")?;
    Ok(())
}

// Merge Criterion 6 (P1-13): Frozen 0.95.0 tree.json (lacking policy_version) containing a
// superseded historical review and custom acceptance_ids order replays with exact original
// closure_digest and attempt summary digest.
#[test]
fn criterion6_frozen_0950_tree_replays_with_exact_original_digests() -> TestResult {
    let ws = tempdir()?;
    let attack_root = ws.path().join("attack");
    fs::create_dir_all(attack_root.join(".search"))?;
    let contract = build_contract("main-root");

    let prop_spec = build_proposal(
        "analytic",
        "node-a",
        contract["original_claim"].clone(),
        None,
        None,
    );
    let rev_prop_approve = json!({
        "target_id": "proposal-000001",
        "kind": "proposal",
        "decision": "approve",
        "reviewer": {"id": "rev-1", "attestation_id": "review-assignment:asg-1"},
        "findings": {"statement": "ok"}
    });
    let rev_prop_later_reject = json!({
        "target_id": "proposal-000001",
        "kind": "proposal",
        "decision": "reject",
        "reviewer": {"id": "rev-1", "attestation_id": "review-assignment:asg-1-rej"},
        "findings": {"statement": "later concern"}
    });
    let ckpt_spec = json!({
        "kind": "proof",
        "obligation_id": "obligation-000001",
        "claim": contract["original_claim"],
        "origin": {"kind": "journal_move", "move": 1},
        "evidence_digests": ["a".repeat(64)]
    });
    let rev_res_approve = json!({
        "target_id": "checkpoint-000001",
        "kind": "result",
        "decision": "approve",
        "reviewer": {"id": "rev-2", "attestation_id": "review-assignment:asg-2"},
        "findings": {"openness": {"outcome": "supported_open"}}
    });
    let rev_res_later_reject = json!({
        "target_id": "checkpoint-000001",
        "kind": "result",
        "decision": "reject",
        "reviewer": {"id": "rev-2", "attestation_id": "review-assignment:asg-2-rej"},
        "findings": {"openness": {"outcome": "unresolved"}}
    });
    let acc_spec = json!({
        "outcome": "proof",
        "classification": "analytical",
        "standard": "reviewed",
        "dependency_ids": []
    });
    let rev_cls = json!({
        "target_id": "objective-000001",
        "kind": "result",
        "decision": "approve",
        "reviewer": {"id": "rev-3", "attestation_id": "review-assignment:asg-3"},
        "findings": {"openness": {"outcome": "supported_open"}}
    });
    // Legacy 0.95.0 complete event with omitted acceptance_ids (defaulting to []).
    let comp_spec = json!({"deliverables": ["proof.tex"]});

    // Compute the exact 0.95.0 closure digest expected from the frozen spec.
    let mut cls_review = rev_cls.clone();
    if let Some(obj) = cls_review.as_object_mut() {
        obj.insert("id".into(), json!("review-000005"));
    }
    let expected_v0950_closure = json!({
        "schema_version": 2,
        "acceptance_ids": [],
        "deliverables": ["proof.tex"],
        "openness": {"outcome": "supported_open"},
        "review": cls_review,
    });
    let expected_v0950_closure_digest = compute_canonical_digest(&expected_v0950_closure)?;

    let contract_digest = compute_canonical_digest(&contract)?;
    let make_v0950_ev = |seq: u64,
                         req: &str,
                         cmd: &str,
                         target: Option<&str>,
                         spec: Value,
                         result: Value|
     -> Result<Value, Box<dyn Error>> {
        let dig = compute_canonical_digest(&spec)?;
        Ok(json!({
            "sequence": seq,
            "request_id": req,
            "kind": "service_operation",
            "payload": {
                "command": cmd,
                "target": target,
                "spec_digest": dig,
                "spec": spec,
                "result": result
            }
        }))
    };
    let focus_spec = json!({"session_id": "codex:s0", "focus_request_id": "f0"});
    let begin_spec = json!({"move": 1, "author_id": "author-1", "runs_used": 1});
    let frozen_tree = json!({
        "schema_version": 1,
        "objective_id": "objective-000001",
        "contract": contract,
        "events": [
            make_v0950_ev(1, "r1", "init", None, contract, json!({"objective_id": "objective-000001", "contract_digest": contract_digest, "root_obligation": "obligation-000001"}))?,
            make_v0950_ev(2, "r2", "focus", None, focus_spec, json!({"focus": "focused", "session_id": "codex:s0"}))?,
            make_v0950_ev(3, "r3", "propose", None, prop_spec, json!({"proposal_id": "proposal-000001", "obligation_id": "obligation-000001"}))?,
            make_v0950_ev(4, "r4", "review", None, rev_prop_approve, json!({"review_id": "review-000001"}))?,
            make_v0950_ev(5, "r5", "review", None, rev_prop_later_reject, json!({"review_id": "review-000002"}))?,
            make_v0950_ev(6, "r6", "admit", Some("proposal-000001"), json!({}), json!({"node_id": "node-000001", "account_id": "account-000001", "slug": "node-a"}))?,
            make_v0950_ev(7, "r7", "begin", Some("node-000001"), begin_spec, json!({"node_id": "node-000001", "move_id": "move-node-000001-1"}))?,
            make_v0950_ev(8, "r8", "checkpoint", Some("node-000001"), ckpt_spec, json!({"checkpoint_id": "checkpoint-000001"}))?,
            make_v0950_ev(9, "r9", "review", None, rev_res_approve, json!({"review_id": "review-000003"}))?,
            make_v0950_ev(10, "r10", "review", None, rev_res_later_reject, json!({"review_id": "review-000004"}))?,
            make_v0950_ev(11, "r11", "accept", Some("checkpoint-000001"), acc_spec, json!({"acceptance_id": "acceptance-000001", "claims_openness": true}))?,
            make_v0950_ev(12, "r12", "review", None, rev_cls, json!({"review_id": "review-000005"}))?,
            make_v0950_ev(13, "r13", "complete", None, comp_spec, json!({"proof_status": "proved", "execution_status": "resolved", "closure_digest": expected_v0950_closure_digest}))?,
        ]
    });
    fs::write(
        attack_root.join(".search/tree.json"),
        serde_json::to_vec_pretty(&frozen_tree)?,
    )?;

    let pkt = execute_search_command(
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
    assert_eq!(pkt["summary"]["state"]["proof_status"], json!("proved"));
    assert_eq!(
        pkt["summary"]["state"]["closure_digest"],
        json!(expected_v0950_closure_digest),
        "frozen 0.95.0 tree must replay with exact original closure digest"
    );
    Ok(())
}

// Merge Criterion 7 (P1-15): Missing or corrupted handoff integrity metadata always produces an
// audit finding (`handoff_metadata_missing`), and tampered event `spec_digest` fails replay.
#[test]
fn criterion7_corrupt_handoff_metadata_and_event_spec_digest_fail_closed() -> TestResult {
    let ws = tempdir()?;
    let attack_root = ws.path().join("attack");
    fs::create_dir_all(ws.path().join("handoffs"))?;
    fs::create_dir_all(ws.path().join("work"))?;
    fs::write(ws.path().join("handoffs/h.md"), "# Spin-off\n")?;
    fs::write(ws.path().join("work/v.py"), "assert True\n")?;

    let mut rev = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "init",
            target: None,
            spec: build_contract("main-root"),
            workspace_root: Some(ws.path()),
            expected_revision: Some(0),
            request_id: Some("init"),
            is_check: false,
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "handoff",
            target: None,
            spec: json!({
                "title": "Spin-off result",
                "claim": "Standalone lemma.",
                "proof_status": "proved",
                "handoff_path": "handoffs/h.md",
                "verification_scripts": ["work/v.py"],
                "scope": "Bounded family.",
                "caveats": ["Standalone bounded lemma; parent objective remains open."]
            }),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("ho-1"),
            is_check: false,
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    assert_eq!(rev, 2);

    // Strip handoff_sha256 & verified_scripts from tree.json admission alone -> replay fails closed with result mismatch (P1-4).
    let tree_path = attack_root.join(".search/tree.json");
    let mut tree_doc: Value = serde_json::from_slice(&fs::read(&tree_path)?)?;
    tree_doc["events"][1]["payload"]["admission"] = json!({});
    write_atomic_bytes(&tree_path, &serde_json::to_vec(&tree_doc)?, false)?;
    let replay_result_err = execute_search_command(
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
    );
    assert!(
        replay_result_err
            .err()
            .is_some_and(|e| e.to_string().contains("tree_event_result_mismatch")),
        "stripping admission without matching result must fail replay"
    );

    // Strip matching result metadata as well (simulating an unattested legacy handoff) -> audit catches handoff_metadata_missing.
    tree_doc["events"][1]["payload"]["result"] = json!({
        "handoff_id": "handoff-000001",
        "handoff_path": "handoffs/h.md",
        "handoff_sha256": Value::Null,
        "verified_scripts": [],
        "proof_status": "open",
        "execution_status": "needs_replan"
    });
    write_atomic_bytes(&tree_path, &serde_json::to_vec(&tree_doc)?, false)?;

    let audit = execute_search_command(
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
    assert_eq!(audit["ok"], json!(false));
    let findings = audit["findings"].as_array().ok_or("findings")?;
    assert!(
        findings
            .iter()
            .any(|f| f["code"] == json!("handoff_metadata_missing")),
        "missing handoff metadata must report handoff_metadata_missing: {findings:?}"
    );

    // Tamper event spec_digest -> replay must fail closed with tree_event_digest_mismatch.
    tree_doc["events"][1]["payload"]["spec_digest"] = json!("0".repeat(64));
    write_atomic_bytes(&tree_path, &serde_json::to_vec(&tree_doc)?, false)?;
    let replay_err = execute_search_command(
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
    );
    assert!(
        replay_err
            .err()
            .is_some_and(|e| e.to_string().contains("tree_event_digest_mismatch"))
    );
    Ok(())
}

// Merge Criterion 8 (P1-2, P1-3, P1-4): Execution bindings enforce admitted identity, Unicode/case
// and output-vs-script staging safety, and mandatory vs optional output completeness.
#[tokio::test]
async fn criterion8_binding_admission_enforcement_staging_collisions_and_outputs() -> TestResult {
    let ws = tempdir()?;
    let _ = init_study_workspace(ws.path(), "exec-contract", None)?;
    fs::create_dir_all(ws.path().join("experiment/code"))?;
    fs::create_dir_all(ws.path().join("experiment/data"))?;
    let prog_bytes = b"import json, os\nos.makedirs('results', exist_ok=True)\nwith open('results/metric.json', 'w') as f:\n    json.dump({'metric': 3.25}, f)\nprint(json.dumps({'metric': 999.0}))\n";
    fs::write(ws.path().join("experiment/code/run.py"), prog_bytes)?;
    let prog_sha = compute_sha256_hex(prog_bytes);
    fs::write(ws.path().join("experiment/data/a.csv"), b"x\n1\n")?;

    let mut rev = record_execution_admission(
        ws.path(),
        json!({
            "id": "adm-1",
            "cycle_id": "cycle-1",
            "command": {
                "argv": [
                    "python3",
                    ws.path().join("experiment/code/run.py").display().to_string()
                ],
                "program": {"sha256": prog_sha},
                "seed": 7
            }
        }),
        0,
        "req-adm-1",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Immutable admission rejects conflicting update.
    assert!(
        record_execution_admission(
            ws.path(),
            json!({"id": "adm-1", "cycle_id": "cycle-2"}),
            rev,
            "req-adm-conflict"
        )
        .err()
        .is_some_and(|e| e.to_string().contains("execution_admission_conflict"))
    );

    // Seed mismatch rejected.
    let bad_seed = RunBindingRequest {
        admission_id: "adm-1".into(),
        cycle_id: None,
        script: "code/run.py".into(),
        backend: "local".into(),
        timeout_seconds: 15.0,
        seed: Some(99),
        inputs: vec![],
        declared_outputs: None,
        outputs: None,
        metric_output: None,
        interpreter: None,
        args: None,
        usage_unit: None,
    };
    assert!(
        bind_experiment_run_request(ws.path(), &bad_seed, rev, "req-bad-seed", false)
            .err()
            .is_some_and(|e| e.to_string().contains("seed_mismatch"))
    );

    // Interpreter mismatch rejected.
    let bad_interp = RunBindingRequest {
        seed: Some(7),
        interpreter: Some("ruby".into()),
        ..bad_seed.clone()
    };
    assert!(
        bind_experiment_run_request(ws.path(), &bad_interp, rev, "req-bad-interp", false)
            .err()
            .is_some_and(|e| e.to_string().contains("interpreter_mismatch"))
    );

    // Output path colliding with staged script rejected (P1-3).
    let out_collide = RunBindingRequest {
        seed: Some(7),
        interpreter: None,
        declared_outputs: Some(vec!["code/run.py".into()]),
        ..bad_seed.clone()
    };
    assert!(
        bind_experiment_run_request(ws.path(), &out_collide, rev, "req-out-col", false)
            .err()
            .is_some_and(|e| e.to_string().contains("staging_collision"))
    );

    // Case-insensitive input collision rejected (P1-3).
    fs::write(ws.path().join("experiment/data/A.csv"), b"x\n2\n")?;
    let case_collide = RunBindingRequest {
        seed: Some(7),
        inputs: vec![
            "experiment/data/a.csv".into(),
            "experiment/data/A.csv".into(),
        ],
        ..bad_seed.clone()
    };
    assert!(
        bind_experiment_run_request(ws.path(), &case_collide, rev, "req-case-col", false)
            .err()
            .is_some_and(|e| e.to_string().contains("staging_collision"))
    );

    // Mandatory missing declared output sets ok=false and records missing_outputs (P1-4).
    let bind_missing = RunBindingRequest {
        admission_id: "adm-1".into(),
        cycle_id: None,
        script: "code/run.py".into(),
        backend: "local".into(),
        timeout_seconds: 15.0,
        seed: Some(7),
        inputs: vec![],
        declared_outputs: None,
        outputs: Some(vec![
            RunOutputEntry::Spec(DeclaredOutputSpec {
                id: Some("primary_metric".into()),
                requirement_id: Some("req-m".into()),
                path: "results/metric.json".into(),
                media_type: Some("application/json".into()),
                optional: false,
            }),
            RunOutputEntry::Spec(DeclaredOutputSpec {
                id: Some("required_absent".into()),
                requirement_id: Some("req-a".into()),
                path: "results/missing.json".into(),
                media_type: Some("application/json".into()),
                optional: false,
            }),
        ]),
        metric_output: Some("results/metric.json".into()),
        interpreter: None,
        args: None,
        usage_unit: None,
    };
    rev = bind_experiment_run_request(ws.path(), &bind_missing, rev, "req-bind-miss", false)?
        ["revision"]
        .as_u64()
        .ok_or("rev")?;
    let summary_missing = run_admitted_experiment(
        ws.path(),
        &RunExperimentOptions {
            admission_id: "adm-1".into(),
            script: "code/run.py".into(),
            backend: "local".into(),
            timeout_seconds: 15.0,
            seed: Some(7),
            stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            expected_revision: None,
            request_id: "req-run-miss".into(),
        },
    )
    .await?;
    // Explicit metric_output (3.25) took precedence over stdout (999.0), and missing required output forced ok=false!
    assert_eq!(summary_missing["metric"], json!(3.25));
    assert_eq!(summary_missing["ok"], json!(false));
    assert_eq!(
        summary_missing["missing_outputs"],
        json!(["work/results/missing.json"])
    );

    // Rebinding after launch must be refused (P1-2).
    let snap_after = ResearchStore::open(ws.path(), false)?.load_snapshot()?;
    let rebind_err = bind_experiment_run_request(
        ws.path(),
        &bind_missing,
        snap_after.revision,
        "req-rebind-post",
        false,
    );
    assert!(
        rebind_err
            .err()
            .is_some_and(|e| e.to_string().contains("admission_already_claimed"))
    );

    // Optional missing output allows ok=true and persists verified CAS output descriptors!
    let bind_opt = RunBindingRequest {
        admission_id: "adm-opt".into(),
        cycle_id: Some("cycle-1".into()),
        script: "code/run.py".into(),
        backend: "local".into(),
        timeout_seconds: 15.0,
        seed: Some(7),
        inputs: vec![],
        declared_outputs: None,
        outputs: Some(vec![
            RunOutputEntry::Spec(DeclaredOutputSpec {
                id: Some("primary_metric".into()),
                requirement_id: Some("req-m".into()),
                path: "results/metric.json".into(),
                media_type: Some("application/json".into()),
                optional: false,
            }),
            RunOutputEntry::Spec(DeclaredOutputSpec {
                id: Some("optional_plot".into()),
                requirement_id: None,
                path: "plots/optional.svg".into(),
                media_type: Some("image/svg+xml".into()),
                optional: true,
            }),
        ]),
        metric_output: Some("results/metric.json".into()),
        interpreter: None,
        args: None,
        usage_unit: None,
    };
    let _ = bind_experiment_run_request(
        ws.path(),
        &bind_opt,
        snap_after.revision,
        "req-bind-opt",
        false,
    )?;
    let summary_opt = run_admitted_experiment(
        ws.path(),
        &RunExperimentOptions {
            admission_id: "adm-opt".into(),
            script: "code/run.py".into(),
            backend: "local".into(),
            timeout_seconds: 15.0,
            seed: Some(7),
            stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            expected_revision: None,
            request_id: "req-run-opt".into(),
        },
    )
    .await?;
    assert_eq!(summary_opt["ok"], json!(true));
    assert_eq!(summary_opt["metric"], json!(3.25));
    let _ = rev;
    Ok(())
}

// Merge Criterion 9 (P2-8, P2-9): Eligible startup-sync tests exercising wiremock 404 6h cooldown
// persistence, update lock contention, installed-target downgrade refusal, and Ask suppression on
// machine-readable commands even with verbose/TTY enabled.
#[tokio::test]
async fn criterion9_eligible_startup_sync_cooldown_lock_downgrade_and_quiet_ask() -> TestResult {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/exactory--v0.95.1/SHA256SUMS"))
        .respond_with(ResponseTemplate::new(404))
        .expect(1)
        .mount(&server)
        .await;

    let tmp = tempdir()?;
    let state_dir = tmp.path().join("state");
    let plugin_root = tmp.path().join("plugin");
    let current_exe = tmp.path().join("old-bin/exactory");
    fs::create_dir_all(plugin_root.join(".claude-plugin"))?;
    fs::create_dir_all(plugin_root.join("bin"))?;
    fs::create_dir_all(tmp.path().join("old-bin"))?;
    fs::write(
        plugin_root.join(".claude-plugin/plugin.json"),
        r#"{"name":"exactory","version":"0.95.1"}"#,
    )?;
    fs::write(&current_exe, b"fake-old-bin")?;

    let endpoints = UpdateEndpoints::with_custom_bases(
        &server.uri(),
        &server.uri(),
        vec!["127.0.0.1".into(), "localhost".into()],
        false,
    )?;
    let now_unix = 1_800_000_000i64;
    let base_opts = PluginStartupSyncOptions {
        state_dir: &state_dir,
        current_version: "0.95.0",
        current_exe: &current_exe,
        plugin_root: &plugin_root,
        path_env: None,
        effective_mode: UpdateMode::Auto,
        endpoints: &endpoints,
        now_unix,
        quiet_diagnostics: true,
        is_machine_readable: true,
        is_stdin_tty: false,
        is_stderr_tty: false,
        checksum_timeout: Duration::from_secs(5),
        archive_timeout: Duration::from_secs(5),
    };

    // 1. Eligible Auto sync hits 404 -> records 6-hour cooldown (21600s).
    let out1 = run_plugin_startup_sync(&base_opts, |_| false).await;
    match out1 {
        PluginStartupSyncOutcome::Failed { cooldown_secs, .. } => {
            assert_eq!(cooldown_secs, Some(UNPUBLISHED_MANIFEST_COOLDOWN_SECS));
        }
        other => return Err(format!("expected Failed with 6h cooldown, got {other:?}").into()),
    }
    let state = load_update_state(&state_dir);
    assert!(state.is_plugin_target_in_cooldown(&plugin_root, "0.95.1", now_unix + 60));

    // 2. Immediate second call returns CooldownActive with ZERO additional HTTP requests (Mock expect(1)).
    let out2 = run_plugin_startup_sync(&base_opts, |_| false).await;
    assert_eq!(out2, PluginStartupSyncOutcome::CooldownActive);

    // 3. Lock contention returns LockContended without hitting network.
    let state_dir_lock = tmp.path().join("state-lock");
    let _held_lock =
        try_acquire_update_lock(&state_dir_lock)?.ok_or("expected initial lock acquisition")?;
    let lock_opts = PluginStartupSyncOptions {
        state_dir: &state_dir_lock,
        ..base_opts.clone()
    };
    let lock_out = run_plugin_startup_sync(&lock_opts, |_| false).await;
    assert!(matches!(
        lock_out,
        PluginStartupSyncOutcome::LockContended { .. }
    ));

    // 4. Installed target already at newer SemVer (0.96.0) when manifest asks for 0.95.1 -> refuses downgrade (P2-8)!
    let state_dir_newer = tmp.path().join("state-newer");
    let native_path = plugin_root.join("bin/exactory-native");
    fs::write(&native_path, b"newer-binary")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&native_path, fs::Permissions::from_mode(0o755))?;
    }
    let mut newer_state = load_update_state(&state_dir_newer);
    newer_state.record_target_installed(&native_path, "0.96.0", now_unix);
    save_update_state(&state_dir_newer, &newer_state, now_unix)?;
    let newer_opts = PluginStartupSyncOptions {
        state_dir: &state_dir_newer,
        ..base_opts.clone()
    };
    let newer_out = run_plugin_startup_sync(&newer_opts, |_| false).await;
    assert_eq!(
        newer_out,
        PluginStartupSyncOutcome::TargetAlreadyCurrentOrNewer {
            installed_version: "0.96.0".into(),
            native_path: fs::canonicalize(&native_path).unwrap_or(native_path),
            should_reexec: true,
        }
    );

    // 5. UpdateMode::Ask on a machine-readable command NEVER prompts even with verbose + TTY (P2-9).
    let ask_opts = PluginStartupSyncOptions {
        state_dir: &state_dir_lock,
        effective_mode: UpdateMode::Ask,
        quiet_diagnostics: false,
        is_machine_readable: true,
        is_stdin_tty: true,
        is_stderr_tty: true,
        ..base_opts
    };
    let mut prompted = false;
    let ask_out = run_plugin_startup_sync(&ask_opts, |_| {
        prompted = true;
        true
    })
    .await;
    assert!(
        !prompted,
        "machine-readable command must never prompt interactively"
    );
    assert!(matches!(
        ask_out,
        PluginStartupSyncOutcome::SkippedPrompt { .. }
    ));
    Ok(())
}

// Security & P2 regressions (P0-5, P2-1, P2-2, P2-3, P2-5, P2-6):
// Unmanaged interpreter heredoc outside managed root, narrowed zsh glob check, ToolAction::Other,
// untrusted relative probe executable, corrupt math-search.json fail-closed, gate-override invariants,
// and problem init validation before store creation.
#[test]
fn bonus_security_hook_and_p2_invariants() -> TestResult {
    let ws = tempdir()?;
    let _ = init_study_workspace(ws.path(), "sec-p2", None)?;

    // 1. Unmanaged interpreter heredoc OUTSIDE any managed math root referencing .exactory -> DENIED (P0-5).
    let unmanaged_heredoc = "python3 - << 'EOF'\nimport pathlib\np = pathlib.Path('.exactory/store-v2.json')\nprint(p.exists())\nEOF\n";
    assert!(matches!(
        evaluate_attack_files_gate(
            ws.path(),
            &ToolAction::RunCommand {
                command: unmanaged_heredoc.into()
            }
        ),
        GateDecision::Deny { .. }
    ));

    // 2. Ordinary computation containing quoted `(e: ok)` outside managed root -> ALLOWED (P2-6).
    let safe_py = r#"python3 -c "print('result (e: 1.0e-5)')" "#;
    assert_eq!(
        evaluate_attack_files_gate(
            ws.path(),
            &ToolAction::RunCommand {
                command: safe_py.into()
            }
        ),
        GateDecision::Allow
    );

    // 3. ToolAction::Other referencing protected path outside managed root -> DENIED (P0-5).
    assert!(matches!(
        evaluate_attack_files_gate(
            ws.path(),
            &ToolAction::Other {
                name: "CustomPatchTool".into(),
                raw_input: r#"{"target": ".exactory/store-v2.json"}"#.into(),
            }
        ),
        GateDecision::Deny { .. }
    ));

    // 4. Corrupt math-search.json during write -> DENIED fail-closed.
    fs::write(
        ws.path().join(".exactory/math-search.json"),
        b"{corrupt json",
    )?;
    assert!(matches!(
        evaluate_attack_files_gate(
            ws.path(),
            &ToolAction::WriteFile {
                path: ws.path().join("notes.md")
            }
        ),
        GateDecision::Deny { .. }
    ));
    fs::remove_file(ws.path().join(".exactory/math-search.json"))?;

    // 5. Gate override P2-1 & P2-2 invariants:
    // - Accepts object `transition: {from, to}` and valid `public_action`
    // - Rejects malformed `public_action`
    // - Override with id == "execution" for gate == "direction" does NOT override gate "execution"
    // - Identical resubmission under a new request_id preserves original recorded_revision
    // - Committed request retry succeeds even after context/instruction file is deleted
    fs::create_dir_all(ws.path().join("context"))?;
    let instr_path = ws.path().join("context/auth.txt");
    fs::write(&instr_path, "Proceed past direction gate.\n")?;

    let bad_pub = record_gate_override(
        ws.path(),
        json!({
            "id": "ov-bad-pub",
            "gate": "direction",
            "instruction": "context/auth.txt",
            "reason": "test",
            "public_action": "GET https://example.com/nope"
        }),
        0,
        "req-bad-pub",
        false,
    );
    assert!(
        bad_pub
            .err()
            .is_some_and(|e| e.to_string().contains("gate_override_invalid"))
    );

    let ov_payload = json!({
        "id": "execution",
        "gate": "direction",
        "instruction": "context/auth.txt",
        "reason": "Owner authorized direction pass.",
        "transition": {"from": "direction", "to": "execution"},
        "public_action": "POST /api/v1/reports"
    });
    let ov1 = record_gate_override(ws.path(), ov_payload.clone(), 0, "req-ov-1", false)?;
    let orig_rev = ov1["result"]["recorded_revision"].as_u64().ok_or("rev")?;
    let store_rev = ov1["revision"].as_u64().ok_or("rev")?;

    // Gate "execution" must NOT appear overridden by an override whose id is "execution" but gate is "direction" (P2-1)!
    let exec_gate = evaluate_research_gate(ws.path(), "execution")?;
    assert_eq!(exec_gate["overridden"], json!(false));
    let dir_gate = evaluate_research_gate(ws.path(), "direction")?;
    assert_eq!(dir_gate["overridden"], json!(true));
    assert_eq!(dir_gate["ready"], json!(false));

    // Identical resubmission under a new request_id preserves original recorded_revision (P2-1).
    let ov_resub =
        record_gate_override(ws.path(), ov_payload.clone(), store_rev, "req-ov-2", false)?;
    assert_eq!(
        ov_resub["result"]["recorded_revision"],
        json!(orig_rev),
        "identical resubmission must preserve original recorded_revision"
    );

    // Retry with original request_id succeeds even after instruction file is deleted (P2-1).
    fs::remove_file(&instr_path)?;
    let ov_retry = record_gate_override(ws.path(), ov_payload, 0, "req-ov-1", false)?;
    assert_eq!(ov_retry["result"]["id"], json!("execution"));

    // 6. problem init with invalid payload must NOT create .exactory/store-v2.json (P2-5).
    let bad_prob_ws = tempdir()?;
    let bad_init = init_problem_workspace(
        bad_prob_ws.path(),
        json!({"slug": "bad", "area": "not-math", "field": "x", "authors": ["a"]}),
        0,
        "req-bad-prob",
    );
    assert!(matches!(bad_init, Err(CoreError::Validation(_))));
    assert!(
        !bad_prob_ws.path().join(".exactory/store-v2.json").exists(),
        "failed problem init must not leave .exactory/store-v2.json behind"
    );
    Ok(())
}
